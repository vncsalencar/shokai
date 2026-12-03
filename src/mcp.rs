//! `shokai mcp`: a Model Context Protocol server on stdin and stdout, so an
//! AI assistant (Claude Code, Claude Desktop, Cursor, Zed…) can look at and
//! query the connections saved in the app.
//!
//! The assistant starts this process and talks JSON-RPC to it; nothing
//! listens on the network. Connections are read from the app's store on
//! every call, so ones saved in the app are there without a restart. Each
//! opens on first use and stays open for the next call.
//!
//! Reading is the default: `query` refuses statements that write, and
//! connections are opened read-only where the engine can be asked to.
//! `--allow-writes` adds an `execute` tool, which still refuses connections
//! whose safety asks first or is read-only, since nobody is there to ask.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::Args;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt as _, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::cli::query::{find_relation, relation_json, structure_json};
use crate::connections::{Safety, SavedConnection, Store};
use crate::db::{Canceller, Connection, Limits, RelationKind};
use crate::notebooks::{self, NotebookFile, Run, SavedCell};
use crate::workspace::history;

#[derive(Args)]
pub struct McpArgs {
    /// Offer only this saved connection, by name or id. Repeatable; with
    /// neither this nor --project, every saved connection is offered
    #[arg(long = "connection", short = 'c', value_name = "CONNECTION")]
    connections: Vec<String>,
    /// Offer only this project's connections. Repeatable
    #[arg(long = "project", short = 'p', value_name = "PROJECT")]
    projects: Vec<String>,
    /// Add an `execute` tool that runs statements that write, on connections
    /// whose safety is off
    #[arg(long)]
    allow_writes: bool,
    /// The most rows a query may return to the assistant
    #[arg(long, default_value_t = 1000)]
    max_rows: usize,
    /// Seconds a statement may run before it is cancelled
    #[arg(long, default_value_t = 60)]
    timeout: u64,
}

const INSTRUCTIONS: &str = "\
Shōkai's saved database connections. Start with `list_connections` to see \
what there is, then `list_tables` and `describe_table` to learn a schema \
before writing a query. Notebooks keep SQL cells and their past runs per \
connection: `list_notebooks`, `read_notebook`, `diff_runs` and `run_cell` \
work with them, and `query_history` lists what ran before. `query` runs \
statements that only read; SQL engines take SQL, Redis and MongoDB take \
their own commands as in their shells. \
Results are capped, so filter and aggregate in the query rather than \
fetching whole tables. Values come back as text, with NULL as null.";

/// The longest value sent back, in bytes; longer ones are cut and end in
/// `…`. Keeps one large document from filling the assistant's context.
const CELL_BYTES: usize = 2048;

pub fn serve(args: McpArgs) -> Result<()> {
    let scope = Scope::new(&args)?;
    let server = Server::new(args, scope);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("couldn't start the MCP server's runtime")?;
    let open = server.open.clone();
    let served = runtime.block_on(async move {
        tracing::info!("mcp: serving on stdio");
        let service = server
            .serve(rmcp::transport::stdio())
            .await
            .context("the MCP client didn't start a session")?;
        service.waiting().await?;
        tracing::info!("mcp: client went away");
        anyhow::Ok(())
    });
    // Outside the runtime, where the connections' own runtimes may drop.
    lock(&open).clear();
    served
}

/// Which saved connections are offered: all of them, or those named and
/// those in the projects named, kept by id so renames don't matter.
enum Scope {
    All,
    Only {
        connections: Vec<String>,
        projects: Vec<String>,
    },
}

impl Scope {
    fn new(args: &McpArgs) -> Result<Self> {
        if args.connections.is_empty() && args.projects.is_empty() {
            return Ok(Scope::All);
        }
        let store = Store::load_default();
        Ok(Scope::Only {
            connections: args
                .connections
                .iter()
                .map(|name| store.find(name).map(|c| c.id.clone()))
                .collect::<Result<_>>()?,
            projects: args
                .projects
                .iter()
                .map(|name| store.find_project(name).map(|p| p.id.clone()))
                .collect::<Result<_>>()?,
        })
    }

