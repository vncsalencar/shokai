//! A tab showing one table or view: its rows, which can be edited, and its
//! structure.

use anyhow::Context as _;
use gpui_kit::base::motion::Presence;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent, PanelInfo, PanelState};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::diagram::{Diagram, DiagramEvent, Scope as DiagramScope};
use super::edits::Origin;
use super::export::{self, Format, Target};
use super::filter_bar::{FilterBar, FilterBarEvent};
use super::grid::{CellEdit, DataGrid};
use super::motion;
use super::results::follow_table_font;
use super::structure::render_structure;
use super::value_panel::{self, Cell, RowView, ValuePanel, ValuePanelEvent};
use super::zoom::{self, Zoom};
use super::{
    CancelEdit, CommitEditAndMove, EditCell, EditCellInPanel, Source, ToggleFilters,
    ToggleValuePanel, error_banner, format_elapsed, note_active, shortcut, source_dot, tab_icon,
};
use crate::connections::Safety;
use crate::db::{Filter, FilterOp, Relation, RelationKind, RowChange, RowKey, TableStructure};
use crate::session::Pool;
use crate::settings::{Settings, ui_px};

pub enum TableTabEvent {
    /// The user changed something, so the tab should stop being a preview.
    Pinned,
    /// Open SQL in a query tab of its own: the table's definition.
    OpenQuery(String),
    /// Open another table at the rows a foreign key points to.
    OpenReference {
        relation: Relation,
        filters: Vec<Filter>,
    },
}

impl EventEmitter<TableTabEvent> for TableTab {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Data,
    Structure,
    Definition,
    Diagram,
}

enum DefinitionState {
    NotLoaded,
    Loading,
    /// A read-only editor, so the text can be selected and searched.
    Loaded(Entity<EditorState>),
    Failed(SharedString),
}

enum StructureState {
    NotLoaded,
    Loading,
    Loaded(TableStructure),
    Failed(SharedString),
}

pub struct TableTab {
    pub relation: Relation,
    /// The connection the table is on.
    pub source: Source,
    connection: Pool,
    grid: Entity<TableState<DataGrid>>,
    view: View,
    structure: StructureState,
    definition: DefinitionState,
    /// The table and the tables either side of its foreign keys, made the
    /// first time the Diagram view is shown.
    diagram: Option<Entity<Diagram>>,
    committing: bool,
    /// What a long export or import is doing, for the status bar.
    busy: Option<SharedString>,
    filter_bar: Entity<FilterBar>,
    show_filters: bool,
    value_panel: Entity<ValuePanel>,
    /// The value panel opened for an edit while it was closed, to close
    /// again once the edit is done.
    panel_for_edit: bool,
    /// The grid's generation the value panel's cell came from.
    panel_generation: u64,
    /// Cells changed so far, to tell one flash from the next.
    flashes: usize,
    /// The changes the pending bar last counted, shown while it slides away.
    pending_shown: usize,
    /// Opened by a single click: the next single click replaces it, unless
    /// something in it has changed by then.
    pub preview: bool,
    _subscriptions: Vec<Subscription>,
}

