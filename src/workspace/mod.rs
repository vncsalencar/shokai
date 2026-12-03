//! The window once a connection or a project is open: the dock. Tables sit
//! in a dock on the left; queries, tables and notebooks are panels in the
//! middle that can be dragged into tabs or splits, so several things are on
//! screen at once. A project holds several connections; every tab belongs to
//! one of them. The arrangement is saved per connection, or per project.

mod complete;
mod diagram;
mod edits;
pub mod export;
mod filter_bar;
mod grid;
pub mod history;
mod json_text;
mod modal;
mod motion;
mod notebook;
mod palette;
mod picker;
mod query_tab;
mod results;
mod row_keys;
mod safety;
mod sidebar;
mod structure;
mod table_tab;
mod value_panel;
mod zoom;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{
    ClosePanel, DockArea, DockAreaState, DockEvent, DockLayout, DockPlacement, DockSkin,
    InsertTarget, PaneRef, PanelId, PanelInfo, PanelStyle, panel_handle, register_panel,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, TitleBar, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::connections::{Project, Safety, SavedConnection, Store, Tag};
use crate::db::{DriverKind, Relation, RelationKind};
use crate::session::Session;
use crate::settings::{LastOpened, Settings, ui_px};
use diagram::{Diagram, DiagramEvent, Scope as DiagramScope};
use notebook::{Notebook, NotebookEvent, NotebookInfo};
use query_tab::{QueryTab, QueryTabEvent};
use sidebar::{Folds, Sidebar, SidebarEvent, Status as SourceStatus};
use table_tab::{TableTab, TableTabEvent};

actions!(
    shokai,
    [
        RunQuery,
        NewQueryTab,
        CommitChanges,
        EditCell,
        CancelEdit,
        CommitEditAndMove,
        OpenNotebook,
        NewNotebook,
        RunCell,
        RunCellAndNext,
        RunCellAndInsert,
        ToggleSidebar,
        OpenPalette,
        ReloadTables,
        SaveNow,
        NextTab,
        PrevTab,
        ToggleFilters,
        OpenFile,
        SaveFile,
        SaveFileAs,
        ShowHistory,
        ToggleValuePanel,
        EditCellInPanel,
        ApplyValue,
        CancelValue
    ]
);

/// Bump when a saved layout can no longer be read by this build.
const LAYOUT_VERSION: usize = 1;
const SIDEBAR_WIDTH: f32 = 260.;
/// The sidebar can't be dragged past this share of the window.
const SIDEBAR_MAX_SHARE: f32 = 0.45;
const SIDEBAR_MAX_WIDTH: f32 = 600.;

/// Which connection something belongs to, for the dot that marks it and
/// the layout file that remembers it.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub name: SharedString,
    pub tag: Tag,
    pub kind: DriverKind,
    pub safety: Safety,
}

impl Source {
    pub fn of(session: &Session) -> Self {
        Self {
            id: session.id.clone(),
            name: session.label().into(),
            tag: session.tag,
            kind: session.kind,
            safety: session.safety,
        }
    }

    /// The connection's colour label, or its driver's colour without one.
    pub fn color(&self, cx: &App) -> Hsla {
        crate::connections::tag_color(self.tag)
            .unwrap_or_else(|| crate::connections::driver_color(self.kind, cx))
    }
}

/// The connections of the open window, for tabs that mark theirs and offer
/// the others.
#[derive(Default)]
pub struct OpenSources(pub Vec<Source>);

impl Global for OpenSources {}

impl OpenSources {
    /// Whether there is more than one, so tabs say which theirs is.
    pub fn several(cx: &App) -> bool {
        cx.try_global::<OpenSources>()
            .is_some_and(|s| s.0.len() > 1)
    }
}

/// A tab's icon: muted, or while the tab is at work, in the accent colour
/// and breathing.
pub fn tab_icon(icon: assets::IconName, busy: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let icon = div()
        .text_color(if busy {
            theme.primary
        } else {
            theme.muted_foreground
        })
        .child(component::Icon::new(icon).small());
    if busy {
        motion::pulse(icon, "busy").into_any_element()
    } else {
        icon.into_any_element()
    }
}

/// A tab's connection as a coloured dot, when the window has several.
pub fn source_dot(source: &Source, cx: &App) -> Option<Div> {
    OpenSources::several(cx).then(|| {
        div()
            .size(rems(0.45))
            .flex_shrink_0()
            .rounded_full()
            .bg(source.color(cx))
    })
}

/// What a workspace opens with.
pub enum Opening {
    /// A connection already open, from the connections screen or the
    /// command line.
    Connection(Session),
    /// A saved project; its connections open from the workspace.
    Project(Project),
}

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-enter", RunQuery, None),
        KeyBinding::new("ctrl-enter", RunQuery, None),
        KeyBinding::new("cmd-t", NewQueryTab, None),
        KeyBinding::new("ctrl-t", NewQueryTab, None),
        KeyBinding::new("cmd-w", ClosePanel, None),
        KeyBinding::new("ctrl-w", ClosePanel, None),
        KeyBinding::new("cmd-s", CommitChanges, None),
        KeyBinding::new("ctrl-s", CommitChanges, None),
        KeyBinding::new("cmd-shift-n", OpenNotebook, None),
        KeyBinding::new("ctrl-shift-n", OpenNotebook, None),
        KeyBinding::new("cmd-alt-n", NewNotebook, None),
        KeyBinding::new("ctrl-alt-n", NewNotebook, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("cmd-p", OpenPalette, None),
        KeyBinding::new("ctrl-p", OpenPalette, None),
        KeyBinding::new("cmd-k", OpenPalette, None),
        KeyBinding::new("ctrl-k", OpenPalette, None),
        // Ctrl-Tab as in browsers and editors; ⌘⇧] and ⌘⇧[ as in macOS apps.
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("ctrl-pagedown", NextTab, None),
        KeyBinding::new("ctrl-pageup", PrevTab, None),
        KeyBinding::new("cmd-}", NextTab, None),
        KeyBinding::new("cmd-{", PrevTab, None),
        KeyBinding::new("cmd-o", OpenFile, None),
        KeyBinding::new("ctrl-o", OpenFile, None),
        KeyBinding::new("cmd-s", SaveFile, Some("QueryTab")),
        KeyBinding::new("ctrl-s", SaveFile, Some("QueryTab")),
        KeyBinding::new("cmd-shift-s", SaveFileAs, Some("QueryTab")),
        KeyBinding::new("ctrl-shift-s", SaveFileAs, Some("QueryTab")),
        KeyBinding::new("cmd-y", ShowHistory, None),
        KeyBinding::new("ctrl-y", ShowHistory, None),
        KeyBinding::new("cmd-f", ToggleFilters, Some("TableTab")),
        KeyBinding::new("ctrl-f", ToggleFilters, Some("TableTab")),
        KeyBinding::new("cmd-r", ReloadTables, None),
        KeyBinding::new("ctrl-r", ReloadTables, None),
        // Notebook cells follow Jupyter. These are bound on the cell's own
        // editor context, registered after the editor's bindings, so they
        // win over the newline the editor would otherwise insert.
        KeyBinding::new("shift-enter", RunCellAndNext, Some("Notebook > Input")),
        KeyBinding::new("alt-enter", RunCellAndInsert, Some("Notebook > Input")),
        KeyBinding::new("ctrl-enter", RunCell, Some("Notebook > Input")),
        KeyBinding::new("cmd-enter", RunCell, Some("Notebook > Input")),
        // The grid's own bindings, and those of the input a cell is edited
        // in. The input handles Escape and Tab first and passes them on.
        KeyBinding::new("enter", EditCell, Some("DataTable")),
        KeyBinding::new("escape", CancelEdit, Some("CellEditor")),
        KeyBinding::new("tab", CommitEditAndMove, Some("CellEditor")),
        // Shift-Enter edits in the value panel, which JSON values always do.
        KeyBinding::new("shift-enter", EditCellInPanel, Some("DataTable")),
        KeyBinding::new("cmd-i", ToggleValuePanel, None),
        KeyBinding::new("ctrl-i", ToggleValuePanel, None),
        // Bound on the panel's editor itself, so they win over the newline
        // the editor would insert; Escape comes once the editor passes it on.
        KeyBinding::new("cmd-enter", ApplyValue, Some("ValuePanel > Input")),
        KeyBinding::new("ctrl-enter", ApplyValue, Some("ValuePanel > Input")),
        KeyBinding::new("escape", CancelValue, Some("ValuePanel")),
    ]);
    modal::init(cx);
    sidebar::init(cx);
    register_panels(cx);
}