    /// The connections on offer now, read fresh from the store.
    fn connections(&self) -> Vec<SavedConnection> {
        let store = Store::load_default();
        let all = store.connections();
        match self {
            Scope::All => all.into_iter().cloned().collect(),
            Scope::Only {
                connections,
                projects,
            } => {
                let mut ids = connections.clone();
                for project in projects.iter().filter_map(|id| store.project(id)) {
                    ids.extend(project.connections.iter().cloned());
                }
                all.into_iter()
                    .filter(|c| ids.contains(&c.id))
                    .cloned()
                    .collect()
            }
        }
    }

    /// One connection on offer, by name or id.
    fn find(&self, name_or_id: &str) -> Result<SavedConnection, String> {
        let offered = self.connections();
        if let Some(saved) = offered.iter().find(|c| c.id == name_or_id) {
            return Ok(saved.clone());
        }
        let wanted = name_or_id.to_lowercase();
        let named: Vec<_> = offered
            .iter()
            .filter(|c| c.name.to_lowercase() == wanted)
            .collect();
        match named.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err(format!(
                "no connection “{name_or_id}”; call list_connections for the ones available"
            )),
            _ => Err(format!(
                "several connections are named “{name_or_id}”; pass the id from list_connections"
            )),
        }
    }
}

/// A connection kept open between calls.
struct Open {
    /// What it was opened with; a change in the app opens it again.
    saved: SavedConnection,
    connection: Arc<Mutex<Box<dyn Connection>>>,
    canceller: Option<Arc<dyn Canceller>>,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone)]
struct Server {
    scope: Arc<Scope>,
    open: Arc<Mutex<HashMap<String, Open>>>,
    allow_writes: bool,
    max_rows: usize,
    timeout: Duration,
    tool_router: ToolRouter<Self>,
}

#[derive(Deserialize, JsonSchema)]
struct ConnectionParams {
    /// The connection's name or id, from list_connections
    connection: String,
}

#[derive(Deserialize, JsonSchema)]
struct TablesParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// Only objects in this schema
    #[serde(default)]
    schema: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct DescribeParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The table or view, as `name` or `schema.name`
    table: String,
}

#[derive(Deserialize, JsonSchema)]
struct QueryParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The statement to run: SQL, or a Redis or MongoDB shell command
    sql: String,
    /// The most rows to return (default 100)
    #[serde(default)]
    max_rows: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct ExecuteParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The statement to run: SQL, or a Redis or MongoDB shell command
    sql: String,
}

#[derive(Deserialize, JsonSchema)]
struct ListNotebooksParams {
    /// Only this connection's notebooks, by name or id
    #[serde(default)]
    connection: Option<String>,
    /// Only the notebooks of this project's connections, by name or id
    #[serde(default)]
    project: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct NotebookParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The notebook's name or id, from list_notebooks
    notebook: String,
}

#[derive(Deserialize, JsonSchema)]
struct CellParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The notebook's name or id, from list_notebooks
    notebook: String,
    /// The cell's number, from 1, as read_notebook lists them
    cell: usize,
}

#[derive(Deserialize, JsonSchema)]
struct RunParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The notebook's name or id, from list_notebooks
    notebook: String,
    /// The cell's number, from 1
    cell: usize,
    /// The run's number, from 1 (oldest); the latest when left out
    #[serde(default)]
    run: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct DiffParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The notebook's name or id, from list_notebooks
    notebook: String,
    /// The cell's number, from 1
    cell: usize,
    /// The earlier run's number, from 1; the one before `to` when left out
    #[serde(default)]
    from: Option<usize>,
    /// The later run's number, from 1; the latest when left out
    #[serde(default)]
    to: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct CreateNotebookParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The notebook's name, as shown in the app
    name: String,
    /// SQL for its first cells, in order
    #[serde(default)]
    cells: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
struct AddCellParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The notebook's name or id, from list_notebooks
    notebook: String,
    /// The cell's SQL
    sql: String,
    /// Where it goes, as a cell number from 1; at the end when left out
    #[serde(default)]
    position: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct UpdateCellParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// The notebook's name or id, from list_notebooks
    notebook: String,
    /// The cell's number, from 1
    cell: usize,
    /// The cell's new SQL; its past runs are kept
    sql: String,
}

