//! The screen shown before a connection opens: saved connections on the
//! left, the selected one's details on the right.

mod form;
mod list;
mod projects;
pub mod secrets;
mod store;

use std::time::{Duration, Instant};

use gpui_kit::component::IndexPath;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::{Sizable as _, StyledExt as _, TitleBar, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::workspace::shortcut;

use crate::db::{self, ConnectParams, DriverKind, SshTunnel, SslMode, TlsFiles};
use crate::session::{Credentials, Session};
pub use form::{driver_color, tag_color};
pub use secrets::fill_secrets;
pub use store::{Project, Safety, SavedConnection, Store, Tag, default_name};

pub enum ConnectionsEvent {
    Connected(Session),
    /// Open a project: its connections connect from the workspace.
    OpenProject(Project),
}

/// A session for a saved connection that connects when first used.
pub fn deferred_session(saved: &SavedConnection) -> Session {
    let password_id = saved.save_password.then(|| saved.id.clone());
    Session::deferred(
        saved.id.clone(),
        saved.name.clone(),
        saved.tag,
        saved.summary(),
        Credentials::saved(saved.params(), password_id),
    )
    .with_safety(saved.safety())
}

actions!(connections, [PasteUrl]);

pub fn init(cx: &mut App) {
    // With no field focused, pasting on the connections screen fills the
    // form from a URL. A focused field takes the paste itself, as usual.
    cx.bind_keys([
        KeyBinding::new("cmd-v", PasteUrl, Some("Connections")),
        KeyBinding::new("ctrl-v", PasteUrl, Some("Connections")),
    ]);
}

/// The driver list in the dropdown, in `DriverKind::ALL` order.
fn driver_names() -> Vec<SharedString> {
    DriverKind::ALL.iter().map(|d| d.label().into()).collect()
}

impl EventEmitter<ConnectionsEvent> for ConnectionsView {}

#[derive(Clone, PartialEq, Eq)]
enum Selection {
    New,
    Saved(String),
    NewProject,
    Project(String),
}

enum TestState {
    Idle,
    Running,
    Passed {
        description: String,
        elapsed: Duration,
    },
    Failed(SharedString),
}

pub struct ConnectionsView {
    store: Store,
    search: Entity<InputState>,
    list_focus: FocusHandle,
    selection: Selection,

    url: Entity<InputState>,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    database: Entity<InputState>,
    path: Entity<InputState>,
    socket: Entity<InputState>,
    tls_ca: Entity<InputState>,
    tls_cert: Entity<InputState>,
    tls_key: Entity<InputState>,
    ssh_enabled: bool,
    ssh_host: Entity<InputState>,
    ssh_port: Entity<InputState>,
    ssh_user: Entity<InputState>,
    ssh_key: Entity<InputState>,
    ssh_secret: Entity<InputState>,
    /// The driver's options, a `key=value` per line.
    options: Entity<TextareaState>,
    safety: Safety,
    /// Whether the socket, options and certificate fields are shown.
    show_advanced: bool,
    driver: DriverKind,
    pub(super) driver_select: Entity<SelectState<Vec<SharedString>>>,
    ssl: SslMode,
    tag: Tag,
    /// Bumped on every URL keystroke; the fill after the pause only runs if
    /// nothing was typed since.
    url_generation: u64,
    /// The name the last URL fill chose, so the next fill may replace it
    /// but never a name the user typed.
    auto_name: Option<String>,
    save_password: bool,

    /// The project being edited: its name, and its connections in order.
    project_name: Entity<InputState>,
    project_members: Vec<String>,

    test: TestState,
    connecting: bool,
    /// Why the last action failed: validation, saving or connecting.
    error: Option<SharedString>,
    /// Something worth knowing that didn't stop anything, such as a password
    /// the credential store refused.
    notice: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl ConnectionsView {
    /// `initial` is a URL or file path from the command line. It connects
    /// right away and is not saved.
    pub fn new(initial: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = Store::load_default();
        let input = |placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = SharedString::from(placeholder.to_string());
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let search = input("Search connections", window, cx);
        let url = input(
            "Paste a URL, e.g. postgres://user:password@host:5432/db",
            window,
            cx,
        );
        let name = input("Name", window, cx);
        let project_name = input("Project name", window, cx);
        let host = input("localhost", window, cx);
        let port = input("", window, cx);
        let user = input("User", window, cx);
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password")
                .masked(true)
        });
        let database = input("Database", window, cx);
        let path = input("/path/to/database.sqlite", window, cx);
        let socket = input("/var/run/postgresql, or /tmp/mysql.sock", window, cx);
        let tls_ca = input(
            "CA certificate (PEM), instead of the public roots",
            window,
            cx,
        );
        let tls_cert = input("Client certificate (PEM)", window, cx);
        let tls_key = input("Client key (PEM)", window, cx);
        let ssh_host = input("bastion.example.com, or a ~/.ssh/config alias", window, cx);
        let ssh_port = input("22", window, cx);
        let ssh_user = input("User (from ~/.ssh/config when empty)", window, cx);
        let ssh_key = input(
            "Private key (the agent and default keys when empty)",
            window,
            cx,
        );
        let ssh_secret = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password or key passphrase")
                .masked(true)
        });
        let options = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 8));
        let driver_select =
            cx.new(|cx| SelectState::new(driver_names(), Some(IndexPath::new(0)), window, cx));

        let mut subscriptions = vec![
            cx.subscribe_in(&driver_select, window, |this, _, event, window, cx| {
                let SelectEvent::Confirm(Some(label)) = event else {
                    return;
                };
                if let Some(driver) = DriverKind::ALL.iter().find(|d| d.label() == label.as_ref()) {
                    this.set_driver(*driver, window, cx);
                }
            }),
            cx.subscribe(&search, |_, _, event, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&url, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.fill_from_url(window, cx),
                // A URL fills the form on its own, once typing or pasting
                // has paused.
                InputEvent::Change => this.schedule_fill(window, cx),
                _ => {}
            }),
        ];
        // Enter in any field connects, and a URL pasted into any field fills
        // the whole form, as if it had gone in the URL box.
        for field in [
            &name,
            &host,
            &port,
            &user,
            &password,
            &database,
            &path,
            &socket,
            &ssh_host,
            &ssh_port,
            &ssh_user,
            &ssh_secret,
        ] {
            let field_entity = field.clone();
            subscriptions.push(cx.subscribe_in(
                field,
                window,
                move |this, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.connect(window, cx),
                    InputEvent::Change => this.schedule_field_fill(&field_entity, window, cx),
                    _ => {}
                },
            ));
        }

        let mut view = Self {
            notice: store.warning.clone().map(Into::into),
            store,
            search,
            list_focus: cx.focus_handle(),
            selection: Selection::New,
            url,
            name,
            host,
            port,
            user,
            password,
            database,
            path,
            socket,
            tls_ca,
            tls_cert,
            tls_key,
            ssh_enabled: false,
            ssh_host,
            ssh_port,
            ssh_user,
            ssh_key,
            ssh_secret,
            options,
            safety: Safety::default(),
            show_advanced: false,
            driver: DriverKind::Postgres,
            driver_select,
            ssl: SslMode::default(),
            tag: Tag::None,
            url_generation: 0,
            auto_name: None,
            save_password: true,
            project_name,
            project_members: Vec::new(),
            test: TestState::Idle,
            connecting: false,
            error: None,
            _subscriptions: subscriptions,
        };

        match initial.map(|target| (ConnectParams::parse(&target), target)) {
            Some((Ok(params), _)) => {
                view.fill_form(&params, window, cx);
                // The target can hold a password, so it doesn't become the name.
                view.open(params, String::new(), None, window, cx);
            }
            Some((Err(error), _)) => {
                view.new_connection(window, cx);
                view.error = Some(format!("{error:#}").into());
            }
            None => match view.store.connections().first().map(|c| c.id.clone()) {
                Some(id) => view.select(id, window, cx),
                None => view.new_connection(window, cx),
            },
        }
        window.focus(&view.list_focus, cx);
        view.watch_store(window, cx);
        view
    }

    /// Picks up connections and projects that the command line or the MCP
    /// server saved while this screen is open. A stat a second is all it
    /// costs; the form being edited is left alone.
    fn watch_store(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut seen = self.store.modified();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update_in(cx, |this, window, cx| {
                    let modified = this.store.modified();
                    if modified == seen {
                        return;
                    }
                    seen = modified;
                    this.store.refresh();
                    let gone = match &this.selection {
                        Selection::Saved(id) => this.store.get(id).is_none(),
                        Selection::Project(id) => this.store.project(id).is_none(),
                        Selection::New | Selection::NewProject => false,
                    };
                    if gone {
                        match this.store.connections().first().map(|c| c.id.clone()) {
                            Some(id) => this.select(id, window, cx),
                            None => this.new_connection(window, cx),
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Waits for typing in the URL box to pause, then fills the form.
    fn schedule_fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.url_generation += 1;
        let generation = self.url_generation;
        let value = self.url.read(cx).value().trim().to_string();
        if !looks_like_url(&value) {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.url_generation == generation {
                    this.fill_from_url(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// A URL typed or pasted into another field fills the form once typing
    /// pauses. `postgres://` alone would parse, so waiting matters.
    fn schedule_field_fill(
        &mut self,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = field.read(cx).value().trim().to_string();
        if !looks_like_url(&value) {
            return;
        }
        self.url_generation += 1;
        let generation = self.url_generation;
        let field = field.clone();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.url_generation != generation {
                    return;
                }
                let value = field.read(cx).value().trim().to_string();
                if looks_like_url(&value) && ConnectParams::parse(&value).is_ok() {
                    set_text(&field, "", window, cx);
                    this.apply_url(&value, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// `⌘V` with nothing focused: a URL on the clipboard fills the form.
    fn paste_url(&mut self, _: &PasteUrl, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let text = text.trim().to_string();
        if looks_like_url(&text) {
            self.apply_url(&text, window, cx);
        } else {
            self.error = Some("The clipboard doesn't hold a connection URL.".into());
            cx.notify();
        }
    }

    /// Fills the form from a URL, wherever it came from.
    fn apply_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        match ConnectParams::parse(url) {
            Ok(params) => {
                self.fill_form(&params, window, cx);
                let current = self.name.read(cx).value().trim().to_string();
                if current.is_empty() || Some(&current) == self.auto_name.as_ref() {
                    let name = default_name(&params);
                    set_text(&self.name, name.clone(), window, cx);
                    self.auto_name = Some(name);
                }
                set_text(&self.url, "", window, cx);
                self.reset_feedback();
            }
            Err(error) => self.error = Some(format!("{error:#}").into()),
        }
        cx.notify();
    }

    fn saved(&self) -> Option<&SavedConnection> {
        match &self.selection {
            Selection::Saved(id) => self.store.get(id),
            _ => None,
        }
    }

    /// The saved connections that match the search, most recent first.
    fn visible(&self, cx: &App) -> Vec<&SavedConnection> {
        let needle = self.search.read(cx).value().to_lowercase();
        self.store
            .connections()
            .into_iter()
            .filter(|c| {
                needle.is_empty()
                    || c.name.to_lowercase().contains(&needle)
                    || c.summary().to_lowercase().contains(&needle)
            })
            .collect()
    }

    fn new_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = Selection::New;
        self.tag = Tag::None;
        self.safety = Safety::default();
        self.save_password = true;
        set_text(&self.name, "", window, cx);
        self.fill_form(&ConnectParams::new(self.driver), window, cx);
        self.reset_feedback();
        cx.notify();
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = self.store.get(&id).cloned() else {
            return;
        };
        self.selection = Selection::Saved(id);
        self.tag = saved.tag;
        self.safety = saved.safety;
        self.save_password = saved.save_password;
        set_text(&self.name, saved.name.clone(), window, cx);
        // The password stays in the credential store until it's needed, so
        // browsing the list never triggers a Keychain prompt.
        self.fill_form(&saved.params(), window, cx);
        self.reset_feedback();
        cx.notify();
    }

    fn reset_feedback(&mut self) {
        self.test = TestState::Idle;
        self.error = None;
    }

    fn sync_driver_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = DriverKind::ALL
            .iter()
            .position(|d| *d == self.driver)
            .unwrap_or(0);
        self.driver_select.update(cx, |select, cx| {
            if select.selected_index(cx) != Some(IndexPath::new(ix)) {
                select.set_selected_index(Some(IndexPath::new(ix)), window, cx);
            }
        });
    }

    fn fill_form(&mut self, params: &ConnectParams, window: &mut Window, cx: &mut Context<Self>) {
        self.driver = params.kind;
        self.sync_driver_select(window, cx);
        self.ssl = params.ssl;
        set_text(&self.host, params.host.clone(), window, cx);
        let port = params.port.map(|p| p.to_string()).unwrap_or_default();
        set_text(&self.port, port, window, cx);
        set_text(&self.user, params.user.clone(), window, cx);
        set_text(&self.password, params.password.clone(), window, cx);
        set_text(&self.database, params.database.clone(), window, cx);
        set_text(&self.path, params.path.clone(), window, cx);
        set_text(&self.socket, params.socket.clone(), window, cx);
        set_text(&self.tls_ca, params.tls.ca.clone(), window, cx);
        set_text(&self.tls_cert, params.tls.cert.clone(), window, cx);
        set_text(&self.tls_key, params.tls.key.clone(), window, cx);
        let ssh = params.ssh.clone().unwrap_or_default();
        self.ssh_enabled = !ssh.host.is_empty();
        set_text(&self.ssh_host, ssh.host, window, cx);
        set_text(
            &self.ssh_port,
            ssh.port.map(|p| p.to_string()).unwrap_or_default(),
            window,
            cx,
        );
        set_text(&self.ssh_user, ssh.user, window, cx);
        set_text(&self.ssh_key, ssh.key_path, window, cx);
        set_text(&self.ssh_secret, ssh.secret, window, cx);
        let options: String = params
            .options
            .iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect();
        self.options.update(cx, |state, cx| {
            state.set_value(options.trim_end().to_string(), window, cx)
        });
        // Advanced settings in use are shown, so they're never forgotten.
        self.show_advanced =
            !params.socket.is_empty() || !params.tls.is_empty() || !params.options.is_empty();
        self.update_placeholders(window, cx);
    }

    fn update_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let port: SharedString = self
            .driver
            .default_port()
            .map(|p| p.to_string())
            .unwrap_or_default()
            .into();
        self.port
            .update(cx, |state, cx| state.set_placeholder(port, window, cx));
        let password = if self.saved().is_some_and(|s| s.save_password) {
            "Saved in the system keychain"
        } else {
            "Password"
        };
        self.password
            .update(cx, |state, cx| state.set_placeholder(password, window, cx));
        let info = self.driver.info();
        let url: SharedString = format!("Paste a URL, e.g. {}", info.url_example).into();
        self.url
            .update(cx, |state, cx| state.set_placeholder(url, window, cx));
        let database: SharedString = info.database_hint.into();
        self.database
            .update(cx, |state, cx| state.set_placeholder(database, window, cx));
        let options: SharedString = info.options_help.replace(" · ", "\n").into();
        self.options
            .update(cx, |state, cx| state.set_placeholder(options, window, cx));
    }

    fn set_driver(&mut self, driver: DriverKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.driver == driver {
            return;
        }
        // Keep the port in step with the driver unless it was changed by hand.
        let port = self.port.read(cx).value().trim().to_string();
        let old_default = self.driver.default_port().map(|p| p.to_string());
        if port.is_empty() || Some(&port) == old_default.as_ref() {
            let port = driver
                .default_port()
                .map(|p| p.to_string())
                .unwrap_or_default();
            set_text(&self.port, port, window, cx);
        }
        if self.host.read(cx).value().trim().is_empty() && !driver.is_file() {
            set_text(&self.host, "localhost", window, cx);
        }
        // An engine that can't negotiate TLS (Redis) starts plain, as
        // `Prefer` would mean nothing to it.
        if !driver.info().supports.tls_negotiation && self.ssl == SslMode::Prefer {
            self.ssl = driver.info().default_ssl;
        }
        self.driver = driver;
        self.sync_driver_select(window, cx);
        self.reset_feedback();
        self.update_placeholders(window, cx);
        cx.notify();
    }

    fn fill_from_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().trim().to_string();
        if url.is_empty() {
            return;
        }
        self.apply_url(&url, window, cx);
    }

    /// Picks a file and puts its path in a field: a key or certificate.
    fn browse_into(
        &mut self,
        target: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                set_text(&target, path.to_string_lossy().into_owned(), window, cx);
                this.reset_feedback();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                set_text(&this.path, path.to_string_lossy().into_owned(), window, cx);
                if this.name.read(cx).value().trim().is_empty() {
                    let name = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    set_text(&this.name, name, window, cx);
                }
                this.reset_feedback();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The form as connection parameters, or what's wrong with it.
    fn params(&self, cx: &App) -> Result<ConnectParams, String> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let mut params = ConnectParams::new(self.driver);
        if self.driver.is_file() {
            params.path = text(&self.path);
            if params.path.is_empty() {
                return Err("Choose a database file.".into());
            }
            return Ok(params);
        }
        params.host = text(&self.host);
        if params.host.is_empty() {
            return Err("Enter a host.".into());
        }
        let port = text(&self.port);
        if !port.is_empty() {
            match port.parse::<u16>() {
                Ok(port) if port > 0 => params.port = Some(port),
                _ => return Err("The port must be a number from 1 to 65535.".into()),
            }
        }
        params.user = text(&self.user);
        // Passwords may legitimately start or end with spaces.
        params.password = self.password.read(cx).value().to_string();
        params.database = text(&self.database);
        params.ssl = self.ssl;
        params.socket = text(&self.socket);
        params.tls = TlsFiles {
            ca: text(&self.tls_ca),
            cert: text(&self.tls_cert),
            key: text(&self.tls_key),
        };
        if params.tls.cert.is_empty() != params.tls.key.is_empty() {
            return Err("A client certificate needs its key, and a key its certificate.".into());
        }
        if self.ssh_enabled {
            let host = text(&self.ssh_host);
            if host.is_empty() {
                return Err("Enter the SSH host, or turn off the SSH tunnel.".into());
            }
            let port = text(&self.ssh_port);
            let port = match port.as_str() {
                "" => None,
                port => match port.parse::<u16>() {
                    Ok(port) if port > 0 => Some(port),
                    _ => return Err("The SSH port must be a number from 1 to 65535.".into()),
                },
            };
            params.ssh = Some(SshTunnel {
                host,
                port,
                user: text(&self.ssh_user),
                key_path: text(&self.ssh_key),
                secret: self.ssh_secret.read(cx).value().to_string(),
            });
        }
        for line in self.options.read(cx).value().lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!("Options are key=value, one per line: {line}"));
            };
            params
                .options
                .insert(key.trim().to_string(), value.trim().to_string());
        }
        params.read_only = self.safety.resolve(self.tag) == Safety::ReadOnly;
        Ok(params)
    }

    /// Saves the form and returns what was saved, or shows why it couldn't.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<SavedConnection> {
        let params = match self.params(cx) {
            Ok(params) => params,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return None;
            }
        };
        let mut name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            name = default_name(&params);
            set_text(&self.name, name.clone(), window, cx);
        }
        let saved = match self.saved().cloned() {
            Some(mut saved) => {
                saved.name = name;
                saved.tag = self.tag;
                saved.safety = self.safety;
                saved.save_password = self.save_password;
                saved.set_params(&params);
                saved
            }
            None => {
                let mut saved = SavedConnection::new(name, self.tag, &params, self.save_password);
                saved.safety = self.safety;
                saved
            }
        };
        if let Err(error) = self.store.upsert(saved.clone()) {
            self.error = Some(format!("Couldn't save: {error:#}").into());
            cx.notify();
            return None;
        }
        self.selection = Selection::Saved(saved.id.clone());
        self.error = None;
        self.update_placeholders(window, cx);
        let ssh_secret = params.ssh.map(|ssh| ssh.secret).unwrap_or_default();
        self.store_password(&saved, params.password, ssh_secret, window, cx);
        cx.notify();
        Some(saved)
    }

    /// Keeps the credential store in step with the "save password" choice. An
    /// empty field leaves a saved password as it is.
    fn store_password(
        &mut self,
        saved: &SavedConnection,
        password: String,
        ssh_secret: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = saved.id.clone();
        let ssh_id = saved.ssh_secret_id();
        let keep = saved.save_password;
        let has_ssh = saved.has_ssh();
        if keep && password.is_empty() && ssh_secret.is_empty() {
            return;
        }
        let task = cx.background_executor().spawn(async move {
            if keep {
                if !password.is_empty() {
                    secrets::set_password(&id, &password)?;
                }
                if !ssh_secret.is_empty() {
                    secrets::set_password(&ssh_id, &ssh_secret)?;
                } else if !has_ssh {
                    secrets::delete_password(&ssh_id)?;
                }
                Ok(())
            } else {
                secrets::delete_password(&id)?;
                secrets::delete_password(&ssh_id)
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = task.await {
                this.update(cx, |this, cx| {
                    this.notice = Some(
                        format!(
                            "{error:#}. The password wasn't saved, so enter it each time you connect."
                        )
                        .into(),
                    );
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// The form's parameters, with the saved password filled in when the
    /// field is empty. Runs on a background thread.
    fn resolve_password(
        mut params: ConnectParams,
        saved_id: Option<String>,
    ) -> anyhow::Result<ConnectParams> {
        if let Some(id) = saved_id {
            fill_secrets(&mut params, &id)?;
        }
        Ok(params)
    }

    fn saved_password_id(&self) -> Option<String> {
        self.saved()
            .filter(|s| s.save_password)
            .map(|s| s.id.clone())
    }

    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.test, TestState::Running) {
            return;
        }
        let params = match self.params(cx) {
            Ok(params) => params,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        let saved_id = self.saved_password_id();
        self.error = None;
        self.test = TestState::Running;
        cx.notify();

        let task = cx.background_executor().spawn(async move {
            let params = Self::resolve_password(params, saved_id)?;
            let started = Instant::now();
            let connection = db::connect(&params)?;
            anyhow::Ok((connection.describe(), started.elapsed()))
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update(cx, |this, cx| {
                this.test = match outcome {
                    Ok((description, elapsed)) => TestState::Passed {
                        description,
                        elapsed,
                    },
                    Err(error) => TestState::Failed(format!("{error:#}").into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        let Some(saved) = self.save(window, cx) else {
            return;
        };
        let Ok(params) = self.params(cx) else {
            return;
        };
        let name = saved.name.clone();
        self.open(params, name, Some(saved), window, cx);
    }

    /// Connects and hands the session to the app. `saved` is the connection
    /// to mark as used; it's `None` for a target from the command line.
    fn open(
        &mut self,
        params: ConnectParams,
        name: String,
        saved: Option<SavedConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connecting = true;
        self.error = None;
        self.test = TestState::Idle;
        cx.notify();

        let session_id = saved.as_ref().map(|s| s.id.clone());
        let tag = saved.as_ref().map(|s| s.tag).unwrap_or_default();
        let safety = saved.as_ref().map_or(Safety::Off, SavedConnection::safety);
        let saved_id = saved
            .as_ref()
            .filter(|s| s.save_password)
            .map(|s| s.id.clone());
        let task = cx.background_executor().spawn(async move {
            let params = Self::resolve_password(params, saved_id)?;
            tracing::info!(?params, "connecting");
            let mut connection = db::connect(&params).inspect_err(|error| {
                tracing::warn!(%error, "connection failed");
            })?;
            let relations = connection.relations();
            anyhow::Ok(
                Session::new(session_id, name, tag, params, connection, relations)
                    .with_safety(safety),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update(cx, |this, cx| {
                this.connecting = false;
                match outcome {
                    Ok(session) => {
                        if let Some(saved) = &saved {
                            // Not worth failing the connection over.
                            this.store.touch(&saved.id).ok();
                        }
                        cx.emit(ConnectionsEvent::Connected(session));
                    }
                    Err(error) => this.error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(original) = self.saved().cloned() else {
            return;
        };
        let copy = original.duplicate();
        if let Err(error) = self.store.upsert(copy.clone()) {
            self.error = Some(format!("Couldn't save: {error:#}").into());
            cx.notify();
            return;
        }
        if original.save_password {
            let (from, to) = (original.id.clone(), copy.id.clone());
            cx.background_executor()
                .spawn(async move {
                    for suffix in ["", "#ssh"] {
                        let (from, to) = (format!("{from}{suffix}"), format!("{to}{suffix}"));
                        if let Ok(Some(password)) = secrets::password(&from) {
                            secrets::set_password(&to, &password).ok();
                        }
                    }
                })
                .detach();
        }
        self.select(copy.id, window, cx);
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = self.saved().cloned() else {
            return;
        };
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let id = saved.id.clone();
            dialog
                .title(format!("Delete “{}”?", saved.name))
                .description("This removes the saved connection and its saved password.")
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    view.update(cx, |this, cx| this.delete(&id, window, cx))
                        .ok();
                    true
                })
        });
    }

    fn delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.store.remove(id) {
            self.error = Some(format!("Couldn't delete: {error:#}").into());
            cx.notify();
            return;
        }
        let owned = id.to_string();
        cx.background_executor()
            .spawn(async move {
                secrets::delete_password(&owned).ok();
                secrets::delete_password(&format!("{owned}#ssh")).ok();
            })
            .detach();
        match self.store.connections().first().map(|c| c.id.clone()) {
            Some(next) => self.select(next, window, cx),
            None => self.new_connection(window, cx),
        }
    }

    /// Up and down walk the projects, then the connections; Enter opens the
    /// one selected.
    fn on_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows: Vec<Selection> = self
            .visible_projects(cx)
            .iter()
            .map(|p| Selection::Project(p.id.clone()))
            .chain(
                self.visible(cx)
                    .iter()
                    .map(|c| Selection::Saved(c.id.clone())),
            )
            .collect();
        let current = rows.iter().position(|row| *row == self.selection);
        let next = match event.keystroke.key.as_str() {
            "down" => current.map_or(0, |i| (i + 1).min(rows.len().saturating_sub(1))),
            "up" => current.map_or(0, |i| i.saturating_sub(1)),
            "enter" => {
                match &self.selection {
                    Selection::Project(_) => self.open_project(cx),
                    Selection::Saved(_) => self.connect(window, cx),
                    _ => {}
                }
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        match rows.get(next).cloned() {
            Some(Selection::Project(id)) => self.select_project(id, window, cx),
            Some(Selection::Saved(id)) => self.select(id, window, cx),
            _ => {}
        }
        cx.stop_propagation();
    }
}

fn set_text(
    input: &Entity<InputState>,
    value: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    let value: SharedString = value.into();
    input.update(cx, |state, cx| state.set_value(value, window, cx));
}

/// Whether text is worth trying as a connection URL.
fn looks_like_url(text: &str) -> bool {
    text.contains("://") && !text.contains('\n')
}

impl Render for ConnectionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("connections")
            .key_context("Connections")
            .track_focus(&self.list_focus)
            .on_action(cx.listener(Self::paste_url))
            .size_full()
            .child(
                TitleBar::new().child(
                    h_flex()
                        .flex_1()
                        .justify_between()
                        .pr_2()
                        .child(div().text_sm().font_medium().child("Connections"))
                        .child(
                            Button::new("preferences")
                                .ghost()
                                .small()
                                .icon(assets::IconName::Settings)
                                .tooltip(format!("Preferences  {}", shortcut(",")))
                                .on_click(|_, window, cx| crate::preferences::open(window, cx)),
                        ),
                ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_list(cx))
                    .child(match self.selection {
                        Selection::NewProject | Selection::Project(_) => {
                            self.render_project_form(cx).into_any_element()
                        }
                        Selection::New | Selection::Saved(_) => {
                            self.render_form(window, cx).into_any_element()
                        }
                    }),
            )
    }
}
