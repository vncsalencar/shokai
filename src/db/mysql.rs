use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use mysql::consts::CapabilityFlags;
use mysql::prelude::Queryable as _;
use mysql::{ClientIdentity, Conn, Opts, OptsBuilder, SslOpts, TxOpts, Value};

use super::params::{UrlParts, split_host_port, split_url};
use super::{
    Accent, Canceller, ColumnInfo, ColumnValue, ConnectParams, Connection, DriverInfo, DriverKind,
    ForeignKey, IndexInfo, Match, Relation, RelationKind, RowBuilder, RowChange, RowSink, SslMode,
    Supports, TableStructure, check_one, qualified_name, split_statements,
};

pub struct MysqlConnection {
    conn: Conn,
    description: String,
    /// What the connection was opened with, so a cancel can open another.
    opts: Opts,
}

/// MySQL has no cancel message; `KILL QUERY` from a second connection is how
/// every client does it.
struct MysqlCanceller {
    opts: Opts,
    connection_id: u32,
}

impl Canceller for MysqlCanceller {
    fn cancel(&self) -> Result<()> {
        let mut conn = Conn::new(self.opts.clone()).context("couldn't cancel the query")?;
        conn.query_drop(format!("KILL QUERY {}", self.connection_id))
            .context("couldn't cancel the query")
    }
}

pub const INFO: DriverInfo = DriverInfo {
    id: "mysql",
    label: "MySQL",
    short: "My",
    accent: Accent::Yellow,
    default_port: Some(3306),
    default_ssl: SslMode::Prefer,
    file: false,
    sql: true,
    supports: Supports::SERVER,
    example_query: "SELECT * FROM …",
    database_hint: "Database (optional: every database is listed)",
    url_example: "mysql://user:password@host:3306/db",
    options_help: "connect_timeout=10 · init=SET time_zone = '+00:00'",
    parse_url,
    connect,
    quote_ident: |ident| format!("`{}`", ident.replace('`', "``")),
    // Hex with a character set introducer: no escaping at all, so
    // `NO_BACKSLASH_ESCAPES` and friends can't change its meaning.
    quote_literal: |value| {
        let hex: String = value.bytes().map(|b| format!("{b:02x}")).collect();
        format!("_utf8mb4 X'{hex}'")
    },
    text_expr: |column| format!("CAST({column} AS CHAR)"),
    // Backslash is LIKE's escape by default, and a backslash in a literal
    // would need doubling, so no ESCAPE clause.
    ilike: |text, pattern| format!("LOWER({text}) LIKE LOWER({pattern})"),
    row_id: None,
    edit_by_all_columns: true,
};

fn connect(params: &ConnectParams) -> Result<Box<dyn Connection>> {
    Ok(Box::new(MysqlConnection::open(params)?))
}

/// `mysql://` and `mariadb://` URLs, and Go's `user:pass@tcp(host:3306)/db`.
fn parse_url(target: &str) -> Option<Result<ConnectParams>> {
    if let Some(rest) = target
        .strip_prefix("mysql://")
        .or_else(|| target.strip_prefix("mariadb://"))
        .or_else(|| target.strip_prefix("mysql2://"))
    {
        return Some(parse_uri(rest));
    }
    if !target.contains("://")
        && (target.contains("@tcp(")
            || target.contains("@unix(")
            || target.starts_with("tcp(")
            || target.starts_with("unix("))
    {
        return Some(parse_go_dsn(target));
    }
    None
}

fn parse_uri(rest: &str) -> Result<ConnectParams> {
    let parts = split_url(rest)?;
    let mut params = ConnectParams::new(DriverKind::Mysql);
    parts.apply(&mut params);
    apply_query(&mut params, &parts);
    Ok(params)
}

