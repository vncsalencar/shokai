//! Redis, and what speaks its protocol: Valkey, KeyDB, Dragonfly. A key-value
//! store fits the client's tables like this:
//!
//! - Each logical database (`db0`, `db1`, …) is a table, with a row per key:
//!   its name, type, time to live and value. Keys are read with `SCAN`, never
//!   `KEYS`, so a large database isn't blocked while a page loads.
//! - A value shows as text for a string and as JSON for the other types. A
//!   long collection shows its first items, marked as cut like a long text
//!   value, and the grid fetches the rest when it is copied or edited.
//! - Editing a cell writes the value back in its own type: JSON for a hash,
//!   list, set or sorted set, keeping the key's time to live.
//! - The query editor takes commands one per line, quoted as in `redis-cli`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use redis::{
    ClientTlsConfig, Cmd, ConnectionAddr, ConnectionInfo, IntoConnectionInfo as _, ProtocolVersion,
    RedisConnectionInfo, TlsCertificates, Value,
};
use serde_json::json;

use super::driver::{lower_like, quote_ident_double, text_cast};
use super::params::{UrlParts, percent_decode, split_url};
use super::{
    Accent, Canceller, ColumnInfo, ConnectParams, Connection, DriverInfo, DriverKind, Filter,
    FilterOp, IndexInfo, PageRequest, QueryResult, Relation, RelationKind, RowBuilder, RowChange,
    RowSink, SortDirection, SslMode, Supports, TableStructure, filter_matches,
};

/// Items of a collection shown in its cell before it counts as cut.
const PREVIEW_ITEMS: usize = 100;
/// Entries of a stream shown in its cell.
const PREVIEW_ENTRIES: usize = 10;
/// The most keys read to sort a database by name; past this the sort
/// covers only the keys read.
const MAX_SORTED_KEYS: usize = 100_000;
/// How many keys one `SCAN` call is asked for.
const SCAN_COUNT: usize = 1000;

/// Commands that never finish with a reply, which a grid can't show.
const STREAMING: [&str; 7] = [
    "SUBSCRIBE",
    "PSUBSCRIBE",
    "SSUBSCRIBE",
    "MONITOR",
    "SYNC",
    "PSYNC",
    "REPLCONF",
];

pub struct RedisConnection {
    conn: redis::Connection,
    info: ConnectionInfo,
    description: String,
    /// The database the editor's commands run on: the one connected to, or
    /// the last `SELECT` typed.
    db: i64,
    /// The database the connection has selected, which reading another
    /// database's keys changes.
    selected: i64,
    /// The connection's id, for unblocking a command from another connection.
    client_id: Option<i64>,
    scan: Option<Scan>,
    /// Refuse commands that write.
    read_only: bool,
    /// Which commands write, as the server said.
    writes: HashMap<String, bool>,
}

/// Where the last page of keys ended, so the next page goes on from there.
struct Scan {
    db: i64,
    order: Option<SortDirection>,
    /// The `MATCH` pattern and `TYPE` the scan asks the server for.
    pattern: String,
    kind: Option<String>,
    /// Keys found but not yet shown, in order. For a sorted read, all of them.
    pending: VecDeque<Vec<u8>>,
    /// The `SCAN` cursor, or `None` once the scan is through.
    cursor: Option<u64>,
    /// How many keys pages have shown, and the last of them.
    served: u64,
    last: Option<String>,
}

impl Scan {
    fn is_done(&self) -> bool {
        self.pending.is_empty() && self.cursor.is_none()
    }
}

/// Unblocks a command such as `BLPOP` through a second connection.
struct RedisCanceller {
    info: ConnectionInfo,
    client_id: i64,
}

impl Canceller for RedisCanceller {
    fn cancel(&self) -> Result<()> {
        let mut conn = redis::Client::open(self.info.clone())?
            .get_connection_with_timeout(Duration::from_secs(10))
            .context("couldn't cancel the command")?;
        let unblocked: i64 = redis::cmd("CLIENT")
            .arg("UNBLOCK")
            .arg(self.client_id)
            .arg("ERROR")
            .query(&mut conn)
            .context("couldn't cancel the command")?;
        if unblocked == 0 {
            bail!("only a blocking command, such as BLPOP, can be cancelled");
        }
        Ok(())
    }
}

pub const INFO: DriverInfo = DriverInfo {
    id: "redis",
    label: "Redis",
    short: "RD",
    accent: Accent::Red,
    default_port: Some(6379),
    // Redis can't negotiate TLS; see `Supports::tls_negotiation`.
    default_ssl: SslMode::Disable,
    file: false,
    sql: false,
    supports: Supports {
        tls_negotiation: false,
        ..Supports::SERVER
    },
    example_query: "GET key, HGETALL key, SCAN 0 MATCH user:*  (one per line)",
    database_hint: "0",
    url_example: "redis://:password@host:6379/0",
    options_help: "connect_timeout=10 · init=CLIENT SETNAME shokai",
    parse_url,
    connect,
    quote_ident: quote_ident_double,
    // As `redis-cli` reads a quoted argument.
    quote_literal: |value| format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")),
    text_expr: text_cast,
    ilike: lower_like,
    row_id: None,
    edit_by_all_columns: false,
};

fn connect(params: &ConnectParams) -> Result<Box<dyn Connection>> {
    Ok(Box::new(RedisConnection::open(params)?))
}

/// `redis://`, `rediss://` (TLS), `valkey://`, `valkeys://`, and sockets as
/// `redis+unix:///path` or `unix:///path`, with the database in the path or
/// in `?db=`.
fn parse_url(target: &str) -> Option<Result<ConnectParams>> {
    let schemes = [
        ("redis://", SslMode::Disable),
        ("valkey://", SslMode::Disable),
        ("rediss://", SslMode::VerifyFull),
        ("valkeys://", SslMode::VerifyFull),
    ];
    for (scheme, ssl) in schemes {
        if let Some(rest) = target.strip_prefix(scheme) {
            return Some(parse_server(rest, ssl));
        }
    }
    let socket = ["redis+unix://", "valkey+unix://", "unix://"]
        .iter()
        .find_map(|scheme| target.strip_prefix(scheme))?;
    Some(parse_socket(socket))
}

