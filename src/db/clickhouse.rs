//! ClickHouse, over its HTTP interface: every statement is a POST, and its
//! rows come back as tab-separated text read line by line as they arrive.
//!
//! - Each connection keeps a server session, so `SET` and temporary tables
//!   last from one statement to the next. `USE` is remembered here too, since
//!   every request names its database.
//! - Every database is listed, each as a schema, as with MySQL.
//! - Rows can't be edited: ClickHouse keys aren't unique, and it changes
//!   rows through `ALTER TABLE … UPDATE` mutations, which rewrite whole parts
//!   in the background.

use std::io::{BufRead as _, BufReader, Read};
use std::net::ToSocketAddrs as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow, bail};

use super::params::{UrlParts, split_url};
use super::{
    Accent, Canceller, Collect, ColumnInfo, ConnectParams, Connection, DriverInfo, DriverKind,
    IndexInfo, Limits, Relation, RelationKind, Row, RowBuilder, RowChange, RowSink, SslMode,
    Supports, TableStructure, qualified_name, split_statements, sql_writes, without_comments,
};

/// Engines whose rows live in another system, shown as foreign tables.
const FOREIGN_ENGINES: [&str; 14] = [
    "MySQL",
    "PostgreSQL",
    "MongoDB",
    "SQLite",
    "Redis",
    "S3",
    "URL",
    "HDFS",
    "JDBC",
    "ODBC",
    "AzureBlobStorage",
    "Kafka",
    "RabbitMQ",
    "NATS",
];

pub struct ClickhouseConnection {
    http: Http,
    /// The database every statement runs in, sent with each request: the
    /// one connected to, or the last `USE`. Empty for the server's default.
    database: String,
    session: Session,
    description: String,
    /// The id of the statement running, for the canceller to kill.
    running: Arc<Mutex<Option<String>>>,
}

/// How requests reach the server, shared with the canceller.
#[derive(Clone)]
struct Http {
    agent: ureq::Agent,
    url: String,
    user: String,
    password: String,
    /// Ask the server to refuse writes with `readonly=2`, which still
    /// allows `SET`. Off when the account is read-only already, since the
    /// server then refuses any change to `readonly`.
    read_only: bool,
}

struct Session {
    id: String,
    /// An hour, unless the server allows less, when its default applies.
    timeout: Option<u32>,
}

/// Kills the running statement through a request of its own, by the id it
/// was sent with.
struct ClickhouseCanceller {
    http: Http,
    running: Arc<Mutex<Option<String>>>,
}

impl Canceller for ClickhouseCanceller {
    fn cancel(&self) -> Result<()> {
        let running = self.running.lock().ok().and_then(|id| id.clone());
        match running {
            Some(id) => self.http.kill(&id, false),
            None => Ok(()),
        }
    }
}

pub const INFO: DriverInfo = DriverInfo {
    id: "clickhouse",
    label: "ClickHouse",
    short: "CH",
    accent: Accent::Orange,
    default_port: Some(8123),
    // HTTP can't negotiate TLS: HTTPS is a port of its own, 8443.
    default_ssl: SslMode::Disable,
    file: false,
    sql: true,
    supports: Supports {
        socket: false,
        tls_negotiation: false,
        ..Supports::SERVER
    },
    example_query: "SELECT * FROM … LIMIT 100",
    database_hint: "default (every database is listed)",
    url_example: "clickhouse://user:password@host:8123/db",
    options_help: "connect_timeout=10 · init=SET max_threads = 4",
    parse_url,
    connect,
    quote_ident: |ident| format!("`{}`", ident.replace('`', "``")),
    // Backslashes escape in ClickHouse strings, so they are doubled; quotes
    // are doubled rather than escaped, which `split_statements` follows.
    quote_literal: |value| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''")),
    text_expr: |column| format!("toString({column})"),
    ilike: |text, pattern| format!("{text} ILIKE {pattern}"),
    row_id: None,
    edit_by_all_columns: false,
};

fn connect(params: &ConnectParams) -> Result<Box<dyn Connection>> {
    Ok(Box::new(ClickhouseConnection::open(params)?))
}

