use std::collections::HashMap;
use std::pin::pin;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use futures_util::StreamExt as _;
use tokio::runtime::Runtime;
use tokio_postgres::config::SslMode as PgSslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use tokio_postgres::{CancelToken, Client, NoTls, SimpleQueryMessage};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::driver::quote_ident_double;
use super::params::{split_host_port, split_keywords, split_url};
use super::{
    Accent, Canceller, ColumnInfo, ConnectParams, Connection, DriverInfo, DriverKind, ForeignKey,
    IndexInfo, Match, Relation, RelationKind, RowBuilder, RowChange, RowSink, SslMode, Supports,
    TableStructure, check_one, qualified_name, split_statements,
};

/// The async client, driven by a runtime of its own. Every call blocks on
/// that runtime, which is also what runs the connection's I/O, so nothing
/// moves between calls; the connection's thread is the only one using it.
pub struct PostgresConnection {
    runtime: Runtime,
    client: Client,
    description: String,
    /// The TLS the connection was opened with, which a cancel request needs
    /// to reach the server the same way.
    tls: Option<MakeRustlsConnect>,
}

/// Cancels through a second, short-lived connection, the way `pg_cancel_backend`
/// does from psql.
struct PostgresCanceller {
    token: CancelToken,
    tls: Option<MakeRustlsConnect>,
}

impl Canceller for PostgresCanceller {
    fn cancel(&self) -> Result<()> {
        runtime()?
            .block_on(cancel(&self.token, &self.tls))
            .context("couldn't cancel the query")
    }
}

async fn cancel(
    token: &CancelToken,
    tls: &Option<MakeRustlsConnect>,
) -> Result<(), tokio_postgres::Error> {
    match tls {
        Some(tls) => token.cancel_query(tls.clone()).await,
        None => token.cancel_query(NoTls).await,
    }
}

fn runtime() -> Result<Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("couldn't start the Postgres runtime")
}

pub const INFO: DriverInfo = DriverInfo {
    id: "postgres",
    label: "PostgreSQL",
    short: "PG",
    accent: Accent::Blue,
    default_port: Some(5432),
    default_ssl: SslMode::Prefer,
    file: false,
    sql: true,
    supports: Supports::SERVER,
    example_query: "SELECT * FROM …",
    database_hint: "Database (the user's name when empty)",
    url_example: "postgres://user:password@host:5432/db",
    options_help: "search_path=app,public · application_name=… · options=-c statement_timeout=5s · target_session_attrs=read-write · connect_timeout=10 · init=SET …",
    parse_url,
    connect,
    quote_ident: quote_ident_double,
    // An escape string reads the same whatever `standard_conforming_strings`
    // is set to.
    quote_literal: |value| format!("E'{}'", value.replace('\\', "\\\\").replace('\'', "''")),
    text_expr: |column| format!("{column}::text"),
    // Backslash is LIKE's escape by default.
    ilike: |text, pattern| format!("{text} ILIKE {pattern}"),
    row_id: Some("ctid"),
    edit_by_all_columns: false,
};

fn connect(params: &ConnectParams) -> Result<Box<dyn Connection>> {
    Ok(Box::new(PostgresConnection::open(params)?))
}

/// libpq's connection string keywords, any of which starts one.
const KEYWORDS: [&str; 12] = [
    "host",
    "hostaddr",
    "port",
    "dbname",
    "user",
    "password",
    "sslmode",
    "service",
    "application_name",
    "options",
    "connect_timeout",
    "sslrootcert",
];

/// `postgres://` and `postgresql://` URLs, and libpq's `host=… dbname=…`.
fn parse_url(target: &str) -> Option<Result<ConnectParams>> {
    if let Some(rest) = target
        .strip_prefix("postgres://")
        .or_else(|| target.strip_prefix("postgresql://"))
        .or_else(|| target.strip_prefix("pgsql://"))
    {
        return Some(parse_uri(rest));
    }
    let first_key = target.split('=').next()?.trim();
    // A `;` separates ADO.NET's keywords, not libpq's.
    if !target.contains("://") && !target.contains(';') && KEYWORDS.contains(&first_key) {
        return Some(parse_keywords(target));
    }
    None
}

fn parse_uri(rest: &str) -> Result<ConnectParams> {
    let parts = split_url(rest)?;
    let mut params = ConnectParams::new(DriverKind::Postgres);
    parts.apply(&mut params);
    parts.apply_tls(&mut params);
    for (key, value) in &parts.query {
        apply_keyword(&mut params, key, value);
    }
    Ok(params)
}