/// The TLS settings the many MySQL clients each spell their own way.
fn apply_query(params: &mut ConnectParams, parts: &UrlParts) {
    parts.apply_tls(params);
    // Prisma and PlanetScale: `sslaccept=strict` verifies.
    match parts.param(&["sslaccept"]) {
        Some("strict") => params.ssl = SslMode::VerifyFull,
        Some("accept_invalid_certs") => params.ssl = SslMode::Require,
        _ => {}
    }
    // Node: `ssl={"rejectUnauthorized":true}`, or `ssl=true`.
    if let Some(ssl) = parts.param(&["ssl"]) {
        params.ssl = if ssl.contains("rejectUnauthorized\":false") {
            SslMode::Require
        } else if ssl.starts_with('{') {
            SslMode::VerifyFull
        } else {
            SslMode::from_name(ssl).unwrap_or(params.ssl)
        };
    }
    // Go: `tls=true`, `tls=skip-verify`, `tls=preferred`.
    if let Some(tls) = parts.param(&["tls"]) {
        params.ssl = match tls {
            "true" => SslMode::VerifyFull,
            other => SslMode::from_name(other).unwrap_or(params.ssl),
        };
    }
    // JDBC: `useSSL=true&verifyServerCertificate=false`.
    if parts.param(&["useSSL", "requireSSL"]) == Some("true") {
        params.ssl = match parts.param(&["verifyServerCertificate"]) {
            Some("false") => SslMode::Require,
            _ => SslMode::VerifyFull,
        };
    }
    if let Some(socket) = parts.param(&["socket", "unix_socket"]) {
        params.socket = socket.to_string();
    }
}

/// Go's DSN: `[user[:password]@][tcp(host:port)|unix(/path)]/db[?params]`.
fn parse_go_dsn(text: &str) -> Result<ConnectParams> {
    let mut params = ConnectParams::new(DriverKind::Mysql);
    let (text, query) = text.split_once('?').unwrap_or((text, ""));
    let at = text.find("@tcp(").or_else(|| text.find("@unix("));
    let (credentials, rest) = match at {
        Some(at) => (&text[..at], &text[at + 1..]),
        None => ("", text),
    };
    if !credentials.is_empty() {
        let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
        params.user = user.to_string();
        params.password = password.to_string();
    }
    let (address, database) = rest.rsplit_once('/').unwrap_or((rest, ""));
    params.database = database.to_string();
    if let Some(inner) = address
        .strip_prefix("tcp(")
        .and_then(|a| a.strip_suffix(')'))
    {
        let (host, port) = split_host_port(inner)?;
        if !host.is_empty() {
            params.host = host;
        }
        if port.is_some() {
            params.port = port;
        }
    } else if let Some(path) = address
        .strip_prefix("unix(")
        .and_then(|a| a.strip_suffix(')'))
    {
        params.socket = path.to_string();
    } else if !address.is_empty() {
        bail!("not a MySQL address: {address}");
    }
    let parts = split_url(&format!("x?{query}"))?;
    apply_query(&mut params, &parts);
    parts.apply_timeout(&mut params);
    Ok(params)
}