#[derive(Deserialize, JsonSchema)]
struct HistoryParams {
    /// The connection's name or id, from list_connections
    connection: String,
    /// Only statements containing this text, ignoring case
    #[serde(default)]
    search: Option<String>,
    /// The most entries to return, newest first (default 20)
    #[serde(default)]
    limit: Option<usize>,
}

#[tool_router(router = tool_router)]
impl Server {
    fn new(args: McpArgs, scope: Scope) -> Self {
        let mut tool_router = Self::tool_router();
        if !args.allow_writes {
            tool_router.remove_route("execute");
        }
        Self {
            scope: Arc::new(scope),
            open: Arc::default(),
            allow_writes: args.allow_writes,
            max_rows: args.max_rows.max(1),
            timeout: Duration::from_secs(args.timeout.max(1)),
            tool_router,
        }
    }

    /// The saved database connections that can be queried, with each one's
    /// engine, where it points, its tag (such as production) and whether
    /// writes are allowed.
    #[tool(annotations(title = "List connections", read_only_hint = true))]
    async fn list_connections(&self) -> Result<String, String> {
        let allow_writes = self.allow_writes;
        let list: Vec<Value> = self
            .scope
            .connections()
            .iter()
            .map(|c| {
                json!({
                    "name": c.name,
                    "id": c.id,
                    "engine": c.kind().label(),
                    "where": c.summary(),
                    "tag": (c.tag != crate::connections::Tag::None).then(|| c.tag.label()),
                    "language": if c.kind().is_sql() { "SQL" } else { c.kind().label() },
                    "writes_allowed": allow_writes && c.safety() == Safety::Off,
                })
            })
            .collect();
        to_text(&list)
    }

    /// The other databases on a connection's server. Empty when the engine
    /// has none, or the connection already sees them all.
    #[tool(annotations(title = "List databases", read_only_hint = true))]
    async fn list_databases(
        &self,
        Parameters(params): Parameters<ConnectionParams>,
    ) -> Result<String, String> {
        let names = self
            .run(&params.connection, |connection| connection.databases())
            .await?;
        to_text(&names)
    }

    /// A connection's tables, views, materialized views, functions and other
    /// objects, with their schema and kind.
    #[tool(annotations(title = "List tables", read_only_hint = true))]
    async fn list_tables(
        &self,
        Parameters(params): Parameters<TablesParams>,
    ) -> Result<String, String> {
        let schema = params.schema;
        let relations = self
            .run(&params.connection, move |connection| {
                Ok(connection
                    .relations()?
                    .into_iter()
                    .filter(|r| schema.is_none() || r.schema == schema)
                    .map(|r| relation_json(&r))
                    .collect::<Vec<_>>())
            })
            .await?;
        to_text(&relations)
    }

    /// A table's or view's columns (name, type, nullable, default, primary
    /// key), indexes and foreign keys, and a view's definition.
    #[tool(annotations(title = "Describe table", read_only_hint = true))]
    async fn describe_table(
        &self,
        Parameters(params): Parameters<DescribeParams>,
    ) -> Result<String, String> {
        let table = params.table;
        let described = self
            .run(&params.connection, move |connection| {
                let relation = find_relation(connection, &table)?;
                let structure = connection.structure(&relation)?;
                let mut value = structure_json(&relation, &structure);
                if relation.kind != RelationKind::Table
                    && let Ok(definition) = connection.definition(&relation)
                {
                    value["definition"] = definition.into();
                }
                Ok(value)
            })
            .await?;
        to_text(&described)
    }

    /// Runs a statement that only reads, such as SELECT, SHOW or EXPLAIN, and
    /// returns its columns and rows. Statements that write are refused.
    /// Rows are capped; aggregate or add LIMIT rather than fetching a whole
    /// table.
    #[tool(annotations(title = "Query", read_only_hint = true, open_world_hint = false))]
    async fn query(&self, Parameters(params): Parameters<QueryParams>) -> Result<String, String> {
        let limits = Limits {
            max_rows: params.max_rows.unwrap_or(100).clamp(1, self.max_rows),
            max_bytes: 4 * 1024 * 1024,
            cell_bytes: CELL_BYTES,
        };
        let sql = params.sql;
        let execute_hint = if self.allow_writes {
            "use the execute tool"
        } else {
            "the server was started without --allow-writes"
        };
        let result = self
            .run(&params.connection, move |connection| {
                if connection.writes(&sql).unwrap_or(true) {
                    anyhow::bail!("this statement writes, and query only reads; {execute_hint}");
                }
                connection.execute_with(&sql, limits)
            })
            .await?;
        to_text(&result_json(&result))
    }

