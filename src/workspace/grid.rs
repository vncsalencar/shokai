//! The grid of a table tab: rows loaded a page at a time, sorted on the
//! server, with edits shown in place until they are committed.

use std::time::Duration;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, Size, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::edits::{EditableRows, Origin};
use super::export::Format;
use super::motion;
use super::results::{FontScaledColumns, cell_text, fit_columns, header_text};
use super::table_tab::TableTab;
use crate::db::{Filter, PageRequest, ROW_ID_COLUMN, Relation, RowKey, SortDirection};
use crate::session::{Job, Pool};
use crate::settings::Settings;

/// Rows fetched per page.
pub const PAGE_SIZE: u64 = 200;

/// How strongly an edited cell is tinted.
const EDITED: f32 = 0.22;

/// The cell being edited, and the input it is edited in.
pub struct CellEdit {
    pub row: usize,
    pub col: usize,
    pub input: Entity<InputState>,
    pub _subscriptions: Vec<Subscription>,
}

pub struct DataGrid {
    connection: Pool,
    relation: Relation,
    tab: WeakEntity<TableTab>,
    pub names: Vec<String>,
    columns: Vec<Column>,
    pub rows: EditableRows,
    order_by: Option<(String, SortDirection)>,
    /// What the filter bar applied.
    pub filters: Vec<Filter>,
    pub condition: Option<String>,
    has_more: bool,
    loading: bool,
    /// Bumped on every reload, so pages of an earlier load are dropped.
    generation: u64,
    /// The page being loaded, called off when a reload makes it pointless
    /// or the tab closes.
    inflight: Job,
    /// How rows are found again for edits, once the structure has loaded
    /// and the relation turned out to be a table. `None` leaves it
    /// read-only.
    pub row_key: Option<RowKey>,
    /// The connection refuses writes, so nothing can be edited.
    pub read_only: bool,
    pub editing: Option<CellEdit>,
    /// A cell just changed, lit up for a moment: its row, column, and a
    /// count that tells one change from the next.
    pub flash: Option<(usize, usize, usize)>,
    pub elapsed: Duration,
    pub error: Option<SharedString>,
}

