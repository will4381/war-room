//! The public handle. All methods here only use channels and short locks, so they work on any executor.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::{
    sync::{Notify, broadcast, mpsc, oneshot, watch},
    time::Instant,
};
use war_core::{
    Command, DomainError, ErrorCode, Event, Id, Millis, SignedInvitation, State, WorkspaceExport,
    is_valid_id, is_valid_op_id,
};
use war_identity::PrivateIdentity;
use war_protocol::{
    ClientMessage, MAX_MESSAGE_BYTES, PresenceEntry, PresenceUpdate, Query, QueryResult, Welcome,
    encode,
};

use crate::{
    Endpoint, Error, TlsReport, new_id,
    session::{Answer, Request, Session, UPDATE_BUFFER},
    transport::Connector,
};

const REQUEST_BUFFER: usize = 64;
const EXPORT_ATTEMPTS: usize = 5;

/// What the connection keeps up to date.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Commands and queries only. For one-shot CLI commands.
    Once,
    /// The complete in-memory [`State`], presence and events. For the desktop app.
    #[default]
    Live,
    /// Events and presence without a state. `None` starts at the present. For `war watch`.
    Watch { since: Option<i64> },
}

/// How to sign in. After the first success, reconnections always authenticate.
#[derive(Debug, Clone, Default)]
pub enum Start {
    #[default]
    Authenticate,
    EnrollAgent {
        pass: Box<war_core::SignedAgentPass>,
        label: String,
    },
    CreateWorkspace {
        /// Becomes the founding member's ID.
        op_id: Id,
        workspace_name: String,
        member_name: String,
        device_label: String,
        restore: bool,
    },
    JoinWorkspace {
        /// Becomes the new member's ID.
        op_id: Id,
        invitation: Box<SignedInvitation>,
        /// The key inside an invitation link, or `None` for an invitation to `identity`.
        link_key: Option<Arc<PrivateIdentity>>,
        member_name: String,
        device_label: String,
    },
}

impl Start {
    pub(crate) fn op_id(&self) -> Option<&Id> {
        match self {
            Self::Authenticate => None,
            Self::EnrollAgent { pass, .. } => Some(&pass.grant.id),
            Self::CreateWorkspace { op_id, .. } | Self::JoinWorkspace { op_id, .. } => Some(op_id),
        }
    }
}

#[derive(Clone)]
pub struct ConnectOptions {
    pub endpoint: Endpoint,
    pub workspace_id: Id,
    /// From `IdentityStore::load`, or `PrivateIdentity::ephemeral` in tests.
    pub identity: Arc<PrivateIdentity>,
    pub mode: Mode,
    pub start: Start,
    /// Limit for [`Client::connect`], and for each command or query including reconnections.
    pub timeout: Duration,
    pub(crate) connector: Connector,
}

impl ConnectOptions {
    /// [`Mode::Live`], [`Start::Authenticate`] and a 30 second timeout. Change the fields as needed.
    pub fn new(
        endpoint: Endpoint,
        workspace_id: impl Into<Id>,
        identity: Arc<PrivateIdentity>,
    ) -> Self {
        Self {
            endpoint,
            workspace_id: workspace_id.into(),
            identity,
            mode: Mode::default(),
            start: Start::default(),
            timeout: Duration::from_secs(30),
            connector: Connector::shared().clone(),
        }
    }

    fn validate(&self) -> Result<(), Error> {
        let invalid = |why: &str| Err(DomainError::invalid(why).into());
        if !is_valid_id(&self.workspace_id) {
            return invalid("invalid workspace ID");
        }
        if self.start.op_id().is_some_and(|id| !is_valid_op_id(id)) {
            return invalid("invalid operation ID");
        }
        if let Start::EnrollAgent { pass, .. } = &self.start {
            if self.identity.kind() != war_core::ActorKind::Agent {
                return invalid("agent setup requires a separate agent key");
            }
            // Check the intended host before connecting. The Worker decides expiry on server time.
            war_identity::verify_agent_pass(
                pass,
                &self.workspace_id,
                self.endpoint.authority(),
                pass.grant.issued_at,
            )
            .map_err(DomainError::from)?;
        }
        Ok(())
    }
}

