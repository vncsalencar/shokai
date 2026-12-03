//! Open connections, and the threads they run on.
//!
//! Each connection lives on a thread of its own and is handed work through a
//! channel. Database calls block, sometimes for minutes, and a blocked call on
//! gpui's background pool would hold one of its few threads the whole time;
//! a thread per connection blocks nobody else.
//!
//! A session uses three kinds of connection:
//! - its first connection, for metadata: the sidebar's tables, completion
//!   and the list of databases, so these never wait behind a slow page;
//! - a small pool for table tabs, opened as tabs need them, so one slow page
//!   holds up only the tabs that end up queued behind it;
//! - one of its own for each query tab and notebook, so a slow query or an
//!   open transaction in one never reaches the others.

use std::future::Future;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures_channel::oneshot;

use crate::connections::{Safety, Tag};
use crate::db::{self, Canceller, ConnectParams, Connection, DriverKind, Relation};

/// What a connection's threads connect with. A saved password is read from
/// the credential store once, by the first thread that needs it, and kept
/// for the rest, so a project with many tabs asks the store once.
pub struct Credentials {
    params: ConnectParams,
    /// The saved connection whose stored password goes in, when the
    /// parameters have none.
    password_id: Option<String>,
    resolved: Mutex<Option<ConnectParams>>,
}

impl Credentials {
    /// Parameters that are complete as they are.
    pub fn ready(params: ConnectParams) -> Arc<Self> {
        Arc::new(Self {
            params: params.clone(),
            password_id: None,
            resolved: Mutex::new(Some(params)),
        })
    }

    /// Parameters whose password, if empty, is the one stored for
    /// `password_id`, read when first needed.
    pub fn saved(params: ConnectParams, password_id: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            params,
            password_id,
            resolved: Mutex::new(None),
        })
    }

    /// The parameters, password included. Blocks on the credential store
    /// the first time; call it off the UI thread.
    fn resolve(&self) -> Result<ConnectParams> {
        let mut resolved = self.resolved.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(params) = &*resolved {
            return Ok(params.clone());
        }
        let mut params = self.params.clone();
        if let Some(id) = &self.password_id {
            crate::connections::fill_secrets(&mut params, id)?;
        }
        *resolved = Some(params.clone());
        Ok(params)
    }
}

/// Work for a connection's thread: the open connection, or why it couldn't
/// be opened.
type Work = Box<dyn FnOnce(Result<&mut dyn Connection, &str>) + Send>;

/// A handle to a connection's thread. Clones share the connection; the
/// thread, and the connection with it, ends when the last clone is dropped.
#[derive(Clone)]
pub struct SharedConnection {
    jobs: mpsc::Sender<Work>,
    /// Hands an already open connection to the thread.
    opened: mpsc::Sender<Box<dyn Connection>>,
    /// Set by the thread once the connection is open. A cancel goes through
    /// it from the UI thread while the connection's own thread is busy.
    canceller: Arc<Mutex<Option<Arc<dyn Canceller>>>>,
}

impl SharedConnection {
    /// Runs an open connection on a thread of its own.
    pub fn new(connection: Box<dyn Connection>) -> Self {
        let handle = Self::start(None);
        *handle.canceller.lock().unwrap_or_else(|p| p.into_inner()) = connection.canceller();
        let _ = handle.opened.send(connection);
        handle
    }

    /// A connection opened on its own thread when it is first used, so that
    /// opening it never holds up the UI. An open that fails is tried again by
    /// the next call.
    pub fn open(credentials: Arc<Credentials>) -> Self {
        Self::start(Some(credentials))
    }

    fn start(credentials: Option<Arc<Credentials>>) -> Self {
        let (jobs, inbox) = mpsc::channel::<Work>();
        let (opened, opened_inbox) = mpsc::channel::<Box<dyn Connection>>();
        let canceller = Arc::new(Mutex::new(None));
        let handle = Self {
            jobs,
            opened,
            canceller: canceller.clone(),
        };
        let name = match &credentials {
            Some(credentials) => format!("db-{}", credentials.params.kind.label().to_lowercase()),
            None => "db".to_string(),
        };
        let spawned = thread::Builder::new().name(name).spawn(move || {
            let mut connection: Option<Box<dyn Connection>> = None;
            let mut error = String::new();
            for job in inbox {
                if connection.is_none() {
                    connection = opened_inbox.try_recv().ok();
                }
                if connection.is_none()
                    && let Some(credentials) = &credentials
                {
                    match credentials
                        .resolve()
                        .and_then(|params| db::connect(&params))
                    {
                        Ok(opened) => {
                            *canceller.lock().unwrap_or_else(|p| p.into_inner()) =
                                opened.canceller();
                            connection = Some(opened);
                        }
                        Err(failure) => {
                            tracing::warn!(error = %failure, "couldn't open a connection");
                            error = format!("{failure:#}");
                        }
                    }
                }
                match &mut connection {
                    Some(connection) => job(Ok(connection.as_mut())),
                    None => job(Err(&error)),
                }
            }
        });
        if let Err(error) = spawned {
            tracing::error!(%error, "couldn't start a connection thread");
        }
        handle
    }

