//! The command line: saved connections and projects, queries, and the MCP
//! server, without opening a window. Everything reads and writes the same
//! `connections.json` and credential store as the app, so a connection
//! added here shows up on the connections screen, and the other way round.

pub mod install;
mod manage;
mod output;
pub mod query;

use std::io::{IsTerminal as _, Read as _};

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::connections::{self, SavedConnection, Store};
use crate::db::{self, ConnectParams, Connection};

const AFTER_HELP: &str = "\
With no command, or with a TARGET, the app opens. A TARGET is a URL
(postgres://user:pass@host:5432/db, mysql://…, redis://…) or the path of a
SQLite or DuckDB file; it connects on launch without being saved.

A CONNECTION argument is the name or id of a saved connection. Commands that
only read also take a URL or a file path, used once and not saved.

Environment:
  SHOKAI_CONFIG_DIR  Where connections and settings are kept
  SHOKAI_PASSWORD    The password for a connection that has none saved
  SHOKAI_SSH         The ssh program for SSH tunnels (default: the system's)
  SHOKAI_LOG         Log filter, e.g. debug (logs go to <config dir>/logs)";

#[derive(Parser)]
#[command(
    name = "shokai",
    version,
    about = "Shōkai — a database client for PostgreSQL, MySQL, SQL Server, SQLite, DuckDB, ClickHouse, MongoDB and Redis",
    after_help = AFTER_HELP,
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// A URL or file to open in the app
    pub target: Option<String>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Saved connections: list, add, edit, test and remove them
    #[command(subcommand, visible_alias = "conn")]
    Connection(ConnectionCommand),
    /// Projects: named sets of connections that open together
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Run SQL, or the engine's own commands, and print the result
    #[command(visible_alias = "q")]
    Query(QueryArgs),
    /// List a connection's tables, views and other objects
    Tables(TablesArgs),
    /// Show a table's columns, indexes and foreign keys
    Describe(DescribeArgs),
    /// List the other databases on a connection's server
    Databases(TargetArgs),
    /// Serve saved connections to AI assistants over MCP, on stdin and stdout
    Mcp(crate::mcp::McpArgs),
    /// Put the `shokai` command on your PATH (also in the app's Preferences)
    InstallCli,
    /// Take the `shokai` command off your PATH
    UninstallCli,
}

#[derive(Subcommand)]
pub enum ConnectionCommand {
    /// List saved connections
    #[command(visible_alias = "ls")]
    List(JsonFlag),
    /// Show a saved connection's settings
    Show {
        connection: String,
        #[command(flatten)]
        json: JsonFlag,
    },
    /// Save a new connection
    Add(Box<AddArgs>),
    /// Change a saved connection
    Edit(Box<EditArgs>),
    /// Delete a saved connection, its saved password, and its place in projects
    #[command(visible_alias = "rm")]
    Remove { connection: String },
    /// Connect, and report the server and how long it took
    Test(TargetArgs),
}

#[derive(Subcommand)]
pub enum ProjectCommand {
    /// List projects
    #[command(visible_alias = "ls")]
    List(JsonFlag),
    /// Show a project and its connections
    Show {
        project: String,
        #[command(flatten)]
        json: JsonFlag,
    },
    /// Create a project from saved connections
    Create {
        name: String,
        /// Saved connections, by name or id, in the order they open
        #[arg(required = true)]
        connections: Vec<String>,
    },
    /// Add connections to a project
    Add {
        project: String,
        #[arg(required = true)]
        connections: Vec<String>,
    },
    /// Take connections out of a project; they stay saved
    Remove {
        project: String,
        #[arg(required = true)]
        connections: Vec<String>,
    },
    /// Rename a project
    Rename { project: String, name: String },
    /// Delete a project and its saved tabs; its connections stay saved
    Delete { project: String },
}

#[derive(Args)]
pub struct JsonFlag {
    /// Print JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct TargetArgs {
    /// A saved connection's name or id, or a URL or file path
    pub connection: String,
}

#[derive(Args)]
pub struct QueryArgs {
    /// A saved connection's name or id, or a URL or file path
    pub connection: String,
    /// What to run. Without it, it is read from --file or standard input
    #[arg(allow_hyphen_values = true)]
    pub sql: Option<String>,
    /// Read what to run from a file
    #[arg(short, long, conflicts_with = "sql")]
    pub file: Option<std::path::PathBuf>,
    #[arg(long, value_enum, default_value_t = Format::Table)]
    pub format: Format,
    /// The most rows to keep
    #[arg(long, default_value_t = 10_000)]
    pub max_rows: usize,
    /// Run statements that write on a connection that asks first
    #[arg(short, long)]
    pub yes: bool,
}

#[derive(Args)]
pub struct TablesArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Only objects in this schema
    #[arg(long)]
    pub schema: Option<String>,
    #[command(flatten)]
    pub json: JsonFlag,
}