    /// Runs a statement that changes data or schema: INSERT, UPDATE, DELETE,
    /// CREATE, ALTER, DROP and the like. Refused on connections marked
    /// read-only or that ask before writing, such as production ones.
    #[tool(annotations(
        title = "Execute",
        read_only_hint = false,
        destructive_hint = true,
        open_world_hint = false
    ))]
    async fn execute(
        &self,
        Parameters(params): Parameters<ExecuteParams>,
    ) -> Result<String, String> {
        let saved = self.scope.find(&params.connection)?;
        match saved.safety() {
            Safety::Off => {}
            Safety::ReadOnly => {
                return Err(format!("{} is read-only in Shōkai", saved.name));
            }
            _ => {
                return Err(format!(
                    "{} asks before anything that writes, so it can't be written to from here; \
                     run this in the app",
                    saved.name
                ));
            }
        }
        let limits = Limits {
            max_rows: 100,
            max_bytes: 4 * 1024 * 1024,
            cell_bytes: CELL_BYTES,
        };
        let sql = params.sql;
        let result = self
            .run(&params.connection, move |connection| {
                connection.execute_with(&sql, limits)
            })
            .await?;
        to_text(&result_json(&result))
    }

    /// The projects: named sets of saved connections that open together in
    /// the app, with the connections in each that are offered here.
    #[tool(annotations(title = "List projects", read_only_hint = true))]
    async fn list_projects(&self) -> Result<String, String> {
        let offered: Vec<String> = self.scope.connections().into_iter().map(|c| c.id).collect();
        let store = Store::load_default();
        let projects: Vec<Value> = store
            .projects()
            .into_iter()
            .map(|project| {
                let members: Vec<Value> = store
                    .project_connections(project)
                    .into_iter()
                    .filter(|c| offered.contains(&c.id))
                    .map(|c| json!({"name": c.name, "id": c.id}))
                    .collect();
                json!({"name": project.name, "id": project.id, "connections": members})
            })
            .filter(|p| p["connections"].as_array().is_some_and(|c| !c.is_empty()))
            .collect();
        to_text(&projects)
    }

    /// Notebooks: saved SQL cells per connection, each keeping its last
    /// runs and their rows, as the app shows them. For all connections
    /// offered, or one connection, or a project's.
    #[tool(annotations(title = "List notebooks", read_only_hint = true))]
    async fn list_notebooks(
        &self,
        Parameters(params): Parameters<ListNotebooksParams>,
    ) -> Result<String, String> {
        let mut connections = self.scope.connections();
        if let Some(name) = &params.connection {
            let saved = self.scope.find(name)?;
            connections.retain(|c| c.id == saved.id);
        }
        if let Some(name) = &params.project {
            let store = Store::load_default();
            let project = store.find_project(name).map_err(|e| e.to_string())?;
            connections.retain(|c| project.connections.contains(&c.id));
        }
        let mut list = Vec::new();
        for connection in connections {
            for info in notebooks::list(&connection.id) {
                let Ok(file) = notebooks::load(&connection.id, &info.id) else {
                    continue;
                };
                let last = file
                    .cells
                    .iter()
                    .filter_map(|cell| cell.runs.last().map(|run| run.at))
                    .max();
                list.push(json!({
                    "connection": connection.name,
                    "notebook": info.name,
                    "id": info.id,
                    "cells": file.cells.len(),
                    "last_run": last.map(iso_time),
                }));
            }
        }
        to_text(&list)
    }

    /// A notebook's cells, numbered from 1: each one's SQL, how many runs it
    /// keeps, and its latest run with up to 20 of its rows.
    #[tool(annotations(title = "Read notebook", read_only_hint = true))]
    async fn read_notebook(
        &self,
        Parameters(params): Parameters<NotebookParams>,
    ) -> Result<String, String> {
        let (_, id, file) = self.notebook(&params.connection, &params.notebook)?;
        let cells: Vec<Value> = file
            .cells
            .iter()
            .enumerate()
            .map(|(ix, cell)| {
                json!({
                    "cell": ix + 1,
                    "sql": cell.sql,
                    "runs": cell.runs.len(),
                    "latest": cell.runs.last().map(|run| run_json(run, cell.runs.len(), 20)),
                })
            })
            .collect();
        to_text(&json!({"notebook": file.name, "id": id, "cells": cells}))
    }

    /// A cell's past runs, oldest first: when each ran, the SQL it ran, how
    /// long it took, its row count or error. Up to 20 are kept.
    #[tool(annotations(title = "Cell history", read_only_hint = true))]
    async fn notebook_history(
        &self,
        Parameters(params): Parameters<CellParams>,
    ) -> Result<String, String> {
        let (_, _, file) = self.notebook(&params.connection, &params.notebook)?;
        let cell = cell(&file, params.cell)?;
        let runs: Vec<Value> = cell
            .runs
            .iter()
            .enumerate()
            .map(|(ix, run)| {
                let mut value = run_json(run, ix + 1, 0);
                value["run"] = (ix + 1).into();
                value
            })
            .collect();
        to_text(&json!({"cell": params.cell, "sql": cell.sql, "runs": runs}))
    }

    /// One run of a cell with the rows it kept (up to 200), the latest when
    /// no run is given.
    #[tool(annotations(title = "Get run", read_only_hint = true))]
    async fn get_run(&self, Parameters(params): Parameters<RunParams>) -> Result<String, String> {
        let (_, _, file) = self.notebook(&params.connection, &params.notebook)?;
        let cell = cell(&file, params.cell)?;
        let number = params.run.unwrap_or(cell.runs.len());
        let run = run_at(cell, number)?;
        let mut value = run_json(run, number, notebooks::MAX_ROWS);
        value["run"] = number.into();
        to_text(&value)
    }

    /// What changed between two runs of a cell: rows added and removed,
    /// compared as whole rows, and how many stayed. By default the latest
    /// run against the one before it.
    #[tool(annotations(title = "Diff runs", read_only_hint = true))]
    async fn diff_runs(
        &self,
        Parameters(params): Parameters<DiffParams>,
    ) -> Result<String, String> {
        let (_, _, file) = self.notebook(&params.connection, &params.notebook)?;
        let cell = cell(&file, params.cell)?;
        let to = params.to.unwrap_or(cell.runs.len());
        let from = params.from.unwrap_or(to.saturating_sub(1));
        let (old, new) = (run_at(cell, from)?, run_at(cell, to)?);
        to_text(&diff_json(old, new, from, to))
    }

    /// Creates a notebook on a connection, with these cells. It shows up in
    /// the app's notebooks for the connection.
    #[tool(annotations(
        title = "Create notebook",
        read_only_hint = false,
        destructive_hint = false
    ))]
    async fn create_notebook(
        &self,
        Parameters(params): Parameters<CreateNotebookParams>,
    ) -> Result<String, String> {
        let saved = self.scope.find(&params.connection)?;
        let name = params.name.trim().to_string();
        if name.is_empty() {
            return Err("give the notebook a name".into());
        }
        let id = notebooks::new_id();
        let file = NotebookFile {
            name: name.clone(),
            cells: params
                .cells
                .into_iter()
                .map(|sql| SavedCell {
                    sql,
                    runs: Vec::new(),
                })
                .collect(),
        };
        notebooks::save(&saved.id, &id, &file).map_err(|e| format!("{e:#}"))?;
        to_text(&json!({"notebook": name, "id": id, "cells": file.cells.len()}))
    }

    /// Adds a cell to a notebook, at the end or before the cell number
    /// given. A notebook open in the app shows it within a second.
    #[tool(annotations(title = "Add cell", read_only_hint = false, destructive_hint = false))]
    async fn add_cell(
        &self,
        Parameters(params): Parameters<AddCellParams>,
    ) -> Result<String, String> {
        let (saved, id, mut file) = self.notebook(&params.connection, &params.notebook)?;
        let at = params.position.map_or(file.cells.len(), |p| {
            p.saturating_sub(1).min(file.cells.len())
        });
        file.cells.insert(
            at,
            SavedCell {
                sql: params.sql,
                runs: Vec::new(),
            },
        );
        notebooks::save(&saved.id, &id, &file).map_err(|e| format!("{e:#}"))?;
        to_text(&json!({"cell": at + 1, "cells": file.cells.len()}))
    }

    /// Replaces a cell's SQL. Its past runs stay, so the next run can be
    /// compared with them.
    #[tool(annotations(
        title = "Update cell",
        read_only_hint = false,
        destructive_hint = false
    ))]
    async fn update_cell(
        &self,
        Parameters(params): Parameters<UpdateCellParams>,
    ) -> Result<String, String> {
        let (saved, id, mut file) = self.notebook(&params.connection, &params.notebook)?;
        let Some(cell) = params
            .cell
            .checked_sub(1)
            .and_then(|ix| file.cells.get_mut(ix))
        else {
            return Err(format!("the notebook has no cell {}", params.cell));
        };
        cell.sql = params.sql;
        notebooks::save(&saved.id, &id, &file).map_err(|e| format!("{e:#}"))?;
        to_text(&json!({"cell": params.cell, "updated": true}))
    }

    /// Runs a cell's SQL, keeps the run in the notebook as the app does, and
    /// returns its rows and what changed since the cell's previous run.
    /// Statements that write are refused unless the server allows writes
    /// and the connection's safety is off.
    #[tool(annotations(
        title = "Run cell",
        read_only_hint = false,
        destructive_hint = false,
        open_world_hint = false
    ))]
    async fn run_cell(&self, Parameters(params): Parameters<CellParams>) -> Result<String, String> {
        let (saved, id, file) = self.notebook(&params.connection, &params.notebook)?;
        let ix = params
            .cell
            .checked_sub(1)
            .filter(|&ix| ix < file.cells.len());
        let Some(ix) = ix else {
            return Err(format!("the notebook has no cell {}", params.cell));
        };
        let sql = file.cells[ix].sql.clone();
        if sql.trim().is_empty() {
            return Err(format!("cell {} is empty", params.cell));
        }
        let may_write = self.allow_writes && saved.safety() == Safety::Off;
        let limits = Limits {
            max_rows: 10_000,
            max_bytes: 64 * 1024 * 1024,
            cell_bytes: CELL_BYTES,
        };
        let query = sql.clone();
        let outcome = self
            .run(&params.connection, move |connection| {
                if !may_write && connection.writes(&query).unwrap_or(true) {
                    anyhow::bail!(
                        "this cell writes, and writes aren't allowed here; run it in the app"
                    );
                }
                connection.execute_with(&query, limits)
            })
            .await;
        // A refused or failed run is kept too, as the app keeps it, and goes
        // in the connection's query history.
        let outcome = outcome.map_err(anyhow::Error::msg);
        let entry = match &outcome {
            Ok(result) => history::Entry::new(
                &sql,
                result.elapsed.as_millis() as u64,
                Some(result.affected.unwrap_or(result.rows.len() as u64)),
                None,
            ),
            Err(error) => history::Entry::new(&sql, 0, None, Some(format!("{error:#}"))),
        };
        history::append(&saved.id, &entry);
        let run = Run::new(sql, &outcome);
        // Read again: the app may have saved the notebook meanwhile.
        let mut file = notebooks::load(&saved.id, &id).map_err(|e| format!("{e:#}"))?;
        let Some(cell) = file.cells.get_mut(ix) else {
            return Err("the cell is gone; the notebook changed meanwhile".into());
        };
        cell.push_run(run);
        let runs = cell.runs.len();
        let latest = cell.runs[runs - 1].clone();
        let mut value = run_json(&latest, runs, 100);
        if runs > 1 {
            let previous = &cell.runs[runs - 2];
            let diff = diff_json(previous, &latest, runs - 1, runs);
            value["changes_since_previous_run"] = json!({
                "added": diff["added_count"],
                "removed": diff["removed_count"],
                "unchanged": diff["unchanged"],
            });
        }
        notebooks::save(&saved.id, &id, &file).map_err(|e| format!("{e:#}"))?;
        if let Err(error) = outcome {
            return Err(format!("{error:#}"));
        }
        to_text(&value)
    }

    /// Statements run on a connection in the app and its notebooks, newest
    /// first, with when, how long, and the row count or error.
    #[tool(annotations(title = "Query history", read_only_hint = true))]
    async fn query_history(
        &self,
        Parameters(params): Parameters<HistoryParams>,
    ) -> Result<String, String> {
        let saved = self.scope.find(&params.connection)?;
        let search = params.search.map(|s| s.to_lowercase());
        let limit = params.limit.unwrap_or(20).clamp(1, 500);
        let entries: Vec<Value> = history::load(&saved.id)
            .into_iter()
            .rev()
            .filter(|e| {
                search
                    .as_ref()
                    .is_none_or(|s| e.sql.to_lowercase().contains(s))
            })
            .take(limit)
            .map(|e| {
                json!({
                    "sql": e.sql,
                    "at": iso_time(e.at),
                    "elapsed_ms": e.elapsed_ms,
                    "rows": e.rows,
                    "error": e.error,
                })
            })
            .collect();
        to_text(&entries)
    }
}

