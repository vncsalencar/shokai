//! Microsoft SQL Server and Azure SQL, over TDS with `tiberius`.
//!
//! tiberius's own TLS backends are rustls with aws-lc-rs or native-tls
//! (OpenSSL on Linux), so it is built without TLS and this module does the
//! encryption beneath it: the PRELOGIN exchange, then a rustls handshake with
//! the ring provider carried inside PRELOGIN packets, as TDS 7 wants. tiberius
//! is handed the finished stream, sends its own PRELOGIN into it (which is
//! dropped and answered with the server's real reply), and logs in over TLS.

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker, ready};

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::TryStreamExt as _;
use rustls::pki_types::ServerName;
use tiberius::{
    AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, QueryItem,
    SqlBrowser as _, ToSql,
};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::params::{split_host_port, split_url};
use super::{
    Accent, Canceller, ColumnInfo, ColumnValue, ConnectParams, Connection, DriverInfo, DriverKind,
    ForeignKey, IndexInfo, Limits, Match, PageRequest, QueryResult, Relation, RelationKind,
    RowBuilder, RowChange, RowSink, SortDirection, SslMode, Supports, TableStructure, check_one,
    filter_conditions, qualified_name, split_statements, sql_writes,
};

pub const INFO: DriverInfo = DriverInfo {
    id: "sqlserver",
    label: "SQL Server",
    short: "MS",
    accent: Accent::Magenta,
    default_port: Some(1433),
    default_ssl: SslMode::Prefer,
    file: false,
    sql: true,
    supports: Supports {
        tls: true,
        socket: false,
        ssh: true,
        tls_negotiation: true,
    },
    example_query: "SELECT TOP 100 * FROM …",
    database_hint: "Database (the login's default when empty)",
    url_example: "sqlserver://user:password@host:1433/db",
    options_help: "instance=SQLEXPRESS (found through SQL Browser, UDP 1434) · encrypt=strict (TDS 8) · application_name=… · connect_timeout=10 · init=SET LANGUAGE us_english",
    parse_url,
    connect,
    quote_ident: |ident| format!("[{}]", ident.replace(']', "]]")),
    quote_literal: |value| format!("N'{}'", value.replace('\'', "''")),
    text_expr: |column| format!("CAST({column} AS NVARCHAR(MAX))"),
    // The usual collations ignore case already, and LOWER would keep LIKE
    // from using an index for "starts with".
    ilike: |text, pattern| format!("{text} LIKE {pattern} ESCAPE '\\'"),
    row_id: None,
    edit_by_all_columns: true,
};

fn connect(params: &ConnectParams) -> Result<Box<dyn Connection>> {
    Ok(Box::new(SqlServerConnection::open(params)?))
}

fn quote(ident: &str) -> String {
    DriverKind::SqlServer.quote_ident(ident)
}

/// `sqlserver://` and `mssql://` URLs (SQLAlchemy's `mssql+pyodbc://` too),
/// JDBC's and Prisma's `sqlserver://host:1433;database=…;user=…`, ADO.NET and
/// ODBC connection strings (`Server=tcp:host,1433;Database=…`), and a bare
/// `host\instance`.
fn parse_url(target: &str) -> Option<Result<ConnectParams>> {
    if let Some((scheme, rest)) = target.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if matches!(scheme.as_str(), "sqlserver" | "mssql" | "sqlsrv")
            || scheme.starts_with("mssql+")
        {
            return Some(parse_uri(rest));
        }
        return None;
    }
    if is_connection_string(target) {
        return Some(parse_connection_string(target));
    }
    if let Some((host, instance, port)) = bare_instance(target) {
        let mut params = ConnectParams::new(DriverKind::SqlServer);
        params.host = host;
        params.port = port;
        params.options.insert("instance".into(), instance);
        return Some(Ok(params));
    }
    None
}

/// TLS settings as the Microsoft drivers spell them, resolved once every key
/// has been read, since `TrustServerCertificate` changes what `Encrypt` means.
#[derive(Default)]
struct TlsKeys {
    encrypt: Option<String>,
    trust: Option<bool>,
}

impl TlsKeys {
    fn resolve(self, params: &mut ConnectParams) {
        let trust = self.trust.unwrap_or(false);
        match self
            .encrypt
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            // Unencrypted in the Microsoft drivers still means TLS for the
            // login when the server has it; trying TLS without checks is the
            // nearest mode.
            Some("false" | "no" | "optional" | "0") => params.ssl = SslMode::Prefer,
            Some("true" | "yes" | "mandatory" | "1") => {
                params.ssl = if trust {
                    SslMode::Require
                } else {
                    SslMode::VerifyFull
                }
            }
            // TDS 8 always checks the certificate.
            Some("strict") => {
                params.ssl = SslMode::VerifyFull;
                params.options.insert("encrypt".into(), "strict".into());
            }
            _ => {}
        }
    }
}

/// One setting, from a URL's query, a JDBC property or a connection string.
/// Names ignore case, spaces and underscores, so `User ID`, `UID`, `user` and
/// `userName` all land on the user.
fn apply_key(params: &mut ConnectParams, tls: &mut TlsKeys, key: &str, value: &str) -> Result<()> {
    let key: String = key
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .collect::<String>()
        .to_ascii_lowercase();
    let value = value.trim();
    match key.as_str() {
        "server" | "datasource" | "address" | "addr" | "networkaddress" | "servername" => {
            apply_server(params, value)?
        }
        "port" | "portnumber" => {
            params.port = Some(
                value
                    .parse()
                    .with_context(|| format!("not a port number: {value}"))?,
            )
        }
        "instance" | "instancename" if !value.is_empty() => {
            params.options.insert("instance".into(), value.to_string());
        }
        "database" | "initialcatalog" | "databasename" | "db" => {
            params.database = value.to_string()
        }
        "userid" | "uid" | "user" | "username" => params.user = value.to_string(),
        "password" | "pwd" => params.password = value.to_string(),
        "encrypt" => tls.encrypt = Some(value.to_string()),
        "trustservercertificate" | "trustservercert" => {
            tls.trust = Some(matches!(
                value.to_ascii_lowercase().as_str(),
                "true" | "yes" | "1"
            ))
        }
        "sslmode" => {
            if let Some(mode) = SslMode::from_name(value) {
                params.ssl = mode;
            }
        }
        "connecttimeout" | "connectiontimeout" | "logintimeout" | "timeout" => {
            let seconds = value.trim_end_matches('s').trim();
            params
                .options
                .insert("connect_timeout".into(), seconds.to_string());
        }
        "applicationintent" if value.eq_ignore_ascii_case("readonly") => params.read_only = true,
        "applicationname" | "app" => {
            params
                .options
                .insert("application_name".into(), value.to_string());
        }
        _ => {}
    }
    Ok(())
}

/// `tcp:host,1433`, `host\instance`, `host\instance,1433`, `host:1433`,
/// `(local)` or `.`.
fn apply_server(params: &mut ConnectParams, value: &str) -> Result<()> {
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("np:") || lower.starts_with("lpc:") || lower.starts_with("(localdb)") {
        bail!("only TCP connections are supported, not named pipes or shared memory: {value}");
    }
    let value = value
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("tcp:"))
        .map_or(value, |_| &value[4..]);
    let (address, port) = match value.rsplit_once(',') {
        Some((address, port)) => (
            address,
            Some(
                port.trim()
                    .parse::<u16>()
                    .with_context(|| format!("not a port number: {port}"))?,
            ),
        ),
        None => (value, None),
    };
    let (address, instance) = match address.split_once('\\') {
        Some((address, instance)) => (address, Some(instance)),
        None => (address, None),
    };
    let (host, url_port) = split_host_port(address.trim())?;
    params.host = local_host(&host);
    params.port = port.or(url_port);
    if let Some(instance) = instance.filter(|i| !i.is_empty()) {
        // The instance's port comes from SQL Browser unless one is given.
        params
            .options
            .insert("instance".into(), instance.to_string());
    } else if params.port.is_none() {
        params.port = Some(1433);
    }
    Ok(())
}

/// `.` and `(local)` are this machine.
fn local_host(host: &str) -> String {
    match host {
        "" | "." | "(local)" => "localhost".into(),
        other => other.to_string(),
    }
}

fn parse_uri(rest: &str) -> Result<ConnectParams> {
    // JDBC and Prisma put properties after `;` rather than in a query.
    let semicolon = rest.find(';');
    if semicolon.is_some_and(|i| rest.find('?').is_none_or(|q| i < q)) {
        return parse_jdbc(rest);
    }
    let parts = split_url(rest)?;
    let mut params = ConnectParams::new(DriverKind::SqlServer);
    parts.apply(&mut params);
    // `host\instance` in the authority, with the backslash as it is or
    // percent-encoded.
    if let Some((host, instance)) = params.host.clone().split_once('\\') {
        params.host = local_host(host);
        params
            .options
            .insert("instance".into(), instance.to_string());
        if parts.hosts.first().is_none_or(|(_, port)| port.is_none()) {
            params.port = None;
        }
    }
    parts.apply_tls(&mut params);
    let mut tls = TlsKeys::default();
    for (key, value) in &parts.query {
        apply_key(&mut params, &mut tls, key, value)?;
    }
    tls.resolve(&mut params);
    Ok(params)
}