#[derive(Args)]
pub struct DescribeArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// The table, as `name` or `schema.name`
    pub table: String,
    #[command(flatten)]
    pub json: JsonFlag,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// Aligned columns, for reading
    Table,
    Csv,
    Tsv,
    /// An array of objects, values as strings and NULL as null
    Json,
    /// One object a line
    Jsonl,
    Markdown,
}

/// What a connection is saved with; `add` and `edit` share these.
#[derive(Args, Default)]
pub struct ConnectionFields {
    /// The engine, when there is no URL to tell
    #[arg(long, value_parser = parse_driver)]
    pub driver: Option<db::DriverKind>,
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long)]
    pub port: Option<u16>,
    #[arg(long)]
    pub user: Option<String>,
    #[arg(long)]
    pub database: Option<String>,
    /// The database file, for SQLite and DuckDB
    #[arg(long)]
    pub file: Option<String>,
    /// A Unix socket to connect through instead of host and port
    #[arg(long)]
    pub socket: Option<String>,
    /// disable, prefer, require, verify-ca or verify-full
    #[arg(long, value_parser = parse_ssl)]
    pub ssl: Option<db::SslMode>,
    /// A CA certificate (PEM) to verify the server with
    #[arg(long)]
    pub tls_ca: Option<String>,
    /// A client certificate (PEM)
    #[arg(long)]
    pub tls_cert: Option<String>,
    /// The client certificate's key (PEM)
    #[arg(long)]
    pub tls_key: Option<String>,
    /// An SSH host, or an alias from ~/.ssh/config, to tunnel through
    #[arg(long)]
    pub ssh_host: Option<String>,
    #[arg(long)]
    pub ssh_port: Option<u16>,
    #[arg(long)]
    pub ssh_user: Option<String>,
    /// A private key for the tunnel
    #[arg(long)]
    pub ssh_key: Option<String>,
    /// A driver option, key=value; an empty value removes it. Repeatable
    #[arg(long = "option", value_name = "KEY=VALUE")]
    pub options: Vec<String>,
    /// none, local, development, staging or production
    #[arg(long, value_enum)]
    pub tag: Option<TagArg>,
    /// by-tag, off, confirm or read-only
    #[arg(long, value_enum)]
    pub safety: Option<SafetyArg>,
    /// Read the password from the first line of standard input
    #[arg(long)]
    pub password_stdin: bool,
    /// Don't keep the password in the system credential store
    #[arg(long)]
    pub no_save_password: bool,
}

#[derive(Args)]
pub struct AddArgs {
    /// A URL or file path to fill the settings from
    pub url: Option<String>,
    /// The name shown in the list (default: database @ host, or the file's name)
    #[arg(long)]
    pub name: Option<String>,
    #[command(flatten)]
    pub fields: ConnectionFields,
    /// Connect before saving, and save only if that works
    #[arg(long)]
    pub test: bool,
}