impl Server {
    /// Runs `work` on a connection, opening it first if it isn't open, on a
    /// blocking thread. A statement that outlasts the timeout is cancelled;
    /// a connection that fails is closed, so the next call opens a new one.
    async fn run<T: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce(&mut dyn Connection) -> Result<T> + Send + 'static,
    ) -> Result<T, String> {
        let saved = self.scope.find(name)?;
        let id = saved.id.clone();
        let open = self.open.clone();
        let read_only = !self.allow_writes;
        let canceller: Arc<Mutex<Option<Arc<dyn Canceller>>>> = Arc::default();
        let slot = canceller.clone();
        let task = tokio::task::spawn_blocking(move || -> Result<T> {
            let connection = {
                let mut open = lock(&open);
                let stale = open
                    .get(&saved.id)
                    .is_none_or(|o| !same_settings(&o.saved, &saved));
                if stale {
                    open.remove(&saved.id);
                    let mut params = saved.params();
                    params.read_only |= read_only;
                    tracing::info!(id = saved.id, "mcp: connecting");
                    let connection = crate::cli::connect(Some(&saved), params)?;
                    let canceller = connection.canceller();
                    open.insert(
                        saved.id.clone(),
                        Open {
                            saved: saved.clone(),
                            connection: Arc::new(Mutex::new(connection)),
                            canceller,
                        },
                    );
                }
                let entry = &open[&saved.id];
                *lock(&slot) = entry.canceller.clone();
                entry.connection.clone()
            };
            let mut connection = lock(&connection);
            work(connection.as_mut())
        });
        let outcome = match tokio::time::timeout(self.timeout, task).await {
            Ok(Ok(result)) => result,
            Ok(Err(join)) => Err(anyhow::anyhow!("the query stopped unexpectedly: {join}")),
            Err(_) => {
                // Cancelling blocks on the driver's own runtime, which
                // can't be entered from this one's thread.
                if let Some(canceller) = lock(&canceller).clone() {
                    tokio::task::spawn_blocking(move || canceller.cancel().ok());
                }
                Err(anyhow::anyhow!(
                    "cancelled after {} seconds; narrow the query or add a LIMIT",
                    self.timeout.as_secs()
                ))
            }
        };
        outcome.map_err(|error| {
            close(&self.open, &id);
            format!("{error:#}")
        })
    }
}