impl MysqlConnection {
    pub fn open(params: &ConnectParams) -> Result<Self> {
        let opts = |ssl: Option<SslOpts>| {
            let builder = OptsBuilder::new()
                .user(Some(params.user.clone()).filter(|u| !u.is_empty()))
                .pass(Some(params.password.clone()).filter(|p| !p.is_empty()))
                .db_name(Some(params.database.clone()).filter(|d| !d.is_empty()))
                .tcp_connect_timeout(Some(params.connect_timeout()))
                // Count rows an UPDATE matched rather than changed, so writing
                // a value a cell already holds is not taken for a conflict.
                .additional_capabilities(CapabilityFlags::CLIENT_FOUND_ROWS)
                .ssl_opts(ssl);
            if params.socket.is_empty() {
                let (host, port) = params.first_host();
                builder
                    .ip_or_hostname(Some(host))
                    .tcp_port(port.unwrap_or(3306))
                    // Connect where the user said to. The crate would otherwise
                    // switch local connections to the server's socket, dropping
                    // TLS and authenticating as a different account.
                    .prefer_socket(false)
            } else {
                builder.socket(Some(params.socket.clone()))
            }
        };
        let files = |ssl: SslOpts| {
            let ssl = match params.tls.ca.as_str() {
                "" => ssl,
                ca => ssl.with_root_cert_path(Some(std::path::PathBuf::from(ca))),
            };
            if params.tls.cert.is_empty() {
                ssl
            } else {
                ssl.with_client_identity(Some(ClientIdentity::new(
                    std::path::PathBuf::from(&params.tls.cert),
                    std::path::PathBuf::from(&params.tls.key),
                )))
            }
        };
        let unverified = files(
            SslOpts::default()
                .with_danger_accept_invalid_certs(true)
                .with_danger_skip_domain_validation(true),
        );
        // The crate can't check the certificate against another name than
        // where it connects, so through a tunnel `verify-full` checks the
        // chain only, like `verify-ca`.
        let chain_only = files(SslOpts::default().with_danger_skip_domain_validation(true));
        let verified = if params.tls_host.is_empty() {
            files(SslOpts::default())
        } else {
            chain_only.clone()
        };
        let connect = |ssl: Option<SslOpts>| {
            let opts = Opts::from(opts(ssl));
            Conn::new(opts.clone()).map(|conn| (conn, opts))
        };
        let (mut conn, opts) = match params.ssl {
            SslMode::Disable => connect(None),
            SslMode::Require => connect(Some(unverified)),
            SslMode::VerifyCa => connect(Some(chain_only)),
            SslMode::VerifyFull => connect(Some(verified)),
            // The crate has no "prefer", so fall back to a plain connection
            // when TLS fails, and report the TLS error if both do.
            SslMode::Prefer => {
                connect(Some(unverified)).or_else(|error| connect(None).map_err(|_| error))
            }
        }
        .context("could not connect")?;
        if params.read_only {
            conn.query_drop("SET SESSION TRANSACTION READ ONLY")
                .context("couldn't make the session read-only")?;
        }

        let database = if params.database.is_empty() {
            "(no database)"
        } else {
            &params.database
        };
        let host = if !params.tls_host.is_empty() {
            params.tls_host.clone()
        } else if !params.socket.is_empty() {
            "socket".into()
        } else {
            params.first_host().0
        };
        Ok(Self {
            conn,
            description: format!("{database} @ {host}"),
            opts,
        })
    }
}

impl Connection for MysqlConnection {
    fn kind(&self) -> DriverKind {
        DriverKind::Mysql
    }

    fn describe(&self) -> String {
        self.description.clone()
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        Some(Arc::new(MysqlCanceller {
            opts: self.opts.clone(),
            connection_id: self.conn.connection_id(),
        }))
    }