impl TableTab {
    pub fn new(
        relation: Relation,
        source: Source,
        connection: Pool,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut grid_delegate =
            DataGrid::new(connection.clone(), relation.clone(), cx.weak_entity());
        grid_delegate.read_only = source.safety == Safety::ReadOnly;
        let grid = cx.new(|cx| {
            follow_table_font(cx);
            TableState::new(grid_delegate, window, cx)
                // On by default; it draws an empty gutter before the first column.
                .row_header(false)
                .cell_selectable(true)
        });
        let filter_bar = cx.new(|cx| FilterBar::new(source.kind, window, cx));
        let value_panel = cx.new(|cx| ValuePanel::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&value_panel, window, Self::on_panel_event),
            cx.observe_in(&grid, window, |this, _, window, cx| {
                this.sync_panel(window, cx)
            }),
            // Opening the panel in one tab opens it in all of them.
            cx.observe_global_in::<Settings>(window, |this, window, cx| {
                this.sync_panel(window, cx)
            }),
            cx.observe(&grid, |this, grid, cx| {
                // The filter bar offers the columns the first page brought.
                let names = grid.read(cx).delegate().names.clone();
                this.filter_bar.update(cx, |bar, cx| {
                    if !names.is_empty() {
                        bar.set_columns(names, cx)
                    }
                });
                cx.notify()
            }),
            cx.subscribe(&filter_bar, |this, _, event, cx| match event {
                FilterBarEvent::Apply { filters, condition } => {
                    this.apply_filters(filters.clone(), condition.clone(), cx)
                }
                FilterBarEvent::Close => {
                    this.show_filters = false;
                    cx.notify();
                }
            }),
            cx.subscribe_in(&grid, window, |this, _, event, window, cx| {
                if let TableEvent::DoubleClickedCell(row, col) = event {
                    this.start_edit(*row, *col, window, cx);
                }
            }),
        ];
        let mut tab = Self {
            relation,
            source,
            connection,
            grid,
            view: View::Data,
            structure: StructureState::NotLoaded,
            definition: DefinitionState::NotLoaded,
            diagram: None,
            committing: false,
            busy: None,
            filter_bar,
            show_filters: false,
            value_panel,
            panel_for_edit: false,
            panel_generation: 0,
            flashes: 0,
            pending_shown: 0,
            preview,
            _subscriptions: subscriptions,
        };
        // The first page loads right away. A table's structure loads alongside
        // it, for the primary key that allows edits and orders the pages; views
        // are read-only, so theirs waits until it is shown.
        tab.grid
            .update(cx, |grid, cx| grid.delegate_mut().reload(cx));
        if tab.relation.kind == RelationKind::Table {
            tab.load_structure(cx);
        }
        tab
    }

    pub fn tab_title(&self) -> SharedString {
        self.relation.display_name().into()
    }

    /// Keeps the tab: it stops being the preview that the next click replaces.
    pub fn pin(&mut self, cx: &mut Context<Self>) {
        if self.preview {
            self.preview = false;
            cx.emit(TableTabEvent::Pinned);
            cx.notify();
        }
    }

    pub fn change_count(&self, cx: &App) -> usize {
        self.grid.read(cx).delegate().rows.change_count()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.grid.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn load_structure(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.structure, StructureState::NotLoaded) {
            return;
        }
        self.structure = StructureState::Loading;
        let relation = self.relation.clone();
        let (task, _) = self
            .connection
            .run(move |connection| connection.structure(&relation));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            this.update(cx, |this, cx| {
                match outcome {
                    Ok(structure) => {
                        if this.relation.kind == RelationKind::Table {
                            let key = this.row_key(&structure);
                            this.set_row_key(key, cx);
                        }
                        this.structure = StructureState::Loaded(structure);
                    }
                    Err(error) => {
                        tracing::warn!(relation = %this.relation.display_name(), %error, "structure failed to load");
                        this.structure = StructureState::Failed(format!("{error:#}").into())
                    }
                }
                cx.notify();
            })
        })
        .detach();
    }

    /// How this table's rows are found for edits: by its own key, by
    /// columns the user chose for it, by the engine's row id, or by every
    /// column, in that order of preference.
    fn row_key(&self, structure: &TableStructure) -> Option<RowKey> {
        let info = self.source.kind.info();
        structure
            .row_key()
            .or_else(|| {
                super::row_keys::get(&self.source.id, &self.relation)
                    .filter(|_| keyless_edits(self.source.kind))
                    .map(RowKey::Chosen)
            })
            .or_else(|| {
                // A real column by the id's name would hide it.
                let id = info.row_id?;
                let shadowed = structure
                    .columns
                    .iter()
                    .any(|c| c.name.eq_ignore_ascii_case(id));
                (!shadowed).then(|| RowKey::RowId(id.to_string()))
            })
            .or_else(|| info.edit_by_all_columns.then_some(RowKey::AllColumns))
    }

    /// Uses a way of finding rows. Pages follow it, and a row id has to be
    /// loaded with them, so what is loaded is fetched again when it matters.
    fn set_row_key(&mut self, key: Option<RowKey>, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            let delegate = grid.delegate_mut();
            let needs_ids = matches!(key, Some(RowKey::RowId(_)));
            delegate.row_key = key;
            if needs_ids || delegate.has_more_rows() || delegate.is_loading() {
                delegate.reload(cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    /// Makes a column part of the key the user chose for this table, or
    /// takes it out; with none left, the table goes back to its default.
    fn toggle_key_column(&mut self, column: String, cx: &mut Context<Self>) {
        let mut columns = match &self.grid.read(cx).delegate().row_key {
            Some(RowKey::Chosen(columns)) => columns.clone(),
            _ => Vec::new(),
        };
        if let Some(ix) = columns.iter().position(|c| *c == column) {
            columns.remove(ix);
        } else {
            columns.push(column);
        }
        self.choose_key(columns, cx);
    }

    /// Remembers key columns for this table, or forgets them with none,
    /// and finds rows by what that leaves.
    fn choose_key(&mut self, columns: Vec<String>, cx: &mut Context<Self>) {
        if self.change_count(cx) > 0 {
            self.set_error(
                "Commit or discard your changes before changing the key.",
                cx,
            );
            return;
        }
        super::row_keys::set(&self.source.id, &self.relation, &columns);
        if let StructureState::Loaded(structure) = &self.structure {
            let key = self.row_key(structure);
            self.set_row_key(key, cx);
        }
    }

    fn toggle_filters(&mut self, _: &ToggleFilters, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_filters && !self.filter_bar.read(cx).is_active() {
            self.show_filters = false;
            self.focus(window, cx);
        } else {
            self.show_filters = true;
            self.view = View::Data;
            self.filter_bar.update(cx, |bar, cx| bar.open(window, cx));
        }
        cx.notify();
    }

    /// Reloads with only the rows that meet the filters.
    fn apply_filters(
        &mut self,
        filters: Vec<Filter>,
        condition: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.change_count(cx) > 0 {
            self.set_error("Commit or discard your changes before filtering.", cx);
            return;
        }
        self.grid.update(cx, |grid, cx| {
            let delegate = grid.delegate_mut();
            delegate.filters = filters;
            delegate.condition = condition;
            delegate.reload(cx);
        });
        self.pin(cx);
        cx.notify();
    }

    /// Opens the tab already filtered: a foreign key's target rows.
    pub fn show_filtered(
        &mut self,
        filters: Vec<Filter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_filters = true;
        self.view = View::Data;
        self.filter_bar
            .update(cx, |bar, cx| bar.set_and_apply(filters, window, cx));
    }

    fn filter_cell(
        &mut self,
        row: usize,
        col: usize,
        keep: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let grid = self.grid.read(cx).delegate();
        let Some(column) = grid.names.get(col).cloned() else {
            return;
        };
        if row >= grid.rows.len() {
            return;
        }
        let value = grid.rows.row(row).value(col).map(String::from);
        let (op, value) = match (value, keep) {
            (None, true) => (FilterOp::IsNull, String::new()),
            (None, false) => (FilterOp::IsNotNull, String::new()),
            (Some(value), true) => (FilterOp::Eq, value),
            (Some(value), false) => (FilterOp::Ne, value),
        };
        self.show_filters = true;
        self.filter_bar.update(cx, |bar, cx| {
            bar.add(Some(column), op, &value, window, cx);
            bar.apply(cx);
        });
    }

    pub fn filter_by_value(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter_cell(row, col, true, window, cx);
    }

    pub fn filter_out_value(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter_cell(row, col, false, window, cx);
    }

    /// The table a cell's foreign key points to, and the filter that finds
    /// the row it points at: its label, relation and filters.
    pub fn reference_at(
        &self,
        row: usize,
        col: usize,
        cx: &App,
    ) -> Option<(String, Relation, Vec<Filter>)> {
        let StructureState::Loaded(structure) = &self.structure else {
            return None;
        };
        let grid = self.grid.read(cx).delegate();
        let column = grid.names.get(col)?;
        if row >= grid.rows.len() {
            return None;
        }
        let key = structure
            .foreign_keys
            .iter()
            .find(|key| key.columns.contains(column))?;
        let mut filters = Vec::new();
        for (from, to) in key.columns.iter().zip(&key.ref_columns) {
            // SQLite may leave the referenced column unnamed: the target's
            // primary key, which isn't known here.
            if to.is_empty() {
                return None;
            }
            let ix = grid.names.iter().position(|n| n == from)?;
            filters.push(match grid.rows.row(row).value(ix) {
                Some(value) => Filter {
                    column: to.clone(),
                    op: FilterOp::Eq,
                    value: value.to_string(),
                },
                None => Filter {
                    column: to.clone(),
                    op: FilterOp::IsNull,
                    value: String::new(),
                },
            });
        }
        let mut target = key.target();
        // A reference to a table in the same schema names it plainly.
        if target.schema.is_none() {
            target.schema = self.relation.schema.clone();
        }
        Some((target.display_name(), target, filters))
    }

    pub fn open_reference(
        &mut self,
        relation: Relation,
        filters: Vec<Filter>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(TableTabEvent::OpenReference { relation, filters });
    }

    fn set_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.view = view;
        match view {
            View::Structure => self.load_structure(cx),
            View::Definition => self.load_definition(window, cx),
            View::Diagram if self.diagram.is_none() => {
                let scope = DiagramScope::Around(self.relation.clone());
                let diagram = cx.new(|cx| {
                    Diagram::new(self.source.clone(), self.connection.clone(), scope, cx)
                });
                let subscription = cx.subscribe(&diagram, |_, _, event, cx| {
                    let DiagramEvent::OpenTable(relation) = event;
                    cx.emit(TableTabEvent::OpenReference {
                        relation: relation.clone(),
                        filters: Vec::new(),
                    });
                });
                self._subscriptions.push(subscription);
                self.diagram = Some(diagram);
            }
            View::Data | View::Diagram => {}
        }
        cx.notify();
    }

    fn load_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.definition, DefinitionState::NotLoaded) {
            return;
        }
        self.definition = DefinitionState::Loading;
        let relation = self.relation.clone();
        let (task, _) = self
            .connection
            .run(move |connection| connection.definition(&relation));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update_in(cx, |this, window, cx| {
                this.definition = match outcome {
                    Ok(text) => {
                        let language = if this.source.kind.is_sql() {
                            "sql"
                        } else {
                            "json"
                        };
                        let editor = cx.new(|cx| {
                            let mut editor = EditorState::new(window, cx)
                                .language(language)
                                .line_number(true)
                                .default_value(text);
                            editor.set_readonly(true, cx);
                            editor
                        });
                        DefinitionState::Loaded(editor)
                    }
                    Err(error) => DefinitionState::Failed(format!("{error:#}").into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the definition in a query tab, to change and run.
    fn edit_definition(&mut self, cx: &mut Context<Self>) {
        if let DefinitionState::Loaded(editor) = &self.definition {
            let text = editor.read(cx).value().to_string();
            cx.emit(TableTabEvent::OpenQuery(text));
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.change_count(cx) > 0 {
            self.set_error("Commit or discard your changes before reloading.", cx);
            return;
        }
        self.grid
            .update(cx, |grid, cx| grid.delegate_mut().reload(cx));
    }

    fn set_error(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        let error = error.into();
        self.grid.update(cx, |grid, cx| {
            grid.delegate_mut().error = Some(error);
            cx.notify();
        });
    }

    /// Opens the inline editor on a cell. A value cut short for display is
    /// fetched whole first, so the edit starts from all of it.
    pub fn start_edit(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // JSON doesn't fit on one line in a cell; it is edited in the panel,
        // or read there when it can't be edited.
        if self
            .panel_cell(row, col, cx)
            .is_some_and(|cell| cell.is_json())
        {
            return self.edit_in_panel(row, col, window, cx);
        }
        let grid = self.grid.read(cx).delegate();
        if !grid.is_editable() || row >= grid.rows.len() || grid.rows.row(row).deleted {
            return;
        }
        if grid.rows.row(row).is_cut(col) {
            self.with_whole_value(row, col, window, cx, move |tab, value, window, cx| {
                tab.open_editor(row, col, value, window, cx)
            });
            return;
        }
        let value = grid.rows.row(row).value(col).map(String::from);
        self.open_editor(row, col, value, window, cx);
    }

    /// Whether the value panel is showing: kept open, or open for an edit.
    fn panel_visible(&self, cx: &App) -> bool {
        self.panel_for_edit || Settings::global(cx).value_panel.open
    }

    /// A cell as the value panel shows it.
    fn panel_cell(&self, row: usize, col: usize, cx: &App) -> Option<Cell> {
        let grid = self.grid.read(cx).delegate();
        if row >= grid.rows.len() || col >= grid.names.len() {
            return None;
        }
        let name = &grid.names[col];
        let data_type = match &self.structure {
            StructureState::Loaded(structure) => structure
                .columns
                .iter()
                .find(|column| column.name == *name)
                .map(|column| SharedString::from(column.data_type.clone())),
            _ => None,
        };
        let values = grid.rows.row(row);
        Some(Cell {
            row,
            col,
            column: name.clone().into(),
            data_type,
            value: values.value(col).map(String::from),
            cut: values.is_cut(col),
            loadable: grid.row_key.is_some(),
            editable: grid.is_editable() && !values.deleted,
            edited: values.is_edited(col),
        })
    }

    /// A row as the value panel shows it in Row mode, edits included.
    fn panel_row(&self, row: usize, col: usize, cx: &App) -> Option<RowView> {
        let grid = self.grid.read(cx).delegate();
        if row >= grid.rows.len() {
            return None;
        }
        let cells = (0..grid.names.len())
            .map(|col| self.panel_cell(row, col, cx))
            .collect::<Option<Vec<_>>>()?;
        Some(RowView {
            row,
            col,
            cells,
            deleted: grid.rows.row(row).deleted,
        })
    }

    /// Keeps the value panel on the selected cell, or its row in Row mode.
    /// Rows loaded again aren't the rows anything typed in the panel was
    /// for, so that is dropped.
    fn sync_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.grid.read(cx).delegate().generation();
        if generation != self.panel_generation {
            self.panel_generation = generation;
            self.value_panel
                .update(cx, |panel, cx| panel.rows_moved(|_| None, cx));
        }
        if !self.panel_visible(cx) {
            return;
        }
        let selected = self.grid.read(cx).selected_cell();
        if self.value_panel.read(cx).wants_row(cx) {
            let row = selected.and_then(|(row, col)| self.panel_row(row, col, cx));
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
            self.focus(window, cx);
        }
        self.panel_for_edit = false;
        Settings::update(cx, |settings| settings.value_panel.open = open);
        cx.notify();
    }

    fn edit_selected_in_panel(
        &mut self,
        _: &EditCellInPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((row, col)) = self.grid.read(cx).selected_cell() {
            self.edit_in_panel(row, col, window, cx);
        }
    }

    /// Opens the value panel on a cell, to edit it when it can be edited and
    /// to read it otherwise. A value cut short is fetched whole first.
    pub fn edit_in_panel(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_edit(window, cx);
        let Some(cell) = self.panel_cell(row, col, cx) else {
            return;
        };
        if !self.panel_visible(cx) {
            self.panel_for_edit = true;
        }
        let fetch = cell.cut
            && cell.loadable
            && cell.editable
            && !self.value_panel.read(cx).has_whole(row, col);
        // A value cut short shows what there is while the rest loads.
        self.value_panel
            .update(cx, |panel, cx| panel.edit(cell, window, cx));
        if fetch {
            self.load_whole(row, col, true, window, cx);
        }
        cx.notify();
    }

    /// Fetches the whole of a cut value into the value panel.
    fn load_whole(
        &mut self,
        row: usize,
        col: usize,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_whole_value(row, col, window, cx, move |tab, value, window, cx| {
            let Some(cell) = tab.panel_cell(row, col, cx) else {
                return;
            };
            tab.value_panel.update(cx, |panel, cx| {
                panel.show_whole(cell, value, focus, window, cx)
            });
        });
    }

    fn on_panel_event(
        &mut self,
        _: &Entity<ValuePanel>,
        event: &ValuePanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ValuePanelEvent::Apply(edit) => {
                if edit.row < self.grid.read(cx).delegate().rows.len() {
                    self.set_value(edit.row, edit.col, edit.value.clone(), cx);
                }
                self.finish_panel_edit(window, cx);
            }
            ValuePanelEvent::Done => self.finish_panel_edit(window, cx),
            ValuePanelEvent::LoadWhole { row, col } => {
                self.load_whole(*row, *col, false, window, cx)
            }
            ValuePanelEvent::Close => {
                self.panel_for_edit = false;
                Settings::update(cx, |settings| settings.value_panel.open = false);
                self.focus(window, cx);
                cx.notify();
            }
            ValuePanelEvent::Select { row, col } => self
                .grid
                .update(cx, |grid, cx| grid.set_selected_cell(*row, *col, cx)),
            ValuePanelEvent::Open { row, col } => self.edit_in_panel(*row, *col, window, cx),
            ValuePanelEvent::Resync => self.sync_panel(window, cx),
        }
    }

    /// Back to the grid from the value panel, which closes again if it was
    /// only open for the edit.
    fn finish_panel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel_for_edit = false;
        self.focus(window, cx);
        cx.notify();
    }

    /// Fetches a cut value whole from the server, by the row's primary key,
    /// then hands it to `then`.
    fn with_whole_value(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Option<String>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let grid = self.grid.read(cx).delegate();
        let key = match &grid.row_key {
            // The id alone finds it; the other values only guard edits.
            Some(RowKey::RowId(id)) => grid
                .rows
                .key_of(row, &grid.names, &RowKey::RowId(id.clone()))
                .map(|mut key| {
                    key.truncate(1);
                    key
                }),
            Some(key) => grid.rows.key_of(row, &grid.names, key),
            None => Err(anyhow::anyhow!(
                "This value was cut short, and without a key the whole of it can't be found."
            )),
        };
        let key = match key {
            Ok(key) => key,
            Err(error) => return self.set_error(format!("{error:#}"), cx),
        };
        let column = grid.names[col].clone();
        let relation = self.relation.clone();
        let (task, _) = self
            .connection
            .run(move |connection| connection.fetch_value(&relation, &key, &column));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update_in(cx, |this, window, cx| match outcome {
                Ok(value) => then(this, value, window, cx),
                Err(error) => this.set_error(format!("{error:#}"), cx),
            })
        })
        .detach();
    }

    fn open_editor(
        &mut self,
        row: usize,
        col: usize,
        value: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_edit(window, cx);

        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(if value.is_none() { "NULL" } else { "" })
                .default_value(value.unwrap_or_default())
        });
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.commit_edit(window, cx);
                    this.focus(window, cx);
                }
                InputEvent::Blur => this.commit_edit(window, cx),
                _ => {}
            }),
        ];
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.grid.update(cx, |grid, cx| {
            grid.delegate_mut().editing = Some(CellEdit {
                row,
                col,
                input,
                _subscriptions: subscriptions,
            });
            cx.notify();
        });
    }

    /// Keeps what was typed in the open cell editor as a pending edit.
    fn commit_edit(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self
            .grid
            .update(cx, |grid, _| grid.delegate_mut().editing.take())
        else {
            return;
        };
        let text = edit.input.read(cx).value().to_string();
        let current = self
            .grid
            .read(cx)
            .delegate()
            .rows
            .row(edit.row)
            .value(edit.col)
            .map(String::from);
        // An empty editor on a NULL cell leaves it NULL; "Set empty string"
        // in the context menu is how to store ''.
        if current.is_none() && text.is_empty() {
            self.grid.update(cx, |_, cx| cx.notify());
            return;
        }
        self.set_value(edit.row, edit.col, Some(text), cx);
    }

    fn cancel_edit(&mut self, _: &CancelEdit, window: &mut Window, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            grid.delegate_mut().editing = None;
            cx.notify();
        });
        self.focus(window, cx);
    }

    fn commit_edit_and_move(
        &mut self,
        _: &CommitEditAndMove,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((row, col)) = self
            .grid
            .read(cx)
            .delegate()
            .editing
            .as_ref()
            .map(|edit| (edit.row, edit.col))
        else {
            return;
        };
        self.commit_edit(window, cx);
        self.focus(window, cx);
        let width = self.grid.read(cx).delegate().names.len();
        if col + 1 < width {
            self.grid
                .update(cx, |grid, cx| grid.set_selected_cell(row, col + 1, cx));
        }
    }

    fn edit_selected(&mut self, _: &EditCell, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((row, col)) = self.grid.read(cx).selected_cell() {
            self.start_edit(row, col, window, cx);
        }
    }

    pub fn set_value(
        &mut self,
        row: usize,
        col: usize,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.flashes += 1;
        let count = self.flashes;
        self.grid.update(cx, |grid, cx| {
            let grid = grid.delegate_mut();
            grid.rows.set(row, col, value);
            grid.flash = Some((row, col, count));
            cx.notify();
        });
        // Once it has played, so a cell scrolled away and back doesn't
        // light up again.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion::FLASH).await;
            this.update(cx, |this, cx| {
                this.grid.update(cx, |grid, _| {
                    let grid = grid.delegate_mut();
                    if grid.flash.is_some_and(|(_, _, shown)| shown == count) {
                        grid.flash = None;
                    }
                })
            })
            .ok();
        })
        .detach();
        self.pin(cx);
    }

    pub fn toggle_delete(&mut self, row: usize, cx: &mut Context<Self>) {
        let removed = {
            let rows = &self.grid.read(cx).delegate().rows;
            row < rows.len() && rows.row(row).origin == Origin::Added
        };
        self.grid.update(cx, |grid, cx| {
            grid.delegate_mut().editing = None;
            grid.delegate_mut().rows.toggle_delete(row);
            cx.notify();
        });
        // An added row is dropped, not marked, and the rows after it move up.
        if removed {
            self.value_panel.update(cx, |panel, cx| {
                panel.rows_moved(
                    |r| match r.cmp(&row) {
                        std::cmp::Ordering::Less => Some(r),
                        std::cmp::Ordering::Equal => None,
                        std::cmp::Ordering::Greater => Some(r - 1),
                    },
                    cx,
                )
            });
        }
        self.pin(cx);
    }

    pub fn duplicate_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            let key = grid.delegate().generated_columns();
            let copy = grid.delegate_mut().rows.duplicate(row, &key);
            grid.scroll_to_row(copy, cx);
            cx.notify();
        });
        self.pin(cx);
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.grid.update(cx, |grid, cx| {
            let row = grid.delegate_mut().rows.add();
            grid.scroll_to_row(row, cx);
            cx.notify();
            row
        });
        self.pin(cx);
        // Start typing in the first column that isn't generated by the key.
        let key = self.grid.read(cx).delegate().generated_columns();
        let width = self.grid.read(cx).delegate().names.len();
        if let Some(col) = (0..width)
            .find(|c| !key.contains(c))
            .or((width > 0).then_some(0))
        {
            self.start_edit(row, col, window, cx);
        }
    }

    /// Copies a cell's value, fetching it whole if it was cut for display.
    pub fn copy_value(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let grid = self.grid.read(cx).delegate();
        if row < grid.rows.len() && grid.rows.row(row).is_cut(col) {
            self.with_whole_value(row, col, window, cx, |_, value, _, cx| {
                let text = value.unwrap_or_else(|| "NULL".into());
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            });
            return;
        }
        let text = grid.value_text(row, col);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub fn copy_row_as(&mut self, row: usize, format: Format, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        let target = Target {
            kind: self.source.kind,
            relation: self.relation.clone(),
        };
        let text = export::to_text(format, &grid.names, &[grid.row_values(row)], Some(target));
        match text {
            Ok(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Err(error) => self.set_error(format!("{error:#}"), cx),
        }
    }

    /// Writes every row that meets the filters, in the grid's order, to a
    /// file the user picks.
    fn export(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let name = export::suggested_name(&self.relation.name, format);
        let path = cx.prompt_for_new_path(&export::export_dir(), Some(&name));
        let request = self.grid.read(cx).delegate().page_request(cx);
        let connection = self.connection.clone();
        let relation = self.relation.clone();
        // Ordered by its row id, an export loads it too, and leaves it out.
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            this.update(cx, |this, cx| {
                this.busy = Some("Exporting…".into());
                cx.notify();
            })
            .ok();
            let file = path.clone();
            let outcome = connection
                .run(move |connection| {
                    export::export_relation(connection, &relation, request, format, &file)
                })
                .0
                .await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match outcome {
                    Ok(rows) => window.push_notification(
                        format!(
                            "Exported {rows} row{} to {}",
                            if rows == 1 { "" } else { "s" },
                            path.display()
                        ),
                        cx,
                    ),
                    Err(error) => this.set_error(format!("Export failed: {error:#}"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Reads a CSV file whose header names the table's columns and inserts
    /// its rows, a batch per transaction; on a connection that confirms
    /// writes, once the user says so.
    fn import_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.change_count(cx) > 0 {
            self.set_error("Commit or discard your changes before importing.", cx);
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        let columns = match &self.structure {
            StructureState::Loaded(structure) => {
                structure.columns.iter().map(|c| c.name.clone()).collect()
            }
            _ => self.grid.read(cx).delegate().names.clone(),
        };
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let read = cx
                .background_executor()
                .spawn(async move { export::CsvImport::read(&path, &columns) })
                .await;
            this.update_in(cx, |this, window, cx| match read {
                Ok(import) if import.rows.is_empty() => {
                    this.set_error("The CSV file has no rows.", cx)
                }
                Ok(import) => {
                    let count = import.rows.len();
                    if this.source.safety == Safety::Confirm {
                        let tab = cx.weak_entity();
                        let import = std::rc::Rc::new(import);
                        super::safety::confirm(
                            format!(
                                "Import {count} rows into {} on {}?",
                                this.relation.display_name(),
                                this.source.name
                            ),
                            "This connection asks before anything that writes.".into(),
                            "Import",
                            window,
                            cx,
                            move |window, cx| {
                                tab.update(cx, |tab, cx| tab.insert_rows(&import, window, cx))
                                    .ok();
                            },
                        );
                    } else {
                        this.insert_rows(&import, window, cx);
                    }
                }
                Err(error) => this.set_error(format!("Import failed: {error:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn insert_rows(
        &mut self,
        import: &export::CsvImport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let batches: Vec<Vec<RowChange>> = import.batches(500).collect();
        let total = import.rows.len();
        let relation = self.relation.clone();
        self.busy = Some(format!("Importing {total} rows…").into());
        cx.notify();
        let (task, _) = self.connection.run(move |connection| {
            let mut done = 0;
            for batch in &batches {
                connection
                    .apply_changes(&relation, batch)
                    .with_context(|| format!("after {done} rows were imported"))?;
                done += batch.len();
            }
            anyhow::Ok(done)
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match outcome {
                    Ok(rows) => {
                        window.push_notification(format!("Imported {rows} rows"), cx);
                        this.grid
                            .update(cx, |grid, cx| grid.delegate_mut().reload(cx));
                    }
                    Err(error) => this.set_error(format!("Import failed: {error:#}"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn copy_row(&mut self, row: usize, _: usize, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.grid.read(cx).delegate().row_tsv(row);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub fn discard(&mut self, cx: &mut Context<Self>) {
        self.grid.update(cx, |grid, cx| {
            let grid_delegate = grid.delegate_mut();
            grid_delegate.editing = None;
            grid_delegate.error = None;
            grid_delegate.rows.discard();
            cx.notify();
        });
        // Added rows are gone, and anything typed in the panel goes with the
        // rest.
        self.value_panel
            .update(cx, |panel, cx| panel.rows_moved(|_| None, cx));
    }

    /// Applies the pending edits in one transaction, then reloads; on a
    /// connection that confirms writes, once the user says so.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.commit_edit(window, cx);
        if let Some(edit) = self.value_panel.update(cx, |panel, cx| panel.take_edit(cx)) {
            self.set_value(edit.row, edit.col, edit.value, cx);
        }
        let count = self.change_count(cx);
        if count > 0 && self.source.safety == Safety::Confirm {
            let this = cx.weak_entity();
            super::safety::confirm(
                format!(
                    "Commit {count} change{} to {} on {}?",
                    if count == 1 { "" } else { "s" },
                    self.relation.display_name(),
                    self.source.name
                ),
                "This connection asks before anything that writes.".into(),
                "Commit",
                window,
                cx,
                move |_, cx| {
                    this.update(cx, |this, cx| this.apply_pending(cx)).ok();
                },
            );
            return;
        }
        self.apply_pending(cx);
    }

    fn apply_pending(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        if grid.rows.change_count() == 0 {
            return;
        }
        let Some(row_key) = grid.row_key.clone() else {
            return self.set_error("This table has no key to find its rows by.", cx);
        };
        let changes = match grid.rows.changes(&grid.names, &row_key) {
            Ok(changes) => changes,
            Err(error) => return self.set_error(format!("{error:#}"), cx),
        };
        self.committing = true;
        cx.notify();

        let relation = self.relation.clone();
        let (task, _) = self
            .connection
            .run(move |connection| connection.apply_changes(&relation, &changes));
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            this.update(cx, |this, cx| {
                this.committing = false;
                match outcome {
                    Ok(_) => this
                        .grid
                        .update(cx, |grid, cx| grid.delegate_mut().reload(cx)),
                    Err(error) => this.set_error(format!("{error:#}"), cx),
                }
                cx.notify();
            })
        })
        .detach();
    }

    pub fn is_busy(&self, cx: &App) -> bool {
        self.committing || self.busy.is_some() || self.grid.read(cx).delegate().is_loading()
    }

    /// What the status bar says about this tab.
    pub fn status_line(&self, cx: &App) -> SharedString {
        let grid = self.grid.read(cx).delegate();
        if self.committing {
            return "Committing…".into();
        }
        if let Some(busy) = &self.busy {
            return busy.clone();
        }
        if grid.is_loading() && grid.rows.len() == 0 {
            return "Loading…".into();
        }
        let loaded = grid.rows.loaded_len();
        let more = if grid.has_more_rows() {
            ", more…"
        } else {
            ""
        };
        let filtered = if grid.filters.is_empty() && grid.condition.is_none() {
            ""
        } else {
            " (filtered)"
        };
        format!(
            "{loaded} {} loaded{filtered}{more} · {}",
            if loaded == 1 { "row" } else { "rows" },
            format_elapsed(grid.elapsed)
        )
        .into()
    }
}

impl EventEmitter<PanelEvent> for TableTab {}

impl Focusable for TableTab {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.grid.read(cx).focus_handle(cx)
    }
}

impl BasePanel for TableTab {
    fn panel_name(&self) -> &'static str {
        "table"
    }

    /// Pending edits keep the tab open; the pending bar says so.
    fn closable(&self, cx: &App) -> bool {
        self.change_count(cx) == 0
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            note_active(cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new(self.panel_name());
        state.info = PanelInfo::panel(serde_json::json!({
            "schema": self.relation.schema,
            "name": self.relation.name,
            "view": self.relation.kind == RelationKind::View,
            "preview": self.preview,
            "connection": self.source.id,
        }));
        state
    }
}

impl Panel for TableTab {
    // No plain name: the tab bar shows a name when there is one, and the
    // title, with its icon, state and connection dot, only when there isn't.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let icon = crate::assets::relation_icon(self.relation.kind);
        let busy = self.is_busy(cx);
        let dirty = self.change_count(cx) > 0;
        h_flex()
            .gap_1p5()
            .child(tab_icon(icon, busy, cx))
            .children(source_dot(&self.source, cx))
            .child(
                div()
                    .when(self.preview, |this| this.italic())
                    .child(self.tab_title()),
            )
            .when(dirty, |this| {
                this.child(div().size_2().rounded_full().bg(theme.warning))
            })
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for TableTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel_visible = self.panel_visible(cx);
        let grid_area = (self.view == View::Data).then(|| {
            let table = div()
                .relative()
                .size_full()
                .child(
                    DataTable::new(&self.grid)
                        .stripe(true)
                        .bordered(false)
                        .with_size(Settings::appearance(cx).table_size()),
                )
                .child(zoom::layer(Zoom::Table));
            value_panel::beside(table, &self.value_panel, panel_visible, window, cx)
        });
        let changes = self.change_count(cx);
        if changes > 0 {
            self.pending_shown = changes;
        }
        let pending = Presence::new(
            ElementId::from(("pending-bar", cx.entity_id().as_u64() as usize)),
            changes > 0,
        )
        .transition(motion::eased(motion::ENTER))
        .sample(window, cx);
        let theme = cx.theme();
        let grid = self.grid.read(cx).delegate();
        let error = grid.error.clone();
        let editable = grid.is_editable();
        let row_key = grid.row_key.clone();
        let names = grid.names.clone();
        let loaded = matches!(self.structure, StructureState::Loaded(_));
        let read_only_reason = match (&self.relation.kind, &row_key) {
            _ if self.source.safety == Safety::ReadOnly => Some("Read-only connection"),
            (RelationKind::View, _) => Some("Views are read-only"),
            (RelationKind::Table, None) if loaded => Some("Read-only: no key"),
            _ => None,
        };
        let key_picker = (self.relation.kind == RelationKind::Table
            && self.view == View::Data
            && self.source.safety != Safety::ReadOnly
            && keyless_edits(self.source.kind))
        .then(|| row_key.clone())
        .flatten()
        .filter(|key| {
            matches!(
                key,
                RowKey::Chosen(_) | RowKey::RowId(_) | RowKey::AllColumns
            )
        })
        .map(|key| key_picker(key, names, cx.weak_entity()));
        let unique_key = match (&row_key, self.view) {
            (Some(RowKey::Unique { index, .. }), View::Data) => Some(index.clone()),
            _ => None,
        };
        let this = cx.weak_entity();

        let toolbar = h_flex()
            .h(ui_px(42.))
            .px_3()
            .gap_2()
            .justify_between()
            .border_b_1()
            .border_color(theme.border)
            .child(view_toggle(
                self.view,
                self.relation.kind == RelationKind::Table && self.source.kind.is_sql(),
                this,
                cx,
            ))
            .child(
                h_flex()
                    .gap_1()
                    .when_some(unique_key, |this, index| {
                        this.child(
                            div()
                                .id("unique-key")
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .px_2()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(
                                            component::Icon::new(assets::IconName::KeyRound)
                                                .xsmall(),
                                        )
                                        .child(index.clone()),
                                )
                                .tooltip(move |window, cx| {
                                    component::tooltip::Tooltip::new(format!(
                                        "No primary key; rows are found by the unique index {index}"
                                    ))
                                    .build(window, cx)
                                }),
                        )
                    })
                    .children(key_picker)
                    .when_some(read_only_reason, |this, reason| {
                        this.child(
                            h_flex()
                                .gap_1()
                                .px_2()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(component::Icon::new(assets::IconName::Lock).xsmall())
                                .child(reason),
                        )
                    })
                    .when(
                        self.view == View::Data && self.relation.kind.has_rows(),
                        |this| {
                            let active = self.filter_bar.read(cx).is_active();
                            this.child(
                                Button::new("filter")
                                    .ghost()
                                    .xsmall()
                                    .icon(assets::IconName::Funnel)
                                    .label(if active { "Filtered" } else { "Filter" })
                                    .selected(self.show_filters || active)
                                    .tooltip(format!("Filter rows  {}", shortcut("F")))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_filters(&ToggleFilters, window, cx)
                                    })),
                            )
                        },
                    )
                    .when(
                        self.view == View::Data && self.relation.kind.has_rows(),
                        |this| {
                            let tab = cx.weak_entity();
                            this.child(
                                Button::new("export")
                                    .ghost()
                                    .xsmall()
                                    .icon(assets::IconName::Download)
                                    .label("Export")
                                    .tooltip("Save the rows that match the filter to a file")
                                    .dropdown_menu(move |menu, _, _| {
                                        Format::ALL.into_iter().fold(menu, |menu, format| {
                                            let tab = tab.clone();
                                            menu.item(PopupMenuItem::new(format.label()).on_click(
                                                move |_, window, cx| {
                                                    tab.update(cx, |tab, cx| {
                                                        tab.export(format, window, cx)
                                                    })
                                                    .ok();
                                                },
                                            ))
                                        })
                                    }),
                            )
                        },
                    )
                    .when(editable && self.view == View::Data, |this| {
                        this.child(
                            Button::new("import")
                                .ghost()
                                .xsmall()
                                .icon(assets::IconName::Upload)
                                .label("Import CSV")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.import_csv(window, cx)),
                                ),
                        )
                    })
                    .when(editable && self.view == View::Data, |this| {
                        this.child(
                            Button::new("add-row")
                                .ghost()
                                .xsmall()
                                .icon(assets::IconName::Plus)
                                .label("Add row")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.add_row(window, cx)),
                                ),
                        )
                    })
                    .when(
                        self.view == View::Definition
                            && matches!(self.definition, DefinitionState::Loaded(_)),
                        |this| {
                            this.child(
                                Button::new("edit-definition")
                                    .ghost()
                                    .xsmall()
                                    .icon(assets::IconName::SquareTerminal)
                                    .label("Open in a query tab")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.edit_definition(cx)),
                                    ),
                            )
                        },
                    )
                    .when(
                        self.view == View::Data && self.relation.kind.has_rows(),
                        |this| {
                            this.child(
                                Button::new("value-panel")
                                    .ghost()
                                    .xsmall()
                                    .icon(assets::IconName::PanelRight)
                                    .selected(panel_visible)
                                    .tooltip(format!("Value panel  {}", shortcut("I")))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_value_panel(&ToggleValuePanel, window, cx)
                                    })),
                            )
                        },
                    )
                    .child(
                        Button::new("reload")
                            .ghost()
                            .xsmall()
                            .icon(assets::IconName::RefreshCw)
                            .tooltip("Reload rows")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            );

        let body = match self.view {
            View::Data => v_flex()
                .flex_1()
                .when(self.show_filters, |this| {
                    this.child(motion::enter(
                        div().child(self.filter_bar.clone()),
                        "filter-bar",
                    ))
                })
                .when_some(error, |this, error| this.child(error_banner(error, cx)))
                .child(div().flex_1().min_h_0().children(grid_area))
                // It slides up from the bottom edge, and back down once
                // nothing is pending, still saying what it last counted.
                .when(pending.should_render(), |this| {
                    this.child(
                        div()
                            .flex_none()
                            .overflow_hidden()
                            .h(ui_px(40. * pending.progress))
                            .opacity(pending.progress)
                            .child(self.render_pending_bar(self.pending_shown, cx)),
                    )
                })
                .into_any_element(),
            View::Definition => match &self.definition {
                DefinitionState::Loaded(editor) => v_flex()
                    .flex_1()
                    .child(div().flex_1().child({
                        let appearance = Settings::appearance(cx);
                        Editor::new(editor)
                            .size_full()
                            .bordered(false)
                            .font_family(appearance.editor_font_family(cx))
                            .text_size(appearance.editor_text_size())
                            .line_height(relative(appearance.editor_line_height()))
                    }))
                    .into_any_element(),
                DefinitionState::Failed(error) => v_flex()
                    .flex_1()
                    .child(error_banner(error.clone(), cx))
                    .into_any_element(),
                DefinitionState::NotLoaded | DefinitionState::Loading => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Loading definition…")
                    .into_any_element(),
            },
            View::Diagram => match &self.diagram {
                Some(diagram) => div().flex_1().child(diagram.clone()).into_any_element(),
                None => div().flex_1().into_any_element(),
            },
            View::Structure => match &self.structure {
                StructureState::Loaded(structure) => div()
                    .flex_1()
                    .child(render_structure(structure, cx))
                    .into_any_element(),
                StructureState::Failed(error) => v_flex()
                    .flex_1()
                    .child(error_banner(error.clone(), cx))
                    .into_any_element(),
                StructureState::NotLoaded | StructureState::Loading => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Loading structure…")
                    .into_any_element(),
            },
        };

        v_flex()
            .size_full()
            .key_context("TableTab")
            .on_action(cx.listener(Self::toggle_filters))
            .on_action(cx.listener(Self::edit_selected))
            .on_action(cx.listener(Self::cancel_edit))
            .on_action(cx.listener(Self::commit_edit_and_move))
            .on_action(cx.listener(Self::toggle_value_panel))
            .on_action(cx.listener(Self::edit_selected_in_panel))
            .child(toolbar)
            .child(motion::fade_in(
                v_flex().flex_1().min_h_0().child(body),
                ("view", self.view as usize),
            ))
    }
}

