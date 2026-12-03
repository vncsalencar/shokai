use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use rusqlite::types::ValueRef;
use rusqlite::{InterruptHandle, OpenFlags};

use super::driver::{lower_like, quote_ident_double, quote_literal_single, text_cast};
use super::params::percent_decode;
use super::{
    Accent, Canceller, ColumnInfo, ConnectParams, Connection, DriverInfo, DriverKind, ForeignKey,
    IndexInfo, Match, Relation, RelationKind, RowBuilder, RowChange, RowSink, SslMode, Supports,
    TableStructure, check_one, split_statements,
};

impl Canceller for InterruptHandle {
    fn cancel(&self) -> Result<()> {
        self.interrupt();
        Ok(())
    }
}

pub struct SqliteConnection {
    conn: rusqlite::Connection,
    description: String,
}

pub const INFO: DriverInfo = DriverInfo {
    id: "sqlite",
    label: "SQLite",
    short: "SQ",
    accent: Accent::Cyan,
    default_port: None,
    default_ssl: SslMode::Disable,
    file: true,
    sql: true,
    supports: Supports::FILE,
    example_query: "SELECT * FROM …",
    database_hint: "",
    url_example: "/path/to/database.sqlite",
    options_help: "init=PRAGMA foreign_keys = ON",
    parse_url,
    connect,
    quote_ident: quote_ident_double,
    quote_literal: quote_literal_single,
    text_expr: text_cast,
    ilike: lower_like,
    row_id: Some("rowid"),
    edit_by_all_columns: false,
};

fn connect(params: &ConnectParams) -> Result<Box<dyn Connection>> {
    Ok(Box::new(SqliteConnection::open(params)?))
}

/// `sqlite://path`, `sqlite:path` (sqlx), `file:path?mode=ro` (Prisma, and
/// SQLite's own URIs), or a plain path. Being the last reader, it takes
/// anything that isn't a URL as a path.
fn parse_url(target: &str) -> Option<Result<ConnectParams>> {
    let rest = ["sqlite://", "sqlite3://", "sqlite:", "file://", "file:"]
        .iter()
        .find_map(|scheme| target.strip_prefix(scheme));
    let rest = match rest {
        Some(rest) => rest,
        None if target.contains("://") => return None,
        None => target,
    };
    let mut params = ConnectParams::new(DriverKind::Sqlite);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    for pair in query.split('&') {
        if matches!(pair, "mode=ro" | "readonly=true" | "immutable=1") {
            params.read_only = true;
        }
    }
    params.path = expand_home(&percent_decode(path));
    Some(Ok(params))
}

/// `~/db.sqlite` as a full path.
fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest).to_string_lossy().into_owned(),
        _ => path.to_string(),
    }
}

impl SqliteConnection {
    pub fn open(params: &ConnectParams) -> Result<Self> {
        let path = params.path.trim();
        if path != ":memory:" && !Path::new(path).exists() {
            bail!("no such file: {path}");
        }
        let flags = if params.read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI
        } else {
            OpenFlags::default()
        };
        let conn = rusqlite::Connection::open_with_flags(path, flags)
            .context("could not open database")?;
        // Each tab has its own connection, so one may hold a write lock while
        // another wants it; wait for it a while rather than failing at once.
        conn.busy_timeout(Duration::from_secs(5))?;
        let description = Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        Ok(Self { conn, description })
    }
}

impl Connection for SqliteConnection {
    fn kind(&self) -> DriverKind {
        DriverKind::Sqlite
    }

    fn describe(&self) -> String {
        self.description.clone()
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        Some(Arc::new(self.conn.get_interrupt_handle()))
    }