fn parse_server(rest: &str, ssl: SslMode) -> Result<ConnectParams> {
    let parts = split_url(rest)?;
    let mut params = ConnectParams::new(DriverKind::Redis);
    params.ssl = ssl;
    parts.apply(&mut params);
    // `#insecure` skips checking the certificate, as in redis-rs.
    if parts.fragment == "insecure" && ssl == SslMode::VerifyFull {
        params.ssl = SslMode::Require;
    }
    apply_query(&mut params, &parts);
    Ok(params)
}

fn parse_socket(rest: &str) -> Result<ConnectParams> {
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut params = ConnectParams::new(DriverKind::Redis);
    params.socket = percent_decode(path);
    let parts = split_url(&format!("x?{query}"))?;
    parts.apply_timeout(&mut params);
    apply_query(&mut params, &parts);
    Ok(params)
}

fn apply_query(params: &mut ConnectParams, parts: &UrlParts) {
    if let Some(db) = parts.param(&["db", "database"]) {
        params.database = db.to_string();
    }
    if let Some(user) = parts.param(&["user", "username"]) {
        params.user = user.to_string();
    }
    if let Some(password) = parts.param(&["password", "pass"]) {
        params.password = password.to_string();
    }
    let before = params.ssl;
    parts.apply_tls(params);
    // A plain `redis://` URL with certificate files means TLS.
    if before == SslMode::Disable && !params.tls.is_empty() && params.ssl == before {
        params.ssl = SslMode::VerifyFull;
    }
}

impl RedisConnection {
    pub fn open(params: &ConnectParams) -> Result<Self> {
        // The crate builds its TLS settings with rustls's process default.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let db = parse_db(&params.database)?;
        let (host, port) = params.first_host();
        let port = port.unwrap_or(6379);
        let timeout = params.connect_timeout();
        let read =
            |path: &str| std::fs::read(path).with_context(|| format!("couldn't read {path}"));
        let certificates = if params.tls.is_empty() {
            None
        } else {
            Some(TlsCertificates {
                client_tls: if params.tls.cert.is_empty() {
                    None
                } else {
                    Some(ClientTlsConfig {
                        client_cert: read(&params.tls.cert)?,
                        client_key: read(&params.tls.key)?,
                    })
                },
                root_cert: if params.tls.ca.is_empty() {
                    None
                } else {
                    Some(read(&params.tls.ca)?)
                },
            })
        };
        // Checking the chain but not the name: `verify-ca`, and `verify-full`
        // through a tunnel, where the connection goes to another name.
        let any_name = params.ssl == SslMode::VerifyCa
            || (params.ssl == SslMode::VerifyFull && !params.tls_host.is_empty());
        if any_name && certificates.is_some() {
            bail!(
                "Redis can't check a certificate's chain without its name when certificate files are given; use Verify, or Require"
            );
        }
        let address = |tls: Option<bool>| {
            if !params.socket.is_empty() {
                return ConnectionAddr::Unix(params.socket.clone().into());
            }
            match tls {
                None => ConnectionAddr::Tcp(host.clone(), port),
                Some(verify) => {
                    let mut address = ConnectionAddr::TcpTls {
                        host: host.clone(),
                        port,
                        insecure: !verify,
                        tls_params: None,
                    };
                    if verify && any_name {
                        address.set_danger_accept_invalid_hostnames(true);
                    }
                    address
                }
            }
        };
        let connect = |tls: Option<bool>, protocol: ProtocolVersion| -> redis::RedisResult<_> {
            let mut settings = RedisConnectionInfo::default()
                .set_db(db)
                .set_protocol(protocol)
                .set_lib_name("shokai", env!("CARGO_PKG_VERSION"));
            if !params.user.is_empty() {
                settings = settings.set_username(&params.user);
            }
            if !params.password.is_empty() {
                settings = settings.set_password(&params.password);
            }
            let info = address(tls)
                .into_connection_info()?
                .set_redis_settings(settings);
            let client = match (&certificates, tls) {
                (Some(certificates), Some(_)) => {
                    redis::Client::build_with_tls(info.clone(), certificates.clone())?
                }
                _ => redis::Client::open(info.clone())?,
            };
            let info = client.get_connection_info().clone();
            let conn = client.get_connection_with_timeout(timeout)?;
            Ok((conn, info))
        };
        // RESP3 replies say what is a map, which shows better. A server
        // older than Redis 6 refuses it and only speaks RESP2; a server that
        // can't be reached is not worth a second try.
        let connect = |tls: Option<bool>| {
            connect(tls, ProtocolVersion::RESP3).or_else(|error| {
                if error.is_io_error() || error.is_timeout() || error.is_connection_refusal() {
                    return Err(error);
                }
                connect(tls, ProtocolVersion::RESP2).map_err(|_| error)
            })
        };
        let (mut conn, info) = match params.ssl {
            // Redis has no way to offer TLS on a plain port, and a TLS
            // handshake sent to one waits out the timeout unanswered. So
            // "prefer" connects plainly; TLS is Require or Verify.
            SslMode::Disable | SslMode::Prefer => connect(None),
            SslMode::Require => connect(Some(false)),
            SslMode::VerifyCa | SslMode::VerifyFull => connect(Some(true)),
        }
        .map_err(server_error)
        .context("could not connect")?;

        let client_id = redis::cmd("CLIENT").arg("ID").query(&mut conn).ok();
        let server = server_name(&mut conn);
        let shown_host = if !params.tls_host.is_empty() {
            params.tls_host.clone()
        } else if !params.socket.is_empty() {
            "socket".into()
        } else {
            host.clone()
        };
        Ok(Self {
            conn,
            info,
            description: format!("{server} · db{db} @ {shown_host}"),
            db,
            selected: db,
            client_id,
            scan: None,
            read_only: params.read_only,
            writes: HashMap::new(),
        })
    }

