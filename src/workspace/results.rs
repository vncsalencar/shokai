//! The grid that shows a query's result set, and the cell helpers it shares
//! with the table grid.

use std::time::{Duration, Instant};

use futures_channel::mpsc::UnboundedSender;
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::*;

use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};

use super::export::{self, Format};
use super::value_panel::{Cell, RowView};
use crate::db::{Limits, QueryResult, Row, RowSink};
use crate::settings::Settings;

/// Each column's width in pixels, sized to its header and its first rows,
/// within reason.
pub fn column_widths(names: &[String], rows: &[Row], cx: &App) -> Vec<f32> {
    let char_width = Settings::appearance(cx).table_char_width();
    names
        .iter()
        .enumerate()
        .map(|(ix, name)| {
            let widest = rows
                .iter()
                .take(200)
                .filter_map(|row| row.get(ix).map(|v| v.chars().take(60).count()))
                .max()
                .unwrap_or(4)
                .max(name.chars().count() + 2);
            (widest as f32 * char_width + 24.).clamp(72., 420.)
        })
        .collect()
}

/// Columns sized to their content.
pub fn fit_columns(names: &[String], rows: &[Row], cx: &App) -> Vec<Column> {
    column_widths(names, rows, cx)
        .into_iter()
        .zip(names)
        .enumerate()
        .map(|(ix, (width, name))| {
            Column::new(SharedString::from(format!("{ix}")), name.clone())
                .width(px(width))
                .sortable()
        })
        .collect()
}

/// A table delegate whose column widths can follow the table font.
pub trait FontScaledColumns {
    fn columns_mut(&mut self) -> &mut Vec<Column>;
}

/// Keeps a table's column widths in step with the table font size, so a
/// zoom or a new size in Preferences doesn't leave the text cut off. Call
/// it while building the table's state.
pub fn follow_table_font<D: TableDelegate + FontScaledColumns>(cx: &mut Context<TableState<D>>) {
    let mut size = Settings::appearance(cx).table_font_size;
    cx.observe_global::<Settings>(move |table, cx| {
        let now = Settings::appearance(cx).table_font_size;
        if now == size {
            return;
        }
        let ratio = now / size;
        size = now;
        for column in table.delegate_mut().columns_mut() {
            column.width *= ratio;
        }
        table.refresh(cx);
        cx.notify();
    })
    .detach();
}

/// A column's name in the grid header: the table font's size, centred in
/// the row, which is sized from that font, so it fits at any zoom or scale.
pub fn header_text(name: SharedString, cx: &App) -> Div {
    h_flex()
        .size_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(Settings::appearance(cx).table_text_size())
        .line_height(relative(1.))
        .child(name)
}

/// The element for a value in a grid cell: the table font, one line, and
/// NULL in muted italics.
pub fn cell_text(value: Option<&str>, cx: &App) -> Div {
    let appearance = Settings::appearance(cx);
    let cell = h_flex()
        .size_full()
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .font_family(appearance.table_font_family(cx))
        .text_size(appearance.table_text_size());
    match value {
        Some(value) => cell.child(single_line(value)),
        None => cell
            .italic()
            .text_color(cx.theme().muted_foreground.opacity(0.7))
            .child("NULL"),
    }
}

/// A value with line breaks shown on one line, the way a grid cell should.
fn single_line(value: &str) -> SharedString {
    if value.contains(['\n', '\r']) {
        value.replace(['\n', '\r'], "↵").into()
    } else {
        SharedString::from(value.to_string())
    }
}

pub struct ResultsDelegate {
    names: Vec<String>,
    columns: Vec<Column>,
    rows: Vec<Row>,
    /// Whether the columns have been sized to rows yet, rather than only to
    /// their names.
    fitted: bool,
}

impl ResultsDelegate {
    pub fn new() -> Self {
        Self {
            names: Vec::new(),
            columns: Vec::new(),
            rows: Vec::new(),
            fitted: false,
        }
    }

    pub fn set_result(&mut self, result: QueryResult, cx: &App) {
        self.columns = fit_columns(&result.columns, &result.rows, cx);
        self.names = result.columns;
        self.rows = result.rows;
        self.fitted = true;
    }

    /// Starts a result whose rows are still arriving.
    pub fn begin(&mut self, names: Vec<String>, cx: &App) {
        self.columns = fit_columns(&names, &[], cx);
        self.names = names;
        self.rows.clear();
        self.fitted = false;
    }