    fn relations(&mut self) -> Result<Vec<Relation>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, type FROM sqlite_master
             WHERE type IN ('table', 'view', 'trigger') AND name NOT LIKE 'sqlite_%'
             ORDER BY name",
        )?;
        let relations = stmt
            .query_map([], |row| {
                Ok(Relation {
                    schema: None,
                    name: row.get(0)?,
                    kind: match row.get::<_, String>(1)?.as_str() {
                        "view" => RelationKind::View,
                        "trigger" => RelationKind::Trigger,
                        _ => RelationKind::Table,
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(relations)
    }

    /// The statement SQLite keeps for it, with the table's indexes after it.
    fn definition(&mut self, relation: &Relation) -> Result<String> {
        let mut stmt = self.conn.prepare(
            "SELECT sql FROM sqlite_master
             WHERE sql IS NOT NULL AND (name = ?1 OR (type = 'index' AND tbl_name = ?1))
             ORDER BY type = 'index', name",
        )?;
        let statements = stmt
            .query_map([&relation.name], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if statements.is_empty() {
            bail!("no definition found for {}", relation.name);
        }
        Ok(statements
            .iter()
            .map(|sql| format!("{};", sql.trim_end()))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Runs every statement but the last as a batch, then steps through the
    /// last one's rows. Stopping early just finalizes the statement.
    fn stream(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()> {
        let statements = split_statements(sql);
        let Some((last, leading)) = statements.split_last() else {
            return Ok(());
        };
        if !leading.is_empty() {
            self.conn.execute_batch(&leading.join(";\n"))?;
        }

        let mut stmt = self.conn.prepare(last)?;
        if stmt.column_count() == 0 {
            sink.affected(stmt.execute([])? as u64);
            return Ok(());
        }
        sink.columns(stmt.column_names().iter().map(|c| c.to_string()).collect());
        let width = stmt.column_count();
        let mut builder = RowBuilder::new(sink.cell_limit());
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            for i in 0..width {
                match row.get_ref(i)? {
                    ValueRef::Null => builder.push(None),
                    ValueRef::Integer(i) => builder.push(Some(&i.to_string())),
                    ValueRef::Real(f) => builder.push(Some(&f.to_string())),
                    ValueRef::Text(text) => builder.push(Some(&String::from_utf8_lossy(text))),
                    ValueRef::Blob(blob) => {
                        builder.push(Some(&format!("BLOB ({} bytes)", blob.len())))
                    }
                }
            }
            if !sink.row(builder.finish()) {
                break;
            }
        }
        Ok(())
    }

    fn structure(&mut self, relation: &Relation) -> Result<TableStructure> {
        let table = DriverKind::Sqlite.quote_ident(&relation.name);
        let mut stmt = self.conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let columns = stmt
            .query_map([], |row| {
                Ok(ColumnInfo {
                    name: row.get(1)?,
                    data_type: row.get(2)?,
                    nullable: row.get::<_, i64>(3)? == 0,
                    default: row.get(4)?,
                    primary_key: row.get::<_, i64>(5)? > 0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut stmt = self.conn.prepare(&format!("PRAGMA index_list({table})"))?;
        let listed = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get::<_, String>(3)? == "pk",
                    row.get::<_, i64>(4)? != 0,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut indexes = Vec::new();
        for (name, unique, primary, partial) in listed {
            let mut stmt = self.conn.prepare(&format!(
                "PRAGMA index_info({})",
                DriverKind::Sqlite.quote_ident(&name)
            ))?;
            let columns = stmt
                .query_map([], |row| row.get::<_, Option<String>>(2))?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .map(|c| c.unwrap_or_else(|| "<expression>".into()))
                .collect();
            indexes.push(IndexInfo {
                name,
                columns,
                unique,
                primary,
                partial,
            });
        }
        let mut stmt = self
            .conn
            .prepare(&format!("PRAGMA foreign_key_list({table})"))?;
        let references = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut foreign_keys: Vec<ForeignKey> = Vec::new();
        let mut last_id = None;
        for (id, ref_table, column, ref_column) in references {
            if last_id != Some(id) {
                last_id = Some(id);
                foreign_keys.push(ForeignKey {
                    name: format!("fk_{}_{id}", relation.name),
                    columns: Vec::new(),
                    ref_schema: None,
                    ref_table,
                    ref_columns: Vec::new(),
                });
            }
            if let Some(key) = foreign_keys.last_mut() {
                key.columns.push(column);
                // A reference to the other table's primary key names no column.
                key.ref_columns.push(ref_column.unwrap_or_default());
            }
        }

        // An INTEGER PRIMARY KEY is the rowid and has no index of its own.
        let primary_key: Vec<String> = columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| c.name.clone())
            .collect();
        if !primary_key.is_empty() && !indexes.iter().any(|i| i.primary) {
            indexes.insert(
                0,
                IndexInfo {
                    name: "PRIMARY KEY".into(),
                    columns: primary_key,
                    unique: true,
                    primary: true,
                    partial: false,
                },
            );
        }
        Ok(TableStructure {
            columns,
            indexes,
            foreign_keys,
        })
    }

    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64> {
        let quote = |ident: &str| DriverKind::Sqlite.quote_ident(ident);
        let table = quote(&relation.name);
        let tx = self.conn.transaction()?;
        let mut changed = 0;
        for change in changes {
            let (sql, params): (String, Vec<&Option<String>>) = match change {
                RowChange::Update { key, values, how } => {
                    let set = values
                        .iter()
                        .map(|(c, _)| format!("{} = ?", quote(c)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let (filter, key_params) = key_filter(key, *how)?;
                    let params = values.iter().map(|(_, v)| v).chain(key_params).collect();
                    (format!("UPDATE {table} SET {set} WHERE {filter}"), params)
                }
                RowChange::Insert { values } if values.is_empty() => {
                    (format!("INSERT INTO {table} DEFAULT VALUES"), Vec::new())
                }
                RowChange::Insert { values } => {
                    let names = values.iter().map(|(c, _)| quote(c)).collect::<Vec<_>>();
                    let marks = vec!["?"; values.len()].join(", ");
                    (
                        format!(
                            "INSERT INTO {table} ({}) VALUES ({marks})",
                            names.join(", ")
                        ),
                        values.iter().map(|(_, v)| v).collect(),
                    )
                }
                RowChange::Delete { key, how } => {
                    let (filter, params) = key_filter(key, *how)?;
                    (
                        format!("DELETE FROM {table} WHERE {filter}"),
                        params.collect(),
                    )
                }
            };
            let count = tx.execute(&sql, rusqlite::params_from_iter(params))?;
            check_one(change, count as u64)?;
            changed += count as u64;
        }
        tx.commit()?;
        Ok(changed)
    }
}

/// `"a" = ? AND "b" IS NULL`, and the values for its placeholders. Found
/// by `rowid`, the row's other values are checked as text too, in case
/// the id went to another row since; a column can hold any type in any
/// row, so reals and blobs, whose text here isn't SQLite's own, are let
/// through by `typeof`.
fn key_filter(
    key: &[(String, Option<String>)],
    how: Match,
) -> Result<(String, impl Iterator<Item = &Option<String>>)> {
    if key.is_empty() {
        bail!("rows can only be changed in tables with a key");
    }
    let filter = key
        .iter()
        .enumerate()
        .map(|(i, (c, v))| {
            let column = DriverKind::Sqlite.quote_ident(c);
            match (how, v) {
                (Match::Key, Some(_)) => Ok(format!("{column} = ?")),
                (Match::RowId, Some(_)) if i == 0 => Ok("rowid = ?".to_string()),
                (Match::RowId, Some(_)) => Ok(format!(
                    "(typeof({column}) IN ('real', 'blob') OR CAST({column} AS TEXT) = ?)"
                )),
                (Match::AllColumns, _) => bail!("SQLite finds rows by their rowid"),
                (_, None) => Ok(format!("{column} IS NULL")),
            }
        })
        .collect::<Result<Vec<_>>>()?
        .join(" AND ");
    Ok((filter, key.iter().map(|(_, v)| v).filter(|v| v.is_some())))
}