    /// Whether a command writes, from the server's own `COMMAND INFO`,
    /// remembered per command.
    fn writes(&mut self, name: &str) -> Result<bool> {
        if let Some(writes) = self.writes.get(name) {
            return Ok(*writes);
        }
        let info: Value = redis::cmd("COMMAND")
            .arg("INFO")
            .arg(name)
            .query(&mut self.conn)
            .map_err(server_error)?;
        // [[name, arity, [flags…], …]]; an unknown command is nil.
        let writes = match &info {
            Value::Array(commands) => commands.iter().any(|command| match command {
                Value::Array(parts) => parts.get(2).is_some_and(|flags| match flags {
                    Value::Array(flags) | Value::Set(flags) => flags
                        .iter()
                        .any(|flag| scalar(flag).as_deref() == Some("write")),
                    _ => false,
                }),
                _ => false,
            }),
            _ => false,
        };
        self.writes.insert(name.to_string(), writes);
        Ok(writes)
    }

    fn select(&mut self, db: i64) -> Result<()> {
        if self.selected != db {
            redis::cmd("SELECT")
                .arg(db)
                .query::<()>(&mut self.conn)
                .with_context(|| format!("couldn't select database {db}"))?;
            self.selected = db;
        }
        Ok(())
    }

    /// The next `count` keys after where the last page ended, starting over
    /// when the page asked for isn't the next one.
    fn next_keys(&mut self, db: i64, page: &PageRequest) -> Result<Vec<Vec<u8>>> {
        let order = match &page.order_by {
            Some((column, direction)) if column == "key" => Some(*direction),
            _ => None,
        };
        let (pattern, kind) = scan_filters(page);
        let continues = self.scan.as_ref().is_some_and(|scan| {
            scan.db == db
                && scan.order == order
                && scan.pattern == pattern
                && scan.kind == kind
                && match &page.after {
                    Some(after) => scan.last.as_deref() == after.first().map(String::as_str),
                    None => scan.served == page.offset,
                }
        });
        if !continues {
            let mut scan = Scan {
                db,
                order,
                pattern,
                kind,
                pending: VecDeque::new(),
                cursor: Some(0),
                served: 0,
                last: None,
            };
            if let Some(direction) = order {
                let mut keys = Vec::new();
                while keys.len() < MAX_SORTED_KEYS && scan.cursor.is_some() {
                    keys.extend(self.scan_step(&mut scan.cursor, &scan.pattern, &scan.kind)?);
                }
                keys.sort();
                if direction == SortDirection::Descending {
                    keys.reverse();
                }
                scan.pending = keys.into();
                scan.cursor = None;
            }
            self.scan = Some(scan);
            // A page that doesn't follow the last one, such as after a
            // reload, skips the keys before it.
            let skip = page.offset;
            if skip > 0 {
                self.take_keys(skip as usize)?;
            }
        }
        self.take_keys(page.limit as usize)
    }

    fn take_keys(&mut self, count: usize) -> Result<Vec<Vec<u8>>> {
        let mut scan = self.scan.take().expect("a scan is in progress");
        let mut keys = Vec::with_capacity(count);
        while keys.len() < count {
            if let Some(key) = scan.pending.pop_front() {
                keys.push(key);
            } else if scan.cursor.is_some() {
                let found = self.scan_step(&mut scan.cursor, &scan.pattern, &scan.kind);
                match found {
                    Ok(found) => scan.pending.extend(found),
                    Err(error) => {
                        self.scan = None;
                        return Err(error);
                    }
                }
            } else {
                break;
            }
        }
        scan.served += keys.len() as u64;
        if let Some(key) = keys.last() {
            scan.last = Some(display(key));
        }
        self.scan = Some(scan);
        Ok(keys)
    }

    /// One `SCAN` call, which moves `cursor` on, or clears it at the end.
    fn scan_step(
        &mut self,
        cursor: &mut Option<u64>,
        pattern: &str,
        kind: &Option<String>,
    ) -> Result<Vec<Vec<u8>>> {
        let Some(at) = *cursor else {
            return Ok(Vec::new());
        };
        let mut command = redis::cmd("SCAN");
        command
            .arg(at)
            .arg("MATCH")
            .arg(pattern)
            .arg("COUNT")
            .arg(SCAN_COUNT);
        if let Some(kind) = kind {
            command.arg("TYPE").arg(kind);
        }
        let (next, keys): (u64, Vec<Vec<u8>>) = command.query(&mut self.conn)?;
        *cursor = (next != 0).then_some(next);
        Ok(keys)
    }

