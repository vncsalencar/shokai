//! Saved connections, kept as JSON in the platform's config directory.
//! Passwords are never written here; see `secrets`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::db::{ConnectParams, DriverKind, SshTunnel, SslMode, TlsFiles};

const FILE_NAME: &str = "connections.json";

/// A colour label, like TablePlus's, so a production server never looks like
/// a local one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tag {
    #[default]
    None,
    Local,
    Development,
    Staging,
    Production,
}

impl Tag {
    pub const ALL: [Tag; 5] = [
        Tag::None,
        Tag::Local,
        Tag::Development,
        Tag::Staging,
        Tag::Production,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tag::None => "None",
            Tag::Local => "Local",
            Tag::Development => "Development",
            Tag::Staging => "Staging",
            Tag::Production => "Production",
        }
    }
}

/// How carefully a connection is treated: nothing asked, writes confirmed,
/// or writes refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Safety {
    /// Confirm writes on a connection tagged Production; nothing otherwise.
    #[default]
    ByTag,
    Off,
    /// Ask before running statements that write, and before committing
    /// edits.
    Confirm,
    /// Refuse writes: the server is asked to, and the grid can't be edited.
    ReadOnly,
}

impl Safety {
    pub const ALL: [Safety; 4] = [
        Safety::ByTag,
        Safety::Off,
        Safety::Confirm,
        Safety::ReadOnly,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Safety::ByTag => "By tag",
            Safety::Off => "Off",
            Safety::Confirm => "Confirm writes",
            Safety::ReadOnly => "Read-only",
        }
    }

    /// What `ByTag` comes to for a tag.
    pub fn resolve(self, tag: Tag) -> Safety {
        match (self, tag) {
            (Safety::ByTag, Tag::Production) => Safety::Confirm,
            (Safety::ByTag, _) => Safety::Off,
            (safety, _) => safety,
        }
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedConnection {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub tag: Tag,
    driver: DriverKind,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    user: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    ssl: SslMode,
    #[serde(default)]
    path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    socket: String,
    #[serde(default, skip_serializing_if = "TlsFiles::is_empty")]
    tls: TlsFiles,
    /// The tunnel, without its secret, which is in the credential store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh: Option<SshTunnel>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    options: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub safety: Safety,
    /// Whether the password is kept in the credential store.
    #[serde(default)]
    pub save_password: bool,
    /// Seconds since the Unix epoch.
    #[serde(default)]
    pub last_used: Option<u64>,
}

impl SavedConnection {
    pub fn new(name: String, tag: Tag, params: &ConnectParams, save_password: bool) -> Self {
        let mut saved = Self {
            id: new_id(),
            name,
            tag,
            driver: params.kind,
            host: String::new(),
            port: None,
            user: String::new(),
            database: String::new(),
            ssl: SslMode::default(),
            path: String::new(),
            socket: String::new(),
            tls: TlsFiles::default(),
            ssh: None,
            options: BTreeMap::new(),
            safety: Safety::default(),
            save_password,
            last_used: None,
        };
        saved.set_params(params);
        saved
    }

    pub fn kind(&self) -> DriverKind {
        self.driver
    }

    /// What the safety setting comes to with the connection's tag.
    pub fn safety(&self) -> Safety {
        self.safety.resolve(self.tag)
    }

    /// The key the SSH password or passphrase is kept under.
    pub fn ssh_secret_id(&self) -> String {
        format!("{}#ssh", self.id)
    }

    pub fn has_ssh(&self) -> bool {
        self.ssh
            .as_ref()
            .is_some_and(|ssh| !ssh.host.trim().is_empty())
    }

    /// Everything needed to connect except the passwords.
    pub fn params(&self) -> ConnectParams {
        let mut params = ConnectParams::new(self.driver);
        params.host = self.host.clone();
        params.port = self.port;
        params.user = self.user.clone();
        params.database = self.database.clone();
        params.ssl = self.ssl;
        params.path = self.path.clone();
        params.socket = self.socket.clone();
        params.tls = self.tls.clone();
        params.ssh = self.ssh.clone();
        params.options = self.options.clone();
        params.read_only = self.safety() == Safety::ReadOnly;
        params
    }

    pub fn set_params(&mut self, params: &ConnectParams) {
        self.driver = params.kind;
        self.host = params.host.clone();
        self.port = params.port;
        self.user = params.user.clone();
        self.database = params.database.clone();
        self.ssl = params.ssl;
        self.path = params.path.clone();
        self.socket = params.socket.clone();
        self.tls = params.tls.clone();
        self.ssh = params.ssh.clone().filter(|ssh| !ssh.host.trim().is_empty());
        self.options = params.options.clone();
    }

    /// `shop @ localhost`, or the file name, for the list.
    pub fn summary(&self) -> String {
        if self.kind().is_file() {
            return Path::new(&self.path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.clone());
        }
        let mut host = match self.port {
            _ if !self.socket.is_empty() => "socket".to_string(),
            Some(port) if Some(port) != self.kind().default_port() => {
                format!("{}:{port}", self.host)
            }
            _ => self.host.clone(),
        };
        if let Some(ssh) = self.ssh.as_ref().filter(|ssh| !ssh.host.is_empty()) {
            host = format!("{host} via {}", ssh.host);
        }
        if self.database.is_empty() {
            host
        } else {
            format!("{} @ {host}", self.database)
        }
    }

    /// A copy under a new id, for "Duplicate".
    pub fn duplicate(&self) -> Self {
        Self {
            id: new_id(),
            name: format!("{} copy", self.name),
            last_used: None,
            ..self.clone()
        }
    }
}

/// A named set of saved connections, opened together in one window, with
/// its own tabs and layout. Connections are referred to by id; one that has
/// been deleted is skipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub connections: Vec<String>,
    /// Seconds since the Unix epoch.
    #[serde(default)]
    pub last_used: Option<u64>,
}