fn parse_keywords(text: &str) -> Result<ConnectParams> {
    let mut params = ConnectParams::new(DriverKind::Postgres);
    for (key, value) in split_keywords(text, None)? {
        apply_keyword(&mut params, &key, &value);
    }
    Ok(params)
}

/// One libpq parameter, from a URL's query or a connection string.
fn apply_keyword(params: &mut ConnectParams, key: &str, value: &str) {
    match key {
        // A path is a socket directory; several hosts are tried in turn.
        "host" if value.starts_with('/') || value.starts_with('@') => {
            params.socket = value.to_string()
        }
        "host" if !value.is_empty() => params.host = value.to_string(),
        "port" => {
            // With several hosts, libpq takes a port each.
            if let Ok(port) = value.parse() {
                params.port = Some(port);
            } else if params.host.contains(',') && value.contains(',') {
                params.host = params
                    .host
                    .split(',')
                    .zip(value.split(','))
                    .map(|(host, port)| format!("{host}:{port}"))
                    .collect::<Vec<_>>()
                    .join(",");
                params.port = None;
            }
        }
        "dbname" | "database" => params.database = value.to_string(),
        "user" | "username" => params.user = value.to_string(),
        "password" => params.password = value.to_string(),
        "sslmode" | "ssl" => {
            if let Some(mode) = SslMode::from_name(value) {
                params.ssl = mode;
            }
        }
        "sslrootcert" => params.tls.ca = value.to_string(),
        "sslcert" => params.tls.cert = value.to_string(),
        "sslkey" => params.tls.key = value.to_string(),
        // Prisma's and JDBC's names for the schema to use.
        "schema" | "currentSchema" | "search_path" => {
            params
                .options
                .insert("search_path".into(), value.to_string());
        }
        "application_name" | "options" | "connect_timeout" | "target_session_attrs" => {
            params.options.insert(key.into(), value.to_string());
        }
        _ => {}
    }
}

impl PostgresConnection {
    pub fn open(params: &ConnectParams) -> Result<Self> {
        let mut config = tokio_postgres::Config::new();
        if !params.socket.is_empty() {
            #[cfg(unix)]
            config.host_path(&params.socket);
            #[cfg(not(unix))]
            bail!("Unix sockets aren't available on this system");
            config.port(params.port.unwrap_or(5432));
        } else {
            for host in params
                .host
                .split(',')
                .map(str::trim)
                .filter(|h| !h.is_empty())
            {
                let (host, port) = split_host_port(host)?;
                // Through a tunnel, TLS checks the server's own name while
                // the connection goes to the tunnel's end.
                if params.tls_host.is_empty() {
                    config.host(&host);
                } else {
                    config.host(&params.tls_host);
                    if let Ok(address) = host.parse() {
                        config.hostaddr(address);
                    }
                }
                config.port(port.or(params.port).unwrap_or(5432));
            }
        }
        config
            .user(&params.user)
            .connect_timeout(params.connect_timeout())
            .keepalives(true)
            .application_name(
                params
                    .options
                    .get("application_name")
                    .map_or("shokai", String::as_str),
            );
        if !params.password.is_empty() {
            config.password(&params.password);
        }
        if !params.database.is_empty() {
            config.dbname(&params.database);
        }
        // Startup options: `-c name=value`, which the server applies before
        // anything runs.
        let mut options = params.options.get("options").cloned().unwrap_or_default();
        if let Some(path) = params.options.get("search_path").filter(|p| !p.is_empty()) {
            options += &format!(" -c search_path={}", path.replace(' ', "\\ "));
        }
        if params.read_only {
            options += " -c default_transaction_read_only=on";
        }
        if !options.trim().is_empty() {
            config.options(options.trim());
        }
        if let Some(attrs) = params.options.get("target_session_attrs") {
            config.target_session_attrs(match attrs.as_str() {
                "read-write" => tokio_postgres::config::TargetSessionAttrs::ReadWrite,
                "read-only" => tokio_postgres::config::TargetSessionAttrs::ReadOnly,
                _ => tokio_postgres::config::TargetSessionAttrs::Any,
            });
        }
        let runtime = runtime()?;
        let (client, tls) = match params.ssl {
            SslMode::Disable => {
                let (client, connection) = runtime
                    .block_on(config.connect(NoTls))
                    .context("could not connect")?;
                runtime.spawn(drive(connection));
                (client, None)
            }
            mode => {
                config.ssl_mode(if mode == SslMode::Prefer {
                    PgSslMode::Prefer
                } else {
                    PgSslMode::Require
                });
                let tls = MakeRustlsConnect::new(super::tls::client_config(mode, &params.tls)?);
                let (client, connection) = runtime
                    .block_on(config.connect(tls.clone()))
                    .context("could not connect")?;
                runtime.spawn(drive(connection));
                (client, Some(tls))
            }
        };

        // The server uses the user name when no database is given.
        let database = [&params.database, &params.user]
            .into_iter()
            .find(|name| !name.is_empty())
            .map_or("postgres", |name| name.as_str());
        let host = if !params.tls_host.is_empty() {
            &params.tls_host
        } else if !params.socket.is_empty() {
            "socket"
        } else if params.host.contains(',') {
            "several hosts"
        } else {
            &params.host
        };
        Ok(Self {
            runtime,
            client,
            description: format!("{database} @ {host}"),
            tls,
        })
    }