    fn send(&self, job: impl FnOnce(Result<&mut dyn Connection, &str>) + Send + 'static) {
        // The thread only ends once every handle is gone, so this can fail
        // only if it couldn't start, which the reply then reports.
        let _ = self.jobs.send(Box::new(job));
    }

    /// Runs `work` on the connection's thread, after whatever was queued
    /// before it, and resolves with its result. Awaiting it blocks no thread.
    pub fn run<R, F>(&self, work: F) -> impl Future<Output = Result<R>> + use<R, F>
    where
        R: Send + 'static,
        F: FnOnce(&mut dyn Connection) -> Result<R> + Send + 'static,
    {
        let (reply, result) = oneshot::channel();
        self.send(move |connection| {
            let outcome = match connection {
                Ok(connection) => work(connection),
                Err(error) => Err(anyhow!("couldn't connect: {error}")),
            };
            let _ = reply.send(outcome);
        });
        async move {
            result
                .await
                .unwrap_or_else(|_| Err(anyhow!("the connection's thread stopped")))
        }
    }

    pub fn can_cancel(&self) -> bool {
        self.canceller
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    /// Stops the statement running right now, if the engine allows it. Safe
    /// to call while the connection's thread is busy; that is the point.
    pub fn cancel(&self) -> Result<()> {
        let canceller = self
            .canceller
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        match canceller {
            Some(canceller) => canceller.cancel(),
            None => Ok(()),
        }
    }
}

/// The most connections a session's table tabs open between them. Pages
/// are short queries, so a few keep a slow one from holding up the rest
/// without taking many of a server's connections.
const POOL_SIZE: usize = 3;

/// How long a pooled connection past the first stays open unused.
const POOL_IDLE: Duration = Duration::from_secs(120);

/// A few connections shared by a session's table tabs. Each piece of work
/// goes to a connection with nothing to do, or opens one while there are
/// fewer than `POOL_SIZE`, or else queues on the least busy.
#[derive(Clone)]
pub struct Pool {
    credentials: Arc<Credentials>,
    members: Arc<Mutex<Vec<Member>>>,
}

struct Member {
    connection: SharedConnection,
    /// Work queued or running on it.
    load: Arc<Mutex<(usize, Instant)>>,
}

impl Pool {
    fn new(credentials: Arc<Credentials>) -> Self {
        Self {
            credentials,
            members: Arc::default(),
        }
    }

    /// Runs `work` on one of the pool's connections. The `Job` drops it if
    /// it hasn't started, or cancels its statement if it has.
    pub fn run<R, F>(&self, work: F) -> (impl Future<Output = Result<R>> + use<R, F>, Job)
    where
        R: Send + 'static,
        F: FnOnce(&mut dyn Connection) -> Result<R> + Send + 'static,
    {
        let (connection, load) = self.pick();
        let job = Job {
            state: Arc::new(Mutex::new(JobState::Queued)),
            connection: Some(connection.clone()),
        };
        let state = job.state.clone();
        let future = connection.run(move |connection| {
            let started = {
                let mut state = lock(&state);
                let queued = *state == JobState::Queued;
                if queued {
                    *state = JobState::Running;
                }
                queued
            };
            let outcome = if started {
                work(connection)
            } else {
                Err(anyhow!("cancelled"))
            };
            *lock(&state) = JobState::Done;
            let mut load = lock(&load);
            load.0 = load.0.saturating_sub(1);
            load.1 = Instant::now();
            outcome
        });
        (future, job)
    }

