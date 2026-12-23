use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use anyhow::{Context as _, Result, bail};
use duckdb::arrow::array::{Array, AsArray as _, StructArray};
use duckdb::arrow::datatypes::{DataType, Int64Type};
use duckdb::arrow::util::display::{ArrayFormatter, FormatOptions};
use duckdb::{AccessMode, Config, InterruptHandle, params, params_from_iter};

use super::driver::{lower_like, quote_ident_double, quote_literal_single, text_cast};
use super::params::percent_decode;
use super::{
    Accent, Canceller, ColumnInfo, ConnectParams, Connection, DriverInfo, DriverKind, ForeignKey,
    IndexInfo, Limits, Match, PageRequest, QueryResult, Relation, RelationKind, RowBuilder,
    RowChange, RowSink, SortDirection, SslMode, Supports, TableStructure, check_one,
    filter_conditions, qualified_name, select_list, split_statements, sql_writes, without_comments,
};

impl Canceller for InterruptHandle {
    fn cancel(&self) -> Result<()> {
        self.interrupt();
        Ok(())
    }
}

pub struct DuckdbConnection {
    conn: duckdb::Connection,
    /// The database's first connection, which this one was cloned from. Held
    /// so the database stays open, and shared, while any tab uses it.
    _shared: Arc<Mutex<duckdb::Connection>>,
    description: String,
}

pub const INFO: DriverInfo = DriverInfo {
    id: "duckdb",
    label: "DuckDB",
    short: "DK",
    accent: Accent::Orange,
    default_port: None,
    default_ssl: SslMode::Disable,
    file: true,
    sql: true,
    supports: Supports::FILE,
    example_query: "SELECT * FROM …",
    database_hint: "",
    url_example: "/path/to/database.duckdb",
    options_help: "init=SET threads = 4",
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
    Ok(Box::new(DuckdbConnection::open(params)?))
}

/// `duckdb://path`, `duckdb:path`, `duckdb::memory:`, and plain paths
/// ending in `.duckdb` or `.ddb`. Other paths are left to SQLite, which
/// comes after.
fn parse_url(target: &str) -> Option<Result<ConnectParams>> {
    let rest = match ["duckdb://", "duckdb:"]
        .iter()
        .find_map(|scheme| target.strip_prefix(scheme))
    {
        Some(rest) => rest,
        None if target.contains("://") => return None,
        None => {
            let path = target.split('?').next().unwrap_or(target).to_lowercase();
            if !(path.ends_with(".duckdb") || path.ends_with(".ddb")) {
                return None;
            }
            target
        }
    };
    let mut params = ConnectParams::new(DriverKind::Duckdb);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    for pair in query.split('&') {
        if matches!(
            pair,
            "access_mode=read_only" | "access_mode=READ_ONLY" | "read_only=true" | "mode=ro"
        ) {
            params.read_only = true;
        }
    }
    let path = percent_decode(path);
    // DuckDB's own convention: no path at all is an in-memory database.
    params.path = if path.is_empty() || path == ":memory:" {
        MEMORY.into()
    } else {
        expand_home(&path)
    };
    Some(Ok(params))
}

const MEMORY: &str = ":memory:";

/// `~/db.duckdb` as a full path.
fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest).to_string_lossy().into_owned(),
        _ => path.to_string(),
    }
}

/// Databases already open, by path and access. Each tab has a connection
/// of its own, and DuckDB wants one instance per file in a process: two
/// instances writing one file would each think they own it. The same goes
/// for `:memory:`, which would otherwise be a fresh, empty database in every
/// tab.
type Open = HashMap<(String, bool), Weak<Mutex<duckdb::Connection>>>;
static OPEN: LazyLock<Mutex<Open>> = LazyLock::new(Default::default);

