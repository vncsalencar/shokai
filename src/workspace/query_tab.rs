//! A tab with a SQL editor and the result of the last query run in it.

use std::time::{Duration, Instant};

use futures_util::StreamExt as _;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent, PanelInfo, PanelState};
use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex,
    resizable_panel, v_flex, v_resizable,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use std::path::PathBuf;

use super::complete::SqlCompletions;
use super::export::{self, Format};
use super::modal::{self, Modal};
use super::motion;
use super::results::{Batch, ForwardRows, ResultsDelegate, follow_table_font};
use super::value_panel::{self, Cell, ValuePanel, ValuePanelEvent};
use super::zoom::{self, Zoom};
use super::{EditCellInPanel, SaveFile, SaveFileAs, ToggleValuePanel, history};
use super::{
    OpenSources, Source, error_banner, format_elapsed, note_active, shortcut, source_dot, tab_icon,
};
use crate::session::SharedConnection;
use crate::settings::{Settings, ui_px};

pub struct QueryTab {
    pub number: usize,
    /// A name the user gave the tab, instead of "Query N".
    pub name: Option<String>,
    /// The connection the queries run on.
    pub source: Source,
    connection: SharedConnection,
    editor: Entity<EditorState>,
    /// Which connection the completions come from, which follows `source`.
    completions: std::rc::Rc<std::cell::RefCell<String>>,
    /// The `.sql` file the tab was opened from or saved to, and its text
    /// as last read or written, to tell whether there are unsaved changes.
    pub file: Option<PathBuf>,
    saved_text: Option<String>,
    /// What the last run ran, for the history.
    last_sql: String,
    /// Vim or Helix keys over the editor, when the preference says so.
    modal: Entity<Modal>,
    results: Entity<TableState<ResultsDelegate>>,
    status: Status,
    value_panel: Entity<ValuePanel>,
    /// The value panel opened to read a value while it was closed, to close
    /// again after.
    panel_for_edit: bool,
    /// Results begun so far, to fade each new one in.
    results_begun: usize,
    /// Rows changed by the last statement that returned none, in this run.
    affected: Option<u64>,
    _subscriptions: Vec<Subscription>,
}

enum Status {
    Idle,
    /// Rows already shown, while more may follow.
    Running {
        rows: usize,
    },
    Done {
        rows: usize,
        affected: Option<u64>,
        /// Whether rows past the result limits were left out.
        truncated: bool,
        elapsed: Duration,
    },
    Failed(SharedString),
}

/// How a run ended, from the connection's thread.
struct Finished {
    truncated: bool,
    elapsed: Duration,
}

