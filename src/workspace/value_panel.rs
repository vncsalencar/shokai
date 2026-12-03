//! The panel beside a grid that shows the selection in full: the selected
//! value in a code editor where JSON is highlighted, folded and checked, or
//! every column of the selected row. Table tabs edit through it, and JSON
//! values always do; query and notebook results only show.

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::base::motion::Presence;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::json_text::{self, JsonError, Layout};
use super::motion;
use super::{ApplyValue, CancelValue, shortcut};
use crate::settings::{PanelMode, Settings, ui_px};

const MIN_WIDTH: f32 = 240.;
const MAX_WIDTH: f32 = 1200.;
/// Characters a folded field shows, which is more than fits anyway.
const LINE_CHARS: usize = 300;
/// A value longer than this folds, to be expanded in place.
const LONG_CHARS: usize = 120;

/// A cell as the panel shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub row: usize,
    pub col: usize,
    pub column: SharedString,
    /// The column's type as the engine spells it, once the structure is in.
    pub data_type: Option<SharedString>,
    pub value: Option<String>,
    /// Only the start of the value was loaded.
    pub cut: bool,
    /// The whole of a cut value can be fetched, by the row's key.
    pub loadable: bool,
    pub editable: bool,
    /// Changed in the grid and not yet committed.
    pub edited: bool,
}

/// A row as the panel shows it in Row mode: each of its cells, and which
/// one the grid has selected.
#[derive(Clone, Debug, PartialEq)]
pub struct RowView {
    pub row: usize,
    pub col: usize,
    pub cells: Vec<Cell>,
    /// Marked to be deleted by the next commit.
    pub deleted: bool,
}

/// A field of the row, as text worked out once a row.
struct FieldText {
    /// One line, cut to fit: what a folded field shows.
    line: SharedString,
    /// The whole value laid out to read, for a value too long or tall for
    /// one line; JSON spread out.
    full: Option<SharedString>,
}

impl FieldText {
    fn of(cell: &Cell) -> Self {
        let Some(value) = cell.value.as_deref() else {
            return Self {
                line: "NULL".into(),
                full: None,
            };
        };
        let line: String = value
            .chars()
            .take(LINE_CHARS)
            .map(|c| if matches!(c, '\n' | '\r') { '↵' } else { c })
            .collect();
        let full = if !cell.cut && json_text::is_document(value) {
            json_text::reformat(value, Layout::Pretty).ok()
        } else if value.contains('\n') || value.chars().nth(LONG_CHARS).is_some() {
            Some(value.to_string())
        } else {
            None
        };
        Self {
            line: line.into(),
            full: full.map(Into::into),
        }
    }
}

impl Cell {
    /// The column holds JSON by its type, so the database takes nothing else.
    fn declared_json(&self) -> bool {
        self.data_type.as_deref().is_some_and(is_json_type)
    }

    /// Whether the value is JSON: by its column's type, or as an object or
    /// array. A value cut short can only be judged by how it starts.
    pub fn is_json(&self) -> bool {
        self.declared_json()
            || self.value.as_deref().is_some_and(|value| {
                if self.cut {
                    value.trim_start().starts_with(['{', '['])
                } else {
                    json_text::is_document(value)
                }
            })
    }
}

/// Postgres's `json` and `jsonb`, MySQL's and SQLite's `json`, and
/// ClickHouse's `JSON`, also with its parameters.
pub fn is_json_type(data_type: &str) -> bool {
    let data_type = data_type.trim().to_ascii_lowercase();
    matches!(data_type.as_str(), "json" | "jsonb") || data_type.starts_with("json(")
}

/// What applying an edit stores.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub row: usize,
    pub col: usize,
    pub value: Option<String>,
}

