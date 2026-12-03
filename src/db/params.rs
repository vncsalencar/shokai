//! What a connection is opened with, and the pieces every driver's URL
//! reader shares: the authority (`user:pass@host:port`), several hosts,
//! query parameters and percent-decoding.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use super::DriverKind;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    Disable,
    /// Use TLS when the server offers it, without verifying the certificate.
    #[default]
    Prefer,
    /// Always use TLS, without verifying the certificate.
    Require,
    /// Always use TLS and verify the certificate's chain, but not that it
    /// names the host: for servers reached by IP, or through a tunnel.
    VerifyCa,
    /// Always use TLS and verify the certificate and host name.
    VerifyFull,
}

impl SslMode {
    pub const ALL: [SslMode; 5] = [
        SslMode::Disable,
        SslMode::Prefer,
        SslMode::Require,
        SslMode::VerifyCa,
        SslMode::VerifyFull,
    ];

    /// Reads libpq's names, and the spellings other clients use for them.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(
            match name.trim().to_ascii_lowercase().replace('_', "-").as_str() {
                "disable" | "disabled" | "false" | "off" | "0" | "allow" => SslMode::Disable,
                "prefer" | "preferred" => SslMode::Prefer,
                "require"
                | "required"
                | "true"
                | "on"
                | "1"
                | "skip-verify"
                | "accept-invalid-certs" => SslMode::Require,
                "verify-ca" => SslMode::VerifyCa,
                "verify-full" | "verify-identity" | "strict" => SslMode::VerifyFull,
                _ => return None,
            },
        )
    }

    /// Whether the server's certificate is checked against trusted roots.
    pub fn verifies(self) -> bool {
        matches!(self, SslMode::VerifyCa | SslMode::VerifyFull)
    }
}

/// Certificate files for TLS, as paths to PEM files. All optional: a CA
/// replaces the public roots when verifying; a certificate and key are sent
/// to servers that ask for a client certificate.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlsFiles {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ca: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cert: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
}

impl TlsFiles {
    pub fn is_empty(&self) -> bool {
        self.ca.is_empty() && self.cert.is_empty() && self.key.is_empty()
    }
}

/// An SSH server to reach the database through, as `ssh -L` does.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTunnel {
    /// A host name, or an alias from `~/.ssh/config`, which can carry the
    /// user, key, port and jump hosts itself.
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// A private key file. Without one, the SSH agent and the keys `ssh`
    /// finds on its own are tried.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_path: String,
    /// The SSH password, or the key's passphrase. Kept in the credential
    /// store, never in the connections file.
    #[serde(skip)]
    pub secret: String,
}

impl fmt::Debug for SshTunnel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshTunnel")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("key_path", &self.key_path)
            .field("secret", &redacted(&self.secret))
            .finish()
    }
}

/// Everything needed to open a connection.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectParams {
    pub kind: DriverKind,
    /// The server's host name or address. Postgres takes a list,
    /// `a:5432,b:5433`, and tries each in turn.
    pub host: String,
    pub port: Option<u16>,
    pub user: String,
    pub password: String,
    pub database: String,
    pub ssl: SslMode,
    /// The database file, for file engines.
    pub path: String,
    /// A Unix socket to connect through instead of TCP: a directory for
    /// Postgres, the socket file for MySQL and Redis.
    pub socket: String,
    pub tls: TlsFiles,
    pub ssh: Option<SshTunnel>,
    /// Settings particular to a driver, such as Postgres's `search_path`,
    /// and two every driver understands: `connect_timeout` in seconds, and
    /// `init`, statements run right after connecting.
    pub options: BTreeMap<String, String>,
    /// Refuse writes: the server is asked to, where it can be, and the
    /// client refuses the rest.
    pub read_only: bool,
    /// The name TLS checks the server's certificate against, when it isn't
    /// where the connection goes: set for a connection through an SSH
    /// tunnel. Never saved.
    pub tls_host: String,
}

fn redacted(secret: &str) -> &'static str {
    if secret.is_empty() { "" } else { "<redacted>" }
}

/// Written by hand so the password never reaches a log line.
impl fmt::Debug for ConnectParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectParams")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &redacted(&self.password))
            .field("database", &self.database)
            .field("ssl", &self.ssl)
            .field("path", &self.path)
            .field("socket", &self.socket)
            .field("tls", &self.tls)
            .field("ssh", &self.ssh)
            .field("options", &self.options)
            .field("read_only", &self.read_only)
            .finish()
    }
}