    /// A row per key: name, type, seconds to live and value.
    /// Returns how many rows it gave, which leaves out keys deleted since.
    fn describe_keys(
        &mut self,
        keys: &[Vec<u8>],
        filters: &[Filter],
        sink: &mut dyn RowSink,
    ) -> Result<usize> {
        if keys.is_empty() {
            return Ok(0);
        }
        let mut pipe = redis::pipe();
        pipe.ignore_errors();
        for key in keys {
            pipe.cmd("TYPE").arg(key).cmd("PTTL").arg(key);
        }
        let replies: Vec<Value> = pipe.query(&mut self.conn)?;
        let mut kinds = Vec::with_capacity(keys.len());
        for (key, pair) in keys.iter().zip(replies.chunks(2)) {
            let kind = scalar(&pair[0]).unwrap_or_default();
            let ttl = match pair.get(1) {
                Some(Value::Int(ms)) => Some(*ms),
                _ => None,
            };
            // Gone since the scan found it.
            if kind == "none" || ttl == Some(-2) {
                continue;
            }
            kinds.push((key, kind, ttl));
        }

        let mut pipe = redis::pipe();
        pipe.ignore_errors();
        for (key, kind, _) in &kinds {
            preview_commands(&mut pipe, key, kind, sink.cell_limit());
        }
        let previews: Vec<Value> = if kinds.is_empty() {
            Vec::new()
        } else {
            pipe.query(&mut self.conn)?
        };

        let mut builder = RowBuilder::new(sink.cell_limit());
        let mut previews = previews.into_iter();
        let mut rows = 0;
        for (key, kind, ttl) in kinds {
            let replies: Vec<Value> = previews.by_ref().take(preview_reply_count(&kind)).collect();
            builder.push(Some(&display(key)));
            builder.push(Some(&kind));
            match ttl {
                Some(ms) if ms >= 0 => builder.push(Some(&((ms + 999) / 1000).to_string())),
                _ => builder.push(None),
            }
            match preview(&kind, &replies) {
                Preview::Whole(text) => builder.push(Some(&text)),
                Preview::Part(text) => builder.push_partial(&text),
            }
            let row = builder.finish();
            let columns = ["key", "type", "ttl", "value"];
            let wanted = filters.iter().all(|filter| {
                columns
                    .iter()
                    .position(|c| *c == filter.column)
                    .is_none_or(|col| filter_matches(filter, row.get(col)))
            });
            if !wanted {
                continue;
            }
            rows += 1;
            if !sink.row(row) {
                break;
            }
        }
        Ok(rows)
    }

    /// The whole value of a key, as its cell shows it.
    fn whole_value(&mut self, key: &str) -> Result<Option<String>> {
        let kind: String = redis::cmd("TYPE").arg(key).query(&mut self.conn)?;
        let value: Value = match kind.as_str() {
            "none" => bail!("the key is gone; reload and try again"),
            "string" => redis::cmd("GET").arg(key).query(&mut self.conn)?,
            "hash" => redis::cmd("HGETALL").arg(key).query(&mut self.conn)?,
            "list" => redis::cmd("LRANGE")
                .arg(key)
                .arg(0)
                .arg(-1)
                .query(&mut self.conn)?,
            "set" => redis::cmd("SMEMBERS").arg(key).query(&mut self.conn)?,
            "zset" => redis::cmd("ZRANGE")
                .arg(key)
                .arg(0)
                .arg(-1)
                .arg("WITHSCORES")
                .query(&mut self.conn)?,
            "stream" => redis::cmd("XRANGE")
                .arg(key)
                .arg("-")
                .arg("+")
                .query(&mut self.conn)?,
            "ReJSON-RL" => redis::cmd("JSON.GET").arg(key).query(&mut self.conn)?,
            other => return Ok(Some(format!("({other})"))),
        };
        Ok(Some(render(&kind, &value)))
    }

    /// The commands that write `value` to `key` as a `kind`, replacing
    /// whatever it held and keeping its time to live.
    fn write_value(
        &mut self,
        pipe: &mut redis::Pipeline,
        key: &str,
        kind: &str,
        value: Option<&str>,
        keep_ttl: bool,
    ) -> Result<()> {
        let Some(value) = value else {
            bail!("a Redis value can't be NULL; delete the key instead");
        };
        let ttl: i64 = if keep_ttl {
            redis::cmd("PTTL").arg(key).query(&mut self.conn)?
        } else {
            -1
        };
        let json = || -> Result<serde_json::Value> {
            serde_json::from_str(value)
                .with_context(|| format!("a {kind} value is written as JSON"))
        };
        let text = |value: &serde_json::Value| match value {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        match kind {
            "string" => {
                pipe.cmd("SET").arg(key).arg(value).ignore();
            }
            "hash" => {
                let serde_json::Value::Object(fields) = json()? else {
                    bail!("a hash is written as a JSON object, {{\"field\": \"value\"}}");
                };
                pipe.cmd("DEL").arg(key).ignore();
                if !fields.is_empty() {
                    let cmd = pipe.cmd("HSET").arg(key);
                    for (field, value) in &fields {
                        cmd.arg(field).arg(text(value));
                    }
                    cmd.ignore();
                }
            }
            "list" | "set" => {
                let serde_json::Value::Array(items) = json()? else {
                    bail!("a {kind} is written as a JSON array, [\"a\", \"b\"]");
                };
                pipe.cmd("DEL").arg(key).ignore();
                if !items.is_empty() {
                    let cmd = pipe
                        .cmd(if kind == "list" { "RPUSH" } else { "SADD" })
                        .arg(key);
                    for item in &items {
                        cmd.arg(text(item));
                    }
                    cmd.ignore();
                }
            }
            "zset" => {
                let members = zset_members(&json()?)?;
                pipe.cmd("DEL").arg(key).ignore();
                if !members.is_empty() {
                    let cmd = pipe.cmd("ZADD").arg(key);
                    for (member, score) in &members {
                        cmd.arg(*score).arg(member);
                    }
                    cmd.ignore();
                }
            }
            "ReJSON-RL" => {
                json()?;
                pipe.cmd("JSON.SET").arg(key).arg("$").arg(value).ignore();
            }
            other => bail!("values of type {other} can't be edited here; use a command"),
        }
        if ttl > 0 {
            pipe.cmd("PEXPIRE").arg(key).arg(ttl).ignore();
        }
        Ok(())
    }
}

impl Connection for RedisConnection {
    fn kind(&self) -> DriverKind {
        DriverKind::Redis
    }

    fn describe(&self) -> String {
        self.description.clone()
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        let client_id = self.client_id?;
        Some(Arc::new(RedisCanceller {
            info: self.info.clone(),
            client_id,
        }))
    }

