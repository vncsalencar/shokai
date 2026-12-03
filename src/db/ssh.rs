//! SSH tunnels, through the system's `ssh` with `-L`, so `~/.ssh/config`,
//! the agent, keys, known hosts and jump hosts all work as they do in a
//! terminal. A password or key passphrase reaches `ssh` through
//! `SSH_ASKPASS`, which runs this same binary: see `askpass`.
//!
//! Every connection to the same server through the same SSH host shares
//! one tunnel, which closes when the last of them does.

use std::collections::HashMap;
use std::io::Read as _;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};

use super::{
    Canceller, ColumnValue, ConnectParams, Connection, DriverKind, Limits, PageRequest,
    QueryResult, Relation, RowChange, RowSink, SshTunnel, TableStructure,
};

/// The environment variable that holds the secret for `ssh` to ask for.
/// Set only on the `ssh` process; the app reading it at start means it was
/// started as the askpass helper.
pub const ASKPASS_ENV: &str = "SHOKAI_ASKPASS";

/// When the app was started by `ssh` to answer a prompt: prints the secret
/// and returns `true`, and the app exits.
pub fn askpass() -> bool {
    let Ok(secret) = std::env::var(ASKPASS_ENV) else {
        return false;
    };
    // A host key question gets no; anything else is the password prompt.
    let prompt = std::env::args().nth(1).unwrap_or_default().to_lowercase();
    if prompt.contains("(yes/no") {
        println!("no");
    } else {
        println!("{secret}");
    }
    true
}

struct Tunnel {
    child: Mutex<Child>,
    port: u16,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Ok(child) = self.child.get_mut() {
            child.kill().ok();
            child.wait().ok();
        }
    }
}

type TunnelKey = (String, Option<u16>, String, String, String, u16);

static TUNNELS: LazyLock<Mutex<HashMap<TunnelKey, Weak<Tunnel>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Opens a tunnel to the database's server, or reuses one, and connects
/// through it. The connection keeps the tunnel open.
pub fn connect_through(
    tunnel: &SshTunnel,
    params: &ConnectParams,
    connect: fn(&ConnectParams) -> Result<Box<dyn Connection>>,
) -> Result<Box<dyn Connection>> {
    if !params.socket.is_empty() {
        bail!("an SSH tunnel goes to a host and port; clear the socket to use one");
    }
    let (host, port) = params.first_host();
    let port = port
        .or(params.kind.default_port())
        .context("the database's port is needed for an SSH tunnel")?;
    let host = if host.is_empty() {
        "localhost".to_string()
    } else {
        host
    };
    let shared = open(tunnel, &host, port, params.connect_timeout())?;
    let mut local = params.clone();
    local.host = Ipv4Addr::LOCALHOST.to_string();
    local.port = Some(shared.port);
    local.ssh = None;
    // TLS still checks the certificate against the server's own name.
    local.tls_host = host;
    let inner = connect(&local)?;
    Ok(Box::new(Tunneled {
        inner,
        _tunnel: shared,
    }))
}

fn open(tunnel: &SshTunnel, host: &str, port: u16, timeout: Duration) -> Result<Arc<Tunnel>> {
    let key: TunnelKey = (
        tunnel.host.trim().to_string(),
        tunnel.port,
        tunnel.user.clone(),
        tunnel.key_path.clone(),
        host.to_string(),
        port,
    );
    let mut tunnels = TUNNELS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = tunnels.get(&key).and_then(Weak::upgrade) {
        let running = existing
            .child
            .lock()
            .map(|mut child| matches!(child.try_wait(), Ok(None)))
            .unwrap_or(false);
        if running {
            return Ok(existing);
        }
    }
    let opened = Arc::new(spawn(tunnel, host, port, timeout)?);
    tunnels.retain(|_, tunnel| tunnel.strong_count() > 0);
    tunnels.insert(key, Arc::downgrade(&opened));
    Ok(opened)
}