impl DuckdbConnection {
    pub fn open(params: &ConnectParams) -> Result<Self> {
        let path = params.path.trim();
        if path.is_empty() {
            bail!("no database file given");
        }
        let memory = path == MEMORY;
        if !memory && !Path::new(path).exists() {
            bail!("no such file: {path}");
        }
        let key = match memory {
            true => MEMORY.to_string(),
            false => std::fs::canonicalize(path)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| path.to_string()),
        };
        let key = (key, params.read_only);
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|_, shared| shared.strong_count() > 0);
        let shared = match open.get(&key).and_then(Weak::upgrade) {
            Some(shared) => shared,
            // DuckDB opens a file one way at a time within a process.
            None if open.contains_key(&(key.0.clone(), !params.read_only)) => {
                bail!(
                    "this file is already open {} in another connection; close it first",
                    if params.read_only {
                        "for writing"
                    } else {
                        "read-only"
                    }
                )
            }
            None => {
                let mut config = Config::default();
                if params.read_only {
                    config = config.access_mode(AccessMode::ReadOnly)?;
                }
                let conn = duckdb::Connection::open_with_flags(path, config)
                    .context("could not open database")?;
                let shared = Arc::new(Mutex::new(conn));
                open.insert(key, Arc::downgrade(&shared));
                shared
            }
        };
        let conn = shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_clone()?;
        let description = match memory {
            true => "in memory".to_string(),
            false => Path::new(path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string()),
        };
        Ok(Self {
            conn,
            _shared: shared,
            description,
        })
    }

    /// A query's columns and their types, from `DESCRIBE`, which binds the
    /// query without running it. `None` for statements that aren't queries.
    fn describe_query(&self, sql: &str) -> Option<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(&format!("DESCRIBE {sql}")).ok()?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .ok()?;
        rows.collect::<duckdb::Result<_>>().ok()
    }

    /// The first column of a catalog query's rows.
    fn texts(&self, sql: &str, args: &[&str]) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params_from_iter(args), |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<duckdb::Result<_>>()?)
    }

    /// Each column's type, for casting the text that edits send.
    fn column_types(&self, relation: &Relation) -> Result<HashMap<String, String>> {
        let mut stmt = self.conn.prepare(
            "SELECT column_name, data_type FROM duckdb_columns()
             WHERE database_name = current_database() AND schema_name = ? AND table_name = ?",
        )?;
        let rows = stmt.query_map(params![schema(relation), relation.name], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<duckdb::Result<_>>()?)
    }
}

fn schema(relation: &Relation) -> &str {
    relation.schema.as_deref().unwrap_or("main")
}

/// Types whose values read the same however they are turned into text.
/// Everything else (decimals, floats, dates, lists, structs…) is cast to
/// text by DuckDB, so it reads as DuckDB's own CLI shows it.
fn plain_type(data_type: &str) -> bool {
    matches!(
        data_type,
        "BOOLEAN"
            | "TINYINT"
            | "SMALLINT"
            | "INTEGER"
            | "BIGINT"
            | "HUGEINT"
            | "UTINYINT"
            | "USMALLINT"
            | "UINTEGER"
            | "UBIGINT"
            | "UHUGEINT"
            | "VARCHAR"
            | "BLOB"
    )
}

/// The first word of a statement, upper-cased.
fn first_word(sql: &str) -> String {
    sql.trim_start_matches(|c: char| !c.is_alphanumeric())
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}

/// Statements that return no rows of interest: DuckDB answers most with a
/// lone `Count` or `Success` column, which reads better as a count of rows
/// changed.
fn counts_rows(sql: &str) -> bool {
    const ROWS: [&str; 14] = [
        "SELECT",
        "WITH",
        "FROM",
        "VALUES",
        "TABLE",
        "SHOW",
        "DESCRIBE",
        "DESC",
        "SUMMARIZE",
        "EXPLAIN",
        "PRAGMA",
        "CALL",
        "PIVOT",
        "UNPIVOT",
    ];
    !ROWS.contains(&first_word(sql).as_str()) && !sql.to_ascii_uppercase().contains("RETURNING")
}

/// The number in a `Count` result.
fn first_count(stmt: &duckdb::Statement<'_>) -> Result<u64> {
    let Some(batch) = stmt.step()? else {
        return Ok(0);
    };
    let column = batch.column(0);
    let count = match column.as_primitive_opt::<Int64Type>() {
        Some(counts) if !counts.is_empty() && !counts.is_null(0) => counts.value(0),
        _ => 0,
    };
    Ok(count.max(0) as u64)
}

