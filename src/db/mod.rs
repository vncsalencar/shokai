//! Database access behind one small trait, so each engine can use the crate
//! that suits it best. Every value comes back as display text (or `None` for
//! NULL): a database client shows values, it never computes with them.

mod clickhouse;
mod driver;
mod duckdb;
mod mongodb;
mod mysql;
mod params;
mod postgres;
mod redis;
mod sqlite;
mod sqlserver;
mod ssh;
mod tls;

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

pub use driver::{Accent, DriverInfo, DriverKind, Supports};
#[allow(unused_imports, reason = "for drivers to come")]
pub use driver::{quote_ident_double, quote_literal_single};
pub use params::{ConnectParams, SshTunnel, SslMode, TlsFiles};
pub use ssh::askpass;

/// What the sidebar lists. Tables and views (and collections, for document
/// stores) open as data; the rest open as their definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RelationKind {
    Table,
    View,
    MaterializedView,
    /// A table that lives in another server, such as Postgres's foreign
    /// tables.
    ForeignTable,
    Sequence,
    Function,
    Procedure,
    Trigger,
}

impl RelationKind {
    /// Whether it has rows to show in a grid.
    pub fn has_rows(self) -> bool {
        matches!(
            self,
            RelationKind::Table
                | RelationKind::View
                | RelationKind::MaterializedView
                | RelationKind::ForeignTable
        )
    }

    /// The sidebar's heading for a group of them, inside a schema.
    pub fn plural(self) -> &'static str {
        match self {
            RelationKind::Table => "Tables",
            RelationKind::View => "Views",
            RelationKind::MaterializedView => "Materialized views",
            RelationKind::ForeignTable => "Foreign tables",
            RelationKind::Sequence => "Sequences",
            RelationKind::Function => "Functions",
            RelationKind::Procedure => "Procedures",
            RelationKind::Trigger => "Triggers",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relation {
    pub schema: Option<String>,
    pub name: String,
    pub kind: RelationKind,
}

impl Relation {
    pub fn display_name(&self) -> String {
        match &self.schema {
            Some(schema) if schema != "public" => format!("{schema}.{}", self.name),
            _ => self.name.clone(),
        }
    }
}

/// How much of a result is kept. A result can be any size; past these the
/// rest is not kept, and the result says it was cut short. Preferences set
/// them; these defaults serve metadata queries and anything without a say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most rows a result keeps.
    pub max_rows: usize,
    /// The most bytes of text a result keeps, whatever its row count: wide
    /// rows of long values reach this well before `max_rows`.
    pub max_bytes: usize,
    /// The most bytes of one value kept for display. Longer values, such as
    /// large documents in a text or json column, are cut here and marked as
    /// cut; the table grid fetches the whole value when it is copied or
    /// edited.
    pub cell_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_rows: 100_000,
            max_bytes: 256 * 1024 * 1024,
            cell_bytes: 64 * 1024,
        }
    }
}

impl Limits {
    /// Whether one more row of this size still fits, after `rows` rows
    /// taking `bytes`.
    pub fn fits(&self, rows: usize, bytes: usize, row: &Row) -> bool {
        rows < self.max_rows && bytes + row.byte_len() <= self.max_bytes
    }
}

const NULL_FLAG: u32 = 1 << 31;
const CUT_FLAG: u32 = 1 << 30;
const OFFSET_MASK: u32 = CUT_FLAG - 1;

/// One row's values, kept in a single string with the end of each value
/// after it: two allocations a row, rather than one for every value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Row {
    text: Box<str>,
    /// Where each value ends in `text`, with flags in the top bits for NULL
    /// and for a value that was cut short.
    ends: Box<[u32]>,
}

impl Row {
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Roughly what the row takes in memory.
    pub fn byte_len(&self) -> usize {
        self.text.len() + self.ends.len() * 4
    }