/// `clickhouse://` and `ch://` (TLS with `?secure=true`), `clickhouse+https://`
/// and `clickhouses://`, JDBC's `clickhouse:http(s)://`, and `http(s)://`
/// URLs on ClickHouse's ports or hosts.
fn parse_url(target: &str) -> Option<Result<ConnectParams>> {
    let schemes = [
        ("clickhouse://", None),
        ("ch://", None),
        ("clickhouse+http://", Some(false)),
        ("clickhouse:http://", Some(false)),
        ("clickhouse+https://", Some(true)),
        ("clickhouse:https://", Some(true)),
        ("clickhouses://", Some(true)),
    ];
    for (scheme, tls) in schemes {
        if let Some(rest) = strip_prefix_ignoring_case(target, scheme) {
            return Some(parse_server(rest, tls));
        }
    }
    // Plain HTTP URLs are claimed only when they look like ClickHouse's.
    let (rest, tls) = match strip_prefix_ignoring_case(target, "http://") {
        Some(rest) => (rest, false),
        None => (strip_prefix_ignoring_case(target, "https://")?, true),
    };
    let parts = split_url(rest).ok()?;
    let looks_like = parts.hosts.iter().any(|(host, port)| {
        matches!(port, Some(8123 | 8443)) || host.to_ascii_lowercase().contains("clickhouse")
    });
    looks_like.then(|| parse_server(rest, Some(tls)))
}

fn strip_prefix_ignoring_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

fn parse_server(rest: &str, tls: Option<bool>) -> Result<ConnectParams> {
    let parts = split_url(rest)?;
    let mut params = ConnectParams::new(DriverKind::Clickhouse);
    params.port = None;
    parts.apply(&mut params);
    params.database = params.database.trim_matches('/').to_string();
    apply_query(&mut params, &parts, tls);
    // The native protocol's ports, which drivers such as clickhouse-go put
    // in their URLs, stand for the same server's HTTP ports.
    if matches!(params.port, Some(9000 | 9440)) {
        params.port = None;
    }
    if params.port.is_none() && !params.host.contains(',') {
        params.port = Some(if uses_tls(params.ssl) { 8443 } else { 8123 });
    }
    Ok(params)
}

fn apply_query(params: &mut ConnectParams, parts: &UrlParts, tls: Option<bool>) {
    if let Some(database) = parts.param(&["database", "db"]) {
        params.database = database.to_string();
    }
    if let Some(user) = parts.param(&["user", "username"]) {
        params.user = user.to_string();
    }
    if let Some(password) = parts.param(&["password"]) {
        params.password = password.to_string();
    }
    // `secure=true` in clickhouse-go and the Python clients, `ssl=true` in
    // JDBC; a native port of 9440 means TLS too.
    let secure = parts
        .param(&["secure", "ssl", "tls"])
        .and_then(SslMode::from_name)
        .map(|mode| mode != SslMode::Disable)
        .or(tls)
        .unwrap_or(parts.hosts.iter().any(|(_, port)| *port == Some(9440)));
    params.ssl = if secure {
        SslMode::VerifyFull
    } else {
        SslMode::Disable
    };
    // JDBC's `sslmode` is `strict` or `none`.
    if parts.param(&["sslmode"]) == Some("none") {
        params.ssl = SslMode::Require;
    }
    let before = params.ssl;
    parts.apply_tls(params);
    if before == SslMode::Disable && !params.tls.is_empty() && params.ssl == before {
        params.ssl = SslMode::VerifyFull;
    }
    if let Some(readonly) = parts.param(&["readonly", "read_only"]) {
        params.read_only = !matches!(readonly, "0" | "false" | "");
    }
}

/// Whether a mode means HTTPS: HTTP can't offer TLS on its port, so
/// "prefer" is plain HTTP.
fn uses_tls(mode: SslMode) -> bool {
    !matches!(mode, SslMode::Disable | SslMode::Prefer)
}

