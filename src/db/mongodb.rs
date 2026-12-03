//! MongoDB. A document store fits the client's tables like this:
//!
//! - Each database is a schema, its collections are tables and its views
//!   views. One connection sees every database the user may read.
//! - A page's columns are `_id` and then every top-level field its documents
//!   have, in the order they first appear. A string shows as it is; any other
//!   value as relaxed Extended JSON, `{"$oid": "…"}` for an ObjectId, which
//!   is also how an edit is read back, keeping the field's type.
//! - The query editor takes mongosh's statements, `db.users.find({…})`,
//!   with JSON5 arguments and the shell's `ObjectId("…")`-style helpers.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write as _;
use std::net::{TcpStream, ToSocketAddrs as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use bson::{Bson, Document, doc, oid::ObjectId, spec::ElementType};
use mongodb::options::{ClientOptions, Tls, TlsOptions};
use mongodb::sync::{Client, ClientSession, Collection, Database};
use percent_encoding::{AsciiSet, CONTROLS, NON_ALPHANUMERIC, utf8_percent_encode};
use rustls::pki_types::ServerName;
use serde_json::json;

use super::driver::{lower_like, quote_ident_double, text_cast};
use super::params::{UrlParts, split_host_port, split_url};
use super::{
    Accent, Canceller, ColumnInfo, ColumnValue, ConnectParams, Connection, DriverInfo, DriverKind,
    Filter, FilterOp, IndexInfo, PageRequest, QueryResult, Relation, RelationKind, Row, RowBuilder,
    RowChange, RowSink, SortDirection, SslMode, Supports, TableStructure, TlsFiles,
};

/// Documents read to infer a collection's fields.
const SAMPLE_SIZE: i64 = 100;
/// Documents read before a result's columns are settled. A field first seen
/// later adds a column, and the rows so far are sent again.
const FIRST_ROWS: usize = 1000;
/// Databases every server has, listed only when connected to.
const SYSTEM_DATABASES: [&str; 3] = ["admin", "local", "config"];
/// Options the app reads itself rather than passing to the driver.
const OWN_OPTIONS: [&str; 3] = ["connect_timeout", "init", "srv"];
/// Commands `runCommand` can run without changing anything.
const READ_COMMANDS: [&str; 31] = [
    "find",
    "count",
    "distinct",
    "listCollections",
    "listIndexes",
    "listDatabases",
    "dbStats",
    "collStats",
    "dataSize",
    "serverStatus",
    "buildInfo",
    "buildinfo",
    "hello",
    "isMaster",
    "ismaster",
    "ping",
    "connectionStatus",
    "hostInfo",
    "getParameter",
    "getCmdLineOpts",
    "getLog",
    "explain",
    "currentOp",
    "usersInfo",
    "rolesInfo",
    "replSetGetStatus",
    "replSetGetConfig",
    "validate",
    "top",
    "listCommands",
    "whatsmyuri",
];

pub struct MongoConnection {
    client: Client,
    /// The database the editor's statements run in: the one connected to, or
    /// the last `use`.
    db: String,
    /// The one connected to, which the sidebar lists first.
    home: String,
    description: String,
    read_only: bool,
    /// A replica set or sharded cluster, which can apply edits in a
    /// transaction; a standalone server can't.
    transactions: bool,
    /// Tags this connection's queries, so a cancel can find them on the server.
    comment: String,
    cancelled: Arc<AtomicBool>,
    /// The last `_id` a page ended on, as shown and as it is, so the next
    /// page starts after it with its exact type.
    last_id: Option<(String, Bson)>,
    /// A certificate and key put together for the driver, which reads them
    /// from one file, kept while the client may open connections.
    _key_file: Option<KeyFile>,
}

/// Interrupts the connection's running operations through another of the
/// client's pooled connections, and stops reading results.
struct MongoCanceller {
    client: Client,
    comment: String,
    cancelled: Arc<AtomicBool>,
}

impl Canceller for MongoCanceller {
    fn cancel(&self) -> Result<()> {
        self.cancelled.store(true, Ordering::SeqCst);
        let admin = self.client.database("admin");
        let pipeline = |all: bool| {
            vec![
                doc! { "$currentOp": { "allUsers": all, "idleConnections": false } },
                doc! { "$match": { "command.comment": &self.comment } },
            ]
        };
        // Seeing other users' operations takes a privilege; one's own don't.
        let ops = admin
            .aggregate(pipeline(true))
            .run()
            .or_else(|_| admin.aggregate(pipeline(false)).run())
            .context("couldn't find the running operation")?;
        for op in ops {
            if let Some(opid) = op?.get("opid") {
                admin
                    .run_command(doc! { "killOp": 1, "op": opid.clone() })
                    .run()
                    .context("couldn't cancel the operation")?;
            }
        }
        Ok(())
    }
}

/// A file holding a client certificate and its key, removed when dropped.
struct KeyFile(PathBuf);

impl Drop for KeyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub const INFO: DriverInfo = DriverInfo {
    id: "mongodb",
    label: "MongoDB",
    short: "Mg",
    accent: Accent::Green,
    default_port: Some(27017),
    // MongoDB can't negotiate TLS on a plain port; see
    // `Supports::tls_negotiation`.
    default_ssl: SslMode::Disable,
    file: false,
    sql: false,
    supports: Supports {
        tls_negotiation: false,
        ..Supports::SERVER
    },
    example_query: "db.users.find({ age: { $gt: 30 } }).sort({ name: 1 })",
    database_hint: "Database (optional: every database is listed)",
    url_example: "mongodb://user:password@host:27017/db?authSource=admin",
    options_help: "connect_timeout=10 · authSource=admin · replicaSet=rs0 · \
        directConnection=true · readPreference=secondaryPreferred · srv=true for \
        mongodb+srv:// lookups · any other connection string option",
    parse_url,
    connect,
    quote_ident: quote_ident_double,
    quote_literal: |value| serde_json::Value::from(value).to_string(),
    text_expr: text_cast,
    ilike: lower_like,
    row_id: None,
    edit_by_all_columns: false,
};

fn connect(params: &ConnectParams) -> Result<Box<dyn Connection>> {
    Ok(Box::new(MongoConnection::open(params)?))
}

/// `mongodb://` and `mongodb+srv://` connection strings. TLS settings fill
/// the form's fields; other options are kept as options, which go back into
/// the connection string the driver reads.
fn parse_url(target: &str) -> Option<Result<ConnectParams>> {
    if let Some(rest) = target.strip_prefix("mongodb+srv://") {
        return Some(parse_uri(rest, true));
    }
    let rest = target.strip_prefix("mongodb://")?;
    Some(parse_uri(rest, false))
}

fn parse_uri(rest: &str, srv: bool) -> Result<ConnectParams> {
    let parts = split_url(rest)?;
    let mut params = ConnectParams::new(DriverKind::Mongodb);
    parts.apply(&mut params);
    // A socket is written as its percent-encoded path in place of a host.
    if params.host.ends_with(".sock") {
        params.socket = std::mem::replace(&mut params.host, "localhost".into());
        params.port = None;
    }
    if srv {
        // SRV records name the hosts and ports, and imply TLS.
        params.port = None;
        params.ssl = SslMode::VerifyFull;
        params.options.insert("srv".into(), "true".into());
    }
    apply_query(&mut params, &parts);
    Ok(params)
}

fn apply_query(params: &mut ConnectParams, parts: &UrlParts) {
    let is_true = |value: &str| value.eq_ignore_ascii_case("true");
    // Whether to use TLS comes first, so the options that loosen its checks
    // apply wherever they are written.
    if let Some(tls) = parts.param(&["tls", "ssl"]) {
        params.ssl = if is_true(tls) {
            SslMode::VerifyFull
        } else {
            SslMode::Disable
        };
    }
    for (key, value) in &parts.query {
        match key.to_ascii_lowercase().as_str() {
            "tls" | "ssl" => {}
            "tlsinsecure" | "tlsallowinvalidcertificates" if is_true(value) => {
                params.ssl = SslMode::Require
            }
            "tlsallowinvalidhostnames" if is_true(value) && params.ssl == SslMode::VerifyFull => {
                params.ssl = SslMode::VerifyCa
            }
            "tlscafile" => params.tls.ca = value.clone(),
            // MongoDB reads the certificate and its key from one file.
            "tlscertificatekeyfile" => {
                params.tls.cert = value.clone();
                params.tls.key = value.clone();
            }
            "connecttimeoutms" => {
                if let Ok(ms) = value.trim().parse::<u64>() {
                    let seconds = ms.div_ceil(1000).max(1);
                    params
                        .options
                        .insert("connect_timeout".into(), seconds.to_string());
                }
            }
            "tlsinsecure"
            | "tlsallowinvalidcertificates"
            | "tlsallowinvalidhostnames"
            | "connect_timeout"
            | "connecttimeout"
            | "timeout" => {}
            _ => {
                params.options.insert(key.clone(), value.clone());
            }
        }
    }
    // Certificate files given to a plain URL mean TLS.
    if params.ssl == SslMode::Disable && !params.tls.is_empty() {
        params.ssl = SslMode::VerifyFull;
    }
}

/// What a connection string escapes in a database name or option value.
const OPTION_VALUE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'%')
    .add(b'&')
    .add(b'#')
    .add(b'?')
    .add(b'=')
    .add(b'/')
    .add(b'@');

/// A socket's path stands in for a host, so it escapes what separates hosts.
const SOCKET_PATH: &AsciiSet = &OPTION_VALUE.add(b':').add(b',');