impl ConnectParams {
    pub fn new(kind: DriverKind) -> Self {
        let info = kind.info();
        Self {
            kind,
            host: if info.file {
                String::new()
            } else {
                "localhost".into()
            },
            port: info.default_port,
            user: String::new(),
            password: String::new(),
            database: String::new(),
            ssl: info.default_ssl,
            path: String::new(),
            socket: String::new(),
            tls: TlsFiles::default(),
            ssh: None,
            options: BTreeMap::new(),
            read_only: false,
            tls_host: String::new(),
        }
    }

    /// Reads a URL (`postgres://user:pass@host:5432/db`), a connection
    /// string a driver knows (`host=… dbname=…`), or a file path. Each driver
    /// reads its own; `jdbc:` in front of a URL is ignored.
    pub fn parse(target: &str) -> Result<Self> {
        let target = target.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if target.is_empty() {
            bail!("nothing to connect to");
        }
        let target = target.strip_prefix("jdbc:").unwrap_or(target);
        for kind in DriverKind::ALL {
            if let Some(parsed) = (kind.info().parse_url)(target) {
                return parsed;
            }
        }
        match target.split_once("://") {
            Some((scheme, _)) => bail!("unsupported URL scheme: {scheme}://"),
            None => bail!("not a connection URL or a database file: {target}"),
        }
    }

    /// The `connect_timeout` option, or ten seconds.
    pub fn connect_timeout(&self) -> std::time::Duration {
        let seconds = self
            .options
            .get("connect_timeout")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|s| *s > 0)
            .unwrap_or(10);
        std::time::Duration::from_secs(seconds)
    }

    /// The host and port to reach, or the first of several.
    pub fn first_host(&self) -> (String, Option<u16>) {
        let first = self.host.split(',').next().unwrap_or_default().trim();
        match split_host_port(first) {
            Ok((host, Some(port))) => (host, Some(port)),
            Ok((host, None)) => (host, self.port),
            Err(_) => (first.to_string(), self.port),
        }
    }
}

/// A server URL taken apart: `user:password@host:port,host2/path?query#fragment`.
#[derive(Debug, Default)]
pub struct UrlParts {
    pub user: String,
    pub password: String,
    /// One or more hosts, each with its port if it gave one.
    pub hosts: Vec<(String, Option<u16>)>,
    /// What follows the first `/` after the hosts, percent-decoded.
    pub path: String,
    /// Query parameters in order, percent-decoded.
    pub query: Vec<(String, String)>,
    pub fragment: String,
}

impl UrlParts {
    /// The value of the last query parameter of any of these names,
    /// ignoring case.
    pub fn param(&self, names: &[&str]) -> Option<&str> {
        self.query
            .iter()
            .rev()
            .find(|(key, _)| names.iter().any(|n| key.eq_ignore_ascii_case(n)))
            .map(|(_, value)| value.as_str())
    }