/// A shortcut as the platform writes it: ⌘S on macOS, Ctrl+S elsewhere.
pub fn shortcut(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        let key = key.replace('↵', "Enter").replace('⇧', "Shift+");
        format!("Ctrl+{key}")
    }
}

pub fn format_elapsed(elapsed: Duration) -> String {
    if elapsed < Duration::from_millis(1) {
        format!("{} µs", elapsed.as_micros())
    } else if elapsed < Duration::from_secs(1) {
        format!("{} ms", elapsed.as_millis())
    } else {
        format!("{:.2} s", elapsed.as_secs_f64())
    }
}

/// A database error, shown above the grid it belongs to. A new error
/// rises in; the same one drawn again stays put.
pub fn error_banner(error: SharedString, cx: &App) -> impl IntoElement {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    error.hash(&mut hasher);
    let id = ("error-banner", hasher.finish() as usize);
    let theme = cx.theme();
    let banner = h_flex()
        .gap_2()
        .px_3()
        .py_2()
        .bg(theme.danger.opacity(0.12))
        .border_b_1()
        .border_color(theme.danger.opacity(0.4))
        .text_sm()
        .text_color(theme.danger)
        .font_family(theme.mono_font_family.clone())
        .child(component::Icon::new(assets::IconName::CircleAlert).small())
        .child(div().flex_1().child(error));
    motion::enter(banner, id)
}

/// Asks for a name in a small dialog. `done` runs with the answer when it is
/// confirmed with the button or Enter; nothing runs on cancel.
pub fn prompt_name(
    title: &'static str,
    current: &str,
    window: &mut Window,
    cx: &mut App,
    done: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Name")
            .default_value(current.to_string())
    });
    let done = std::rc::Rc::new(done);
    // Enter in the field confirms like the button does.
    let on_enter = {
        let field = input.clone();
        let done = done.clone();
        cx.subscribe(&input, move |_, event, cx| {
            if let InputEvent::PressEnter { .. } = event {
                let name = field.read(cx).value().to_string();
                let done = done.clone();
                cx.defer(move |cx| {
                    if let Some(handle) = cx.active_window() {
                        handle
                            .update(cx, |_, window, cx| {
                                window.close_dialog(cx);
                                done(name.clone(), window, cx);
                            })
                            .ok();
                    }
                });
            }
        })
    };
    // The dialog takes focus as it opens; the field takes it back a moment
    // later, with the name selected so typing replaces it.
    let handle = window.window_handle();
    let field = input.clone();
    cx.defer(move |cx| {
        handle
            .update(cx, |_, window, cx| {
                field.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
            })
            .ok();
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let input = input.clone();
        let done = done.clone();
        let _keep = &on_enter;
        dialog
            .title(title)
            .w(px(420.))
            .content({
                let input = input.clone();
                let done = done.clone();
                move |content, _, _| {
                    // A small Save in the field, so it's clear the name
                    // needs confirming, and how to do it from the keyboard.
                    let save = {
                        let input = input.clone();
                        let done = done.clone();
                        Button::new("save-name")
                            .primary()
                            .xsmall()
                            .label("Save  ↵")
                            .on_click(move |_, window, cx| {
                                let name = input.read(cx).value().to_string();
                                window.close_dialog(cx);
                                done(name, window, cx);
                            })
                    };
                    content.child(Input::new(&input).suffix(save))
                }
            })
            .on_ok(move |_, window, cx| {
                let name = input.read(cx).value().to_string();
                done(name, window, cx);
                true
            })
    });
}

/// The panel shown last, which shortcuts and the status bar act on. Each
/// panel records itself here when the dock activates it.
struct ActivePanel(Option<PanelId>);

impl Global for ActivePanel {}

pub fn note_active<T: 'static>(cx: &mut Context<T>) {
    let id = PanelId::from(cx.entity_id());
    cx.set_global(ActivePanel(Some(id)));
}

fn active_panel(cx: &App) -> Option<PanelId> {
    cx.try_global::<ActivePanel>().and_then(|active| active.0)
}

/// What a saved layout is rebuilt from: the sessions, and the sidebar the
/// workspace already made. Panels built during the load are collected here
/// for the workspace to adopt.
struct Restoring {
    sessions: Vec<Session>,
    sidebar: Entity<Sidebar>,
    panels: Vec<TabContent>,
}

impl Global for Restoring {}

impl Restoring {
    /// The session a saved panel belonged to, or the first one: a layout
    /// from before projects names none, and a connection taken out of the
    /// project hands its tabs to the first.
    fn session(cx: &App, info: &serde_json::Value) -> Session {
        let restoring = cx.global::<Restoring>();
        info["connection"]
            .as_str()
            .and_then(|id| restoring.sessions.iter().find(|s| s.id == id))
            .unwrap_or(&restoring.sessions[0])
            .clone()
    }
}

fn register_panels(cx: &mut App) {
    register_panel(cx, "sidebar", |_, _, cx| {
        panel_handle(cx.global::<Restoring>().sidebar.clone())
    });
    register_panel(cx, "query", |ctx, window, cx| {
        let info = panel_info(ctx.info());
        let number = info["number"].as_u64().unwrap_or(1) as usize;
        let name = info["name"].as_str().map(str::to_string);
        let sql = info["sql"].as_str().map(str::to_string);
        // A query tab has a connection of its own; see `session`.
        let session = Restoring::session(cx, &info);
        let connection = session.open_connection();
        let source = Source::of(&session);
        let file = info["file"].as_str().map(PathBuf::from);
        let saved = info["saved"].as_str().map(str::to_string);
        let tab = cx.new(|cx| {
            let mut tab = QueryTab::new(number, name, source, connection, sql, window, cx);
            if let (Some(file), Some(saved)) = (file, saved) {
                tab.bind_file(file, saved, cx);
            }
            tab
        });
        cx.global_mut::<Restoring>()
            .panels
            .push(TabContent::Query(tab.clone()));
        panel_handle(tab)
    });
    register_panel(cx, "table", |ctx, window, cx| {
        let info = panel_info(ctx.info());
        let relation = Relation {
            schema: info["schema"].as_str().map(str::to_string),
            name: info["name"].as_str().unwrap_or_default().to_string(),
            kind: if info["view"].as_bool().unwrap_or(false) {
                RelationKind::View
            } else {
                RelationKind::Table
            },
        };
        let preview = info["preview"].as_bool().unwrap_or(false);
        let session = Restoring::session(cx, &info);
        let source = Source::of(&session);
        let connection = session.tables.clone();
        let tab = cx.new(|cx| TableTab::new(relation, source, connection, preview, window, cx));
        cx.global_mut::<Restoring>()
            .panels
            .push(TabContent::Table(tab.clone()));
        panel_handle(tab)
    });
    register_panel(cx, "diagram", |ctx, _, cx| {
        let info = panel_info(ctx.info());
        let session = Restoring::session(cx, &info);
        let scope = match info["schema"].as_str() {
            Some(schema) => DiagramScope::Schema(schema.to_string()),
            None => DiagramScope::Database,
        };
        let tab =
            cx.new(|cx| Diagram::new(Source::of(&session), session.tables.clone(), scope, cx));
        cx.global_mut::<Restoring>()
            .panels
            .push(TabContent::Diagram(tab.clone()));
        panel_handle(tab)
    });
    register_panel(cx, "notebook", |ctx, window, cx| {
        let info = panel_info(ctx.info());
        let id = info["id"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(notebook::new_id);
        let name = info["name"].as_str().unwrap_or("Notebook").to_string();
        let session = Restoring::session(cx, &info);
        let tab = cx.new(|cx| Notebook::new(&session, id, name, window, cx));
        cx.global_mut::<Restoring>()
            .panels
            .push(TabContent::Notebook(tab.clone()));
        panel_handle(tab)
    });
}

/// What a window keeps besides its dock layout, in a file next to it.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct WindowState {
    /// The connection new queries go to.
    #[serde(default)]
    current: Option<String>,
    #[serde(default)]
    folds: Folds,
}

