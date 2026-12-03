//! The window's root: the connections screen until a connection or project
//! opens, then the workspace for it. A launch with nothing asked for opens
//! what was open last, when the preference says so.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::v_flex;
use gpui_kit::*;

use crate::connections::{ConnectionsEvent, ConnectionsView, Store, deferred_session};
use crate::preferences::{self, OpenPreferences, ZoomIn, ZoomOut, ZoomReset};
use crate::settings::{LastOpened, Settings};
use crate::workspace::{Opening, Workspace, WorkspaceEvent};

pub struct Shokai {
    screen: Screen,
    _subscription: Subscription,
}

enum Screen {
    Connections(Entity<ConnectionsView>),
    Workspace(Entity<Workspace>),
}

impl Shokai {
    /// Opens the connections screen, connecting right away when a target was
    /// given on the command line. Without one, what was open when the app
    /// last quit opens again.
    pub fn new(initial: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        if initial.is_none()
            && let Some(opening) = Self::last_opened(cx)
        {
            let workspace = cx.new(|cx| Workspace::new(opening, window, cx));
            let subscription = Self::watch_workspace(&workspace, window, cx);
            return Self {
                screen: Screen::Workspace(workspace),
                _subscription: subscription,
            };
        }
        let view = cx.new(|cx| ConnectionsView::new(initial, window, cx));
        let subscription = Self::watch_connections(&view, window, cx);
        Self {
            screen: Screen::Connections(view),
            _subscription: subscription,
        }
    }

    fn watch_connections(
        view: &Entity<ConnectionsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(view, window, |this, _, event, window, cx| {
            let opening = match event {
                ConnectionsEvent::Connected(session) => Opening::Connection(session.clone()),
                ConnectionsEvent::OpenProject(project) => Opening::Project(project.clone()),
            };
            this.open_workspace(opening, window, cx);
        })
    }

    fn open_workspace(&mut self, opening: Opening, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.new(|cx| Workspace::new(opening, window, cx));
        self._subscription = Self::watch_workspace(&workspace, window, cx);
        self.screen = Screen::Workspace(workspace);
        cx.notify();
    }

    fn watch_workspace(
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            workspace,
            window,
            |this, _, event, window, cx| match event {
                WorkspaceEvent::Disconnect => this.show_connections(window, cx),
            },
        )
    }

    /// The project or saved connection open when the app last quit, if the
    /// preference wants it back and it still exists. Its connections open
    /// in the background, so a server that is down doesn't hold up the start.
    fn last_opened(cx: &App) -> Option<Opening> {
        let settings = Settings::global(cx);
        if !settings.appearance.reopen_on_launch {
            return None;
        }
        let store = Store::load_default();
        match settings.last_opened.as_ref()? {
            LastOpened::Project(id) => {
                let project = store.project(id)?;
                (!store.project_connections(project).is_empty())
                    .then(|| Opening::Project(project.clone()))
            }
            LastOpened::Connection(id) => {
                let saved = store.get(id)?;
                Some(Opening::Connection(deferred_session(saved)))
            }
        }
    }

    fn show_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| ConnectionsView::new(None, window, cx));
        self._subscription = Self::watch_connections(&view, window, cx);
        self.screen = Screen::Connections(view);
        cx.notify();
    }
}

impl Render for Shokai {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("root")
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .line_height(relative(Settings::appearance(cx).ui_line_height()))
            .on_action(|_: &OpenPreferences, window, cx| preferences::open(window, cx))
            .on_action(|_: &ZoomIn, _, cx| preferences::zoom(0.1, cx))
            .on_action(|_: &ZoomOut, _, cx| preferences::zoom(-0.1, cx))
            .on_action(|_: &ZoomReset, _, cx| preferences::zoom(0., cx))
            .child(match &self.screen {
                Screen::Connections(view) => view.clone().into_any_element(),
                Screen::Workspace(workspace) => workspace.clone().into_any_element(),
            })
    }
}