    /// The value in a column as text, `None` for NULL or a column the row
    /// doesn't have.
    pub fn get(&self, col: usize) -> Option<&str> {
        let end = *self.ends.get(col)?;
        if end & NULL_FLAG != 0 {
            return None;
        }
        let start = match col {
            0 => 0,
            _ => self.ends[col - 1] & OFFSET_MASK,
        };
        Some(&self.text[start as usize..(end & OFFSET_MASK) as usize])
    }

    /// Whether the value was cut at `Limits::cell_bytes`.
    pub fn is_cut(&self, col: usize) -> bool {
        self.ends.get(col).is_some_and(|end| end & CUT_FLAG != 0)
    }

    /// The row without its last value, and that value. The others keep whether
    /// they were cut, which building a row from their text would lose.
    #[cfg(feature = "gui")]
    pub fn split_last(mut self) -> (Row, Option<String>) {
        let Some(last) = self.len().checked_sub(1) else {
            return (self, None);
        };
        let value = self.get(last).map(String::from);
        let ends = &self.ends[..last];
        let kept = ends.last().map_or(0, |end| end & OFFSET_MASK) as usize;
        self.text = self.text[..kept].into();
        self.ends = ends.into();
        (self, value)
    }

    pub fn values(&self) -> impl Iterator<Item = Option<&str>> {
        (0..self.len()).map(|col| self.get(col))
    }

    pub fn to_vec(&self) -> Vec<Option<String>> {
        self.values().map(|v| v.map(String::from)).collect()
    }
}

impl fmt::Debug for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.values()).finish()
    }
}

/// Keeps values whole: for rows from a file, not from a server.
impl<S: AsRef<str>> FromIterator<Option<S>> for Row {
    fn from_iter<I: IntoIterator<Item = Option<S>>>(values: I) -> Self {
        let mut builder = RowBuilder::new(usize::MAX);
        for value in values {
            builder.push(value.as_ref().map(AsRef::as_ref));
        }
        builder.finish()
    }
}

/// Builds rows one value at a time, reusing its buffers between rows.
pub struct RowBuilder {
    text: String,
    ends: Vec<u32>,
    limit: usize,
}

impl RowBuilder {
    /// `limit` is the most bytes of a value to keep.
    pub fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            ends: Vec::new(),
            limit: limit.min(OFFSET_MASK as usize),
        }
    }

    pub fn push(&mut self, value: Option<&str>) {
        let Some(value) = value else {
            let end = self.ends.last().map_or(0, |end| end & OFFSET_MASK);
            self.ends.push(end | NULL_FLAG);
            return;
        };
        // A row's text can't pass what the offsets hold, whatever the limit.
        let room = (OFFSET_MASK as usize).saturating_sub(self.text.len());
        let limit = self.limit.min(room);
        let mut flag = 0;
        let mut kept = value;
        if value.len() > limit {
            let mut cut = limit;
            while !value.is_char_boundary(cut) {
                cut -= 1;
            }
            kept = &value[..cut];
            flag = CUT_FLAG;
        }
        self.text.push_str(kept);
        self.ends.push(self.text.len() as u32 | flag);
    }

    /// Pushes the first part of a longer value, marked as cut, so the grid
    /// fetches the whole value when it is copied or edited.
    pub fn push_partial(&mut self, value: &str) {
        self.push(Some(value));
        if let Some(end) = self.ends.last_mut() {
            *end |= CUT_FLAG;
        }
    }

    /// Like `push`, for bytes that should be UTF-8. Anything else is shown
    /// by its size, the way a grid shows a blob.
    pub fn push_bytes(&mut self, value: Option<&[u8]>) {
        match value.map(std::str::from_utf8) {
            None => self.push(None),
            Some(Ok(text)) => self.push(Some(text)),
            Some(Err(_)) => {
                let len = value.map_or(0, <[u8]>::len);
                self.push(Some(&format!("BLOB ({len} bytes)")))
            }
        }
    }

    /// The row built so far; the builder is left empty for the next.
    pub fn finish(&mut self) -> Row {
        let row = Row {
            text: self.text.as_str().into(),
            ends: self.ends.as_slice().into(),
        };
        self.text.clear();
        self.ends.clear();
        row
    }
}