pub enum ValuePanelEvent {
    Apply(Edit),
    /// Done with the panel for now, edited or not: the grid takes focus.
    Done,
    /// The whole of a cut value is wanted.
    LoadWhole {
        row: usize,
        col: usize,
    },
    Close,
    /// A field of the row was clicked: select its cell in the grid.
    Select {
        row: usize,
        col: usize,
    },
    /// A field of the row was double-clicked: open its cell in Value mode,
    /// to edit where it can be edited.
    Open {
        row: usize,
        col: usize,
    },
    /// The panel wants showing again, since what it should show changed.
    Resync,
}

impl EventEmitter<ValuePanelEvent> for ValuePanel {}

pub struct ValuePanel {
    editor: Entity<EditorState>,
    cell: Option<Cell>,
    /// Worked out once a cell, since it reads the whole value.
    json: bool,
    /// What the editor was given, so a change can be told from a look.
    baseline: String,
    dirty: bool,
    /// Where the text stops being JSON, while it is meant to be JSON.
    error: Option<JsonError>,
    /// The cell whose whole value was fetched into the panel; the grid only
    /// has its start, which mustn't replace it.
    whole: Option<(usize, usize)>,
    /// Long lines wrap; the editor doesn't say whether they do.
    wrap: bool,
    /// The width while the panel is being dragged wider or narrower,
    /// until it is saved.
    dragged_width: Option<f32>,
    save_width: Option<Task<()>>,
    /// The row Row mode shows, and its fields as text.
    row: Option<RowView>,
    fields: Vec<FieldText>,
    /// Fields expanded in Row mode, by column name, so moving to another
    /// row keeps them open.
    expanded: HashSet<SharedString>,
    /// A value opened to edit or read from Row mode, shown in Value mode
    /// until that is done.
    opened: bool,
    _subscriptions: Vec<Subscription>,
}

