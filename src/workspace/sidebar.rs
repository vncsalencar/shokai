//! The left dock panel: the workspace's tables and views. A project lists
//! its connections, each with its schemas, each with its relations; a
//! single connection starts at its schemas. Schemas are only shown when a
//! connection has more than one. A filter searches everything, and the
//! arrow keys walk the tree.

use std::collections::HashSet;

use gpui_kit::base::motion::transition;
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, spinner::Spinner, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Source, motion};
use crate::db::{Relation, RelationKind};
use crate::settings::ui_px;

actions!(
    sidebar,
    [
        SelectPrev,
        SelectNext,
        Expand,
        Collapse,
        OpenSelected,
        PreviewSelected,
        FocusList
    ]
);

/// The key context of the list, and of the filter above it.
const LIST_CONTEXT: &str = "TablesList";
const FILTER_CONTEXT: &str = "TablesFilter";

pub fn init(cx: &mut App) {
    let list = Some(LIST_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("right", Expand, list),
        KeyBinding::new("left", Collapse, list),
        KeyBinding::new("enter", OpenSelected, list),
        KeyBinding::new("space", PreviewSelected, list),
        // From the filter, the arrow goes on into what it found.
        KeyBinding::new("down", FocusList, Some("TablesFilter > Input")),
    ]);
}

pub enum SidebarEvent {
    /// Open a relation of a connection; `pin` when the tab should stay
    /// rather than preview.
    Open {
        source: String,
        relation: Relation,
        pin: bool,
    },
    NewQuery(String),
    OpenNotebook(String),
    /// List a connection's relations again; also how a failed one retries.
    Reload(String),
    /// Take a connection out of the project.
    Remove(String),
    /// Open another database of the connection's server beside it.
    OpenDatabase(String),
    /// Open the diagram of a connection's tables, or of one schema's.
    OpenDiagram {
        source: String,
        schema: Option<String>,
    },
    AddConnection,
    /// Something was folded or unfolded, which the window remembers.
    FoldsChanged,
}

/// What is folded, as saved with the window.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Folds {
    /// What is unfolded: `source/<id>` and `schema/<id>/<name>`.
    #[serde(default)]
    open: Vec<String>,
    /// The connections whose default schema has been unfolded once.
    #[serde(default)]
    applied: Vec<String>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}
impl EventEmitter<PanelEvent> for Sidebar {}

/// Where a connection's relations stand.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Loading,
    Ready,
    Failed(SharedString),
}

/// A connection in the list, with what it has.
struct Entry {
    source: Source,
    status: Status,
    relations: Vec<Relation>,
}

impl Entry {
    /// Whether its relations span more than one schema, and so are grouped.
    fn grouped(&self) -> bool {
        let mut schemas = self.relations.iter().map(schema_key);
        match schemas.next() {
            Some(first) => schemas.any(|s| s != first),
            None => false,
        }
    }
}

/// A line of the list. `depth` is how far in it sits.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// A connection's heading, in a project.
    Source {
        src: usize,
        shown: usize,
        open: bool,
    },
    /// What a connection is doing instead of listing: connecting, or why
    /// it couldn't.
    Status {
        src: usize,
        depth: usize,
    },
    /// A schema's heading: how many of its relations are shown, and
    /// whether they are.
    Schema {
        src: usize,
        name: String,
        shown: usize,
        open: bool,
        depth: usize,
    },
    /// A heading for a schema's objects of one kind that aren't tables or
    /// views: its functions, sequences, procedures or triggers.
    Group {
        src: usize,
        schema: String,
        kind: RelationKind,
        shown: usize,
        open: bool,
        depth: usize,
    },
    Relation {
        src: usize,
        ix: usize,
        /// Whether a schema heading holds it, which drops the schema from
        /// its name.
        nested: bool,
        depth: usize,
    },
    AddConnection,
}