impl Project {
    pub fn new(name: String, connections: Vec<String>) -> Self {
        Self {
            id: new_id(),
            name,
            connections,
            last_used: None,
        }
    }

    /// The key its layout and window state are kept under.
    pub fn layout_key(&self) -> String {
        format!("project-{}", self.id)
    }
}

/// A name for a connection saved without one.
pub fn default_name(params: &ConnectParams) -> String {
    if params.kind.is_file() {
        return Path::new(&params.path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "SQLite".into());
    }
    if params.database.is_empty() {
        params.host.clone()
    } else {
        format!("{} @ {}", params.database, params.host)
    }
}

/// Unique enough for one user's connection list: the time in nanoseconds
/// plus a per-process counter, in hex.
fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!(
        "{nanos:x}{:04x}",
        COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff
    )
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    connections: Vec<SavedConnection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    projects: Vec<Project>,
}

pub struct Store {
    path: PathBuf,
    connections: Vec<SavedConnection>,
    projects: Vec<Project>,
    /// Set when the file could not be read; the list then starts empty.
    pub warning: Option<String>,
}

impl Store {
    pub fn load_default() -> Self {
        match crate::paths::config_dir() {
            Some(dir) => Self::load(&dir),
            None => Self {
                path: PathBuf::from(FILE_NAME),
                connections: Vec::new(),
                projects: Vec::new(),
                warning: Some("No config directory was found; connections won't be saved.".into()),
            },
        }
    }