/// The connection string for the driver, from the form's fields and the
/// options kept from a pasted one.
fn connection_string(params: &ConnectParams) -> Result<String> {
    let srv = params.options.get("srv").is_some_and(|s| s == "true");
    let tunneled = !params.tls_host.is_empty();
    if srv && tunneled {
        bail!(
            "an SSH tunnel can't follow mongodb+srv:// lookups; connect to one of the hosts it names instead"
        );
    }
    let encode = |text: &str| utf8_percent_encode(text, NON_ALPHANUMERIC).to_string();
    let mut uri = String::from(if srv { "mongodb+srv://" } else { "mongodb://" });
    if !params.user.is_empty() {
        uri += &encode(&params.user);
        if !params.password.is_empty() {
            uri.push(':');
            uri += &encode(&params.password);
        }
        uri.push('@');
    }
    if !params.socket.is_empty() {
        // The driver takes a host ending in `.sock` as a socket's path.
        uri += &utf8_percent_encode(&params.socket, SOCKET_PATH).to_string();
    } else {
        let hosts = params
            .host
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|host| {
                let (name, port) = split_host_port(host)?;
                let name = if name.contains(':') {
                    format!("[{name}]")
                } else {
                    name
                };
                Ok(match port.or(params.port) {
                    Some(port) if !srv => format!("{name}:{port}"),
                    _ => name,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if hosts.is_empty() {
            uri += "localhost";
        } else {
            uri += &hosts.join(",");
        }
    }
    uri.push('/');
    uri += &utf8_percent_encode(&params.database, OPTION_VALUE).to_string();
    let mut query: Vec<String> = params
        .options
        .iter()
        .filter(|(key, _)| !OWN_OPTIONS.contains(&key.as_str()))
        // A tunnel reaches one server; replica set members would be looked
        // for by names the tunnel doesn't serve.
        .filter(|(key, _)| !(tunneled && key.eq_ignore_ascii_case("directConnection")))
        .map(|(key, value)| {
            format!(
                "{}={}",
                utf8_percent_encode(key, OPTION_VALUE),
                utf8_percent_encode(value, OPTION_VALUE)
            )
        })
        .collect();
    if tunneled {
        query.push("directConnection=true".into());
    }
    if !query.is_empty() {
        uri.push('?');
        uri += &query.join("&");
    }
    Ok(uri)
}

impl MongoConnection {
    pub fn open(params: &ConnectParams) -> Result<Self> {
        let uri = connection_string(params)?;
        let mut options = ClientOptions::parse(uri.as_str())
            .run()
            .map_err(driver_error)
            .context("not a usable MongoDB connection")?;
        let timeout = params.connect_timeout();
        options.connect_timeout = Some(timeout);
        options.server_selection_timeout = Some(timeout);
        options.app_name.get_or_insert_with(|| "shokai".into());
        let (tls, key_file) = tls_settings(params, timeout)?;
        options.tls = Some(tls);
        let client = Client::with_options(options).context("could not connect")?;

        let home = if params.database.trim().is_empty() {
            "test".to_string()
        } else {
            params.database.trim().to_string()
        };
        // The client connects lazily; asking the server something now makes
        // a wrong address or password fail here rather than on first use.
        let admin = client.database("admin");
        let hello = admin
            .run_command(doc! { "hello": 1 })
            .run()
            // Servers before 4.4 know `hello` by its old name.
            .or_else(|error| match *error.kind {
                mongodb::error::ErrorKind::Command(_) => {
                    admin.run_command(doc! { "isMaster": 1 }).run()
                }
                _ => Err(error),
            })
            .map_err(driver_error)
            .context("could not connect")?;
        client
            .database(&home)
            .run_command(doc! { "ping": 1 })
            .run()
            .map_err(driver_error)
            .context("could not connect")?;
        let transactions =
            hello.contains_key("setName") || hello.get_str("msg").is_ok_and(|m| m == "isdbgrid");
        let version = admin
            .run_command(doc! { "buildInfo": 1 })
            .run()
            .ok()
            .and_then(|info| info.get_str("version").ok().map(String::from))
            .map_or_else(|| "MongoDB".to_string(), |v| format!("MongoDB {v}"));
        let shown_host = if !params.tls_host.is_empty() {
            params.tls_host.clone()
        } else if !params.socket.is_empty() {
            "socket".into()
        } else {
            params.first_host().0
        };
        static CONNECTIONS: AtomicU64 = AtomicU64::new(0);
        let comment = format!(
            "shokai-{}-{}",
            std::process::id(),
            CONNECTIONS.fetch_add(1, Ordering::Relaxed)
        );
        Ok(Self {
            client,
            db: home.clone(),
            description: format!("{version} · {home} @ {shown_host}"),
            home,
            read_only: params.read_only,
            transactions,
            comment,
            cancelled: Arc::new(AtomicBool::new(false)),
            last_id: None,
            _key_file: key_file,
        })
    }

    fn database(&self, relation: &Relation) -> Database {
        self.client
            .database(relation.schema.as_deref().unwrap_or(&self.home))
    }

    fn collection(&self, relation: &Relation) -> Collection<Document> {
        self.database(relation).collection(&relation.name)
    }

    fn check_cancelled(&self) -> Result<()> {
        if self.cancelled.load(Ordering::SeqCst) {
            bail!("Cancelled");
        }
        Ok(())
    }

    /// A driver error, or just "Cancelled" when a cancel interrupted it.
    fn error(&self, error: mongodb::error::Error) -> anyhow::Error {
        if self.cancelled.load(Ordering::SeqCst) {
            anyhow!("Cancelled")
        } else {
            driver_error(error)
        }
    }

    /// Databases to list: the one connected to, then every other the user
    /// may see, leaving out the system ones.
    fn database_names(&self) -> Vec<String> {
        let mut names = vec![self.home.clone()];
        let listed = self
            .client
            .list_database_names()
            .authorized_databases(true)
            .run()
            .unwrap_or_default();
        let mut others: Vec<String> = listed
            .into_iter()
            .filter(|name| *name != self.home && !SYSTEM_DATABASES.contains(&name.as_str()))
            .collect();
        others.sort();
        names.extend(others);
        names
    }

    /// Runs one editor statement.
    fn run(&mut self, statement: &Statement, sink: &mut dyn RowSink) -> Result<()> {
        let db = self.client.database(&self.db);
        match statement {
            Statement::Show(what) => match what.as_str() {
                "dbs" | "databases" => {
                    let reply = self
                        .client
                        .database("admin")
                        .run_command(doc! { "listDatabases": 1, "authorizedDatabases": true })
                        .run()
                        .map_err(driver_error)?;
                    let databases = reply.get_array("databases").cloned().unwrap_or_default();
                    let databases = databases.into_iter().filter_map(|d| match d {
                        Bson::Document(d) => Some(Ok(d)),
                        _ => None,
                    });
                    self.emit(databases, sink)
                }
                "collections" | "tables" => {
                    let mut names = db.list_collection_names().run().map_err(driver_error)?;
                    names.retain(|name| !name.starts_with("system."));
                    names.sort();
                    sink.columns(vec!["name".into()]);
                    let mut builder = RowBuilder::new(sink.cell_limit());
                    for name in names {
                        builder.push(Some(&name));
                        if !sink.row(builder.finish()) {
                            break;
                        }
                    }
                    Ok(())
                }
                other => bail!("show {other} isn't known here; try show dbs or show collections"),
            },
            Statement::Use(name) => {
                self.db = name.clone();
                result_row(sink, &format!("switched to db {name}"));
                Ok(())
            }
            Statement::Database { method, args } => self.run_database(&db, method, args, sink),
            Statement::Collection {
                name,
                method,
                args,
                chain,
            } => self.run_collection(&db, name, method, args, chain, sink),
        }
    }

    fn run_database(
        &mut self,
        db: &Database,
        method: &str,
        args: &[Bson],
        sink: &mut dyn RowSink,
    ) -> Result<()> {
        match method {
            "runCommand" | "adminCommand" => {
                let command = document_arg(args, 0, "a command")?;
                let target = if method == "adminCommand" {
                    self.client.database("admin")
                } else {
                    db.clone()
                };
                let reply = target
                    .run_command(command)
                    .run()
                    .map_err(|e| self.error(e))?;
                self.emit_reply(reply, sink)
            }
            "createCollection" => {
                let name = string_arg(args, 0, "a collection name")?;
                let mut command = doc! { "create": name };
                if let Some(options) = optional_document(args, 1)? {
                    command.extend(options);
                }
                self.command(db, command, sink)
            }
            "createView" => {
                let name = string_arg(args, 0, "a view name")?;
                let source = string_arg(args, 1, "the collection the view reads")?;
                let pipeline = args.get(2).cloned().unwrap_or(Bson::Array(Vec::new()));
                let mut command = doc! { "create": name, "viewOn": source, "pipeline": pipeline };
                if let Some(options) = optional_document(args, 3)? {
                    command.extend(options);
                }
                self.command(db, command, sink)
            }
            "dropDatabase" => self.command(db, doc! { "dropDatabase": 1 }, sink),
            "stats" => self.command(db, doc! { "dbStats": 1 }, sink),
            "getName" => {
                result_row(sink, db.name());
                Ok(())
            }
            "getCollectionNames" => self.run(&Statement::Show("collections".into()), sink),
            other => bail!("db.{other}() isn't known here"),
        }
    }

    fn run_collection(
        &mut self,
        db: &Database,
        name: &str,
        method: &str,
        args: &[Bson],
        chain: &[(String, Vec<Bson>)],
        sink: &mut dyn RowSink,
    ) -> Result<()> {
        let comment = Bson::String(self.comment.clone());
        match method {
            "find" | "findOne" => {
                let mut command = doc! {
                    "find": name,
                    "filter": optional_document(args, 0)?.unwrap_or_default(),
                    "comment": comment,
                };
                if let Some(projection) = optional_document(args, 1)? {
                    command.insert("projection", projection);
                }
                if method == "findOne" {
                    command.insert("limit", 1);
                    command.insert("singleBatch", true);
                }
                let mut count = false;
                for (step, step_args) in chain {
                    match step.as_str() {
                        "sort" | "projection" | "project" | "hint" | "collation" => {
                            let key = if step == "project" {
                                "projection"
                            } else {
                                step
                            };
                            let value = step_args
                                .first()
                                .cloned()
                                .with_context(|| format!(".{step}() takes an argument"))?;
                            command.insert(key, value);
                        }
                        "limit" | "skip" | "maxTimeMS" | "batchSize" => {
                            command.insert(step.as_str(), number_arg(step_args, step)?);
                        }
                        "count" | "countDocuments" => count = true,
                        "pretty" | "toArray" => {}
                        other => bail!(".{other}() isn't known here after find"),
                    }
                }
                if count {
                    let filter = command.get_document("filter").cloned().unwrap_or_default();
                    let n = db
                        .collection::<Document>(name)
                        .count_documents(filter)
                        .comment(comment_value(&self.comment))
                        .run()
                        .map_err(|e| self.error(e))?;
                    result_row(sink, &n.to_string());
                    return Ok(());
                }
                let cursor = db
                    .run_cursor_command(command)
                    .run()
                    .map_err(|e| self.error(e))?;
                self.emit(cursor, sink)
            }
            "aggregate" => {
                // An array of stages, or the stages one after another as
                // older shells took them.
                let (pipeline, options) = match args.first() {
                    Some(Bson::Array(stages)) => (stages.clone(), optional_document(args, 1)?),
                    _ => (
                        args.iter()
                            .take_while(|a| matches!(a, Bson::Document(_)))
                            .cloned()
                            .collect(),
                        None,
                    ),
                };
                let mut command = doc! {
                    "aggregate": name,
                    "pipeline": pipeline,
                    "cursor": {},
                    "comment": comment,
                };
                if let Some(options) = options {
                    command.extend(options);
                }
                for (step, _) in chain {
                    if !matches!(step.as_str(), "pretty" | "toArray") {
                        bail!(".{step}() isn't known here after aggregate");
                    }
                }
                let cursor = db
                    .run_cursor_command(command)
                    .run()
                    .map_err(|e| self.error(e))?;
                self.emit(cursor, sink)
            }
            "countDocuments" | "count" => {
                let filter = optional_document(args, 0)?.unwrap_or_default();
                let n = db
                    .collection::<Document>(name)
                    .count_documents(filter)
                    .comment(comment_value(&self.comment))
                    .run()
                    .map_err(|e| self.error(e))?;
                result_row(sink, &n.to_string());
                Ok(())
            }
            "estimatedDocumentCount" => {
                let n = db
                    .collection::<Document>(name)
                    .estimated_document_count()
                    .run()
                    .map_err(|e| self.error(e))?;
                result_row(sink, &n.to_string());
                Ok(())
            }
            "distinct" => {
                let field = string_arg(args, 0, "a field name")?;
                let filter = optional_document(args, 1)?.unwrap_or_default();
                let values = db
                    .collection::<Document>(name)
                    .distinct(field, filter)
                    .comment(comment_value(&self.comment))
                    .run()
                    .map_err(|e| self.error(e))?;
                sink.columns(vec!["value".into()]);
                let mut builder = RowBuilder::new(sink.cell_limit());
                for value in &values {
                    builder.push(cell(value).as_deref());
                    if !sink.row(builder.finish()) {
                        break;
                    }
                }
                Ok(())
            }
            "insertOne" => {
                let document = document_arg(args, 0, "a document")?;
                self.write(db, doc! { "insert": name, "documents": [document] }, sink)
            }
            "insertMany" => {
                let Some(Bson::Array(documents)) = args.first() else {
                    bail!("insertMany takes an array of documents");
                };
                let mut command = doc! { "insert": name, "documents": documents.clone() };
                if let Some(Bson::Document(options)) = args.get(1)
                    && let Some(ordered) = options.get("ordered")
                {
                    command.insert("ordered", ordered.clone());
                }
                self.write(db, command, sink)
            }
            "updateOne" | "updateMany" | "replaceOne" => {
                let filter = document_arg(args, 0, "a filter")?;
                let update = args
                    .get(1)
                    .cloned()
                    .context("an update needs the changes to make")?;
                let mut statement = doc! {
                    "q": filter,
                    "u": update,
                    "multi": method == "updateMany",
                };
                if let Some(options) = optional_document(args, 2)? {
                    statement.extend(options);
                }
                self.write(db, doc! { "update": name, "updates": [statement] }, sink)
            }
            "deleteOne" | "deleteMany" => {
                let filter = document_arg(args, 0, "a filter")?;
                let mut statement = doc! {
                    "q": filter,
                    "limit": if method == "deleteOne" { 1 } else { 0 },
                };
                if let Some(options) = optional_document(args, 1)? {
                    statement.extend(options);
                }
                self.write(db, doc! { "delete": name, "deletes": [statement] }, sink)
            }
            "findOneAndUpdate" | "findOneAndReplace" | "findOneAndDelete" => {
                let filter = document_arg(args, 0, "a filter")?;
                let mut command = doc! { "findAndModify": name, "query": filter };
                let options_at = if method == "findOneAndDelete" {
                    command.insert("remove", true);
                    1
                } else {
                    let update = args.get(1).cloned().context("the changes to make")?;
                    command.insert("update", update);
                    2
                };
                if let Some(mut options) = optional_document(args, options_at)? {
                    // The shell's names for what the command calls otherwise.
                    if let Some(projection) = options.remove("projection") {
                        options.insert("fields", projection);
                    }
                    if let Some(Bson::String(after)) = options.remove("returnDocument") {
                        options.insert("new", after == "after");
                    }
                    if let Some(new) = options.remove("returnNewDocument") {
                        options.insert("new", new);
                    }
                    command.extend(options);
                }
                let reply = db.run_command(command).run().map_err(|e| self.error(e))?;
                let found = match reply.get("value") {
                    Some(Bson::Document(found)) => vec![Ok(found.clone())],
                    _ => Vec::new(),
                };
                self.emit(found, sink)
            }
            "drop" => self.command(db, doc! { "drop": name }, sink),
            "createIndex" | "createIndexes" => {
                let keys: Vec<Document> = match (method, args.first()) {
                    ("createIndex", Some(Bson::Document(keys))) => vec![keys.clone()],
                    ("createIndexes", Some(Bson::Array(list))) => list
                        .iter()
                        .map(|k| k.as_document().cloned().context("index keys are documents"))
                        .collect::<Result<_>>()?,
                    _ => bail!("{method} takes the index's keys, such as {{ email: 1 }}"),
                };
                let options = optional_document(args, 1)?.unwrap_or_default();
                let indexes: Vec<Bson> = keys
                    .into_iter()
                    .map(|keys| {
                        let mut index = doc! { "key": keys.clone() };
                        index.extend(options.clone());
                        if !index.contains_key("name") {
                            index.insert("name", index_name(&keys));
                        }
                        Bson::Document(index)
                    })
                    .collect();
                self.command(db, doc! { "createIndexes": name, "indexes": indexes }, sink)
            }
            "dropIndex" | "dropIndexes" => {
                let index = args.first().cloned().unwrap_or(Bson::String("*".into()));
                self.command(db, doc! { "dropIndexes": name, "index": index }, sink)
            }
            "getIndexes" => {
                let cursor = db
                    .run_cursor_command(doc! { "listIndexes": name })
                    .run()
                    .map_err(|e| self.error(e))?;
                self.emit(cursor, sink)
            }
            "renameCollection" => {
                let to = string_arg(args, 0, "the new name")?;
                let mut command = doc! {
                    "renameCollection": format!("{}.{name}", db.name()),
                    "to": format!("{}.{to}", db.name()),
                };
                if let Some(Bson::Boolean(drop)) = args.get(1) {
                    command.insert("dropTarget", *drop);
                }
                self.command(&self.client.database("admin"), command, sink)
            }
            "stats" => {
                let cursor = db
                    .run_cursor_command(doc! {
                        "aggregate": name,
                        "pipeline": [{ "$collStats": { "storageStats": {} } }],
                        "cursor": {},
                    })
                    .run()
                    .map_err(|e| self.error(e))?;
                self.emit(cursor, sink)
            }
            other => bail!("db.{name}.{other}() isn't known here"),
        }
    }

    /// Runs a command and shows its reply.
    fn command(&self, db: &Database, command: Document, sink: &mut dyn RowSink) -> Result<()> {
        let reply = db.run_command(command).run().map_err(|e| self.error(e))?;
        self.emit_reply(reply, sink)
    }

    /// Runs an `insert`, `update` or `delete` command, reporting the
    /// documents it changed. These commands answer `ok` with the errors
    /// inside, so the reply is checked.
    fn write(&self, db: &Database, command: Document, sink: &mut dyn RowSink) -> Result<()> {
        let reply = db.run_command(command).run().map_err(|e| self.error(e))?;
        check_write(&reply)?;
        let upserted = reply.get_array("upserted").map_or(0, Vec::len) as i64;
        let changed = match reply.get("nModified") {
            Some(modified) => number(modified) + upserted,
            None => reply.get("n").map_or(0, number),
        };
        sink.affected(changed.max(0) as u64);
        Ok(())
    }

    /// A command's reply: the documents of a cursor's first batch, or the
    /// reply itself as one row.
    fn emit_reply(&self, reply: Document, sink: &mut dyn RowSink) -> Result<()> {
        if let Ok(cursor) = reply.get_document("cursor")
            && let Ok(batch) = cursor
                .get_array("firstBatch")
                .or_else(|_| cursor.get_array("nextBatch"))
        {
            let documents = batch.iter().filter_map(Bson::as_document).cloned();
            return self.emit(documents.map(Ok), sink);
        }
        self.emit(std::iter::once(Ok(reply)), sink)
    }

    /// Hands documents to `sink` as rows: `_id` and then each field in the
    /// order first seen. The columns are settled after the first documents;
    /// a field first seen later adds a column and sends the rows again.
    fn emit(
        &self,
        documents: impl IntoIterator<Item = mongodb::error::Result<Document>>,
        sink: &mut dyn RowSink,
    ) -> Result<()> {
        let mut documents = documents.into_iter();
        let mut first = Vec::new();
        for document in documents.by_ref() {
            self.check_cancelled()?;
            first.push(document.map_err(|e| self.error(e))?);
            if first.len() >= FIRST_ROWS {
                break;
            }
        }
        let mut columns = Columns::default();
        // A command's reply has no `_id`; documents do, and an empty result
        // still shows that column.
        if first.is_empty() || first.iter().any(|d| d.contains_key("_id")) {
            columns.add("_id");
        }
        for document in &first {
            columns.add_all(document);
        }
        sink.columns(columns.names.clone());
        let mut builder = RowBuilder::new(sink.cell_limit());
        let mut rows: Vec<Row> = Vec::new();
        for document in &first {
            let row = columns.row(document, &mut builder);
            rows.push(row.clone());
            if !sink.row(row) {
                return Ok(());
            }
        }
        for document in documents {
            self.check_cancelled()?;
            let document = document.map_err(|e| self.error(e))?;
            if columns.add_all(&document) {
                sink.columns(columns.names.clone());
                for row in &rows {
                    if !sink.row(row.clone()) {
                        return Ok(());
                    }
                }
            }
            let row = columns.row(&document, &mut builder);
            rows.push(row.clone());
            if !sink.row(row) {
                break;
            }
        }
        Ok(())
    }

    /// The `_id` a key from the grid stands for. The value a page ended on
    /// is known exactly; another is read from its text.
    fn id_filter(&self, text: Option<&str>) -> Result<Bson> {
        let Some(text) = text else {
            bail!("no _id to find the document by");
        };
        if let Some((shown, id)) = &self.last_id
            && shown == text
        {
            return Ok(id.clone());
        }
        let candidates = candidates(text);
        Ok(match candidates.as_slice() {
            [one] => one.clone(),
            _ => Bson::Document(doc! { "$in": candidates }),
        })
    }

    fn apply_all(
        &mut self,
        relation: &Relation,
        changes: &[RowChange],
        mut session: Option<&mut ClientSession>,
        applied: &mut usize,
    ) -> Result<u64> {
        let coll = self.collection(relation);
        let key_of = |key: &[ColumnValue]| {
            key.iter()
                .find(|(name, _)| name == "_id")
                .and_then(|(_, value)| value.clone())
        };
        let mut changed = 0;
        for change in changes {
            match change {
                RowChange::Update { key, values, .. } => {
                    let id = self.id_filter(key_of(key).as_deref())?;
                    let filter = doc! { "_id": id };
                    // The current values decide how the new text is read,
                    // so a string stays a string and a long a long.
                    let mut projection = Document::new();
                    for (column, _) in values {
                        projection.insert(column.as_str(), 1);
                    }
                    let mut find = coll.find_one(filter.clone()).projection(projection);
                    if let Some(session) = session.as_deref_mut() {
                        find = find.session(session);
                    }
                    let Some(current) = find.run().map_err(driver_error)? else {
                        bail!(
                            "a document was changed or deleted by someone else; reload and try again"
                        );
                    };
                    let mut set = Document::new();
                    for (column, value) in values {
                        let value = match value {
                            None => Bson::Null,
                            Some(text) => read_cell(text, current.get(column)),
                        };
                        set.insert(column.as_str(), value);
                    }
                    let mut update = coll.update_one(filter, doc! { "$set": set });
                    if let Some(session) = session.as_deref_mut() {
                        update = update.session(session);
                    }
                    let result = update.run().map_err(driver_error)?;
                    if result.matched_count == 0 {
                        bail!(
                            "a document was changed or deleted by someone else; reload and try again"
                        );
                    }
                    changed += result.matched_count;
                }
                RowChange::Insert { values } => {
                    // A field left empty is left out: a document without a
                    // field is how it has no value.
                    let mut document = Document::new();
                    for (column, value) in values {
                        if let Some(text) = value.as_deref().filter(|t| !t.is_empty()) {
                            document.insert(column.as_str(), read_cell(text, None));
                        }
                    }
                    let mut insert = coll.insert_one(document);
                    if let Some(session) = session.as_deref_mut() {
                        insert = insert.session(session);
                    }
                    insert.run().map_err(driver_error)?;
                    changed += 1;
                }
                RowChange::Delete { key, .. } => {
                    let id = self.id_filter(key_of(key).as_deref())?;
                    let mut delete = coll.delete_one(doc! { "_id": id });
                    if let Some(session) = session.as_deref_mut() {
                        delete = delete.session(session);
                    }
                    let result = delete.run().map_err(driver_error)?;
                    if result.deleted_count == 0 {
                        bail!(
                            "a document was changed or deleted by someone else; reload and try again"
                        );
                    }
                    changed += result.deleted_count;
                }
            }
            *applied += 1;
        }
        Ok(changed)
    }
}

/// A result's columns, in the order fields were first seen.
#[derive(Default)]
struct Columns {
    names: Vec<String>,
    index: HashMap<String, usize>,
}

impl Columns {
    fn add(&mut self, name: &str) -> bool {
        if self.index.contains_key(name) {
            return false;
        }
        self.index.insert(name.to_string(), self.names.len());
        self.names.push(name.to_string());
        true
    }

    /// Adds the fields of a document not seen before; returns whether any were.
    fn add_all(&mut self, document: &Document) -> bool {
        let mut added = false;
        for key in document.keys() {
            added |= self.add(key);
        }
        added
    }

    fn row(&self, document: &Document, builder: &mut RowBuilder) -> Row {
        for name in &self.names {
            builder.push(document.get(name).and_then(cell).as_deref());
        }
        builder.finish()
    }
}

impl Connection for MongoConnection {
    fn kind(&self) -> DriverKind {
        DriverKind::Mongodb
    }

    fn describe(&self) -> String {
        self.description.clone()
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        Some(Arc::new(MongoCanceller {
            client: self.client.clone(),
            comment: self.comment.clone(),
            cancelled: self.cancelled.clone(),
        }))
    }

    fn relations(&mut self) -> Result<Vec<Relation>> {
        let mut relations = Vec::new();
        for name in self.database_names() {
            let db = self.client.database(&name);
            // Users who may read only some collections can still list those.
            let listed = db
                .run_cursor_command(doc! {
                    "listCollections": 1,
                    "nameOnly": true,
                    "authorizedCollections": true,
                })
                .run();
            let listed = match listed {
                Ok(cursor) => cursor.collect::<Result<Vec<_>, _>>(),
                Err(error) => Err(error),
            };
            let collections = match listed {
                Ok(collections) => collections,
                // The connected database must list; another the user can't
                // read is left out.
                Err(error) if name == self.home => return Err(driver_error(error)),
                Err(_) => continue,
            };
            let mut found: Vec<Relation> = collections
                .iter()
                .filter_map(|spec| {
                    let collection = spec.get_str("name").ok()?;
                    if collection.starts_with("system.") {
                        return None;
                    }
                    let kind = match spec.get_str("type").unwrap_or("collection") {
                        "view" => RelationKind::View,
                        _ => RelationKind::Table,
                    };
                    Some(Relation {
                        schema: Some(name.clone()),
                        name: collection.to_string(),
                        kind,
                    })
                })
                .collect();
            found.sort_by(|a, b| a.name.cmp(&b.name));
            relations.extend(found);
        }
        Ok(relations)
    }

    fn stream(&mut self, text: &str, sink: &mut dyn RowSink) -> Result<()> {
        self.cancelled.store(false, Ordering::SeqCst);
        let statements = split_statements(text)?
            .iter()
            .map(|s| parse_statement(s))
            .collect::<Result<Vec<_>>>()?;
        for statement in &statements {
            if self.read_only && statement.writes() {
                bail!("{}, and this connection is read-only", statement.what());
            }
            self.run(statement, sink)?;
        }
        Ok(())
    }

    /// Fields and their types from the first documents, since a collection
    /// has no schema of its own; indexes from the server.
    fn structure(&mut self, relation: &Relation) -> Result<TableStructure> {
        let coll = self.collection(relation);
        let sample: Vec<Document> = coll
            .find(Document::new())
            .limit(SAMPLE_SIZE)
            .run()
            .map_err(driver_error)?
            .collect::<Result<_, _>>()
            .map_err(driver_error)?;
        let mut columns = Columns::default();
        columns.add("_id");
        for document in &sample {
            columns.add_all(document);
        }
        let mut types: Vec<Vec<&'static str>> = vec![Vec::new(); columns.names.len()];
        let mut present = vec![0usize; columns.names.len()];
        for document in &sample {
            for (key, value) in document {
                let col = columns.index[key.as_str()];
                present[col] += 1;
                let name = type_name(value);
                if !types[col].contains(&name) {
                    types[col].push(name);
                }
            }
        }
        let columns = columns
            .names
            .iter()
            .enumerate()
            .map(|(col, name)| {
                let missing = present[col] < sample.len();
                let mut kinds = types[col].clone();
                if kinds.is_empty() {
                    kinds.push(if name == "_id" { "objectId" } else { "null" });
                }
                ColumnInfo {
                    name: name.clone(),
                    data_type: kinds.join(" | "),
                    nullable: name != "_id" && (missing || kinds.contains(&"null")),
                    default: None,
                    primary_key: name == "_id",
                }
            })
            .collect();
        // A view has no indexes of its own.
        let indexes = if relation.kind == RelationKind::View {
            Vec::new()
        } else {
            coll.list_indexes()
                .run()
                .map_err(driver_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(driver_error)?
                .into_iter()
                .map(|index| {
                    let name = index
                        .options
                        .as_ref()
                        .and_then(|o| o.name.clone())
                        .unwrap_or_default();
                    let primary = name == "_id_";
                    IndexInfo {
                        partial: false,
                        columns: index.keys.keys().cloned().collect(),
                        unique: primary
                            || index.options.as_ref().and_then(|o| o.unique) == Some(true),
                        primary,
                        name,
                    }
                })
                .collect()
        };
        Ok(TableStructure {
            columns,
            indexes,
            foreign_keys: Vec::new(),
        })
    }

    fn fetch_page(&mut self, relation: &Relation, page: &PageRequest) -> Result<QueryResult> {
        let started = std::time::Instant::now();
        self.cancelled.store(false, Ordering::SeqCst);
        let mut filter = filter_document(&page.filters, page.condition.as_deref())?;
        let (sort, descending) = match &page.order_by {
            Some((column, direction)) => {
                let order = match direction {
                    SortDirection::Ascending => 1,
                    SortDirection::Descending => -1,
                };
                let mut sort = doc! { column.as_str(): order };
                if column != "_id" {
                    sort.insert("_id", 1);
                }
                (sort, order < 0)
            }
            None => (doc! { "_id": 1 }, false),
        };
        // Seek past the last `_id` when its exact value is known, which the
        // `_id` index finds however deep the page is.
        let seek = page
            .after
            .as_ref()
            .filter(|_| page.can_seek())
            .and_then(|after| after.first())
            .and_then(|after| match &self.last_id {
                Some((shown, id)) if shown == after => Some(id.clone()),
                _ => None,
            });
        if let Some(id) = &seek {
            // `$expr` compares across types, as the sort orders them, where
            // `$gt` would only find `_id`s of the same type; the server still
            // reads it from the index, from the value to the end.
            let op = if descending { "$lt" } else { "$gt" };
            let after = doc! { "$expr": { op: ["$_id", { "$literal": id.clone() }] } };
            filter = if filter.is_empty() {
                after
            } else {
                doc! { "$and": [filter, after] }
            };
        }
        let coll = self.collection(relation);
        let mut find = coll
            .find(filter)
            .sort(sort)
            .limit(page.limit.min(i64::MAX as u64) as i64)
            .comment(comment_value(&self.comment));
        if seek.is_none() {
            find = find.skip(page.offset);
        }
        let documents: Vec<Document> = find
            .run()
            .map_err(|e| self.error(e))?
            .collect::<Result<_, _>>()
            .map_err(|e| self.error(e))?;
        self.last_id = documents
            .last()
            .and_then(|d| d.get("_id"))
            .map(|id| (cell(id).unwrap_or_default(), id.clone()));
        let mut collect = super::Collect::new(super::Limits {
            cell_bytes: page.cell_bytes,
            ..super::Limits::default()
        });
        self.emit(documents.into_iter().map(Ok), &mut collect)?;
        Ok(collect.finish(started.elapsed()))
    }

    fn fetch_value(
        &mut self,
        relation: &Relation,
        key: &[ColumnValue],
        column: &str,
    ) -> Result<Option<String>> {
        let id = key
            .iter()
            .find(|(name, _)| name == "_id")
            .and_then(|(_, value)| value.as_deref());
        let id = self.id_filter(id)?;
        let found = self
            .collection(relation)
            .find_one(doc! { "_id": id })
            .projection(doc! { column: 1 })
            .run()
            .map_err(driver_error)?;
        match found {
            Some(document) => Ok(document.get(column).and_then(cell)),
            None => bail!("the document is gone; reload and try again"),
        }
    }

    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64> {
        if self.read_only {
            bail!("this connection is read-only");
        }
        if relation.kind == RelationKind::View {
            bail!("a view's documents can't be edited; edit the collection it reads");
        }
        let mut applied = 0;
        if !self.transactions {
            // A standalone server has no transactions: changes apply in
            // order, and an error says how many went through.
            return self
                .apply_all(relation, changes, None, &mut applied)
                .map_err(|error| match applied {
                    0 => error,
                    n => error.context(format!(
                        "{n} of {} changes were applied before this; the server has no transactions to undo them",
                        changes.len()
                    )),
                });
        }
        let mut session = self.client.start_session().run().map_err(driver_error)?;
        session.start_transaction().run().map_err(driver_error)?;
        match self.apply_all(relation, changes, Some(&mut session), &mut applied) {
            Ok(changed) => {
                session.commit_transaction().run().map_err(driver_error)?;
                Ok(changed)
            }
            Err(error) => {
                let _ = session.abort_transaction().run();
                Err(error)
            }
        }
    }

    /// The statements that make it again: `createCollection` with its
    /// options or `createView` with its pipeline, then each index, as the
    /// editor runs them.
    fn definition(&mut self, relation: &Relation) -> Result<String> {
        let db = self.database(relation);
        let spec = db
            .run_cursor_command(doc! { "listCollections": 1, "filter": { "name": &relation.name } })
            .run()
            .map_err(driver_error)?
            .next()
            .transpose()
            .map_err(driver_error)?
            .with_context(|| format!("{} is gone", relation.name))?;
        let name = json!(relation.name).to_string();
        let pretty = |value: &Bson| {
            serde_json::to_string_pretty(&value.clone().into_relaxed_extjson()).unwrap_or_default()
        };
        let mut options = spec.get_document("options").cloned().unwrap_or_default();
        let mut text = String::new();
        if spec.get_str("type").is_ok_and(|t| t == "view") {
            let source = options
                .remove("viewOn")
                .unwrap_or(Bson::String(String::new()));
            let pipeline = options
                .remove("pipeline")
                .unwrap_or(Bson::Array(Vec::new()));
            text += &format!(
                "db.createView({name}, {}, {}",
                pretty(&source),
                pretty(&pipeline)
            );
            if !options.is_empty() {
                text += &format!(", {}", pretty(&Bson::Document(options)));
            }
            text += ")\n";
            return Ok(text);
        }
        if options.is_empty() {
            text += &format!("db.createCollection({name})\n");
        } else {
            text += &format!(
                "db.createCollection({name}, {})\n",
                pretty(&Bson::Document(options))
            );
        }
        let indexes = db
            .run_cursor_command(doc! { "listIndexes": &relation.name })
            .run()
            .map_err(driver_error)?;
        for index in indexes {
            let mut index = index.map_err(driver_error)?;
            if index.get_str("name").is_ok_and(|n| n == "_id_") {
                continue;
            }
            let keys = index
                .remove("key")
                .unwrap_or(Bson::Document(Document::new()));
            index.remove("v");
            index.remove("ns");
            text += &format!(
                "db.getCollection({name}).createIndex({}, {})\n",
                compact(&keys),
                compact(&Bson::Document(index))
            );
        }
        Ok(text)
    }

    fn writes(&mut self, text: &str) -> Result<bool> {
        let Ok(statements) = split_statements(text) else {
            return Ok(true);
        };
        Ok(statements
            .iter()
            .any(|s| parse_statement(s).map_or(true, |s| s.writes())))
    }
}

/// An error as the server put it, without the driver's wrapping.
fn driver_error(error: mongodb::error::Error) -> anyhow::Error {
    use mongodb::error::{ErrorKind, WriteFailure};
    match &*error.kind {
        ErrorKind::Command(command) => {
            anyhow!(
                "{} ({}): {}",
                command.code_name,
                command.code,
                command.message
            )
        }
        ErrorKind::Write(WriteFailure::WriteError(write)) => {
            anyhow!("{} (code {})", write.message, write.code)
        }
        ErrorKind::Write(WriteFailure::WriteConcernError(concern)) => {
            anyhow!("write concern error: {}", concern.message)
        }
        ErrorKind::Authentication { message, .. } => anyhow!("authentication failed: {message}"),
        ErrorKind::DnsResolve { message, .. } | ErrorKind::InvalidArgument { message, .. } => {
            anyhow!("{message}")
        }
        // The reason a server couldn't be reached is buried in a dump of
        // the topology: `… Error: Kind: I/O error: …, labels: …`.
        ErrorKind::ServerSelection { message, .. } => {
            let reason = message.split_once("Error: Kind: ").map(|(_, rest)| {
                rest.split_once(", labels:")
                    .map_or(rest, |(reason, _)| reason)
            });
            match reason {
                Some(reason) => anyhow!("{reason}"),
                None => anyhow!("{message}"),
            }
        }
        _ => anyhow!("{error}"),
    }
}

/// Fails on the errors a write command answers `ok` with.
fn check_write(reply: &Document) -> Result<()> {
    if let Ok(errors) = reply.get_array("writeErrors")
        && let Some(Bson::Document(first)) = errors.first()
    {
        let n = reply.get("n").map_or(0, number);
        let message = first.get_str("errmsg").unwrap_or("write failed");
        let code = first.get("code").map_or(0, number);
        if n > 0 {
            bail!("{message} (code {code}); {n} documents were written before it");
        }
        bail!("{message} (code {code})");
    }
    if let Ok(error) = reply.get_document("writeConcernError") {
        bail!(
            "write concern error: {}",
            error.get_str("errmsg").unwrap_or("unknown")
        );
    }
    Ok(())
}

fn number(value: &Bson) -> i64 {
    match value {
        Bson::Int32(n) => *n as i64,
        Bson::Int64(n) => *n,
        Bson::Double(n) => *n as i64,
        _ => 0,
    }
}

fn comment_value(comment: &str) -> Bson {
    Bson::String(comment.to_string())
}

fn result_row(sink: &mut dyn RowSink, text: &str) {
    sink.columns(vec!["result".into()]);
    let mut builder = RowBuilder::new(sink.cell_limit());
    builder.push(Some(text));
    sink.row(builder.finish());
}

/// A value as its cell shows it: a string as it is, anything else as relaxed
/// Extended JSON. NULL for null.
fn cell(value: &Bson) -> Option<String> {
    match value {
        Bson::Null | Bson::Undefined => None,
        Bson::String(text) => Some(text.clone()),
        other => Some(compact(other)),
    }
}

fn compact(value: &Bson) -> String {
    value.clone().into_relaxed_extjson().to_string()
}

/// The name mongosh gives an index: `email_1`, `a_1_b_-1`.
fn index_name(keys: &Document) -> String {
    keys.iter()
        .map(|(key, value)| match value {
            Bson::String(kind) => format!("{key}_{kind}"),
            other => format!("{key}_{}", number(other)),
        })
        .collect::<Vec<_>>()
        .join("_")
}

/// mongosh's names for BSON types, as `$type` takes them.
fn type_name(value: &Bson) -> &'static str {
    match value.element_type() {
        ElementType::Double => "double",
        ElementType::String => "string",
        ElementType::EmbeddedDocument => "object",
        ElementType::Array => "array",
        ElementType::Binary => "binData",
        ElementType::Undefined => "undefined",
        ElementType::ObjectId => "objectId",
        ElementType::Boolean => "bool",
        ElementType::DateTime => "date",
        ElementType::Null => "null",
        ElementType::RegularExpression => "regex",
        ElementType::DbPointer => "dbPointer",
        ElementType::JavaScriptCode => "javascript",
        ElementType::Symbol => "symbol",
        ElementType::JavaScriptCodeWithScope => "javascriptWithScope",
        ElementType::Int32 => "int",
        ElementType::Timestamp => "timestamp",
        ElementType::Int64 => "long",
        ElementType::Decimal128 => "decimal",
        ElementType::MaxKey => "maxKey",
        ElementType::MinKey => "minKey",
    }
}

/// Reads a value typed in the editor or a cell: Extended JSON or JSON5,
/// with the shell's helpers. `None` when it isn't one.
fn parse_value(text: &str) -> Option<Bson> {
    let json5 = to_json5(text).ok()?;
    let value: serde_json::Value = json5::from_str(&json5).ok()?;
    Bson::try_from(value).ok()
}

/// What a cell's new text holds, read in the type the field had: a string
/// stays a string, a number keeps its kind of number. A new field, or one
/// whose text doesn't fit its type, is read as Extended JSON, or else kept
/// as a string.
fn read_cell(text: &str, current: Option<&Bson>) -> Bson {
    let trimmed = text.trim();
    match current {
        Some(Bson::String(_)) => return Bson::String(text.to_string()),
        Some(Bson::Int32(_)) if let Ok(n) = trimmed.parse::<i32>() => return Bson::Int32(n),
        Some(Bson::Int32(_) | Bson::Int64(_)) if let Ok(n) = trimmed.parse::<i64>() => {
            return Bson::Int64(n);
        }
        Some(Bson::Double(_)) if let Ok(n) = trimmed.parse::<f64>() => return Bson::Double(n),
        Some(Bson::Decimal128(_)) if trimmed.parse::<f64>().is_ok() => {
            if let Ok(value) = Bson::try_from(json!({ "$numberDecimal": trimmed })) {
                return value;
            }
        }
        Some(Bson::ObjectId(_)) if let Ok(id) = ObjectId::parse_str(trimmed) => {
            return Bson::ObjectId(id);
        }
        Some(Bson::DateTime(_)) if let Some(date) = parse_date(trimmed) => {
            return Bson::DateTime(date);
        }
        _ => {}
    }
    parse_value(text).unwrap_or_else(|| Bson::String(text.to_string()))
}

/// A date as people write it: RFC 3339, or just the day.
fn parse_date(text: &str) -> Option<bson::DateTime> {
    if !text
        .as_bytes()
        .get(..5)
        .is_some_and(|head| head[..4].iter().all(u8::is_ascii_digit) && head[4] == b'-')
    {
        return None;
    }
    bson::DateTime::parse_rfc3339_str(normalize_date(text)).ok()
}

/// `2024-01-02` and `2024-01-02T03:04:05` as full RFC 3339 times in UTC.
fn normalize_date(text: &str) -> String {
    let text = text.trim();
    if text.len() == 10 {
        return format!("{text}T00:00:00Z");
    }
    let time = text.get(11..).unwrap_or_default();
    if text.ends_with(['Z', 'z']) || time.contains('+') || time.contains('-') {
        text.to_string()
    } else {
        format!("{text}Z")
    }
}

/// The values a filter's text may stand for: what it reads as, an ObjectId
/// for 24 hex digits, a date for a date, and always the text itself, so a
/// filter matches the field whichever of them it holds.
fn candidates(text: &str) -> Vec<Bson> {
    let mut values = Vec::new();
    let trimmed = text.trim();
    if let Some(value) = parse_value(trimmed)
        && value != Bson::String(text.to_string())
    {
        values.push(value);
    }
    if trimmed.len() == 24
        && let Ok(id) = ObjectId::parse_str(trimmed)
    {
        values.push(Bson::ObjectId(id));
    }
    if let Some(date) = parse_date(trimmed) {
        values.push(Bson::DateTime(date));
    }
    values.push(Bson::String(text.to_string()));
    values
}

/// A `$regex` match for a pattern, ignoring case.
fn regex(pattern: String) -> Document {
    doc! { "$regex": pattern, "$options": "i" }
}

fn escape_regex(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\^$.|?*+()[]{}/-#".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// A `find` filter for a page's filters and condition.
fn filter_document(filters: &[Filter], condition: Option<&str>) -> Result<Document> {
    let mut clauses: Vec<Document> = filters
        .iter()
        .map(|filter| {
            let column = filter.column.as_str();
            let either = |op: &str| {
                let clauses: Vec<Document> = candidates(&filter.value)
                    .into_iter()
                    .map(|value| doc! { column: { op: value } })
                    .collect();
                match clauses.as_slice() {
                    [one] => one.clone(),
                    _ => doc! { "$or": clauses },
                }
            };
            let escaped = escape_regex(&filter.value);
            match filter.op {
                FilterOp::Eq => doc! { column: { "$in": candidates(&filter.value) } },
                FilterOp::Ne => doc! { column: { "$nin": candidates(&filter.value) } },
                FilterOp::Lt => either("$lt"),
                FilterOp::Le => either("$lte"),
                FilterOp::Gt => either("$gt"),
                FilterOp::Ge => either("$gte"),
                FilterOp::Contains => doc! { column: regex(escaped) },
                FilterOp::NotContains => doc! { column: { "$not": regex(escaped) } },
                FilterOp::StartsWith => doc! { column: regex(format!("^{escaped}")) },
                FilterOp::EndsWith => doc! { column: regex(format!("{escaped}$")) },
                FilterOp::In => {
                    let values: Vec<Bson> = filter
                        .value
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .flat_map(candidates)
                        .collect();
                    doc! { column: { "$in": values } }
                }
                FilterOp::IsNull => doc! { column: Bson::Null },
                FilterOp::IsNotNull => doc! { column: { "$ne": Bson::Null } },
            }
        })
        .collect();
    if let Some(condition) = condition.map(str::trim).filter(|c| !c.is_empty()) {
        match parse_value(condition) {
            Some(Bson::Document(document)) => clauses.push(document),
            _ => bail!("a condition is a filter document, such as {{ age: {{ $gt: 30 }} }}"),
        }
    }
    Ok(match clauses.len() {
        0 => Document::new(),
        1 => clauses.remove(0),
        _ => doc! { "$and": clauses },
    })
}

/// How the driver is to use TLS, and the file it reads a separate
/// certificate and key from.
fn tls_settings(params: &ConnectParams, timeout: Duration) -> Result<(Tls, Option<KeyFile>)> {
    if matches!(params.ssl, SslMode::Disable | SslMode::Prefer) {
        // MongoDB has no way to offer TLS on a plain port, so "prefer"
        // connects plainly, as Redis does.
        return Ok((Tls::Disabled, None));
    }
    let (cert, key_file) = client_identity(&params.tls)?;
    // The driver checks the chain and the name together, against the host
    // it connects to. Checking the chain alone, or the name of a host
    // reached through a tunnel, is done here with a handshake of our own
    // first, and the driver is then told to accept the certificate.
    let check_here = params.ssl == SslMode::VerifyCa
        || (params.ssl == SslMode::VerifyFull && !params.tls_host.is_empty());
    if check_here {
        if params.options.get("srv").is_some_and(|s| s == "true") {
            bail!(
                "a mongodb+srv:// connection checks the whole certificate; use Verify full, or Require"
            );
        }
        check_certificates(params, timeout)?;
    }
    let options = TlsOptions::builder()
        .allow_invalid_certificates(params.ssl == SslMode::Require || check_here)
        .ca_file_path((!params.tls.ca.is_empty()).then(|| PathBuf::from(&params.tls.ca)))
        .cert_key_file_path(cert)
        .build();
    Ok((Tls::Enabled(options), key_file))
}

/// The driver reads a client certificate and its key from one file. Given
/// two, they are put together in a private temporary file.
fn client_identity(files: &TlsFiles) -> Result<(Option<PathBuf>, Option<KeyFile>)> {
    if files.cert.is_empty() {
        if !files.key.is_empty() {
            bail!("a client key needs its certificate");
        }
        return Ok((None, None));
    }
    if files.key.is_empty() || files.key == files.cert {
        return Ok((Some(PathBuf::from(&files.cert)), None));
    }
    let read = |path: &str| std::fs::read(path).with_context(|| format!("couldn't read {path}"));
    let mut pem = read(&files.cert)?;
    pem.push(b'\n');
    pem.extend(read(&files.key)?);
    static FILES: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "shokai-mongodb-{}-{}.pem",
        std::process::id(),
        FILES.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&path)
        .with_context(|| format!("couldn't write {}", path.display()))?;
    let key_file = KeyFile(path.clone());
    file.write_all(&pem)?;
    Ok((Some(path), Some(key_file)))
}

/// A TLS handshake with each host, checking its certificate as the mode
/// says, against `tls_host` when tunnelled.
fn check_certificates(params: &ConnectParams, timeout: Duration) -> Result<()> {
    let config = Arc::new(super::tls::client_config(params.ssl, &params.tls)?);
    for host in params
        .host
        .split(',')
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        let (address, port) = split_host_port(host)?;
        let port = port.or(params.port).unwrap_or(27017);
        let name = if params.tls_host.is_empty() {
            address.clone()
        } else {
            params.tls_host.clone()
        };
        let server_name = ServerName::try_from(name.clone())
            .with_context(|| format!("{name} isn't a host name TLS can check"))?;
        let mut tls = rustls::ClientConnection::new(config.clone(), server_name)?;
        let socket = (address.as_str(), port)
            .to_socket_addrs()
            .with_context(|| format!("couldn't find {address}"))?
            .next()
            .with_context(|| format!("couldn't find {address}"))?;
        let mut stream = TcpStream::connect_timeout(&socket, timeout)
            .with_context(|| format!("couldn't reach {address}:{port}"))?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        while tls.is_handshaking() {
            tls.complete_io(&mut stream)
                .with_context(|| format!("the certificate of {name} didn't pass"))?;
        }
    }
    Ok(())
}

/// One editor statement, taken apart.
#[derive(Debug)]
enum Statement {
    Show(String),
    Use(String),
    /// `db.method(…)`.
    Database {
        method: String,
        args: Vec<Bson>,
    },
    /// `db.collection.method(…)`, and what is chained after it.
    Collection {
        name: String,
        method: String,
        args: Vec<Bson>,
        chain: Vec<(String, Vec<Bson>)>,
    },
}

impl Statement {
    fn writes(&self) -> bool {
        match self {
            Statement::Show(_) | Statement::Use(_) => false,
            Statement::Database { method, args } => match method.as_str() {
                "getName" | "getCollectionNames" | "stats" => false,
                "runCommand" | "adminCommand" => match args.first() {
                    Some(Bson::Document(command)) => command.keys().next().is_none_or(|name| {
                        !READ_COMMANDS.contains(&name.as_str())
                            || (name == "aggregate" && pipeline_writes(command.get("pipeline")))
                    }),
                    _ => true,
                },
                _ => true,
            },
            Statement::Collection { method, args, .. } => match method.as_str() {
                "find"
                | "findOne"
                | "countDocuments"
                | "count"
                | "estimatedDocumentCount"
                | "distinct"
                | "getIndexes"
                | "stats" => false,
                "aggregate" => pipeline_writes(args.first()),
                _ => true,
            },
        }
    }

    /// The statement, for a message.
    fn what(&self) -> String {
        match self {
            Statement::Show(what) => format!("show {what}"),
            Statement::Use(name) => format!("use {name}"),
            Statement::Database { method, .. } => format!("db.{method}() writes"),
            Statement::Collection { name, method, .. } => format!("db.{name}.{method}() writes"),
        }
    }
}

/// Whether an aggregation writes its results somewhere: `$out` or `$merge`.
fn pipeline_writes(pipeline: Option<&Bson>) -> bool {
    match pipeline {
        Some(Bson::Array(stages)) => stages.iter().any(|stage| {
            stage
                .as_document()
                .is_some_and(|s| s.contains_key("$out") || s.contains_key("$merge"))
        }),
        _ => false,
    }
}

fn document_arg(args: &[Bson], at: usize, what: &str) -> Result<Document> {
    match args.get(at) {
        Some(Bson::Document(document)) => Ok(document.clone()),
        _ => bail!("expected {what}, a document such as {{ name: \"Ada\" }}"),
    }
}

fn optional_document(args: &[Bson], at: usize) -> Result<Option<Document>> {
    match args.get(at) {
        None | Some(Bson::Null) => Ok(None),
        Some(Bson::Document(document)) => Ok(Some(document.clone())),
        Some(other) => bail!("expected a document, not {}", compact(other)),
    }
}

fn string_arg(args: &[Bson], at: usize, what: &str) -> Result<String> {
    match args.get(at) {
        Some(Bson::String(text)) => Ok(text.clone()),
        _ => bail!("expected {what}, as a quoted string"),
    }
}

fn number_arg(args: &[Bson], what: &str) -> Result<Bson> {
    match args.first() {
        Some(value @ (Bson::Int32(_) | Bson::Int64(_))) => Ok(value.clone()),
        Some(Bson::Double(n)) if n.fract() == 0.0 => Ok(Bson::Int64(*n as i64)),
        _ => bail!(".{what}() takes a whole number"),
    }
}

/// Splits the editor's text into statements: at `;`, and at line ends
/// outside brackets unless the next line goes on with `.method()`.
/// Comments are dropped.
fn split_statements(text: &str) -> Result<Vec<String>> {
    let chars: Vec<char> = text.chars().collect();
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut i = 0;
    let mut finish = |current: &mut String| {
        let statement = current.trim().to_string();
        if !statement.is_empty() {
            statements.push(statement);
        }
        current.clear();
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' | '\'' | '`' => {
                let end = skip_string(&chars, i)?;
                current.extend(&chars[i..end]);
                i = end;
                continue;
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
                current.push(' ');
                continue;
            }
            '/' if regex_allowed(&current) => {
                let end = skip_regex(&chars, i)?;
                current.extend(&chars[i..end]);
                i = end;
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ';' if depth <= 0 => {
                finish(&mut current);
                i += 1;
                continue;
            }
            '\n' if depth <= 0 => {
                let next = chars[i..].iter().find(|c| !c.is_whitespace());
                let last = current.trim_end().chars().last();
                if next != Some(&'.') && last != Some('.') {
                    finish(&mut current);
                    i += 1;
                    continue;
                }
            }
            _ => {}
        }
        current.push(c);
        i += 1;
    }
    finish(&mut current);
    Ok(statements)
}

/// Where a quoted string that starts at `start` ends, past its quote.
fn skip_string(chars: &[char], start: usize) -> Result<usize> {
    let quote = chars[start];
    let mut i = start + 1;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            c if c == quote => return Ok(i + 1),
            _ => i += 1,
        }
    }
    bail!(
        "a string isn't closed: {}",
        chars[start..].iter().collect::<String>()
    )
}