/// Where a statement's results go as they arrive from the server.
pub trait RowSink {
    /// The most bytes of one value to keep.
    fn cell_limit(&self) -> usize {
        Limits::default().cell_bytes
    }

    /// A statement returned rows, with these columns. Rows that follow belong
    /// to it, until the next call.
    fn columns(&mut self, columns: Vec<String>);

    /// Returns `false` when no more rows are wanted. The driver then stops
    /// the query if it safely can, or reads the rest without keeping it.
    fn row(&mut self, row: Row) -> bool;

    /// A statement that returns no rows finished, changing this many.
    fn affected(&mut self, count: u64);
}

#[derive(Clone, Debug, Default)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
    /// Rows changed by a statement that returns no result set.
    pub affected: Option<u64>,
    /// Whether rows past the `Limits` were left out.
    pub truncated: bool,
    pub elapsed: Duration,
}

/// Collects a statement's results into a `QueryResult`. With several
/// statements, the last one that returned rows is kept.
pub struct Collect {
    result: QueryResult,
    limits: Limits,
    bytes: usize,
    /// Whether a later result set has begun, which replaces the current one.
    started: bool,
}

impl Collect {
    pub fn new(limits: Limits) -> Self {
        Self {
            result: QueryResult::default(),
            limits,
            bytes: 0,
            started: false,
        }
    }

    /// Keeps values whole rather than cutting them.
    pub fn whole_values(mut self) -> Self {
        self.limits.cell_bytes = usize::MAX;
        self
    }

    pub fn finish(mut self, elapsed: Duration) -> QueryResult {
        self.result.elapsed = elapsed;
        self.result
    }
}

impl RowSink for Collect {
    fn cell_limit(&self) -> usize {
        self.limits.cell_bytes
    }

    fn columns(&mut self, columns: Vec<String>) {
        self.result = QueryResult {
            columns,
            ..Default::default()
        };
        self.bytes = 0;
        self.started = true;
    }

    fn row(&mut self, row: Row) -> bool {
        if !self.limits.fits(self.result.rows.len(), self.bytes, &row) {
            self.result.truncated = true;
            return false;
        }
        self.bytes += row.byte_len();
        self.result.rows.push(row);
        true
    }

