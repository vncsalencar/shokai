//! A notebook for a connection: SQL in cells, each keeping the results of
//! its runs, the way Jupyter does. Cells and their runs are saved per
//! connection, so a scratchpad survives a restart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent, PanelInfo, PanelState};
use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::modal::{self, Modal};
use super::results::{ResultsDelegate, cell_text, column_widths, follow_table_font};
use super::value_panel::{self, ValuePanel, ValuePanelEvent};
use super::zoom::{self, Zoom};
use super::{
    EditCellInPanel, RunCell, RunCellAndInsert, RunCellAndNext, Source, ToggleValuePanel,
    error_banner, format_elapsed, note_active, shortcut, source_dot, tab_icon,
};
use crate::db::{QueryResult, Row};
use crate::notebooks::{MAX_ROWS, MAX_RUNS, NotebookFile as File, Run, SavedCell, diff, now};
pub use crate::notebooks::{NotebookInfo, folder, list, new_id};
use crate::session::{Session, SharedConnection};
use crate::settings::{Settings, ui_px};

/// Rows of a result shown before the grid scrolls, and when a cell is
/// expanded. Space on screen is the scarce thing in a notebook.
const VISIBLE_ROWS: usize = 8;
const EXPANDED_ROWS: usize = 30;
/// Diff and history rows shown until "show all" is asked for.
const PREVIEW_ROWS: usize = 5;
/// Lines the editor grows to before it scrolls.
const MAX_EDITOR_LINES: usize = 16;

pub enum NotebookEvent {
    /// Open the SQL in a query tab of its own, for a result that needs room.
    OpenQuery(String),
    /// The notebook was renamed, so its tab should redraw.
    Renamed,
    /// The user asked for the notebook and its file to go.
    Delete,
}

impl EventEmitter<NotebookEvent> for Notebook {}
impl EventEmitter<PanelEvent> for Notebook {}

struct Cell {
    id: usize,
    editor: Entity<EditorState>,
    modal: Entity<Modal>,
    results: Entity<TableState<ResultsDelegate>>,
    /// Oldest first. Shared, so a save takes them without copying rows.
    runs: Vec<Arc<Run>>,
    running: bool,
    show_result: bool,
    /// Taller result grid.
    expanded: bool,
    show_history: bool,
    show_all_history: bool,
    show_diff: bool,
    show_all_diff: bool,
    _subscriptions: Vec<Subscription>,
}