/// Where a regex literal, `/…/flags`, that starts at `start` ends.
fn skip_regex(chars: &[char], start: usize) -> Result<usize> {
    let mut i = start + 1;
    let mut class = false;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_alphabetic() {
                    i += 1;
                }
                return Ok(i);
            }
            '\n' => break,
            _ => {}
        }
        i += 1;
    }
    bail!("a regular expression isn't closed")
}

/// Whether a `/` after this text starts a regex rather than dividing:
/// where a value is expected.
fn regex_allowed(before: &str) -> bool {
    before
        .trim_end()
        .chars()
        .last()
        .is_none_or(|c| "([{,:=!&|?".contains(c))
}

/// Takes apart `show dbs`, `use app`, `db.users.find({…}).limit(5)`,
/// `db.getCollection("users").find()` and `db.runCommand({…})`.
fn parse_statement(text: &str) -> Result<Statement> {
    let text = text.trim().trim_end_matches(';').trim();
    let words: Vec<&str> = text.split_whitespace().collect();
    match words.as_slice() {
        ["show", what] => return Ok(Statement::Show(what.to_ascii_lowercase())),
        ["use", name] => return Ok(Statement::Use(name.trim_matches(['"', '\'']).to_string())),
        _ => {}
    }
    let chars: Vec<char> = text.chars().collect();
    let mut at = 0;
    let unknown = || {
        anyhow!(
            "not a statement this editor knows: {text}\nTry db.collection.find({{…}}), db.runCommand({{…}}), show collections or use db"
        )
    };
    if !text.starts_with("db") {
        return Err(unknown());
    }
    at += 2;
    let mut path: Vec<String> = Vec::new();
    let mut collection: Option<String> = None;
    let (method, args) = loop {
        skip_whitespace(&chars, &mut at);
        match chars.get(at) {
            Some('.') => {
                at += 1;
                skip_whitespace(&chars, &mut at);
                let name = identifier(&chars, &mut at).ok_or_else(unknown)?;
                skip_whitespace(&chars, &mut at);
                if chars.get(at) == Some(&'(') {
                    let args = call_args(&chars, &mut at)?;
                    if name == "getCollection" && path.is_empty() && collection.is_none() {
                        let Some(Bson::String(name)) = args.first() else {
                            bail!("getCollection takes the collection's name, as a string");
                        };
                        collection = Some(name.clone());
                        continue;
                    }
                    break (name, args);
                }
                path.push(name);
            }
            Some('[') => {
                at += 1;
                skip_whitespace(&chars, &mut at);
                let start = at;
                if !matches!(chars.get(at), Some('"' | '\'')) {
                    return Err(unknown());
                }
                let end = skip_string(&chars, start)?;
                let quoted: String = chars[start..end].iter().collect();
                let name: String = json5::from_str(&quoted)?;
                path.push(name);
                at = end;
                skip_whitespace(&chars, &mut at);
                if chars.get(at) != Some(&']') {
                    return Err(unknown());
                }
                at += 1;
            }
            _ => return Err(unknown()),
        }
    };
    let collection = match (collection, path.is_empty()) {
        (Some(name), true) => Some(name),
        (Some(name), false) => Some(format!("{name}.{}", path.join("."))),
        (None, true) => None,
        (None, false) => Some(path.join(".")),
    };
    let mut chain = Vec::new();
    loop {
        skip_whitespace(&chars, &mut at);
        match chars.get(at) {
            None => break,
            Some('.') => {
                at += 1;
                skip_whitespace(&chars, &mut at);
                let name = identifier(&chars, &mut at).ok_or_else(unknown)?;
                skip_whitespace(&chars, &mut at);
                if chars.get(at) != Some(&'(') {
                    return Err(unknown());
                }
                chain.push((name, call_args(&chars, &mut at)?));
            }
            Some(_) => return Err(unknown()),
        }
    }
    Ok(match collection {
        Some(name) => Statement::Collection {
            name,
            method,
            args,
            chain,
        },
        None if chain.is_empty() => Statement::Database { method, args },
        None => bail!("db.{method}() takes nothing after it"),
    })
}