impl Row {
    fn depth(&self) -> usize {
        match self {
            Row::Source { .. } | Row::AddConnection => 0,
            Row::Status { depth, .. }
            | Row::Schema { depth, .. }
            | Row::Group { depth, .. }
            | Row::Relation { depth, .. } => *depth,
        }
    }
}

pub struct Sidebar {
    entries: Vec<Entry>,
    /// Whether connections get headings of their own: in a project, or
    /// with more than one.
    show_sources: bool,
    filter: Entity<InputState>,
    /// What the list shows, given the filter and what is unfolded.
    rows: Vec<Row>,
    /// What is unfolded: `source/<id>` and `schema/<id>/<name>`.
    open: HashSet<String>,
    /// The connections whose default schema has been unfolded once, so
    /// folding it sticks across reloads and restarts.
    defaults_applied: HashSet<String>,
    /// The row the arrow keys are on.
    cursor: Option<usize>,
    /// The relation shown in the active tab, highlighted in the list.
    active: Option<(String, Relation)>,
    focus_handle: FocusHandle,
    list_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Sidebar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter tables"));
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.rebuild(cx);
                    // The first match is where Enter or the arrow goes.
                    this.cursor = this.first_relation_row();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(row) = this.first_relation_row() {
                        this.cursor = Some(row);
                        this.open_row(row, true, window, cx);
                    }
                }
                _ => {}
            }),
        ];
        Self {
            entries: Vec::new(),
            show_sources: false,
            filter,
            rows: Vec::new(),
            open: HashSet::new(),
            defaults_applied: HashSet::new(),
            cursor: None,
            active: None,
            focus_handle: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    // ----- what the workspace tells it -----

    /// Adds a connection, unfolded if it is the first.
    pub fn add_source(
        &mut self,
        source: Source,
        status: Status,
        relations: Vec<Relation>,
        cx: &mut Context<Self>,
    ) {
        if self.entries.is_empty() {
            self.open.insert(source_key(&source.id));
        }
        self.entries.push(Entry {
            source,
            status,
            relations,
        });
        self.rebuild(cx);
        cx.notify();
    }

    /// Unfolds a connection, as one just added is, so what it has, or why
    /// it has nothing, is in view.
    pub fn unfold_source(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.open.insert(source_key(id)) {
            self.rebuild(cx);
            cx.emit(SidebarEvent::FoldsChanged);
            cx.notify();
        }
    }

    pub fn remove_source(&mut self, id: &str, cx: &mut Context<Self>) {
        self.entries.retain(|e| e.source.id != id);
        self.rebuild(cx);
        cx.notify();
    }

    pub fn set_show_sources(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_sources != show {
            self.show_sources = show;
            self.rebuild(cx);
            cx.notify();
        }
    }

    pub fn set_status(&mut self, id: &str, status: Status, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry_mut(id) {
            entry.status = status;
            self.rebuild(cx);
            cx.notify();
        }
    }

    pub fn set_relations(&mut self, id: &str, relations: Vec<Relation>, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry_mut(id) {
            entry.relations = relations;
            entry.status = Status::Ready;
            self.rebuild(cx);
            cx.notify();
        }
    }

    pub fn relations(&self, id: &str) -> &[Relation] {
        self.entries
            .iter()
            .find(|e| e.source.id == id)
            .map_or(&[], |e| &e.relations)
    }

    /// Every relation, with the connection it belongs to.
    pub fn all_relations(&self) -> Vec<(Source, Relation)> {
        self.entries
            .iter()
            .flat_map(|e| e.relations.iter().map(|r| (e.source.clone(), r.clone())))
            .collect()
    }

    pub fn relation_count(&self) -> usize {
        self.entries.iter().map(|e| e.relations.len()).sum()
    }

    pub fn set_active(&mut self, active: Option<(String, Relation)>, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        // What a tab opened elsewhere shows, from the palette say, unfolds
        // so the highlight can be seen.
        if let Some((id, relation)) = &active {
            let mut changed = self.open.insert(source_key(id));
            if self
                .entries
                .iter()
                .any(|e| &e.source.id == id && e.grouped())
            {
                changed |= self.open.insert(schema_key_of(id, &schema_key(relation)));
            }
            if changed {
                self.rebuild(cx);
            }
        }
        self.active = active;
        cx.notify();
    }

    pub fn folds(&self) -> Folds {
        let mut open: Vec<String> = self.open.iter().cloned().collect();
        let mut applied: Vec<String> = self.defaults_applied.iter().cloned().collect();
        open.sort();
        applied.sort();
        Folds { open, applied }
    }

    pub fn restore_folds(&mut self, folds: Folds, cx: &mut Context<Self>) {
        self.open = folds.open.into_iter().collect();
        self.defaults_applied = folds.applied.into_iter().collect();
        self.rebuild(cx);
        cx.notify();
    }

    fn entry_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.source.id == id)
    }

    // ----- the rows -----

    /// Works out the rows from the connections, the filter and what is
    /// unfolded. A filter shows everything with a match, unfolded.
    fn rebuild(&mut self, cx: &App) {
        let needle = self.filter.read(cx).value().to_lowercase();
        let filtering = !needle.is_empty();
        let matches =
            |relation: &Relation| !filtering || fuzzy_match(&relation.display_name(), &needle);
        self.rows.clear();
        for src in 0..self.entries.len() {
            // The default schema starts out unfolded, once per connection.
            if self.entries[src].grouped()
                && self
                    .defaults_applied
                    .insert(self.entries[src].source.id.clone())
            {
                let entry = &self.entries[src];
                let default = entry
                    .relations
                    .iter()
                    .map(schema_key)
                    .find(|s| s == "public")
                    .or_else(|| entry.relations.first().map(schema_key));
                if let Some(default) = default {
                    self.open.insert(schema_key_of(&entry.source.id, &default));
                }
            }
            let entry = &self.entries[src];
            let found: Vec<usize> = (0..entry.relations.len())
                .filter(|&ix| matches(&entry.relations[ix]))
                .collect();
            let base = usize::from(self.show_sources);
            if self.show_sources {
                if filtering && found.is_empty() {
                    continue;
                }
                let open = filtering || self.open.contains(&source_key(&entry.source.id));
                self.rows.push(Row::Source {
                    src,
                    shown: found.len(),
                    open,
                });
                if !open {
                    continue;
                }
            }
            if entry.status != Status::Ready {
                self.rows.push(Row::Status { src, depth: base });
                continue;
            }
            if !entry.grouped() {
                let schema = entry.relations.first().map(schema_key).unwrap_or_default();
                self.push_relations(src, &schema, found, false, base, filtering);
                continue;
            }
            // The driver lists relations schema by schema, the default first.
            let mut start = 0;
            let total = entry.relations.len();
            while start < total {
                let entry = &self.entries[src];
                let schema = schema_key(&entry.relations[start]);
                let end = start
                    + entry.relations[start..]
                        .iter()
                        .take_while(|r| schema_key(r) == schema)
                        .count();
                let in_schema: Vec<usize> = found
                    .iter()
                    .copied()
                    .filter(|ix| (start..end).contains(ix))
                    .collect();
                if !filtering || !in_schema.is_empty() {
                    let open = filtering
                        || self
                            .open
                            .contains(&schema_key_of(&entry.source.id, &schema));
                    self.rows.push(Row::Schema {
                        src,
                        name: schema.clone(),
                        shown: in_schema.len(),
                        open,
                        depth: base,
                    });
                    if open {
                        self.push_relations(src, &schema, in_schema, true, base + 1, filtering);
                    }
                }
                start = end;
            }
        }
        if !filtering {
            self.rows.push(Row::AddConnection);
        }
        self.cursor = self
            .cursor
            .map(|c| c.min(self.rows.len().saturating_sub(1)));
        if self.rows.is_empty() {
            self.cursor = None;
        }
    }

    /// A schema's relations: tables and views in the driver's order, then a
    /// folded heading for each other kind of object.
    fn push_relations(
        &mut self,
        src: usize,
        schema: &str,
        indexes: Vec<usize>,
        nested: bool,
        depth: usize,
        filtering: bool,
    ) {
        let entry = &self.entries[src];
        let (data, others): (Vec<usize>, Vec<usize>) = indexes
            .into_iter()
            .partition(|&ix| entry.relations[ix].kind.has_rows());
        self.rows.extend(data.into_iter().map(|ix| Row::Relation {
            src,
            ix,
            nested,
            depth,
        }));
        let mut kinds: Vec<RelationKind> = Vec::new();
        for &ix in &others {
            let kind = entry.relations[ix].kind;
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        for kind in kinds {
            let in_kind: Vec<usize> = others
                .iter()
                .copied()
                .filter(|&ix| self.entries[src].relations[ix].kind == kind)
                .collect();
            let key = group_key(&self.entries[src].source.id, schema, kind);
            let open = filtering || self.open.contains(&key);
            self.rows.push(Row::Group {
                src,
                schema: schema.to_string(),
                kind,
                shown: in_kind.len(),
                open,
                depth,
            });
            if open {
                self.rows
                    .extend(in_kind.into_iter().map(|ix| Row::Relation {
                        src,
                        ix,
                        nested,
                        depth: depth + 1,
                    }));
            }
        }
    }

    fn first_relation_row(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row, Row::Relation { .. }))
    }

    fn toggle(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.open.remove(&key) {
            self.open.insert(key);
        }
        self.rebuild(cx);
        cx.emit(SidebarEvent::FoldsChanged);
        cx.notify();
    }

    /// The key a foldable row is kept open under.
    fn fold_key(&self, row: &Row) -> Option<String> {
        match row {
            Row::Source { src, .. } => Some(source_key(&self.entries[*src].source.id)),
            Row::Schema { src, name, .. } => {
                Some(schema_key_of(&self.entries[*src].source.id, name))
            }
            Row::Group {
                src, schema, kind, ..
            } => Some(group_key(&self.entries[*src].source.id, schema, *kind)),
            _ => None,
        }
    }

    /// Opens a relation's row, folds or unfolds a heading, retries a
    /// failed connection, or asks for another.
    fn open_row(&mut self, row: usize, pin: bool, _: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = self.rows.get(row).cloned() else {
            return;
        };
        match line {
            Row::Source { .. } | Row::Schema { .. } | Row::Group { .. } => {
                if let Some(key) = self.fold_key(&line) {
                    self.toggle(key, cx);
                }
            }
            Row::Relation { src, ix, .. } => {
                let entry = &self.entries[src];
                cx.emit(SidebarEvent::Open {
                    source: entry.source.id.clone(),
                    relation: entry.relations[ix].clone(),
                    pin,
                });
            }
            Row::Status { src, .. } => {
                if matches!(self.entries[src].status, Status::Failed(_)) {
                    cx.emit(SidebarEvent::Reload(self.entries[src].source.id.clone()));
                }
            }
            Row::AddConnection => cx.emit(SidebarEvent::AddConnection),
        }
    }

    fn move_cursor(&mut self, to: usize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let to = to.min(self.rows.len() - 1);
        self.cursor = Some(to);
        self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.cursor.map_or(0, |c| c.saturating_sub(1));
        self.move_cursor(to, cx);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.cursor.map_or(0, |c| c + 1);
        self.move_cursor(to, cx);
    }

    /// Right unfolds a heading, or steps into one already open.
    fn expand(&mut self, _: &Expand, _: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.cursor else { return };
        let line = self.rows[row].clone();
        match line {
            Row::Source { open: true, .. }
            | Row::Schema { open: true, .. }
            | Row::Group { open: true, .. } => self.move_cursor(row + 1, cx),
            Row::Source { .. } | Row::Schema { .. } | Row::Group { .. } => {
                if let Some(key) = self.fold_key(&line) {
                    self.toggle(key, cx);
                }
            }
            _ => {}
        }
    }

    /// Left folds a heading, or steps out to the one holding the row.
    fn collapse(&mut self, _: &Collapse, _: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.cursor else { return };
        let line = self.rows[row].clone();
        match line {
            Row::Source { open: true, .. }
            | Row::Schema { open: true, .. }
            | Row::Group { open: true, .. } => {
                if let Some(key) = self.fold_key(&line) {
                    self.toggle(key, cx);
                }
            }
            _ => {
                let depth = line.depth();
                if depth > 0
                    && let Some(parent) = self.rows[..row].iter().rposition(|r| r.depth() < depth)
                {
                    self.move_cursor(parent, cx);
                }
            }
        }
    }

    fn open_selected(&mut self, _: &OpenSelected, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.cursor {
            self.open_row(row, true, window, cx);
        }
    }

    fn preview_selected(
        &mut self,
        _: &PreviewSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self.cursor {
            self.open_row(row, false, window, cx);
        }
    }

    fn focus_list(&mut self, _: &FocusList, window: &mut Window, cx: &mut Context<Self>) {
        if self.cursor.is_none() {
            self.cursor =
                self.first_relation_row()
                    .or(if self.rows.is_empty() { None } else { Some(0) });
        }
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    /// What a row says, for measuring.
    fn label(&self, row: &Row) -> String {
        match row {
            Row::Source { src, .. } => {
                let source = &self.entries[*src].source;
                format!("{}  {}", source.name, source.kind.label())
            }
            Row::Status { src, .. } => match &self.entries[*src].status {
                Status::Failed(error) => format!("{} · Retry", failure_label(error)),
                _ => "Connecting…".into(),
            },
            Row::Schema { name, .. } => name.clone(),
            Row::Group { kind, .. } => kind.plural().into(),
            Row::Relation {
                src, ix, nested, ..
            } => {
                let relation = &self.entries[*src].relations[*ix];
                if *nested {
                    relation.name.clone()
                } else {
                    relation.display_name()
                }
            }
            Row::AddConnection => "Add connection".into(),
        }
    }
}