/// `just now`, `5 min ago`, `3 h ago`, `2 d ago`.
fn ago(at: u64) -> String {
    let seconds = now().saturating_sub(at);
    match seconds {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86399 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
}

pub struct Notebook {
    pub id: String,
    pub name: String,
    /// The connection the cells run on; its notebooks folder holds the file.
    pub source: Source,
    connection: SharedConnection,
    path: Option<PathBuf>,
    /// The folder the file is in, kept for deletion after `path` is cleared.
    saved_dir: Option<PathBuf>,
    cells: Vec<Cell>,
    next_id: usize,
    /// The cell whose editor was focused last; shortcuts act on it.
    focused: Option<usize>,
    /// Bumped on every change; a pending save only writes if it still holds.
    save_generation: u64,
    /// When the file was last written by this window, and when it was last
    /// seen changed, so a change made elsewhere (the MCP server) is loaded.
    own_write: Arc<Mutex<Option<SystemTime>>>,
    seen: Option<SystemTime>,
    focus_handle: FocusHandle,
    /// One value panel for the notebook, beside all its cells.
    value_panel: Entity<ValuePanel>,
    /// The panel opened to read a value while it was closed, to close again
    /// after.
    panel_for_edit: bool,
    /// The cell whose result the panel follows: the one last selected in.
    panel_source: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl Notebook {
    /// Opens the notebook `id` of the connection, reading it from disk if it
    /// is there, or starts it with `name` when it is new.
    pub fn new(
        session: &Session,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = folder(&session.id).map(|dir| dir.join(format!("{id}.json")));
        let saved = path
            .as_ref()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| {
                serde_json::from_str::<File>(&text)
                    .inspect_err(|error| tracing::warn!(%error, "notebook unreadable"))
                    .ok()
            })
            .unwrap_or_default();
        let name = if saved.name.is_empty() {
            name
        } else {
            saved.name
        };

        let value_panel = cx.new(|cx| ValuePanel::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&value_panel, window, Self::on_panel_event),
            // Opening the panel in one tab opens it in all of them.
            cx.observe_global_in::<Settings>(window, |this, window, cx| {
                this.sync_panel(window, cx)
            }),
        ];
        let mut notebook = Self {
            id,
            name,
            source: Source::of(session),
            connection: session.open_connection(),
            saved_dir: folder(&session.id),
            path,
            cells: Vec::new(),
            next_id: 1,
            focused: None,
            save_generation: 0,
            own_write: Arc::default(),
            seen: None,
            focus_handle: cx.focus_handle(),
            value_panel,
            panel_for_edit: false,
            panel_source: None,
            _subscriptions: subscriptions,
        };
        notebook.fill(saved.cells, window, cx);
        notebook.focused = notebook.cells.first().map(|cell| cell.id);
        // A new notebook exists on disk from the start, so it is listed.
        notebook.save(cx);
        notebook.watch_file(window, cx);
        notebook
    }

    /// Puts saved cells in, each showing its last run.
    fn fill(&mut self, cells: Vec<SavedCell>, window: &mut Window, cx: &mut Context<Self>) {
        for cell in cells {
            let id = self.insert_cell(None, &cell.sql, window, cx);
            let cell_ref = self.cell_mut(id).expect("just inserted");
            cell_ref.runs = cell.runs;
            if let Some(run) = cell_ref.runs.last().cloned() {
                cell_ref.show_result = run.error.is_some() || !run.columns.is_empty();
                self.show_run(id, &run, cx);
            }
        }
        if self.cells.is_empty() {
            self.insert_cell(None, "", window, cx);
        }
    }

    /// Loads what the MCP server, or anything else, writes to the file
    /// while it is open: a stat a second. Edits waiting to be saved here,
    /// or a cell still running, keep what is on screen; their save wins.
    fn watch_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update_in(cx, |this, window, cx| {
                    let Some(path) = this.path.clone() else {
                        return;
                    };
                    let modified = fs::metadata(&path).and_then(|m| m.modified()).ok();
                    if modified.is_none() || modified == this.seen {
                        return;
                    }
                    let own = *this.own_write.lock().unwrap_or_else(|p| p.into_inner());
                    let busy = this.cells.iter().any(|cell| cell.running);
                    if modified == own {
                        this.seen = modified;
                        return;
                    }
                    if busy {
                        return;
                    }
                    this.seen = modified;
                    this.reload(&path, window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Replaces the cells with the file's, keeping the focused cell's place.
    fn reload(&mut self, path: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<File>(&text).ok())
        else {
            return;
        };
        tracing::debug!(notebook = self.id, "reloading a notebook changed elsewhere");
        let focused_at = self
            .focused
            .and_then(|id| self.cells.iter().position(|cell| cell.id == id));
        self.cells.clear();
        // The cells come back under new ids, so the panel has none to follow.
        self.forget_panel_source(cx);
        self.fill(saved.cells, window, cx);
        self.focused = focused_at
            .and_then(|ix| self.cells.get(ix))
            .or(self.cells.first())
            .map(|cell| cell.id);
        if !saved.name.is_empty() && saved.name != self.name {
            self.name = saved.name;
            cx.emit(NotebookEvent::Renamed);
        }
        cx.notify();
    }

    pub fn rename(&mut self, name: String, cx: &mut Context<Self>) {
        let name = name.trim().to_string();
        if name.is_empty() || name == self.name {
            return;
        }
        self.name = name;
        self.save(cx);
        cx.emit(NotebookEvent::Renamed);
        cx.notify();
    }

    fn prompt_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        super::prompt_name(
            "Rename the notebook",
            &self.name,
            window,
            cx,
            move |name, _, cx| {
                this.update(cx, |notebook, cx| notebook.rename(name, cx))
                    .ok();
            },
        );
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let name = self.name.clone();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let this = this.clone();
            dialog
                .title(format!("Delete “{name}”?"))
                .description("The notebook, its cells and every saved run will be gone.")
                .ok_text("Delete")
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    this.update(cx, |_, cx| cx.emit(NotebookEvent::Delete)).ok();
                    true
                })
        });
    }

    /// Removes the file. The workspace takes the panel out of the dock.
    pub fn delete_file(&mut self) {
        self.path = None;
        if let Some(path) = folder_path(self)
            && let Err(error) = fs::remove_file(&path)
        {
            tracing::warn!(%error, "couldn't delete the notebook file");
        }
    }

    fn cell(&self, id: usize) -> Option<&Cell> {
        self.cells.iter().find(|cell| cell.id == id)
    }

    fn cell_mut(&mut self, id: usize) -> Option<&mut Cell> {
        self.cells.iter_mut().find(|cell| cell.id == id)
    }

    fn position(&self, id: usize) -> Option<usize> {
        self.cells.iter().position(|cell| cell.id == id)
    }

    /// Adds a cell after `after`, or at the end, and returns its id.
    fn insert_cell(
        &mut self,
        after: Option<usize>,
        sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(false)
                .folding(false)
                .placeholder(format!(
                    "{}   (⇧↵ runs and moves on)",
                    self.source.kind.example_query()
                ))
                .default_value(sql.to_string())
        });
        let (provider, _) = super::complete::SqlCompletions::new(&self.source.id);
        editor.update(cx, |editor, _| {
            editor.lsp_mut().completion_provider = Some(provider)
        });
        let modal = cx.new(|cx| Modal::new(editor.clone(), window, cx));
        let results = cx.new(|cx| {
            follow_table_font(cx);
            TableState::new(ResultsDelegate::new(), window, cx)
                // On by default; it draws an empty gutter before the first column.
                .row_header(false)
                .cell_selectable(true)
        });
        let subscriptions = vec![
            cx.subscribe_in(&editor, window, move |this, _, event, _, cx| match event {
                InputEvent::Change => this.schedule_save(cx),
                InputEvent::Focus => {
                    this.focused = Some(id);
                    cx.notify();
                }
                _ => {}
            }),
            cx.observe_in(&results, window, move |this, _, window, cx| {
                if this.panel_source == Some(id) {
                    this.sync_panel(window, cx);
                }
                cx.notify()
            }),
            // The value panel follows whichever result was selected in last.
            cx.subscribe_in(
                &results,
                window,
                move |this, _, event, window, cx| match event {
                    TableEvent::SelectCell(..) => {
                        this.panel_source = Some(id);
                        this.sync_panel(window, cx);
                    }
                    TableEvent::DoubleClickedCell(row, col) => {
                        this.panel_source = Some(id);
                        this.inspect(*row, *col, window, cx);
                    }
                    _ => {}
                },
            ),
        ];
        let cell = Cell {
            id,
            editor,
            modal,
            results,
            runs: Vec::new(),
            running: false,
            show_result: true,
            expanded: false,
            show_history: false,
            show_all_history: false,
            show_diff: false,
            show_all_diff: false,
            _subscriptions: subscriptions,
        };
        let at = after
            .and_then(|after| self.position(after))
            .map_or(self.cells.len(), |ix| ix + 1);
        self.cells.insert(at, cell);
        cx.notify();
        id
    }

    fn add_cell_after(
        &mut self,
        after: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.insert_cell(after, "", window, cx);
        self.focus_cell(id, window, cx);
        self.schedule_save(cx);
    }

    fn remove_cell(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.position(id) else {
            return;
        };
        self.cells.remove(ix);
        if self.panel_source == Some(id) {
            self.forget_panel_source(cx);
        }
        if self.cells.is_empty() {
            self.insert_cell(None, "", window, cx);
        }
        let next = self.cells.get(ix.min(self.cells.len() - 1)).map(|c| c.id);
        if let Some(next) = next {
            self.focus_cell(next, window, cx);
        }
        self.schedule_save(cx);
    }

    fn focus_cell(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.focused = Some(id);
        if let Some(cell) = self.cell(id) {
            cell.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.notify();
    }

    /// Focuses whichever cell was focused last, for the tab.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.focused.or_else(|| self.cells.first().map(|c| c.id)) {
            self.focus_cell(id, window, cx);
        }
    }

    pub fn is_busy(&self) -> bool {
        self.cells.iter().any(|cell| cell.running)
    }

    pub fn run_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.focused {
            self.run(id, window, cx);
        }
    }

    fn run_cell(&mut self, _: &RunCell, window: &mut Window, cx: &mut Context<Self>) {
        self.run_focused(window, cx);
    }

    /// Runs the focused cell and starts a new one right below it:
    /// Option+Enter, as in Jupyter.
    fn run_focused_and_insert(
        &mut self,
        _: &RunCellAndInsert,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.focused else {
            return;
        };
        self.run(id, window, cx);
        self.add_cell_after(Some(id), window, cx);
    }

    /// Runs the focused cell and moves to the next one, adding one at the
    /// end: Shift+Enter, as in Jupyter.
    fn run_focused_and_next(
        &mut self,
        _: &RunCellAndNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.focused else {
            return;
        };
        self.run(id, window, cx);
        let Some(ix) = self.position(id) else {
            return;
        };
        match self.cells.get(ix + 1).map(|c| c.id) {
            Some(next) => self.focus_cell(next, window, cx),
            None => self.add_cell_after(Some(id), window, cx),
        }
    }

    fn run(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.cell(id) else {
            return;
        };
        if cell.running {
            return;
        }
        let sql = cell.editor.read(cx).value().to_string();
        if sql.trim().is_empty() {
            return;
        }
        let this = cx.weak_entity();
        let refuse = this.clone();
        let query = sql.clone();
        let refused = sql.clone();
        super::safety::guard(
            &self.source,
            &self.connection,
            sql,
            window,
            cx,
            move |_, cx| {
                this.update(cx, |this, cx| this.execute(id, query, cx)).ok();
            },
            move |reason, _, cx| {
                refuse
                    .update(cx, |this, cx| {
                        this.finish_run(id, refused, Err(anyhow::anyhow!(reason)), cx)
                    })
                    .ok();
            },
        );
    }

    /// Runs a cell that the connection's safety setting has let through.
    fn execute(&mut self, id: usize, sql: String, cx: &mut Context<Self>) {
        let Some(cell) = self.cell_mut(id) else {
            return;
        };
        if cell.running {
            return;
        }
        cell.running = true;
        cell.show_result = true;
        tracing::debug!(cell = id, "run cell");
        cx.notify();

        let connection = self.connection.clone();
        let query = sql.clone();
        let limits = Settings::result_limits(cx);
        let task = connection.run(move |connection| connection.execute_with(&query, limits));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            this.update(cx, |this, cx| this.finish_run(id, sql, outcome, cx))
        })
        .detach();
    }

    fn finish_run(
        &mut self,
        id: usize,
        sql: String,
        outcome: anyhow::Result<QueryResult>,
        cx: &mut Context<Self>,
    ) {
        let entry = match &outcome {
            Ok(result) => super::history::Entry::new(
                &sql,
                result.elapsed.as_millis() as u64,
                Some(result.affected.unwrap_or(result.rows.len() as u64)),
                None,
            ),
            Err(error) => super::history::Entry::new(&sql, 0, None, Some(format!("{error:#}"))),
        };
        let source = self.source.id.clone();
        cx.background_executor()
            .spawn(async move { super::history::append(&source, &entry) })
            .detach();
        let Some(cell) = self.cell_mut(id) else {
            return;
        };
        cell.running = false;
        if let Err(error) = &outcome {
            tracing::warn!(%error, "notebook cell failed");
        }
        let run = Run::new(sql, &outcome);
        let result = outcome.ok();
        cell.runs.push(Arc::new(run));
        if cell.runs.len() > MAX_RUNS {
            cell.runs.remove(0);
        }
        let results = cell.results.clone();
        results.update(cx, |table, cx| {
            match result {
                Some(result) if !result.columns.is_empty() => {
                    table.delegate_mut().set_result(result, cx)
                }
                _ => table.delegate_mut().clear(),
            }
            table.refresh(cx);
        });
        self.schedule_save(cx);
        cx.notify();
    }

    /// Puts a run's rows in the cell's grid, for runs loaded from disk.
    fn show_run(&mut self, id: usize, run: &Run, cx: &mut Context<Self>) {
        let Some(cell) = self.cell(id) else {
            return;
        };
        let result = QueryResult {
            columns: run.columns.clone(),
            rows: run
                .rows
                .iter()
                .map(|row| row.iter().map(Option::as_deref).collect())
                .collect(),
            affected: run.affected,
            truncated: run.total_rows > run.rows.len(),
            elapsed: Duration::from_micros(run.elapsed_us),
        };
        cell.results.update(cx, |table, cx| {
            if result.columns.is_empty() {
                table.delegate_mut().clear();
            } else {
                table.delegate_mut().set_result(result, cx);
            }
            table.refresh(cx);
        });
    }

    fn cancel(&mut self, id: usize, cx: &mut Context<Self>) {
        if !self.cell(id).is_some_and(|cell| cell.running) {
            return;
        }
        let connection = self.connection.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(error) = connection.cancel() {
                    tracing::warn!(%error, "cancel failed");
                }
            })
            .detach();
    }

    /// Puts an earlier run's SQL back in the editor.
    fn load_run(&mut self, id: usize, run_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self
            .cell(id)
            .and_then(|cell| cell.runs.get(run_ix))
            .map(|run| run.sql.clone())
        else {
            return;
        };
        if let Some(cell) = self.cell(id) {
            cell.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
        }
        self.focus_cell(id, window, cx);
    }

    fn rerun(&mut self, id: usize, run_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.load_run(id, run_ix, window, cx);
        self.run(id, window, cx);
    }

    fn toggle(&mut self, id: usize, what: fn(&mut Cell) -> &mut bool, cx: &mut Context<Self>) {
        if let Some(cell) = self.cell_mut(id) {
            let flag = what(cell);
            *flag = !*flag;
            cx.notify();
        }
    }

    /// Saves soon, unless another change comes first.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_generation += 1;
        let generation = self.save_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(600))
                .await;
            this.update(cx, |this, cx| {
                if this.save_generation == generation {
                    this.save(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Writes the file now; a pending delayed save becomes redundant.
    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save_generation += 1;
        self.save(cx);
    }

    fn save(&self, cx: &App) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let file = File {
            name: self.name.clone(),
            cells: self
                .cells
                .iter()
                .map(|cell| SavedCell {
                    sql: cell.editor.read(cx).value().to_string(),
                    runs: cell.runs.clone(),
                })
                .collect(),
        };
        let own_write = self.own_write.clone();
        // Turning past results into JSON is the costly part, so it happens
        // off the main thread along with the write.
        cx.background_executor()
            .spawn(async move {
                let json = match serde_json::to_string(&file) {
                    Ok(json) => json,
                    Err(error) => {
                        tracing::warn!(%error, "couldn't save the notebook");
                        return;
                    }
                };
                let result = path
                    .parent()
                    .map_or(Ok(()), fs::create_dir_all)
                    .and_then(|()| {
                        let temp = path.with_extension("json.tmp");
                        fs::write(&temp, json)?;
                        fs::rename(&temp, &path)
                    });
                // Its own write isn't a change to load back.
                *own_write.lock().unwrap_or_else(|p| p.into_inner()) =
                    fs::metadata(&path).and_then(|m| m.modified()).ok();
                if let Err(error) = result {
                    tracing::warn!(%error, "couldn't save the notebook");
                }
            })
            .detach();
    }
}

impl Focusable for Notebook {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.focused
            .and_then(|id| self.cell(id))
            .map(|cell| cell.editor.read(cx).focus_handle(cx))
            .unwrap_or_else(|| self.focus_handle.clone())
    }
}