    /// Every database with keys, and the one connected to.
    fn relations(&mut self) -> Result<Vec<Relation>> {
        let keyspace: String = redis::cmd("INFO").arg("keyspace").query(&mut self.conn)?;
        let mut dbs: Vec<i64> = keyspace
            .lines()
            .filter_map(|line| line.strip_prefix("db")?.split_once(':'))
            .filter_map(|(db, _)| db.parse().ok())
            .collect();
        if !dbs.contains(&self.db) {
            dbs.push(self.db);
        }
        dbs.sort_unstable();
        Ok(dbs
            .into_iter()
            .map(|db| Relation {
                schema: None,
                name: format!("db{db}"),
                kind: RelationKind::Table,
            })
            .collect())
    }

    fn stream(&mut self, text: &str, sink: &mut dyn RowSink) -> Result<()> {
        let commands = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with("//"))
            .map(split_args)
            .collect::<Result<Vec<_>>>()?;
        for args in commands {
            let name = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
            if STREAMING.contains(&name.as_str()) {
                bail!("{name} streams replies without end, which can't be shown here");
            }
            if self.read_only && self.writes(&name)? {
                bail!("{name} writes, and this connection is read-only");
            }
            let db = self.db;
            self.select(db)?;
            let mut cmd = Cmd::new();
            for arg in &args {
                cmd.arg(arg.as_slice());
            }
            let reply: Value = cmd.query(&mut self.conn).map_err(server_error)?;
            if name == "SELECT"
                && let Some(db) = args.get(1).and_then(|a| std::str::from_utf8(a).ok())
            {
                self.db = db.parse().unwrap_or(self.db);
                self.selected = self.db;
            }
            if name == "FLUSHDB" || name == "FLUSHALL" || name == "SWAPDB" {
                self.scan = None;
            }
            reply_rows(&reply, sink)?;
        }
        Ok(())
    }

    fn structure(&mut self, _: &Relation) -> Result<TableStructure> {
        let column = |name: &str, data_type: &str, nullable: bool, primary_key: bool| ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            default: None,
            primary_key,
        };
        Ok(TableStructure {
            columns: vec![
                column("key", "string", false, true),
                column(
                    "type",
                    "string, hash, list, set, zset, stream",
                    false,
                    false,
                ),
                column("ttl", "seconds; NULL never expires", true, false),
                column("value", "text, or JSON for collections", false, false),
            ],
            indexes: vec![IndexInfo {
                partial: false,
                name: "key".into(),
                columns: vec!["key".into()],
                unique: true,
                primary: true,
            }],
            foreign_keys: Vec::new(),
        })
    }

    fn fetch_page(&mut self, relation: &Relation, page: &PageRequest) -> Result<QueryResult> {
        let started = std::time::Instant::now();
        let db = relation_db(relation)?;
        self.select(db)?;
        let mut collect = super::Collect::new(super::Limits {
            cell_bytes: page.cell_bytes,
            ..super::Limits::default()
        });
        collect.columns(vec![
            "key".into(),
            "type".into(),
            "ttl".into(),
            "value".into(),
        ]);
        // A page shorter than asked for is how the grid knows it has every
        // key, so keys deleted since the scan found them are made up for.
        let mut keys = self.next_keys(db, page)?;
        let mut shown = 0;
        loop {
            let asked = keys.len();
            shown += self.describe_keys(&keys, &page.filters, &mut collect)?;
            let wanted = page.limit as usize;
            if shown >= wanted || asked == 0 || self.scan.as_ref().is_some_and(Scan::is_done) {
                break;
            }
            keys = self.take_keys(wanted - shown)?;
        }
        let mut result = collect.finish(started.elapsed());
        // Another column's order is the page's own: the server has no index
        // to sort keys by type or value.
        if let Some((column, direction)) = &page.order_by
            && let Some(col) = result.columns.iter().position(|c| c == column)
            && column != "key"
        {
            result.rows.sort_by(|a, b| {
                let ordering = a.get(col).cmp(&b.get(col));
                match direction {
                    SortDirection::Ascending => ordering,
                    SortDirection::Descending => ordering.reverse(),
                }
            });
        }
        Ok(result)
    }

    fn fetch_value(
        &mut self,
        relation: &Relation,
        key: &[super::ColumnValue],
        column: &str,
    ) -> Result<Option<String>> {
        let db = relation_db(relation)?;
        self.select(db)?;
        let Some((_, Some(key))) = key.iter().find(|(name, _)| name == "key") else {
            bail!("no key to find the value by");
        };
        match column {
            "value" => self.whole_value(key),
            "key" => Ok(Some(key.clone())),
            _ => bail!("only values are cut short"),
        }
    }

    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64> {
        if self.read_only {
            bail!("this connection is read-only");
        }
        let db = relation_db(relation)?;
        self.select(db)?;
        self.scan = None;
        let value_of = |values: &[super::ColumnValue], column: &str| {
            values
                .iter()
                .find(|(name, _)| name == column)
                .map(|(_, value)| value.clone())
        };
        // Every check and read happens first; the writes then go in one
        // MULTI, so a change applies whole or not at all.
        let mut pipe = redis::pipe();
        pipe.atomic();
        for change in changes {
            match change {
                RowChange::Update { key, values, .. } => {
                    let Some(Some(key)) = value_of(key, "key") else {
                        bail!("no key to find the row by");
                    };
                    let kind: String = redis::cmd("TYPE").arg(&key).query(&mut self.conn)?;
                    if kind == "none" {
                        bail!("the key {key} is gone; reload and try again");
                    }
                    if let Some(new_kind) = value_of(values, "type")
                        && new_kind.as_deref() != Some(kind.as_str())
                    {
                        bail!("a key's type can't be changed; write a new key instead");
                    }
                    if let Some(value) = value_of(values, "value") {
                        self.write_value(&mut pipe, &key, &kind, value.as_deref(), true)?;
                    }
                    if let Some(ttl) = value_of(values, "ttl") {
                        expire(&mut pipe, &key, ttl.as_deref())?;
                    }
                    if let Some(new_key) = value_of(values, "key") {
                        let Some(new_key) = new_key.filter(|k| !k.is_empty()) else {
                            bail!("a key needs a name");
                        };
                        if new_key != key {
                            let exists: bool =
                                redis::cmd("EXISTS").arg(&new_key).query(&mut self.conn)?;
                            if exists {
                                bail!("a key named {new_key} already exists");
                            }
                            pipe.cmd("RENAME").arg(&key).arg(&new_key).ignore();
                        }
                    }
                }
                RowChange::Insert { values } => {
                    let Some(Some(key)) = value_of(values, "key")
                        .filter(|k| k.as_ref().is_some_and(|k| !k.is_empty()))
                    else {
                        bail!("a new key needs a name");
                    };
                    let exists: bool = redis::cmd("EXISTS").arg(&key).query(&mut self.conn)?;
                    if exists {
                        bail!("a key named {key} already exists");
                    }
                    let kind = value_of(values, "type")
                        .flatten()
                        .filter(|k| !k.is_empty())
                        .unwrap_or_else(|| "string".into());
                    let value = value_of(values, "value").flatten().unwrap_or_default();
                    self.write_value(&mut pipe, &key, &kind, Some(&value), false)?;
                    if let Some(ttl) = value_of(values, "ttl") {
                        expire(&mut pipe, &key, ttl.as_deref())?;
                    }
                }
                RowChange::Delete { key, .. } => {
                    let Some(Some(key)) = value_of(key, "key") else {
                        bail!("no key to find the row by");
                    };
                    pipe.cmd("UNLINK").arg(&key).ignore();
                }
            }
        }
        pipe.query::<()>(&mut self.conn).map_err(server_error)?;
        Ok(changes.len() as u64)
    }
}