/// Where the connection stands. In-memory state stays readable in every status.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    /// Connecting, authenticating or loading. `error` is why the previous attempt ended.
    Connecting { error: Option<Error> },
    /// Authenticated. In [`Mode::Live`] the state is complete and consistent.
    Ready,
    /// Waiting to try again. [`Client::retry_now`] skips the wait.
    Offline { error: Error, retry_in: Duration },
    /// Final. `None` means that this side closed it.
    Closed { error: Option<Error> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Status(Status),
    /// One committed command. [`Client::state`] already includes it.
    Event(Arc<Event>),
    /// Incremental updates are not possible. In [`Mode::Live`] the state was replaced: read it again,
    /// and query an open task again for its comments. In [`Mode::Watch`] the events up to `seq` are
    /// no longer available.
    Reset {
        seq: i64,
    },
    /// `entry: None` means that the session left.
    Presence {
        session_id: Id,
        entry: Option<PresenceEntry>,
    },
}

/// A committed command.
#[derive(Debug, Clone, PartialEq)]
pub struct Ack {
    pub event: Arc<Event>,
    /// This operation ID had already been committed. `event` is the original.
    pub duplicate: bool,
}

/// A connection to one workspace that repairs itself. Cheap to clone; dropping the last clone closes it.
#[derive(Clone)]
pub struct Client {
    requests: mpsc::Sender<Request>,
    shared: Arc<Shared>,
    timeout: Duration,
}

/// Written only by the session task, read by every [`Client`].
pub(crate) struct Shared {
    state: Mutex<Arc<State>>,
    pub(crate) presence: Mutex<BTreeMap<Id, PresenceEntry>>,
    pub(crate) welcome: Mutex<Option<Arc<Welcome>>>,
    pub(crate) tls: Mutex<Option<TlsReport>>,
    /// Server clock minus local clock, in milliseconds.
    pub(crate) clock_offset: AtomicI64,
    pub(crate) retry: Notify,
    status: watch::Receiver<Status>,
    updates: broadcast::WeakSender<Update>,
    /// Subscribed before the session starts, so the first [`Client::updates`] call misses nothing.
    first_updates: Mutex<Option<broadcast::Receiver<Update>>>,
}

impl Client {
    /// Starts connecting and returns at once. Transient failures are retried until [`Client::close`].
    ///
    /// # Panics
    /// Outside a Tokio runtime context. Elsewhere, hold `handle.enter()` around this call.
    pub fn open(options: ConnectOptions) -> Result<Self, Error> {
        Self::start(options, false)
    }

    /// Connects and waits for [`Status::Ready`]. Fails on the first failure or after
    /// [`ConnectOptions::timeout`]; reconnects by itself only after it was ready once.
    ///
    /// If a create or join request was sent but not confirmed, it is retried until the timeout and then
    /// reported as [`Error::OutcomeUnknown`].
    pub async fn connect(options: ConnectOptions) -> Result<Self, Error> {
        let client = Self::start(options, true)?;
        let mut status = client.status();
        let settled = status
            .wait_for(|s| matches!(s, Status::Ready | Status::Closed { .. }))
            .await
            .map(|s| s.clone());
        match settled {
            Ok(Status::Ready) => Ok(client),
            Ok(Status::Closed { error: Some(error) }) => Err(error),
            _ => Err(Error::Closed),
        }
    }