/// `host[\instance][:port];property=value;…`, after `sqlserver://`.
fn parse_jdbc(rest: &str) -> Result<ConnectParams> {
    let mut params = ConnectParams::new(DriverKind::SqlServer);
    let (server, properties) = rest.split_once(';').unwrap_or((rest, ""));
    if !server.trim().is_empty() {
        let (address, instance) = match server.split_once('\\') {
            Some((address, instance)) => {
                // The port may follow the instance: `host\inst:1433`.
                let (instance, port) = instance.split_once(':').unwrap_or((instance, ""));
                (format!("{address}:{port}"), Some(instance))
            }
            None => (server.to_string(), None),
        };
        let (host, port) = split_host_port(address.trim().trim_end_matches(':'))?;
        params.host = local_host(&host);
        params.port = port.or(if instance.is_some() { None } else { Some(1433) });
        if let Some(instance) = instance.filter(|i| !i.is_empty()) {
            params
                .options
                .insert("instance".into(), instance.to_string());
        }
    }
    let mut tls = TlsKeys::default();
    for (key, value) in split_pairs(properties)? {
        apply_key(&mut params, &mut tls, &key, &value)?;
    }
    tls.resolve(&mut params);
    Ok(params)
}

/// The keys an ADO.NET or ODBC connection string for SQL Server starts with
/// or holds, compared without case or spaces.
const SERVER_KEYS: [&str; 6] = [
    "server",
    "datasource",
    "address",
    "addr",
    "networkaddress",
    "driver",
];

/// Whether this reads as `Server=…;Database=…`, rather than a file path or
/// another engine's key-value string. Only the keys are looked at, so a
/// string with a mistake in it is still read here and the mistake reported.
fn is_connection_string(target: &str) -> bool {
    target.split(';').any(|part| {
        part.split_once('=').is_some_and(|(key, _)| {
            let key: String = key
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
                .to_ascii_lowercase();
            SERVER_KEYS.contains(&key.as_str())
        })
    })
}

fn parse_connection_string(text: &str) -> Result<ConnectParams> {
    let mut params = ConnectParams::new(DriverKind::SqlServer);
    let mut tls = TlsKeys::default();
    for (key, value) in split_pairs(text)? {
        apply_key(&mut params, &mut tls, &key, &value)?;
    }
    tls.resolve(&mut params);
    Ok(params)
}

/// `key=value;key=value`, where a value can be quoted with `'` or `"`, or
/// braced as ODBC and JDBC do (`Pwd={a;b}`); a doubled closing character
/// stands for itself.
fn split_pairs(text: &str) -> Result<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace() || *c == ';').is_some() {}
        if chars.peek().is_none() {
            break;
        }
        let mut key = String::new();
        while let Some(c) = chars.next_if(|c| *c != '=' && *c != ';') {
            key.push(c);
        }
        if chars.next() != Some('=') {
            bail!("expected key=value, found {}", key.trim());
        }
        while chars.next_if(|c| *c == ' ').is_some() {}
        let mut value = String::new();
        let close = match chars.peek() {
            Some('{') => Some('}'),
            Some(&quote @ ('\'' | '"')) => Some(quote),
            _ => None,
        };
        match close {
            Some(close) => {
                chars.next();
                loop {
                    match chars.next() {
                        None => bail!("unclosed quote in the value of {}", key.trim()),
                        Some(c) if c == close => {
                            if chars.next_if_eq(&close).is_some() {
                                value.push(close);
                            } else {
                                break;
                            }
                        }
                        Some(c) => value.push(c),
                    }
                }
                while chars.next_if(|c| *c != ';').is_some() {}
            }
            None => {
                while let Some(c) = chars.next_if(|c| *c != ';') {
                    value.push(c);
                }
            }
        }
        pairs.push((key.trim().to_string(), value.trim_end().to_string()));
    }
    Ok(pairs)
}

/// `host\INSTANCE`, or `host\INSTANCE,1433`: what SSMS takes as a server
/// name. Paths have dots, slashes or drive letters, which this doesn't allow.
fn bare_instance(target: &str) -> Option<(String, String, Option<u16>)> {
    let (host, rest) = target.split_once('\\')?;
    let (instance, port) = match rest.split_once(',') {
        Some((instance, port)) => (instance, Some(port.trim().parse().ok()?)),
        None => (rest, None),
    };
    let host_ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '(' | ')'));
    let instance_ok = !instance.is_empty()
        && instance
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '#'));
    (host_ok && instance_ok).then(|| (local_host(host), instance.to_string(), port))
}

fn runtime() -> Result<Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("couldn't start the SQL Server runtime")
}

/// What lets one thread stop the request another is running. The canceller
/// can't write to the socket itself: the connection's thread owns it. So it
/// asks, and wakes that thread, whose next read sends an attention packet.
#[derive(Default)]
struct Interrupt {
    /// A request's reply is being read, so an attention has something to stop.
    in_flight: bool,
    requested: bool,
    sent: bool,
    /// The user asked, rather than the stream having all the rows it wanted.
    by_user: bool,
    waker: Option<Waker>,
}

type Shared = Arc<Mutex<Interrupt>>;

fn lock(interrupt: &Shared) -> MutexGuard<'_, Interrupt> {
    interrupt.lock().unwrap_or_else(|e| e.into_inner())
}

struct SqlServerCanceller(Shared);

impl Canceller for SqlServerCanceller {
    fn cancel(&self) -> Result<()> {
        let mut state = lock(&self.0);
        if state.in_flight {
            state.requested = true;
            state.by_user = true;
            if let Some(waker) = state.waker.take() {
                waker.wake();
            }
        }
        Ok(())
    }
}

const HEADER: usize = 8;
const PRELOGIN: u8 = 0x12;
const REPLY: u8 = 0x04;
const ATTENTION: u8 = 0x06;
/// The packet ends its message.
const END_OF_MESSAGE: u8 = 0x01;
const ENCRYPT_NOT_SUP: u8 = 2;
const ENCRYPT_ON: u8 = 1;
const ENCRYPT_REQ: u8 = 3;

/// A whole one-packet TDS message.
fn packet(kind: u8, payload: &[u8]) -> io::Result<Vec<u8>> {
    let length = u16::try_from(HEADER + payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "TDS packet too large"))?;
    let mut packet = vec![kind, END_OF_MESSAGE];
    packet.extend(length.to_be_bytes());
    // SPID, packet number, window.
    packet.extend([0, 0, 1, 0]);
    packet.extend(payload);
    Ok(packet)
}

/// A PRELOGIN asking for this encryption: version, encryption, an empty
/// instance (so the server checks none), thread id and MARS off.
fn prelogin(encryption: u8) -> io::Result<Vec<u8>> {
    let options: [(u8, &[u8]); 5] = [
        (0, &[0, 0, 0, 0, 0, 0]),
        (1, &[encryption]),
        (2, &[0]),
        (3, &[0, 0, 0, 0]),
        (4, &[0]),
    ];
    let mut table = Vec::new();
    let mut data: Vec<u8> = Vec::new();
    let mut offset = options.len() * 5 + 1;
    for (token, value) in options {
        table.push(token);
        table.extend((offset as u16).to_be_bytes());
        table.extend((value.len() as u16).to_be_bytes());
        data.extend(value);
        offset += value.len();
    }
    table.push(0xff);
    table.extend(data);
    packet(PRELOGIN, &table)
}

/// The ENCRYPTION option of a PRELOGIN reply.
fn reply_encryption(payload: &[u8]) -> Option<u8> {
    let mut at = 0;
    while let Some(&token) = payload.get(at) {
        if token == 0xff {
            break;
        }
        let offset = u16::from_be_bytes([*payload.get(at + 1)?, *payload.get(at + 2)?]) as usize;
        if token == 1 {
            // The high bit asks for a client certificate, beside the level.
            return payload.get(offset).map(|level| level & 0x7f);
        }
        at += 5;
    }
    None
}

/// Reads one message: its raw packets, and their payloads joined.
async fn read_message<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut raw = Vec::new();
    let mut payload = Vec::new();
    loop {
        let mut header = [0u8; HEADER];
        stream.read_exact(&mut header).await?;
        let length = (u16::from_be_bytes([header[2], header[3]]) as usize).max(HEADER);
        let mut body = vec![0u8; length - HEADER];
        stream.read_exact(&mut body).await?;
        raw.extend(header);
        raw.extend(&body);
        payload.extend(body);
        if header[1] & END_OF_MESSAGE != 0 {
            return Ok((raw, payload));
        }
    }
}

/// The TCP stream under TLS. During the handshake TDS 7 carries TLS records
/// inside PRELOGIN packets, so this adds and strips their headers until
/// `handshake_done`; after that, and for TDS 8 from the start, it passes
/// bytes through.
struct Framed {
    tcp: TcpStream,
    handshake: bool,
    header: [u8; HEADER],
    have: usize,
    remaining: usize,
    pending: Vec<u8>,
    out: Vec<u8>,
    written: usize,
}

impl Framed {
    fn new(tcp: TcpStream, handshake: bool) -> Self {
        Self {
            tcp,
            handshake,
            header: [0; HEADER],
            have: 0,
            remaining: 0,
            pending: Vec::new(),
            out: Vec::new(),
            written: 0,
        }
    }
}