fn skip_whitespace(chars: &[char], at: &mut usize) {
    while chars.get(*at).is_some_and(|c| c.is_whitespace()) {
        *at += 1;
    }
}

fn identifier(chars: &[char], at: &mut usize) -> Option<String> {
    let start = *at;
    while chars
        .get(*at)
        .is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
    {
        *at += 1;
    }
    (*at > start && !chars[start].is_ascii_digit()).then(|| chars[start..*at].iter().collect())
}

/// The arguments of a call whose `(` is at `at`, read as JSON5 values.
fn call_args(chars: &[char], at: &mut usize) -> Result<Vec<Bson>> {
    let end = closing(chars, *at)?;
    let inner: String = chars[*at + 1..end - 1].iter().collect();
    *at = end;
    parse_args(&inner)
}

/// Where the bracketed text that opens at `start` ends, past its closer.
fn closing(chars: &[char], start: usize) -> Result<usize> {
    let mut depth = 0;
    let mut i = start;
    let mut before = String::new();
    while i < chars.len() {
        match chars[i] {
            '"' | '\'' | '`' => {
                i = skip_string(chars, i)?;
                before.push('"');
                continue;
            }
            '/' if regex_allowed(&before) && !matches!(chars.get(i + 1), Some('/' | '*')) => {
                i = skip_regex(chars, i)?;
                before.push('/');
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(i + 1);
                }
            }
            _ => {}
        }
        if !chars[i].is_whitespace() {
            before.push(chars[i]);
        }
        i += 1;
    }
    bail!("a bracket isn't closed")
}