/// Closes a connection on a blocking thread: some drivers run a runtime of
/// their own, which can't be dropped on this one's thread.
fn close(open: &Mutex<HashMap<String, Open>>, id: &str) {
    if let Some(open) = lock(open).remove(id) {
        tokio::task::spawn_blocking(move || drop(open));
    }
}

impl Server {
    /// A notebook of a connection on offer: the connection, the notebook's
    /// id and what is in it.
    fn notebook(
        &self,
        connection: &str,
        notebook: &str,
    ) -> Result<(SavedConnection, String, NotebookFile), String> {
        let saved = self.scope.find(connection)?;
        let info = notebooks::find(&saved.id, notebook).map_err(|e| e.to_string())?;
        let file = notebooks::load(&saved.id, &info.id).map_err(|e| format!("{e:#}"))?;
        Ok((saved, info.id, file))
    }
}

fn cell(file: &NotebookFile, number: usize) -> Result<&SavedCell, String> {
    number
        .checked_sub(1)
        .and_then(|ix| file.cells.get(ix))
        .ok_or_else(|| {
            format!(
                "the notebook has no cell {number}; it has {}",
                file.cells.len()
            )
        })
}

fn run_at(cell: &SavedCell, number: usize) -> Result<&Run, String> {
    number
        .checked_sub(1)
        .and_then(|ix| cell.runs.get(ix))
        .map(|run| run.as_ref())
        .ok_or_else(|| format!("the cell has no run {number}; it keeps {}", cell.runs.len()))
}