    /// The connection for the next piece of work, counted as busy with it.
    /// Connections idle for a while, past the first, are closed first.
    fn pick(&self) -> (SharedConnection, Arc<Mutex<(usize, Instant)>>) {
        let mut members = lock(&self.members);
        let mut first = true;
        members.retain(|member| {
            let keep = first || {
                let (busy, since) = *lock(&member.load);
                busy > 0 || since.elapsed() < POOL_IDLE
            };
            first = false;
            keep
        });
        let idle = members.iter().position(|m| lock(&m.load).0 == 0);
        let ix = match idle {
            Some(ix) => ix,
            None if members.len() < POOL_SIZE => {
                members.push(Member {
                    connection: SharedConnection::open(self.credentials.clone()),
                    load: Arc::new(Mutex::new((0, Instant::now()))),
                });
                members.len() - 1
            }
            None => (0..members.len())
                .min_by_key(|&ix| lock(&members[ix].load).0)
                .unwrap_or(0),
        };
        let member = &members[ix];
        lock(&member.load).0 += 1;
        (member.connection.clone(), member.load.clone())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum JobState {
    Queued,
    Running,
    #[default]
    Done,
    Abandoned,
}

/// A piece of work given to a `Pool`, which can be called off: a page load
/// that a newer one or a closed tab made pointless.
#[derive(Clone, Default)]
pub struct Job {
    state: Arc<Mutex<JobState>>,
    connection: Option<SharedConnection>,
}

impl Job {
    /// Drops the work if it hasn't started; cancels its statement if it is
    /// running. The state stays locked through the cancel, so the
    /// connection can't move on to the next piece of work meanwhile and
    /// have that cancelled instead.
    pub fn abandon(&self) {
        let mut state = lock(&self.state);
        match *state {
            JobState::Queued => *state = JobState::Abandoned,
            JobState::Running => {
                if let Some(connection) = &self.connection
                    && let Err(error) = connection.cancel()
                {
                    tracing::debug!(%error, "couldn't cancel an abandoned page");
                }
            }
            JobState::Done | JobState::Abandoned => {}
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(Clone)]
pub struct Session {
    /// A stable key for files kept per connection, such as its notebook: the
    /// saved connection's id, or a name built from the target.
    pub id: String,
    /// The saved connection's name, empty for a target from the command line.
    pub name: String,
    /// The saved connection's colour label.
    pub tag: Tag,
    /// Whether writes are confirmed or refused, its tag already applied.
    pub safety: Safety,
    pub kind: DriverKind,
    /// A short description of the server or file, such as `shop @ localhost`.
    pub description: String,
    /// The first connection, for metadata: the sidebar, completion and
    /// the list of databases.
    pub connection: SharedConnection,
    /// The connections table tabs load and edit rows on.
    pub tables: Pool,
    /// What the session connects with, for the connections that query tabs
    /// and notebooks open.
    credentials: Arc<Credentials>,
    /// The relations listed when the connection opened.
    pub relations: Vec<Relation>,
    /// Why they couldn't be listed, when they couldn't. The connection is
    /// still open; the user may be about to create a database.
    pub relations_error: Option<String>,
    /// Whether the relations above have been listed; a session that
    /// connects on first use lists them once it does.
    pub listed: bool,
}

impl Session {
    /// A session over a connection already open.
    pub fn new(
        id: Option<String>,
        name: String,
        tag: Tag,
        params: ConnectParams,
        connection: Box<dyn Connection>,
        relations: Result<Vec<Relation>>,
    ) -> Self {
        let (relations, relations_error) = match relations {
            Ok(relations) => (relations, None),
            Err(error) => (Vec::new(), Some(format!("{error:#}"))),
        };
        let id = id.unwrap_or_else(|| {
            let slug: String = connection
                .describe()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            format!(
                "{}-{}",
                connection.kind().label().to_lowercase(),
                slug.trim_matches('-')
            )
        });
        Self {
            id,
            name,
            tag,
            safety: Safety::Off,
            kind: connection.kind(),
            description: connection.describe(),
            connection: SharedConnection::new(connection),
            tables: Pool::new(Credentials::ready(params.clone())),
            credentials: Credentials::ready(params),
            relations,
            relations_error,
            listed: true,
        }
    }

    /// A session that connects when first used, as a project's connections
    /// do, so that a slow or unreachable server holds up nothing else. Its
    /// relations are listed by whoever opens it.
    pub fn deferred(
        id: String,
        name: String,
        tag: Tag,
        description: String,
        credentials: Arc<Credentials>,
    ) -> Self {
        Self {
            id,
            name,
            tag,
            safety: Safety::Off,
            kind: credentials.params.kind,
            description,
            connection: SharedConnection::open(credentials.clone()),
            tables: Pool::new(credentials.clone()),
            credentials,
            relations: Vec::new(),
            relations_error: None,
            listed: false,
        }
    }

    /// The session with the saved connection's safety setting.
    pub fn with_safety(mut self, safety: Safety) -> Self {
        self.safety = safety;
        self
    }

    /// The name to show: the saved name, or what was connected to.
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.description.clone()
        } else {
            self.name.clone()
        }
    }

    /// A new connection of the session's own, opened when first used: for a
    /// query tab or notebook, whose statements and transactions stay its own.
    pub fn open_connection(&self) -> SharedConnection {
        SharedConnection::open(self.credentials.clone())
    }

    /// The database connected to: the one named, or, as Postgres does, the
    /// user's own when none is.
    pub fn database(&self) -> String {
        let params = &self.credentials.params;
        if params.database.is_empty() {
            params.user.clone()
        } else {
            params.database.clone()
        }
    }

    /// Another database on the same server, with the same credentials, as
    /// a session of its own that connects when first used.
    pub fn for_database(&self, database: &str) -> Session {
        let with_database = |params: &ConnectParams| ConnectParams {
            database: database.to_string(),
            ..params.clone()
        };
        let resolved = self
            .credentials
            .resolved
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(with_database);
        let credentials = Arc::new(Credentials {
            params: with_database(&self.credentials.params),
            password_id: self.credentials.password_id.clone(),
            resolved: Mutex::new(resolved),
        });
        Session::deferred(
            format!("{}~{database}", self.id),
            format!("{} · {database}", self.label()),
            self.tag,
            database.to_string(),
            credentials,
        )
        .with_safety(self.safety)
    }
}