impl AsyncRead for Framed {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.handshake {
            return Pin::new(&mut this.tcp).poll_read(cx, buf);
        }
        loop {
            if this.have < HEADER {
                let mut header = ReadBuf::new(&mut this.header[this.have..]);
                ready!(Pin::new(&mut this.tcp).poll_read(cx, &mut header))?;
                let read = header.filled().len();
                if read == 0 {
                    return Poll::Ready(Ok(()));
                }
                this.have += read;
                if this.have < HEADER {
                    continue;
                }
                // SQL Server answers in PRELOGIN packets; some servers use
                // the reply type, as for any other answer.
                if this.header[0] != PRELOGIN && this.header[0] != REPLY {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "expected a PRELOGIN packet during the TLS handshake",
                    )));
                }
                let length = u16::from_be_bytes([this.header[2], this.header[3]]) as usize;
                this.remaining = length.saturating_sub(HEADER);
                if this.remaining == 0 {
                    this.have = 0;
                    continue;
                }
            }
            let mut chunk = vec![0u8; this.remaining.min(buf.remaining())];
            let mut chunk_buf = ReadBuf::new(&mut chunk);
            ready!(Pin::new(&mut this.tcp).poll_read(cx, &mut chunk_buf))?;
            let read = chunk_buf.filled().len();
            buf.put_slice(&chunk[..read]);
            this.remaining -= read;
            if this.remaining == 0 {
                this.have = 0;
            }
            return Poll::Ready(Ok(()));
        }
    }
}

impl AsyncWrite for Framed {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if !this.handshake {
            return Pin::new(&mut this.tcp).poll_write(cx, buf);
        }
        this.pending.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.out.is_empty() && !this.pending.is_empty() {
            this.out = packet(PRELOGIN, &this.pending)?;
            this.pending.clear();
            this.written = 0;
        }
        while this.written < this.out.len() {
            let written =
                ready!(Pin::new(&mut this.tcp).poll_write(cx, &this.out[this.written..]))?;
            if written == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            this.written += written;
        }
        this.out.clear();
        Pin::new(&mut this.tcp).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().tcp).poll_shutdown(cx)
    }
}

enum Transport {
    Plain(TcpStream),
    Tls(Box<TlsStream<Framed>>),
}

impl AsyncRead for Transport {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(tcp) => Pin::new(tcp).poll_read(cx, buf),
            Transport::Tls(tls) => Pin::new(tls.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Transport {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Transport::Plain(tcp) => Pin::new(tcp).poll_write(cx, buf),
            Transport::Tls(tls) => Pin::new(tls.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(tcp) => Pin::new(tcp).poll_flush(cx),
            Transport::Tls(tls) => Pin::new(tls.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(tcp) => Pin::new(tcp).poll_shutdown(cx),
            Transport::Tls(tls) => Pin::new(tls.as_mut()).poll_shutdown(cx),
        }
    }
}

/// Follows the server's packets as they're read, to find where each message
/// ends and whether its last token acknowledges an attention.
#[derive(Default)]
struct Packets {
    header: [u8; HEADER],
    have: usize,
    remaining: usize,
    /// The last bytes of the message so far: a DONE token is 13 bytes.
    tail: Vec<u8>,
}

impl Packets {
    /// Bytes left in the current header or payload, so a read can stop at
    /// the end of a message.
    fn want(&self) -> usize {
        if self.have < HEADER {
            HEADER - self.have
        } else {
            self.remaining
        }
    }

    /// Takes bytes read from the server. Returns, when a message ended
    /// among them, whether it ended with an attention acknowledgement.
    fn feed(&mut self, mut data: &[u8]) -> Option<bool> {
        let mut ended = None;
        while !data.is_empty() {
            if self.have < HEADER {
                let take = (HEADER - self.have).min(data.len());
                self.header[self.have..self.have + take].copy_from_slice(&data[..take]);
                self.have += take;
                data = &data[take..];
                if self.have == HEADER {
                    let length = u16::from_be_bytes([self.header[2], self.header[3]]) as usize;
                    self.remaining = length.saturating_sub(HEADER);
                    if self.remaining == 0 {
                        ended = self.end_packet().or(ended);
                    }
                }
            } else {
                let take = self.remaining.min(data.len());
                self.tail.extend_from_slice(&data[..take]);
                if self.tail.len() > 13 {
                    self.tail.drain(..self.tail.len() - 13);
                }
                self.remaining -= take;
                data = &data[take..];
                if self.remaining == 0 {
                    ended = self.end_packet().or(ended);
                }
            }
        }
        ended
    }

    fn end_packet(&mut self) -> Option<bool> {
        self.have = 0;
        if self.header[1] & END_OF_MESSAGE == 0 {
            return None;
        }
        // DONE, DONEPROC or DONEINPROC with the DONE_ATTN status bit.
        let attention = self.tail.len() == 13
            && matches!(self.tail[0], 0xfd..=0xff)
            && u16::from_le_bytes([self.tail[1], self.tail[2]]) & 0x20 != 0;
        self.tail.clear();
        Some(attention)
    }
}

/// What tiberius talks through. Its PRELOGIN is dropped and answered with the
/// reply the server gave ours. After that it passes bytes through, except
/// that it sends attention packets when asked, and keeps the server's
/// acknowledgement of one away from tiberius when it comes after the reply
/// to the request it stopped.
struct Session {
    io: Transport,
    swallowed: Vec<u8>,
    prelogin_done: bool,
    reply: Vec<u8>,
    replayed: usize,
    incoming: Packets,
    interrupt: Shared,
    attention: Vec<u8>,
    attention_written: usize,
    awaiting_ack: bool,
    /// The next message is the acknowledgement, to read and drop.
    discard: bool,
    scratch: Vec<u8>,
}

impl Session {
    fn new(io: Transport, reply: Vec<u8>, interrupt: Shared) -> Self {
        Self {
            io,
            swallowed: Vec::new(),
            prelogin_done: false,
            reply,
            replayed: 0,
            incoming: Packets::default(),
            interrupt,
            attention: Vec::new(),
            attention_written: 0,
            awaiting_ack: false,
            discard: false,
            scratch: vec![0; 4096],
        }
    }

    /// Reads into the scratch buffer, for bytes tiberius mustn't see.
    fn read_scratch(&mut self, cx: &mut Context<'_>, len: usize) -> Poll<io::Result<usize>> {
        let mut buf = ReadBuf::new(&mut self.scratch[..len]);
        ready!(Pin::new(&mut self.io).poll_read(cx, &mut buf))?;
        Poll::Ready(Ok(buf.filled().len()))
    }

    fn send_attention(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.attention.is_empty() {
            return Poll::Ready(Ok(()));
        }
        while self.attention_written < self.attention.len() {
            let written = ready!(
                Pin::new(&mut self.io).poll_write(cx, &self.attention[self.attention_written..])
            )?;
            if written == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.attention_written += written;
        }
        ready!(Pin::new(&mut self.io).poll_flush(cx))?;
        self.attention.clear();
        Poll::Ready(Ok(()))
    }
}

impl futures_io::AsyncRead for Session {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.replayed < this.reply.len() {
            let n = buf.len().min(this.reply.len() - this.replayed);
            buf[..n].copy_from_slice(&this.reply[this.replayed..this.replayed + n]);
            this.replayed += n;
            return Poll::Ready(Ok(n));
        }
        {
            let mut state = lock(&this.interrupt);
            state.waker = Some(cx.waker().clone());
            if state.requested && state.in_flight && !state.sent {
                state.sent = true;
                this.attention = packet(ATTENTION, &[])?;
                this.attention_written = 0;
                this.awaiting_ack = true;
            }
        }
        ready!(this.send_attention(cx))?;
        while this.discard {
            let want = this.incoming.want().min(this.scratch.len());
            let read = ready!(this.read_scratch(cx, want))?;
            if read == 0 {
                return Poll::Ready(Ok(0));
            }
            let chunk = this.scratch[..read].to_vec();
            if this.incoming.feed(&chunk) == Some(true) {
                this.discard = false;
                this.awaiting_ack = false;
            }
        }
        // While an acknowledgement is due, reads stop at each message's end,
        // so nothing past the reply reaches tiberius before it's checked.
        let limit = if this.awaiting_ack {
            this.incoming.want().min(buf.len())
        } else {
            buf.len()
        };
        let mut read_buf = ReadBuf::new(&mut buf[..limit]);
        ready!(Pin::new(&mut this.io).poll_read(cx, &mut read_buf))?;
        let read = read_buf.filled().len();
        if let Some(acknowledged) = this.incoming.feed(&buf[..read])
            && this.awaiting_ack
        {
            if acknowledged {
                this.awaiting_ack = false;
            } else {
                this.discard = true;
            }
        }
        Poll::Ready(Ok(read))
    }
}

impl futures_io::AsyncWrite for Session {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if !this.prelogin_done {
            this.swallowed.extend_from_slice(buf);
            while this.swallowed.len() >= HEADER {
                let length = (u16::from_be_bytes([this.swallowed[2], this.swallowed[3]]) as usize)
                    .max(HEADER);
                if this.swallowed.len() < length {
                    break;
                }
                let status = this.swallowed[1];
                this.swallowed.drain(..length);
                if status & END_OF_MESSAGE != 0 {
                    this.prelogin_done = true;
                    this.swallowed = Vec::new();
                    break;
                }
            }
            return Poll::Ready(Ok(buf.len()));
        }
        Pin::new(&mut this.io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.prelogin_done {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.io).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

/// A TLS handshake that failed, which `Prefer` answers by connecting again
/// without TLS.
#[derive(Debug)]
struct HandshakeFailed(io::Error);

impl std::fmt::Display for HandshakeFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the TLS handshake failed: {}", self.0)
    }
}

impl std::error::Error for HandshakeFailed {}

/// How this attempt encrypts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Encrypt {
    Off,
    /// TLS if the server has it.
    Try,
    Required,
    /// TDS 8: TLS before anything else.
    Strict,
}