#[derive(Args)]
pub struct EditArgs {
    pub connection: String,
    /// Replace the settings with a URL's; flags still apply on top
    #[arg(long)]
    pub url: Option<String>,
    /// A new name
    #[arg(long)]
    pub name: Option<String>,
    #[command(flatten)]
    pub fields: ConnectionFields,
    /// Keep the password in the system credential store again
    #[arg(long, conflicts_with = "no_save_password")]
    pub save_password: bool,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum TagArg {
    None,
    Local,
    Development,
    Staging,
    Production,
}

impl From<TagArg> for connections::Tag {
    fn from(tag: TagArg) -> Self {
        match tag {
            TagArg::None => Self::None,
            TagArg::Local => Self::Local,
            TagArg::Development => Self::Development,
            TagArg::Staging => Self::Staging,
            TagArg::Production => Self::Production,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum SafetyArg {
    ByTag,
    Off,
    Confirm,
    ReadOnly,
}

impl From<SafetyArg> for connections::Safety {
    fn from(safety: SafetyArg) -> Self {
        match safety {
            SafetyArg::ByTag => Self::ByTag,
            SafetyArg::Off => Self::Off,
            SafetyArg::Confirm => Self::Confirm,
            SafetyArg::ReadOnly => Self::ReadOnly,
        }
    }
}

fn parse_driver(id: &str) -> Result<db::DriverKind, String> {
    let id = id.to_ascii_lowercase();
    let alias = match id.as_str() {
        "pg" | "postgresql" => "postgres",
        "mssql" | "sql-server" | "sqlserver" => db::DriverKind::SqlServer.info().id,
        "mongo" => db::DriverKind::Mongodb.info().id,
        "mariadb" => "mysql",
        "valkey" => "redis",
        other => other,
    };
    db::DriverKind::from_id(alias).ok_or_else(|| {
        let ids: Vec<_> = db::DriverKind::ALL.iter().map(|k| k.info().id).collect();
        format!("expected one of: {}", ids.join(", "))
    })
}

fn parse_ssl(name: &str) -> Result<db::SslMode, String> {
    db::SslMode::from_name(name)
        .ok_or_else(|| "expected disable, prefer, require, verify-ca or verify-full".into())
}

/// Runs a command, printing why when it fails.
pub fn run(command: Command) -> std::process::ExitCode {
    let result = match command {
        Command::Connection(command) => manage::connection(command),
        Command::Project(command) => manage::project(command),
        Command::Query(args) => query::query(args),
        Command::Tables(args) => query::tables(args),
        Command::Describe(args) => query::describe(args),
        Command::Databases(args) => query::databases(args),
        Command::Mcp(args) => crate::mcp::serve(args),
        Command::InstallCli => install::install(true).map(|installed| {
            println!("Installed {}.", installed.path.display());
            if let Some(note) = installed.note {
                println!("{note}");
            }
        }),
        Command::UninstallCli => install::uninstall(true).map(|removed| match removed {
            Some(path) => println!("Removed {}.", path.display()),
            None => println!("The shokai command wasn't installed."),
        }),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// What a command connects to: a saved connection, or a URL used once.
pub struct Target {
    pub saved: Option<SavedConnection>,
    pub params: ConnectParams,
}

impl Target {
    /// A saved connection's name or id, or else a URL or file path.
    pub fn resolve(name_or_url: &str) -> Result<Self> {
        let store = Store::load_default();
        match store.find(name_or_url) {
            Ok(saved) => Ok(Self {
                params: saved.params(),
                saved: Some(saved.clone()),
            }),
            Err(error) => {
                let looks_like_target =
                    name_or_url.contains("://") || std::path::Path::new(name_or_url).exists();
                if !looks_like_target {
                    return Err(error);
                }
                Ok(Self {
                    saved: None,
                    params: ConnectParams::parse(name_or_url)?,
                })
            }
        }
    }

    pub fn name(&self) -> String {
        match &self.saved {
            Some(saved) => saved.name.clone(),
            None => connections::default_name(&self.params),
        }
    }

    pub fn safety(&self) -> connections::Safety {
        self.saved
            .as_ref()
            .map_or(connections::Safety::Off, SavedConnection::safety)
    }

    pub fn connect(&self) -> Result<Box<dyn Connection>> {
        connect(self.saved.as_ref(), self.params.clone())
    }
}

/// Connects with a saved connection's stored secrets filled in, and
/// `SHOKAI_PASSWORD` for a password that isn't stored. Blocks.
pub fn connect(
    saved: Option<&SavedConnection>,
    mut params: ConnectParams,
) -> Result<Box<dyn Connection>> {
    if let Some(saved) = saved.filter(|s| s.save_password) {
        connections::fill_secrets(&mut params, &saved.id)?;
    }
    if params.password.is_empty()
        && let Ok(password) = std::env::var("SHOKAI_PASSWORD")
    {
        params.password = password;
    }
    db::connect(&params)
}

/// All of standard input, for SQL piped in.
fn read_stdin() -> Result<String> {
    if std::io::stdin().is_terminal() {
        bail!("nothing to run: pass it as an argument, with --file, or on standard input");
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .context("couldn't read standard input")?;
    Ok(text)
}

/// Release builds on Windows are GUI programs with no console of their
/// own; this prints to the one the command was typed in.
#[cfg(windows)]
pub fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // Fails harmlessly when there is no parent console, or already one.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
pub fn attach_console() {}