/// Comma-separated JSON5 values with the shell's helpers.
fn parse_args(text: &str) -> Result<Vec<Bson>> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let json5 = to_json5(text)?;
    let values: Vec<serde_json::Value> = json5::from_str(&format!("[{json5}]"))
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| format!("couldn't read the arguments: {text}"))?;
    values
        .into_iter()
        .map(|value| Bson::try_from(value).map_err(|e| anyhow!("{e}")))
        .collect()
}

/// Rewrites the shell's helpers and regex literals as Extended JSON, which
/// JSON5 can then read: `ObjectId("…")` becomes `{"$oid": "…"}`.
fn to_json5(text: &str) -> Result<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' | '\'' => {
                let end = skip_string(&chars, i)?;
                out.extend(&chars[i..end]);
                i = end;
            }
            '/' if matches!(chars.get(i + 1), Some('/' | '*')) => {
                out.push(c);
                i += 1;
            }
            '/' if regex_allowed(&out) => {
                let end = skip_regex(&chars, i)?;
                let literal: String = chars[i + 1..end].iter().collect();
                let (pattern, flags) = literal.rsplit_once('/').unwrap_or((&literal, ""));
                let mut flags: Vec<char> = flags.chars().collect();
                flags.sort_unstable();
                out += &json!({
                    "$regularExpression": {
                        "pattern": pattern,
                        "options": flags.into_iter().collect::<String>(),
                    }
                })
                .to_string();
                i = end;
            }
            c if c.is_alphabetic() || c == '_' || c == '$' => {
                let mut at = i;
                let mut word = identifier(&chars, &mut at).unwrap_or_default();
                let mut after = at;
                // `new Date(…)` is `Date(…)`.
                if word == "new" {
                    skip_whitespace(&chars, &mut after);
                    if let Some(next) = identifier(&chars, &mut after) {
                        word = next;
                    }
                }
                let mut paren = after;
                skip_whitespace(&chars, &mut paren);
                if chars.get(paren) == Some(&'(') && is_helper(&word) {
                    let end = closing(&chars, paren)?;
                    let inner: String = chars[paren + 1..end - 1].iter().collect();
                    out += &helper(&word, &inner)?;
                    i = end;
                } else {
                    out.extend(&chars[i..at]);
                    i = at;
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}

fn is_helper(word: &str) -> bool {
    matches!(
        word,
        "ObjectId"
            | "ISODate"
            | "Date"
            | "NumberLong"
            | "Long"
            | "NumberInt"
            | "Int32"
            | "NumberDecimal"
            | "Decimal128"
            | "Double"
            | "UUID"
            | "Timestamp"
    )
}

/// One of the shell's helpers as Extended JSON.
fn helper(name: &str, inner: &str) -> Result<String> {
    let args: Vec<serde_json::Value> = if inner.trim().is_empty() {
        Vec::new()
    } else {
        json5::from_str(&format!("[{}]", to_json5(inner)?))
            .map_err(|e| anyhow!("{e}"))
            .with_context(|| format!("couldn't read {name}({inner})"))?
    };
    // A number or a string, as text.
    let text = |at: usize| -> Option<String> {
        match args.get(at)? {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    };
    let needs = |what: &str| anyhow!("{name}() takes {what}");
    let value = match name {
        "ObjectId" => match text(0) {
            Some(hex) => json!({ "$oid": hex }),
            None => json!({ "$oid": ObjectId::new().to_hex() }),
        },
        "ISODate" | "Date" => match args.first() {
            None => json!({ "$date": bson::DateTime::now().try_to_rfc3339_string()? }),
            Some(serde_json::Value::Number(ms)) => {
                json!({ "$date": { "$numberLong": ms.as_i64().unwrap_or_default().to_string() } })
            }
            Some(serde_json::Value::String(date)) => json!({ "$date": normalize_date(date) }),
            Some(_) => return Err(needs("a date, such as \"2024-01-02T03:04:05Z\"")),
        },
        "NumberLong" | "Long" => {
            json!({ "$numberLong": text(0).ok_or_else(|| needs("a number"))? })
        }
        "NumberInt" | "Int32" => json!({ "$numberInt": text(0).ok_or_else(|| needs("a number"))? }),
        "NumberDecimal" | "Decimal128" => {
            json!({ "$numberDecimal": text(0).ok_or_else(|| needs("a number"))? })
        }
        "Double" => {
            let n = text(0).ok_or_else(|| needs("a number"))?;
            json!({ "$numberDouble": n })
        }
        "UUID" => json!({ "$uuid": text(0).ok_or_else(|| needs("a UUID"))? }),
        "Timestamp" => {
            let part = |at: usize| args.get(at).and_then(serde_json::Value::as_u64);
            match (part(0), part(1)) {
                (Some(t), Some(i)) => json!({ "$timestamp": { "t": t, "i": i } }),
                _ => return Err(needs("seconds and an increment")),
            }
        }
        _ => unreachable!("not a helper: {name}"),
    };
    Ok(value.to_string())
}