impl ValuePanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .line_number(true)
                .soft_wrap(true)
        });
        let subscriptions = vec![cx.subscribe(&editor, |this, _, event, cx| match event {
            InputEvent::Change => this.on_change(cx),
            // Clicking away from a value opened from Row mode, with nothing
            // changed, goes back to the row.
            InputEvent::Blur if this.opened && !this.dirty => {
                this.opened = false;
                cx.emit(ValuePanelEvent::Resync);
                cx.notify();
            }
            _ => {}
        })];
        Self {
            editor,
            cell: None,
            json: false,
            baseline: String::new(),
            dirty: false,
            error: None,
            whole: None,
            wrap: true,
            dragged_width: None,
            save_width: None,
            row: None,
            fields: Vec::new(),
            expanded: HashSet::new(),
            opened: false,
            _subscriptions: subscriptions,
        }
    }

    /// Whether the panel shows a whole row, rather than one value, so the
    /// grid should hand it rows.
    pub fn wants_row(&self, cx: &App) -> bool {
        Settings::global(cx).value_panel.mode == PanelMode::Row && !self.opened && !self.dirty
    }

    /// Shows a row in Row mode, or nothing.
    pub fn show_row(&mut self, row: Option<RowView>, cx: &mut Context<Self>) {
        if self.row == row {
            return;
        }
        self.fields = row
            .as_ref()
            .map(|row| row.cells.iter().map(FieldText::of).collect())
            .unwrap_or_default();
        self.row = row;
        cx.notify();
    }

    fn set_mode(&mut self, mode: PanelMode, cx: &mut Context<Self>) {
        self.opened = false;
        Settings::update(cx, |settings| settings.value_panel.mode = mode);
        cx.emit(ValuePanelEvent::Resync);
        cx.notify();
    }

    fn toggle_field(&mut self, column: SharedString, cx: &mut Context<Self>) {
        if !self.expanded.remove(&column) {
            self.expanded.insert(column);
        }
        cx.notify();
    }

    /// Shows a cell, or nothing. Changes not yet applied keep the panel on
    /// their cell instead.
    pub fn show(&mut self, cell: Option<Cell>, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty || self.cell == cell {
            return;
        }
        if let Some(cell) = &cell
            && cell.cut
            && self.whole == Some((cell.row, cell.col))
        {
            return;
        }
        self.load(cell, window, cx);
    }

    /// Shows a cell and puts the cursor in it. Changes not yet applied to
    /// another cell are kept, and that cell gets the cursor instead.
    pub fn edit(&mut self, cell: Cell, window: &mut Window, cx: &mut Context<Self>) {
        self.opened = true;
        self.show(Some(cell), window, cx);
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
    }

    /// Shows the whole of a value whose start the grid has.
    pub fn show_whole(
        &mut self,
        mut cell: Cell,
        value: Option<String>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dirty {
            return;
        }
        cell.value = value;
        cell.cut = false;
        self.whole = Some((cell.row, cell.col));
        self.load(Some(cell), window, cx);
        if focus {
            self.opened = true;
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// Follows the cell to where `moved` says its row now is, or with its
    /// row gone, drops it and anything typed in it. The next `show` loads
    /// whatever is selected then.
    pub fn rows_moved(&mut self, moved: impl Fn(usize) -> Option<usize>, cx: &mut Context<Self>) {
        // Row mode is shown again from the grid as it is now.
        self.row = None;
        self.fields.clear();
        cx.notify();
        let Some(cell) = &mut self.cell else {
            return;
        };
        match moved(cell.row) {
            Some(row) if row == cell.row => {}
            Some(row) => {
                cell.row = row;
                if let Some(whole) = &mut self.whole {
                    whole.0 = row;
                }
            }
            None => {
                self.cell = None;
                self.whole = None;
                self.dirty = false;
                self.error = None;
                self.opened = false;
            }
        }
    }

    pub fn has_whole(&self, row: usize, col: usize) -> bool {
        self.whole == Some((row, col))
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.editor.focus_handle(cx).contains_focused(window, cx)
    }

    /// The edit typed in the panel, taken as applied: what Apply stores,
    /// and what a commit includes before it runs. Nothing while the text
    /// isn't the JSON its column requires.
    pub fn take_edit(&mut self, cx: &mut Context<Self>) -> Option<Edit> {
        let cell = self.cell.as_ref()?;
        if !self.dirty || !cell.editable || (cell.declared_json() && self.error.is_some()) {
            return None;
        }
        let text = self.editor.read(cx).value().to_string();
        let value = stored_value(cell.value.as_deref(), &text, self.json);
        let edit = Edit {
            row: cell.row,
            col: cell.col,
            value,
        };
        self.baseline = text;
        self.dirty = false;
        cx.notify();
        Some(edit)
    }

    fn load(&mut self, cell: Option<Cell>, window: &mut Window, cx: &mut Context<Self>) {
        if cell
            .as_ref()
            .is_none_or(|cell| self.whole != Some((cell.row, cell.col)))
        {
            self.whole = None;
        }
        self.json = cell.as_ref().is_some_and(Cell::is_json);
        // One-line JSON is spread out to be read; applying lays it out the
        // way it was again.
        let text = match cell.as_ref().and_then(|cell| cell.value.as_deref()) {
            Some(value) if self.json && !cell.as_ref().is_some_and(|c| c.cut) => {
                if value.contains('\n') {
                    value.to_string()
                } else {
                    json_text::reformat(value, Layout::Pretty).unwrap_or_else(|_| value.to_string())
                }
            }
            Some(value) => value.to_string(),
            None => String::new(),
        };
        let null = cell.as_ref().is_some_and(|cell| cell.value.is_none());
        let readonly = cell.as_ref().is_none_or(|cell| !cell.editable || cell.cut);
        let json = self.json;
        self.editor.update(cx, |editor, cx| {
            editor.set_highlighter(if json { "json" } else { "text" }, cx);
            editor.set_placeholder(if null { "NULL" } else { "" }, window, cx);
            editor.set_readonly(readonly, cx);
            editor.set_value(text.clone(), window, cx);
        });
        self.baseline = text;
        self.cell = cell;
        self.dirty = false;
        self.error = None;
        cx.notify();
    }

    fn on_change(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        self.dirty = text.as_ref() != self.baseline;
        let null_kept =
            text.is_empty() && self.cell.as_ref().is_some_and(|cell| cell.value.is_none());
        self.error = if self.json && !null_kept {
            json_text::validate(&text).err()
        } else {
            None
        };
        cx.notify();
    }

    fn apply(&mut self, _: &ApplyValue, _: &mut Window, cx: &mut Context<Self>) {
        if self.dirty {
            if let Some(edit) = self.take_edit(cx) {
                self.opened = false;
                cx.emit(ValuePanelEvent::Apply(edit));
            }
            // Invalid JSON stays, with what's wrong with it on show.
            return;
        }
        self.opened = false;
        cx.emit(ValuePanelEvent::Done);
    }

    /// Puts back the value as it was, or with nothing changed, hands the
    /// cursor back to the grid.
    fn cancel(&mut self, _: &CancelValue, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty {
            self.revert(window, cx);
        }
        self.opened = false;
        cx.emit(ValuePanelEvent::Done);
    }

    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.baseline.clone();
        self.editor
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        self.dirty = false;
        self.error = None;
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty {
            self.revert(window, cx);
        }
        self.opened = false;
        cx.emit(ValuePanelEvent::Close);
    }

    fn set_null(&mut self, cx: &mut Context<Self>) {
        let Some(cell) = &self.cell else {
            return;
        };
        let edit = Edit {
            row: cell.row,
            col: cell.col,
            value: None,
        };
        self.dirty = false;
        self.opened = false;
        cx.emit(ValuePanelEvent::Apply(edit));
    }

    /// Lays the JSON out again. In an editable cell that's an edit, undone
    /// like one, though applying it stores nothing new; otherwise it only
    /// changes the view.
    fn lay_out(&mut self, layout: Layout, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        let Ok(text) = json_text::reformat(&text, layout) else {
            return;
        };
        let editable = self
            .cell
            .as_ref()
            .is_some_and(|cell| cell.editable && !cell.cut);
        if editable {
            self.editor
                .update(cx, |editor, cx| editor.replace_all(text, window, cx));
        } else {
            self.baseline = text.clone();
            self.editor
                .update(cx, |editor, cx| editor.set_value(text, window, cx));
        }
    }

    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        let wrap = self.wrap;
        self.editor
            .update(cx, |editor, cx| editor.set_soft_wrap(wrap, window, cx));
        cx.notify();
    }

    /// The width to draw at: the one being dragged to, or the saved one,
    /// which every panel shares.
    fn width(&self, cx: &App) -> Pixels {
        px(self
            .dragged_width
            .unwrap_or(Settings::global(cx).value_panel.width)
            .clamp(MIN_WIDTH, MAX_WIDTH))
    }

    /// Takes a new width from a drag, and saves it once the drag settles.
    fn resize(&mut self, width: Pixels, cx: &mut Context<Self>) {
        let width = f32::from(width).clamp(MIN_WIDTH, MAX_WIDTH);
        if self.dragged_width == Some(width) {
            return;
        }
        self.dragged_width = Some(width);
        cx.notify();
        self.save_width = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            cx.update(|cx| Settings::update(cx, |settings| settings.value_panel.width = width));
            this.update(cx, |this, _| this.dragged_width = None).ok();
        }));
    }
}