/// Where a workspace's layout is kept: under the project, or under its
/// single connection.
fn layout_path(sessions: &[Session], project: Option<&Project>) -> Option<PathBuf> {
    let key = match project {
        Some(project) => project.layout_key(),
        None => sessions.first()?.id.clone(),
    };
    crate::paths::config_dir().map(|dir| dir.join("layouts").join(format!("{key}.json")))
}

fn panel_info(info: &PanelInfo) -> serde_json::Value {
    match info {
        PanelInfo::Panel(value) => value.clone(),
        _ => serde_json::Value::Null,
    }
}

pub enum WorkspaceEvent {
    Disconnect,
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

#[derive(Clone)]
enum TabContent {
    Query(Entity<QueryTab>),
    Table(Entity<TableTab>),
    Notebook(Entity<Notebook>),
    Diagram(Entity<Diagram>),
}

impl TabContent {
    fn panel_id(&self) -> PanelId {
        PanelId::from(match self {
            TabContent::Query(tab) => tab.entity_id(),
            TabContent::Table(tab) => tab.entity_id(),
            TabContent::Notebook(tab) => tab.entity_id(),
            TabContent::Diagram(tab) => tab.entity_id(),
        })
    }

    fn handle(&self) -> std::sync::Arc<dyn gpui_kit::component::dock::BasePanelView> {
        match self {
            TabContent::Query(tab) => panel_handle(tab.clone()),
            TabContent::Table(tab) => panel_handle(tab.clone()),
            TabContent::Notebook(tab) => panel_handle(tab.clone()),
            TabContent::Diagram(tab) => panel_handle(tab.clone()),
        }
    }

    /// The relation a table tab shows, with its connection's id.
    fn relation(&self, cx: &App) -> Option<(String, Relation)> {
        match self {
            TabContent::Query(_) | TabContent::Notebook(_) | TabContent::Diagram(_) => None,
            TabContent::Table(tab) => {
                let tab = tab.read(cx);
                Some((tab.source.id.clone(), tab.relation.clone()))
            }
        }
    }

    fn source<'a>(&self, cx: &'a App) -> &'a Source {
        match self {
            TabContent::Query(tab) => &tab.read(cx).source,
            TabContent::Table(tab) => &tab.read(cx).source,
            TabContent::Notebook(tab) => &tab.read(cx).source,
            TabContent::Diagram(tab) => &tab.read(cx).source,
        }
    }

    /// The tab's title and icon, for the palette.
    fn label(&self, cx: &App) -> (SharedString, assets::IconName) {
        match self {
            TabContent::Query(tab) => (tab.read(cx).tab_title(), assets::IconName::SquareTerminal),
            TabContent::Table(tab) => {
                let tab = tab.read(cx);
                let icon = crate::assets::relation_icon(tab.relation.kind);
                (tab.tab_title(), icon)
            }
            TabContent::Notebook(tab) => (
                tab.read(cx).name.clone().into(),
                assets::IconName::NotebookPen,
            ),
            TabContent::Diagram(tab) => (tab.read(cx).heading(), assets::IconName::Workflow),
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            TabContent::Query(tab) => tab.update(cx, |tab, cx| tab.focus(window, cx)),
            TabContent::Table(tab) => tab.update(cx, |tab, cx| tab.focus(window, cx)),
            TabContent::Notebook(tab) => tab.update(cx, |tab, cx| tab.focus(window, cx)),
            TabContent::Diagram(tab) => {
                let handle = tab.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
        }
    }

    fn remove_from(&self, area: &mut DockArea, window: &mut Window, cx: &mut Context<DockArea>) {
        match self {
            TabContent::Query(tab) => area.remove_panel(tab.clone(), window, cx),
            TabContent::Table(tab) => area.remove_panel(tab.clone(), window, cx),
            TabContent::Notebook(tab) => area.remove_panel(tab.clone(), window, cx),
            TabContent::Diagram(tab) => area.remove_panel(tab.clone(), window, cx),
        }
    }
}

pub struct Workspace {
    /// The connections, in the order the sidebar lists them.
    sessions: Vec<Session>,
    /// The project open, when it is one.
    project: Option<Project>,
    /// The connection new queries and notebooks go to: the one of the tab
    /// used last, or picked last in the sidebar.
    current: String,
    area: Entity<DockArea>,
    sidebar: Entity<Sidebar>,
    /// Every panel in the dock. Pruned against the dock before use, since a
    /// closed tab is only known by its absence.
    panels: Vec<TabContent>,
    next_query: usize,
    layout_path: Option<PathBuf>,
    /// Bumped on every change; a pending save only writes if it still holds.
    save_generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(opening: Opening, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (area, skin) = DockSkin::dock_area("workspace", Some(LAYOUT_VERSION), window, cx);
        skin.set_panel_style(PanelStyle::TabBar, cx);
        skin.set_close_button_visible(true, cx);
        // The title bar has the sidebar toggle; the dock's own, which sits in
        // whichever tab bar borders the sidebar, would be a second one.
        skin.set_toggle_button_visible(false, cx);
        let sidebar = cx.new(|cx| Sidebar::new(window, cx));

        let (sessions, project) = match opening {
            Opening::Connection(session) => (vec![session], None),
            Opening::Project(project) => {
                let mut store = Store::load_default();
                // Not worth failing the project over.
                store.touch_project(&project.id).ok();
                let sessions: Vec<Session> = store
                    .project_connections(&project)
                    .iter()
                    .map(crate::connections::deferred_session)
                    .collect();
                (sessions, Some(project))
            }
        };
        let current = sessions.first().map(|s| s.id.clone()).unwrap_or_default();
        let layout_path = layout_path(&sessions, project.as_ref());

        let subscriptions = vec![
            cx.subscribe_in(&area, window, |this, _, event, window, cx| {
                if let DockEvent::LayoutChanged = event {
                    this.clamp_sidebar(window, cx);
                    this.schedule_save(cx);
                    cx.notify();
                }
            }),
            cx.observe_in(&area, window, |this, _, window, cx| {
                this.clamp_sidebar(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&sidebar, window, Self::on_sidebar),
        ];

        // Saves are delayed to coalesce typing; a quit inside that delay
        // would lose the last change, so quitting writes everything now.
        cx.on_app_quit(|this, cx| {
            this.flush_saves(cx);
            async {}
        })
        .detach();

        let mut workspace = Self {
            sessions: Vec::new(),
            project,
            current,
            area,
            sidebar,
            panels: Vec::new(),
            next_query: 1,
            layout_path,
            save_generation: 0,
            _subscriptions: subscriptions,
        };
        for session in sessions {
            workspace.adopt(session, window, cx);
        }
        if workspace.sessions.is_empty() {
            // Every connection of the project has been deleted.
            cx.defer_in(window, |this, _, cx| this.disconnect(cx));
            return workspace;
        }
        workspace.restore_window_state(cx);
        workspace.remember_opened(cx);
        if !workspace.restore_layout(window, cx) {
            workspace.default_layout(window, cx);
        }
        // With nothing focused, the workspace's shortcuts have nowhere to
        // arrive: a restored layout focuses nothing, and closing a tab or a
        // dialog can leave focus nowhere. The tab on show takes it then.
        // A window in the background is left alone; see the editor's
        // focus parking in `modal`.
        cx.on_focus_lost(window, |this, window, cx| {
            if window.is_window_active()
                && let Some(tab) = this.shown_tab(cx)
            {
                tab.focus(window, cx);
            }
        })
        .detach();
        cx.defer_in(window, |this, window, cx| {
            if window.focused(cx).is_none()
                && let Some(tab) = this.shown_tab(cx)
            {
                tab.focus(window, cx);
            }
        });
        workspace
    }

    /// The tab used last, or else the one on show in the first group.
    fn shown_tab(&mut self, cx: &App) -> Option<TabContent> {
        if let Some(tab) = self.active(cx) {
            return Some(tab.clone());
        }
        let area = self.area.read(cx);
        let mut shown = None;
        area.layout(DockPlacement::Center)?
            .root()
            .walk(&mut |node| {
                if let (None, PaneRef::Tabs { panels, active_ix }) = (shown, node.kind()) {
                    shown = panels.get(active_ix).or(panels.first()).copied();
                }
            });
        let id = shown?;
        self.panels.iter().find(|p| p.panel_id() == id).cloned()
    }

    fn state_path(&self) -> Option<PathBuf> {
        self.layout_path
            .as_ref()
            .map(|path| path.with_extension("state.json"))
    }

    /// Puts back the folds and the connection in use, as they were left.
    fn restore_window_state(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self
            .state_path()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<WindowState>(&text).ok())
        else {
            return;
        };
        if let Some(current) = state.current.filter(|id| self.session(id).is_some()) {
            self.current = current;
        }
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.restore_folds(state.folds, cx));
    }

