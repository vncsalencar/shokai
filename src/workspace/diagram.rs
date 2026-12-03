//! Diagrams of a database's tables: each table as a box of its columns
//! (and indexes, if asked for), with a line from every foreign key to the
//! columns it refers to, as drawdb and other modelling tools draw them.
//!
//! A diagram shows the whole database, one schema, or one table with the
//! tables either side of its foreign keys (the table tab's Diagram view).
//! Tables are laid out with the tables others refer to on the left and the
//! ones that refer to them on the right; any of them can be dragged, and a
//! database's or schema's arrangement is remembered. Drag the background or
//! scroll to move around; hold ⌘ or Ctrl while scrolling to zoom.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent, PanelInfo, PanelState};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, StyledExt as _, h_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Source, note_active, source_dot};
use crate::db::{Relation, RelationKind, TableStructure};
use crate::session::Pool;

/// The most tables a diagram loads; past it, the rest are left out.
const MAX_TABLES: usize = 500;
/// A table's parts, in canvas units at 100%.
const HEADER: f32 = 30.;
const ROW: f32 = 22.;
const CHAR: f32 = 7.3;
const PAD: f32 = 12.;
const GAP_X: f32 = 110.;
const GAP_Y: f32 = 36.;
/// Below this zoom, tables show only their names.
const DETAIL_ZOOM: f32 = 0.45;

pub enum DiagramEvent {
    /// Open a table's tab: a table double-clicked in the diagram.
    OpenTable(Relation),
}

impl EventEmitter<DiagramEvent> for Diagram {}
impl EventEmitter<PanelEvent> for Diagram {}

/// What a diagram shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Database,
    Schema(String),
    /// A table and the tables on either side of its foreign keys.
    Around(Relation),
}

impl Scope {
    /// The key a database's or schema's arrangement is saved under.
    fn key(&self) -> Option<String> {
        match self {
            Scope::Database => Some("*".into()),
            Scope::Schema(schema) => Some(format!("schema:{schema}")),
            Scope::Around(_) => None,
        }
    }
}

/// Every table's structure on a connection, loaded once and shared by its
/// diagrams until one of them reloads.
#[derive(Default)]
struct Loaded(HashMap<String, Arc<Vec<(Relation, TableStructure)>>>);

impl Global for Loaded {}

struct Node {
    relation: Relation,
    structure: TableStructure,
    /// Top left, in canvas units.
    x: f32,
    y: f32,
    width: f32,
}

impl Node {
    fn rows(&self, indexes: bool) -> usize {
        self.structure.columns.len() + if indexes { self.index_lines().len() } else { 0 }
    }

    fn height(&self, detail: bool, indexes: bool) -> f32 {
        if detail {
            HEADER + self.rows(indexes) as f32 * ROW + 4.
        } else {
            HEADER
        }
    }

    /// Indexes other than the primary key, as `name (columns)`.
    fn index_lines(&self) -> Vec<(String, bool)> {
        self.structure
            .indexes
            .iter()
            .filter(|i| !i.primary)
            .map(|i| (format!("{} ({})", i.name, i.columns.join(", ")), i.unique))
            .collect()
    }

    fn center_x(&self) -> f32 {
        self.x + self.width / 2.
    }
}

/// A foreign key: from a column of one table to one of another.
struct Edge {
    from: usize,
    from_row: usize,
    to: usize,
    to_row: usize,
    name: String,
}

enum State {
    Loading { done: usize, total: usize },
    Ready,
    Failed(SharedString),
}

enum Drag {
    Pan {
        start: Point<Pixels>,
        pan: (f32, f32),
    },
    Node {
        ix: usize,
        start: Point<Pixels>,
        at: (f32, f32),
        moved: bool,
    },
}

pub struct Diagram {
    pub source: Source,
    pub scope: Scope,
    connection: Pool,
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    zoom: f32,
    pan: (f32, f32),
    drag: Option<Drag>,
    selected: Option<usize>,
    show_indexes: bool,
    state: State,
    /// Tables past `MAX_TABLES` that were left out.
    left_out: usize,
    /// Where the canvas is in the window, as last painted.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    needs_fit: bool,
    generation: u64,
    focus_handle: FocusHandle,
}