impl DataGrid {
    pub fn new(connection: Pool, relation: Relation, tab: WeakEntity<TableTab>) -> Self {
        Self {
            connection,
            relation,
            tab,
            names: Vec::new(),
            columns: Vec::new(),
            rows: EditableRows::new(0),
            order_by: None,
            filters: Vec::new(),
            condition: None,
            has_more: true,
            loading: false,
            generation: 0,
            inflight: Job::default(),
            row_key: None,
            read_only: false,
            editing: None,
            flash: None,
            elapsed: Duration::ZERO,
            error: None,
        }
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn has_more_rows(&self) -> bool {
        self.has_more
    }

    /// Changes with every reload, so rows held by index can be known stale.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The key's column indices, for a key made of columns that are all
    /// loaded.
    pub fn key_columns(&self) -> Option<Vec<usize>> {
        let key = self
            .row_key
            .as_ref()?
            .columns()
            .filter(|key| !key.is_empty())?;
        key.iter()
            .map(|name| self.names.iter().position(|n| n == name))
            .collect()
    }

    /// The columns the database fills in for a new row, which a duplicated
    /// row leaves out: a real key's, since its values must differ anyway.
    pub fn generated_columns(&self) -> Vec<usize> {
        match &self.row_key {
            Some(RowKey::Primary(_) | RowKey::Unique { .. }) => {
                self.key_columns().unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    pub fn is_editable(&self) -> bool {
        !self.read_only
            && match &self.row_key {
                Some(RowKey::RowId(_) | RowKey::AllColumns) => true,
                Some(_) => self.key_columns().is_some(),
                None => false,
            }
    }

    /// The engine's row id, when pages carry it.
    fn row_id(&self) -> Option<&str> {
        match &self.row_key {
            Some(RowKey::RowId(id)) => Some(id),
            _ => None,
        }
    }

    /// Drops what is loaded, edits included, and fetches the first page.
    /// A page still loading for the last load is called off.
    pub fn reload(&mut self, cx: &mut Context<TableState<Self>>) {
        self.inflight.abandon();
        self.generation += 1;
        self.loading = false;
        self.has_more = true;
        self.editing = None;
        self.error = None;
        self.rows = EditableRows::new(self.names.len());
        self.fetch(cx);
    }

    fn fetch(&mut self, cx: &mut Context<TableState<Self>>) {
        if self.loading || !self.has_more {
            return;
        }
        self.loading = true;
        cx.notify();

        let generation = self.generation;
        let offset = self.rows.loaded_len() as u64;
        let mut request = self.page_request(cx);
        request.offset = offset;
        // Past the first page, start after the last row's key when the order
        // allows it, so a deep page costs the server what the first did.
        if offset > 0 && request.can_seek() {
            request.after = match self.row_id() {
                Some(_) => self.rows.last_row_id().map(|id| vec![id]),
                None => self
                    .key_columns()
                    .and_then(|columns| self.rows.last_loaded(&columns)),
            };
        }
        let row_ids = request.row_id.is_some();
        let relation = self.relation.clone();
        let (task, job) = self
            .connection
            .run(move |connection| connection.fetch_page(&relation, &request));
        self.inflight = job;
        cx.spawn(async move |table, cx| {
            let outcome = task.await;
            table.update(cx, |table, cx| {
                let grid = table.delegate_mut();
                if grid.generation != generation {
                    return;
                }
                grid.loading = false;
                match outcome {
                    Ok(mut page) => {
                        grid.has_more = page.rows.len() as u64 == PAGE_SIZE;
                        grid.elapsed = page.elapsed;
                        // The row id came last; it isn't shown.
                        let row_ids =
                            row_ids && page.columns.last().is_some_and(|c| c == ROW_ID_COLUMN);
                        if row_ids {
                            page.columns.pop();
                        }
                        if offset == 0 {
                            grid.names = page.columns;
                            grid.rows = EditableRows::new(grid.names.len());
                            grid.rows.append_loaded(page.rows, row_ids);
                            let shown: Vec<_> = (0..grid.rows.loaded_len())
                                .map(|ix| {
                                    (0..grid.names.len())
                                        .map(|col| grid.rows.row(ix).original(col))
                                        .collect::<crate::db::Row>()
                                })
                                .collect();
                            grid.columns = fit_columns(&grid.names, &shown, cx);
                            grid.mark_sorted_column();
                            table.refresh(cx);
                        } else {
                            grid.rows.append_loaded(page.rows, row_ids);
                        }
                    }
                    Err(error) => {
                        grid.has_more = false;
                        grid.error = Some(format!("{error:#}").into());
                    }
                }
                cx.notify();
            })
        })
        .detach();
    }

    /// Shows the server-side sort on its column header, since refreshing the
    /// table rebuilds the headers from `column`.
    fn mark_sorted_column(&mut self) {
        for (column, name) in self.columns.iter_mut().zip(&self.names) {
            let sort = match &self.order_by {
                Some((sorted, SortDirection::Ascending)) if sorted == name => ColumnSort::Ascending,
                Some((sorted, SortDirection::Descending)) if sorted == name => {
                    ColumnSort::Descending
                }
                _ => ColumnSort::Default,
            };
            *column = column.clone().sort(sort);
        }
    }

    /// The text of a cell, or nothing for a row the grid doesn't have: the
    /// table can ask for one between a reload and the page that follows it.
    pub fn value_text(&self, row: usize, col: usize) -> String {
        if row >= self.rows.len() || col >= self.names.len() {
            return String::new();
        }
        self.rows.row(row).value(col).unwrap_or("NULL").to_string()
    }

    /// What a page of the grid asks for, from its first row: its order,
    /// key and filters. Pages follow a unique key, or the engine's row id,
    /// which is loaded with each row when edits go by it.
    pub fn page_request(&self, cx: &App) -> PageRequest {
        let (key, row_id) = match &self.row_key {
            Some(RowKey::RowId(id)) => (vec![id.clone()], Some(id.clone())),
            Some(key) if key.is_unique() => (key.columns().unwrap_or_default().to_vec(), None),
            _ => (Vec::new(), None),
        };
        PageRequest {
            offset: 0,
            limit: PAGE_SIZE,
            order_by: self.order_by.clone(),
            key,
            after: None,
            cell_bytes: Settings::result_limits(cx).cell_bytes,
            filters: self.filters.clone(),
            condition: self.condition.clone(),
            row_id,
        }
    }

    /// A row's values as they show, edits included.
    pub fn row_values(&self, row: usize) -> Vec<Option<String>> {
        if row >= self.rows.len() {
            return Vec::new();
        }
        (0..self.names.len())
            .map(|col| self.rows.row(row).value(col).map(String::from))
            .collect()
    }

    pub fn row_tsv(&self, row: usize) -> String {
        (0..self.names.len())
            .map(|col| self.value_text(row, col))
            .collect::<Vec<_>>()
            .join("\t")
    }

    fn cell_menu(
        tab: WeakEntity<TableTab>,
        editable: bool,
        row: usize,
        col: usize,
        menu: PopupMenu,
        cx: &App,
    ) -> PopupMenu {
        let reference = tab
            .upgrade()
            .and_then(|tab| tab.read(cx).reference_at(row, col, cx));
        let item = |label: &'static str,
                    action: fn(
            &mut TableTab,
            usize,
            usize,
            &mut Window,
            &mut Context<TableTab>,
        )| {
            let tab = tab.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                tab.update(cx, |tab, cx| action(tab, row, col, window, cx))
                    .ok();
            })
        };
        let menu = menu
            .item(item("Copy value", TableTab::copy_value))
            .item(item("Open in value panel", TableTab::edit_in_panel))
            .item(item("Copy row as TSV", TableTab::copy_row))
            .item(item("Copy row as CSV", |tab, row, _, _, cx| {
                tab.copy_row_as(row, Format::Csv, cx)
            }))
            .item(item("Copy row as JSON", |tab, row, _, _, cx| {
                tab.copy_row_as(row, Format::Json, cx)
            }))
            .item(item("Copy row as INSERT", |tab, row, _, _, cx| {
                tab.copy_row_as(row, Format::Insert, cx)
            }))
            .separator()
            .item(item("Filter by this value", TableTab::filter_by_value))
            .item(item("Filter out this value", TableTab::filter_out_value));
        let menu = match reference {
            Some((label, relation, filters)) => {
                let tab = tab.clone();
                menu.item(
                    PopupMenuItem::new(format!("Open referenced row in {label}")).on_click(
                        move |_, _, cx| {
                            let (relation, filters) = (relation.clone(), filters.clone());
                            tab.update(cx, |tab, cx| tab.open_reference(relation, filters, cx))
                                .ok();
                        },
                    ),
                )
            }
            None => menu,
        };
        if !editable {
            return menu;
        }
        menu.separator()
            .item(item("Edit", TableTab::start_edit))
            .item(item("Set NULL", |tab, row, col, _, cx| {
                tab.set_value(row, col, None, cx)
            }))
            .item(item("Set empty string", |tab, row, col, _, cx| {
                tab.set_value(row, col, Some(String::new()), cx)
            }))
            .separator()
            .item(item("Duplicate row", |tab, row, _, _, cx| {
                tab.duplicate_row(row, cx)
            }))
            .item(item("Delete row", |tab, row, _, _, cx| {
                tab.toggle_delete(row, cx)
            }))
    }
}

/// A closed tab's page stops loading.
impl Drop for DataGrid {
    fn drop(&mut self) {
        self.inflight.abandon();
    }
}

impl FontScaledColumns for DataGrid {
    fn columns_mut(&mut self) -> &mut Vec<Column> {
        &mut self.columns
    }
}

impl TableDelegate for DataGrid {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        header_text(self.columns[col_ix].name.clone(), cx)
    }

    /// Sorts on the server, since only part of the table is loaded. Pending
    /// edits would be lost by the reload, so sorting waits for them.
    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if self.rows.change_count() > 0 {
            self.error = Some("Commit or discard your changes before sorting.".into());
            cx.notify();
            return;
        }
        let name = self.names[col_ix].clone();
        self.order_by = match sort {
            ColumnSort::Ascending => Some((name, SortDirection::Ascending)),
            ColumnSort::Descending => Some((name, SortDirection::Descending)),
            ColumnSort::Default => None,
        };
        self.reload(cx);
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        if row_ix >= self.rows.len() {
            return div().id(("row", row_ix));
        }
        let theme = cx.theme();
        let row = self.rows.row(row_ix);
        div()
            .id(("row", row_ix))
            .when(row.deleted, |this| this.bg(theme.danger.opacity(0.14)))
            .when(row.origin == Origin::Added, |this| {
                this.bg(theme.success.opacity(0.14))
            })
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if row_ix >= self.rows.len() || col_ix >= self.names.len() {
            return div().into_any_element();
        }
        if let Some(edit) = &self.editing
            && edit.row == row_ix
            && edit.col == col_ix
        {
            return div()
                .key_context("CellEditor")
                .size_full()
                .flex()
                .items_center()
                .child(
                    Input::new(&edit.input)
                        .with_size(Size::XSmall)
                        .appearance(false)
                        .font_family(Settings::appearance(cx).table_font_family(cx))
                        .text_size(Settings::appearance(cx).table_text_size()),
                )
                .into_any_element();
        }

        let theme = cx.theme();
        let row = self.rows.row(row_ix);
        let edited = row.is_edited(col_ix);
        let tab = self.tab.clone();
        let editable = self.is_editable();
        let text = cell_text(row.value(col_ix), cx)
            .when(edited, |this| {
                this.px_1().mx(px(-4.)).bg(theme.warning.opacity(EDITED))
            })
            .when(row.deleted, |this| {
                this.line_through().text_color(theme.danger)
            });
        // A cell just edited lights up, then settles to how edited cells look.
        let text = match self.flash {
            Some((row, col, count)) if edited && (row, col) == (row_ix, col_ix) => {
                let warning = theme.warning;
                text.with_animation(
                    ("cell-flash", count),
                    Animation::new(motion::FLASH).with_easing(motion::ease_out_cubic),
                    move |this, delta| this.bg(warning.opacity(0.6 + (EDITED - 0.6) * delta)),
                )
                .into_any_element()
            }
            _ => text.into_any_element(),
        };
        div()
            .id(("cell", row_ix * 4096 + col_ix))
            .size_full()
            .child(text)
            .context_menu(move |menu, _, cx| {
                Self::cell_menu(tab.clone(), editable, row_ix, col_ix, menu, cx)
            })
            .into_any_element()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        h_flex()
            .size_full()
            .justify_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child("No rows")
    }

    fn loading(&self, _: &App) -> bool {
        self.loading && self.rows.len() == 0
    }

    fn has_more(&self, _: &App) -> bool {
        self.has_more && !self.loading
    }

    fn load_more_threshold(&self) -> usize {
        50
    }

    fn load_more(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        self.fetch(cx);
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        self.value_text(row_ix, col_ix)
    }
}