    /// Adds rows that arrived. Returns whether the columns changed, which
    /// the table only picks up on a refresh: the first rows size them.
    pub fn append(&mut self, rows: Vec<Row>, cx: &App) -> bool {
        self.rows.extend(rows);
        if self.fitted || self.rows.is_empty() {
            return false;
        }
        self.columns = fit_columns(&self.names, &self.rows, cx);
        self.fitted = true;
        true
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// A cell as the value panel shows it, or nothing for a cell the result
    /// doesn't have. Never editable: a result has nowhere to write back to.
    pub fn panel_cell(&self, row: usize, col: usize) -> Option<Cell> {
        let values = self.rows.get(row)?;
        if col >= values.len() {
            return None;
        }
        Some(Cell {
            row,
            col,
            column: self.names.get(col)?.clone().into(),
            data_type: None,
            value: values.get(col).map(String::from),
            cut: values.is_cut(col),
            loadable: false,
            editable: false,
            edited: false,
        })
    }

    /// A row as the value panel shows it in Row mode.
    pub fn panel_row(&self, row: usize, col: usize) -> Option<RowView> {
        let cells = (0..self.names.len())
            .map(|col| self.panel_cell(row, col))
            .collect::<Option<Vec<_>>>()?;
        Some(RowView {
            row,
            col,
            cells,
            deleted: false,
        })
    }

    /// The result's rows as text, for export.
    pub fn rows_as_text(&self, rows: std::ops::Range<usize>) -> Vec<Vec<Option<String>>> {
        self.rows[rows.start.min(self.rows.len())..rows.end.min(self.rows.len())]
            .iter()
            .map(Row::to_vec)
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    pub fn clear(&mut self) {
        self.names.clear();
        self.columns.clear();
        self.rows.clear();
    }
}

impl FontScaledColumns for ResultsDelegate {
    fn columns_mut(&mut self) -> &mut Vec<Column> {
        &mut self.columns
    }
}

impl TableDelegate for ResultsDelegate {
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

    /// Sorts what has been fetched. NULLs sort first, numbers numerically.
    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) {
        if sort == ColumnSort::Default {
            return;
        }
        self.rows.sort_by(|a, b| {
            let ordering = match (a.get(col_ix), b.get(col_ix)) {
                (Some(a), Some(b)) => match (a.parse::<f64>(), b.parse::<f64>()) {
                    (Ok(a), Ok(b)) => a.total_cmp(&b),
                    _ => a.cmp(b),
                },
                (a, b) => a.is_some().cmp(&b.is_some()),
            };
            if sort == ColumnSort::Descending {
                ordering.reverse()
            } else {
                ordering
            }
        });
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let value = self.rows.get(row_ix).and_then(|row| row.get(col_ix));
        let copied = value.unwrap_or("NULL").to_string();
        let names = self.names.clone();
        let row = self.rows_as_text(row_ix..row_ix + 1);
        div()
            .id(("result-cell", row_ix * 4096 + col_ix))
            .size_full()
            .child(cell_text(value, cx))
            .context_menu(move |menu, _, _| {
                let copy = |label: &'static str, text: String| {
                    PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                    })
                };
                let as_text =
                    |format| export::to_text(format, &names, &row, None).unwrap_or_default();
                menu.item(copy("Copy value", copied.clone()))
                    .item(copy("Copy row as TSV", as_text(Format::Tsv)))
                    .item(copy("Copy row as CSV", as_text(Format::Csv)))
                    .item(copy("Copy row as JSON", as_text(Format::Json)))
                    .item(copy("Copy row as Markdown", as_text(Format::Markdown)))
            })
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        match self.rows.get(row_ix) {
            Some(row) if col_ix < row.len() => row.get(col_ix).unwrap_or("NULL").to_string(),
            _ => String::new(),
        }
    }
}

/// What a running query has produced since the last batch.
pub enum Batch {
    /// A statement returned rows, with these columns; a new result begins.
    Columns(Vec<String>),
    Rows(Vec<Row>),
    /// A statement changed rows and returned none.
    Affected(u64),
}

/// Forwards a query's results to the UI in batches as they arrive, keeping
/// each result within `limits`.
pub struct ForwardRows {
    sender: UnboundedSender<Batch>,
    pending: Vec<Row>,
    last_sent: Instant,
    /// Rows in the current result, sent or pending, and their size.
    kept: usize,
    bytes: usize,
    limits: Limits,
    started: bool,
    pub truncated: bool,
}

/// Rows held back before a batch goes out, and the longest they wait. Few
/// enough that the first rows appear at once, many enough that a large
/// result doesn't redraw the grid for every row.
const BATCH_ROWS: usize = 2_000;
const BATCH_WAIT: Duration = Duration::from_millis(60);

impl ForwardRows {
    pub fn new(sender: UnboundedSender<Batch>, limits: Limits) -> Self {
        Self {
            sender,
            pending: Vec::new(),
            last_sent: Instant::now(),
            kept: 0,
            bytes: 0,
            limits,
            started: false,
            truncated: false,
        }
    }

    /// Sends whatever is held back.
    pub fn flush(&mut self) {
        if !self.pending.is_empty() {
            let rows = std::mem::take(&mut self.pending);
            let _ = self.sender.unbounded_send(Batch::Rows(rows));
        }
        self.last_sent = Instant::now();
    }
}

impl RowSink for ForwardRows {
    fn cell_limit(&self) -> usize {
        self.limits.cell_bytes
    }

    fn columns(&mut self, columns: Vec<String>) {
        self.flush();
        self.started = true;
        self.kept = 0;
        self.bytes = 0;
        self.truncated = false;
        let _ = self.sender.unbounded_send(Batch::Columns(columns));
    }

    fn row(&mut self, row: Row) -> bool {
        if !self.limits.fits(self.kept, self.bytes, &row) {
            self.truncated = true;
            return false;
        }
        self.kept += 1;
        self.bytes += row.byte_len();
        self.pending.push(row);
        if self.pending.len() >= BATCH_ROWS || self.last_sent.elapsed() >= BATCH_WAIT {
            self.flush();
        }
        true
    }

    fn affected(&mut self, count: u64) {
        if !self.started {
            let _ = self.sender.unbounded_send(Batch::Affected(count));
        }
    }
}
