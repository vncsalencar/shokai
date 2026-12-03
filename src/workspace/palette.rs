//! The command palette: a fuzzy search over the open tabs, the connections'
//! notebooks and tables, and the workspace's actions, so anything is a few
//! keystrokes away.

use std::rc::Rc;

use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::dock::PanelId;
use gpui_kit::component::{IndexPath, WindowExt as _};
use gpui_kit::*;

use super::notebook::NotebookInfo;
use super::{OpenSources, Source, Workspace};
use crate::db::Relation;

/// A tab that is open, to switch to.
pub struct OpenTab {
    pub id: PanelId,
    pub label: SharedString,
    pub icon: assets::IconName,
    pub source: Source,
}

enum Entry {
    Tab(PanelId),
    /// A past query, to open in a new tab.
    Query(String),
    Relation(Source, Relation),
    Notebook(Source, NotebookInfo),
    Action(fn(&mut Workspace, &mut Window, &mut Context<Workspace>)),
}

struct Entries {
    tabs: Vec<Entry>,
    actions: Vec<(&'static str, assets::IconName, Entry)>,
    notebooks: Vec<Entry>,
    relations: Vec<Entry>,
    queries: Vec<Entry>,
}

impl Entries {
    fn at(&self, index: IndexPath) -> Option<&Entry> {
        match index.section {
            0 => self.tabs.get(index.row),
            1 => self.actions.get(index.row).map(|(_, _, entry)| entry),
            2 => self.notebooks.get(index.row),
            3 => self.relations.get(index.row),
            4 => self.queries.get(index.row),
            _ => None,
        }
    }
}

/// What the palette lists, besides its commands.
pub struct Contents {
    pub tabs: Vec<OpenTab>,
    pub relations: Vec<(Source, Relation)>,
    pub notebooks: Vec<(Source, NotebookInfo)>,
    pub recent: Vec<super::history::Entry>,
    pub in_project: bool,
}

pub fn open(workspace: Entity<Workspace>, contents: Contents, window: &mut Window, cx: &mut App) {
    let Contents {
        tabs,
        relations,
        notebooks,
        recent,
        in_project,
    } = contents;
    let several = OpenSources::several(cx);
    let tab_items: Rc<Vec<(String, assets::IconName)>> = Rc::new(
        tabs.iter()
            .map(|tab| {
                let label = if several {
                    format!("{}  ·  {}", tab.label, tab.source.name)
                } else {
                    tab.label.to_string()
                };
                (label, tab.icon)
            })
            .collect(),
    );
    let entries = Rc::new(Entries {
        tabs: tabs.into_iter().map(|tab| Entry::Tab(tab.id)).collect(),
        actions: vec![
            (
                "New query",
                assets::IconName::SquareTerminal,
                Entry::Action(|ws, window, cx| ws.new_query_tab(None, false, window, cx)),
            ),
            (
                "New notebook",
                assets::IconName::NotebookPen,
                Entry::Action(|ws, window, cx| ws.new_notebook(window, cx)),
            ),
            (
                "Open a SQL file…",
                assets::IconName::FileCode,
                Entry::Action(|ws, window, cx| ws.open_file(window, cx)),
            ),
            (
                "Query history",
                assets::IconName::Clock,
                Entry::Action(|ws, window, cx| ws.show_history(window, cx)),
            ),
            (
                "Open another database…",
                assets::IconName::Database,
                Entry::Action(|ws, window, cx| {
                    let current = ws.current_id();
                    ws.open_database(current, window, cx)
                }),
            ),
            (
                "Diagram of the database",
                assets::IconName::Workflow,
                Entry::Action(|ws, window, cx| {
                    let current = ws.current_id();
                    ws.open_diagram(current, None, window, cx)
                }),
            ),
            (
                "Reload tables",
                assets::IconName::RefreshCw,
                Entry::Action(|ws, window, cx| ws.refresh_relations(window, cx)),
            ),
            (
                "Toggle the sidebar",
                assets::IconName::PanelLeft,
                Entry::Action(|ws, window, cx| ws.toggle_sidebar(window, cx)),
            ),
            (
                "Preferences",
                assets::IconName::Settings,
                Entry::Action(|_, window, cx| crate::preferences::open(window, cx)),
            ),
            (
                "Install the shokai command",
                assets::IconName::SquareTerminal,
                Entry::Action(|_, window, cx| {
                    window.dispatch_action(Box::new(crate::preferences::InstallCommandLine), cx)
                }),
            ),
            (
                if in_project {
                    "Close project"
                } else {
                    "Disconnect"
                },
                assets::IconName::Unplug,
                Entry::Action(|ws, _, cx| ws.disconnect(cx)),
            ),
        ],
        notebooks: notebooks
            .into_iter()
            .map(|(source, info)| Entry::Notebook(source, info))
            .collect(),
        relations: relations
            .into_iter()
            .map(|(source, relation)| Entry::Relation(source, relation))
            .collect(),
        queries: recent
            .iter()
            .map(|entry| Entry::Query(entry.sql.clone()))
            .collect(),
    });
    let query_items: Rc<Vec<String>> = Rc::new(
        recent
            .iter()
            .map(|entry| format!("{}  ·  {}", entry.summary(), super::history::ago(entry.at)))
            .collect(),
    );
    let state = cx.new(|cx| CommandState::new(window, cx));
    let focus_state = state.clone();

    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let entries = entries.clone();
        let workspace = workspace.clone();
        let tab_items = tab_items.clone();
        let query_items = query_items.clone();
        dialog
            .title("Go to")
            .w(px(560.))
            .content(move |content, _, _| {
                let on_confirm = {
                    let entries = entries.clone();
                    let workspace = workspace.clone();
                    move |index: IndexPath, window: &mut Window, cx: &mut App| {
                        window.close_dialog(cx);
                        let Some(entry) = entries.at(index) else {
                            return;
                        };
                        match entry {
                            Entry::Query(sql) => {
                                let sql = sql.clone();
                                workspace.update(cx, |ws, cx| {
                                    ws.new_query_tab(Some(sql), false, window, cx)
                                });
                            }
                            Entry::Tab(id) => {
                                let id = *id;
                                workspace.update(cx, |ws, cx| ws.show_tab(id, window, cx));
                            }
                            Entry::Relation(source, relation) => {
                                let (source, relation) = (source.id.clone(), relation.clone());
                                workspace.update(cx, |ws, cx| {
                                    ws.open_relation(source, relation, true, window, cx)
                                });
                            }
                            Entry::Notebook(source, info) => {
                                let (source, info) = (source.id.clone(), info.clone());
                                workspace.update(cx, |ws, cx| {
                                    ws.open_notebook_in(source, info, window, cx)
                                });
                            }
                            Entry::Action(action) => {
                                let action = *action;
                                workspace.update(cx, |ws, cx| action(ws, window, cx));
                            }
                        }
                    }
                };
                content.child(
                    Command::new(&state)
                        .placeholder("Switch tabs, open a table, or run a command…")
                        .group(
                            CommandGroup::new()
                                .label("Open tabs")
                                .items(tab_items.iter().map(|(label, icon)| {
                                    CommandItem::new()
                                        .label(label.clone())
                                        .icon(component::Icon::new(*icon))
                                })),
                        )
                        .group(CommandGroup::new().label("Commands").items(
                            entries.actions.iter().map(|(label, icon, _)| {
                                CommandItem::new()
                                    .label(*label)
                                    .icon(component::Icon::new(*icon))
                            }),
                        ))
                        .group(CommandGroup::new().label("Notebooks").items(
                            entries.notebooks.iter().filter_map(|entry| {
                                let Entry::Notebook(source, info) = entry else {
                                    return None;
                                };
                                let label = if several {
                                    format!("{}  ·  {}", info.name, source.name)
                                } else {
                                    info.name.clone()
                                };
                                Some(
                                    CommandItem::new()
                                        .label(label)
                                        .icon(component::Icon::new(assets::IconName::NotebookPen)),
                                )
                            }),
                        ))
                        .group(CommandGroup::new().label("Tables").items(
                            entries.relations.iter().filter_map(|entry| {
                                let Entry::Relation(source, relation) = entry else {
                                    return None;
                                };
                                // With several connections, each table says whose
                                // it is, and the connection's name finds it too.
                                let label = if several {
                                    format!("{}  ·  {}", relation.display_name(), source.name)
                                } else {
                                    relation.display_name()
                                };
                                let icon = crate::assets::relation_icon(relation.kind);
                                Some(
                                    CommandItem::new()
                                        .label(label)
                                        .icon(component::Icon::new(icon)),
                                )
                            }),
                        ))
                        .group(CommandGroup::new().label("Recent queries").items(
                            query_items.iter().map(|label| {
                                CommandItem::new()
                                    .label(label.clone())
                                    .icon(component::Icon::new(assets::IconName::Clock))
                            }),
                        ))
                        .on_confirm(on_confirm)
                        .on_cancel(|window, cx| window.close_dialog(cx)),
                )
            })
    });
    // The dialog takes focus as it opens; the search field takes it back a
    // moment later, so typing starts filtering at once.
    let handle = window.window_handle();
    cx.defer(move |cx| {
        handle
            .update(cx, |_, window, cx| {
                focus_state.update(cx, |state, cx| state.focus(window, cx));
            })
            .ok();
    });
}