impl ClickhouseConnection {
    pub fn open(params: &ConnectParams) -> Result<Self> {
        let tls = uses_tls(params.ssl);
        let (host, port) = params.first_host();
        let host = if host.is_empty() {
            "localhost".to_string()
        } else {
            host
        };
        let port = port.unwrap_or(if tls { 8443 } else { 8123 });
        let mut agent = ureq::AgentBuilder::new()
            .timeout_connect(params.connect_timeout())
            .user_agent(concat!("shokai/", env!("CARGO_PKG_VERSION")));
        if tls {
            let config = super::tls::client_config(params.ssl, &params.tls)?;
            agent = agent.tls_config(Arc::new(config));
        }
        // Through a tunnel the URL names the server, which TLS checks the
        // certificate against, and every name resolves to the tunnel.
        let name = if params.tls_host.is_empty() {
            host.clone()
        } else {
            let address = (host.clone(), port);
            agent = agent.resolver(move |_: &str| {
                address
                    .to_socket_addrs()
                    .map(|addresses| addresses.collect())
            });
            params.tls_host.clone()
        };
        let url_host = if name.contains(':') {
            format!("[{name}]")
        } else {
            name.clone()
        };
        let mut http = Http {
            agent: agent.build(),
            url: format!(
                "{}://{url_host}:{port}/",
                if tls { "https" } else { "http" }
            ),
            user: params.user.clone(),
            password: params.password.clone(),
            read_only: false,
        };
        let mut session = Session {
            id: new_id(),
            timeout: Some(3600),
        };
        let probe = "SELECT version(), currentDatabase(), getSetting('readonly')";
        let request = |session: &Session| {
            let mut collect = Collect::new(Limits::default());
            http.run(probe, &new_id(), session, &params.database, &mut collect)
                .map(|()| collect.finish(Duration::ZERO))
        };
        let result = match request(&session) {
            Err(error) if error.to_string().contains("INVALID_SESSION_TIMEOUT") => {
                session.timeout = None;
                request(&session)
            }
            other => other,
        }
        .context("could not connect")?;
        let row = result.rows.first().context("the server didn't answer")?;
        let version = row.get(0).unwrap_or_default().to_string();
        let database = row.get(1).unwrap_or_default().to_string();
        http.read_only = params.read_only && row.get(2) == Some("0");

        let shown_host = if params.tls_host.is_empty() {
            host
        } else {
            params.tls_host.clone()
        };
        let version = version.split('.').take(2).collect::<Vec<_>>().join(".");
        Ok(Self {
            http,
            database: params.database.clone(),
            session,
            description: format!("ClickHouse {version} · {database} @ {shown_host}"),
            running: Arc::new(Mutex::new(None)),
        })
    }

    /// Runs one statement, with an id the canceller can find it by.
    fn run(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()> {
        let id = new_id();
        if let Ok(mut running) = self.running.lock() {
            *running = Some(id.clone());
        }
        let result = self.http.run(sql, &id, &self.session, &self.database, sink);
        if let Ok(mut running) = self.running.lock() {
            *running = None;
        }
        result
    }

    /// A metadata query's rows, values whole.
    fn rows(&mut self, sql: &str) -> Result<Vec<Row>> {
        let mut collect = Collect::new(Limits::default()).whole_values();
        self.run(sql, &mut collect)?;
        Ok(collect.finish(Duration::ZERO).rows)
    }

    /// The relation's database as a literal, or the current one.
    fn database_of(&self, relation: &Relation) -> String {
        match &relation.schema {
            Some(schema) => (INFO.quote_literal)(schema),
            None => "currentDatabase()".into(),
        }
    }
}

impl Http {
    fn request(&self, query_id: &str) -> ureq::Request {
        let mut request = self
            .agent
            .post(&self.url)
            .query("query_id", query_id)
            .set("X-ClickHouse-Format", "TabSeparatedWithNames");
        if !self.user.is_empty() || !self.password.is_empty() {
            let user = if self.user.is_empty() {
                "default"
            } else {
                &self.user
            };
            request = request
                .set("X-ClickHouse-User", user)
                .set("X-ClickHouse-Key", &self.password);
        }
        request
    }