fn spawn(tunnel: &SshTunnel, host: &str, port: u16, timeout: Duration) -> Result<Tunnel> {
    // A free port, given back just before ssh listens on it.
    let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port();
    let target = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let mut command = Command::new(ssh_program());
    command
        .args(["-N", "-T"])
        .args(["-o", "ExitOnForwardFailure=yes"])
        .args(["-o", "ServerAliveInterval=30"])
        .args(["-o", "ServerAliveCountMax=3"])
        .args([
            "-o",
            &format!("ConnectTimeout={}", timeout.as_secs().max(1)),
        ])
        // Trust a host on first use, as most clients do, but never one whose
        // key changed.
        .args(["-o", "StrictHostKeyChecking=accept-new"])
        .args(["-L", &format!("127.0.0.1:{local}:{target}:{port}")]);
    if let Some(port) = tunnel.port {
        command.args(["-p", &port.to_string()]);
    }
    if !tunnel.user.trim().is_empty() {
        command.args(["-l", tunnel.user.trim()]);
    }
    if !tunnel.key_path.trim().is_empty() {
        command.args(["-i", &expand_home(tunnel.key_path.trim())]);
        command.args(["-o", "IdentitiesOnly=yes"]);
    }
    if tunnel.secret.is_empty() {
        // Nothing to answer a prompt with, so fail rather than wait for one.
        command.args(["-o", "BatchMode=yes"]);
    } else {
        let me = std::env::current_exe().context("couldn't find the app to answer ssh")?;
        command
            .env("SSH_ASKPASS", me)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ASKPASS_ENV, &tunnel.secret)
            .args(["-o", "NumberOfPasswordPrompts=1"]);
        if std::env::var_os("DISPLAY").is_none() {
            // Older ssh only uses askpass when there's a display.
            command.env("DISPLAY", ":0");
        }
    }
    command.arg("--").arg(tunnel.host.trim());
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // No console window flashing up for ssh.
        command.creation_flags(0x0800_0000);
    }
    tracing::info!(host = %tunnel.host, local, "opening ssh tunnel");
    let mut child = command
        .spawn()
        .context("couldn't run ssh; is OpenSSH installed?")?;

    // ssh's messages, read as they come so it never blocks on a full pipe.
    let errors = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let errors = errors.clone();
        std::thread::spawn(move || {
            let mut buffer = [0; 1024];
            while let Ok(read) = stderr.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                if let Ok(mut errors) = errors.lock() {
                    errors.push_str(&String::from_utf8_lossy(&buffer[..read]));
                }
            }
        });
    }

    // ssh listens only once it has logged in, so the port answering means
    // the tunnel is up.
    let deadline = Instant::now() + timeout + Duration::from_secs(5);
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, local));
    loop {
        if let Some(status) = child.try_wait()? {
            std::thread::sleep(Duration::from_millis(50));
            let errors = errors.lock().map(|e| e.clone()).unwrap_or_default();
            bail!("the SSH tunnel failed ({status}): {}", ssh_error(&errors));
        }
        if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
            break;
        }
        if Instant::now() > deadline {
            child.kill().ok();
            child.wait().ok();
            let errors = errors.lock().map(|e| e.clone()).unwrap_or_default();
            bail!("the SSH tunnel didn't open in time: {}", ssh_error(&errors));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(Tunnel {
        child: Mutex::new(child),
        port: local,
    })
}

/// ssh's last meaningful message, without the warnings it prints anyway.
fn ssh_error(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("Warning: Permanently added"))
        .collect();
    match lines.last() {
        Some(line) => line.to_string(),
        None => "ssh gave no reason".into(),
    }
}

/// `SHOKAI_SSH`, or the system's ssh.
fn ssh_program() -> String {
    if let Some(program) = std::env::var("SHOKAI_SSH").ok().filter(|p| !p.is_empty()) {
        return program;
    }
    // An app started from the Finder has a short PATH; ssh is in /usr/bin.
    if cfg!(unix) && std::path::Path::new("/usr/bin/ssh").exists() {
        "/usr/bin/ssh".into()
    } else {
        "ssh".into()
    }
}

/// `~/key` as a full path, since ssh is given it as an argument.
fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => std::path::Path::new(&home)
            .join(rest)
            .to_string_lossy()
            .into_owned(),
        _ => path.to_string(),
    }
}

/// A connection that holds its tunnel open. Every method goes to the inner
/// connection, including the provided ones, which drivers override.
struct Tunneled {
    inner: Box<dyn Connection>,
    _tunnel: Arc<Tunnel>,
}

impl Connection for Tunneled {
    fn kind(&self) -> DriverKind {
        self.inner.kind()
    }

    fn describe(&self) -> String {
        format!("{} (SSH)", self.inner.describe())
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        self.inner.canceller()
    }

    fn relations(&mut self) -> Result<Vec<Relation>> {
        self.inner.relations()
    }

    fn stream(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()> {
        self.inner.stream(sql, sink)
    }

    fn execute_with(&mut self, sql: &str, limits: Limits) -> Result<QueryResult> {
        self.inner.execute_with(sql, limits)
    }

    fn structure(&mut self, relation: &Relation) -> Result<TableStructure> {
        self.inner.structure(relation)
    }

    fn fetch_page(&mut self, relation: &Relation, page: &PageRequest) -> Result<QueryResult> {
        self.inner.fetch_page(relation, page)
    }

    fn fetch_value(
        &mut self,
        relation: &Relation,
        key: &[ColumnValue],
        column: &str,
    ) -> Result<Option<String>> {
        self.inner.fetch_value(relation, key, column)
    }

    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64> {
        self.inner.apply_changes(relation, changes)
    }

    fn comparable(&mut self, relation: &Relation, key: &[ColumnValue]) -> Result<Vec<ColumnValue>> {
        self.inner.comparable(relation, key)
    }

    fn definition(&mut self, relation: &Relation) -> Result<String> {
        self.inner.definition(relation)
    }

    fn databases(&mut self) -> Result<Vec<String>> {
        self.inner.databases()
    }

    fn writes(&mut self, text: &str) -> Result<bool> {
        self.inner.writes(text)
    }
}