/// An error as `redis-cli` shows it, `ERR unknown command …`, rather than
/// the crate's longer form; and a cancelled command as just that.
fn server_error(error: redis::RedisError) -> anyhow::Error {
    match (error.code(), error.detail()) {
        (Some("UNBLOCKED"), _) => anyhow::anyhow!("Cancelled"),
        (Some(code), Some(detail)) => anyhow::anyhow!("{code} {detail}"),
        (Some(code), None) => anyhow::anyhow!("{code}"),
        _ => error.into(),
    }
}

/// What a page's filters ask the server for: a `MATCH` pattern from the
/// key's, and a `TYPE` from an exact type. Every filter is checked on the
/// rows as well, so this only narrows what is read.
fn scan_filters(page: &PageRequest) -> (String, Option<String>) {
    let glob = |text: &str| {
        text.chars()
            .flat_map(|c| match c {
                '*' | '?' | '[' | ']' | '\\' => vec!['\\', c],
                c => vec![c],
            })
            .collect::<String>()
    };
    let mut pattern = "*".to_string();
    let mut kind = None;
    for filter in &page.filters {
        match (filter.column.as_str(), filter.op) {
            ("key", FilterOp::Eq) => pattern = glob(&filter.value),
            ("key", FilterOp::StartsWith) => pattern = format!("{}*", glob(&filter.value)),
            ("key", FilterOp::EndsWith) => pattern = format!("*{}", glob(&filter.value)),
            ("key", FilterOp::Contains) => pattern = format!("*{}*", glob(&filter.value)),
            ("type", FilterOp::Eq) => kind = Some(filter.value.trim().to_string()),
            _ => {}
        }
    }
    // A condition is a glob pattern for the key, as `SCAN MATCH` takes.
    if let Some(condition) = page
        .condition
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        pattern = condition.to_string();
    }
    (pattern, kind)
}

/// `EXPIRE` for a number of seconds, or `PERSIST` for NULL.
fn expire(pipe: &mut redis::Pipeline, key: &str, ttl: Option<&str>) -> Result<()> {
    match ttl.map(str::trim).filter(|t| !t.is_empty()) {
        None => {
            pipe.cmd("PERSIST").arg(key).ignore();
        }
        Some(seconds) => {
            let seconds: i64 = seconds
                .parse()
                .ok()
                .filter(|s| *s > 0)
                .with_context(|| format!("a ttl is a number of seconds, not {seconds}"))?;
            pipe.cmd("EXPIRE").arg(key).arg(seconds).ignore();
        }
    }
    Ok(())
}

/// A sorted set's members and scores, from `[["a", 1], …]` or `{"a": 1}`.
fn zset_members(value: &serde_json::Value) -> Result<Vec<(String, f64)>> {
    let score = |value: &serde_json::Value| {
        value
            .as_f64()
            .or_else(|| value.as_str()?.parse().ok())
            .context("a sorted set's scores are numbers")
    };
    let name = |value: &serde_json::Value| match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    match value {
        serde_json::Value::Object(members) => members
            .iter()
            .map(|(member, value)| Ok((member.clone(), score(value)?)))
            .collect(),
        serde_json::Value::Array(pairs) => pairs
            .iter()
            .map(|pair| match pair.as_array().map(Vec::as_slice) {
                Some([member, value]) => Ok((name(member), score(value)?)),
                _ => bail!("a sorted set is written as [[\"member\", score], …]"),
            })
            .collect(),
        _ => bail!("a sorted set is written as [[\"member\", score], …]"),
    }
}

/// The database number a relation stands for: `db3` is 3.
fn relation_db(relation: &Relation) -> Result<i64> {
    relation
        .name
        .strip_prefix("db")
        .and_then(|n| n.parse().ok())
        .with_context(|| format!("{} isn't a Redis database", relation.name))
}

/// The database field: empty for 0, or a number, with or without `db`.
fn parse_db(text: &str) -> Result<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    text.strip_prefix("db")
        .unwrap_or(text)
        .parse()
        .with_context(|| format!("a Redis database is a number, such as 0, not {text}"))
}