    /// Takes a session in: lists it in the sidebar, and its relations once
    /// it connects, if it hasn't yet.
    fn adopt(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        let ready = session.listed;
        let status = match (&session.relations_error, ready) {
            (Some(error), _) => SourceStatus::Failed(error.clone().into()),
            (None, true) => SourceStatus::Ready,
            (None, false) => SourceStatus::Loading,
        };
        let source = Source::of(&session);
        let relations = session.relations.clone();
        let id = session.id.clone();
        complete::Catalog::set(
            &id,
            session.kind,
            relations.clone(),
            session.connection.clone(),
            cx,
        );
        self.sessions.push(session);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.add_source(source, status, relations, cx);
        });
        self.sync_sources(cx);
        if !ready {
            self.refresh_source(&id, window, cx);
        }
    }

    /// Tells the sidebar and the tabs which connections there are.
    fn sync_sources(&mut self, cx: &mut Context<Self>) {
        let sources: Vec<Source> = self.sessions.iter().map(Source::of).collect();
        let show = self.project.is_some() || sources.len() > 1;
        cx.set_global(OpenSources(sources));
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_show_sources(show, cx));
        cx.refresh_windows();
    }

    fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    /// The connection new things go to.
    fn current_session(&self) -> &Session {
        self.session(&self.current).unwrap_or(&self.sessions[0])
    }

    fn on_sidebar(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::Open {
                source,
                relation,
                pin,
            } => {
                self.current = source.clone();
                self.open_relation(source.clone(), relation.clone(), *pin, window, cx);
            }
            SidebarEvent::NewQuery(id) => {
                self.current = id.clone();
                self.new_query_tab(None, false, window, cx);
            }
            SidebarEvent::OpenNotebook(id) => {
                self.current = id.clone();
                self.open_notebook(window, cx);
            }
            SidebarEvent::Reload(id) => self.refresh_source(id, window, cx),
            SidebarEvent::Remove(id) => self.remove_connection(id, window, cx),
            SidebarEvent::OpenDatabase(id) => self.open_database(id.clone(), window, cx),
            SidebarEvent::OpenDiagram { source, schema } => {
                self.current = source.clone();
                self.open_diagram(source.clone(), schema.clone(), window, cx);
            }
            SidebarEvent::AddConnection => self.pick_connection(window, cx),
            SidebarEvent::FoldsChanged => self.schedule_save(cx),
        }
    }

    /// Reads the layout saved for this connection, if there is one that this
    /// build can still read. Panels are rebuilt from what they saved.
    fn restore_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(state) = self
            .layout_path
            .as_ref()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<DockAreaState>(&text).ok())
        else {
            return false;
        };
        if state.version != Some(LAYOUT_VERSION) {
            return false;
        }
        cx.set_global(Restoring {
            sessions: self.sessions.clone(),
            sidebar: self.sidebar.clone(),
            panels: Vec::new(),
        });
        let loaded = self
            .area
            .update(cx, |area, cx| area.load(state, window, cx));
        let restoring = cx.remove_global::<Restoring>();
        if let Err(error) = loaded {
            tracing::warn!(%error, "saved layout couldn't be loaded");
            return false;
        }
        self.panels = restoring.panels;
        for panel in self.panels.clone() {
            match panel {
                TabContent::Notebook(tab) => self.watch_notebook(&tab, window, cx),
                TabContent::Query(tab) => self.watch_query(&tab, cx),
                TabContent::Table(tab) => self.watch_table(&tab, window, cx),
                TabContent::Diagram(tab) => self.watch_diagram(&tab, window, cx),
            }
        }
        self.next_query = self
            .panels
            .iter()
            .filter_map(|p| match p {
                TabContent::Query(tab) => Some(tab.read(cx).number),
                _ => None,
            })
            .max()
            .map_or(1, |n| n + 1);

        // Whatever the file lacked is put back: the sidebar, and something in
        // the middle to look at.
        let (has_sidebar, center_empty) = self.area.update(cx, |area, cx| {
            (
                area.has_dock(DockPlacement::Left),
                area.is_empty(DockPlacement::Center, cx),
            )
        });
        if !has_sidebar {
            self.install_sidebar(window, cx);
        }
        if center_empty {
            self.open_first_panel(window, cx);
        }
        true
    }

    fn default_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.install_sidebar(window, cx);
        self.open_first_panel(window, cx);
    }

    fn install_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sidebar = self.sidebar.clone();
        self.area.update(cx, |area, cx| {
            area.set_dock(
                DockPlacement::Left,
                DockLayout::tabs().panel_view(panel_handle(sidebar), cx),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Left, px(SIDEBAR_WIDTH), window, cx);
            area.set_dock_collapsible(DockPlacement::Left, true, window, cx);
        });
    }

    /// Keeps the sidebar from taking over the window: at most a share of
    /// its width, and never wider than a fixed cap.
    fn clamp_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let max = (window.bounds().size.width * SIDEBAR_MAX_SHARE).min(px(SIDEBAR_MAX_WIDTH));
        self.area.update(cx, |area, cx| {
            if let Some(size) = area.dock_size(DockPlacement::Left)
                && size > max
            {
                area.set_dock_size(DockPlacement::Left, max, window, cx);
            }
        });
    }

    fn open_first_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if Settings::appearance(cx).open_notebook_on_connect {
            self.open_notebook(window, cx);
        } else {
            self.new_query_tab(None, false, window, cx);
        }
    }

    /// Drops panels the dock no longer has.
    fn prune(&mut self, cx: &App) {
        let area = self.area.read(cx);
        self.panels
            .retain(|panel| area.panel(panel.panel_id()).is_some());
    }

    fn active(&mut self, cx: &App) -> Option<&TabContent> {
        self.prune(cx);
        let id = active_panel(cx)?;
        self.panels.iter().find(|panel| panel.panel_id() == id)
    }

    /// The open tabs in the order they are shown: left to right, and group
    /// by group through the splits.
    fn tabs_in_order(&mut self, cx: &App) -> Vec<TabContent> {
        self.prune(cx);
        let Some(layout) = self.area.read(cx).layout(DockPlacement::Center) else {
            return Vec::new();
        };
        layout
            .panels()
            .filter_map(|id| self.panels.iter().find(|p| p.panel_id() == id).cloned())
            .collect()
    }

    /// Shows the tab `step` places after the active one, wrapping around.
    fn cycle_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self.tabs_in_order(cx);
        if tabs.is_empty() {
            return;
        }
        let active = active_panel(cx);
        let next = match tabs.iter().position(|t| Some(t.panel_id()) == active) {
            Some(ix) => (ix as isize + step).rem_euclid(tabs.len() as isize) as usize,
            None => 0,
        };
        self.show_tab(tabs[next].panel_id(), window, cx);
    }

    /// Selects an open tab and focuses what is in it.
    pub fn show_tab(&mut self, id: PanelId, window: &mut Window, cx: &mut Context<Self>) {
        self.prune(cx);
        let Some(tab) = self.panels.iter().find(|p| p.panel_id() == id).cloned() else {
            return;
        };
        self.area
            .update(cx, |area, cx| area.select_panel(id, window, cx));
        tab.focus(window, cx);
    }

    /// Puts a panel in the group of the panel used last, as a tab beside it,
    /// and shows it.
    fn add_tab(&mut self, content: TabContent, window: &mut Window, cx: &mut Context<Self>) {
        tracing::debug!(panel = %content.panel_id().as_u64(), "add tab");
        let id = content.panel_id();
        let handle = content.handle();
        let beside = active_panel(cx).filter(|active| *active != id);
        self.area.update(cx, |area, cx| {
            area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
            let node = beside
                .and_then(|active| area.layout(DockPlacement::Center)?.find_panel_node(active));
            if let Some(node) = node {
                area.move_panel(
                    id,
                    InsertTarget::Tabs {
                        node,
                        ix: None,
                        activate: true,
                    },
                    window,
                    cx,
                );
            }
            area.select_panel(id, window, cx);
        });
        content.focus(window, cx);
        self.panels.push(content);
        cx.notify();
    }

    pub fn new_query_tab(
        &mut self,
        sql: Option<String>,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_named_query_tab(None, sql, run, window, cx);
    }

    /// A query tab with a name of its own, such as the function whose
    /// definition it holds.
    pub fn new_named_query_tab(
        &mut self,
        name: Option<String>,
        sql: Option<String>,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QueryTab> {
        let number = self.next_query;
        self.next_query += 1;
        let session = self.current_session();
        let connection = session.open_connection();
        let source = Source::of(session);
        let tab = cx.new(|cx| QueryTab::new(number, name, source, connection, sql, window, cx));
        self.watch_query(&tab, cx);
        self.add_tab(TabContent::Query(tab.clone()), window, cx);
        if run {
            tab.update(cx, |tab, cx| tab.run(window, cx));
        }
        tab
    }

    /// Opens a function's, sequence's or trigger's definition in a query
    /// tab, where it can be read, changed and run again.
    fn open_definition(
        &mut self,
        source: String,
        relation: Relation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(&source).cloned() else {
            return;
        };
        let lookup = relation.clone();
        let task = session
            .connection
            .run(move |connection| connection.definition(&lookup));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update_in(cx, |this, window, cx| {
                this.current = source;
                let text = match outcome {
                    Ok(text) => text,
                    Err(error) => format!("-- Couldn't load the definition: {error:#}"),
                };
                let name = relation.name.split('(').next().unwrap_or(&relation.name);
                this.new_named_query_tab(Some(name.to_string()), Some(text), false, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn watch_query(&mut self, tab: &Entity<QueryTab>, cx: &mut Context<Self>) {
        let observe = cx.observe(tab, |this, _, cx| {
            this.schedule_save(cx);
            cx.notify();
        });
        let subscribe = cx.subscribe(tab, |this, tab, event, cx| match event {
            QueryTabEvent::SwitchConnection(id) => {
                if let Some(session) = this.session(id) {
                    let source = Source::of(session);
                    let connection = session.open_connection();
                    this.current = id.clone();
                    tab.update(cx, |tab, cx| tab.set_connection(source, connection, cx));
                    this.schedule_save(cx);
                }
            }
            QueryTabEvent::Saved => this.schedule_save(cx),
        });
        self._subscriptions.extend([observe, subscribe]);
    }

    /// Shows a notebook of the current connection: one open already, else
    /// its first one on disk, else a new one.
    pub fn open_notebook(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prune(cx);
        let current = self.current_session().id.clone();
        if let Some(existing) = self
            .panels
            .iter()
            .find(|p| matches!(p, TabContent::Notebook(tab) if tab.read(cx).source.id == current))
            .cloned()
        {
            let id = existing.panel_id();
            self.area
                .update(cx, |area, cx| area.select_panel(id, window, cx));
            existing.focus(window, cx);
            return;
        }
        match notebook::list(&current).into_iter().next() {
            Some(info) => self.open_notebook_by_id(info, window, cx),
            None => self.new_notebook(window, cx),
        }
    }

    /// Starts a notebook called "Notebook", "Notebook 2", and so on.
    pub fn new_notebook(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let taken: Vec<String> = notebook::list(&self.current_session().id)
            .into_iter()
            .map(|n| n.name)
            .collect();
        let mut name = "Notebook".to_string();
        let mut n = 2;
        while taken.contains(&name) {
            name = format!("Notebook {n}");
            n += 1;
        }
        let info = NotebookInfo {
            id: notebook::new_id(),
            name,
        };
        self.open_notebook_by_id(info, window, cx);
    }

    /// Opens a notebook of a given connection.
    pub fn open_notebook_in(
        &mut self,
        source: String,
        info: NotebookInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session(&source).is_some() {
            self.current = source;
        }
        self.open_notebook_by_id(info, window, cx);
    }

    /// Opens a notebook of the current connection from disk, or shows it if
    /// it is open.
    pub fn open_notebook_by_id(
        &mut self,
        info: NotebookInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prune(cx);
        if let Some(existing) = self
            .panels
            .iter()
            .find(|p| matches!(p, TabContent::Notebook(tab) if tab.read(cx).id == info.id && tab.read(cx).source.id == self.current))
            .cloned()
        {
            let id = existing.panel_id();
            self.area
                .update(cx, |area, cx| area.select_panel(id, window, cx));
            existing.focus(window, cx);
            return;
        }
        let session = self.current_session().clone();
        let tab = cx.new(|cx| Notebook::new(&session, info.id, info.name, window, cx));
        self.watch_notebook(&tab, window, cx);
        self.add_tab(TabContent::Notebook(tab), window, cx);
    }

    fn watch_notebook(
        &mut self,
        tab: &Entity<Notebook>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription =
            cx.subscribe_in(tab, window, |this, tab, event, window, cx| match event {
                NotebookEvent::OpenQuery(sql) => {
                    this.new_query_tab(Some(sql.clone()), true, window, cx)
                }
                NotebookEvent::Renamed => {
                    this.schedule_save(cx);
                    cx.notify();
                }
                NotebookEvent::Delete => {
                    tab.update(cx, |notebook, _| notebook.delete_file());
                    let tab = tab.clone();
                    this.area
                        .update(cx, |area, cx| area.remove_panel(tab, window, cx));
                    this.prune(cx);
                    cx.notify();
                }
            });
        self._subscriptions.push(subscription);
    }

    /// Opens a relation's tab, or shows it if it is open. Without `pin`, the
    /// tab is a preview that the next single click replaces.
    pub fn open_relation(
        &mut self,
        source: String,
        relation: Relation,
        pin: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TableTab>> {
        tracing::debug!(relation = %relation.display_name(), pin, "open relation");
        if !relation.kind.has_rows() {
            self.open_definition(source, relation, window, cx);
            return None;
        }
        let session = self.session(&source).cloned()?;
        self.prune(cx);
        let wanted = Some((source.clone(), relation.clone()));
        if let Some(existing) = self
            .panels
            .iter()
            .find(|p| p.relation(cx) == wanted)
            .cloned()
        {
            if let (true, TabContent::Table(tab)) = (pin, &existing) {
                tab.update(cx, |tab, cx| tab.pin(cx));
            }
            let id = existing.panel_id();
            self.area
                .update(cx, |area, cx| area.select_panel(id, window, cx));
            existing.focus(window, cx);
            return match existing {
                TabContent::Table(tab) => Some(tab),
                _ => None,
            };
        }

        // The preview tab makes way, unless it has become precious.
        let preview = self.panels.iter().position(|p| match p {
            TabContent::Table(tab) => {
                let tab = tab.read(cx);
                tab.preview && tab.change_count(cx) == 0
            }
            _ => false,
        });
        if let Some(ix) = preview {
            let old = self.panels.remove(ix);
            self.area
                .update(cx, |area, cx| old.remove_from(area, window, cx));
        }

        let connection = session.tables.clone();
        let tab = cx
            .new(|cx| TableTab::new(relation, Source::of(&session), connection, !pin, window, cx));
        self.watch_table(&tab, window, cx);
        self.add_tab(TabContent::Table(tab.clone()), window, cx);
        Some(tab)
    }

    /// Opens the diagram of a connection's tables, or of one schema, or
    /// shows it if it is open.
    pub fn open_diagram(
        &mut self,
        source: String,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(&source).cloned() else {
            return;
        };
        if !session.kind.is_sql() {
            window.push_notification(
                format!("{} has no foreign keys to draw.", session.kind.label()),
                cx,
            );
            return;
        }
        let scope = match schema {
            Some(schema) => DiagramScope::Schema(schema),
            None => DiagramScope::Database,
        };
        self.prune(cx);
        let open = self.panels.iter().find(|p| {
            matches!(p, TabContent::Diagram(tab) if tab.read(cx).source.id == source && tab.read(cx).scope == scope)
        });
        if let Some(existing) = open.cloned() {
            let id = existing.panel_id();
            self.area
                .update(cx, |area, cx| area.select_panel(id, window, cx));
            existing.focus(window, cx);
            return;
        }
        let tab =
            cx.new(|cx| Diagram::new(Source::of(&session), session.tables.clone(), scope, cx));
        self.watch_diagram(&tab, window, cx);
        self.add_tab(TabContent::Diagram(tab), window, cx);
    }

    fn watch_diagram(
        &mut self,
        tab: &Entity<Diagram>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = tab.read(cx).source.id.clone();
        let subscription = cx.subscribe_in(tab, window, move |this, _, event, window, cx| {
            let DiagramEvent::OpenTable(relation) = event;
            this.current = source.clone();
            this.open_relation(source.clone(), relation.clone(), true, window, cx);
        });
        self._subscriptions.push(subscription);
    }

    fn watch_table(&mut self, tab: &Entity<TableTab>, window: &mut Window, cx: &mut Context<Self>) {
        let source = tab.read(cx).source.id.clone();
        let subscription =
            cx.subscribe_in(tab, window, move |this, _, event, window, cx| match event {
                TableTabEvent::Pinned => {
                    this.schedule_save(cx);
                    cx.notify();
                }
                TableTabEvent::OpenQuery(sql) => {
                    this.current = source.clone();
                    this.new_query_tab(Some(sql.clone()), false, window, cx);
                }
                TableTabEvent::OpenReference { relation, filters } => {
                    let opened =
                        this.open_relation(source.clone(), relation.clone(), true, window, cx);
                    if let Some(tab) = opened {
                        tab.update(cx, |tab, cx| tab.show_filtered(filters.clone(), window, cx));
                    }
                }
            });
        self._subscriptions.push(subscription);
    }

    pub fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.area.update(cx, |area, cx| {
            area.toggle_dock(DockPlacement::Left, window, cx);
        });
    }

    /// Closes the window's connections and goes back to the connections
    /// screen. Closing it on purpose means the next launch starts there too.
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.flush_saves(cx);
        Settings::update(cx, |settings| settings.last_opened = None);
        cx.emit(WorkspaceEvent::Disconnect);
    }

    /// Notes what is open, for the next launch to open again.
    fn remember_opened(&self, cx: &mut Context<Self>) {
        let opened = match &self.project {
            Some(project) => Some(LastOpened::Project(project.id.clone())),
            // A target from the command line isn't saved; it can't reopen.
            None => self
                .sessions
                .first()
                .filter(|session| Store::load_default().get(&session.id).is_some())
                .map(|session| LastOpened::Connection(session.id.clone())),
        };
        if opened.is_some() && Settings::global(cx).last_opened != opened {
            Settings::update(cx, |settings| settings.last_opened = opened);
        }
    }

    /// Lists every connection's relations again.
    pub fn refresh_relations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.sessions.iter().map(|s| s.id.clone()).collect();
        for id in ids {
            self.refresh_source(&id, window, cx);
        }
    }

    /// Lists a connection's relations, connecting first if it hasn't; a
    /// connection that failed tries again.
    fn refresh_source(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(id) else {
            return;
        };
        let task = session
            .connection
            .run(move |connection| connection.relations());
        let id = id.to_string();
        self.sidebar.update(cx, |sidebar, cx| {
            // A connection with tables keeps showing them while they reload.
            if sidebar.relations(&id).is_empty() {
                sidebar.set_status(&id, SourceStatus::Loading, cx);
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update_in(cx, |this, _, cx| {
                if let (Ok(relations), Some(session)) = (&outcome, this.session(&id)) {
                    let (kind, connection) = (session.kind, session.connection.clone());
                    complete::Catalog::set(&id, kind, relations.clone(), connection, cx);
                }
                this.sidebar.update(cx, |sidebar, cx| match outcome {
                    Ok(relations) => sidebar.set_relations(&id, relations, cx),
                    Err(error) => {
                        tracing::warn!(%error, connection = %id, "couldn't list relations");
                        sidebar.set_status(
                            &id,
                            SourceStatus::Failed(format!("{error:#}").into()),
                            cx,
                        )
                    }
                });
            })
        })
        .detach();
    }

    // ----- connections in and out of a project -----

    /// Offers the saved connections not open here; the one picked joins.
    fn pick_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = Store::load_default();
        let candidates: Vec<SavedConnection> = store
            .connections()
            .into_iter()
            .filter(|saved| self.session(&saved.id).is_none())
            .cloned()
            .collect();
        if candidates.is_empty() {
            window.push_notification(
                "Every saved connection is open here. Add one on the connections screen first.",
                cx,
            );
            return;
        }
        let workspace = cx.entity();
        picker::open(candidates, window, cx, move |saved, window, cx| {
            workspace.update(cx, |this, cx| this.add_connection(saved, window, cx));
        });
    }

    /// Adds a saved connection. A window with a single connection becomes a
    /// project, once it has a name; a project just gains a member.
    fn add_connection(
        &mut self,
        saved: SavedConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.project.clone() {
            Some(mut project) => {
                project.connections.push(saved.id.clone());
                self.set_project(project, cx);
                self.join(saved, window, cx);
            }
            None => {
                let first = self.sessions[0].clone();
                if Store::load_default().get(&first.id).is_none() {
                    // A target from the command line can't be part of a saved
                    // project; the connection just joins this window.
                    self.join(saved, window, cx);
                    return;
                }
                let suggested = format!("{} + {}", first.label(), saved.name);
                let workspace = cx.entity();
                prompt_name(
                    "Save as project",
                    &suggested,
                    window,
                    cx,
                    move |name, window, cx| {
                        let name = name.trim().to_string();
                        if name.is_empty() {
                            return;
                        }
                        let project = Project::new(name, vec![first.id.clone(), saved.id.clone()]);
                        let saved = saved.clone();
                        workspace.update(cx, |this, cx| {
                            this.set_project(project, cx);
                            this.join(saved, window, cx);
                        });
                    },
                );
            }
        }
    }

    /// Saves the project and moves the layout to its file.
    fn set_project(&mut self, project: Project, cx: &mut Context<Self>) {
        let mut store = Store::load_default();
        if let Err(error) = store.upsert_project(project.clone()) {
            tracing::warn!(%error, "couldn't save the project");
        }
        self.project = Some(project);
        self.layout_path = layout_path(&self.sessions, self.project.as_ref());
        self.remember_opened(cx);
        self.sync_sources(cx);
        self.schedule_save(cx);
    }

    /// Opens `.sql` files in query tabs of their own, on the current
    /// connection.
    pub fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                for path in paths {
                    match fs::read_to_string(&path) {
                        Ok(text) => {
                            let tab = this.new_named_query_tab(
                                None,
                                Some(text.clone()),
                                false,
                                window,
                                cx,
                            );
                            tab.update(cx, |tab, cx| tab.bind_file(path, text, cx));
                            this.schedule_save(cx);
                        }
                        Err(error) => window.push_notification(
                            format!("Couldn't open {}: {error}", path.display()),
                            cx,
                        ),
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// The current connection's past queries, newest first; the one picked
    /// opens in a new query tab.
    pub fn show_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.current.clone();
        let entries = history::recent(&source, 500);
        if entries.is_empty() {
            window.push_notification("No queries have run on this connection yet.", cx);
            return;
        }
        let labels: Vec<String> = entries
            .iter()
            .map(|entry| {
                let outcome = match (&entry.error, entry.rows) {
                    (Some(_), _) => "failed".to_string(),
                    (None, Some(rows)) => format!("{rows} rows"),
                    (None, None) => String::new(),
                };
                format!(
                    "{}   ·  {} · {outcome}",
                    entry.summary(),
                    history::ago(entry.at)
                )
            })
            .collect();
        let workspace = cx.entity().downgrade();
        picker::open_names(
            "Query history",
            "Search past queries…",
            labels.clone(),
            window,
            cx,
            move |label, window, cx| {
                let Some(ix) = labels.iter().position(|l| *l == label) else {
                    return;
                };
                let sql = entries[ix].sql.clone();
                workspace
                    .update(cx, |this, cx| {
                        this.current = source.clone();
                        this.new_query_tab(Some(sql), false, window, cx);
                    })
                    .ok();
            },
        );
    }

    /// The connection new queries and notebooks go to.
    pub fn current_id(&self) -> String {
        self.current.clone()
    }

    /// Lists the other databases on a connection's server and opens the one
    /// picked beside it, as a connection of its own.
    pub fn open_database(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(&id).cloned() else {
            return;
        };
        let task = session.connection.run(|connection| connection.databases());
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update_in(cx, |this, window, cx| {
                let open: Vec<String> = this.sessions.iter().map(|s| s.id.clone()).collect();
                let names: Vec<String> = match outcome {
                    Ok(names) => names
                        .into_iter()
                        .filter(|name| {
                            *name != session.database()
                                && !open.contains(&format!("{}~{name}", session.id))
                        })
                        .collect(),
                    Err(error) => {
                        tracing::warn!(%error, "couldn't list databases");
                        Vec::new()
                    }
                };
                if names.is_empty() {
                    window.push_notification(
                        format!(
                            "{} has no other databases to open: one connection sees them all, or there are none.",
                            session.label()
                        ),
                        cx,
                    );
                    return;
                }
                let workspace = cx.entity().downgrade();
                let base = session.clone();
                picker::open_names(
                    "Open another database",
                    "Search databases…",
                    names,
                    window,
                    cx,
                    move |name, window, cx| {
                        let opened = base.for_database(&name);
                        workspace
                            .update(cx, |this, cx| {
                                let id = opened.id.clone();
                                this.current = id.clone();
                                this.adopt(opened, window, cx);
                                this.sidebar
                                    .update(cx, |sidebar, cx| sidebar.unfold_source(&id, cx));
                                cx.notify();
                            })
                            .ok();
                    },
                );
            })
            .ok();
        })
        .detach();
    }

    fn join(&mut self, saved: SavedConnection, window: &mut Window, cx: &mut Context<Self>) {
        let session = crate::connections::deferred_session(&saved);
        let id = session.id.clone();
        self.current = id.clone();
        self.adopt(session, window, cx);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.unfold_source(&id, cx));
        cx.notify();
    }

    /// Takes a connection out of the project, closing its tabs. Tabs with
    /// changes not yet committed keep it in.
    fn remove_connection(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.sessions.len() < 2 {
            return;
        }
        self.prune(cx);
        let tabs: Vec<TabContent> = self
            .panels
            .iter()
            .filter(|p| p.source(cx).id == id)
            .cloned()
            .collect();
        let pending = tabs.iter().any(|tab| match tab {
            TabContent::Table(tab) => tab.read(cx).change_count(cx) > 0,
            _ => false,
        });
        if pending {
            window.push_notification(
                "A tab of this connection has changes that aren't committed. Commit or discard them first.",
                cx,
            );
            return;
        }
        for tab in &tabs {
            if let TabContent::Notebook(notebook) = tab {
                notebook.update(cx, |notebook, cx| notebook.save_now(cx));
            }
            self.area
                .update(cx, |area, cx| tab.remove_from(area, window, cx));
        }
        self.prune(cx);
        self.sessions.retain(|s| s.id != id);
        complete::Catalog::remove(id, cx);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.remove_source(id, cx));
        if self.current == id {
            self.current = self.sessions[0].id.clone();
        }
        if let Some(mut project) = self.project.clone() {
            project.connections.retain(|c| c != id);
            self.set_project(project, cx);
        } else {
            self.sync_sources(cx);
        }
        if self.area.read(cx).is_empty(DockPlacement::Center, cx) {
            self.open_first_panel(window, cx);
        }
        cx.notify();
    }

    fn run_query(&mut self, _: &RunQuery, window: &mut Window, cx: &mut Context<Self>) {
        match self.active(cx).cloned() {
            Some(TabContent::Query(tab)) => tab.update(cx, |tab, cx| tab.run(window, cx)),
            Some(TabContent::Notebook(tab)) => {
                tab.update(cx, |tab, cx| tab.run_focused(window, cx))
            }
            _ => {}
        }
    }

    fn commit_changes(&mut self, _: &CommitChanges, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabContent::Table(tab)) = self.active(cx).cloned() {
            tab.update(cx, |tab, cx| tab.commit(window, cx));
        }
    }

    fn open_palette(&mut self, _: &OpenPalette, window: &mut Window, cx: &mut Context<Self>) {
        // Open tabs come first, in the order they are shown, and are left
        // out of the notebooks and tables below so nothing is listed twice.
        let open = self.tabs_in_order(cx);
        let tabs: Vec<palette::OpenTab> = open
            .iter()
            .map(|tab| {
                let (label, icon) = tab.label(cx);
                palette::OpenTab {
                    id: tab.panel_id(),
                    label,
                    icon,
                    source: tab.source(cx).clone(),
                }
            })
            .collect();
        let open_relations: Vec<(String, Relation)> =
            open.iter().filter_map(|tab| tab.relation(cx)).collect();
        let open_notebooks: Vec<(String, String)> = open
            .iter()
            .filter_map(|tab| match tab {
                TabContent::Notebook(tab) => {
                    let tab = tab.read(cx);
                    Some((tab.source.id.clone(), tab.id.clone()))
                }
                _ => None,
            })
            .collect();
        let relations = self
            .sidebar
            .read(cx)
            .all_relations()
            .into_iter()
            .filter(|(source, relation)| {
                !open_relations.contains(&(source.id.clone(), relation.clone()))
            })
            .collect();
        // Every connection's notebooks, the current one's first.
        let mut sessions: Vec<&Session> = self.sessions.iter().collect();
        sessions.sort_by_key(|s| s.id != self.current);
        let notebooks = sessions
            .into_iter()
            .flat_map(|session| {
                let source = Source::of(session);
                notebook::list(&session.id)
                    .into_iter()
                    .map(move |info| (source.clone(), info))
                    .filter(|(source, info)| {
                        !open_notebooks.contains(&(source.id.clone(), info.id.clone()))
                    })
            })
            .collect();
        let in_project = self.project.is_some();
        let contents = palette::Contents {
            tabs,
            relations,
            notebooks,
            recent: history::recent(&self.current, 20),
            in_project,
        };
        palette::open(cx.entity(), contents, window, cx);
    }

    /// Saves the layout soon, unless another change comes first.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_generation += 1;
        let generation = self.save_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(800))
                .await;
            this.update(cx, |this, cx| {
                if this.save_generation == generation {
                    this.save_layout(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// `:w`: writes the layout, with every query's SQL, and every open
    /// notebook, right now rather than after the usual delay.
    fn save_now(&mut self, _: &SaveNow, _: &mut Window, cx: &mut Context<Self>) {
        self.flush_saves(cx);
    }

    fn flush_saves(&mut self, cx: &mut Context<Self>) {
        self.prune(cx);
        for panel in &self.panels {
            if let TabContent::Notebook(tab) = panel {
                tab.update(cx, |notebook, cx| notebook.save_now(cx));
            }
        }
        self.save_layout(cx);
    }

    /// Writes the dock layout, and the folds and connection in use beside
    /// it.
    fn save_layout(&self, cx: &App) {
        let (Some(path), Some(state_path)) = (self.layout_path.clone(), self.state_path()) else {
            return;
        };
        let layout = self.area.read(cx).dump(cx);
        let window = WindowState {
            current: Some(self.current.clone()),
            folds: self.sidebar.read(cx).folds(),
        };
        let (Ok(layout), Ok(window)) = (
            serde_json::to_string(&layout),
            serde_json::to_string_pretty(&window),
        ) else {
            return;
        };
        cx.background_executor()
            .spawn(async move {
                for (path, json) in [(path, layout), (state_path, window)] {
                    let result = path
                        .parent()
                        .map_or(Ok(()), fs::create_dir_all)
                        .and_then(|()| {
                            let temp = path.with_extension("tmp");
                            fs::write(&temp, json)?;
                            fs::rename(&temp, &path)
                        });
                    if let Err(error) = result {
                        tracing::warn!(%error, path = %path.display(), "couldn't save the window");
                    }
                }
            })
            .detach();
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The sidebar highlights what the active tab shows, and new things
        // go to the active tab's connection.
        let active = self.active(cx).cloned();
        if let Some(tab) = &active {
            self.current = tab.source(cx).id.clone();
        }
        let active_relation = active.and_then(|p| p.relation(cx));
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_active(active_relation, cx));

        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .on_action(cx.listener(Self::run_query))
            .on_action(cx.listener(|this, _: &NewQueryTab, window, cx| {
                this.new_query_tab(None, false, window, cx)
            }))
            .on_action(cx.listener(Self::commit_changes))
            .on_action(
                cx.listener(|this, _: &OpenNotebook, window, cx| this.open_notebook(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NewNotebook, window, cx| this.new_notebook(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleSidebar, window, cx| this.toggle_sidebar(window, cx)),
            )
            .on_action(cx.listener(Self::open_palette))
            .on_action(cx.listener(|this, _: &OpenFile, window, cx| this.open_file(window, cx)))
            .on_action(
                cx.listener(|this, _: &ShowHistory, window, cx| this.show_history(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle_tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| this.cycle_tab(-1, window, cx)))
            .on_action(cx.listener(Self::save_now))
            .on_action(
                cx.listener(|this, _: &ReloadTables, window, cx| {
                    this.refresh_relations(window, cx)
                }),
            )
            .size_full()
            .child(self.render_title_bar(cx))
            .child(div().flex_1().min_h_0().child(self.area.clone()))
            .child(self.render_status_bar(cx))
    }
}

impl Workspace {
    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let dot = |source: &Source| {
            div()
                .size_2()
                .flex_shrink_0()
                .rounded_full()
                .bg(source.color(cx))
        };
        // A project says its name and its connections; a single connection
        // says what it is connected to.
        let chip = h_flex()
            .gap_2()
            .px_2()
            .py_0p5()
            .rounded(theme.radius)
            .bg(theme.muted)
            .text_sm();
        let chip =
            match &self.project {
                Some(project) => chip
                    .child(
                        h_flex()
                            .gap_0p5()
                            .children(self.sessions.iter().take(5).map(|s| dot(&Source::of(s)))),
                    )
                    .child(div().font_semibold().child(project.name.clone()))
                    .child(div().text_color(theme.muted_foreground).child(
                        match self.sessions.len() {
                            1 => "1 connection".to_string(),
                            n => format!("{n} connections"),
                        },
                    )),
                None => {
                    let session = &self.sessions[0];
                    chip.child(dot(&Source::of(session)))
                        .when(!session.name.is_empty(), |this| {
                            this.child(div().font_semibold().child(session.name.clone()))
                        })
                        .child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child(session.kind.label()),
                        )
                        .child(div().font_medium().child(session.description.clone()))
                }
            };
        let close_label = if self.project.is_some() {
            "Close project"
        } else {
            "Disconnect"
        };
        let tool = |id: &'static str, icon: assets::IconName, tip: String| {
            Button::new(id).ghost().small().icon(icon).tooltip(tip)
        };
        TitleBar::new().child(
            h_flex()
                .flex_1()
                .justify_between()
                .pr_2()
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            tool(
                                "sidebar",
                                assets::IconName::PanelLeft,
                                format!("Tables  {}", shortcut("B")),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)),
                            ),
                        )
                        .child(chip),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            tool(
                                "palette",
                                assets::IconName::Command,
                                format!("Go to  {}", shortcut("P")),
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.open_palette(&OpenPalette, window, cx),
                            )),
                        )
                        .child(
                            tool(
                                "new-query",
                                assets::IconName::SquareTerminal,
                                format!("New query  {}", shortcut("T")),
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.new_query_tab(None, false, window, cx),
                            )),
                        )
                        .child(
                            tool(
                                "notebook",
                                assets::IconName::NotebookPen,
                                format!("Notebook  {}", shortcut("⇧N")),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_notebook(window, cx)),
                            ),
                        )
                        .child(
                            tool(
                                "refresh",
                                assets::IconName::RefreshCw,
                                format!("Reload tables  {}", shortcut("R")),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.refresh_relations(window, cx)
                                }),
                            ),
                        )
                        .child(
                            tool(
                                "preferences",
                                assets::IconName::Settings,
                                format!("Preferences  {}", shortcut(",")),
                            )
                            .on_click(|_, window, cx| crate::preferences::open(window, cx)),
                        )
                        .child(
                            tool("disconnect", assets::IconName::Unplug, close_label.into())
                                .on_click(cx.listener(|this, _, _, cx| this.disconnect(cx))),
                        ),
                ),
        )
    }

    fn render_status_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (title, summary): (SharedString, SharedString) = match self.active(cx) {
            Some(TabContent::Query(tab)) => (tab.read(cx).tab_title(), tab.read(cx).status_line()),
            Some(TabContent::Table(tab)) => {
                (tab.read(cx).tab_title(), tab.read(cx).status_line(cx))
            }
            Some(TabContent::Diagram(tab)) => (
                tab.read(cx).heading(),
                "Drag to move around · ⌘ scroll to zoom · double-click a table to open it".into(),
            ),
            Some(TabContent::Notebook(_)) => (
                "Notebook".into(),
                format!(
                    "⇧↵ runs a cell and moves on · {} runs it in place · ⌥↵ runs and inserts below",
                    shortcut("↵")
                )
                .into(),
            ),
            None => (
                "".into(),
                format!(
                    "Drag tabs to split the view · {} to go anywhere",
                    shortcut("P")
                )
                .into(),
            ),
        };
        h_flex()
            .h(ui_px(26.))
            .px_3()
            .gap_3()
            .justify_between()
            .text_xs()
            .bg(theme.status_bar)
            .border_t_1()
            .border_color(theme.status_bar_border)
            .text_color(theme.muted_foreground)
            .child(title)
            .child(summary)
    }
}