    fn affected(&mut self, count: u64) {
        if !self.started {
            self.result.affected = Some(count);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    /// The type as the engine spells it, such as `character varying(255)`.
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub primary_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
    /// It covers only some rows (a `WHERE` clause), or the engine says it
    /// isn't usable, so its uniqueness says nothing about the whole table.
    pub partial: bool,
}

/// A foreign key: these columns refer to those of another table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_schema: Option<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
}

impl ForeignKey {
    /// The table it refers to, as a relation to open.
    pub fn target(&self) -> Relation {
        Relation {
            schema: self.ref_schema.clone(),
            name: self.ref_table.clone(),
            kind: RelationKind::Table,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableStructure {
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKey>,
}

impl TableStructure {
    pub fn primary_key(&self) -> Vec<&str> {
        self.columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| c.name.as_str())
            .collect()
    }

    /// The best key the table itself has: its primary key, or else the
    /// narrowest unique index over whole columns that are all NOT NULL and
    /// covering every row. NULLs are never equal to each other, so a unique
    /// index on a nullable column can hold any number of rows with NULL.
    pub fn row_key(&self) -> Option<RowKey> {
        let primary: Vec<String> = self.primary_key().into_iter().map(String::from).collect();
        if !primary.is_empty() {
            return Some(RowKey::Primary(primary));
        }
        self.indexes
            .iter()
            .filter(|index| index.unique && !index.partial && !index.columns.is_empty())
            .filter_map(|index| {
                let columns = index
                    .columns
                    .iter()
                    .map(|listed| {
                        let column = self
                            .columns
                            .iter()
                            .find(|c| c.name == *listed || c.name == unquote(listed))?;
                        (!column.nullable).then(|| column.name.clone())
                    })
                    .collect::<Option<Vec<String>>>()?;
                Some((index.name.clone(), columns))
            })
            .min_by_key(|(_, columns)| columns.len())
            .map(|(index, columns)| RowKey::Unique { index, columns })
    }
}

/// An index column as an engine may list it: `"Name"` for a name that
/// needs quoting, with doubled quotes inside.
fn unquote(name: &str) -> String {
    match name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) {
        Some(inner) => inner.replace("\"\"", "\""),
        None => name.to_string(),
    }
}

/// How a table's rows are found again when they are edited. Every update
/// and delete must then change exactly one row, or the commit is undone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKey {
    Primary(Vec<String>),
    /// A unique index whose columns are all NOT NULL.
    Unique {
        index: String,
        columns: Vec<String>,
    },
    /// Columns the user picked, for a table with no key of its own. They
    /// may not be unique; a commit that finds several rows is undone.
    Chosen(Vec<String>),
    /// The engine's own id for each row, such as Postgres's `ctid` or
    /// SQLite's `rowid`, loaded with every page. The row's other values are
    /// checked too, in case the id was reused by another row since.
    RowId(String),
    /// Every column whose values the engine can compare. Rows identical in
    /// all of them are interchangeable, so one of them is changed; rows it
    /// can't tell apart otherwise are refused.
    AllColumns,
}

impl RowKey {
    /// The columns that are the key, for a key made of columns.
    pub fn columns(&self) -> Option<&[String]> {
        match self {
            RowKey::Primary(columns) | RowKey::Unique { columns, .. } | RowKey::Chosen(columns) => {
                Some(columns)
            }
            RowKey::RowId(_) | RowKey::AllColumns => None,
        }
    }

    /// Whether no two rows can share the key, so pages can follow it.
    pub fn is_unique(&self) -> bool {
        matches!(
            self,
            RowKey::Primary(_) | RowKey::Unique { .. } | RowKey::RowId(_)
        )
    }

    /// How an edit made with this key finds its row.
    pub fn matching(&self) -> Match {
        match self {
            RowKey::Primary(_) | RowKey::Unique { .. } | RowKey::Chosen(_) => Match::Key,
            RowKey::RowId(_) => Match::RowId,
            RowKey::AllColumns => Match::AllColumns,
        }
    }
}

/// What the columns of an edit's `key` are, for the driver building its
/// `WHERE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Match {
    /// Key columns, compared by value.
    #[default]
    Key,
    /// The engine's row id first, then the row's other values, which the
    /// driver checks where it can compare them as text.
    RowId,
    /// Every loaded value of the row. The driver compares the columns it
    /// can, and changes one row of those that match, if they are identical.
    AllColumns,
}

/// What the column holding the engine's row id is called in a page, last
/// in its columns. The grid takes it out before showing the rows.
pub const ROW_ID_COLUMN: &str = "__shokai_row_id";