/// A run for the assistant, with up to `rows` of its rows.
fn run_json(run: &Run, number: usize, rows: usize) -> Value {
    let mut value = json!({
        "run": number,
        "at": iso_time(run.at),
        "elapsed_ms": run.elapsed_us / 1000,
    });
    if run.sql.trim() != "" {
        value["sql"] = run.sql.clone().into();
    }
    if let Some(error) = &run.error {
        value["error"] = error.clone().into();
        return value;
    }
    if let Some(affected) = run.affected {
        value["affected"] = affected.into();
    }
    if !run.columns.is_empty() {
        value["row_count"] = run.total_rows.into();
        if rows > 0 {
            value["columns"] = json!(run.columns);
            value["rows"] = json!(run.rows.iter().take(rows).collect::<Vec<_>>());
            if run.total_rows > rows.min(run.rows.len()) {
                value["rows_shown"] = rows.min(run.rows.len()).into();
            }
        }
    }
    value
}

/// Rows added and removed from one run to another.
fn diff_json(old: &Run, new: &Run, from: usize, to: usize) -> Value {
    let diff = notebooks::diff(old, new);
    let mut value = json!({
        "from_run": from,
        "to_run": to,
        "columns": new.columns,
        "added_count": diff.added.len(),
        "removed_count": diff.removed.len(),
        "unchanged": diff.unchanged,
        "added": diff.added.iter().take(100).collect::<Vec<_>>(),
        "removed": diff.removed.iter().take(100).collect::<Vec<_>>(),
    });
    if diff.columns_changed {
        value["columns_changed"] = true.into();
        value["old_columns"] = json!(old.columns);
    }
    if old.rows.len() < old.total_rows || new.rows.len() < new.total_rows {
        value["note"] = format!(
            "Only the first {} rows of each run are kept, so the diff covers those.",
            notebooks::MAX_ROWS
        )
        .into();
    }
    value
}