/// The Data | Structure switch: segments sized in rems, so they keep their
/// room around the text at any UI scale, which the stock tab bar's fixed
/// pixel heights don't.
fn view_toggle(
    current: View,
    diagram: bool,
    tab: WeakEntity<TableTab>,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let segment = |view: View, label: &'static str| {
        let selected = view == current;
        let tab = tab.clone();
        div()
            .id(label)
            .px(ui_px(12.))
            .py(ui_px(3.))
            .rounded(theme.radius)
            .line_height(relative(1.25))
            .when(selected, |this| {
                this.bg(theme.background)
                    .text_color(theme.tab_active_foreground)
                    .shadow_xs()
            })
            .when(!selected, |this| {
                this.text_color(theme.muted_foreground)
                    .cursor_pointer()
                    .hover(|this| this.text_color(theme.foreground))
                    .on_click(move |_, window, cx| {
                        tab.update(cx, |tab, cx| tab.set_view(view, window, cx))
                            .ok();
                    })
            })
            .child(label)
    };
    h_flex()
        .p(ui_px(3.))
        .gap(ui_px(2.))
        .rounded(theme.radius + ui_px(3.).to_pixels(theme.font_size))
        .bg(theme.tab_bar_segmented)
        .text_xs()
        .child(segment(View::Data, "Data"))
        .child(segment(View::Structure, "Structure"))
        .child(segment(View::Definition, "Definition"))
        .when(diagram, |this| {
            this.child(segment(View::Diagram, "Diagram"))
        })
}