impl QueryTab {
    pub fn new(
        number: usize,
        name: Option<String>,
        source: Source,
        connection: SharedConnection,
        sql: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .placeholder(format!(
                    "{}   ({} to run)",
                    source.kind.example_query(),
                    shortcut("↵")
                ))
                .default_value(sql.unwrap_or_default())
        });
        let (provider, completions) = SqlCompletions::new(&source.id);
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
        let value_panel = cx.new(|cx| ValuePanel::new(window, cx));
        // Typing is a change the workspace saves, so it is told.
        let subscriptions = vec![
            cx.subscribe(&editor, |_, _, event, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&value_panel, window, Self::on_panel_event),
            cx.subscribe_in(&results, window, |this, _, event, window, cx| {
                if let TableEvent::DoubleClickedCell(row, col) = event {
                    this.inspect(*row, *col, window, cx);
                }
            }),
            cx.observe_in(&results, window, |this, _, window, cx| {
                this.sync_panel(window, cx)
            }),
            cx.observe_global_in::<Settings>(window, |this, window, cx| {
                this.sync_panel(window, cx)
            }),
        ];
        Self {
            number,
            name,
            source,
            connection,
            editor,
            completions,
            file: None,
            saved_text: None,
            last_sql: String::new(),
            modal,
            results,
            value_panel,
            panel_for_edit: false,
            results_begun: 0,
            status: Status::Idle,
            affected: None,
            _subscriptions: subscriptions,
        }
    }

    /// Runs the tab's queries on another connection from now on, a fresh
    /// one of its own. Whatever runs now finishes where it started.
    pub fn set_connection(
        &mut self,
        source: Source,
        connection: SharedConnection,
        cx: &mut Context<Self>,
    ) {
        if self.source == source {
            return;
        }
        *self.completions.borrow_mut() = source.id.clone();
        self.source = source;
        self.connection = connection;
        cx.notify();
    }

    pub fn tab_title(&self) -> SharedString {
        if let Some(name) = self.file.as_ref().and_then(|f| f.file_name()) {
            return name.to_string_lossy().into_owned().into();
        }
        match &self.name {
            Some(name) => name.clone().into(),
            None => format!("Query {}", self.number).into(),
        }
    }

    /// Ties the tab to a file: saving writes there.
    pub fn bind_file(&mut self, path: PathBuf, text: String, cx: &mut Context<Self>) {
        self.file = Some(path);
        self.saved_text = Some(text);
        cx.notify();
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.saved_text
            .as_ref()
            .is_some_and(|saved| *saved != self.sql(cx))
    }

    /// Writes the editor to its file, or asks where when it has none.
    fn save_file(&mut self, _: &SaveFile, window: &mut Window, cx: &mut Context<Self>) {
        match self.file.clone() {
            Some(path) => self.write_file(path, window, cx),
            None => self.save_file_as(&SaveFileAs, window, cx),
        }
    }

    fn save_file_as(&mut self, _: &SaveFileAs, window: &mut Window, cx: &mut Context<Self>) {
        let directory = self
            .file
            .as_ref()
            .and_then(|f| f.parent().map(PathBuf::from))
            .unwrap_or_else(export::export_dir);
        let name = format!("{}.sql", self.tab_title().trim_end_matches(".sql"));
        let path = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = path.await {
                this.update_in(cx, |this, window, cx| this.write_file(path, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn write_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.sql(cx);
        match std::fs::write(&path, &text) {
            Ok(()) => {
                self.bind_file(path, text, cx);
                cx.emit(QueryTabEvent::Saved);
            }
            Err(error) => {
                window.push_notification(format!("Couldn't save {}: {error}", path.display()), cx)
            }
        }
    }

    pub fn rename(&mut self, name: String, cx: &mut Context<Self>) {
        let name = name.trim().to_string();
        self.name = (!name.is_empty()).then_some(name);
        cx.notify();
    }

    fn prompt_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let current = self.tab_title().to_string();
        super::prompt_name(
            "Rename the tab",
            &current,
            window,
            cx,
            move |name, _, cx| {
                this.update(cx, |tab, cx| tab.rename(name, cx)).ok();
            },
        );
    }

    pub fn sql(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
    }

    /// Runs the selection, or the whole editor when nothing is selected.
    pub fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let editor = self.editor.read(cx);
        let selected = editor.selected_value();
        let sql = if selected.trim().is_empty() {
            editor.value()
        } else {
            selected
        };
        if sql.trim().is_empty() {
            return;
        }
        let sql = sql.to_string();
        let this = cx.weak_entity();
        let refuse = this.clone();
        super::safety::guard(
            &self.source,
            &self.connection,
            sql.clone(),
            window,
            cx,
            move |window, cx| {
                this.update(cx, |this, cx| this.execute(sql, window, cx))
                    .ok();
            },
            move |reason, _, cx| {
                refuse
                    .update(cx, |this, cx| {
                        this.status = Status::Failed(reason.into());
                        cx.notify();
                    })
                    .ok();
            },
        );
    }

    /// Saves the result's rows to a file the user picks. Only the rows
    /// fetched are saved; a result cut short says so.
    fn export(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let name = export::suggested_name(&self.tab_title(), format);
        let path = cx.prompt_for_new_path(&export::export_dir(), Some(&name));
        let results = self.results.read(cx).delegate();
        let names = results.names().to_vec();
        let rows = results.rows_as_text(0..results.row_count());
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let file = path.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let mut writer = export::file_writer(format, names, None, &file)?;
                    for row in &rows {
                        let values: Vec<Option<&str>> = row.iter().map(Option::as_deref).collect();
                        writer.row(&values)?;
                    }
                    anyhow::Ok(writer.finish()?.0)
                })
                .await;
            cx.update(|window, cx| match outcome {
                Ok(rows) => {
                    window.push_notification(format!("Saved {rows} rows to {}", path.display()), cx)
                }
                Err(error) => window.push_notification(format!("Couldn't save: {error:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn copy_all(&mut self, format: Format, cx: &mut Context<Self>) {
        let results = self.results.read(cx).delegate();
        let rows = results.rows_as_text(0..results.row_count());
        if let Ok(text) = export::to_text(format, results.names(), &rows, None) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Runs SQL that the connection's safety setting has let through.
    fn execute(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        self.status = Status::Running { rows: 0 };
        self.affected = None;
        self.last_sql = sql.clone();
        cx.notify();

        // Rows come over a channel as the server sends them, so the first
        // ones show while the rest are still on their way.
        let (sender, mut batches) = futures_channel::mpsc::unbounded();
        let limits = Settings::result_limits(cx);
        let task = self.connection.run(move |connection| {
            let started = Instant::now();
            let mut forward = ForwardRows::new(sender, limits);
            let outcome = connection.stream(&sql, &mut forward);
            forward.flush();
            if let Err(error) = &outcome {
                tracing::warn!(%error, "query failed");
            }
            outcome.map(|()| Finished {
                truncated: forward.truncated,
                elapsed: started.elapsed(),
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Some(batch) = batches.next().await {
                this.update(cx, |this, cx| this.receive(batch, cx))?;
            }
            let outcome = task.await;
            this.update(cx, |this, cx| this.finish(outcome, cx))
        })
        .detach();
    }

    fn receive(&mut self, batch: Batch, cx: &mut Context<Self>) {
        match batch {
            Batch::Columns(names) => {
                self.results_begun += 1;
                self.results.update(cx, |table, cx| {
                    table.delegate_mut().begin(names, cx);
                    table.refresh(cx);
                })
            }
            Batch::Rows(rows) => self.results.update(cx, |table, cx| {
                if table.delegate_mut().append(rows, cx) {
                    table.refresh(cx);
                }
                cx.notify();
            }),
            Batch::Affected(count) => self.affected = Some(count),
        }
        if let Status::Running { rows } = &mut self.status {
            *rows = self.results.read(cx).delegate().row_count();
        }
        cx.notify();
    }

    fn finish(&mut self, outcome: anyhow::Result<Finished>, cx: &mut Context<Self>) {
        let rows = self.results.read(cx).delegate().row_count();
        let entry = match &outcome {
            Ok(finished) => history::Entry::new(
                &self.last_sql,
                finished.elapsed.as_millis() as u64,
                Some(self.affected.unwrap_or(rows as u64)),
                None,
            ),
            Err(error) => history::Entry::new(&self.last_sql, 0, None, Some(format!("{error:#}"))),
        };
        let source = self.source.id.clone();
        cx.background_executor()
            .spawn(async move { history::append(&source, &entry) })
            .detach();
        self.status = match outcome {
            Ok(finished) => {
                if self.affected.is_some() && rows == 0 {
                    self.results.update(cx, |table, cx| {
                        table.delegate_mut().clear();
                        table.refresh(cx);
                    });
                }
                Status::Done {
                    rows,
                    affected: self.affected,
                    truncated: finished.truncated,
                    elapsed: finished.elapsed,
                }
            }
            // Rows that arrived before the error stay in the grid.
            Err(error) => Status::Failed(format!("{error:#}").into()),
        };
        cx.notify();
    }

    pub fn is_running(&self) -> bool {
        matches!(self.status, Status::Running { .. })
    }

    /// Asks the server to stop the running query. The query then fails with
    /// the server's cancellation error, which `run` shows like any other.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.is_running() {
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

    /// What the status bar says about this tab.
    pub fn status_line(&self) -> SharedString {
        match &self.status {
            Status::Idle => "".into(),
            Status::Running { rows: 0 } => "Running…".into(),
            Status::Running { rows } => format!("Running… {rows} rows so far").into(),
            Status::Failed(_) => "Error".into(),
            Status::Done {
                rows,
                affected,
                truncated,
                elapsed,
            } => {
                let what = match affected {
                    Some(n) if *rows == 0 => format!("{n} affected"),
                    _ if *truncated => format!("first {rows} rows"),
                    _ if *rows == 1 => "1 row".to_string(),
                    _ => format!("{rows} rows"),
                };
                format!("{what} · {}", format_elapsed(*elapsed)).into()
            }
        }
    }
}

impl EventEmitter<PanelEvent> for QueryTab {}

pub enum QueryTabEvent {
    /// The connection picker chose another connection.
    SwitchConnection(String),
    /// The tab was saved to a file, which the layout remembers.
    Saved,
}

impl EventEmitter<QueryTabEvent> for QueryTab {}

impl Focusable for QueryTab {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.read(cx).focus_handle(cx)
    }
}

impl BasePanel for QueryTab {
    fn panel_name(&self) -> &'static str {
        "query"
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            note_active(cx);
        }
    }

    /// The SQL goes into the layout file, so a query survives a restart.
    fn dump(&self, cx: &App) -> PanelState {
        let mut state = PanelState::new(self.panel_name());
        state.info = PanelInfo::panel(serde_json::json!({
            "number": self.number,
            "name": self.name,
            "sql": self.sql(cx),
            "connection": self.source.id,
            "file": self.file,
            "saved": self.saved_text,
        }));
        state
    }
}

impl Panel for QueryTab {
    // No plain name: the tab bar shows a name when there is one, and the
    // title, with its icon, state and connection dot, only when there isn't.
    fn dropdown_menu(
        &mut self,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let this = cx.weak_entity();
        menu.item(
            PopupMenuItem::new("Rename…").on_click(move |_, window, cx| {
                this.update(cx, |tab, cx| tab.prompt_rename(window, cx))
                    .ok();
            }),
        )
        .separator()
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .gap_1p5()
            .child(tab_icon(
                assets::IconName::SquareTerminal,
                self.is_running(),
                cx,
            ))
            .children(source_dot(&self.source, cx))
            .child(self.tab_title())
            .when(self.is_dirty(cx), |this| {
                this.child(div().size_2().rounded_full().bg(theme.warning))
            })
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

/// The value panel, which only shows a result's values: they came from a
/// query, not a table, so there is nothing to write an edit back to.
impl QueryTab {
    fn panel_visible(&self, cx: &App) -> bool {
        self.panel_for_edit || Settings::global(cx).value_panel.open
    }

    fn panel_cell(&self, row: usize, col: usize, cx: &App) -> Option<Cell> {
        self.results.read(cx).delegate().panel_cell(row, col)
    }

    /// Keeps the value panel on the selected cell, or its row in Row mode.
    fn sync_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.panel_visible(cx) {
            return;
        }
        let selected = self.results.read(cx).selected_cell();
        if self.value_panel.read(cx).wants_row(cx) {
            let row = selected
                .and_then(|(row, col)| self.results.read(cx).delegate().panel_row(row, col));
            self.value_panel
                .update(cx, |panel, cx| panel.show_row(row, cx));
        } else {
            let cell = selected.and_then(|(row, col)| self.panel_cell(row, col, cx));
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
            self.focus_results(window, cx);
        }
        self.panel_for_edit = false;
        Settings::update(cx, |settings| settings.value_panel.open = open);
        cx.notify();
    }

    fn inspect_selected(
        &mut self,
        _: &EditCellInPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((row, col)) = self.results.read(cx).selected_cell() {
            self.inspect(row, col, window, cx);
        }
    }

    /// Opens the value panel on a value, with the cursor in it to select
    /// and search.
    fn inspect(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.panel_cell(row, col, cx) else {
            return;
        };
        if !self.panel_visible(cx) {
            self.panel_for_edit = true;
        }
        self.value_panel
            .update(cx, |panel, cx| panel.edit(cell, window, cx));
        cx.notify();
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
                self.focus_results(window, cx);
            }
            ValuePanelEvent::Close => {
                self.panel_for_edit = false;
                Settings::update(cx, |settings| settings.value_panel.open = false);
                self.focus_results(window, cx);
            }
            ValuePanelEvent::Select { row, col } => self
                .results
                .update(cx, |table, cx| table.set_selected_cell(*row, *col, cx)),
            ValuePanelEvent::Open { row, col } => self.inspect(*row, *col, window, cx),
            ValuePanelEvent::Resync => self.sync_panel(window, cx),
            // Nothing in a result is editable, nor loaded only in part with
            // a way to load the rest.
            ValuePanelEvent::Apply(_) | ValuePanelEvent::LoadWhole { .. } => {}
        }
        cx.notify();
    }

    fn focus_results(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.results.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }
}

impl Render for QueryTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .key_context("QueryTab")
            .on_action(cx.listener(Self::save_file))
            .on_action(cx.listener(Self::save_file_as))
            .on_action(cx.listener(Self::toggle_value_panel))
            .on_action(cx.listener(Self::inspect_selected))
            .child(self.render_body(window, cx))
    }
}