/// What an edit in the panel stores. JSON that is the same document as
/// before keeps the text it had, so spreading it out to read is no change;
/// JSON that did change goes back on one line when it was on one line, the
/// way the column held it.
fn stored_value(original: Option<&str>, text: &str, json: bool) -> Option<String> {
    // As in the grid, an empty editor leaves a NULL alone.
    if original.is_none() && text.is_empty() {
        return None;
    }
    if json && let Some(original) = original {
        if json_text::same_document(original, text) {
            return Some(original.to_string());
        }
        if !original.contains('\n')
            && let Ok(one_line) = json_text::reformat(text, json_text::one_line_layout(original))
        {
            return Some(one_line);
        }
    }
    Some(text.to_string())
}

/// The handle dragged to resize a panel, naming the panel.
#[derive(Clone)]
struct ResizeValuePanel(EntityId);

impl Render for ResizeValuePanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The grid with the panel beside it, sliding in and out as `visible`
/// changes.
pub fn beside(
    grid: impl IntoElement,
    panel: &Entity<ValuePanel>,
    visible: bool,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let id = panel.entity_id();
    let sample = Presence::new(
        ElementId::from(("value-panel", id.as_u64() as usize)),
        visible,
    )
    .transition(motion::eased(motion::SLIDE))
    .sample(window, cx);
    let width = panel.read(cx).width(cx);
    let theme = cx.theme();
    let resizing = panel.downgrade();
    h_flex()
        .size_full()
        .child(div().flex_1().min_w_0().h_full().child(grid))
        .when(sample.should_render(), |this| {
            this.child(
                div()
                    .flex_none()
                    .h_full()
                    .overflow_hidden()
                    .w(width * sample.progress)
                    .opacity(sample.progress)
                    .child(
                        div()
                            .relative()
                            .w(width)
                            .h_full()
                            .child(panel.clone())
                            .child(
                                div()
                                    .id(("value-panel-handle", id.as_u64() as usize))
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .bottom_0()
                                    .w(px(5.))
                                    .cursor_col_resize()
                                    // Pressing it mustn't also put the cursor in the editor.
                                    .occlude()
                                    .hover(|this| this.bg(theme.primary.opacity(0.35)))
                                    .on_drag(ResizeValuePanel(id), |drag, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.new(|_| drag.clone())
                                    }),
                            ),
                    ),
            )
        })
        .on_drag_move(move |event: &DragMoveEvent<ResizeValuePanel>, _, cx| {
            if event.drag(cx).0 != id {
                return;
            }
            let width = event.bounds.right() - event.event.position.x;
            resizing
                .update(cx, |panel, cx| panel.resize(width, cx))
                .ok();
        })
}