/// `Redis 7.2.4` or `Valkey 8.0.1`, from `INFO server`.
fn server_name(conn: &mut redis::Connection) -> String {
    let info: String = redis::cmd("INFO")
        .arg("server")
        .query(conn)
        .unwrap_or_default();
    let field = |name: &str| {
        info.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim)
    };
    if let Some(version) = field("valkey_version") {
        return format!("Valkey {version}");
    }
    if let Some(version) = field("dragonfly_version") {
        return format!("Dragonfly {}", version.trim_start_matches('v'));
    }
    match field("redis_version") {
        Some(version) => format!("Redis {version}"),
        None => "Redis".into(),
    }
}

/// The commands that read a value's first items, and how many replies they
/// give, which `preview` reads back.
fn preview_commands(pipe: &mut redis::Pipeline, key: &[u8], kind: &str, cell_limit: usize) {
    let items = PREVIEW_ITEMS;
    match kind {
        "string" => {
            // One byte past what a cell keeps, so a longer value shows as cut.
            let end = cell_limit.min(i64::MAX as usize / 2) as i64;
            pipe.cmd("STRLEN")
                .arg(key)
                .cmd("GETRANGE")
                .arg(key)
                .arg(0)
                .arg(end);
        }
        "hash" => {
            pipe.cmd("HLEN")
                .arg(key)
                .cmd("HSCAN")
                .arg(key)
                .arg(0)
                .arg("COUNT")
                .arg(items);
        }
        "list" => {
            pipe.cmd("LLEN")
                .arg(key)
                .cmd("LRANGE")
                .arg(key)
                .arg(0)
                .arg(items - 1);
        }
        "set" => {
            pipe.cmd("SCARD")
                .arg(key)
                .cmd("SSCAN")
                .arg(key)
                .arg(0)
                .arg("COUNT")
                .arg(items);
        }
        "zset" => {
            pipe.cmd("ZCARD")
                .arg(key)
                .cmd("ZRANGE")
                .arg(key)
                .arg(0)
                .arg(items - 1)
                .arg("WITHSCORES");
        }
        "stream" => {
            pipe.cmd("XLEN")
                .arg(key)
                .cmd("XRANGE")
                .arg(key)
                .arg("-")
                .arg("+")
                .arg("COUNT")
                .arg(PREVIEW_ENTRIES);
        }
        "ReJSON-RL" => {
            pipe.cmd("JSON.GET").arg(key);
        }
        _ => {}
    }
}

fn preview_reply_count(kind: &str) -> usize {
    match kind {
        "string" | "hash" | "list" | "set" | "zset" | "stream" => 2,
        "ReJSON-RL" => 1,
        _ => 0,
    }
}

enum Preview {
    Whole(String),
    /// The first items of a longer value.
    Part(String),
}

fn preview(kind: &str, replies: &[Value]) -> Preview {
    let total = match replies.first() {
        Some(Value::Int(n)) => *n as usize,
        _ => 0,
    };
    match (kind, replies) {
        ("string", [_, value]) => Preview::Whole(scalar(value).unwrap_or_default()),
        ("hash" | "set", [_, Value::Array(scan)]) if scan.len() == 2 => {
            // `HSCAN` and `SSCAN` reply with a cursor and the items.
            let items = &scan[1];
            let shown = match items {
                Value::Array(items) | Value::Set(items) => items.len(),
                Value::Map(pairs) => pairs.len(),
                _ => 0,
            };
            let shown = if kind == "hash" && matches!(items, Value::Array(_)) {
                shown / 2
            } else {
                shown
            };
            let text = render(kind, items);
            if shown < total {
                Preview::Part(text)
            } else {
                Preview::Whole(text)
            }
        }
        ("list" | "zset" | "stream", [_, items]) => {
            let shown = match items {
                Value::Array(items) => items.len(),
                Value::Map(pairs) => pairs.len(),
                _ => 0,
            };
            // ZRANGE WITHSCORES over RESP2 is flat: member, score, member, …
            let shown = if kind == "zset" && items_are_flat(items) {
                shown / 2
            } else {
                shown
            };
            let text = render(kind, items);
            if shown < total {
                Preview::Part(text)
            } else {
                Preview::Whole(text)
            }
        }
        ("ReJSON-RL", [value]) => Preview::Whole(scalar(value).unwrap_or_default()),
        (other, _) => Preview::Whole(format!("({other})")),
    }
}

fn items_are_flat(items: &Value) -> bool {
    match items {
        Value::Array(items) => !items.iter().any(|i| matches!(i, Value::Array(_))),
        _ => false,
    }
}

/// A value as its cell shows it: text for a string, JSON for the rest.
fn render(kind: &str, value: &Value) -> String {
    match (kind, value) {
        ("string" | "ReJSON-RL", value) => scalar(value).unwrap_or_default(),
        ("hash", Value::Array(flat)) => {
            let object: serde_json::Map<String, serde_json::Value> = flat
                .chunks(2)
                .map(|pair| {
                    (
                        scalar(&pair[0]).unwrap_or_default(),
                        pair.get(1).map_or(serde_json::Value::Null, to_json),
                    )
                })
                .collect();
            serde_json::Value::Object(object).to_string()
        }
        ("zset", Value::Array(items)) if items_are_flat(value) => {
            let pairs: Vec<serde_json::Value> = items
                .chunks(2)
                .map(|pair| {
                    let score = pair
                        .get(1)
                        .and_then(scalar)
                        .and_then(|s| s.parse::<f64>().ok());
                    json!([scalar(&pair[0]), score])
                })
                .collect();
            serde_json::Value::Array(pairs).to_string()
        }
        ("stream", Value::Array(entries)) => {
            let entries: Vec<serde_json::Value> = entries
                .iter()
                .map(|entry| match entry {
                    Value::Array(parts) if parts.len() == 2 => {
                        let fields = render("hash", &parts[1]);
                        json!({
                            "id": scalar(&parts[0]),
                            "fields": serde_json::from_str::<serde_json::Value>(&fields)
                                .unwrap_or_default(),
                        })
                    }
                    other => to_json(other),
                })
                .collect();
            serde_json::Value::Array(entries).to_string()
        }
        (_, value) => to_json(value).to_string(),
    }
}