impl QueryTab {
    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_resizable("query")
            .child(
                resizable_panel()
                    .size(px(200.))
                    .size_range(px(80.)..px(800.))
                    .child(self.render_editor(cx)),
            )
            .child(resizable_panel().child(self.render_results(window, cx)))
    }
}

impl QueryTab {
    /// "SQL" (or "COMMANDS" for Redis), or with several connections open, which one the queries run
    /// on, and a menu to run them on another.
    fn render_connection_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        if !OpenSources::several(cx) {
            return div()
                .text_xs()
                .font_semibold()
                .text_color(theme.muted_foreground)
                .child(if self.source.kind.is_sql() {
                    "SQL"
                } else {
                    "COMMANDS"
                })
                .into_any_element();
        }
        let current = self.source.id.clone();
        let this = cx.weak_entity();
        Button::new("connection")
            .ghost()
            .xsmall()
            .tooltip("The connection this tab's queries run on")
            .child(
                h_flex()
                    .gap_1p5()
                    .children(source_dot(&self.source, cx))
                    .child(self.source.name.clone())
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(component::Icon::new(assets::IconName::ChevronDown).xsmall()),
                    ),
            )
            .dropdown_menu(move |menu, _, cx| {
                let sources = cx
                    .try_global::<OpenSources>()
                    .map(|s| s.0.clone())
                    .unwrap_or_default();
                sources
                    .into_iter()
                    .fold(menu.label("Run queries on"), |menu, source| {
                        let this = this.clone();
                        let id = source.id.clone();
                        menu.item(
                            PopupMenuItem::new(format!(
                                "{}  ·  {}",
                                source.name,
                                source.kind.label()
                            ))
                            .checked(source.id == current)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |_, cx| {
                                    cx.emit(QueryTabEvent::SwitchConnection(id.clone()))
                                })
                                .ok();
                            }),
                        )
                    })
            })
            .into_any_element()
    }

    fn render_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let picker = self.render_connection_picker(cx);
        let theme = cx.theme();
        let appearance = Settings::appearance(cx);
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h(ui_px(34.))
                    .px_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(picker)
                    .child(
                        h_flex()
                            .gap_1()
                            .when(self.is_running() && self.connection.can_cancel(), |this| {
                                this.child(
                                    Button::new("cancel")
                                        .ghost()
                                        .xsmall()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                                )
                            })
                            .when(!self.results.read(cx).delegate().is_empty(), |this| {
                                this.child(
                                    Button::new("value-panel")
                                        .ghost()
                                        .xsmall()
                                        .icon(assets::IconName::PanelRight)
                                        .selected(self.panel_visible(cx))
                                        .tooltip(format!("Value panel  {}", shortcut("I")))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.toggle_value_panel(&ToggleValuePanel, window, cx)
                                        })),
                                )
                            })
                            .when(!self.results.read(cx).delegate().is_empty(), |this| {
                                let tab = cx.weak_entity();
                                this.child(
                                    Button::new("export")
                                        .ghost()
                                        .xsmall()
                                        .icon(assets::IconName::Download)
                                        .tooltip("Save or copy the result's rows")
                                        .dropdown_menu(move |menu, _, _| {
                                            let menu = menu.label("Save as");
                                            let menu = Format::ALL
                                                .into_iter()
                                                .filter(|f| *f != Format::Insert)
                                                .fold(menu, |menu, format| {
                                                    let tab = tab.clone();
                                                    menu.item(
                                                        PopupMenuItem::new(format.label())
                                                            .on_click(move |_, window, cx| {
                                                                tab.update(cx, |tab, cx| {
                                                                    tab.export(format, window, cx)
                                                                })
                                                                .ok();
                                                            }),
                                                    )
                                                });
                                            let menu = menu.separator().label("Copy as");
                                            [
                                                Format::Tsv,
                                                Format::Csv,
                                                Format::Json,
                                                Format::Markdown,
                                            ]
                                            .into_iter()
                                            .fold(
                                                menu,
                                                |menu, format| {
                                                    let tab = tab.clone();
                                                    menu.item(
                                                        PopupMenuItem::new(format.label())
                                                            .on_click(move |_, _, cx| {
                                                                tab.update(cx, |tab, cx| {
                                                                    tab.copy_all(format, cx)
                                                                })
                                                                .ok();
                                                            }),
                                                    )
                                                },
                                            )
                                        }),
                                )
                            })
                            .child(
                                Button::new("run")
                                    .primary()
                                    .xsmall()
                                    .icon(assets::IconName::Play)
                                    .label(format!("Run  {}", shortcut("↵")))
                                    .loading(self.is_running())
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.run(window, cx)),
                                    ),
                            ),
                    ),
            )
            .child(
                div().flex_1().min_h_0().child(modal::wrap(
                    &self.modal,
                    Editor::new(&self.editor)
                        .size_full()
                        .bordered(false)
                        .font_family(appearance.editor_font_family(cx))
                        .text_size(appearance.editor_text_size())
                        .line_height(relative(appearance.editor_line_height())),
                    cx,
                )),
            )
    }

    fn render_results(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.results.read(cx).delegate().is_empty();
        let grid_area = (!empty).then(|| {
            let table = div()
                .relative()
                .size_full()
                .child(
                    DataTable::new(&self.results)
                        .stripe(true)
                        .bordered(false)
                        .with_size(Settings::appearance(cx).table_size()),
                )
                .child(zoom::layer(Zoom::Table));
            let visible = self.panel_visible(cx);
            // Each new result fades in over the last.
            motion::fade_in(
                value_panel::beside(table, &self.value_panel, visible, window, cx),
                ("result", self.results_begun),
            )
        });
        let theme = cx.theme();
        v_flex()
            .size_full()
            .border_t_1()
            .border_color(theme.border)
            .when_some(
                match &self.status {
                    Status::Failed(error) => Some(error.clone()),
                    _ => None,
                },
                |this, error| this.child(error_banner(error, cx)),
            )
            .when_some(
                match self.status {
                    Status::Done {
                        truncated: true,
                        rows,
                        ..
                    } => Some(rows),
                    _ => None,
                },
                |this, rows| {
                    this.child(
                        h_flex()
                            .px_3()
                            .py_1()
                            .text_xs()
                            .bg(theme.muted)
                            .border_b_1()
                            .border_color(theme.border)
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "Showing the first {rows} rows. The rest weren't fetched; \
                                 add a LIMIT or a WHERE to see others."
                            )),
                    )
                },
            )
            .child(if empty {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(component::Icon::new(assets::IconName::Database).large())
                    .child(match self.status {
                        Status::Done {
                            affected: Some(n), ..
                        } => format!("{n} row(s) affected"),
                        _ => format!("Write a query and press {}", shortcut("↵")),
                    })
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .children(grid_area)
                    .into_any_element()
            })
    }
}