/// Checks that an update or delete changed exactly one row; anything else
/// means the row isn't the one that was loaded, and the commit is undone.
pub fn check_one(change: &RowChange, count: u64) -> Result<()> {
    if matches!(change, RowChange::Insert { .. }) {
        return Ok(());
    }
    match count {
        1 => Ok(()),
        0 => bail!("a row was changed or deleted by someone else; reload and try again"),
        n => bail!(
            "{n} rows matched one edited row, so nothing was changed; choose key columns that tell the rows apart"
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

/// How a filter compares a column with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilterOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// The value appears in the column's text, ignoring case.
    Contains,
    NotContains,
    StartsWith,
    EndsWith,
    /// The value is a comma-separated list.
    In,
    IsNull,
    IsNotNull,
}

impl FilterOp {
    pub const ALL: [FilterOp; 13] = [
        FilterOp::Eq,
        FilterOp::Ne,
        FilterOp::Contains,
        FilterOp::NotContains,
        FilterOp::StartsWith,
        FilterOp::EndsWith,
        FilterOp::Lt,
        FilterOp::Le,
        FilterOp::Gt,
        FilterOp::Ge,
        FilterOp::In,
        FilterOp::IsNull,
        FilterOp::IsNotNull,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FilterOp::Eq => "=",
            FilterOp::Ne => "≠",
            FilterOp::Lt => "<",
            FilterOp::Le => "≤",
            FilterOp::Gt => ">",
            FilterOp::Ge => "≥",
            FilterOp::Contains => "contains",
            FilterOp::NotContains => "doesn't contain",
            FilterOp::StartsWith => "starts with",
            FilterOp::EndsWith => "ends with",
            FilterOp::In => "in",
            FilterOp::IsNull => "is NULL",
            FilterOp::IsNotNull => "is not NULL",
        }
    }

    /// Whether it compares with a value at all.
    pub fn takes_value(self) -> bool {
        !matches!(self, FilterOp::IsNull | FilterOp::IsNotNull)
    }
}

/// One condition on a table's rows. A page's filters all apply.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Filter {
    pub column: String,
    pub op: FilterOp,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageRequest {
    pub offset: u64,
    pub limit: u64,
    pub order_by: Option<(String, SortDirection)>,
    /// The primary key's columns, which every page is ordered by after the
    /// chosen sort. Without a total order the server may hand back the same
    /// row on two pages and never show another; a key makes paging stable.
    pub key: Vec<String>,
    /// The key of the last row already loaded. When set, the page starts
    /// after it instead of at `offset`, which the server finds through the
    /// key's index however deep the page is, where an offset makes it read
    /// and throw away every row before.
    pub after: Option<Vec<String>>,
    /// The most bytes of one value to keep; longer ones are cut.
    pub cell_bytes: usize,
    /// Conditions every row must meet.
    pub filters: Vec<Filter>,
    /// A condition written in the engine's own language, such as SQL after
    /// `WHERE`, met along with `filters`.
    pub condition: Option<String>,
    /// The engine's row id, such as `ctid`, to load with each row as a last
    /// column named `ROW_ID_COLUMN`, for tables edited by it. `key` is then
    /// that id alone.
    pub row_id: Option<String>,
}

impl PageRequest {
    /// Whether pages can start after a key rather than at an offset: only
    /// when the order is the key's own, since a sort on another column would
    /// need its value and NULLs in the condition as well.
    pub fn can_seek(&self) -> bool {
        !self.key.is_empty()
            && match &self.order_by {
                None => true,
                Some((column, _)) => self.key.len() == 1 && self.key[0] == *column,
            }
    }
}

/// A column name and its value as text, `None` for NULL.
pub type ColumnValue = (String, Option<String>);

/// One edit to a table's rows, each found by its `key` as `how` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowChange {
    Update {
        key: Vec<ColumnValue>,
        values: Vec<ColumnValue>,
        how: Match,
    },
    /// Columns left out take their defaults.
    Insert {
        values: Vec<ColumnValue>,
    },
    Delete {
        key: Vec<ColumnValue>,
        how: Match,
    },
}

/// Stops the statement running on a connection, from another thread, while
/// that connection is locked by the thread running it.
pub trait Canceller: Send + Sync {
    fn cancel(&self) -> Result<()>;
}

pub trait Connection: Send {
    fn kind(&self) -> DriverKind;

    /// A short description of the server or file, for the title bar.
    fn describe(&self) -> String;

    /// A handle that cancels whatever this connection is running, or `None`
    /// when the engine has no way to.
    fn canceller(&self) -> Option<Arc<dyn Canceller>>;