/// The PRELOGIN exchange, and TLS as agreed in it. Returns the stream and
/// the server's reply, for tiberius to read.
async fn negotiate(
    mut tcp: TcpStream,
    encrypt: Encrypt,
    tls: Option<(TlsConnector, ServerName<'static>)>,
) -> Result<(Transport, Vec<u8>)> {
    let handshake = |framed: Framed| async {
        let (connector, name) = tls.clone().context("TLS isn't set up")?;
        connector
            .connect(name, framed)
            .await
            .map_err(|error| anyhow::Error::new(HandshakeFailed(error)))
    };
    if encrypt == Encrypt::Strict {
        let mut stream = handshake(Framed::new(tcp, false)).await?;
        stream.write_all(&prelogin(ENCRYPT_REQ)?).await?;
        stream.flush().await?;
        let (reply, _) = read_message(&mut stream).await?;
        return Ok((Transport::Tls(Box::new(stream)), reply));
    }
    let asked = if encrypt == Encrypt::Off {
        ENCRYPT_NOT_SUP
    } else {
        ENCRYPT_ON
    };
    tcp.write_all(&prelogin(asked)?).await?;
    tcp.flush().await?;
    let (reply, payload) = read_message(&mut tcp)
        .await
        .context("the server closed the connection; is this SQL Server?")?;
    let offered = reply_encryption(&payload).unwrap_or(ENCRYPT_NOT_SUP);
    match (encrypt, offered) {
        // Either answer to a client without TLS means the server wants it.
        (Encrypt::Off, ENCRYPT_ON | ENCRYPT_REQ) => {
            bail!("the server requires encryption; choose an SSL mode other than Off")
        }
        (Encrypt::Off, _) | (Encrypt::Try, ENCRYPT_NOT_SUP) => Ok((Transport::Plain(tcp), reply)),
        (_, ENCRYPT_NOT_SUP) => bail!("the server doesn't support encryption"),
        _ => {
            let mut stream = handshake(Framed::new(tcp, true)).await?;
            stream.get_mut().0.handshake = false;
            Ok((Transport::Tls(Box::new(stream)), reply))
        }
    }
}

/// Where to connect: the host, and the port or the named instance to ask SQL
/// Browser about.
struct Address {
    host: String,
    port: u16,
    instance: Option<String>,
    browse: bool,
}

impl Address {
    fn of(params: &ConnectParams) -> Self {
        let (host, port) = params.first_host();
        let (host, instance) = match host.split_once('\\') {
            Some((host, instance)) => (local_host(host), Some(instance.to_string())),
            None => (local_host(&host), None),
        };
        let instance = instance.or_else(|| {
            params
                .options
                .get("instance")
                .map(|i| i.trim().to_string())
                .filter(|i| !i.is_empty())
        });
        // A named instance listens wherever SQL Browser says, unless a port
        // other than the default one is given. Through a tunnel, which
        // carries one port and no UDP, the given port is all there is.
        let browse =
            instance.is_some() && params.tls_host.is_empty() && matches!(port, None | Some(1433));
        Self {
            host,
            port: port.unwrap_or(1433),
            instance,
            browse,
        }
    }
}

async fn open_tcp(address: &Address) -> Result<TcpStream> {
    let tcp = match (&address.instance, address.browse) {
        (Some(instance), true) => {
            let mut config = Config::new();
            config.host(&address.host);
            config.instance_name(instance);
            TcpStream::connect_named(&config).await.with_context(|| {
                format!(
                    "couldn't find instance {instance} through SQL Browser (UDP 1434) on {}",
                    address.host
                )
            })?
        }
        _ => TcpStream::connect((address.host.as_str(), address.port)).await?,
    };
    tcp.set_nodelay(true)?;
    Ok(tcp)
}

type TdsClient = Client<Session>;

/// One attempt: TCP, PRELOGIN and TLS, then tiberius's login.
async fn attempt(
    params: &ConnectParams,
    address: &Address,
    encrypt: Encrypt,
    interrupt: &Shared,
) -> Result<TdsClient> {
    let tls = match encrypt {
        Encrypt::Off => None,
        _ => {
            let mut config = super::tls::client_config(params.ssl, &params.tls)?;
            if encrypt == Encrypt::Strict {
                config.alpn_protocols = vec![b"tds/8.0".to_vec()];
            }
            // Through a tunnel, the certificate is checked against the
            // server's own name.
            let name = if params.tls_host.is_empty() {
                address.host.clone()
            } else {
                params.tls_host.clone()
            };
            let name = match ServerName::try_from(name.clone()) {
                Ok(name) => name,
                Err(_) if params.ssl != SslMode::VerifyFull => ServerName::try_from("localhost")?,
                Err(_) => bail!("{name} isn't a host name a certificate can be checked against"),
            };
            Some((TlsConnector::from(Arc::new(config)), name))
        }
    };
    let tcp = open_tcp(address).await?;
    let (transport, reply) = negotiate(tcp, encrypt, tls).await?;
    let session = Session::new(transport, reply, interrupt.clone());

    let mut config = Config::new();
    // The login names the server it's for, which Azure SQL's gateway uses
    // to find the database.
    config.host(if params.tls_host.is_empty() {
        &address.host
    } else {
        &params.tls_host
    });
    config.port(address.port);
    if !params.database.is_empty() {
        config.database(&params.database);
    }
    config.authentication(AuthMethod::sql_server(&params.user, &params.password));
    config.application_name(
        params
            .options
            .get("application_name")
            .map_or("shokai", String::as_str),
    );
    // Asks an availability group listener for a readable secondary.
    config.readonly(params.read_only);
    config.encryption(EncryptionLevel::NotSupported);
    config.lossy_utf16_decoding(true);
    // Queries take as long as they take, and are cancelled by the user; the
    // whole login is bounded by `connect_timeout` around it.
    config.command_timeout(None);
    config.handshake_timeout(None);
    Ok(Client::connect(config, session).await?)
}

async fn login(params: &ConnectParams, interrupt: &Shared) -> Result<TdsClient> {
    let mut address = Address::of(params);
    let strict = params
        .options
        .get("encrypt")
        .is_some_and(|e| e.eq_ignore_ascii_case("strict"));
    let encrypt = match params.ssl {
        _ if strict => Encrypt::Strict,
        SslMode::Disable => Encrypt::Off,
        SslMode::Prefer => Encrypt::Try,
        _ => Encrypt::Required,
    };
    // Azure SQL may send the login on to another host; follow it a few times.
    for _ in 0..3 {
        let result = match attempt(params, &address, encrypt, interrupt).await {
            // Prefer means a plain connection when TLS can't be had, such as
            // when the server only offers ciphers rustls doesn't.
            Err(error)
                if encrypt == Encrypt::Try && error.chain().any(|e| e.is::<HandshakeFailed>()) =>
            {
                attempt(params, &address, Encrypt::Off, interrupt)
                    .await
                    .map_err(|_| error)
            }
            other => other,
        };
        match result {
            Err(error) => match error.downcast_ref::<tiberius::error::Error>() {
                Some(tiberius::error::Error::Routing { host, port }) => {
                    if !params.tls_host.is_empty() {
                        bail!(
                            "the server redirects to {host}:{port}, which an SSH tunnel can't follow"
                        );
                    }
                    address = Address {
                        host: host.clone(),
                        port: *port,
                        instance: None,
                        browse: false,
                    };
                }
                _ => return Err(tds_error(error)),
            },
            Ok(client) => return Ok(client),
        }
    }
    bail!("the server redirected the connection too many times")
}

/// A server error as the server put it, without tiberius's wrapping.
fn tds_error(error: anyhow::Error) -> anyhow::Error {
    match error.downcast_ref::<tiberius::error::Error>() {
        Some(tiberius::error::Error::Server(token)) => {
            let line = match token.line() {
                0 => String::new(),
                line => format!(" (line {line})"),
            };
            anyhow!("{}{line}", token.message())
        }
        _ => error,
    }
}

pub struct SqlServerConnection {
    runtime: Runtime,
    client: TdsClient,
    description: String,
    interrupt: Shared,
    read_only: bool,
}

impl SqlServerConnection {
    pub fn open(params: &ConnectParams) -> Result<Self> {
        let runtime = runtime()?;
        let interrupt = Shared::default();
        let timeout = params.connect_timeout();
        let mut client = runtime
            .block_on(async {
                match tokio::time::timeout(timeout, login(params, &interrupt)).await {
                    Ok(result) => result,
                    Err(_) => bail!("timed out after {} seconds", timeout.as_secs()),
                }
            })
            .context("could not connect")?;
        let database = runtime
            .block_on(async {
                let rows = client
                    .simple_query("SELECT DB_NAME()")
                    .await?
                    .into_first_result()
                    .await?;
                anyhow::Ok(
                    rows.first()
                        .and_then(|row| row.get::<&str, _>(0).map(String::from)),
                )
            })
            .map_err(tds_error)?
            .unwrap_or_else(|| params.database.clone());
        let address = Address::of(params);
        let mut host = if params.tls_host.is_empty() {
            address.host.clone()
        } else {
            params.tls_host.clone()
        };
        if let Some(instance) = &address.instance {
            host += &format!("\\{instance}");
        }
        Ok(Self {
            runtime,
            client,
            description: format!("{database} @ {host}"),
            interrupt,
            read_only: params.read_only,
        })
    }

    /// Rows of a metadata query, every value as text.
    fn query(&mut self, sql: &str, params: &[&str]) -> Result<Vec<Vec<Option<String>>>> {
        let client = &mut self.client;
        self.runtime
            .block_on(async {
                let params: Vec<&dyn ToSql> = params.iter().map(|p| p as &dyn ToSql).collect();
                let rows = client
                    .query(sql, &params)
                    .await?
                    .into_first_result()
                    .await?;
                anyhow::Ok(
                    rows.iter()
                        .map(|row| {
                            row.cells()
                                .map(|(column, data)| text(column.column_type(), data))
                                .collect()
                        })
                        .collect(),
                )
            })
            .map_err(tds_error)
    }

    /// Runs one batch, without `GO`, handing its results to the sink.
    fn run_batch(&mut self, batch: &str, sink: &mut dyn RowSink) -> Result<()> {
        // Reads can be stopped once the sink is full; a batch that writes is
        // read to its end so every statement in it runs.
        let can_stop = !tsql_writes(batch);
        // tiberius keeps the DONE tokens' counts from a batch to itself, so a
        // statement that changes rows is followed by a query for the count.
        let counted = matches!(
            first_word(batch).as_deref(),
            Some("INSERT" | "UPDATE" | "DELETE" | "MERGE")
        );
        let text = if counted {
            format!(
                "{}\nSELECT @@ROWCOUNT AS {}",
                batch.trim_end(),
                quote(ROWCOUNT)
            )
        } else {
            batch.to_string()
        };
        {
            let mut state = lock(&self.interrupt);
            state.in_flight = true;
            state.requested = false;
            state.sent = false;
            state.by_user = false;
        }
        let mut builder = RowBuilder::new(sink.cell_limit());
        let client = &mut self.client;
        let interrupt = &self.interrupt;
        let result = self.runtime.block_on(async {
            let mut stream = client.simple_query(text).await?;
            let mut wanted = true;
            let mut count = false;
            while let Some(item) = stream.try_next().await? {
                match item {
                    QueryItem::Metadata(meta) => {
                        let columns = meta.columns();
                        count = counted && columns.len() == 1 && columns[0].name() == ROWCOUNT;
                        if !count {
                            wanted = true;
                            sink.columns(columns.iter().map(|c| c.name().to_string()).collect());
                        }
                    }
                    QueryItem::Row(row) if count => {
                        if let Some(rows) = row.get::<i32, _>(0) {
                            sink.affected(rows.max(0) as u64);
                        }
                    }
                    QueryItem::Row(row) if wanted => {
                        for (column, data) in row.cells() {
                            push(&mut builder, column.column_type(), data);
                        }
                        if !sink.row(builder.finish()) {
                            wanted = false;
                            if can_stop {
                                lock(interrupt).requested = true;
                            }
                        }
                    }
                    QueryItem::Row(_) => {}
                }
            }
            anyhow::Ok(())
        });
        let cancelled = {
            let mut state = lock(&self.interrupt);
            state.in_flight = false;
            state.requested = false;
            state.by_user
        };
        result.map_err(tds_error)?;
        if cancelled {
            bail!("the query was cancelled");
        }
        Ok(())
    }

    /// A table's `CREATE TABLE`, from the catalog: columns, keys, foreign
    /// keys and checks, then its other indexes.
    fn create_table(&mut self, relation: &Relation) -> Result<String> {
        let name = qualified_name(DriverKind::SqlServer, relation);
        let columns = self.query(
            &format!(
                "SELECT c.name, {TYPE_NAME}, c.is_nullable, dc.definition,
                        CAST(ic.seed_value AS nvarchar(40)), CAST(ic.increment_value AS nvarchar(40)),
                        cc.definition, cc.is_persisted
                 FROM sys.columns c
                 JOIN sys.types t ON t.user_type_id = c.user_type_id
                 LEFT JOIN sys.default_constraints dc ON dc.object_id = c.default_object_id
                 LEFT JOIN sys.identity_columns ic
                        ON ic.object_id = c.object_id AND ic.column_id = c.column_id
                 LEFT JOIN sys.computed_columns cc
                        ON cc.object_id = c.object_id AND cc.column_id = c.column_id
                 WHERE c.object_id = OBJECT_ID(@P1)
                 ORDER BY c.column_id"
            ),
            &[&name],
        )?;
        if columns.is_empty() {
            bail!("no table named {name}");
        }
        let mut lines: Vec<String> = columns
            .iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten();
                let column = quote(&get(0).unwrap_or_default());
                if let Some(expression) = get(6) {
                    let persisted = if get(7).as_deref() == Some("1") {
                        " PERSISTED"
                    } else {
                        ""
                    };
                    return format!("    {column} AS {expression}{persisted}");
                }
                let mut line = format!("    {column} {}", get(1).unwrap_or_default());
                if let (Some(seed), Some(increment)) = (get(4), get(5)) {
                    line += &format!(" IDENTITY({seed}, {increment})");
                }
                line += if get(2).as_deref() == Some("1") {
                    " NULL"
                } else {
                    " NOT NULL"
                };
                if let Some(default) = get(3) {
                    line += &format!(" DEFAULT {default}");
                }
                line
            })
            .collect();

        let indexes = self.query(
            "SELECT i.name, i.is_primary_key, i.is_unique_constraint, i.is_unique, i.type_desc,
                    c.name, ic.is_descending_key, ic.is_included_column, i.filter_definition
             FROM sys.indexes i
             JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id
             JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id
             WHERE i.object_id = OBJECT_ID(@P1) AND i.type > 0 AND i.is_hypothetical = 0
             ORDER BY i.is_primary_key DESC, i.is_unique_constraint DESC, i.name,
                      ic.key_ordinal, ic.index_column_id",
            &[&name],
        )?;
        let mut grouped: Vec<TableIndex> = Vec::new();
        for row in &indexes {
            let get = |i: usize| row.get(i).cloned().flatten();
            let index = get(0).unwrap_or_default();
            let mut column = quote(&get(5).unwrap_or_default());
            if get(6).as_deref() == Some("1") {
                column += " DESC";
            }
            let included = get(7).as_deref() == Some("1");
            if grouped.last().is_none_or(|g| g.name != index) {
                let kind = if get(1).as_deref() == Some("1") {
                    "PRIMARY KEY"
                } else if get(2).as_deref() == Some("1") {
                    "UNIQUE"
                } else {
                    "INDEX"
                };
                grouped.push(TableIndex {
                    name: index,
                    kind,
                    unique: get(3).as_deref() == Some("1"),
                    type_desc: get(4).unwrap_or_default(),
                    columns: Vec::new(),
                    included: Vec::new(),
                    filter: get(8),
                });
            }
            let entry = grouped.last_mut().expect("just pushed");
            if included && !entry.type_desc.contains("COLUMNSTORE") {
                entry.included.push(column);
            } else {
                entry.columns.push(column);
            }
        }
        let mut statements = Vec::new();
        for index in &grouped {
            let (kind, type_desc) = (index.kind, &index.type_desc);
            let columns = index.columns.join(", ");
            if kind != "INDEX" {
                lines.push(format!(
                    "    CONSTRAINT {} {kind} {type_desc} ({columns})",
                    quote(&index.name)
                ));
                continue;
            }
            let unique = if index.unique { "UNIQUE " } else { "" };
            let mut statement = if type_desc == "CLUSTERED COLUMNSTORE" {
                format!("CREATE {type_desc} INDEX {} ON {name}", quote(&index.name))
            } else {
                format!(
                    "CREATE {unique}{type_desc} INDEX {} ON {name} ({columns})",
                    quote(&index.name)
                )
            };
            if !index.included.is_empty() {
                statement += &format!(" INCLUDE ({})", index.included.join(", "));
            }
            if let Some(filter) = &index.filter {
                statement += &format!(" WHERE {filter}");
            }
            statements.push(statement + ";");
        }

        for key in self.foreign_keys(&name)? {
            let target = qualified_name(DriverKind::SqlServer, &key.0.target());
            let columns: Vec<String> = key.0.columns.iter().map(|c| quote(c)).collect();
            let references: Vec<String> = key.0.ref_columns.iter().map(|c| quote(c)).collect();
            let mut line = format!(
                "    CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {target} ({})",
                quote(&key.0.name),
                columns.join(", "),
                references.join(", ")
            );
            for (event, action) in [("DELETE", &key.1), ("UPDATE", &key.2)] {
                if action != "NO_ACTION" {
                    line += &format!(" ON {event} {}", action.replace('_', " "));
                }
            }
            lines.push(line);
        }
        let checks = self.query(
            "SELECT name, definition FROM sys.check_constraints
             WHERE parent_object_id = OBJECT_ID(@P1) ORDER BY name",
            &[&name],
        )?;
        for row in &checks {
            let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            lines.push(format!(
                "    CONSTRAINT {} CHECK {}",
                quote(&get(0)),
                get(1)
            ));
        }
        let mut sql = format!("CREATE TABLE {name} (\n{}\n);", lines.join(",\n"));
        for statement in statements {
            sql += &format!("\n{statement}");
        }
        Ok(sql)
    }

    /// A table's foreign keys, each with its delete and update actions.
    fn foreign_keys(&mut self, table: &str) -> Result<Vec<(ForeignKey, String, String)>> {
        let rows = self.query(
            "SELECT fk.name, COL_NAME(fkc.parent_object_id, fkc.parent_column_id),
                    OBJECT_SCHEMA_NAME(fk.referenced_object_id), OBJECT_NAME(fk.referenced_object_id),
                    COL_NAME(fkc.referenced_object_id, fkc.referenced_column_id),
                    fk.delete_referential_action_desc, fk.update_referential_action_desc
             FROM sys.foreign_keys fk
             JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id
             WHERE fk.parent_object_id = OBJECT_ID(@P1)
             ORDER BY fk.name, fkc.constraint_column_id",
            &[table],
        )?;
        let mut keys: Vec<(ForeignKey, String, String)> = Vec::new();
        for row in &rows {
            let get = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            let name = get(0);
            match keys.last_mut() {
                Some((key, _, _)) if key.name == name => {
                    key.columns.push(get(1));
                    key.ref_columns.push(get(4));
                }
                _ => keys.push((
                    ForeignKey {
                        name,
                        columns: vec![get(1)],
                        ref_schema: Some(get(2)),
                        ref_table: get(3),
                        ref_columns: vec![get(4)],
                    },
                    get(5),
                    get(6),
                )),
            }
        }
        Ok(keys)
    }
}