impl Diagram {
    pub fn new(source: Source, connection: Pool, scope: Scope, cx: &mut Context<Self>) -> Self {
        let mut diagram = Self {
            source,
            scope,
            connection,
            nodes: Vec::new(),
            edges: Vec::new(),
            zoom: 1.,
            pan: (0., 0.),
            drag: None,
            selected: None,
            show_indexes: false,
            state: State::Loading { done: 0, total: 0 },
            left_out: 0,
            bounds: Rc::default(),
            needs_fit: true,
            generation: 0,
            focus_handle: cx.focus_handle(),
        };
        diagram.load(false, cx);
        diagram
    }

    pub fn heading(&self) -> SharedString {
        match &self.scope {
            Scope::Database => format!("{} diagram", self.source.name).into(),
            Scope::Schema(schema) => format!("{schema} diagram").into(),
            Scope::Around(relation) => relation.display_name().into(),
        }
    }

    /// Loads every table's structure, or takes them from another diagram of
    /// the connection unless `fresh`.
    fn load(&mut self, fresh: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let id = self.source.id.clone();
        if !fresh
            && let Some(loaded) = cx
                .try_global::<Loaded>()
                .and_then(|l| l.0.get(&id))
                .cloned()
        {
            self.build(&loaded, cx);
            return;
        }
        self.state = State::Loading { done: 0, total: 0 };
        cx.notify();
        let (relations, _) = self.connection.run(|connection| connection.relations());
        cx.spawn(async move |this, cx| {
            let relations = match relations.await {
                Ok(relations) => relations,
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.state = State::Failed(format!("{error:#}").into());
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let mut tables: Vec<Relation> = relations
                .into_iter()
                .filter(|r| matches!(r.kind, RelationKind::Table | RelationKind::ForeignTable))
                .collect();
            let left_out = tables.len().saturating_sub(MAX_TABLES);
            tables.truncate(MAX_TABLES);
            let total = tables.len();
            // Queued on the pool's connections, so a few load at once.
            let Ok(tasks) = this.update(cx, |this, cx| {
                this.left_out = left_out;
                this.state = State::Loading { done: 0, total };
                cx.notify();
                tables
                    .iter()
                    .map(|relation| {
                        let relation = relation.clone();
                        this.connection
                            .run(move |connection| connection.structure(&relation))
                            .0
                    })
                    .collect::<Vec<_>>()
            }) else {
                return;
            };
            let mut loaded = Vec::with_capacity(total);
            for (done, (relation, task)) in tables.into_iter().zip(tasks).enumerate() {
                match task.await {
                    Ok(structure) => loaded.push((relation, structure)),
                    Err(error) => {
                        tracing::warn!(relation = %relation.display_name(), %error, "diagram: no structure")
                    }
                }
                let alive = this.update(cx, |this, cx| {
                    if this.generation == generation {
                        this.state = State::Loading {
                            done: done + 1,
                            total,
                        };
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let loaded = Arc::new(loaded);
                cx.default_global::<Loaded>()
                    .0
                    .insert(id, loaded.clone());
                this.build(&loaded, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Makes the boxes and lines for the scope from the loaded tables, and
    /// places them where they were left or lays them out.
    fn build(&mut self, loaded: &[(Relation, TableStructure)], cx: &mut Context<Self>) {
        let wanted: Vec<&(Relation, TableStructure)> = match &self.scope {
            Scope::Database => loaded.iter().collect(),
            Scope::Schema(schema) => loaded
                .iter()
                .filter(|(r, _)| r.schema.as_deref() == Some(schema))
                .collect(),
            Scope::Around(focus) => {
                let is = |r: &Relation, schema: &Option<String>, name: &str| {
                    r.name == name
                        && (schema.is_none() || r.schema.is_none() || r.schema == *schema)
                };
                let center = loaded.iter().find(|(r, _)| same(r, focus));
                let mut keep: Vec<&(Relation, TableStructure)> = Vec::new();
                if let Some(center) = center {
                    keep.push(center);
                    for key in &center.1.foreign_keys {
                        if let Some(target) = loaded
                            .iter()
                            .find(|(r, _)| is(r, &key.ref_schema, &key.ref_table))
                            && !keep.iter().any(|(r, _)| same(r, &target.0))
                        {
                            keep.push(target);
                        }
                    }
                    for other in loaded {
                        let refers = other
                            .1
                            .foreign_keys
                            .iter()
                            .any(|key| is(focus, &key.ref_schema, &key.ref_table));
                        if refers && !keep.iter().any(|(r, _)| same(r, &other.0)) {
                            keep.push(other);
                        }
                    }
                }
                keep
            }
        };
        self.nodes = wanted
            .into_iter()
            .map(|(relation, structure)| {
                let longest = structure
                    .columns
                    .iter()
                    .map(|c| c.name.chars().count() + c.data_type.chars().count().min(24) + 3)
                    .chain([relation.display_name().chars().count() + 4])
                    .max()
                    .unwrap_or(10);
                Node {
                    relation: relation.clone(),
                    structure: structure.clone(),
                    x: 0.,
                    y: 0.,
                    width: (longest as f32 * CHAR + PAD * 2. + 18.).clamp(170., 420.),
                }
            })
            .collect();
        self.edges = edges(&self.nodes);
        self.selected = match &self.scope {
            Scope::Around(focus) => self.nodes.iter().position(|n| same(&n.relation, focus)),
            _ => None,
        };
        self.place();
        self.state = State::Ready;
        self.needs_fit = true;
        cx.notify();
    }

    /// Lays the tables out for their current heights, then puts back the
    /// ones that were moved.
    fn place(&mut self) {
        let saved = self
            .scope
            .key()
            .map(|key| positions::load(&self.source.id, &key))
            .unwrap_or_default();
        let focus = self.selected_focus();
        layout(&mut self.nodes, &self.edges, focus, self.show_indexes);
        for node in &mut self.nodes {
            if let Some((x, y)) = saved.get(&node.relation.display_name()) {
                node.x = *x;
                node.y = *y;
            }
        }
    }

    fn save_positions(&self) {
        let Some(key) = self.scope.key() else {
            return;
        };
        let at = self
            .nodes
            .iter()
            .map(|n| (n.relation.display_name(), (n.x, n.y)))
            .collect();
        positions::save(&self.source.id, &key, at);
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        let focus = self.selected_focus();
        layout(&mut self.nodes, &self.edges, focus, self.show_indexes);
        if let Some(key) = self.scope.key() {
            positions::save(&self.source.id, &key, BTreeMap::new());
        }
        self.needs_fit = true;
        cx.notify();
    }

    /// The table the layout centres on: the one a table tab is about.
    fn selected_focus(&self) -> Option<usize> {
        match &self.scope {
            Scope::Around(focus) => self.nodes.iter().position(|n| same(&n.relation, focus)),
            _ => None,
        }
    }

    /// Zooms and moves so every table fits in view.
    fn fit(&mut self) {
        let bounds = self.bounds.get();
        let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        if self.nodes.is_empty() || width < 10. || height < 10. {
            return;
        }
        let detail = true;
        let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for node in &self.nodes {
            left = left.min(node.x);
            top = top.min(node.y);
            right = right.max(node.x + node.width);
            bottom = bottom.max(node.y + node.height(detail, self.show_indexes));
        }
        let margin = 40.;
        let zoom = ((width - margin * 2.) / (right - left))
            .min((height - margin * 2. - 30.) / (bottom - top))
            .clamp(0.1, 1.2);
        self.zoom = zoom;
        self.pan = (
            (width - (right - left) * zoom) / 2. - left * zoom,
            (height - (bottom - top) * zoom) / 2. - top * zoom + 15.,
        );
    }

    fn zoom_by(&mut self, factor: f32, around: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let bounds = self.bounds.get();
        let (cx_, cy_) = match around {
            Some(at) => (
                f32::from(at.x - bounds.origin.x),
                f32::from(at.y - bounds.origin.y),
            ),
            None => (
                f32::from(bounds.size.width) / 2.,
                f32::from(bounds.size.height) / 2.,
            ),
        };
        let zoom = (self.zoom * factor).clamp(0.1, 2.5);
        // The point under the cursor stays put.
        let (qx, qy) = (
            (cx_ - self.pan.0) / self.zoom,
            (cy_ - self.pan.1) / self.zoom,
        );
        self.pan = (cx_ - qx * zoom, cy_ - qy * zoom);
        self.zoom = zoom;
        cx.notify();
    }

    /// The diagram as Mermaid's `erDiagram`, for docs and assistants.
    fn mermaid(&self) -> String {
        let name = |r: &Relation| {
            r.display_name()
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        };
        let word = |text: &str| {
            let word: String = text
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if word.is_empty() {
                "_".to_string()
            } else {
                word
            }
        };
        let mut out = String::from("erDiagram\n");
        for node in &self.nodes {
            out += &format!("    {} {{\n", name(&node.relation));
            let keyed: Vec<&str> = node
                .structure
                .foreign_keys
                .iter()
                .flat_map(|k| k.columns.iter().map(String::as_str))
                .collect();
            for column in &node.structure.columns {
                let mut keys = Vec::new();
                if column.primary_key {
                    keys.push("PK");
                }
                if keyed.contains(&column.name.as_str()) {
                    keys.push("FK");
                }
                out += &format!(
                    "        {} {}{}\n",
                    word(&column.data_type),
                    word(&column.name),
                    if keys.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", keys.join(", "))
                    }
                );
            }
            out += "    }\n";
        }
        for edge in &self.edges {
            out += &format!(
                "    {} }}o--|| {} : \"{}\"\n",
                name(&self.nodes[edge.from].relation),
                name(&self.nodes[edge.to].relation),
                edge.name.replace('"', "'")
            );
        }
        out
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        self.drag = Some(Drag::Pan {
            start: event.position,
            pan: self.pan,
        });
        self.selected = None;
        cx.notify();
    }

    fn node_down(&mut self, ix: usize, event: &MouseDownEvent, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let Some(node) = self.nodes.get(ix) else {
            return;
        };
        self.selected = Some(ix);
        self.drag = Some(Drag::Node {
            ix,
            start: event.position,
            at: (node.x, node.y),
            moved: false,
        });
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let zoom = self.zoom;
        match &mut self.drag {
            Some(Drag::Pan { start, pan }) => {
                self.pan = (
                    pan.0 + f32::from(event.position.x - start.x),
                    pan.1 + f32::from(event.position.y - start.y),
                );
                cx.notify();
            }
            Some(Drag::Node {
                ix,
                start,
                at,
                moved,
            }) => {
                let (dx, dy) = (
                    f32::from(event.position.x - start.x) / zoom,
                    f32::from(event.position.y - start.y) / zoom,
                );
                *moved |= dx.abs() > 2. || dy.abs() > 2.;
                if let Some(node) = self.nodes.get_mut(*ix) {
                    node.x = at.0 + dx;
                    node.y = at.1 + dy;
                }
                cx.notify();
            }
            None => {}
        }
    }

    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        if let Some(Drag::Node { moved: true, .. }) = self.drag {
            self.save_positions();
        }
        self.drag = None;
        cx.notify();
    }

    fn scroll(&mut self, event: &ScrollWheelEvent, window: &Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        if event.modifiers.platform || event.modifiers.control {
            let factor = (1. + f32::from(delta.y) * 0.004).clamp(0.5, 2.);
            self.zoom_by(factor, Some(event.position), cx);
        } else {
            self.pan.0 += f32::from(delta.x);
            self.pan.1 += f32::from(delta.y);
            cx.notify();
        }
    }

    fn render_node(&self, ix: usize, detail: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let node = &self.nodes[ix];
        let zoom = self.zoom;
        let (x, y) = (self.pan.0 + node.x * zoom, self.pan.1 + node.y * zoom);
        let selected = self.selected == Some(ix);
        let related = self.selected.is_some_and(|s| {
            self.edges
                .iter()
                .any(|e| (e.from == s && e.to == ix) || (e.to == s && e.from == ix))
        });
        let text = px(12. * zoom);
        let referencing: Vec<&str> = node
            .structure
            .foreign_keys
            .iter()
            .flat_map(|k| k.columns.iter().map(String::as_str))
            .collect();
        let mono = theme.mono_font_family.clone();
        let relation = node.relation.clone();
        let rows: Vec<AnyElement> = if detail {
            let columns = node.structure.columns.iter().map(|column| {
                let marker = if column.primary_key {
                    Some(("PK", theme.warning))
                } else if referencing.contains(&column.name.as_str()) {
                    Some(("FK", theme.info))
                } else {
                    None
                };
                h_flex()
                    .h(px(ROW * zoom))
                    .px(px(PAD * zoom))
                    .gap(px(6. * zoom))
                    .text_size(text)
                    .font_family(mono.clone())
                    .child(
                        div()
                            .w(px(16. * zoom))
                            .flex_shrink_0()
                            .text_size(px(9. * zoom))
                            .font_semibold()
                            .when_some(marker, |this, (label, color)| {
                                this.text_color(color).child(label)
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(!column.nullable, |this| this.font_semibold())
                            .child(column.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(24. * CHAR * zoom))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(theme.muted_foreground)
                            .child(column.data_type.clone()),
                    )
                    .into_any_element()
            });
            let indexes = if self.show_indexes {
                node.index_lines()
            } else {
                Vec::new()
            }
            .into_iter()
            .map(|(line, unique)| {
                h_flex()
                    .h(px(ROW * zoom))
                    .px(px(PAD * zoom))
                    .gap(px(6. * zoom))
                    .text_size(px(11. * zoom))
                    .font_family(mono.clone())
                    .text_color(theme.muted_foreground)
                    .child(
                        div()
                            .w(px(16. * zoom))
                            .flex_shrink_0()
                            .text_size(px(9. * zoom))
                            .font_semibold()
                            .child(if unique { "UQ" } else { "IX" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(line),
                    )
                    .into_any_element()
            });
            columns.chain(indexes).collect()
        } else {
            Vec::new()
        };
        div()
            .id(("diagram-node", ix))
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(node.width * zoom))
            .rounded(px(6. * zoom))
            .border_1()
            .border_color(if selected {
                theme.primary
            } else if related {
                theme.primary.opacity(0.5)
            } else {
                theme.border
            })
            .bg(theme.popover)
            .shadow_md()
            .overflow_hidden()
            .child(
                h_flex()
                    .id(("diagram-header", ix))
                    .h(px(HEADER * zoom))
                    .px(px(PAD * zoom))
                    .gap(px(6. * zoom))
                    .bg(if selected {
                        theme.primary.opacity(0.18)
                    } else {
                        theme.muted
                    })
                    .when(detail, |this| this.border_b_1().border_color(theme.border))
                    .cursor_grab()
                    .text_size(px(13. * zoom))
                    .font_semibold()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(node.relation.display_name()),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.node_down(ix, event, cx)
                        }),
                    )
                    .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                        if event.click_count() >= 2 {
                            cx.emit(DiagramEvent::OpenTable(relation.clone()));
                        }
                    })),
            )
            .children(rows)
            .into_any_element()
    }

    /// The lines, as paths in the canvas's own coordinates, highlighted or
    /// not.
    fn edge_paths(&self, detail: bool) -> Vec<(Vec<(f32, f32)>, bool)> {
        let zoom = self.zoom;
        let row_y = |node: &Node, row: usize| {
            if detail {
                node.y + HEADER + row as f32 * ROW + ROW / 2.
            } else {
                node.y + HEADER / 2.
            }
        };
        self.edges
            .iter()
            .map(|edge| {
                let (from, to) = (&self.nodes[edge.from], &self.nodes[edge.to]);
                let (y1, y2) = (row_y(from, edge.from_row), row_y(to, edge.to_row));
                let points = if edge.from == edge.to {
                    let x = from.x + from.width;
                    vec![(x, y1), (x + 40., y1), (x + 40., y2), (x, y2)]
                } else if to.center_x() >= from.center_x() {
                    let (x1, x2) = (from.x + from.width, to.x);
                    let reach = ((x2 - x1).abs() / 2.).max(40.);
                    vec![(x1, y1), (x1 + reach, y1), (x2 - reach, y2), (x2, y2)]
                } else {
                    let (x1, x2) = (from.x, to.x + to.width);
                    let reach = ((x1 - x2).abs() / 2.).max(40.);
                    vec![(x1, y1), (x1 - reach, y1), (x2 + reach, y2), (x2, y2)]
                };
                let screen = points
                    .into_iter()
                    .map(|(x, y)| (self.pan.0 + x * zoom, self.pan.1 + y * zoom))
                    .collect();
                let lit = self
                    .selected
                    .is_some_and(|s| s == edge.from || s == edge.to);
                (screen, lit)
            })
            .collect()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let zoom = format!("{}%", (self.zoom * 100.).round());
        h_flex()
            .absolute()
            .top_2()
            .right_2()
            .gap_1()
            .p_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background.opacity(0.92))
            .shadow_sm()
            .child(
                Button::new("diagram-fit")
                    .ghost()
                    .xsmall()
                    .label("Fit")
                    .tooltip("Fit every table in view")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.fit();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("diagram-out")
                    .ghost()
                    .xsmall()
                    .label("−")
                    .tooltip("Zoom out (⌘ scroll)")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_by(1. / 1.25, None, cx))),
            )
            .child(
                div()
                    .w(px(44.))
                    .text_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(zoom),
            )
            .child(
                Button::new("diagram-in")
                    .ghost()
                    .xsmall()
                    .label("+")
                    .tooltip("Zoom in (⌘ scroll)")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_by(1.25, None, cx))),
            )
            .child(
                Button::new("diagram-indexes")
                    .ghost()
                    .xsmall()
                    .label("Indexes")
                    .selected(self.show_indexes)
                    .tooltip("Show each table's indexes")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_indexes = !this.show_indexes;
                        // Taller or shorter tables need new room.
                        this.place();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("diagram-layout")
                    .ghost()
                    .xsmall()
                    .label("Arrange")
                    .tooltip("Lay the tables out again, forgetting where they were moved")
                    .on_click(cx.listener(|this, _, _, cx| this.relayout(cx))),
            )
            .child(
                Button::new("diagram-mermaid")
                    .ghost()
                    .xsmall()
                    .label("Copy as Mermaid")
                    .tooltip("Copy the diagram as a Mermaid erDiagram, for docs and AI assistants")
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(this.mermaid()));
                        window.push_notification("Copied the diagram as Mermaid.", cx);
                    })),
            )
            .child(
                Button::new("diagram-reload")
                    .ghost()
                    .xsmall()
                    .icon(assets::IconName::RefreshCw)
                    .tooltip("Load the tables again")
                    .on_click(cx.listener(|this, _, _, cx| this.load(true, cx))),
            )
    }
}