impl BasePanel for Notebook {
    fn panel_name(&self) -> &'static str {
        "notebook"
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            note_active(cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new(self.panel_name());
        state.info = PanelInfo::panel(serde_json::json!({
            "id": self.id,
            "name": self.name,
            "connection": self.source.id,
        }));
        state
    }
}

impl Panel for Notebook {
    // No plain name: the tab bar shows a name when there is one, and the
    // title, with its icon, state and connection dot, only when there isn't.
    fn dropdown_menu(
        &mut self,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let rename = cx.weak_entity();
        let delete = cx.weak_entity();
        menu.item(
            PopupMenuItem::new("Rename…").on_click(move |_, window, cx| {
                rename
                    .update(cx, |this, cx| this.prompt_rename(window, cx))
                    .ok();
            }),
        )
        .item(
            PopupMenuItem::new("Delete notebook…").on_click(move |_, window, cx| {
                delete
                    .update(cx, |this, cx| this.confirm_delete(window, cx))
                    .ok();
            }),
        )
        .separator()
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1p5()
            .child(tab_icon(assets::IconName::NotebookPen, self.is_busy(), cx))
            .children(source_dot(&self.source, cx))
            .child(self.name.clone())
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

fn folder_path(notebook: &Notebook) -> Option<PathBuf> {
    // The path is cleared before deleting so a pending save can't recreate
    // the file; rebuild it from the id for the removal itself.
    let session_dir = notebook.saved_dir.clone()?;
    Some(session_dir.join(format!("{}.json", notebook.id)))
}

/// The value panel, beside every cell, showing the selection in whichever
/// cell's result was selected in last. Results only show: what a cell ran
/// may not be one table's rows, and earlier runs are history.
impl Notebook {
    fn panel_visible(&self, cx: &App) -> bool {
        self.panel_for_edit || Settings::global(cx).value_panel.open
    }

    fn panel_results(&self) -> Option<&Entity<TableState<ResultsDelegate>>> {
        self.cell(self.panel_source?).map(|cell| &cell.results)
    }

    /// The cell whose result the panel follows is gone.
    fn forget_panel_source(&mut self, cx: &mut Context<Self>) {
        self.panel_source = None;
        self.value_panel
            .update(cx, |panel, cx| panel.rows_moved(|_| None, cx));
    }

    /// Keeps the value panel on the selected cell, or its row in Row mode.
    fn sync_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.panel_visible(cx) {
            return;
        }
        let results = self.panel_results().map(|results| results.read(cx));
        let selected = results.and_then(|results| {
            let (row, col) = results.selected_cell()?;
            Some((results.delegate(), row, col))
        });
        if self.value_panel.read(cx).wants_row(cx) {
            let row = selected.and_then(|(results, row, col)| results.panel_row(row, col));
            self.value_panel
                .update(cx, |panel, cx| panel.show_row(row, cx));
        } else {
            let cell = selected.and_then(|(results, row, col)| results.panel_cell(row, col));
            self.value_panel
                .update(cx, |panel, cx| panel.show(cell, window, cx));
        }
    }

    fn toggle_value_panel(
        &mut self,
        _: &ToggleValuePanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = !self.panel_visible(cx);
        if !open && self.value_panel.read(cx).is_focused(window, cx) {
            self.focus_panel_source(window, cx);
        }
        self.panel_for_edit = false;
        Settings::update(cx, |settings| settings.value_panel.open = open);
        cx.notify();
    }

    /// A cell's own toggle: shows the panel on that cell's result, or with
    /// the panel already on it, hides it.
    fn toggle_panel_for(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_visible(cx) && self.panel_source == Some(id) {
            self.toggle_value_panel(&ToggleValuePanel, window, cx);
            return;
        }
        self.panel_source = Some(id);
        if self.panel_visible(cx) {
            self.sync_panel(window, cx);
        } else {
            Settings::update(cx, |settings| settings.value_panel.open = true);
        }
        cx.notify();
    }

    fn inspect_selected(
        &mut self,
        _: &EditCellInPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The result the keys went to is the one whose grid has focus.
        let Some(cell) = self.cells.iter().find(|cell| {
            cell.results
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
        }) else {
            return;
        };
        let id = cell.id;
        if let Some((row, col)) = cell.results.read(cx).selected_cell() {
            self.panel_source = Some(id);
            self.inspect(row, col, window, cx);
        }
    }

    /// Opens the value panel on a value of the panel's cell, with the cursor
    /// in it to select and search.
    fn inspect(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self
            .panel_results()
            .and_then(|results| results.read(cx).delegate().panel_cell(row, col))
        else {
            return;
        };
        if !self.panel_visible(cx) {
            self.panel_for_edit = true;
        }
        self.value_panel
            .update(cx, |panel, cx| panel.edit(cell, window, cx));
        cx.notify();
    }

    fn focus_panel_source(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(results) = self.panel_results() {
            let handle = results.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
    }

    fn on_panel_event(
        &mut self,
        _: &Entity<ValuePanel>,
        event: &ValuePanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ValuePanelEvent::Done => {
                self.panel_for_edit = false;
                self.focus_panel_source(window, cx);
            }
            ValuePanelEvent::Close => {
                self.panel_for_edit = false;
                Settings::update(cx, |settings| settings.value_panel.open = false);
                self.focus_panel_source(window, cx);
            }
            ValuePanelEvent::Select { row, col } => {
                if let Some(results) = self.panel_results().cloned() {
                    results.update(cx, |table, cx| table.set_selected_cell(*row, *col, cx));
                }
            }
            ValuePanelEvent::Open { row, col } => self.inspect(*row, *col, window, cx),
            ValuePanelEvent::Resync => self.sync_panel(window, cx),
            // Nothing in a result is editable, nor loaded only in part with
            // a way to load the rest.
            ValuePanelEvent::Apply(_) | ValuePanelEvent::LoadWhole { .. } => {}
        }
        cx.notify();
    }
}

impl Render for Notebook {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cells: Vec<AnyElement> = (0..self.cells.len())
            .map(|ix| self.render_cell(ix, cx).into_any_element())
            .collect();
        let scroll =
            v_flex()
                .id("notebook-cells")
                .size_full()
                .overflow_y_scroll()
                .p_4()
                .gap_4()
                .children(cells)
                .child(
                    h_flex().flex_shrink_0().justify_center().child(
                        Button::new("add-cell")
                            .ghost()
                            .small()
                            .icon(assets::IconName::Plus)
                            .label("Add cell")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_cell_after(None, window, cx)
                            })),
                    ),
                );
        let visible = self.panel_visible(cx);
        div()
            .id("notebook")
            .key_context("Notebook")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::run_cell))
            .on_action(cx.listener(Self::run_focused_and_next))
            .on_action(cx.listener(Self::run_focused_and_insert))
            .on_action(cx.listener(Self::toggle_value_panel))
            .on_action(cx.listener(Self::inspect_selected))
            .size_full()
            .child(value_panel::beside(
                scroll,
                &self.value_panel,
                visible,
                window,
                cx,
            ))
    }
}