/// What failed: connecting, or listing once connected.
fn failure_label(error: &str) -> &'static str {
    if error.contains("connect") {
        "Couldn't connect"
    } else {
        "Couldn't list tables"
    }
}

fn source_key(id: &str) -> String {
    format!("source/{id}")
}

fn group_key(id: &str, schema: &str, kind: RelationKind) -> String {
    format!("group/{id}/{schema}/{}", kind.plural())
}

fn schema_key_of(id: &str, schema: &str) -> String {
    format!("schema/{id}/{schema}")
}

/// A relation's schema, or the empty string for engines without them.
fn schema_key(relation: &Relation) -> String {
    relation.schema.clone().unwrap_or_default()
}

/// Every character of the needle appears in order in the haystack.
pub fn fuzzy_match(haystack: &str, needle: &str) -> bool {
    let mut chars = haystack.chars().flat_map(char::to_lowercase);
    needle.chars().all(|n| chars.any(|h| h == n))
}

impl BasePanel for Sidebar {
    fn panel_name(&self) -> &'static str {
        "sidebar"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for Sidebar {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Tables".into())
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex().gap_2().child("Tables").child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("{}", self.relation_count())),
        )
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// How far each level of the tree sits in from the one above, in rems:
/// past a chevron and the gap after it, so icons line up.
const INDENT: f32 = 0.875 + 0.5;

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let count = self.rows.len();
        // Rows are as wide as the longest label, so a narrow dock scrolls
        // sideways rather than cutting names short. Measuring the few
        // longest is enough; the rest can only be narrower.
        let style = window.text_style();
        let rem = window.rem_size();
        let font_size = style.font_size.to_pixels(rem) * 0.875;
        let mut labels: Vec<(String, usize)> = self
            .rows
            .iter()
            .map(|row| (self.label(row), row.depth()))
            .collect();
        labels.sort_by_key(|(label, depth)| std::cmp::Reverse(label.chars().count() + depth * 3));
        let text_width = labels
            .into_iter()
            .take(4)
            .map(|(label, depth)| {
                let label: SharedString = label.into();
                let run = TextRun {
                    len: label.len(),
                    font: style.font(),
                    color: style.color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let width = window
                    .text_system()
                    .shape_line(label, font_size, &[run], None)
                    .width;
                width + rem * (INDENT * depth as f32)
            })
            .fold(px(0.), |a: Pixels, b| a.max(b));
        // Chevron or icon, gaps, row padding, a count and the list's margins.
        let row_width = text_width + rem * 6.;
        let list_focused = self.list_focus.is_focused(window);
        let nothing_listed = self.entries.iter().all(|e| e.relations.is_empty());
        let only = (!self.show_sources).then(|| self.entries.first()).flatten();
        v_flex()
            .id("sidebar")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(theme.sidebar)
            .child(
                div()
                    .p_2()
                    .key_context(FILTER_CONTEXT)
                    .on_action(cx.listener(Self::focus_list))
                    .child(Input::new(&self.filter).small().cleanable(true)),
            )
            .when(
                only.is_some_and(|e| e.status == Status::Ready && e.relations.is_empty()),
                |this| {
                    this.child(
                        div()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("No tables or views. Create one in a query tab, then reload."),
                    )
                },
            )
            .when(
                !nothing_listed && !self.rows.iter().any(|r| !matches!(r, Row::AddConnection)),
                |this| {
                    this.child(
                        div()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Nothing matches the filter."),
                    )
                },
            )
            .child(
                div()
                    .id("relations-scroll")
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.list_focus)
                    .on_action(cx.listener(Self::select_prev))
                    .on_action(cx.listener(Self::select_next))
                    .on_action(cx.listener(Self::expand))
                    .on_action(cx.listener(Self::collapse))
                    .on_action(cx.listener(Self::open_selected))
                    .on_action(cx.listener(Self::preview_selected))
                    .flex_1()
                    .min_h_0()
                    .overflow_x_scroll()
                    .child(
                        uniform_list(
                            "relations",
                            count,
                            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                                range
                                    .map(|row| this.render_row(row, list_focused, window, cx))
                                    .collect()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .h_full()
                        .min_w(row_width)
                        .pb_2(),
                    ),
            )
    }
}