/// Whether two relations are the same table.
fn same(a: &Relation, b: &Relation) -> bool {
    a.name == b.name && a.schema == b.schema
}

/// The foreign keys between the tables shown.
fn edges(nodes: &[Node]) -> Vec<Edge> {
    let mut edges = Vec::new();
    for (from, node) in nodes.iter().enumerate() {
        for key in &node.structure.foreign_keys {
            let target = nodes.iter().position(|n| {
                n.relation.name == key.ref_table
                    && (key.ref_schema.is_none()
                        || n.relation.schema.is_none()
                        || n.relation.schema == key.ref_schema)
            });
            let Some(to) = target else {
                continue;
            };
            let column = |node: &Node, name: Option<&String>| {
                name.and_then(|name| node.structure.columns.iter().position(|c| c.name == *name))
                    .unwrap_or(0)
            };
            edges.push(Edge {
                from,
                from_row: column(node, key.columns.first()),
                to,
                to_row: column(&nodes[to], key.ref_columns.first()),
                name: key.name.clone(),
            });
        }
    }
    edges
}

/// Places the tables in columns: those that refer to nothing on the left,
/// each other one right of everything it refers to. Within a column, tables
/// sit near the tables they're joined to. Tables joined to nothing go in a
/// grid underneath. With a focus, its column is the middle one.
fn layout(nodes: &mut [Node], edges: &[Edge], focus: Option<usize>, indexes: bool) {
    let n = nodes.len();
    if n == 0 {
        return;
    }
    // Rank: how long the chain of references from a table is.
    let mut rank = vec![0usize; n];
    for _ in 0..n.min(64) {
        let mut changed = false;
        for edge in edges.iter().filter(|e| e.from != e.to) {
            if rank[edge.from] < rank[edge.to] + 1 && rank[edge.to] + 1 < n {
                rank[edge.from] = rank[edge.to] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let joined: Vec<bool> = (0..n)
        .map(|i| {
            edges
                .iter()
                .any(|e| e.from != e.to && (e.from == i || e.to == i))
        })
        .collect();
    if let Some(focus) = focus {
        // Around a table: what it refers to left, it, what refers to it right.
        for (i, rank) in rank.iter_mut().enumerate() {
            *rank = if i == focus {
                1
            } else if edges.iter().any(|e| e.from == focus && e.to == i) {
                0
            } else {
                2
            };
        }
    }
    let columns = rank.iter().copied().max().unwrap_or(0) + 1;
    let mut by_rank: Vec<Vec<usize>> = vec![Vec::new(); columns];
    for i in 0..n {
        if joined[i] || focus.is_some() {
            by_rank[rank[i]].push(i);
        }
    }
    for column in &mut by_rank {
        column.sort_by_key(|&i| nodes[i].relation.display_name().to_lowercase());
    }
    // A few sweeps placing each table by the average place of its neighbours.
    let mut order: Vec<f32> = vec![0.; n];
    for _ in 0..4 {
        for column in &by_rank {
            for (place, &i) in column.iter().enumerate() {
                order[i] = place as f32;
            }
        }
        for column in by_rank.iter_mut() {
            let weight: HashMap<usize, f32> = column
                .iter()
                .map(|&i| {
                    let neighbours: Vec<f32> = edges
                        .iter()
                        .filter_map(|e| {
                            (e.from == i && e.to != i)
                                .then_some(e.to)
                                .or((e.to == i && e.from != i).then_some(e.from))
                        })
                        .map(|j| order[j])
                        .collect();
                    let mean = if neighbours.is_empty() {
                        order[i]
                    } else {
                        neighbours.iter().sum::<f32>() / neighbours.len() as f32
                    };
                    (i, mean)
                })
                .collect();
            column.sort_by(|a, b| weight[a].total_cmp(&weight[b]));
        }
    }
    let mut x = 0.;
    let mut bottom: f32 = 0.;
    for column in &by_rank {
        let width = column.iter().map(|&i| nodes[i].width).fold(0., f32::max);
        let mut y = 0.;
        for &i in column {
            nodes[i].x = x;
            nodes[i].y = y;
            y += nodes[i].height(true, indexes) + GAP_Y;
        }
        bottom = bottom.max(y);
        if !column.is_empty() {
            x += width + GAP_X;
        }
    }
    // The rest in rows underneath, about as wide as the columns above.
    let loose: Vec<usize> = (0..n).filter(|&i| !joined[i] && focus.is_none()).collect();
    let row_width = x.max(1600.);
    let (mut lx, mut ly, mut row_height) =
        (0., bottom + if bottom > 0. { GAP_Y * 2. } else { 0. }, 0.);
    let mut loose = loose;
    loose.sort_by_key(|&i| nodes[i].relation.display_name().to_lowercase());
    for i in loose {
        if lx > 0. && lx + nodes[i].width > row_width {
            lx = 0.;
            ly += row_height + GAP_Y;
            row_height = 0.;
        }
        nodes[i].x = lx;
        nodes[i].y = ly;
        lx += nodes[i].width + GAP_X / 2.;
        row_height = f32::max(row_height, nodes[i].height(true, indexes));
    }
}

impl Focusable for Diagram {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Diagram {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_fit && matches!(self.state, State::Ready) {
            if f32::from(self.bounds.get().size.width) > 10. {
                self.fit();
                self.needs_fit = false;
            } else {
                // The canvas hasn't been laid out yet; fit on the next frame.
                cx.on_next_frame(window, |_, _, cx| cx.notify());
            }
        }
        let detail = self.zoom >= DETAIL_ZOOM;
        let bounds = self.bounds.get();
        let (view_w, view_h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        // Only the tables in view are drawn.
        let visible: Vec<usize> = (0..self.nodes.len())
            .filter(|&i| {
                let node = &self.nodes[i];
                let (x, y) = (
                    self.pan.0 + node.x * self.zoom,
                    self.pan.1 + node.y * self.zoom,
                );
                let (w, h) = (
                    node.width * self.zoom,
                    node.height(detail, self.show_indexes) * self.zoom,
                );
                view_w < 10. || (x + w > 0. && y + h > 0. && x < view_w && y < view_h)
            })
            .collect();
        let nodes: Vec<AnyElement> = visible
            .into_iter()
            .map(|i| self.render_node(i, detail, cx))
            .collect();
        let toolbar =
            matches!(self.state, State::Ready).then(|| self.render_toolbar(cx).into_any_element());
        let paths = self.edge_paths(detail);
        let theme = cx.theme();
        let (line, lit_line) = (theme.muted_foreground.opacity(0.55), theme.primary);
        let store = self.bounds.clone();
        let edges = canvas(
            move |bounds, _, _| store.set(bounds),
            move |bounds, _, window, _| {
                let at =
                    |(x, y): (f32, f32)| point(bounds.origin.x + px(x), bounds.origin.y + px(y));
                for (points, lit) in paths {
                    let [a, b, c, d] = [points[0], points[1], points[2], points[3]];
                    let mut path = PathBuilder::stroke(px(if lit { 2. } else { 1.4 }));
                    path.move_to(at(a));
                    path.cubic_bezier_to(at(d), at(b), at(c));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, if lit { lit_line } else { line });
                    }
                    // A fork where the many rows are, a bar where the one is.
                    let toward = if b.0 >= a.0 { 1. } else { -1. };
                    let mut fork = PathBuilder::stroke(px(1.4));
                    for dy in [-5., 0., 5.] {
                        fork.move_to(at((a.0 + toward * 9., a.1)));
                        fork.line_to(at((a.0, a.1 + dy)));
                    }
                    let back = if c.0 >= d.0 { 1. } else { -1. };
                    fork.move_to(at((d.0 + back * 7., d.1 - 5.)));
                    fork.line_to(at((d.0 + back * 7., d.1 + 5.)));
                    if let Ok(path) = fork.build() {
                        window.paint_path(path, if lit { lit_line } else { line });
                    }
                }
            },
        )
        .absolute()
        .size_full();

        let overlay = match &self.state {
            State::Loading { done, total } => Some(if *total == 0 {
                "Listing tables…".to_string()
            } else {
                format!("Reading table {done} of {total}…")
            }),
            State::Failed(error) => Some(format!("Couldn't load the tables: {error}")),
            State::Ready if self.nodes.is_empty() => Some(match &self.scope {
                Scope::Around(_) => "This table has no foreign keys, and none refer to it.".into(),
                _ => "No tables here.".into(),
            }),
            State::Ready => None,
        };

        div()
            .id("diagram")
            .key_context("Diagram")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme.background)
            .cursor(if matches!(self.drag, Some(Drag::Pan { .. })) {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::Arrow
            })
            .child(edges)
            .children(nodes)
            .when_some(overlay, |this, text| {
                this.child(
                    div()
                        .absolute()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(text),
                )
            })
            .children(toolbar)
            .when(self.left_out > 0, |this| {
                this.child(
                    div()
                        .absolute()
                        .bottom_2()
                        .left_2()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(format!(
                            "{} more tables weren't loaded; a diagram shows at most {MAX_TABLES}.",
                            self.left_out
                        )),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.mouse_down(event, cx)
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &MouseMoveEvent, _, cx| this.mouse_move(event, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.mouse_up(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.mouse_up(cx)),
            )
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, window, cx| {
                this.scroll(event, window, cx)
            }))
    }
}

impl BasePanel for Diagram {
    fn panel_name(&self) -> &'static str {
        "diagram"
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            note_active(cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new(self.panel_name());
        let schema = match &self.scope {
            Scope::Schema(schema) => Some(schema.clone()),
            _ => None,
        };
        state.info = PanelInfo::panel(serde_json::json!({
            "connection": self.source.id,
            "schema": schema,
        }));
        state
    }
}

impl Panel for Diagram {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .gap_1p5()
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(component::Icon::new(assets::IconName::Workflow).small()),
            )
            .children(source_dot(&self.source, cx))
            .child(self.heading())
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

/// Where tables were moved to, by connection and diagram, in
/// `diagrams.json` in the config directory.
mod positions {
    use super::*;

    /// Connection id → diagram → table → top left.
    type Saved = BTreeMap<String, BTreeMap<String, BTreeMap<String, (f32, f32)>>>;

    fn path() -> Option<PathBuf> {
        crate::paths::config_dir().map(|dir| dir.join("diagrams.json"))
    }

    fn read() -> Saved {
        path()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn load(connection: &str, diagram: &str) -> BTreeMap<String, (f32, f32)> {
        read()
            .get(connection)
            .and_then(|d| d.get(diagram))
            .cloned()
            .unwrap_or_default()
    }

    /// Remembers a diagram's arrangement, or forgets it when empty.
    pub fn save(connection: &str, diagram: &str, at: BTreeMap<String, (f32, f32)>) {
        let mut saved = read();
        let diagrams = saved.entry(connection.to_string()).or_default();
        if at.is_empty() {
            diagrams.remove(diagram);
        } else {
            diagrams.insert(diagram.to_string(), at);
        }
        saved.retain(|_, d| !d.is_empty());
        let Some(path) = path() else {
            return;
        };
        let written = serde_json::to_string(&saved)
            .map_err(anyhow::Error::from)
            .and_then(|json| {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let temp = path.with_extension("json.tmp");
                fs::write(&temp, json)?;
                fs::rename(&temp, &path)?;
                Ok(())
            });
        if let Err(error) = written {
            tracing::warn!(%error, "couldn't save the diagram's arrangement");
        }
    }
}