    fn relations(&mut self) -> Result<Vec<Relation>>;

    /// Runs SQL, one or more statements, handing results to `sink` as they
    /// arrive rather than after the last row.
    fn stream(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()>;

    /// Runs SQL and collects its result, within `limits`.
    fn execute_with(&mut self, sql: &str, limits: Limits) -> Result<QueryResult> {
        let started = Instant::now();
        let mut collect = Collect::new(limits);
        self.stream(sql, &mut collect)?;
        Ok(collect.finish(started.elapsed()))
    }

    fn structure(&mut self, relation: &Relation) -> Result<TableStructure>;

    /// One page of a relation's rows, every column.
    fn fetch_page(&mut self, relation: &Relation, page: &PageRequest) -> Result<QueryResult> {
        let kind = self.kind();
        let mut sql = format!(
            "SELECT {} FROM {}",
            select_list(kind, page),
            qualified_name(kind, relation)
        );
        let mut order = Vec::new();
        if let Some((column, direction)) = &page.order_by {
            let direction = match direction {
                SortDirection::Ascending => "ASC",
                SortDirection::Descending => "DESC",
            };
            order.push(format!("{} {direction}", kind.quote_ident(column)));
        }
        let sorted = page.order_by.as_ref().map(|(column, _)| column.as_str());
        order.extend(
            page.key
                .iter()
                .filter(|column| Some(column.as_str()) != sorted)
                .map(|column| kind.quote_ident(column)),
        );
        let mut conditions = filter_conditions(kind, &page.filters, page.condition.as_deref());
        let seek = page.after.as_ref().filter(|_| page.can_seek());
        if let Some(after) = seek {
            // A row comparison, `(a, b) > (…, …)`, which the SQL engines
            // answer from the primary key's index.
            let descending = matches!(page.order_by, Some((_, SortDirection::Descending)));
            let columns = page.key.iter().map(|c| kind.quote_ident(c));
            let values = after.iter().map(|v| kind.quote_literal(v));
            conditions.push(format!(
                "({}) {} ({})",
                columns.collect::<Vec<_>>().join(", "),
                if descending { "<" } else { ">" },
                values.collect::<Vec<_>>().join(", ")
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

    /// One whole value, for a value a page cut short. The row is
    /// found by its primary key.
    fn fetch_value(
        &mut self,
        relation: &Relation,
        key: &[ColumnValue],
        column: &str,
    ) -> Result<Option<String>> {
        let kind = self.kind();
        let key = self.comparable(relation, key)?;
        if key.is_empty() {
            bail!("this table has no key to find the row by, so the whole value can't be found");
        }
        let filter = key
            .iter()
            .map(|(name, value)| match value {
                Some(value) => {
                    format!("{} = {}", kind.quote_ident(name), kind.quote_literal(value))
                }
                None => format!("{} IS NULL", kind.quote_ident(name)),
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!(
            "SELECT {} FROM {} WHERE {filter}",
            kind.quote_ident(column),
            qualified_name(kind, relation)
        );
        let mut collect = Collect::new(Limits::default()).whole_values();
        self.stream(&sql, &mut collect)?;
        let result = collect.finish(Duration::ZERO);
        match result.rows.first() {
            Some(row) => Ok(row.get(0).map(String::from)),
            None => bail!("the row is gone; reload and try again"),
        }
    }

    /// Applies every change in one transaction and returns the rows changed.
    /// Each update and delete must change exactly one row (see `check_one`),
    /// or none of them is kept.
    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64>;

    /// The values of `key` whose columns this engine can compare reliably
    /// with the text the grid holds, for finding a row by all its columns.
    /// Floating-point numbers, documents and binary values don't come back
    /// equal to their text on every engine; those drivers leave them out.
    fn comparable(&mut self, relation: &Relation, key: &[ColumnValue]) -> Result<Vec<ColumnValue>> {
        let _ = relation;
        Ok(key.to_vec())
    }

    /// The statement that creates it: a table's `CREATE TABLE`, a view's or
    /// function's definition.
    fn definition(&mut self, relation: &Relation) -> Result<String> {
        let _ = relation;
        bail!("{} can't show definitions", self.kind().label())
    }

    /// The other databases on the server, which can be opened beside this
    /// one. Empty when there are none, or one connection sees them all.
    fn databases(&mut self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Whether running this would change anything, for connections that
    /// confirm or refuse writes. Errs on the side of yes.
    fn writes(&mut self, text: &str) -> Result<bool> {
        Ok(sql_writes(text))
    }
}

/// Whether SQL holds a statement that isn't a plain read. A statement is a
/// read when it starts with a reading keyword and holds no writing one,
/// so `WITH … DELETE` and `EXPLAIN ANALYZE DELETE` count as writes.
pub fn sql_writes(sql: &str) -> bool {
    const READS: [&str; 10] = [
        "SELECT", "WITH", "SHOW", "EXPLAIN", "DESCRIBE", "DESC", "VALUES", "TABLE", "PRAGMA", "USE",
    ];
    const WRITES: [&str; 14] = [
        "INSERT", "UPDATE", "DELETE", "MERGE", "UPSERT", "REPLACE", "CREATE", "ALTER", "DROP",
        "TRUNCATE", "GRANT", "REVOKE", "COPY", "CALL",
    ];
    let sql = without_comments(sql);
    split_statements(&sql).into_iter().any(|statement| {
        let words: Vec<String> = statement
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        let Some(first) = words.first() else {
            return false;
        };
        if !READS.contains(&first.as_str()) {
            return true;
        }
        // `PRAGMA x = y` sets; `SELECT … INTO` and `FOR UPDATE` lock or write.
        (first == "PRAGMA" && statement.contains('='))
            || words.iter().any(|w| WRITES.contains(&w.as_str()))
            || words.windows(2).any(|w| w[0] == "FOR" && w[1] == "UPDATE")
    })
}

/// SQL with its comments blanked out, so a statement's first word is its
/// keyword rather than the first word of a note above it. Quoted text is
/// kept as it is.
fn without_comments(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"' | b'`') => {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                i = (i + 1).min(bytes.len());
                out.extend_from_slice(&bytes[start..i]);
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                out.push(b' ');
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                out.push(b' ');
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    // Only ASCII was removed, so what is left is still UTF-8.
    String::from_utf8(out).unwrap_or_else(|_| sql.to_string())
}

/// Whether a value meets a filter, for engines that filter rows themselves.
/// Numbers compare as numbers when both sides are; text ignores case.
pub fn filter_matches(filter: &Filter, value: Option<&str>) -> bool {
    let Some(value) = value else {
        return matches!(
            filter.op,
            FilterOp::IsNull | FilterOp::Ne | FilterOp::NotContains
        );
    };
    let wanted = filter.value.as_str();
    let ordering = || match (value.trim().parse::<f64>(), wanted.trim().parse::<f64>()) {
        (Ok(a), Ok(b)) => a.partial_cmp(&b),
        _ => Some(value.cmp(wanted)),
    };
    let lower = value.to_lowercase();
    let needle = wanted.to_lowercase();
    use std::cmp::Ordering::*;
    match filter.op {
        FilterOp::Eq => ordering() == Some(Equal),
        FilterOp::Ne => ordering() != Some(Equal),
        FilterOp::Lt => ordering() == Some(Less),
        FilterOp::Le => matches!(ordering(), Some(Less | Equal)),
        FilterOp::Gt => ordering() == Some(Greater),
        FilterOp::Ge => matches!(ordering(), Some(Greater | Equal)),
        FilterOp::Contains => lower.contains(&needle),
        FilterOp::NotContains => !lower.contains(&needle),
        FilterOp::StartsWith => lower.starts_with(&needle),
        FilterOp::EndsWith => lower.ends_with(&needle),
        FilterOp::In => wanted.split(',').any(|v| v.trim() == value),
        FilterOp::IsNull => false,
        FilterOp::IsNotNull => true,
    }
}

/// SQL conditions for a page's filters and condition, each ready to join
/// with `AND`.
pub fn filter_conditions(
    kind: DriverKind,
    filters: &[Filter],
    condition: Option<&str>,
) -> Vec<String> {
    let mut conditions: Vec<String> = filters
        .iter()
        .map(|filter| {
            let column = kind.quote_ident(&filter.column);
            let text = (kind.info().text_expr)(&column);
            let value = kind.quote_literal(&filter.value);
            let like = |pattern: String| kind.quote_literal(&pattern);
            let escaped = filter
                .value
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let ilike = |pattern: String| (kind.info().ilike)(&text, &like(pattern));
            match filter.op {
                FilterOp::Eq => format!("{column} = {value}"),
                FilterOp::Ne => format!("({column} <> {value} OR {column} IS NULL)"),
                FilterOp::Lt => format!("{column} < {value}"),
                FilterOp::Le => format!("{column} <= {value}"),
                FilterOp::Gt => format!("{column} > {value}"),
                FilterOp::Ge => format!("{column} >= {value}"),
                FilterOp::Contains => ilike(format!("%{escaped}%")),
                FilterOp::NotContains => {
                    format!(
                        "(NOT {} OR {column} IS NULL)",
                        ilike(format!("%{escaped}%"))
                    )
                }
                FilterOp::StartsWith => ilike(format!("{escaped}%")),
                FilterOp::EndsWith => ilike(format!("%{escaped}")),
                FilterOp::In => {
                    let values: Vec<String> = filter
                        .value
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(|v| kind.quote_literal(v))
                        .collect();
                    if values.is_empty() {
                        "FALSE".into()
                    } else {
                        format!("{column} IN ({})", values.join(", "))
                    }
                }
                FilterOp::IsNull => format!("{column} IS NULL"),
                FilterOp::IsNotNull => format!("{column} IS NOT NULL"),
            }
        })
        .collect();
    if let Some(condition) = condition.map(str::trim).filter(|c| !c.is_empty()) {
        conditions.push(format!("({condition})"));
    }
    conditions
}

/// Splits SQL on semicolons outside quotes and comments. Dollar-quoted
/// bodies may be split wrongly, which only ever counts too many statements.
pub fn split_statements(sql: &str) -> Vec<&str> {
    let bytes = sql.as_bytes();
    let mut statements = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b';' => {
                statements.push(&sql[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    statements.push(&sql[start.min(sql.len())..]);
    statements
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// What a page selects: every column, then the row id when asked for.
pub fn select_list(kind: DriverKind, page: &PageRequest) -> String {
    match &page.row_id {
        Some(id) => format!("*, {id} AS {}", kind.quote_ident(ROW_ID_COLUMN)),
        None => "*".into(),
    }
}

/// The relation's name, quoted for use in SQL.
pub fn qualified_name(kind: DriverKind, relation: &Relation) -> String {
    match &relation.schema {
        Some(schema) => format!(
            "{}.{}",
            kind.quote_ident(schema),
            kind.quote_ident(&relation.name)
        ),
        None => kind.quote_ident(&relation.name),
    }
}

pub fn connect(params: &ConnectParams) -> Result<Box<dyn Connection>> {
    let info = params.kind.info();
    let mut connection = match &params.ssh {
        Some(tunnel) if !info.file && !tunnel.host.trim().is_empty() => {
            ssh::connect_through(tunnel, params, info.connect)?
        }
        _ => (info.connect)(params)?,
    };
    if let Some(init) = params.options.get("init").filter(|s| !s.trim().is_empty()) {
        let mut collect = Collect::new(Limits::default());
        connection
            .stream(init, &mut collect)
            .context("the connection's init statements failed")?;
    }
    Ok(connection)
}