impl Sidebar {
    fn render_row(
        &self,
        row: usize,
        list_focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // A heading's chevron turns a quarter, to point down, as it opens, and
        // back as it folds; its state is kept under the key the heading is.
        let turned = self.fold_key(&self.rows[row]).map(|key| {
            let open = matches!(
                self.rows[row],
                Row::Source { open: true, .. }
                    | Row::Schema { open: true, .. }
                    | Row::Group { open: true, .. }
            );
            transition(
                format!("chevron:{key}"),
                if open { 1. } else { 0. },
                motion::eased(motion::SLIDE),
                window,
                cx,
            )
        });
        let theme = cx.theme();
        let line = self.rows[row].clone();
        let at_cursor = list_focused && self.cursor == Some(row);
        let base = h_flex()
            .id(("sidebar-row", row))
            .mx_1()
            .px_2()
            .pl(rems(0.5 + INDENT * line.depth() as f32))
            .h(ui_px(26.))
            .gap_2()
            .rounded(theme.radius)
            .text_sm()
            .border_1()
            .border_color(if at_cursor {
                theme.ring
            } else {
                theme.transparent
            });
        let chevron = |open: bool| {
            let turned = turned.unwrap_or(if open { 1. } else { 0. });
            div().text_color(theme.muted_foreground).child(
                component::Icon::new(assets::IconName::ChevronRight)
                    .small()
                    .rotate(radians(std::f32::consts::FRAC_PI_2 * turned)),
            )
        };
        let count = |n: usize| {
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(n.to_string())
        };
        let focus_and = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.cursor = Some(row);
            window.focus(&this.list_focus, cx);
            this.open_row(row, true, window, cx);
        };
        match line {
            Row::Source { src, shown, open } => {
                let entry = &self.entries[src];
                let id = entry.source.id.clone();
                let removable = self.entries.len() > 1;
                let sql = entry.source.kind.is_sql();
                let this = cx.weak_entity();
                base.cursor_pointer()
                    .hover(|this| this.bg(theme.sidebar_accent.opacity(0.5)))
                    .child(chevron(open))
                    .child(
                        div()
                            .size(rems(0.5))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(entry.source.color(cx)),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .font_semibold()
                            .child(entry.source.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(entry.source.kind.label()),
                    )
                    .child(match &entry.status {
                        Status::Loading => Spinner::new().xsmall().into_any_element(),
                        Status::Failed(_) => div()
                            .text_color(theme.danger)
                            .child(component::Icon::new(assets::IconName::CircleAlert).small())
                            .into_any_element(),
                        Status::Ready => count(shown).into_any_element(),
                    })
                    .on_click(cx.listener(move |this, _, window, cx| focus_and(this, window, cx)))
                    .context_menu(move |menu, _, _| {
                        let item =
                            |label: &'static str,
                             icon: assets::IconName,
                             event: fn(String) -> SidebarEvent| {
                                let (this, id) = (this.clone(), id.clone());
                                PopupMenuItem::new(label)
                                    .icon(icon)
                                    .on_click(move |_, _, cx| {
                                        this.update(cx, |_, cx| cx.emit(event(id.clone()))).ok();
                                    })
                            };
                        menu.item(item(
                            "New query",
                            assets::IconName::SquareTerminal,
                            SidebarEvent::NewQuery,
                        ))
                        .item(item(
                            "Open notebook",
                            assets::IconName::NotebookPen,
                            SidebarEvent::OpenNotebook,
                        ))
                        .item(
                            item("Diagram", assets::IconName::Workflow, |source| {
                                SidebarEvent::OpenDiagram {
                                    source,
                                    schema: None,
                                }
                            })
                            .disabled(!sql),
                        )
                        .item(item(
                            "Reload tables",
                            assets::IconName::RefreshCw,
                            SidebarEvent::Reload,
                        ))
                        .item(item(
                            "Open another database…",
                            assets::IconName::Database,
                            SidebarEvent::OpenDatabase,
                        ))
                        .separator()
                        .item(
                            item(
                                "Remove from project",
                                assets::IconName::Trash,
                                SidebarEvent::Remove,
                            )
                            .disabled(!removable),
                        )
                    })
                    .into_any_element()
            }
            Row::Status { src, .. } => {
                let entry = &self.entries[src];
                match &entry.status {
                    Status::Failed(error) => base
                        .cursor_pointer()
                        .text_xs()
                        .text_color(theme.danger)
                        .hover(|this| this.bg(theme.sidebar_accent.opacity(0.5)))
                        .tooltip({
                            let error = error.clone();
                            move |window, cx| {
                                component::tooltip::Tooltip::new(error.clone()).build(window, cx)
                            }
                        })
                        .child(component::Icon::new(assets::IconName::CircleAlert).small())
                        .child(div().whitespace_nowrap().child(failure_label(error)))
                        .child(div().text_color(theme.link).underline().child("Retry"))
                        .on_click(
                            cx.listener(move |this, _, window, cx| focus_and(this, window, cx)),
                        )
                        .into_any_element(),
                    _ => base
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(Spinner::new().xsmall())
                        .child("Connecting…")
                        .into_any_element(),
                }
            }
            Row::Schema {
                src,
                name,
                shown,
                open,
                ..
            } => {
                let entry = &self.entries[src];
                let diagram = (entry.source.kind.is_sql() && !name.is_empty())
                    .then(|| (cx.weak_entity(), entry.source.id.clone(), name.clone()));
                let row = base
                    .cursor_pointer()
                    .hover(|this| this.bg(theme.sidebar_accent.opacity(0.5)))
                    .child(chevron(open))
                    .child(
                        div().text_color(theme.muted_foreground).child(
                            component::Icon::new(if open {
                                assets::IconName::FolderOpen
                            } else {
                                assets::IconName::Folder
                            })
                            .small(),
                        ),
                    )
                    .child(div().flex_1().whitespace_nowrap().font_medium().child(
                        if name.is_empty() {
                            "(no schema)".to_string()
                        } else {
                            name.clone()
                        },
                    ))
                    .child(count(shown))
                    .on_click(cx.listener(move |this, _, window, cx| focus_and(this, window, cx)));
                match diagram {
                    None => row.into_any_element(),
                    Some((sidebar, source, schema)) => row
                        .context_menu(move |menu, _, _| {
                            let (sidebar, source, schema) =
                                (sidebar.clone(), source.clone(), schema.clone());
                            menu.item(
                                PopupMenuItem::new("Diagram of this schema")
                                    .icon(assets::IconName::Workflow)
                                    .on_click(move |_, _, cx| {
                                        sidebar
                                            .update(cx, |_, cx| {
                                                cx.emit(SidebarEvent::OpenDiagram {
                                                    source: source.clone(),
                                                    schema: Some(schema.clone()),
                                                })
                                            })
                                            .ok();
                                    }),
                            )
                        })
                        .into_any_element(),
                }
            }
            Row::Group {
                kind, shown, open, ..
            } => base
                .cursor_pointer()
                .hover(|this| this.bg(theme.sidebar_accent.opacity(0.5)))
                .child(chevron(open))
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(component::Icon::new(crate::assets::relation_icon(kind)).small()),
                )
                .child(
                    div()
                        .flex_1()
                        .whitespace_nowrap()
                        .text_color(theme.muted_foreground)
                        .child(kind.plural()),
                )
                .child(count(shown))
                .on_click(cx.listener(move |this, _, window, cx| focus_and(this, window, cx)))
                .into_any_element(),
            Row::Relation { src, ix, .. } => {
                let entry = &self.entries[src];
                let relation = &entry.relations[ix];
                let selected = self
                    .active
                    .as_ref()
                    .is_some_and(|(id, active)| *id == entry.source.id && active == relation);
                let icon = crate::assets::relation_icon(relation.kind);
                let label = self.label(&self.rows[row]);
                base.cursor_pointer()
                    .when(selected, |this| {
                        this.bg(theme.sidebar_accent)
                            .text_color(theme.sidebar_accent_foreground)
                    })
                    .when(!selected, |this| {
                        this.hover(|this| this.bg(theme.sidebar_accent.opacity(0.5)))
                    })
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(component::Icon::new(icon).small()),
                    )
                    .child(div().flex_1().whitespace_nowrap().child(label))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        let pin = matches!(event, ClickEvent::Mouse(e) if e.down.click_count >= 2);
                        this.cursor = Some(row);
                        window.focus(&this.list_focus, cx);
                        this.open_row(row, pin, window, cx);
                    }))
                    .into_any_element()
            }
            Row::AddConnection => base
                .mt_1()
                .cursor_pointer()
                .text_color(theme.muted_foreground)
                .hover(|this| {
                    this.bg(theme.sidebar_accent.opacity(0.5))
                        .text_color(theme.foreground)
                })
                .child(component::Icon::new(assets::IconName::Plus).small())
                .child(div().whitespace_nowrap().child("Add connection"))
                .on_click(cx.listener(move |this, _, window, cx| focus_and(this, window, cx)))
                .into_any_element(),
        }
    }
}