impl TableTab {
    fn render_pending_bar(&self, changes: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .h(ui_px(40.))
            .px_3()
            .gap_2()
            .justify_between()
            .border_t_1()
            .border_color(theme.warning.opacity(0.4))
            .bg(theme.warning.opacity(0.08))
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(div().size_2().rounded_full().bg(theme.warning))
                    .child(format!(
                        "{changes} pending change{} · commit or discard to close the tab",
                        if changes == 1 { "" } else { "s" }
                    )),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("discard")
                            .ghost()
                            .small()
                            .label("Discard")
                            .disabled(self.committing)
                            .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
                    )
                    .child(
                        Button::new("commit")
                            .primary()
                            .small()
                            .label(format!("Commit  {}", shortcut("S")))
                            .loading(self.committing)
                            .on_click(cx.listener(|this, _, window, cx| this.commit(window, cx))),
                    ),
            )
    }
}

/// Whether the engine can edit a table that has no key of its own, by a
/// row id or every column, so the user may choose key columns instead.
fn keyless_edits(kind: crate::db::DriverKind) -> bool {
    let info = kind.info();
    info.row_id.is_some() || info.edit_by_all_columns
}

/// The toolbar's say in how rows of a table without a key are found: by
/// the engine's row id, by every column, or by columns chosen here, which
/// are remembered for the table.
fn key_picker(key: RowKey, columns: Vec<String>, tab: WeakEntity<TableTab>) -> impl IntoElement {
    let (label, tooltip): (SharedString, &'static str) = match &key {
        RowKey::Chosen(columns) => (
            format!("Key: {}", columns.join(", ")).into(),
            "Rows are found by the columns you chose. A commit that finds more than one row is undone.",
        ),
        RowKey::RowId(id) => (
            format!("Rows found by {id}").into(),
            "No primary key, so rows are found by the database's own row id and checked against their values. Choose key columns instead if you prefer.",
        ),
        _ => (
            "Rows found by all columns".into(),
            "No primary key, so rows are found by every column that can be compared, and one of identical rows is changed. Rows that can't be told apart are refused; choose key columns to tell them apart.",
        ),
    };
    let chosen = match &key {
        RowKey::Chosen(columns) => columns.clone(),
        _ => Vec::new(),
    };
    Button::new("row-key")
        .ghost()
        .xsmall()
        .icon(assets::IconName::KeyRound)
        .label(label)
        .tooltip(tooltip)
        .dropdown_menu(move |menu, _, _| {
            let menu =
                columns
                    .iter()
                    .fold(menu.label("Find rows by these columns"), |menu, column| {
                        let tab = tab.clone();
                        let name = column.clone();
                        menu.item(
                            PopupMenuItem::new(column.clone())
                                .checked(chosen.contains(column))
                                .on_click(move |_, _, cx| {
                                    let name = name.clone();
                                    tab.update(cx, |tab, cx| tab.toggle_key_column(name, cx))
                                        .ok();
                                }),
                        )
                    });
            if chosen.is_empty() {
                return menu;
            }
            let tab = tab.clone();
            menu.separator()
                .item(
                    PopupMenuItem::new("Clear the chosen key").on_click(move |_, _, cx| {
                        tab.update(cx, |tab, cx| tab.choose_key(Vec::new(), cx))
                            .ok();
                    }),
                )
        })
}