/// An index or key constraint of a table, for its `CREATE TABLE`.
struct TableIndex {
    name: String,
    /// `PRIMARY KEY` and `UNIQUE` are constraints inside the table; `INDEX`
    /// is a statement after it.
    kind: &'static str,
    unique: bool,
    /// `CLUSTERED`, `NONCLUSTERED`, `NONCLUSTERED COLUMNSTORE` and so on.
    type_desc: String,
    columns: Vec<String>,
    included: Vec<String>,
    filter: Option<String>,
}

/// The column the count after a changing statement comes back in.
const ROWCOUNT: &str = "__shokai_rowcount";

/// A column's type as it's declared: `nvarchar(50)`, `decimal(10, 2)`.
const TYPE_NAME: &str = "CASE
    WHEN t.is_user_defined = 1 THEN t.name
    WHEN t.name IN ('varchar', 'char', 'varbinary', 'binary')
        THEN t.name + '(' + CASE WHEN c.max_length = -1 THEN 'max'
                                 ELSE CAST(c.max_length AS varchar(10)) END + ')'
    WHEN t.name IN ('nvarchar', 'nchar')
        THEN t.name + '(' + CASE WHEN c.max_length = -1 THEN 'max'
                                 ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')'
    WHEN t.name IN ('decimal', 'numeric')
        THEN t.name + '(' + CAST(c.precision AS varchar(10)) + ', ' + CAST(c.scale AS varchar(10)) + ')'
    WHEN t.name IN ('datetime2', 'time', 'datetimeoffset')
        THEN t.name + '(' + CAST(c.scale AS varchar(10)) + ')'
    ELSE t.name END";