    fn query(&self, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Result<Vec<tokio_postgres::Row>> {
        Ok(self.runtime.block_on(self.client.query(sql, params))?)
    }

    /// A table's `CREATE TABLE`, from its columns and constraints, then its
    /// other indexes.
    fn create_table(&mut self, relation: &Relation) -> Result<String> {
        let name = qualified_name(DriverKind::Postgres, relation);
        let structure = self.structure(relation)?;
        let mut lines: Vec<String> = structure
            .columns
            .iter()
            .map(|column| {
                let mut line = format!(
                    "    {} {}",
                    DriverKind::Postgres.quote_ident(&column.name),
                    column.data_type
                );
                if let Some(default) = &column.default {
                    line += &format!(" DEFAULT {default}");
                }
                if !column.nullable {
                    line += " NOT NULL";
                }
                line
            })
            .collect();
        let constraints = self.query(
            "SELECT conname, pg_get_constraintdef(oid, true) FROM pg_constraint
             WHERE conrelid = $1::text::regclass
             ORDER BY contype <> 'p', contype <> 'u', conname",
            &[&name],
        )?;
        for row in &constraints {
            let constraint: String = row.get(0);
            let definition: String = row.get(1);
            lines.push(format!(
                "    CONSTRAINT {} {definition}",
                DriverKind::Postgres.quote_ident(&constraint)
            ));
        }
        let mut sql = format!("CREATE TABLE {name} (\n{}\n);", lines.join(",\n"));
        let indexes = self.query(
            "SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i
             WHERE i.indrelid = $1::text::regclass
               AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = i.indexrelid)
             ORDER BY 1",
            &[&name],
        )?;
        for row in &indexes {
            let index: String = row.get(0);
            sql += &format!("\n{index};");
        }
        Ok(sql)
    }

    /// Each column's type without its modifier, such as `character varying`
    /// for `character varying(200)`. Values are cast through text to these,
    /// which lets the server check lengths against the column itself.
    fn cast_types(&mut self, relation: &Relation) -> Result<HashMap<String, String>> {
        let rows = self.query(
            "SELECT a.attname, format_type(a.atttypid, NULL)
             FROM pg_attribute a
             WHERE a.attrelid = $1::text::regclass AND a.attnum > 0 AND NOT a.attisdropped",
            &[&qualified_name(DriverKind::Postgres, relation)],
        )?;
        Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
    }
}

/// Runs the connection's I/O. It only makes progress while a call blocks on
/// the runtime, which is whenever the client is waiting on the server.
async fn drive<S, T>(connection: tokio_postgres::Connection<S, T>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Err(error) = connection.await {
        tracing::warn!(%error, "postgres connection closed");
    }
}

impl Connection for PostgresConnection {
    fn kind(&self) -> DriverKind {
        DriverKind::Postgres
    }

    fn describe(&self) -> String {
        self.description.clone()
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        Some(Arc::new(PostgresCanceller {
            token: self.client.cancel_token(),
            tls: self.tls.clone(),
        }))
    }