impl Notebook {
    fn render_cell(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let appearance = Settings::appearance(cx);
        let cell = &self.cells[ix];
        let id = cell.id;
        let focused = self.focused == Some(id);
        let last = cell.runs.last();
        let can_diff = cell.runs.len() >= 2;

        // The editor grows with its text, within reason.
        let editor_state = cell.editor.read(cx);
        let lines = editor_state
            .value()
            .lines()
            .count()
            .clamp(2, MAX_EDITOR_LINES);
        let line_height = editor_state
            .line_height()
            .unwrap_or(appearance.editor_text_size() * appearance.editor_line_height());
        let editor_height = line_height * lines as f32 + px(16.);

        let status: Option<String> = if cell.running {
            Some("Running…".into())
        } else {
            last.map(|run| {
                let mut text = format!("{} · {}", run.summary(), ago(run.at));
                if run.error.is_none() {
                    text = format!(
                        "{} · {} · {}",
                        run.summary(),
                        format_elapsed(Duration::from_micros(run.elapsed_us)),
                        ago(run.at)
                    );
                }
                text
            })
        };

        let icon_button = |name: &'static str, icon: assets::IconName, tip: &'static str| {
            Button::new(SharedString::from(format!("{name}-{id}")))
                .ghost()
                .xsmall()
                .icon(icon)
                .tooltip(tip)
        };

        let header = h_flex()
            .h(ui_px(34.))
            .px_2()
            .gap_2()
            .bg(theme.muted.opacity(0.35))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .w(px(34.))
                    .text_xs()
                    .font_family(appearance.editor_font_family(cx))
                    .text_color(if focused {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    })
                    .child(format!("[{}]", ix + 1)),
            )
            .child(if cell.running {
                Button::new(SharedString::from(format!("cancel-{id}")))
                    .xsmall()
                    .icon(assets::IconName::Square)
                    .label("Cancel")
                    .on_click(cx.listener(move |this, _, _, cx| this.cancel(id, cx)))
            } else {
                Button::new(SharedString::from(format!("run-{id}")))
                    .primary()
                    .xsmall()
                    .icon(assets::IconName::Play)
                    .label("Run")
                    .on_click(cx.listener(move |this, _, window, cx| this.run(id, window, cx)))
            })
            .when_some(status, |this, status| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(match last {
                            Some(run) if run.error.is_some() && !cell.running => theme.danger,
                            _ => theme.muted_foreground,
                        })
                        .child(status),
                )
            })
            .child(div().flex_1())
            .when(can_diff, |this| {
                this.child(
                    icon_button(
                        "diff",
                        assets::IconName::GitCompare,
                        "Diff with the previous run",
                    )
                    .selected(cell.show_diff)
                    .on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.toggle(id, |c| &mut c.show_diff, cx)
                        }),
                    ),
                )
            })
            .when(last.is_some_and(|run| !run.columns.is_empty()), |this| {
                let showing = self.panel_source == Some(id) && self.panel_visible(cx);
                this.child(
                    Button::new(SharedString::from(format!("value-panel-{id}")))
                        .ghost()
                        .xsmall()
                        .icon(assets::IconName::PanelRight)
                        .selected(showing)
                        .tooltip(format!("Value panel  {}", shortcut("I")))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_panel_for(id, window, cx)
                        })),
                )
            })
            .when(!cell.runs.is_empty(), |this| {
                this.child(
                    icon_button("history", assets::IconName::Clock, "Earlier runs")
                        .selected(cell.show_history)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle(id, |c| &mut c.show_history, cx)
                        })),
                )
            })
            .when(last.is_some(), |this| {
                let icon = if cell.show_result {
                    assets::IconName::ChevronDown
                } else {
                    assets::IconName::ChevronRight
                };
                this.child(
                    icon_button("collapse", icon, "Show or hide the result").on_click(cx.listener(
                        move |this, _, _, cx| this.toggle(id, |c| &mut c.show_result, cx),
                    )),
                )
            })
            .child(
                icon_button(
                    "open-tab",
                    assets::IconName::SquareTerminal,
                    "Open in a query tab",
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(cell) = this.cell(id) {
                        let sql = cell.editor.read(cx).value().to_string();
                        cx.emit(NotebookEvent::OpenQuery(sql));
                    }
                })),
            )
            .child(
                icon_button("add-below", assets::IconName::Plus, "Add a cell below").on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.add_cell_after(Some(id), window, cx)
                    }),
                ),
            )
            .child(
                icon_button("delete", assets::IconName::Trash, "Delete cell").on_click(
                    cx.listener(move |this, _, window, cx| this.remove_cell(id, window, cx)),
                ),
            );

        let editor = div().h(editor_height).child(modal::wrap(
            &cell.modal,
            Editor::new(&cell.editor)
                .size_full()
                .bordered(false)
                .font_family(appearance.editor_font_family(cx))
                .text_size(appearance.editor_text_size())
                .line_height(relative(appearance.editor_line_height())),
            cx,
        ));

        v_flex()
            .flex_shrink_0()
            .rounded(theme.radius)
            .border_1()
            .border_color(if focused { theme.ring } else { theme.border })
            .overflow_hidden()
            .child(header)
            .child(editor)
            .when(cell.show_result && last.is_some(), |this| {
                this.child(self.render_result(cell, cx))
            })
            .when(cell.show_diff && can_diff, |this| {
                let runs = &cell.runs;
                let toggle = cx
                    .listener(move |this, _, _, cx| this.toggle(id, |c| &mut c.show_all_diff, cx));
                this.child(render_diff(
                    &runs[runs.len() - 2],
                    &runs[runs.len() - 1],
                    cell.show_all_diff,
                    toggle,
                    id,
                    cx,
                ))
            })
            .when(cell.show_history && !cell.runs.is_empty(), |this| {
                this.child(self.render_history(cell, cx))
            })
    }

    fn render_result(&self, cell: &Cell, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let run = cell.runs.last().expect("checked by caller");
        let rows = cell.results.read(cx).delegate().row_count();
        let size = Settings::appearance(cx).table_size();
        let visible = if cell.expanded {
            EXPANDED_ROWS
        } else {
            VISIBLE_ROWS
        };
        let height = size.table_row_height() * (rows.clamp(1, visible) + 1) as f32 + px(6.);
        let id = cell.id;
        v_flex()
            .border_t_1()
            .border_color(theme.border)
            .map(|this| {
                if let Some(error) = &run.error {
                    this.child(error_banner(error.clone().into(), cx))
                } else if run.columns.is_empty() {
                    this.child(
                        div()
                            .px_3()
                            .py_2()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(format!("{} row(s) affected", run.affected.unwrap_or(0))),
                    )
                } else {
                    this.child(
                        div()
                            .relative()
                            .h(height)
                            .child(
                                DataTable::new(&cell.results)
                                    .stripe(true)
                                    .bordered(false)
                                    .with_size(size),
                            )
                            .child(zoom::layer(Zoom::Table)),
                    )
                    .when(rows > VISIBLE_ROWS || rows < run.total_rows, |this| {
                        this.child(
                            h_flex()
                                .px_3()
                                .py_1()
                                .gap_3()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .when(rows > VISIBLE_ROWS, |this| {
                                    this.child(
                                        Button::new(SharedString::from(format!("expand-{id}")))
                                            .ghost()
                                            .xsmall()
                                            .label(if cell.expanded {
                                                "Show fewer rows"
                                            } else {
                                                "Show more rows"
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle(id, |c| &mut c.expanded, cx)
                                            })),
                                    )
                                })
                                .when(rows < run.total_rows, |this| {
                                    this.child(format!(
                                        "The first {rows} of {} rows were kept from this run; run the cell again for all of them.",
                                        run.total_rows
                                    ))
                                }),
                        )
                    })
                }
            })
    }

    fn render_history(&self, cell: &Cell, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let id = cell.id;
        let appearance = Settings::appearance(cx);
        let total = cell.runs.len();
        let shown = if cell.show_all_history {
            total
        } else {
            PREVIEW_ROWS
        };
        let rows = cell
            .runs
            .iter()
            .enumerate()
            .rev()
            .take(shown)
            .map(|(run_ix, run)| {
                h_flex()
                    .h(ui_px(30.))
                    .px_3()
                    .gap_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(
                        div()
                            .w(px(72.))
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground)
                            .child(ago(run.at)),
                    )
                    .child(
                        div()
                            .w(px(90.))
                            .flex_shrink_0()
                            .text_color(if run.error.is_some() {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(run.summary()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family(appearance.editor_font_family(cx))
                            .child(run.first_line()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("load-{id}-{run_ix}")))
                            .ghost()
                            .xsmall()
                            .icon(assets::IconName::RotateCcw)
                            .tooltip("Put this SQL back in the cell")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.load_run(id, run_ix, window, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("rerun-{id}-{run_ix}")))
                            .ghost()
                            .xsmall()
                            .icon(assets::IconName::Play)
                            .tooltip("Run this SQL again")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.rerun(id, run_ix, window, cx)
                            })),
                    )
            });
        v_flex()
            .child(
                div()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.35))
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child(format!("RUNS  {}", cell.runs.len())),
            )
            .children(rows)
            .when(total > PREVIEW_ROWS, |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            Button::new(SharedString::from(format!("all-runs-{id}")))
                                .ghost()
                                .xsmall()
                                .label(if cell.show_all_history {
                                    "Show the latest 5".to_string()
                                } else {
                                    format!("Show all {total} runs")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle(id, |c| &mut c.show_all_history, cx)
                                })),
                        ),
                )
            })
    }
}