    /// Fills the parts every server driver shares: credentials, hosts and
    /// the database from the path. A single host goes in `host` and `port`;
    /// several go in `host` as `a:1,b:2`.
    pub fn apply(&self, params: &mut ConnectParams) {
        if !self.user.is_empty() {
            params.user = self.user.clone();
        }
        if !self.password.is_empty() {
            params.password = self.password.clone();
        }
        match self.hosts.as_slice() {
            [] => {}
            [(host, port)] => {
                if !host.is_empty() {
                    params.host = host.clone();
                }
                if port.is_some() {
                    params.port = *port;
                }
            }
            hosts => {
                params.host = hosts
                    .iter()
                    .map(|(host, port)| match port {
                        Some(port) if host.contains(':') => format!("[{host}]:{port}"),
                        Some(port) => format!("{host}:{port}"),
                        None => host.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                params.port = None;
            }
        }
        params.database = self.path.clone();
        self.apply_timeout(params);
    }

    /// `connect_timeout`, in the spellings drivers use.
    pub fn apply_timeout(&self, params: &mut ConnectParams) {
        if let Some(timeout) = self.param(&["connect_timeout", "connectTimeout", "timeout"]) {
            // Go and JDBC write durations as `10s` or milliseconds.
            let seconds = timeout.trim_end_matches('s').trim();
            params
                .options
                .insert("connect_timeout".into(), seconds.to_string());
        }
    }

    /// Fills TLS settings from the parameters drivers share: `sslmode` and
    /// the libpq certificate files.
    pub fn apply_tls(&self, params: &mut ConnectParams) {
        if let Some(mode) = self
            .param(&["sslmode", "ssl-mode", "ssl_mode", "sslMode"])
            .and_then(SslMode::from_name)
        {
            params.ssl = mode;
        }
        if let Some(ca) = self.param(&["sslrootcert", "ssl-ca", "sslca", "ssl_ca", "tlsCAFile"]) {
            params.tls.ca = ca.to_string();
        }
        if let Some(cert) = self.param(&["sslcert", "ssl-cert", "ssl_cert"]) {
            params.tls.cert = cert.to_string();
        }
        if let Some(key) = self.param(&["sslkey", "ssl-key", "ssl_key"]) {
            params.tls.key = key.to_string();
        }
    }
}

/// Takes apart what follows `scheme://`.
pub fn split_url(rest: &str) -> Result<UrlParts> {
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    // The authority ends at the first `/` after the last `@`, since a
    // password can hold a `/`.
    let at = rest.rfind('@');
    let slash = rest[at.map_or(0, |i| i + 1)..]
        .find('/')
        .map(|i| i + at.map_or(0, |i| i + 1));
    let (authority, path) = match slash {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let mut parts = UrlParts {
        path: percent_decode(path),
        fragment: fragment.to_string(),
        ..Default::default()
    };
    let hosts = match authority.rsplit_once('@') {
        Some((credentials, hosts)) => {
            let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
            parts.user = percent_decode(user);
            parts.password = percent_decode(password);
            hosts
        }
        None => authority,
    };
    for host in hosts.split(',').filter(|h| !h.is_empty()) {
        let (host, port) = split_host_port(host)?;
        parts.hosts.push((percent_decode(&host), port));
    }
    parts.query = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (
                percent_decode(key),
                percent_decode(&value.replace('+', " ")),
            )
        })
        .collect();
    Ok(parts)
}

/// `host`, `host:5432`, `[::1]:5432` or `[::1]`.
pub fn split_host_port(text: &str) -> Result<(String, Option<u16>)> {
    let (host, port) = match text.strip_prefix('[') {
        Some(bracketed) => match bracketed.split_once(']') {
            Some((address, rest)) => (address, rest.strip_prefix(':')),
            None => bail!("unterminated IPv6 address: [{bracketed}"),
        },
        // A bare IPv6 address has several colons and no port.
        None if text.matches(':').count() > 1 => (text, None),
        None => match text.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (text, None),
        },
    };
    let port = match port {
        Some(port) if !port.is_empty() => Some(
            port.parse::<u16>()
                .with_context(|| format!("not a port number: {port}"))?,
        ),
        _ => None,
    };
    Ok((host.to_string(), port))
}

pub fn percent_decode(text: &str) -> String {
    percent_encoding::percent_decode_str(text)
        .decode_utf8_lossy()
        .into_owned()
}

/// Reads `key=value key2='quoted value'` pairs, as libpq's connection
/// strings and ADO.NET's (`key=value;key2=value`) are written.
pub fn split_keywords(text: &str, separator: Option<char>) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let mut chars = text.chars().peekable();
    let is_separator = |c: char| match separator {
        Some(separator) => c == separator,
        None => c.is_whitespace(),
    };
    loop {
        while chars
            .next_if(|c| c.is_whitespace() || is_separator(*c))
            .is_some()
        {}
        if chars.peek().is_none() {
            break;
        }
        let mut key = String::new();
        while let Some(c) = chars.next_if(|c| *c != '=' && !is_separator(*c)) {
            key.push(c);
        }
        while chars.next_if(|c| *c == ' ').is_some() {}
        if chars.next() != Some('=') {
            bail!("expected key=value, found {}", key.trim());
        }
        while chars.next_if(|c| *c == ' ').is_some() {}
        let mut value = String::new();
        match chars.peek() {
            Some(&quote @ ('\'' | '"')) => {
                chars.next();
                loop {
                    match chars.next() {
                        None => bail!("unclosed quote in the value of {}", key.trim()),
                        Some('\\') => value.extend(chars.next()),
                        Some(c) if c == quote => {
                            // A doubled quote is a quote, as in ADO.NET.
                            if chars.next_if_eq(&quote).is_some() {
                                value.push(quote);
                            } else {
                                break;
                            }
                        }
                        Some(c) => value.push(c),
                    }
                }
            }
            _ => {
                while let Some(c) = chars.next_if(|c| !is_separator(*c)) {
                    value.push(c);
                }
            }
        }
        pairs.push((key.trim().to_string(), value.trim_end().to_string()));
    }
    Ok(pairs)
}