    fn start(options: ConnectOptions, fail_fast: bool) -> Result<Self, Error> {
        options.validate()?;
        let (requests, request_rx) = mpsc::channel(REQUEST_BUFFER);
        let (status_tx, status) = watch::channel(Status::Connecting { error: None });
        let (updates, first_updates) = broadcast::channel(UPDATE_BUFFER);
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            presence: Mutex::default(),
            welcome: Mutex::default(),
            tls: Mutex::default(),
            clock_offset: AtomicI64::new(0),
            retry: Notify::new(),
            status,
            updates: updates.downgrade(),
            first_updates: Mutex::new(Some(first_updates)),
        });
        let timeout = options.timeout;
        let session = Session::new(
            options,
            fail_fast,
            shared.clone(),
            request_rx,
            status_tx,
            updates,
        );
        tokio::spawn(session.run());
        Ok(Self {
            requests,
            shared,
            timeout,
        })
    }

    /// Commits a command and returns its event. It survives reconnections and is applied exactly once.
    ///
    /// In [`Mode::Live`], [`Client::state`] includes the event when this returns.
    pub async fn command(&self, command: Command) -> Result<Ack, Error> {
        self.command_with_id(new_id(), command).await
    }

    /// Like [`Client::command`], with a known operation ID. Use it to retry after
    /// [`Error::OutcomeUnknown`], and when the ID of a created record is needed in advance.
    pub async fn command_with_id(
        &self,
        op_id: impl Into<Id>,
        command: Command,
    ) -> Result<Ack, Error> {
        let op_id = op_id.into();
        if !is_valid_op_id(&op_id) {
            return Err(DomainError::invalid("invalid operation ID").into());
        }
        let message = ClientMessage::Command {
            op_id: op_id.clone(),
            command,
        };
        match self.request(op_id, message, true).await? {
            Answer::Ack(ack) => Ok(ack),
            Answer::Reply(_) => Err(Error::Protocol("a command was answered as a query".into())),
        }
    }

    /// In [`Mode::Live`], a [`Query::Task`] result is also merged into the state. That is how the
    /// comments of a task get there, because snapshots do not contain them.
    pub async fn query(&self, query: Query) -> Result<QueryResult, Error> {
        let request_id = new_id();
        let message = ClientMessage::Query {
            request_id: request_id.clone(),
            query,
        };
        self.reply(request_id, message).await
    }

    pub(crate) async fn reply(
        &self,
        request_id: Id,
        message: ClientMessage,
    ) -> Result<QueryResult, Error> {
        match self.request(request_id, message, false).await? {
            Answer::Reply(result) => Ok(*result),
            Answer::Ack(_) => Err(Error::Protocol("a query was answered as a command".into())),
        }
    }

    async fn request(
        &self,
        id: Id,
        message: ClientMessage,
        command: bool,
    ) -> Result<Answer, Error> {
        let text = encode(&message)?;
        if text.len() > MAX_MESSAGE_BYTES {
            return Err(DomainError::new(ErrorCode::LimitExceeded, "message too large").into());
        }
        let deadline = Instant::now() + self.timeout;
        let (reply, answer) = oneshot::channel();
        let request = Request::Send {
            id,
            text,
            command,
            deadline,
            reply,
        };
        self.requests
            .send(request)
            .await
            .map_err(|_| self.closed())?;
        answer.await.map_err(|_| self.closed())?
    }

    /// Announces what this session is doing. Repeated automatically after a reconnection.
    pub async fn set_presence(&self, presence: PresenceUpdate) -> Result<(), Error> {
        self.requests
            .send(Request::Presence(presence))
            .await
            .map_err(|_| self.closed())
    }

    /// The workspace at one sequence number. Empty unless the mode is [`Mode::Live`].
    ///
    /// Do not keep the result for long: while it is held, each event copies the state.
    pub fn state(&self) -> Arc<State> {
        lock(&self.shared.state).clone()
    }

    /// Other connected sessions, as last reported.
    pub fn presence(&self) -> Vec<PresenceEntry> {
        lock(&self.shared.presence).values().cloned().collect()
    }

    /// The latest authentication result: own member, identity, session and workspace. Always present
    /// after [`Client::connect`].
    pub fn welcome(&self) -> Option<Arc<Welcome>> {
        lock(&self.shared.welcome).clone()
    }

    /// Verified TLS parameters of the latest connection. `None` before it, and on plaintext loopback.
    pub fn tls(&self) -> Option<TlsReport> {
        lock(&self.shared.tls).clone()
    }

    /// Estimated server time. Use it for `Task::status_at`, `active_claim` and other expiry checks.
    pub fn server_now(&self) -> Millis {
        local_now() + self.shared.clock_offset.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.shared.status.clone()
    }

    /// Everything that changes, in order. The first call also returns what happened since the start.
    ///
    /// In [`Mode::Live`] a subscriber that falls far behind gets one [`Update::Reset`]. In
    /// [`Mode::Watch`] no event is ever skipped: a slow subscriber slows down the connection instead,
    /// so read every subscription continuously.
    pub fn updates(&self) -> Updates {
        let first = lock(&self.shared.first_updates).take();
        let rx = first.unwrap_or_else(|| match self.shared.updates.upgrade() {
            Some(sender) => sender.subscribe(),
            None => broadcast::channel(1).1, // The session ended, so this is already closed.
        });
        Updates {
            rx,
            shared: self.shared.clone(),
        }
    }

    /// Skips the current reconnection delay, for example after the network came back.
    pub fn retry_now(&self) {
        self.shared.retry.notify_waiters();
    }

    /// Closes the connection and waits until that is done. Unfinished requests fail.
    pub async fn close(&self) {
        if self.requests.send(Request::Close).await.is_ok() {
            self.status()
                .wait_for(|s| matches!(s, Status::Closed { .. }))
                .await
                .ok();
        }
    }

    /// Reads a complete, consistent backup. Requires a human administrator.
    pub async fn export(&self) -> Result<WorkspaceExport, Error> {
        for _ in 0..EXPORT_ATTEMPTS {
            if let Some(export) = self.try_export().await? {
                return Ok(export);
            }
        }
        Err(
            DomainError::conflict("the workspace kept changing during the export; try again")
                .into(),
        )
    }

    /// `None` if the workspace changed between two pages.
    async fn try_export(&self) -> Result<Option<WorkspaceExport>, Error> {
        let mut export = WorkspaceExport {
            format: WorkspaceExport::FORMAT,
            files: BTreeMap::new(),
            exported_at: self.server_now(),
            seq: 0,
            changes: vec![],
            bodies: vec![],
            activity: vec![],
        };
        let mut cursor = None;
        loop {
            let first = cursor.is_none();
            let QueryResult::Export(page) = self
                .query(Query::Export {
                    cursor,
                    files: true,
                })
                .await?
            else {
                return Err(Error::Protocol("unexpected answer to an export".into()));
            };
            if first {
                export.seq = page.seq;
            } else if export.seq != page.seq {
                return Ok(None);
            }
            export.changes.extend(page.changes);
            export.bodies.extend(page.bodies);
            export.activity.extend(page.activity);
            match page.next {
                Some(next) => cursor = Some(next),
                None => {
                    self.export_files(&mut export).await?;
                    return Ok(Some(export));
                }
            }
        }
    }

    /// Replays a backup into this workspace, which must have been created with `restore: true`.
    /// See "Recovery" in `docs/contract.md`.
    pub async fn restore(&self, export: WorkspaceExport) -> Result<(), Error> {
        crate::files::Restore::prepare(export)?
            .apply(self, &new_id())
            .await
            .map(drop)
    }

    fn closed(&self) -> Error {
        match &*self.shared.status.borrow() {
            Status::Closed { error: Some(error) } => error.clone(),
            _ => Error::Closed,
        }
    }
}

/// A subscription from [`Client::updates`].
pub struct Updates {
    rx: broadcast::Receiver<Update>,
    shared: Arc<Shared>,
}

impl Updates {
    /// `None` after the connection was closed for good.
    pub async fn next(&mut self) -> Option<Update> {
        match self.rx.recv().await {
            Ok(update) => Some(update),
            Err(broadcast::error::RecvError::Closed) => None,
            Err(broadcast::error::RecvError::Lagged(_)) => {
                self.rx = self.rx.resubscribe();
                Some(Update::Reset {
                    seq: lock(&self.shared.state).seq,
                })
            }
        }
    }
}

impl Shared {
    /// Readers never wait for a copy: it is made outside the lock, and only if a reader holds the state.
    pub(crate) fn change_state<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut guard = lock(&self.state);
        if let Some(state) = Arc::get_mut(&mut guard) {
            return change(state);
        }
        let held = guard.clone();
        drop(guard);
        let mut state = State::clone(&held);
        let result = change(&mut state);
        *lock(&self.state) = Arc::new(state);
        result
    }

    pub(crate) fn replace_state(&self, state: State) {
        *lock(&self.state) = Arc::new(state);
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn local_now() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Millis)
}