    /// Reads the store in `dir`. A missing file is an empty list. A file that
    /// cannot be parsed is moved aside, so the next save doesn't destroy it.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        let mut store = Self {
            path,
            connections: Vec::new(),
            projects: Vec::new(),
            warning: None,
        };
        let text = match fs::read_to_string(&store.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return store,
            Err(error) => {
                store.warning = Some(format!("Couldn't read {}: {error}", store.path.display()));
                return store;
            }
        };
        match serde_json::from_str::<File>(&text) {
            Ok(file) => {
                store.connections = file.connections;
                store.projects = file.projects;
            }
            Err(error) => {
                let backup = store.path.with_extension(format!("json.corrupt-{}", now()));
                let moved = fs::rename(&store.path, &backup).is_ok();
                store.warning = Some(if moved {
                    format!(
                        "Saved connections couldn't be read ({error}). The file was moved to {}.",
                        backup.display()
                    )
                } else {
                    format!("Saved connections couldn't be read: {error}")
                });
            }
        }
        store
    }

    /// Connections, most recently used first, then by name.
    pub fn connections(&self) -> Vec<&SavedConnection> {
        let mut list: Vec<_> = self.connections.iter().collect();
        list.sort_by(|a, b| {
            b.last_used
                .cmp(&a.last_used)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        list
    }

    pub fn get(&self, id: &str) -> Option<&SavedConnection> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// Adds the connection, or replaces the one with the same id, and saves.
    pub fn upsert(&mut self, connection: SavedConnection) -> Result<()> {
        self.refresh();
        match self.connections.iter_mut().find(|c| c.id == connection.id) {
            Some(existing) => *existing = connection,
            None => self.connections.push(connection),
        }
        self.save()
    }

    /// Deletes a connection, and takes it out of the projects it was in.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.refresh();
        self.connections.retain(|c| c.id != id);
        for project in &mut self.projects {
            project.connections.retain(|c| c != id);
        }
        self.save()
    }

    /// Projects, most recently used first, then by name.
    pub fn projects(&self) -> Vec<&Project> {
        let mut list: Vec<_> = self.projects.iter().collect();
        list.sort_by(|a, b| {
            b.last_used
                .cmp(&a.last_used)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        list
    }

    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    /// A project's connections that still exist, in its order.
    pub fn project_connections(&self, project: &Project) -> Vec<SavedConnection> {
        project
            .connections
            .iter()
            .filter_map(|id| self.get(id).cloned())
            .collect()
    }

    /// Adds the project, or replaces the one with the same id, and saves.
    pub fn upsert_project(&mut self, project: Project) -> Result<()> {
        self.refresh();
        match self.projects.iter_mut().find(|p| p.id == project.id) {
            Some(existing) => *existing = project,
            None => self.projects.push(project),
        }
        self.save()
    }

    /// Deletes a project and its saved layout. Its connections stay.
    pub fn remove_project(&mut self, id: &str) -> Result<()> {
        self.refresh();
        self.projects.retain(|p| p.id != id);
        self.save()?;
        if let Some(dir) = crate::paths::config_dir() {
            let key = format!("project-{id}");
            let layouts = dir.join("layouts");
            fs::remove_file(layouts.join(format!("{key}.json"))).ok();
            fs::remove_file(layouts.join(format!("{key}.state.json"))).ok();
        }
        Ok(())
    }

    pub fn touch_project(&mut self, id: &str) -> Result<()> {
        self.refresh();
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == id) {
            project.last_used = Some(now());
        }
        self.save()
    }

    pub fn touch(&mut self, id: &str) -> Result<()> {
        self.refresh();
        if let Some(connection) = self.connections.iter_mut().find(|c| c.id == id) {
            connection.last_used = Some(now());
        }
        self.save()
    }

    /// When the file was last written, to notice changes made by another
    /// process: the command line, the MCP server, or another window.
    pub fn modified(&self) -> Option<SystemTime> {
        fs::metadata(&self.path).and_then(|m| m.modified()).ok()
    }

    /// Takes in what another process wrote since this store was read, so a
    /// change made here never undoes one made there. A file that can't be
    /// read or parsed leaves the list as it is.
    pub fn refresh(&mut self) {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return;
        };
        if let Ok(file) = serde_json::from_str::<File>(&text) {
            self.connections = file.connections;
            self.projects = file.projects;
        }
    }

    /// A connection by id, or by name ignoring case. A name two
    /// connections share is an error that lists their ids.
    pub fn find(&self, name_or_id: &str) -> Result<&SavedConnection> {
        if let Some(saved) = self.get(name_or_id) {
            return Ok(saved);
        }
        let matches: Vec<_> = self
            .connections
            .iter()
            .filter(|c| c.name.to_lowercase() == name_or_id.to_lowercase())
            .collect();
        match matches.as_slice() {
            [one] => Ok(one),
            [] => anyhow::bail!("no saved connection is named or has the id “{name_or_id}”"),
            many => anyhow::bail!(
                "{} connections are named “{name_or_id}”; use an id: {}",
                many.len(),
                many.iter()
                    .map(|c| c.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// A project by id, or by name ignoring case.
    pub fn find_project(&self, name_or_id: &str) -> Result<&Project> {
        if let Some(project) = self.project(name_or_id) {
            return Ok(project);
        }
        let matches: Vec<_> = self
            .projects
            .iter()
            .filter(|p| p.name.to_lowercase() == name_or_id.to_lowercase())
            .collect();
        match matches.as_slice() {
            [one] => Ok(one),
            [] => anyhow::bail!("no project is named or has the id “{name_or_id}”"),
            many => anyhow::bail!(
                "{} projects are named “{name_or_id}”; use an id: {}",
                many.len(),
                many.iter()
                    .map(|p| p.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// Writes to a temporary file and renames it over the old one, so a crash
    /// mid-write never leaves a truncated file.
    fn save(&self) -> Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir).with_context(|| format!("couldn't create {}", dir.display()))?;
        let json = serde_json::to_string_pretty(&File {
            connections: self.connections.clone(),
            projects: self.projects.clone(),
        })?;
        let temp = self.path.with_extension("json.tmp");
        let mut file = fs::File::create(&temp)
            .with_context(|| format!("couldn't write {}", temp.display()))?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &self.path)
            .with_context(|| format!("couldn't write {}", self.path.display()))?;
        Ok(())
    }
}