/// A reply as JSON, with maps as objects and binary text escaped.
fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Nil => serde_json::Value::Null,
        Value::Int(n) => json!(n),
        Value::Double(f) => json!(f),
        Value::Boolean(b) => json!(b),
        Value::Array(items) | Value::Set(items) => items.iter().map(to_json).collect(),
        Value::Push { data, .. } => data.iter().map(to_json).collect(),
        Value::Map(pairs) => serde_json::Value::Object(
            pairs
                .iter()
                .map(|(k, v)| (scalar(k).unwrap_or_default(), to_json(v)))
                .collect(),
        ),
        Value::Attribute { data, .. } => to_json(data),
        other => scalar(other).map_or(serde_json::Value::Null, serde_json::Value::String),
    }
}

/// A single reply as text, `None` for nil. Nested replies come back as JSON.
fn scalar(value: &Value) -> Option<String> {
    Some(match value {
        Value::Nil => return None,
        Value::Int(n) => n.to_string(),
        Value::BulkString(bytes) => display(bytes),
        Value::SimpleString(text) => text.clone(),
        Value::Okay => "OK".into(),
        Value::Double(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::VerbatimString { text, .. } => text.clone(),
        Value::BigNumber(digits) => display(digits),
        Value::ServerError(error) => format!(
            "(error) {} {}",
            error.code(),
            error.details().unwrap_or_default()
        ),
        Value::Attribute { data, .. } => return scalar(data),
        nested => to_json(nested).to_string(),
    })
}

/// Bytes as text, with what isn't UTF-8 escaped as `redis-cli` does,
/// `\xff`. A string cut at a byte limit keeps its last whole character.
fn display(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        // Cut inside a character: what comes before it is still text.
        Err(error) if error.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned()
        }
        Err(_) => bytes
            .iter()
            .map(|&b| match b {
                b'\\' => "\\\\".to_string(),
                0x20..=0x7e => (b as char).to_string(),
                b'\n' => "\\n".into(),
                b'\r' => "\\r".into(),
                b'\t' => "\\t".into(),
                b => format!("\\x{b:02x}"),
            })
            .collect(),
    }
}

/// Shows a command's reply as rows: a single value as one row, a map as
/// field and value, and an array as a row per item.
fn reply_rows(reply: &Value, sink: &mut dyn RowSink) -> Result<()> {
    let mut builder = RowBuilder::new(sink.cell_limit());
    match reply {
        Value::ServerError(error) => {
            bail!("{} {}", error.code(), error.details().unwrap_or_default())
        }
        Value::Map(pairs) => {
            sink.columns(vec!["field".into(), "value".into()]);
            for (field, value) in pairs {
                builder.push(scalar(field).as_deref());
                builder.push(scalar(value).as_deref());
                if !sink.row(builder.finish()) {
                    break;
                }
            }
        }
        Value::Array(items) | Value::Set(items) => {
            // Pairs and tuples, such as ZRANGE … WITHSCORES over RESP3,
            // get a column for each part.
            let width = match items.first() {
                Some(Value::Array(first)) if (2..=8).contains(&first.len()) => items
                    .iter()
                    .all(|item| matches!(item, Value::Array(parts) if parts.len() == first.len()))
                    .then_some(first.len()),
                _ => None,
            };
            let mut columns = vec!["#".to_string()];
            match width {
                Some(width) => columns.extend((1..=width).map(|n| n.to_string())),
                None => columns.push("value".into()),
            }
            sink.columns(columns);
            for (ix, item) in items.iter().enumerate() {
                builder.push(Some(&(ix + 1).to_string()));
                match (width, item) {
                    (Some(_), Value::Array(parts)) => {
                        for part in parts {
                            builder.push(scalar(part).as_deref());
                        }
                    }
                    _ => builder.push(scalar(item).as_deref()),
                }
                if !sink.row(builder.finish()) {
                    break;
                }
            }
        }
        value => {
            sink.columns(vec!["result".into()]);
            builder.push(scalar(value).as_deref());
            sink.row(builder.finish());
        }
    }
    Ok(())
}

/// Splits a command line into arguments the way `redis-cli` does: spaces
/// separate them, double quotes take `\n`, `\"` and `\xff` escapes, and
/// single quotes take their text as it is.
fn split_args(line: &str) -> Result<Vec<Vec<u8>>> {
    let mut args = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let Some(&first) = chars.peek() else {
            break;
        };
        let mut arg = Vec::new();
        let mut utf8 = [0; 4];
        match first {
            '"' => {
                chars.next();
                loop {
                    match chars.next() {
                        None => bail!("unclosed quote in: {line}"),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some('n') => arg.push(b'\n'),
                            Some('r') => arg.push(b'\r'),
                            Some('t') => arg.push(b'\t'),
                            Some('x') => {
                                let hex: String = chars.by_ref().take(2).collect();
                                let byte = u8::from_str_radix(&hex, 16)
                                    .with_context(|| format!("bad escape \\x{hex} in: {line}"))?;
                                arg.push(byte);
                            }
                            Some(c) => arg.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes()),
                            None => bail!("unclosed quote in: {line}"),
                        },
                        Some(c) => arg.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes()),
                    }
                }
            }
            '\'' => {
                chars.next();
                loop {
                    match chars.next() {
                        None => bail!("unclosed quote in: {line}"),
                        Some('\'') => break,
                        Some('\\') if chars.peek() == Some(&'\'') => {
                            chars.next();
                            arg.push(b'\'');
                        }
                        Some(c) => arg.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes()),
                    }
                }
            }
            _ => {
                while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
                    arg.extend_from_slice(c.encode_utf8(&mut utf8).as_bytes());
                }
            }
        }
        args.push(arg);
    }
    if args.is_empty() {
        bail!("an empty command");
    }
    Ok(args)
}