impl Connection for SqlServerConnection {
    fn kind(&self) -> DriverKind {
        DriverKind::SqlServer
    }

    fn describe(&self) -> String {
        self.description.clone()
    }

    /// Cancels with an attention packet, sent by the connection's own thread
    /// when the canceller wakes it.
    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        Some(Arc::new(SqlServerCanceller(self.interrupt.clone())))
    }

    /// Tables, views, sequences, procedures, functions and triggers the user
    /// can see, `dbo` first.
    fn relations(&mut self) -> Result<Vec<Relation>> {
        let rows = self.query(
            "SELECT s.name, o.name, RTRIM(o.type)
             FROM sys.objects o
             JOIN sys.schemas s ON s.schema_id = o.schema_id
             WHERE o.type IN ('U', 'V', 'SO', 'P', 'PC', 'FN', 'IF', 'TF', 'FS', 'FT', 'TR')
               AND o.is_ms_shipped = 0
             ORDER BY CASE s.name WHEN 'dbo' THEN 0 ELSE 1 END, s.name, o.name",
            &[],
        )?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let mut row = row.into_iter();
                let mut next = || row.next().flatten().unwrap_or_default();
                Relation {
                    schema: Some(next()),
                    name: next(),
                    kind: match next().as_str() {
                        "V" => RelationKind::View,
                        "SO" => RelationKind::Sequence,
                        "P" | "PC" => RelationKind::Procedure,
                        "TR" => RelationKind::Trigger,
                        "U" => RelationKind::Table,
                        _ => RelationKind::Function,
                    },
                }
            })
            .collect())
    }

    /// Databases that are online and that this login can open.
    fn databases(&mut self) -> Result<Vec<String>> {
        Ok(self
            .query(
                "SELECT name FROM sys.databases
                 WHERE state = 0 AND HAS_DBACCESS(name) = 1 AND name NOT IN ('model', 'tempdb')
                 ORDER BY name",
                &[],
            )?
            .into_iter()
            .filter_map(|row| row.into_iter().next().flatten())
            .collect())
    }

    fn definition(&mut self, relation: &Relation) -> Result<String> {
        let name = qualified_name(DriverKind::SqlServer, relation);
        match relation.kind {
            RelationKind::Table | RelationKind::ForeignTable => self.create_table(relation),
            RelationKind::Sequence => {
                let rows = self.query(
                    "SELECT 'CREATE SEQUENCE ' + @P1 + ' AS ' + TYPE_NAME(user_type_id)
                            + ' START WITH ' + CAST(start_value AS nvarchar(40))
                            + ' INCREMENT BY ' + CAST(increment AS nvarchar(40))
                            + ' MINVALUE ' + CAST(minimum_value AS nvarchar(40))
                            + ' MAXVALUE ' + CAST(maximum_value AS nvarchar(40))
                            + CASE WHEN is_cycling = 1 THEN ' CYCLE' ELSE ' NO CYCLE' END + ';'
                     FROM sys.sequences WHERE object_id = OBJECT_ID(@P1)",
                    &[&name],
                )?;
                first_value(rows).with_context(|| format!("no sequence named {name}"))
            }
            _ => {
                let rows = self.query("SELECT OBJECT_DEFINITION(OBJECT_ID(@P1))", &[&name])?;
                first_value(rows).with_context(|| {
                    format!("{name}'s definition is encrypted, or this login can't see it")
                })
            }
        }
    }

    /// Splits at `GO` lines and runs each batch in turn, as sqlcmd and SSMS
    /// do. Every result set of a batch reaches the sink as it starts.
    fn stream(&mut self, sql: &str, sink: &mut dyn RowSink) -> Result<()> {
        if self.read_only && tsql_writes(sql) {
            bail!("this connection is read-only, and this would write");
        }
        for batch in batches(sql) {
            self.run_batch(&batch, sink)?;
        }
        Ok(())
    }

    fn structure(&mut self, relation: &Relation) -> Result<TableStructure> {
        let table = qualified_name(DriverKind::SqlServer, relation);
        let columns = self
            .query(
                &format!(
                    "SELECT c.name, {TYPE_NAME}, c.is_nullable,
                            COALESCE(dc.definition,
                                     'IDENTITY(' + CAST(ic.seed_value AS nvarchar(40)) + ', '
                                         + CAST(ic.increment_value AS nvarchar(40)) + ')',
                                     'AS ' + cc.definition),
                            CASE WHEN EXISTS (
                                SELECT 1 FROM sys.indexes i
                                JOIN sys.index_columns k
                                  ON k.object_id = i.object_id AND k.index_id = i.index_id
                                WHERE i.object_id = c.object_id AND i.is_primary_key = 1
                                  AND k.column_id = c.column_id) THEN 1 ELSE 0 END
                     FROM sys.columns c
                     JOIN sys.types t ON t.user_type_id = c.user_type_id
                     LEFT JOIN sys.default_constraints dc ON dc.object_id = c.default_object_id
                     LEFT JOIN sys.identity_columns ic
                            ON ic.object_id = c.object_id AND ic.column_id = c.column_id
                     LEFT JOIN sys.computed_columns cc
                            ON cc.object_id = c.object_id AND cc.column_id = c.column_id
                     WHERE c.object_id = OBJECT_ID(@P1)
                     ORDER BY c.column_id"
                ),
                &[&table],
            )?
            .into_iter()
            .map(|row| {
                let get = |i: usize| row.get(i).cloned().flatten();
                ColumnInfo {
                    name: get(0).unwrap_or_default(),
                    data_type: get(1).unwrap_or_default(),
                    nullable: get(2).as_deref() == Some("1"),
                    default: get(3),
                    primary_key: get(4).as_deref() == Some("1"),
                }
            })
            .collect();
        let rows = self.query(
            "SELECT i.name, i.is_unique, i.is_primary_key, c.name, ic.is_descending_key,
                    CASE WHEN i.has_filter = 1 OR i.is_disabled = 1 THEN 1 ELSE 0 END
             FROM sys.indexes i
             JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id
             JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id
             WHERE i.object_id = OBJECT_ID(@P1) AND i.type > 0 AND i.is_hypothetical = 0
               AND (ic.is_included_column = 0 OR i.type IN (5, 6))
             ORDER BY i.is_primary_key DESC, i.name, ic.key_ordinal, ic.index_column_id",
            &[&table],
        )?;
        let mut indexes: Vec<IndexInfo> = Vec::new();
        for row in &rows {
            let get = |i: usize| row.get(i).cloned().flatten();
            let name = get(0).unwrap_or_default();
            let mut column = get(3).unwrap_or_default();
            if get(4).as_deref() == Some("1") {
                column += " DESC";
            }
            match indexes.last_mut() {
                Some(index) if index.name == name => index.columns.push(column),
                _ => indexes.push(IndexInfo {
                    name,
                    columns: vec![column],
                    unique: get(1).as_deref() == Some("1"),
                    primary: get(2).as_deref() == Some("1"),
                    partial: get(5).as_deref() == Some("1"),
                }),
            }
        }
        let foreign_keys = self
            .foreign_keys(&table)?
            .into_iter()
            .map(|(key, _, _)| key)
            .collect();
        Ok(TableStructure {
            columns,
            indexes,
            foreign_keys,
        })
    }

    /// T-SQL has no `LIMIT` and no row comparisons, so pages are
    /// `OFFSET … FETCH`, and a seek past a key spells the comparison out.
    fn fetch_page(&mut self, relation: &Relation, page: &PageRequest) -> Result<QueryResult> {
        self.execute_with(
            &page_sql(relation, page),
            Limits {
                cell_bytes: page.cell_bytes,
                ..Limits::default()
            },
        )
    }

    fn apply_changes(&mut self, relation: &Relation, changes: &[RowChange]) -> Result<u64> {
        if self.read_only {
            bail!("this connection is read-only");
        }
        let types: HashMap<String, String> = self
            .structure(relation)?
            .columns
            .into_iter()
            .map(|c| (c.name, c.data_type))
            .collect();
        let table = qualified_name(DriverKind::SqlServer, relation);
        let mut statements = Vec::new();
        for change in changes {
            let mut statement = Statement::new(&types);
            // Matching every column: those that can be compared, counted
            // first, and one row of those that match, which must be
            // identical. `complete` says whether every column was compared.
            let mut counted = None;
            let (key, top) = match change {
                RowChange::Update { key, how, .. } | RowChange::Delete { key, how, .. }
                    if *how == Match::AllColumns =>
                {
                    let compared = comparable(&types, key);
                    let count = format!(
                        "SELECT COUNT_BIG(*) FROM {table} WHERE {};\n",
                        statement.filter(&compared)?
                    );
                    counted = Some((count, compared.len() == types.len()));
                    (compared, "TOP (1) ")
                }
                RowChange::Update { key, .. } | RowChange::Delete { key, .. } => (key.clone(), ""),
                RowChange::Insert { .. } => (Vec::new(), ""),
            };
            let key = &key;
            let sql = match change {
                RowChange::Update { values, .. } => {
                    let set = values
                        .iter()
                        .map(|(column, value)| {
                            Ok(format!(
                                "{} = {}",
                                quote(column),
                                statement.bind(column, value)?
                            ))
                        })
                        .collect::<Result<Vec<_>>>()?
                        .join(", ");
                    format!(
                        "UPDATE {top}{table} SET {set} WHERE {}",
                        statement.filter(key)?
                    )
                }
                RowChange::Insert { values } if values.is_empty() => {
                    format!("INSERT INTO {table} DEFAULT VALUES")
                }
                RowChange::Insert { values } => {
                    let names: Vec<String> = values.iter().map(|(c, _)| quote(c)).collect();
                    let values = values
                        .iter()
                        .map(|(column, value)| statement.bind(column, value))
                        .collect::<Result<Vec<_>>>()?;
                    format!(
                        "INSERT INTO {table} ({}) VALUES ({})",
                        names.join(", "),
                        values.join(", ")
                    )
                }
                RowChange::Delete { .. } => {
                    format!("DELETE {top}FROM {table} WHERE {}", statement.filter(key)?)
                }
            };
            let (count, complete) = match counted {
                Some((count, complete)) => (count, Some(complete)),
                None => (String::new(), None),
            };
            // The statement's own count: DONE tokens would add any
            // trigger's counts to it.
            statements.push((
                format!("{count}{sql};\nSELECT @@ROWCOUNT"),
                statement.params,
                change,
                complete,
            ));
        }

        let client = &mut self.client;
        self.runtime
            .block_on(async {
                client.begin_transaction().await?;
                let mut changed = 0;
                let applied: Result<()> = async {
                    for (sql, params, change, complete) in &statements {
                        let params: Vec<&dyn ToSql> =
                            params.iter().map(|p| p as &dyn ToSql).collect();
                        let results = client
                            .query(sql.as_str(), &params)
                            .await?
                            .into_results()
                            .await?;
                        if let Some(complete) = complete {
                            let matches = results
                                .first()
                                .and_then(|rows| rows.first())
                                .and_then(|row| row.get::<i64, _>(0))
                                .unwrap_or(0);
                            if matches > 1 && !complete {
                                bail!(
                                    "{matches} rows have the same values in the columns that can be \
                                     compared, so this one can't be told apart; choose key columns \
                                     for the table"
                                );
                            }
                        }
                        let count = results
                            .iter()
                            .rev()
                            .find_map(|rows| rows.first())
                            .and_then(|row| row.get::<i32, _>(0))
                            .unwrap_or(0)
                            .max(0) as u64;
                        check_one(change, count)?;
                        changed += count;
                    }
                    Ok(())
                }
                .await;
                match applied {
                    Ok(()) => {
                        client.commit_transaction().await?;
                        Ok(changed)
                    }
                    Err(error) => {
                        // An error may have ended the transaction already.
                        let _ = client.rollback_transaction().await;
                        Err(error)
                    }
                }
            })
            .map_err(tds_error)
    }

    /// The SQL classifier, after `GO` lines and comments are taken out, with
    /// T-SQL's variable statements counted as reads.
    fn writes(&mut self, text: &str) -> Result<bool> {
        Ok(tsql_writes(text))
    }

    fn comparable(&mut self, relation: &Relation, key: &[ColumnValue]) -> Result<Vec<ColumnValue>> {
        let types = self
            .structure(relation)?
            .columns
            .into_iter()
            .map(|c| (c.name, c.data_type))
            .collect();
        Ok(comparable(&types, key))
    }
}