/// Seconds since the Unix epoch as an ISO 8601 time in UTC.
fn iso_time(at: u64) -> String {
    let days = (at / 86_400) as i64;
    let secs = at % 86_400;
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Whether two versions of a saved connection connect the same way.
fn same_settings(a: &SavedConnection, b: &SavedConnection) -> bool {
    a.params() == b.params() && a.save_password == b.save_password
}

fn to_text<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

/// Rows as arrays under their columns: compact, for the assistant's
/// context. Values cut at `CELL_BYTES` end in `…`.
fn result_json(result: &crate::db::QueryResult) -> Value {
    let rows: Vec<Vec<Value>> = result
        .rows
        .iter()
        .map(|row| {
            (0..row.len())
                .map(|col| match row.get(col) {
                    None => Value::Null,
                    Some(value) if row.is_cut(col) => format!("{value}…").into(),
                    Some(value) => value.into(),
                })
                .collect()
        })
        .collect();
    let mut value = json!({
        "columns": result.columns,
        "rows": rows,
        "row_count": result.rows.len(),
        "elapsed_ms": result.elapsed.as_millis() as u64,
    });
    if result.truncated {
        value["truncated"] = true.into();
        value["note"] = "More rows than max_rows; these are the first. Aggregate, filter or page with LIMIT/OFFSET."
            .into();
    }
    if let Some(affected) = result.affected {
        value["affected"] = affected.into();
    }
    value
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let mut info = Implementation::new("shokai", env!("CARGO_PKG_VERSION"));
        info.title = Some("Shōkai".into());
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(info)
            .with_instructions(INSTRUCTIONS)
    }
}