    /// Every database's tables, views, routines and triggers, each database
    /// a schema: MySQL's databases are what other engines call schemas, and
    /// one connection reaches them all. The current database comes first.
    fn relations(&mut self) -> Result<Vec<Relation>> {
        let rows: Vec<(Value, Value, Value)> = self.conn.query(
            "SELECT * FROM (
             SELECT TABLE_SCHEMA AS s, TABLE_NAME AS n, TABLE_TYPE AS k FROM information_schema.TABLES
             WHERE TABLE_SCHEMA NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys')
             UNION ALL
             SELECT ROUTINE_SCHEMA, ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES
             WHERE ROUTINE_SCHEMA NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys')
             UNION ALL
             SELECT TRIGGER_SCHEMA, TRIGGER_NAME, 'TRIGGER' FROM information_schema.TRIGGERS
             WHERE TRIGGER_SCHEMA NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys')
             ) r
             ORDER BY s = DATABASE() DESC, s, n",
        )?;
        Ok(rows
            .iter()
            .map(|(schema, name, kind)| Relation {
                schema: text(schema),
                name: text(name).unwrap_or_default(),
                kind: match text(kind).as_deref() {
                    Some("VIEW" | "SYSTEM VIEW") => RelationKind::View,
                    Some("FUNCTION") => RelationKind::Function,
                    Some("PROCEDURE") => RelationKind::Procedure,
                    Some("TRIGGER") => RelationKind::Trigger,
                    _ => RelationKind::Table,
                },
            })
            .collect())
    }

    fn definition(&mut self, relation: &Relation) -> Result<String> {
        let name = qualified_name(DriverKind::Mysql, relation);
        let (statement, column) = match relation.kind {
            RelationKind::View => ("VIEW", 1),
            RelationKind::Function => ("FUNCTION", 2),
            RelationKind::Procedure => ("PROCEDURE", 2),
            RelationKind::Trigger => ("TRIGGER", 2),
            _ => ("TABLE", 1),
        };
        let row: Option<mysql::Row> = self
            .conn
            .query_first(format!("SHOW CREATE {statement} {name}"))?;
        let row = row.context("the server returned no definition")?;
        Ok(row
            .as_ref(column)
            .and_then(text)
            .unwrap_or_default()
            .trim_end()
            .to_string()
            + ";")
    }

    /// Runs through the text protocol, where the server formats every value,
    /// handing rows to the sink as they are read off the socket.
    ///
    /// When the sink wants no more, a single statement is killed on the
    /// server so it stops sending; the rest of a batch would be skipped by
    /// that, so a batch is read to the end without keeping anything.
    fn stream(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()> {
        let can_stop = split_statements(sql).len() <= 1;
        let canceller = self.canceller();
        let mut builder = RowBuilder::new(sink.cell_limit());
        let mut stopped = false;
        let mut sets = self.conn.query_iter(sql)?;
        while let Some(set) = sets.iter() {
            let columns: Vec<String> = set
                .columns()
                .as_ref()
                .iter()
                .map(|c| c.name_str().into_owned())
                .collect();
            if columns.is_empty() {
                sink.affected(set.affected_rows());
                continue;
            }
            sink.columns(columns);
            let mut wanted = true;
            for row in set {
                let row = match row {
                    Ok(row) => row,
                    // The KILL this stream sent itself.
                    Err(_) if stopped => break,
                    Err(error) => return Err(error.into()),
                };
                if !wanted {
                    continue;
                }
                for value in row.unwrap() {
                    match value {
                        Value::NULL => builder.push(None),
                        Value::Bytes(bytes) => builder.push_bytes(Some(&bytes)),
                        other => builder.push(text(&other).as_deref()),
                    }
                }
                if !sink.row(builder.finish()) {
                    wanted = false;
                    if can_stop
                        && !stopped
                        && let Some(canceller) = &canceller
                    {
                        stopped = true;
                        if let Err(error) = canceller.cancel() {
                            tracing::warn!(%error, "couldn't stop the query early");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn structure(&mut self, relation: &Relation) -> Result<TableStructure> {
        let rows: Vec<(Value, Value, Value, Value, Value)> = self.conn.exec(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY
             FROM information_schema.COLUMNS
             WHERE TABLE_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ?
             ORDER BY ORDINAL_POSITION",
            (&relation.schema, &relation.name),
        )?;
        let columns = rows
            .iter()
            .map(|(name, data_type, nullable, default, key)| ColumnInfo {
                name: text(name).unwrap_or_default(),
                data_type: text(data_type).unwrap_or_default(),
                nullable: text(nullable).as_deref() == Some("YES"),
                default: text(default),
                primary_key: text(key).as_deref() == Some("PRI"),
            })
            .collect();

        let rows: Vec<(Value, Value, Value)> = self.conn.exec(
            "SELECT INDEX_NAME, NON_UNIQUE, COLUMN_NAME
             FROM information_schema.STATISTICS
             WHERE TABLE_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ?
             ORDER BY INDEX_NAME <> 'PRIMARY', INDEX_NAME, SEQ_IN_INDEX",
            (&relation.schema, &relation.name),
        )?;
        let mut indexes: Vec<IndexInfo> = Vec::new();
        for (name, non_unique, column) in &rows {
            let name = text(name).unwrap_or_default();
            // Functional indexes have no column name.
            let column = text(column).unwrap_or_else(|| "<expression>".into());
            match indexes.last_mut() {
                Some(index) if index.name == name => index.columns.push(column),
                _ => indexes.push(IndexInfo {
                    primary: name == "PRIMARY",
                    unique: text(non_unique).as_deref() == Some("0"),
                    columns: vec![column],
                    name,
                    // MySQL has no partial indexes.
                    partial: false,
                }),
            }
        }
        let rows: Vec<(Value, Value, Value, Value, Value)> = self.conn.exec(
            "SELECT CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_SCHEMA,
                    REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME
             FROM information_schema.KEY_COLUMN_USAGE
             WHERE TABLE_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ?
               AND REFERENCED_TABLE_NAME IS NOT NULL
             ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION",
            (&relation.schema, &relation.name),
        )?;
        let mut foreign_keys: Vec<ForeignKey> = Vec::new();
        for (name, column, ref_schema, ref_table, ref_column) in &rows {
            let name = text(name).unwrap_or_default();
            let column = text(column).unwrap_or_default();
            let ref_column = text(ref_column).unwrap_or_default();
            match foreign_keys.last_mut() {
                Some(key) if key.name == name => {
                    key.columns.push(column);
                    key.ref_columns.push(ref_column);
                }
                _ => foreign_keys.push(ForeignKey {
                    name,
                    columns: vec![column],
                    ref_schema: text(ref_schema),
                    ref_table: text(ref_table).unwrap_or_default(),
                    ref_columns: vec![ref_column],
                }),
            }
        }
        Ok(TableStructure {
            columns,
            indexes,
            foreign_keys,
        })
    }

    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64> {
        let quote = |ident: &str| DriverKind::Mysql.quote_ident(ident);
        let table = qualified_name(DriverKind::Mysql, relation);
        let by_all_columns = changes.iter().any(|c| match c {
            RowChange::Update { how, .. } | RowChange::Delete { how, .. } => {
                *how == Match::AllColumns
            }
            RowChange::Insert { .. } => false,
        });
        let types = if by_all_columns {
            self.data_types(relation)?
        } else {
            HashMap::new()
        };
        let mut tx = self.conn.start_transaction(TxOpts::default())?;
        let mut changed = 0;
        for change in changes {
            // Matching every column: those that can be compared, and one
            // row of those that match, which must be identical.
            let (key, limit) = match change {
                RowChange::Update { key, how, .. } | RowChange::Delete { key, how, .. }
                    if *how == Match::AllColumns =>
                {
                    let compared = comparable(&types, key);
                    let (filter, params) = key_filter(&compared)?;
                    let matches: Option<u64> = tx.exec_first(
                        format!("SELECT COUNT(*) FROM {table} WHERE {filter}"),
                        params,
                    )?;
                    let matches = matches.unwrap_or(0);
                    if matches > 1 && compared.len() < types.len() {
                        bail!(
                            "{matches} rows have the same values in the columns that can be compared, \
                             so this one can't be told apart; choose key columns for the table"
                        );
                    }
                    (compared, " LIMIT 1")
                }
                RowChange::Update { key, .. } | RowChange::Delete { key, .. } => (key.clone(), ""),
                RowChange::Insert { .. } => (Vec::new(), ""),
            };
            let (sql, params): (String, Vec<Value>) = match change {
                RowChange::Update { values, .. } => {
                    let set = values
                        .iter()
                        .map(|(c, _)| format!("{} = ?", quote(c)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let (filter, key_params) = key_filter(&key)?;
                    let params = values.iter().map(|(_, v)| value(v)).chain(key_params);
                    (
                        format!("UPDATE {table} SET {set} WHERE {filter}{limit}"),
                        params.collect(),
                    )
                }
                RowChange::Insert { values } => {
                    let names = values.iter().map(|(c, _)| quote(c)).collect::<Vec<_>>();
                    let marks = vec!["?"; values.len()].join(", ");
                    (
                        format!(
                            "INSERT INTO {table} ({}) VALUES ({marks})",
                            names.join(", ")
                        ),
                        values.iter().map(|(_, v)| value(v)).collect(),
                    )
                }
                RowChange::Delete { .. } => {
                    let (filter, params) = key_filter(&key)?;
                    (format!("DELETE FROM {table} WHERE {filter}{limit}"), params)
                }
            };
            tx.exec_drop(&sql, params)?;
            let count = tx.affected_rows();
            check_one(change, count)?;
            changed += count;
        }
        tx.commit()?;
        Ok(changed)
    }

    fn comparable(&mut self, relation: &Relation, key: &[ColumnValue]) -> Result<Vec<ColumnValue>> {
        Ok(comparable(&self.data_types(relation)?, key))
    }
}

impl MysqlConnection {
    /// Each column's type, as `information_schema` names it: `int`,
    /// `varchar`, `json`.
    fn data_types(&mut self, relation: &Relation) -> Result<HashMap<String, String>> {
        let rows: Vec<(Value, Value)> = self.conn.exec(
            "SELECT COLUMN_NAME, DATA_TYPE FROM information_schema.COLUMNS
             WHERE TABLE_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ?",
            (&relation.schema, &relation.name),
        )?;
        Ok(rows
            .iter()
            .filter_map(|(name, data_type)| {
                Some((text(name)?, text(data_type)?.to_ascii_lowercase()))
            })
            .collect())
    }
}

/// The values whose text MySQL turns back into the same value. A float's
/// shown digits aren't its stored bits; binary, JSON and spatial values
/// don't compare equal to their text.
fn comparable(types: &HashMap<String, String>, key: &[ColumnValue]) -> Vec<ColumnValue> {
    const UNCOMPARABLE: [&str; 18] = [
        "float",
        "double",
        "real",
        "json",
        "bit",
        "binary",
        "varbinary",
        "tinyblob",
        "blob",
        "mediumblob",
        "longblob",
        "geometry",
        "point",
        "linestring",
        "polygon",
        "multipoint",
        "multilinestring",
        "multipolygon",
    ];
    key.iter()
        .filter(|(column, _)| {
            types.get(column).is_some_and(|t| {
                !UNCOMPARABLE.contains(&t.as_str())
                    && t != "geometrycollection"
                    && t != "geomcollection"
            })
        })
        .cloned()
        .collect()
}

/// `` `a` = ? AND `b` IS NULL ``, and the values for its placeholders.
fn key_filter(key: &[(String, Option<String>)]) -> Result<(String, Vec<Value>)> {
    if key.is_empty() {
        bail!("rows can only be changed in tables with a key");
    }
    let filter = key
        .iter()
        .map(|(c, v)| {
            let column = DriverKind::Mysql.quote_ident(c);
            match v {
                Some(_) => format!("{column} = ?"),
                None => format!("{column} IS NULL"),
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let params = key
        .iter()
        .filter(|(_, v)| v.is_some())
        .map(|(_, v)| value(v));
    Ok((filter, params.collect()))
}

/// A text value for a parameter. The server converts it to the column's type.
fn value(text: &Option<String>) -> Value {
    match text {
        Some(text) => Value::Bytes(text.clone().into_bytes()),
        None => Value::NULL,
    }
}

/// A value as display text. The text protocol sends everything as bytes; the
/// other variants come from prepared statements.
fn text(value: &Value) -> Option<String> {
    match value {
        Value::NULL => None,
        Value::Bytes(bytes) => Some(match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => format!("BLOB ({} bytes)", bytes.len()),
        }),
        Value::Int(i) => Some(i.to_string()),
        Value::UInt(u) => Some(u.to_string()),
        Value::Float(f) => Some(f.to_string()),
        Value::Double(d) => Some(d.to_string()),
        other => Some(other.as_sql(true).trim_matches('\'').to_string()),
    }
}