    /// Tables, views, materialized views, foreign tables and sequences,
    /// then functions and procedures, in schemas the user can use. Partitions
    /// are left out for their parent, and extensions' functions for the
    /// extension.
    fn relations(&mut self) -> Result<Vec<Relation>> {
        let rows = self.query(
            "SELECT * FROM (
             SELECT n.nspname AS schema, c.relname AS name, c.relkind::text AS kind
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')
               AND NOT c.relispartition
               AND (c.relkind <> 'S' OR NOT EXISTS (
                   SELECT 1 FROM pg_depend d
                   WHERE d.objid = c.oid AND d.classid = 'pg_class'::regclass
                     AND d.deptype IN ('a', 'i')))
               AND n.nspname NOT IN ('pg_catalog', 'information_schema')
               AND n.nspname NOT LIKE 'pg\\_toast%' AND n.nspname NOT LIKE 'pg\\_temp%'
               AND has_schema_privilege(n.oid, 'USAGE')
             UNION ALL
             SELECT n.nspname,
                    p.proname || '(' || oidvectortypes(p.proargtypes) || ')',
                    CASE p.prokind WHEN 'p' THEN 'P' ELSE 'F' END
             FROM pg_proc p
             JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE p.prokind IN ('f', 'p')
               AND n.nspname NOT IN ('pg_catalog', 'information_schema')
               AND has_schema_privilege(n.oid, 'USAGE')
               AND NOT EXISTS (
                   SELECT 1 FROM pg_depend d WHERE d.objid = p.oid AND d.deptype = 'e')
             ) r
             ORDER BY schema = 'public' DESC, schema, name",
            &[],
        )?;
        Ok(rows
            .iter()
            .map(|row| Relation {
                schema: Some(row.get(0)),
                name: row.get(1),
                kind: match row.get::<_, &str>(2) {
                    "v" => RelationKind::View,
                    "m" => RelationKind::MaterializedView,
                    "f" => RelationKind::ForeignTable,
                    "S" => RelationKind::Sequence,
                    "F" => RelationKind::Function,
                    "P" => RelationKind::Procedure,
                    _ => RelationKind::Table,
                },
            })
            .collect())
    }

    fn databases(&mut self) -> Result<Vec<String>> {
        Ok(self
            .query(
                "SELECT datname FROM pg_database
                 WHERE datallowconn AND NOT datistemplate
                   AND has_database_privilege(datname, 'CONNECT')
                 ORDER BY datname",
                &[],
            )?
            .iter()
            .map(|row| row.get(0))
            .collect())
    }

    fn definition(&mut self, relation: &Relation) -> Result<String> {
        let name = qualified_name(DriverKind::Postgres, relation);
        match relation.kind {
            RelationKind::View | RelationKind::MaterializedView => {
                let rows =
                    self.query("SELECT pg_get_viewdef($1::text::regclass, true)", &[&name])?;
                let body: String = rows.first().map(|r| r.get(0)).unwrap_or_default();
                let materialized = if relation.kind == RelationKind::MaterializedView {
                    "MATERIALIZED "
                } else {
                    ""
                };
                Ok(format!(
                    "CREATE {materialized}VIEW {name} AS\n{}",
                    body.trim_end()
                ))
            }
            RelationKind::Function | RelationKind::Procedure => {
                // The name carries its argument types: `f(integer, text)`.
                let (base, arguments) = relation
                    .name
                    .split_once('(')
                    .unwrap_or((&relation.name, ")"));
                let signature = format!(
                    "{}({arguments}",
                    qualified_name(
                        DriverKind::Postgres,
                        &Relation {
                            name: base.to_string(),
                            ..relation.clone()
                        }
                    )
                );
                let rows = self.query(
                    "SELECT pg_get_functiondef($1::text::regprocedure)",
                    &[&signature],
                )?;
                Ok(rows.first().map(|r| r.get(0)).unwrap_or_default())
            }
            RelationKind::Sequence => {
                let rows = self.query(
                    "SELECT format('CREATE SEQUENCE %s AS %s START %s INCREMENT %s MINVALUE %s MAXVALUE %s CACHE %s%s;',
                                   $1::text, data_type, start_value, increment_by, min_value,
                                   max_value, cache_size, CASE WHEN cycle THEN ' CYCLE' ELSE '' END)
                     FROM pg_sequences WHERE schemaname = $2 AND sequencename = $3",
                    &[&name, &relation.schema.clone().unwrap_or_default(), &relation.name],
                )?;
                Ok(rows.first().map(|r| r.get(0)).unwrap_or_default())
            }
            _ => self.create_table(relation),
        }
    }

    /// Runs through the simple query protocol, where the server formats every
    /// value as text. Any type, including enums, arrays and extension types,
    /// then shows exactly as psql would show it. Rows reach the sink as they
    /// come off the wire.
    ///
    /// When the sink wants no more, a single statement is cancelled on the
    /// server so it stops sending. Several statements run in one implicit
    /// transaction, where a cancel would roll back the ones before, so those
    /// are read to the end without keeping anything.
    fn stream(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()> {
        let can_stop = split_statements(sql).len() <= 1;
        let mut builder = RowBuilder::new(sink.cell_limit());
        let client = &self.client;
        let tls = &self.tls;
        self.runtime.block_on(async {
            let mut messages = pin!(client.simple_query_raw(sql).await?);
            let mut wanted = true;
            let mut stopped = false;
            while let Some(message) = messages.next().await {
                let message = match message {
                    Ok(message) => message,
                    // The cancel this stream sent itself, once the rows it
                    // kept were all it wanted.
                    Err(error) if stopped && error.code() == Some(&SqlState::QUERY_CANCELED) => {
                        break;
                    }
                    Err(error) => return Err(error.into()),
                };
                match message {
                    SimpleQueryMessage::RowDescription(columns) => {
                        wanted = true;
                        sink.columns(columns.iter().map(|c| c.name().to_string()).collect());
                    }
                    SimpleQueryMessage::Row(row) if wanted => {
                        for i in 0..row.len() {
                            builder.push(row.get(i));
                        }
                        if !sink.row(builder.finish()) {
                            wanted = false;
                            if can_stop && !stopped {
                                stopped = true;
                                if let Err(error) = cancel(&client.cancel_token(), tls).await {
                                    tracing::warn!(%error, "couldn't stop the query early");
                                }
                            }
                        }
                    }
                    SimpleQueryMessage::Row(_) => {}
                    SimpleQueryMessage::CommandComplete(count) => sink.affected(count),
                    _ => {}
                }
            }
            anyhow::Ok(())
        })
    }

    fn structure(&mut self, relation: &Relation) -> Result<TableStructure> {
        let table = qualified_name(DriverKind::Postgres, relation);
        let columns = self
            .query(
                "SELECT a.attname,
                        format_type(a.atttypid, a.atttypmod),
                        NOT a.attnotnull,
                        pg_get_expr(d.adbin, d.adrelid),
                        COALESCE(a.attnum = ANY(i.indkey), false)
                 FROM pg_attribute a
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
                 LEFT JOIN pg_index i ON i.indrelid = a.attrelid AND i.indisprimary
                 WHERE a.attrelid = $1::text::regclass AND a.attnum > 0 AND NOT a.attisdropped
                 ORDER BY a.attnum",
                &[&table],
            )?
            .iter()
            .map(|row| ColumnInfo {
                name: row.get(0),
                data_type: row.get(1),
                nullable: row.get(2),
                default: row.get(3),
                primary_key: row.get(4),
            })
            .collect();
        // Index columns are listed by their definitions, so expression
        // indexes show their expressions.
        let indexes = self
            .query(
                "SELECT c.relname, i.indisunique, i.indisprimary,
                        ARRAY(SELECT pg_get_indexdef(i.indexrelid, k + 1, true)
                              FROM generate_subscripts(i.indkey, 1) k ORDER BY k),
                        i.indpred IS NOT NULL OR NOT i.indisvalid
                 FROM pg_index i
                 JOIN pg_class c ON c.oid = i.indexrelid
                 WHERE i.indrelid = $1::text::regclass
                 ORDER BY NOT i.indisprimary, c.relname",
                &[&table],
            )?
            .iter()
            .map(|row| IndexInfo {
                name: row.get(0),
                unique: row.get(1),
                primary: row.get(2),
                columns: row.get(3),
                partial: row.get(4),
            })
            .collect();
        let foreign_keys = self
            .query(
                "SELECT con.conname,
                        ARRAY(SELECT a.attname FROM unnest(con.conkey) WITH ORDINALITY k(n, i)
                              JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.n
                              ORDER BY k.i),
                        fn.nspname, fc.relname,
                        ARRAY(SELECT a.attname FROM unnest(con.confkey) WITH ORDINALITY k(n, i)
                              JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.n
                              ORDER BY k.i)
                 FROM pg_constraint con
                 JOIN pg_class fc ON fc.oid = con.confrelid
                 JOIN pg_namespace fn ON fn.oid = fc.relnamespace
                 WHERE con.contype = 'f' AND con.conrelid = $1::text::regclass
                 ORDER BY con.conname",
                &[&table],
            )?
            .iter()
            .map(|row| ForeignKey {
                name: row.get(0),
                columns: row.get(1),
                ref_schema: Some(row.get(2)),
                ref_table: row.get(3),
                ref_columns: row.get(4),
            })
            .collect();
        Ok(TableStructure {
            columns,
            indexes,
            foreign_keys,
        })
    }

    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64> {
        let types = self.cast_types(relation)?;
        let table = qualified_name(DriverKind::Postgres, relation);
        let mut statements = Vec::new();
        for change in changes {
            let mut statement = Statement::new(&types);
            let sql = match change {
                RowChange::Update { key, values, how } => {
                    let set = values
                        .iter()
                        .map(|(column, value)| {
                            let value = statement.bind(column, value)?;
                            Ok(format!("{} = {value}", quote(column)))
                        })
                        .collect::<Result<Vec<_>>>()?
                        .join(", ");
                    let filter = statement.find(key, *how)?;
                    format!("UPDATE {table} SET {set} WHERE {filter}")
                }
                RowChange::Insert { values } if values.is_empty() => {
                    format!("INSERT INTO {table} DEFAULT VALUES")
                }
                RowChange::Insert { values } => {
                    let names = values.iter().map(|(c, _)| quote(c)).collect::<Vec<_>>();
                    let values = values
                        .iter()
                        .map(|(column, value)| statement.bind(column, value))
                        .collect::<Result<Vec<_>>>()?;
                    format!(
                        "INSERT INTO {table} ({}) VALUES ({})",
                        names.join(", "),
                        values.join(", ")
                    )
                }
                RowChange::Delete { key, how } => {
                    format!("DELETE FROM {table} WHERE {}", statement.find(key, *how)?)
                }
            };
            statements.push((sql, statement.params, change));
        }

        let client = &mut self.client;
        self.runtime.block_on(async {
            let tx = client.transaction().await?;
            let mut changed = 0;
            for (sql, params, change) in &statements {
                let params: Vec<&(dyn ToSql + Sync)> =
                    params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
                let count = tx.execute(sql.as_str(), &params).await?;
                check_one(change, count)?;
                changed += count;
            }
            tx.commit().await?;
            Ok(changed)
        })
    }
}