    /// Sends a statement and hands its rows to the sink as they are read.
    /// When the sink wants no more, the statement is killed and the rest
    /// left unread.
    fn run(
        &self,
        sql: &str,
        query_id: &str,
        session: &Session,
        database: &str,
        sink: &mut dyn RowSink,
    ) -> Result<()> {
        let mut request = self.request(query_id).query("session_id", &session.id);
        if let Some(timeout) = session.timeout {
            request = request.query("session_timeout", &timeout.to_string());
        }
        if self.read_only {
            request = request.query("readonly", "2");
        }
        if !database.is_empty() {
            request = request.set("X-ClickHouse-Database", database);
        }
        let response = request.send_string(sql).map_err(server_error)?;
        let tag = response
            .header("X-ClickHouse-Exception-Tag")
            .map(String::from);
        let written = response
            .header("X-ClickHouse-Summary")
            .and_then(written_rows);
        let mut reader = BufReader::with_capacity(64 * 1024, response.into_reader());
        let mut line = Vec::new();
        // A statement with no result sends nothing; one with a result sends
        // at least its column names.
        if reader.read_until(b'\n', &mut line)? == 0 {
            sink.affected(written.unwrap_or(0));
            return Ok(());
        }
        let mut value = Vec::new();
        let columns: Vec<String> = fields(&line)
            .map(|field| {
                unescape(field, &mut value);
                String::from_utf8_lossy(&value).into_owned()
            })
            .collect();
        let width = columns.len();
        sink.columns(columns);
        let mut builder = RowBuilder::new(sink.cell_limit());
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            if is_error(&line, width) {
                return Err(trailing_error(line, reader, tag.as_deref()));
            }
            for field in fields(&line) {
                if field == b"\\N" {
                    builder.push(None);
                } else {
                    unescape(field, &mut value);
                    builder.push_bytes(Some(&value));
                }
            }
            if !sink.row(builder.finish()) {
                drop(reader);
                if let Err(error) = self.kill(query_id, true) {
                    tracing::warn!(%error, "couldn't stop the query early");
                }
                return Ok(());
            }
        }
    }

    /// `KILL QUERY` from a request of its own. `wait` waits for the
    /// statement to stop, so the session is free for the next.
    fn kill(&self, query_id: &str, wait: bool) -> Result<()> {
        let sql = format!(
            "KILL QUERY WHERE query_id = {} {}",
            (INFO.quote_literal)(query_id),
            if wait { "SYNC" } else { "ASYNC" }
        );
        self.request(&new_id())
            .timeout(Duration::from_secs(10))
            .send_string(&sql)
            .map_err(server_error)
            .context("couldn't cancel the query")?;
        Ok(())
    }
}

/// An id for a statement or a session, unique to this process.
fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "shokai-{:x}-{nanos:x}-{:x}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// The server's own message for a failed request, such as
/// `Code: 60. DB::Exception: Unknown table …`.
fn server_error(error: ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::Status(status, response) => {
            let body = response.into_string().unwrap_or_default();
            match clean_message(&body) {
                "" => anyhow!("the server answered {status}"),
                message => anyhow!("{message}"),
            }
        }
        // Without the URL, which holds nothing the user wrote but the host.
        ureq::Error::Transport(transport) => {
            let mut message = transport.kind().to_string();
            for part in [
                transport.message().map(String::from),
                std::error::Error::source(&transport).map(ToString::to_string),
            ]
            .into_iter()
            .flatten()
            {
                message = format!("{message}: {part}");
            }
            anyhow!(message)
        }
    }
}

/// A message without the server's version on the end.
fn clean_message(text: &str) -> &str {
    let text = text.trim();
    match text.rfind(" (version ") {
        Some(at) if text.ends_with(')') => &text[..at],
        _ => text,
    }
}

/// Whether a line is an error the server wrote after rows it had sent,
/// rather than a row. Newer servers mark it with a carriage return, which
/// a value never holds raw; older ones write the message as is.
fn is_error(line: &[u8], width: usize) -> bool {
    line.contains(&b'\r')
        || (line.starts_with(b"Code: ")
            && fields(line).count() != width
            && line.windows(13).any(|w| w == b"DB::Exception"))
}

/// The message of an error after rows, from the rest of the body:
/// `__exception__`, the tag, the message, its length and the tag again.
fn trailing_error(first: Vec<u8>, mut reader: impl Read, tag: Option<&str>) -> anyhow::Error {
    let mut body = first;
    reader.read_to_end(&mut body).ok();
    let body = String::from_utf8_lossy(&body);
    let start = body.find("Code: ").unwrap_or(0);
    let mut message = &body[start..];
    if let Some(tag) = tag
        && let Some(end) = message.find(tag)
    {
        // Back over the length before the closing tag.
        message = message[..end].trim_end();
        message = message.trim_end_matches(|c: char| c.is_ascii_digit());
    }
    anyhow!("{}", clean_message(message))
}

