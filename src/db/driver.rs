//! What the app knows about each engine, in one place. The rest of the app
//! asks a `DriverKind` for its `DriverInfo` rather than matching on engines,
//! so adding an engine is a module with a `Connection` and an `INFO`, a
//! variant, and a line in `DriverKind::info`.

use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{ConnectParams, Connection, SslMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DriverKind {
    Postgres,
    Mysql,
    Sqlite,
    /// Redis, and the servers that speak its protocol: Valkey, KeyDB,
    /// Dragonfly.
    Redis,
    Clickhouse,
    Duckdb,
    Mongodb,
    /// Microsoft SQL Server and Azure SQL.
    SqlServer,
}

/// The colour an engine's badge takes, from the theme's palette.
#[allow(dead_code, reason = "a palette for engines to come")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accent {
    Blue,
    Yellow,
    Cyan,
    Red,
    Green,
    Orange,
    Purple,
    Magenta,
}

/// What a connection to an engine can be given, which decides the fields
/// the connection form shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Supports {
    /// TLS, with certificate files.
    pub tls: bool,
    /// A Unix socket in place of host and port.
    pub socket: bool,
    /// An SSH tunnel to the server.
    pub ssh: bool,
    /// The server can offer TLS on its usual port, so `Prefer` means
    /// something. Redis can't: TLS is a port of its own.
    pub tls_negotiation: bool,
}

impl Supports {
    pub const SERVER: Supports = Supports {
        tls: true,
        socket: true,
        ssh: true,
        tls_negotiation: true,
    };
    pub const FILE: Supports = Supports {
        tls: false,
        socket: false,
        ssh: false,
        tls_negotiation: false,
    };
}

pub struct DriverInfo {
    /// How saved connections name the engine. Never changes once released.
    pub id: &'static str,
    pub label: &'static str,
    /// Two letters for the badge.
    pub short: &'static str,
    pub accent: Accent,
    pub default_port: Option<u16>,
    pub default_ssl: SslMode,
    /// The database is a file rather than a server.
    pub file: bool,
    /// The editor takes SQL, rather than the engine's own commands.
    pub sql: bool,
    pub supports: Supports,
    /// What an empty editor suggests typing.
    pub example_query: &'static str,
    /// What the database field means, as its placeholder.
    pub database_hint: &'static str,
    /// A URL to show as an example in the form.
    pub url_example: &'static str,
    /// Options the driver reads, with what each does, for the form's
    /// options field.
    pub options_help: &'static str,
    /// Reads a URL or connection string of this engine's, or returns `None`
    /// when it isn't one.
    pub parse_url: fn(&str) -> Option<Result<ConnectParams>>,
    pub connect: fn(&ConnectParams) -> Result<Box<dyn Connection>>,
    pub quote_ident: fn(&str) -> String,
    /// Quotes a value as a string literal. The server reads it as the type
    /// of whatever it is compared with, so it serves for keys of any type.
    /// Used only where a statement can't take parameters.
    pub quote_literal: fn(&str) -> String,
    /// A quoted column as text, for filters that match text in any column.
    pub text_expr: fn(&str) -> String,
    /// `text LIKE pattern`, ignoring case, with `\` escaping `%` and `_`.
    pub ilike: fn(&str, &str) -> String,
    /// The column the engine keeps for every row of a table, such as
    /// Postgres's `ctid`, which edits can find a row by when the table has
    /// no key. `None` when there is none.
    pub row_id: Option<&'static str>,
    /// Whether a table without a key or row id can be edited by matching
    /// every column, changing one row of those identical ones.
    pub edit_by_all_columns: bool,
}

/// `CAST(column AS TEXT)`, which Postgres and SQLite understand.
pub fn text_cast(column: &str) -> String {
    format!("CAST({column} AS TEXT)")
}

/// `LOWER(text) LIKE LOWER(pattern) ESCAPE '\'`, which every SQL engine
/// understands.
pub fn lower_like(text: &str, pattern: &str) -> String {
    format!("LOWER({text}) LIKE LOWER({pattern}) ESCAPE '\\'")
}

impl DriverKind {
    /// In the order the driver list shows them. URLs are offered to each in
    /// this order too, so a catch-all reader (file paths) goes last.
    pub const ALL: [DriverKind; 8] = [
        DriverKind::Postgres,
        DriverKind::Mysql,
        DriverKind::SqlServer,
        DriverKind::Redis,
        DriverKind::Mongodb,
        DriverKind::Clickhouse,
        DriverKind::Duckdb,
        DriverKind::Sqlite,
    ];

    pub fn info(self) -> &'static DriverInfo {
        match self {
            DriverKind::Postgres => &super::postgres::INFO,
            DriverKind::Mysql => &super::mysql::INFO,
            DriverKind::Sqlite => &super::sqlite::INFO,
            DriverKind::Redis => &super::redis::INFO,
            DriverKind::Clickhouse => &super::clickhouse::INFO,
            DriverKind::Duckdb => &super::duckdb::INFO,
            DriverKind::Mongodb => &super::mongodb::INFO,
            DriverKind::SqlServer => &super::sqlserver::INFO,
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.info().id == id)
    }

    pub fn label(self) -> &'static str {
        self.info().label
    }

    pub fn is_sql(self) -> bool {
        self.info().sql
    }

    pub fn is_file(self) -> bool {
        self.info().file
    }

    pub fn example_query(self) -> &'static str {
        self.info().example_query
    }

    pub fn default_port(self) -> Option<u16> {
        self.info().default_port
    }

    pub fn quote_ident(self, ident: &str) -> String {
        (self.info().quote_ident)(ident)
    }

    pub fn quote_literal(self, value: &str) -> String {
        (self.info().quote_literal)(value)
    }
}

impl Serialize for DriverKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.info().id)
    }
}

impl<'de> Deserialize<'de> for DriverKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = String::deserialize(deserializer)?;
        DriverKind::from_id(&id)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown driver: {id}")))
    }
}

/// `"name"`, doubling quotes inside: the SQL standard's identifier quoting.
pub fn quote_ident_double(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// `'text'`, doubling quotes inside: the SQL standard's string literal.
pub fn quote_literal_single(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}