fn quote(ident: &str) -> String {
    DriverKind::Postgres.quote_ident(ident)
}

/// Collects a statement's parameters. Every value is sent as text and cast
/// to its column's type, so enums, arrays, json and the rest all work.
struct Statement<'a> {
    types: &'a HashMap<String, String>,
    params: Vec<Option<String>>,
}

impl<'a> Statement<'a> {
    fn new(types: &'a HashMap<String, String>) -> Self {
        Self {
            types,
            params: Vec::new(),
        }
    }

    /// Adds a value and returns its placeholder, such as `$1::text::integer`.
    fn bind(&mut self, column: &str, value: &Option<String>) -> Result<String> {
        let Some(data_type) = self.types.get(column) else {
            bail!("no column named {column}");
        };
        self.params.push(value.clone());
        Ok(format!("${}::text::{data_type}", self.params.len()))
    }

    /// The `WHERE` that finds an edited row: by key columns, or by its
    /// `ctid` with every other loaded value compared as the text it was
    /// shown as, which any type can be cast to.
    fn find(&mut self, key: &[(String, Option<String>)], how: Match) -> Result<String> {
        match how {
            Match::Key => self.filter(key),
            Match::RowId => {
                let Some(((_, Some(ctid)), values)) = key.split_first() else {
                    bail!("the row's ctid wasn't loaded; reload and try again");
                };
                self.params.push(Some(ctid.clone()));
                let mut conditions = vec![format!("ctid = ${}::text::tid", self.params.len())];
                for (column, value) in values {
                    conditions.push(match value {
                        Some(_) => {
                            self.params.push(value.clone());
                            format!("{}::text = ${}::text", quote(column), self.params.len())
                        }
                        None => format!("{} IS NULL", quote(column)),
                    });
                }
                Ok(conditions.join(" AND "))
            }
            Match::AllColumns => bail!("Postgres finds rows by their ctid, not by every column"),
        }
    }

    /// `"a" = $1::text::integer AND "b" IS NULL`.
    fn filter(&mut self, key: &[(String, Option<String>)]) -> Result<String> {
        if key.is_empty() {
            bail!("rows can only be changed in tables with a key");
        }
        Ok(key
            .iter()
            .map(|(column, value)| match value {
                Some(_) => Ok(format!("{} = {}", quote(column), self.bind(column, value)?)),
                None => Ok(format!("{} IS NULL", quote(column))),
            })
            .collect::<Result<Vec<_>>>()?
            .join(" AND "))
    }
}