fn byte_size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

impl ValuePanel {
    /// The Value | Row switch at the head of the panel. It waits while a
    /// change hasn't been applied, which switching would hide.
    fn mode_switch(&self, row_mode: bool, cx: &mut Context<Self>) -> Div {
        let segment = |id: &'static str, label: &'static str, mode: PanelMode, selected: bool| {
            Button::new(id)
                .ghost()
                .xsmall()
                .label(label)
                .selected(selected)
                .disabled(self.dirty)
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
        };
        h_flex()
            .flex_none()
            .gap_0p5()
            .child(segment("mode-value", "Value", PanelMode::Value, !row_mode))
            .child(segment("mode-row", "Row", PanelMode::Row, row_mode))
    }

    fn header(&self) -> Div {
        h_flex().h(ui_px(34.)).pl_2().pr_2().gap_2().flex_none()
    }

    fn empty(&self, text: &'static str, cx: &App) -> Div {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .px_4()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(component::Icon::new(assets::IconName::PanelRight).large())
            .child(text)
    }

    /// Row mode: each column of the row, its name and type over its value.
    /// Values too long or tall for a line fold, and expand in place; a
    /// click selects the cell in the grid, a double click opens it.
    fn render_row(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(view) = &self.row else {
            return vec![
                self.empty("Select a cell to see its row", cx)
                    .into_any_element(),
            ];
        };
        let theme = cx.theme();
        let appearance = Settings::appearance(cx);
        let status = h_flex()
            .px_3()
            .py_1()
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_b_1()
            .border_color(theme.border)
            .child(format!("Row {}", view.row + 1))
            .child("·")
            .child(format!(
                "{} column{}",
                view.cells.len(),
                if view.cells.len() == 1 { "" } else { "s" }
            ))
            .when(view.deleted, |this| {
                this.child("·")
                    .child(div().text_color(theme.danger).child("Marked to delete"))
            });

        let fields = view.cells.iter().zip(&self.fields).map(|(cell, text)| {
            let (row, col) = (cell.row, cell.col);
            let selected = col == view.col;
            let expanded = text.full.is_some() && self.expanded.contains(&cell.column);
            let column = cell.column.clone();
            let value = |content: SharedString| {
                div()
                    .font_family(appearance.table_font_family(cx))
                    .text_size(appearance.table_text_size())
                    .when(cell.value.is_none(), |this| {
                        this.italic()
                            .text_color(theme.muted_foreground.opacity(0.7))
                    })
                    .when(cell.edited, |this| {
                        this.px_1().mx(px(-4.)).bg(theme.warning.opacity(0.22))
                    })
                    .when(view.deleted, |this| this.line_through())
                    .child(content)
            };
            v_flex()
                .id(("row-field", col))
                .px_3()
                .py_1p5()
                .gap_0p5()
                .relative()
                .border_b_1()
                .border_color(theme.border.opacity(0.6))
                // The selected cell's field, marked by a bar down its edge.
                .when(selected, |this| {
                    this.bg(theme.primary.opacity(0.07)).child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(px(2.))
                            .bg(theme.primary),
                    )
                })
                .cursor_pointer()
                .hover(|this| this.bg(theme.muted.opacity(0.5)))
                .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                    cx.emit(if event.click_count() >= 2 {
                        ValuePanelEvent::Open { row, col }
                    } else {
                        ValuePanelEvent::Select { row, col }
                    })
                }))
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .font_medium()
                                .text_color(if selected {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                })
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(cell.column.clone()),
                        )
                        .when_some(cell.data_type.clone(), |this, data_type| {
                            this.child(
                                div()
                                    .flex_shrink_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(theme.muted_foreground.opacity(0.8))
                                    .font_family(theme.mono_font_family.clone())
                                    .child(data_type),
                            )
                        })
                        .child(div().flex_1())
                        .when(cell.edited, |this| {
                            this.child(div().text_color(theme.warning).child("edited"))
                        })
                        .when(cell.cut, |this| {
                            this.child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child("partly loaded"),
                            )
                        })
                        .when(text.full.is_some(), |this| {
                            let column = column.clone();
                            this.child(
                                Button::new(("expand-field", col))
                                    .ghost()
                                    .xsmall()
                                    .icon(if expanded {
                                        assets::IconName::ChevronDown
                                    } else {
                                        assets::IconName::ChevronRight
                                    })
                                    .tooltip(if expanded { "Fold" } else { "Expand" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        // The field itself would take it as a selection.
                                        cx.stop_propagation();
                                        this.toggle_field(column.clone(), cx)
                                    })),
                            )
                        }),
                )
                .child(match text.full.clone().filter(|_| expanded) {
                    Some(full) => motion::enter(
                        value(full).whitespace_normal(),
                        ElementId::Name(format!("field-open-{col}").into()),
                    )
                    .into_any_element(),
                    None => value(text.line.clone())
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .into_any_element(),
                })
        });

        vec![
            status.into_any_element(),
            v_flex()
                .id("row-fields")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(fields)
                .into_any_element(),
        ]
    }
}