/// A list column, read as JSON text for its strings.
fn json_list(text: Option<String>) -> Vec<String> {
    text.and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// `CREATE … ;` once, whether or not the catalog's text ends in one.
fn statement(sql: &str) -> String {
    format!("{};", sql.trim().trim_end_matches(';').trim_end())
}

/// Sends a result's batches to the sink as rows. Binary values show their
/// size, as SQLite's do; the rest go through Arrow's formatting, which for
/// the types left uncast (integers, booleans, text) reads as DuckDB's.
fn send_rows(stmt: &duckdb::Statement<'_>, sink: &mut dyn RowSink) -> Result<()> {
    let mut builder = RowBuilder::new(sink.cell_limit());
    let options = FormatOptions::default();
    while let Some(batch) = stmt.step()? {
        let batch: &StructArray = &batch;
        let columns = batch.columns();
        let formatters = columns
            .iter()
            .map(|column| match column.data_type() {
                DataType::Binary
                | DataType::LargeBinary
                | DataType::BinaryView
                | DataType::FixedSizeBinary(_) => Ok(None),
                _ => ArrayFormatter::try_new(column.as_ref(), &options).map(Some),
            })
            .collect::<Result<Vec<_>, _>>()?;
        for row in 0..batch.len() {
            for (column, formatter) in columns.iter().zip(&formatters) {
                if column.is_null(row) {
                    builder.push(None);
                    continue;
                }
                match formatter {
                    Some(formatter) => builder.push(Some(&formatter.value(row).to_string())),
                    None => builder.push(Some(&format!("BLOB ({} bytes)", blob_len(column, row)))),
                }
            }
            if !sink.row(builder.finish()) {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn blob_len(column: &dyn Array, row: usize) -> usize {
    match column.data_type() {
        DataType::Binary => column.as_binary::<i32>().value(row).len(),
        DataType::LargeBinary => column.as_binary::<i64>().value(row).len(),
        DataType::BinaryView => column.as_binary_view().value(row).len(),
        DataType::FixedSizeBinary(size) => *size as usize,
        _ => 0,
    }
}

impl Connection for DuckdbConnection {
    fn kind(&self) -> DriverKind {
        DriverKind::Duckdb
    }

    fn describe(&self) -> String {
        self.description.clone()
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        Some(self.conn.interrupt_handle())
    }

    /// The current database's schemas, `main` first, with their tables,
    /// views, sequences and macros. Attached databases are left out: their
    /// objects would need the database in every name.
    fn relations(&mut self) -> Result<Vec<Relation>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM (
             SELECT schema_name AS schema, table_name AS name, 'table' AS kind FROM duckdb_tables()
             WHERE database_name = current_database() AND NOT internal
             UNION ALL
             SELECT schema_name, view_name, 'view' FROM duckdb_views()
             WHERE database_name = current_database() AND NOT internal
             UNION ALL
             SELECT schema_name, sequence_name, 'sequence' FROM duckdb_sequences()
             WHERE database_name = current_database()
             UNION ALL
             SELECT DISTINCT schema_name, function_name, 'macro' FROM duckdb_functions()
             WHERE database_name = current_database() AND NOT internal
               AND function_type IN ('macro', 'table_macro')
             ) ORDER BY schema <> 'main', schema, name",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Relation {
                schema: Some(row.get(0)?),
                name: row.get(1)?,
                kind: match row.get::<_, String>(2)?.as_str() {
                    "view" => RelationKind::View,
                    "sequence" => RelationKind::Sequence,
                    "macro" => RelationKind::Function,
                    _ => RelationKind::Table,
                },
            })
        })?;
        Ok(rows.collect::<duckdb::Result<_>>()?)
    }

    /// The statement DuckDB keeps for it; a table's indexes follow it.
    fn definition(&mut self, relation: &Relation) -> Result<String> {
        let args = [schema(relation), relation.name.as_str()];
        let statements = match relation.kind {
            RelationKind::View => self.texts(
                "SELECT sql FROM duckdb_views()
                 WHERE database_name = current_database() AND schema_name = ? AND view_name = ?",
                &args,
            )?,
            RelationKind::Sequence => self.texts(
                "SELECT sql FROM duckdb_sequences()
                 WHERE database_name = current_database() AND schema_name = ? AND sequence_name = ?",
                &args,
            )?,
            // Macros keep only their body, so the statement is rebuilt
            // around it, once for each overload.
            RelationKind::Function => self.texts(
                "SELECT 'CREATE MACRO ' || schema_name || '.' || function_name
                     || '(' || array_to_string(parameters, ', ') || ') AS '
                     || CASE function_type WHEN 'table_macro' THEN 'TABLE ' ELSE '' END
                     || macro_definition
                 FROM duckdb_functions()
                 WHERE database_name = current_database() AND schema_name = ? AND function_name = ?
                   AND function_type IN ('macro', 'table_macro')",
                &args,
            )?,
            _ => self.texts(
                "SELECT sql FROM (
                     SELECT 0 AS rank, sql FROM duckdb_tables()
                     WHERE database_name = current_database() AND schema_name = $1 AND table_name = $2
                     UNION ALL
                     SELECT 1, sql FROM duckdb_indexes()
                     WHERE database_name = current_database() AND schema_name = $1 AND table_name = $2
                       AND sql IS NOT NULL
                 ) ORDER BY rank, sql",
                &args,
            )?,
        };
        if statements.is_empty() {
            bail!("no definition found for {}", relation.name);
        }
        Ok(statements
            .iter()
            .map(|sql| statement(sql))
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// Runs every statement but the last as a batch, then streams the last
    /// one's result chunk by chunk. A query's columns of types with a text
    /// form of DuckDB's own are cast to text by DuckDB, so values read the
    /// way its CLI shows them.
    fn stream(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()> {
        let statements = split_statements(sql);
        let Some((last, leading)) = statements.split_last() else {
            return Ok(());
        };
        if !leading.is_empty() {
            self.conn.execute_batch(&leading.join(";\n"))?;
        }

        if counts_rows(last) {
            let mut stmt = self.conn.prepare(last)?;
            let _ = stmt.stream_arrow([])?;
            let names = stmt.column_names();
            match names.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["Count"] => sink.affected(first_count(&stmt)?),
                [] | ["Success"] => sink.affected(0),
                _ => {
                    sink.columns(names);
                    send_rows(&stmt, sink)?;
                }
            }
            return Ok(());
        }
        let described = self.describe_query(last);
        let (query, names) = match &described {
            Some(columns) if columns.iter().any(|(_, t)| !plain_type(t)) => {
                // Columns are renamed by position, since a query's names
                // may repeat.
                let aliases: Vec<String> =
                    (0..columns.len()).map(|i| format!("\"c{i}\"")).collect();
                let select: Vec<String> = columns
                    .iter()
                    .zip(&aliases)
                    .map(|((_, data_type), alias)| match plain_type(data_type) {
                        true => alias.clone(),
                        false => format!("CAST({alias} AS VARCHAR)"),
                    })
                    .collect();
                let query = format!(
                    "SELECT {} FROM (\n{last}\n) AS shokai_query({})",
                    select.join(", "),
                    aliases.join(", ")
                );
                (
                    query,
                    Some(columns.iter().map(|(n, _)| n.clone()).collect()),
                )
            }
            Some(columns) => (
                last.to_string(),
                Some(columns.iter().map(|(n, _)| n.clone()).collect()),
            ),
            None => (last.to_string(), None),
        };

        let mut stmt = self.conn.prepare(&query)?;
        // Executes it, streaming; the chunks are read below.
        let _ = stmt.stream_arrow([])?;
        let names = names.unwrap_or_else(|| stmt.column_names());
        if names.is_empty() {
            sink.affected(0);
            return Ok(());
        }
        sink.columns(names);
        send_rows(&stmt, sink)
    }

    /// The SQL engines' page, but with the key's values cast to its
    /// columns' types when a page starts after a key: DuckDB compares
    /// `(a, b) > ('1', 'x')` as two structs, and refuses structs of
    /// different types where it would cast a lone string.
    fn fetch_page(&mut self, relation: &Relation, page: &PageRequest) -> Result<QueryResult> {
        let mut sql = format!(
            "SELECT {} FROM {}",
            select_list(DriverKind::Duckdb, page),
            qualified_name(DriverKind::Duckdb, relation)
        );
        let mut order = Vec::new();
        if let Some((column, direction)) = &page.order_by {
            let direction = match direction {
                SortDirection::Ascending => "ASC",
                SortDirection::Descending => "DESC",
            };
            order.push(format!("{} {direction}", quote(column)));
        }
        let sorted = page.order_by.as_ref().map(|(column, _)| column.as_str());
        order.extend(
            page.key
                .iter()
                .filter(|column| Some(column.as_str()) != sorted)
                .map(|column| quote(column)),
        );
        let mut conditions =
            filter_conditions(DriverKind::Duckdb, &page.filters, page.condition.as_deref());
        let seek = page.after.as_ref().filter(|_| page.can_seek());
        if let Some(after) = seek {
            let types = self.column_types(relation)?;
            let descending = matches!(page.order_by, Some((_, SortDirection::Descending)));
            let values = page
                .key
                .iter()
                .zip(after)
                .map(|(column, value)| {
                    let value = quote_literal_single(value);
                    match types.get(column) {
                        Some(data_type) => format!("CAST({value} AS {data_type})"),
                        None => value,
                    }
                })
                .collect::<Vec<_>>();
            conditions.push(format!(
                "({}) {} ({})",
                page.key
                    .iter()
                    .map(|c| quote(c))
                    .collect::<Vec<_>>()
                    .join(", "),
                if descending { "<" } else { ">" },
                values.join(", ")
            ));
        }
        if !conditions.is_empty() {
            sql += &format!(" WHERE {}", conditions.join(" AND "));
        }
        if !order.is_empty() {
            sql += &format!(" ORDER BY {}", order.join(", "));
        }
        sql += &format!(" LIMIT {}", page.limit);
        if seek.is_none() {
            sql += &format!(" OFFSET {}", page.offset);
        }
        self.execute_with(
            &sql,
            Limits {
                cell_bytes: page.cell_bytes,
                ..Limits::default()
            },
        )
    }

    fn structure(&mut self, relation: &Relation) -> Result<TableStructure> {
        let args = params![schema(relation), relation.name];
        let mut stmt = self.conn.prepare(
            "SELECT constraint_type, to_json(constraint_column_names)::VARCHAR,
                    constraint_name, referenced_table,
                    to_json(referenced_column_names)::VARCHAR
             FROM duckdb_constraints()
             WHERE database_name = current_database() AND schema_name = ? AND table_name = ?
               AND constraint_type IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY')
             ORDER BY constraint_index",
        )?;
        let constraints = stmt
            .query_map(args, |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    json_list(row.get(1)?),
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    json_list(row.get(4)?),
                ))
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;
        let primary: Vec<String> = constraints
            .iter()
            .find(|c| c.0 == "PRIMARY KEY")
            .map(|c| c.1.clone())
            .unwrap_or_default();

        let mut stmt = self.conn.prepare(
            "SELECT column_name, data_type, is_nullable, column_default FROM duckdb_columns()
             WHERE database_name = current_database() AND schema_name = ? AND table_name = ?
             ORDER BY column_index",
        )?;
        let columns = stmt
            .query_map(args, |row| {
                let name: String = row.get(0)?;
                Ok(ColumnInfo {
                    primary_key: primary.contains(&name),
                    name,
                    data_type: row.get(1)?,
                    nullable: row.get(2)?,
                    default: row.get(3)?,
                })
            })?
            .collect::<duckdb::Result<Vec<_>>>()?;

        // Keys and unique constraints are indexes DuckDB keeps without
        // listing them among its indexes.
        let mut indexes = Vec::new();
        let mut foreign_keys = Vec::new();
        for (kind, columns, name, ref_table, ref_columns) in constraints {
            let name = name.unwrap_or_else(|| format!("{}_{}", relation.name, columns.join("_")));
            match kind.as_str() {
                "FOREIGN KEY" => foreign_keys.push(ForeignKey {
                    name,
                    columns,
                    ref_schema: relation.schema.clone(),
                    ref_table: ref_table.unwrap_or_default(),
                    ref_columns,
                }),
                primary => indexes.push(IndexInfo {
                    partial: false,
                    name,
                    columns,
                    unique: true,
                    primary: primary == "PRIMARY KEY",
                }),
            }
        }
        let mut stmt = self.conn.prepare(
            "SELECT index_name, is_unique, is_primary,
                    to_json(TRY_CAST(expressions AS VARCHAR[]))::VARCHAR
             FROM duckdb_indexes()
             WHERE database_name = current_database() AND schema_name = ? AND table_name = ?
             ORDER BY index_name",
        )?;
        let listed = stmt.query_map(args, |row| {
            Ok(IndexInfo {
                partial: false,
                name: row.get(0)?,
                unique: row.get(1)?,
                primary: row.get(2)?,
                // The expressions are a list in text; plain columns are their
                // names, quoted if need be.
                columns: json_list(row.get(3)?)
                    .into_iter()
                    .map(
                        |c| match c.strip_prefix('"').and_then(|c| c.strip_suffix('"')) {
                            Some(name) => name.replace("\"\"", "\""),
                            None => c,
                        },
                    )
                    .collect(),
            })
        })?;
        for index in listed {
            indexes.push(index?);
        }
        Ok(TableStructure {
            columns,
            indexes,
            foreign_keys,
        })
    }

    /// Every value is sent as text and cast to its column's type, so
    /// decimals, dates, lists and structs take the text the grid shows.
    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64> {
        let types = self.column_types(relation)?;
        let table = qualified_name(DriverKind::Duckdb, relation);
        let bind = |column: &str| -> Result<String> {
            let Some(data_type) = types.get(column) else {
                bail!("no column named {column}");
            };
            Ok(format!("CAST(CAST(? AS VARCHAR) AS {data_type})"))
        };
        // Found by `rowid`, the row's other values are checked as the text
        // they were shown as, which is DuckDB's own cast; blobs show only
        // their size, so they aren't compared.
        let key_filter = |key: &[(String, Option<String>)], how: Match| -> Result<String> {
            if key.is_empty() {
                bail!("rows can only be changed in tables with a key");
            }
            Ok(key
                .iter()
                .enumerate()
                .map(|(i, (column, value))| match (how, value) {
                    (Match::Key, Some(_)) => Ok(format!("{} = {}", quote(column), bind(column)?)),
                    (Match::RowId, Some(_)) if i == 0 => {
                        Ok("rowid = CAST(CAST(? AS VARCHAR) AS BIGINT)".to_string())
                    }
                    (Match::RowId, Some(_)) => Ok(match types.get(column).map(String::as_str) {
                        Some("BLOB") => "CAST(? AS VARCHAR) IS NOT NULL".to_string(),
                        _ => format!("CAST({} AS VARCHAR) = CAST(? AS VARCHAR)", quote(column)),
                    }),
                    (Match::AllColumns, _) => bail!("DuckDB finds rows by their rowid"),
                    (_, None) => Ok(format!("{} IS NULL", quote(column))),
                })
                .collect::<Result<Vec<_>>>()?
                .join(" AND "))
        };
        let key_params = |key: &'_ [(String, Option<String>)]| {
            key.iter()
                .map(|(_, v)| v.clone())
                .filter(Option::is_some)
                .collect::<Vec<_>>()
        };

        let tx = self.conn.transaction()?;
        let mut changed = 0;
        for change in changes {
            let (sql, params): (String, Vec<Option<String>>) = match change {
                RowChange::Update { key, values, how } => {
                    let set = values
                        .iter()
                        .map(|(c, _)| Ok(format!("{} = {}", quote(c), bind(c)?)))
                        .collect::<Result<Vec<_>>>()?
                        .join(", ");
                    let filter = key_filter(key, *how)?;
                    let params = values
                        .iter()
                        .map(|(_, v)| v.clone())
                        .chain(key_params(key))
                        .collect();
                    (format!("UPDATE {table} SET {set} WHERE {filter}"), params)
                }
                RowChange::Insert { values } if values.is_empty() => {
                    (format!("INSERT INTO {table} DEFAULT VALUES"), Vec::new())
                }
                RowChange::Insert { values } => {
                    let names = values.iter().map(|(c, _)| quote(c)).collect::<Vec<_>>();
                    let marks = values
                        .iter()
                        .map(|(c, _)| bind(c))
                        .collect::<Result<Vec<_>>>()?;
                    (
                        format!(
                            "INSERT INTO {table} ({}) VALUES ({})",
                            names.join(", "),
                            marks.join(", ")
                        ),
                        values.iter().map(|(_, v)| v.clone()).collect(),
                    )
                }
                RowChange::Delete { key, how } => (
                    format!("DELETE FROM {table} WHERE {}", key_filter(key, *how)?),
                    key_params(key),
                ),
            };
            let count = tx.execute(&sql, params_from_iter(params))?;
            check_one(change, count as u64)?;
            changed += count as u64;
        }
        tx.commit()?;
        Ok(changed)
    }

    fn writes(&mut self, text: &str) -> Result<bool> {
        Ok(duckdb_writes(text))
    }
}

/// DuckDB's own reading statements, `FROM t` and `SUMMARIZE t`, are reads too.
fn duckdb_writes(text: &str) -> bool {
    split_statements(&without_comments(text))
        .into_iter()
        .any(|statement| match first_word(statement).as_str() {
            "FROM" | "SUMMARIZE" | "PIVOT" | "UNPIVOT" => {
                sql_writes(&format!("SELECT {statement}"))
            }
            _ => sql_writes(statement),
        })
}

fn quote(ident: &str) -> String {
    DriverKind::Duckdb.quote_ident(ident)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_does_not_hide_a_write() {
        for sql in [
            "-- from here on\nVACUUM",
            "/* summarize */ ATTACH 'other.db'",
            "-- pivot\nDROP TABLE t",
        ] {
            assert!(duckdb_writes(sql), "{sql}");
        }
    }

    #[test]
    fn its_own_reads_still_read() {
        for sql in ["FROM t", "-- a note\nFROM t", "SUMMARIZE t", "SELECT 1"] {
            assert!(!duckdb_writes(sql), "{sql}");
        }
    }
}