/// The rows that changed between two runs: a few of each until asked for all.
fn render_diff(
    old: &Run,
    new: &Run,
    show_all: bool,
    toggle_show_all: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    id: usize,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let diff = diff(old, new);
    let summary = format!(
        "+{} −{} · {} unchanged · compared with the run {}",
        diff.added.len(),
        diff.removed.len(),
        diff.unchanged,
        ago(old.at)
    );
    let header = h_flex()
        .px_3()
        .py_1p5()
        .gap_2()
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.muted.opacity(0.35))
        .text_xs()
        .child(
            div()
                .font_semibold()
                .text_color(theme.muted_foreground)
                .child("DIFF"),
        )
        .child(div().text_color(theme.muted_foreground).child(summary))
        .when(diff.columns_changed, |this| {
            this.child(
                div()
                    .text_color(theme.warning)
                    .child("The columns differ between the runs; rows are compared as text."),
            )
        })
        .when(
            new.rows.len() < new.total_rows || old.rows.len() < old.total_rows,
            |this| {
                this.child(div().text_color(theme.warning).child(format!(
                    "Only the first {MAX_ROWS} rows of each run are kept, so the diff covers those."
                )))
            },
        );

    if diff.added.is_empty() && diff.removed.is_empty() {
        return v_flex().child(header).child(
            div()
                .px_3()
                .py_2()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(if diff.columns_changed {
                    "Same rows, different columns."
                } else {
                    "No changes."
                }),
        );
    }

    let names = &new.columns;
    let all: Vec<Row> = diff
        .removed
        .iter()
        .chain(&diff.added)
        .map(|values| values.iter().map(Option::as_deref).collect())
        .collect();
    let widths = column_widths(names, &all, cx);
    let size = Settings::appearance(cx).table_size();
    let row_height = size.table_row_height();
    let row = |sign: &'static str, color: Hsla, values: &[Option<String>]| {
        h_flex()
            .h(row_height)
            .flex_shrink_0()
            .bg(color.opacity(0.12))
            .child(
                div()
                    .w(px(28.))
                    .flex_shrink_0()
                    .text_center()
                    .text_color(color)
                    .font_semibold()
                    .child(sign),
            )
            .children(values.iter().zip(&widths).map(|(value, width)| {
                div()
                    .w(px(*width))
                    .flex_shrink_0()
                    .px_2()
                    .child(cell_text(value.as_deref(), cx))
            }))
    };
    let shown = if show_all { usize::MAX } else { PREVIEW_ROWS };
    let hidden = diff.removed.len().saturating_sub(shown) + diff.added.len().saturating_sub(shown);
    let more = |kind: &str, total: usize| {
        (total > shown).then(|| {
            div()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!("… {} more {kind} rows", total - shown))
        })
    };
    v_flex()
        .child(header)
        .child(
            div().id("diff-rows").overflow_x_scroll().text_sm().child(
                v_flex()
                    .child(
                        h_flex()
                            .h(row_height)
                            .bg(theme.table_head)
                            .text_color(theme.table_head_foreground)
                            .font_medium()
                            .child(div().w(px(28.)).flex_shrink_0())
                            .children(names.iter().zip(&widths).map(|(name, width)| {
                                div()
                                    .w(px(*width))
                                    .flex_shrink_0()
                                    .px_2()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(name.clone())
                            })),
                    )
                    .children(
                        diff.removed
                            .iter()
                            .take(shown)
                            .map(|values| row("−", theme.danger, values)),
                    )
                    .children(more("removed", diff.removed.len()))
                    .children(
                        diff.added
                            .iter()
                            .take(shown)
                            .map(|values| row("+", theme.success, values)),
                    )
                    .children(more("added", diff.added.len())),
            ),
        )
        .when(hidden > 0 || show_all, |this| {
            this.child(
                div()
                    .px_2()
                    .py_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        Button::new(SharedString::from(format!("all-diff-{id}")))
                            .ghost()
                            .xsmall()
                            .label(if show_all {
                                "Show fewer".to_string()
                            } else {
                                format!("Show all ({hidden} more)")
                            })
                            .on_click(toggle_show_all),
                    ),
            )
        })
}