impl Render for ValuePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row_mode = self.wants_row(cx);
        let mode_switch = self.mode_switch(row_mode, cx);
        let theme = cx.theme();
        let appearance = Settings::appearance(cx);
        let close = Button::new("close")
            .ghost()
            .xsmall()
            .icon(assets::IconName::X)
            .tooltip(format!("Close  {}", shortcut("I")))
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)));
        let panel = v_flex()
            .size_full()
            .key_context("ValuePanel")
            .on_action(cx.listener(Self::apply))
            .on_action(cx.listener(Self::cancel))
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.background);

        if row_mode {
            let header = self
                .header()
                .justify_between()
                .border_b_1()
                .border_color(theme.border)
                .child(mode_switch)
                .child(close);
            let body = self.render_row(cx);
            return panel.child(header).children(body);
        }

        let Some(cell) = self.cell.clone() else {
            return panel
                .child(
                    self.header()
                        .justify_between()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(mode_switch)
                        .child(close),
                )
                .child(self.empty("Select a cell to see its value", cx));
        };

        let editable = cell.editable && !cell.cut;
        let valid = self.json && self.error.is_none();
        let header = self
            .header()
            .border_b_1()
            .border_color(theme.border)
            .child(mode_switch)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(cell.column.clone()),
                    )
                    .when_some(cell.data_type.clone(), |this, data_type| {
                        this.child(
                            div()
                                .text_xs()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(theme.muted_foreground)
                                .font_family(theme.mono_font_family.clone())
                                .child(data_type),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .when(valid && !cell.cut, |this| {
                        this.child(
                            Button::new("pretty")
                                .ghost()
                                .xsmall()
                                .icon(assets::IconName::Maximize2)
                                .tooltip("Format: a key or an item a line")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.lay_out(Layout::Pretty, window, cx)
                                })),
                        )
                        .child(
                            Button::new("compact")
                                .ghost()
                                .xsmall()
                                .icon(assets::IconName::Minimize2)
                                .tooltip("Compact: all on one line")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.lay_out(Layout::Compact, window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("wrap")
                            .ghost()
                            .xsmall()
                            .icon(assets::IconName::TextWrap)
                            .selected(self.wrap)
                            .tooltip("Wrap long lines")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_wrap(window, cx)),
                            ),
                    )
                    .child(close),
            );

        // The size of what would be stored, not of the text spread out to read.
        let text_len = if self.dirty {
            let text = self.editor.read(cx).value();
            stored_value(cell.value.as_deref(), &text, self.json).map_or(0, |value| value.len())
        } else {
            cell.value.as_ref().map_or(0, String::len)
        };
        let null = cell.value.is_none() && !self.dirty;
        let status = h_flex()
            .px_3()
            .py_1()
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_b_1()
            .border_color(theme.border)
            .child(format!("Row {}", cell.row + 1))
            .child("·")
            .child(if null {
                "NULL".to_string()
            } else {
                byte_size(text_len)
            })
            .when(self.json && !cell.cut, |this| {
                let (icon, color, label): (_, _, SharedString) = match &self.error {
                    None => (assets::IconName::CircleCheck, theme.success, "JSON".into()),
                    Some(_) if cell.declared_json() => (
                        assets::IconName::CircleAlert,
                        theme.danger,
                        "Not valid JSON".into(),
                    ),
                    Some(_) => (
                        assets::IconName::TriangleAlert,
                        theme.warning,
                        "Not valid JSON".into(),
                    ),
                };
                this.child("·").child(
                    h_flex()
                        .gap_1()
                        .text_color(color)
                        .child(component::Icon::new(icon).xsmall())
                        .child(label),
                )
            });

        let error = self.error.clone().filter(|_| self.json).map(|error| {
            let color = if cell.declared_json() {
                theme.danger
            } else {
                theme.warning
            };
            div()
                .px_3()
                .py_1()
                .text_xs()
                .bg(color.opacity(0.1))
                .text_color(color)
                .border_b_1()
                .border_color(color.opacity(0.3))
                .font_family(theme.mono_font_family.clone())
                .child(error.to_string())
        });
        // It shows once, as the text first stops being JSON; typing on doesn't
        // replay it.
        let error = error.map(|error| motion::enter(error, "json-error"));

        let cut = cell.cut.then(|| {
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .justify_between()
                .text_xs()
                .bg(theme.muted)
                .text_color(theme.muted_foreground)
                .border_b_1()
                .border_color(theme.border)
                .child(format!(
                    "Only the first {} was loaded.",
                    byte_size(cell.value.as_ref().map_or(0, String::len))
                ))
                .when(cell.loadable, |this| {
                    let (row, col) = (cell.row, cell.col);
                    this.child(
                        Button::new("load-whole")
                            .ghost()
                            .xsmall()
                            .label("Load all")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ValuePanelEvent::LoadWhole { row, col })
                            })),
                    )
                })
        });

        let editor = div().flex_1().min_h_0().child(
            Editor::new(&self.editor)
                .size_full()
                .bordered(false)
                .font_family(appearance.editor_font_family(cx))
                .text_size(appearance.editor_text_size())
                .line_height(relative(appearance.editor_line_height())),
        );

        let blocked = cell.declared_json() && self.error.is_some();
        let footer = editable.then(|| {
            h_flex()
                .px_2()
                .py_1p5()
                .gap_2()
                .justify_between()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    Button::new("set-null")
                        .ghost()
                        .xsmall()
                        .icon(assets::IconName::Ban)
                        .label("Set NULL")
                        .disabled(cell.value.is_none() && !self.dirty)
                        .on_click(cx.listener(|this, _, _, cx| this.set_null(cx))),
                )
                // The buttons rise in as the first change is typed.
                .child(if self.dirty {
                    let actions = h_flex()
                        .gap_1()
                        .child(
                            Button::new("cancel")
                                .ghost()
                                .xsmall()
                                .label("Cancel")
                                .tooltip("Esc")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel(&CancelValue, window, cx)
                                })),
                        )
                        .child(
                            Button::new("apply")
                                .primary()
                                .xsmall()
                                .label(format!("Apply  {}", shortcut("↵")))
                                .disabled(blocked)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.apply(&ApplyValue, window, cx)
                                })),
                        );
                    motion::enter(actions, "value-actions").into_any_element()
                } else {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("Edit, then {} to apply", shortcut("↵")))
                        .into_any_element()
                })
        });

        panel
            .child(header)
            .child(status)
            .children(cut)
            .children(error)
            .child(editor)
            .children(footer)
    }
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in GPUI's `test` over the standard one.
    use super::json_text::{self, Layout};
    use super::{is_json_type, stored_value};

    #[test]
    fn json_laid_out_again_is_no_change() {
        let original = r#"{"a": 1, "b": [1, 2]}"#;
        let pretty = json_text::reformat(original, Layout::Pretty).unwrap();
        assert_eq!(
            stored_value(Some(original), &pretty, true).as_deref(),
            Some(original)
        );
    }

    #[test]
    fn changed_json_goes_back_on_one_line() {
        let pretty = "{\n  \"a\": 2,\n  \"b\": [1, 2]\n}";
        assert_eq!(
            stored_value(Some(r#"{"a": 1, "b": [1, 2]}"#), pretty, true).as_deref(),
            Some(r#"{"a": 2, "b": [1, 2]}"#)
        );
        assert_eq!(
            stored_value(Some(r#"{"a":1}"#), "{\n  \"a\": 2\n}", true).as_deref(),
            Some(r#"{"a":2}"#)
        );
    }

    #[test]
    fn json_on_several_lines_is_kept_as_typed() {
        let original = "{\n    \"a\": 1\n}";
        let typed = "{\n    \"a\": 2\n}";
        assert_eq!(
            stored_value(Some(original), typed, true).as_deref(),
            Some(typed)
        );
    }

    #[test]
    fn invalid_json_and_plain_text_are_kept_as_typed() {
        assert_eq!(
            stored_value(Some(r#"{"a":1}"#), "{\"a\": ", true).as_deref(),
            Some("{\"a\": ")
        );
        assert_eq!(
            stored_value(Some("x"), "  y\n", false).as_deref(),
            Some("  y\n")
        );
    }

    #[test]
    fn an_empty_editor_leaves_null_alone() {
        assert_eq!(stored_value(None, "", true), None);
        assert_eq!(stored_value(Some("a"), "", false).as_deref(), Some(""));
        assert_eq!(
            stored_value(None, "[1, 2]", true).as_deref(),
            Some("[1, 2]")
        );
    }

    #[test]
    fn json_types() {
        for data_type in ["json", "JSONB", " jsonb ", "JSON(max_dynamic_paths=8)"] {
            assert!(is_json_type(data_type), "{data_type}");
        }
        for data_type in ["text", "jsonb[]", "character varying", "object | array"] {
            assert!(!is_json_type(data_type), "{data_type}");
        }
    }
}