/// The values whose text SQL Server turns back into the same value. A
/// float's shown digits aren't its stored bits; the large, binary, XML and
/// spatial types have no `=` or don't compare equal to their text.
fn comparable(types: &HashMap<String, String>, key: &[ColumnValue]) -> Vec<ColumnValue> {
    const UNCOMPARABLE: [&str; 13] = [
        "float",
        "real",
        "text",
        "ntext",
        "image",
        "xml",
        "geography",
        "geometry",
        "hierarchyid",
        "sql_variant",
        "binary",
        "varbinary",
        "timestamp",
    ];
    key.iter()
        .filter(|(column, _)| {
            types.get(column).is_some_and(|t| {
                let base = t.split('(').next().unwrap_or(t).trim().to_ascii_lowercase();
                !UNCOMPARABLE.contains(&base.as_str()) && base != "rowversion"
            })
        })
        .cloned()
        .collect()
}

/// The first column of the first row.
fn first_value(rows: Vec<Vec<Option<String>>>) -> Option<String> {
    rows.into_iter().next()?.into_iter().next().flatten()
}

/// Collects a statement's parameters. Every value is sent as text and
/// converted to its column's type by the server, so any type can be edited.
struct Statement<'a> {
    types: &'a HashMap<String, String>,
    params: Vec<Option<String>>,
}

impl<'a> Statement<'a> {
    fn new(types: &'a HashMap<String, String>) -> Self {
        Self {
            types,
            params: Vec::new(),
        }
    }

    /// Adds a value and returns its placeholder, such as `CAST(@P1 AS int)`.
    fn bind(&mut self, column: &str, value: &Option<String>) -> Result<String> {
        let Some(data_type) = self.types.get(column) else {
            bail!("no column named {column}");
        };
        self.params.push(value.clone());
        let param = format!("@P{}", self.params.len());
        // `datetime` reads `2024-01-02` by the session's date format; style
        // 121 reads it as year, month, day whatever that is.
        Ok(match data_type.as_str() {
            "datetime" | "smalldatetime" => format!("CONVERT({data_type}, {param}, 121)"),
            _ => format!("CAST({param} AS {data_type})"),
        })
    }

    /// `[a] = CAST(@P1 AS int) AND [b] IS NULL`.
    fn filter(&mut self, key: &[(String, Option<String>)]) -> Result<String> {
        if key.is_empty() {
            bail!("rows can only be changed in tables with a key");
        }
        Ok(key
            .iter()
            .map(|(column, value)| match value {
                Some(_) => Ok(format!("{} = {}", quote(column), self.bind(column, value)?)),
                None => Ok(format!("{} IS NULL", quote(column))),
            })
            .collect::<Result<Vec<_>>>()?
            .join(" AND "))
    }
}

/// A page of a table in T-SQL.
fn page_sql(relation: &Relation, page: &PageRequest) -> String {
    let kind = DriverKind::SqlServer;
    let mut sql = format!("SELECT * FROM {}", qualified_name(kind, relation));
    let descending = matches!(page.order_by, Some((_, SortDirection::Descending)));
    let mut order = Vec::new();
    if let Some((column, _)) = &page.order_by {
        let direction = if descending { "DESC" } else { "ASC" };
        order.push(format!("{} {direction}", quote(column)));
    }
    let sorted = page.order_by.as_ref().map(|(column, _)| column.as_str());
    order.extend(
        page.key
            .iter()
            .filter(|column| Some(column.as_str()) != sorted)
            .map(|column| quote(column)),
    );
    let mut conditions: Vec<String> =
        filter_conditions(kind, &page.filters, page.condition.as_deref())
            .into_iter()
            // T-SQL has no boolean literals.
            .map(|condition| {
                if condition == "FALSE" {
                    "1 = 0".into()
                } else {
                    condition
                }
            })
            .collect();
    let seek = page.after.as_ref().filter(|_| page.can_seek());
    if let Some(after) = seek {
        // `(a, b) > (x, y)` as `a > x OR (a = x AND b > y)`.
        let compare = if descending { "<" } else { ">" };
        let columns: Vec<String> = page.key.iter().map(|c| quote(c)).collect();
        let values: Vec<String> = after.iter().map(|v| kind.quote_literal(v)).collect();
        let alternatives: Vec<String> = (0..columns.len().min(values.len()))
            .map(|i| {
                let mut terms: Vec<String> = (0..i)
                    .map(|j| format!("{} = {}", columns[j], values[j]))
                    .collect();
                terms.push(format!("{} {compare} {}", columns[i], values[i]));
                match terms.len() {
                    1 => terms.remove(0),
                    _ => format!("({})", terms.join(" AND ")),
                }
            })
            .collect();
        conditions.push(format!("({})", alternatives.join(" OR ")));
    }
    if !conditions.is_empty() {
        sql += &format!(" WHERE {}", conditions.join(" AND "));
    }
    if order.is_empty() {
        sql += " ORDER BY (SELECT NULL)";
    } else {
        sql += &format!(" ORDER BY {}", order.join(", "));
    }
    let offset = if seek.is_some() { 0 } else { page.offset };
    sql += &format!(" OFFSET {offset} ROWS FETCH NEXT {} ROWS ONLY", page.limit);
    sql
}