/// The written rows in `X-ClickHouse-Summary`.
fn written_rows(summary: &str) -> Option<u64> {
    let summary: serde_json::Value = serde_json::from_str(summary).ok()?;
    summary.get("written_rows")?.as_str()?.parse().ok()
}

/// A tab-separated line's fields, without its line end.
fn fields(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.split(|b| *b == b'\t')
}

/// A field as its value, undoing ClickHouse's escapes.
fn unescape(field: &[u8], out: &mut Vec<u8>) {
    out.clear();
    let mut bytes = field.iter();
    while let Some(&byte) = bytes.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        match bytes.next() {
            Some(b'n') => out.push(b'\n'),
            Some(b't') => out.push(b'\t'),
            Some(b'r') => out.push(b'\r'),
            Some(b'0') => out.push(0),
            Some(b'b') => out.push(8),
            Some(b'f') => out.push(12),
            Some(b'a') => out.push(7),
            Some(b'v') => out.push(11),
            Some(&other) => out.push(other),
            None => out.push(b'\\'),
        }
    }
}

/// The parts of a key expression, `a, toDate(b)`, split at top-level commas.
fn key_parts(expression: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut quote = None;
    for (i, c) in expression.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => depth -= 1,
            (None, ',') if depth == 0 => {
                parts.push(expression[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(expression[start..].trim().to_string());
    parts.retain(|part| !part.is_empty());
    parts
}

/// The database a `USE` statement switches to.
fn used_database(statement: &str) -> Option<String> {
    let (word, rest) = statement.trim().split_once(char::is_whitespace)?;
    if !word.eq_ignore_ascii_case("USE") {
        return None;
    }
    let name = rest.trim().trim_end_matches(';').trim();
    let unquoted = name
        .strip_prefix('`')
        .and_then(|n| n.strip_suffix('`'))
        .or_else(|| name.strip_prefix('"').and_then(|n| n.strip_suffix('"')))
        .unwrap_or(name);
    Some(unquoted.to_string())
}

impl Connection for ClickhouseConnection {
    fn kind(&self) -> DriverKind {
        DriverKind::Clickhouse
    }

    fn describe(&self) -> String {
        self.description.clone()
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        Some(Arc::new(ClickhouseCanceller {
            http: self.http.clone(),
            running: self.running.clone(),
        }))
    }

    /// Every database's tables and views, each database a schema, the
    /// current one first. The hidden tables materialized views keep their
    /// rows in are left out.
    fn relations(&mut self) -> Result<Vec<Relation>> {
        let rows = self.rows(
            "SELECT database, name, engine FROM system.tables
             WHERE database NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema')
               AND NOT is_temporary AND NOT startsWith(name, '.inner')
             ORDER BY database = currentDatabase() DESC, database, name",
        )?;
        Ok(rows
            .iter()
            .map(|row| Relation {
                schema: row.get(0).map(String::from),
                name: row.get(1).unwrap_or_default().to_string(),
                kind: match row.get(2).unwrap_or_default() {
                    "View" | "LiveView" | "WindowView" => RelationKind::View,
                    "MaterializedView" => RelationKind::MaterializedView,
                    engine if FOREIGN_ENGINES.contains(&engine) => RelationKind::ForeignTable,
                    _ => RelationKind::Table,
                },
            })
            .collect())
    }

    /// Runs each statement as a request of its own.
    fn stream(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()> {
        for statement in split_statements(sql) {
            self.run(statement, sink)?;
            if let Some(database) = used_database(statement) {
                self.database = database;
            }
        }
        Ok(())
    }

    /// Columns from `system.columns`. None is marked as the primary key:
    /// ClickHouse's key orders rows but doesn't make them unique, so it
    /// can't find a row to edit. The keys show as indexes instead, with the
    /// data skipping indexes.
    fn structure(&mut self, relation: &Relation) -> Result<TableStructure> {
        let database = self.database_of(relation);
        let table = (INFO.quote_literal)(&relation.name);
        let rows = self.rows(&format!(
            "SELECT name, type, default_kind, default_expression FROM system.columns
             WHERE database = {database} AND table = {table} ORDER BY position"
        ))?;
        let columns = rows
            .iter()
            .map(|row| {
                let data_type = row.get(1).unwrap_or_default().to_string();
                ColumnInfo {
                    name: row.get(0).unwrap_or_default().to_string(),
                    nullable: data_type.starts_with("Nullable(")
                        || data_type.starts_with("LowCardinality(Nullable("),
                    data_type,
                    default: match (row.get(2).unwrap_or_default(), row.get(3)) {
                        ("", _) | (_, None) => None,
                        ("DEFAULT", Some(expression)) => Some(expression.to_string()),
                        (kind, Some(expression)) => Some(format!("{kind} {expression}")),
                    },
                    primary_key: false,
                }
            })
            .collect();

        let mut indexes = Vec::new();
        let keys = self.rows(&format!(
            "SELECT primary_key, sorting_key FROM system.tables
             WHERE database = {database} AND name = {table}"
        ))?;
        if let Some(row) = keys.first() {
            let primary = row.get(0).unwrap_or_default();
            let sorting = row.get(1).unwrap_or_default();
            if !primary.is_empty() {
                indexes.push(IndexInfo {
                    partial: false,
                    name: "PRIMARY KEY".into(),
                    columns: key_parts(primary),
                    unique: false,
                    primary: true,
                });
            }
            if !sorting.is_empty() && sorting != primary {
                indexes.push(IndexInfo {
                    partial: false,
                    name: "ORDER BY".into(),
                    columns: key_parts(sorting),
                    unique: false,
                    primary: false,
                });
            }
        }
        let skipping = self.rows(&format!(
            "SELECT name, type_full, expr FROM system.data_skipping_indices
             WHERE database = {database} AND table = {table}"
        ))?;
        indexes.extend(skipping.iter().map(|row| IndexInfo {
            partial: false,
            name: format!(
                "{} ({})",
                row.get(0).unwrap_or_default(),
                row.get(1).unwrap_or_default()
            ),
            columns: key_parts(row.get(2).unwrap_or_default()),
            unique: false,
            primary: false,
        }));
        Ok(TableStructure {
            columns,
            indexes,
            foreign_keys: Vec::new(),
        })
    }

    fn apply_changes(&mut self, _relation: &Relation, _changes: &[RowChange]) -> Result<u64> {
        bail!(
            "ClickHouse changes rows through ALTER TABLE … UPDATE and DELETE mutations, which rewrite data in the background; this client doesn't edit ClickHouse rows"
        )
    }

    fn definition(&mut self, relation: &Relation) -> Result<String> {
        let name = qualified_name(DriverKind::Clickhouse, relation);
        let rows = self.rows(&format!("SHOW CREATE TABLE {name}"))?;
        let row = rows.first().context("the server returned no definition")?;
        Ok(row.get(0).unwrap_or_default().trim_end().to_string() + ";")
    }

    fn writes(&mut self, text: &str) -> Result<bool> {
        Ok(clickhouse_writes(text))
    }
}

/// `SET` and `EXISTS` read, though they don't start as reads do.
fn clickhouse_writes(text: &str) -> bool {
    split_statements(&without_comments(text))
        .into_iter()
        .any(|statement| {
            // What it starts with, not its first word: `# set` is a comment too.
            let first = statement
                .trim_start()
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or_default();
            !(first.eq_ignore_ascii_case("SET") || first.eq_ignore_ascii_case("EXISTS"))
                && sql_writes(statement)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_does_not_hide_a_write() {
        for sql in [
            "-- set it right\nDROP TABLE t",
            "/* exists already */ TRUNCATE TABLE t",
            "# set it right\nDROP TABLE t",
            "SELECT 1; -- set\nALTER TABLE t DELETE WHERE 1",
        ] {
            assert!(clickhouse_writes(sql), "{sql}");
        }
    }

    #[test]
    fn settings_and_exists_still_read() {
        for sql in [
            "SET max_threads = 1",
            "-- a note\nSET max_threads = 1",
            "EXISTS TABLE t",
            "SELECT 1",
        ] {
            assert!(!clickhouse_writes(sql), "{sql}");
        }
    }
}