/// The first keyword of a batch, past comments, in capitals.
fn first_word(sql: &str) -> Option<String> {
    let stripped = strip_comments(sql);
    let word: String = stripped
        .trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!word.is_empty()).then(|| word.to_ascii_uppercase())
}

/// Words that write, or may, wherever they appear in a T-SQL statement:
/// procedures can do anything, and `SELECT … INTO` makes a table.
const TSQL_WRITES: [&str; 12] = [
    "EXEC",
    "EXECUTE",
    "INTO",
    "DENY",
    "BULK",
    "BACKUP",
    "RESTORE",
    "DBCC",
    "KILL",
    "SHUTDOWN",
    "RECONFIGURE",
    "OPENROWSET",
];

/// Whether T-SQL holds a statement that isn't a plain read: the shared
/// classifier, with `DECLARE`, `SET` and `PRINT` read as they are, plus the
/// writing words only T-SQL has.
fn tsql_writes(sql: &str) -> bool {
    batches(sql).iter().any(|batch| {
        let batch = strip_comments(batch);
        split_statements(&batch).into_iter().any(|statement| {
            let words: Vec<String> = statement
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|w| !w.is_empty())
                .map(str::to_ascii_uppercase)
                .collect();
            if words.iter().any(|w| TSQL_WRITES.contains(&w.as_str())) {
                return true;
            }
            match words.first().map(String::as_str) {
                Some("DECLARE" | "SET" | "PRINT") => {
                    let rest = statement.trim_start()[words[0].len()..].to_string();
                    sql_writes(&format!("SELECT {rest}"))
                }
                _ => sql_writes(statement),
            }
        })
    })
}

/// Where a script stands at a point: inside a quote (and which closes it),
/// or inside nested block comments.
#[derive(Default)]
struct Scan {
    quote: Option<char>,
    comment: usize,
}

impl Scan {
    /// Goes through a line, returning the part outside comments.
    fn line(&mut self, line: &str) -> String {
        let mut kept = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if let Some(close) = self.quote {
                kept.push(c);
                if c == close {
                    self.quote = None;
                }
            } else if self.comment > 0 {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    self.comment -= 1;
                    if self.comment == 0 {
                        kept.push(' ');
                    }
                } else if c == '/' && chars.peek() == Some(&'*') {
                    chars.next();
                    self.comment += 1;
                }
            } else if c == '-' && chars.peek() == Some(&'-') {
                break;
            } else if c == '/' && chars.peek() == Some(&'*') {
                chars.next();
                self.comment = 1;
            } else {
                self.quote = match c {
                    '\'' => Some('\''),
                    '"' => Some('"'),
                    '[' => Some(']'),
                    _ => None,
                };
                kept.push(c);
            }
        }
        kept
    }
}

/// SQL without its comments, which would otherwise hide the first keyword or
/// count as words.
fn strip_comments(sql: &str) -> String {
    let mut scan = Scan::default();
    sql.lines()
        .map(|line| scan.line(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `GO`, or `GO 5`, alone on a line: how many times to run the batch above.
fn go_line(line: &str) -> Option<usize> {
    let line = line.split("--").next().unwrap_or_default();
    let mut words = line.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("go") {
        return None;
    }
    match (words.next(), words.next()) {
        (None, _) => Some(1),
        (Some(count), None) => count.parse::<usize>().ok().map(|n| n.min(10_000)),
        _ => None,
    }
}

/// A script's batches, split at `GO` lines outside quotes and comments, with
/// a batch repeated as `GO n` asks.
fn batches(sql: &str) -> Vec<String> {
    let mut batches = Vec::new();
    let mut current = String::new();
    let mut scan = Scan::default();
    let mut push = |current: &mut String, times: usize| {
        if !current.trim().is_empty() {
            for _ in 0..times {
                batches.push(current.trim_end().to_string());
            }
        }
        current.clear();
    };
    for line in sql.lines() {
        if scan.quote.is_none()
            && scan.comment == 0
            && let Some(times) = go_line(line)
        {
            push(&mut current, times);
            continue;
        }
        scan.line(line);
        current.push_str(line);
        current.push('\n');
    }
    push(&mut current, 1);
    batches
}

/// A value as display text, `None` for NULL.
fn text(column_type: ColumnType, data: &ColumnData<'_>) -> Option<String> {
    let mut builder = RowBuilder::new(usize::MAX);
    push(&mut builder, column_type, data);
    builder.finish().get(0).map(String::from)
}

fn push(builder: &mut RowBuilder, column_type: ColumnType, data: &ColumnData<'_>) {
    fn shown<T: ToString>(value: &Option<T>) -> Option<String> {
        value.as_ref().map(ToString::to_string)
    }
    let value = match data {
        ColumnData::String(value) => return builder.push(value.as_deref()),
        ColumnData::U8(value) => shown(value),
        ColumnData::I16(value) => shown(value),
        ColumnData::I32(value) => shown(value),
        ColumnData::I64(value) => shown(value),
        ColumnData::F32(value) => value.map(|v| float(v as f64, v.to_string())),
        // Money comes as a float of a whole number of ten-thousandths, which
        // four places show exactly.
        ColumnData::F64(value) if matches!(column_type, ColumnType::Money | ColumnType::Money4) => {
            value.map(|v| format!("{v:.4}"))
        }
        ColumnData::F64(value) => value.map(|v| float(v, v.to_string())),
        ColumnData::Bit(value) => value.map(|v| if v { "1" } else { "0" }.to_string()),
        ColumnData::Guid(value) => value.map(|v| v.to_string().to_uppercase()),
        ColumnData::Binary(value) => value.as_ref().map(|v| format!("BLOB ({} bytes)", v.len())),
        ColumnData::Numeric(value) => value.map(|n| match n.scale() {
            0 => n.value().to_string(),
            _ => format!("{n}"),
        }),
        ColumnData::Xml(value) => value.as_ref().map(|xml| xml.to_string()),
        ColumnData::DateTime(value) => value.map(|v| {
            // Days from 1900, and three-hundredths of a second, which SQL
            // Server shows rounded to milliseconds.
            let millis = (v.seconds_fragments() as u64 * 10 + 1) / 3;
            format!("{} {}", date(v.days() as i64 - 25_567), clock(millis, 3))
        }),
        ColumnData::SmallDateTime(value) => value.map(|v| {
            format!(
                "{} {}",
                date(v.days() as i64 - 25_567),
                clock(v.seconds_fragments() as u64 * 60, 0)
            )
        }),
        ColumnData::Date(value) => value.map(|v| date(v.days() as i64 - 719_162)),
        ColumnData::Time(value) => value.map(|v| clock(v.increments(), v.scale())),
        ColumnData::DateTime2(value) => value.map(|v| {
            format!(
                "{} {}",
                date(v.date().days() as i64 - 719_162),
                clock(v.time().increments(), v.time().scale())
            )
        }),
        ColumnData::DateTimeOffset(value) => value.map(|v| {
            // The date and time are UTC; shown in the value's own offset.
            let time = v.datetime2().time();
            let per_day = 86_400 * 10u64.pow(time.scale() as u32);
            let per_minute = 60 * 10i128.pow(time.scale() as u32);
            let local = (v.datetime2().date().days() as i128 - 719_162) * per_day as i128
                + time.increments() as i128
                + v.offset() as i128 * per_minute;
            let days = local.div_euclid(per_day as i128) as i64;
            let increments = local.rem_euclid(per_day as i128) as u64;
            let sign = if v.offset() < 0 { '-' } else { '+' };
            let offset = v.offset().unsigned_abs();
            format!(
                "{} {} {sign}{:02}:{:02}",
                date(days),
                clock(increments, time.scale()),
                offset / 60,
                offset % 60
            )
        }),
    };
    builder.push(value.as_deref());
}

/// A float, in exponent form when plain digits would run long.
fn float(value: f64, plain: String) -> String {
    let size = value.abs();
    if size != 0.0 && !(1e-5..1e16).contains(&size) {
        format!("{value:e}")
    } else {
        plain
    }
}

/// `YYYY-MM-DD` for days since 1970-01-01, by Howard Hinnant's
/// `civil_from_days`.
fn date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// `HH:MM:SS` and `scale` digits of fraction, for units of 10^-scale
/// seconds since midnight.
fn clock(units: u64, scale: u8) -> String {
    let per_second = 10u64.pow(scale as u32);
    let seconds = units / per_second;
    let mut text = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if scale > 0 {
        text += &format!(".{:0width$}", units % per_second, width = scale as usize);
    }
    text
}
