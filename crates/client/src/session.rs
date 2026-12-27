//! The task that owns the socket: connects, authenticates, keeps state in sequence order, matches
//! answers to requests and reconnects. It is the only writer of [`Shared`].

use std::{
    future::pending,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use tokio_tungstenite::tungstenite::{Message, protocol::CloseFrame};
use war_core::{ActivityKind, AuthPurpose, DomainError, ErrorCode, Event, Id, SnapshotPage, State};
use war_protocol::{
    ClientMessage, MAX_MESSAGE_BYTES, MAX_RESYNC_EVENTS, PING, PONG, PROTOCOL_VERSION,
    PresenceUpdate, QueryResult, ServerMessage, Sync, Welcome, close, decode, encode,
    workspace_path,
};

use crate::{
    Ack, ConnectOptions, Error, Mode, Start, Status, TlsReport, Update,
    client::{Shared, local_now, lock},
    transport::Socket,
};

/// Challenge, signature and welcome. Shorter than the lifetime of a challenge, so a rejected signature
/// is never just a late one.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for the next page or event while catching up.
const SYNC_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// Silence before a `ping`. The runtime answers without waking the Durable Object.
const IDLE_PING: Duration = Duration::from_secs(25);
/// The same while an answer is overdue, to find a dead connection sooner.
const BUSY_PING: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 5_000 });
const PONG_TIMEOUT: Duration = Duration::from_millis(if cfg!(test) { 2_000 } else { 10_000 });
const BACKOFF_MIN: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// A connection that lasted this long resets the backoff.
const STABLE_AFTER: Duration = Duration::from_secs(30);

const MAX_PENDING: usize = 128;
/// One `events` frame must always fit on top of the backlog limit.
pub(crate) const UPDATE_BUFFER: usize = 1024;
const WATCH_BACKLOG: usize = 64;
const BACKLOG_CHECK: Duration = Duration::from_millis(20);

pub(crate) enum Request {
    Send {
        id: Id,
        text: String,
        command: bool,
        deadline: Instant,
        reply: oneshot::Sender<Result<Answer, Error>>,
    },
    Presence(PresenceUpdate),
    Close,
}

pub(crate) enum Answer {
    Ack(Ack),
    Reply(Box<QueryResult>),
}

struct Pending {
    id: Id,
    text: String,
    command: bool,
    /// Incomplete query results belong only to the current connection.
    ops: Option<Box<war_core::ops::Board>>,
    /// Written to a socket at least once, so the server may have committed it.
    sent: bool,
    deadline: Instant,
    reply: oneshot::Sender<Result<Answer, Error>>,
}

impl Pending {
    fn fail(self, error: Error) {
        let error = match self.command && self.sent {
            true => Error::OutcomeUnknown { op_id: self.id },
            false => error,
        };
        self.reply.send(Err(error)).ok();
    }
}

pub(crate) struct Session {
    options: ConnectOptions,
    /// Set until the first success if the caller waits for it: give up at this time, or on the first
    /// failure that leaves no outcome open.
    startup: Option<Instant>,
    shared: Arc<Shared>,
    requests: mpsc::Receiver<Request>,
    status: watch::Sender<Status>,
    updates: broadcast::Sender<Update>,

    start: Start,
    /// A create or join message was written, so the server may have committed it.
    start_sent: bool,
    ready_since: Option<Instant>,

    /// In the order of the calls, which is also the order of repetition after a reconnection.
    pending: Vec<Pending>,
    presence: PresenceUpdate,

    /// Last applied sequence. `None` before the first snapshot or welcome.
    seq: Option<i64>,
    /// Highest sequence known to exist. Behind it, this session is catching up.
    target: i64,
    /// A snapshot that is needed but not complete yet, also across reconnections. Readers keep the
    /// previous state until it is.
    loading: Option<State>,
    /// Events that arrived during `loading`.
    deferred: Vec<Arc<Event>>,
    sync_deadline: Option<Instant>,
}

struct Connected {
    socket: Socket,
    tls: Option<TlsReport>,
    welcome: Box<Welcome>,
}

impl Session {
    pub(crate) fn new(
        mut options: ConnectOptions,
        fail_fast: bool,
        shared: Arc<Shared>,
        requests: mpsc::Receiver<Request>,
        status: watch::Sender<Status>,
        updates: broadcast::Sender<Update>,
    ) -> Self {
        let seq = match options.mode {
            Mode::Watch { since } => since,
            Mode::Once | Mode::Live => None,
        };
        Self {
            start: std::mem::take(&mut options.start),
            startup: fail_fast.then(|| Instant::now() + options.timeout),
            options,
            shared,
            requests,
            status,
            updates,
            start_sent: false,
            ready_since: None,
            pending: vec![],
            presence: PresenceUpdate::default(),
            seq,
            target: 0,
            loading: None,
            deferred: vec![],
            sync_deadline: None,
        }
    }

    pub(crate) async fn run(mut self) {
        let mut attempt = 0;
        let mut last_error = None;
        let end = loop {
            self.set_status(Status::Connecting {
                error: last_error.take(),
            });
            let error = match self.attempt().await {
                Ok(()) => break None,
                Err(error) => error,
            };
            if self
                .ready_since
                .take()
                .is_some_and(|at| at.elapsed() >= STABLE_AFTER)
            {
                attempt = 0;
            }
            let give_up = self
                .startup
                .is_some_and(|at| !self.start_sent || Instant::now() >= at);
            if error.is_final() || give_up {
                break Some(error);
            }
            let retry_in = backoff(attempt);
            attempt += 1;
            self.set_status(Status::Offline {
                error: error.clone(),
                retry_in,
            });
            last_error = Some(error);
            let shared = self.shared.clone();
            tokio::select! {
                () = sleep(retry_in) => {}
                () = shared.retry.notified() => {}
                () = self.offline() => break None,
            }
        };
        self.finish(end);
    }

    fn finish(mut self, end: Option<Error>) {
        let end = match (end, self.start.op_id()) {
            // Only transient failures leave the outcome open. A rejection is an answer.
            (Some(error), Some(op_id)) if self.start_sent && !error.is_final() => {
                Some(Error::OutcomeUnknown {
                    op_id: op_id.clone(),
                })
            }
            (end, _) => end,
        };
        self.requests.close();
        while let Ok(request) = self.requests.try_recv() {
            self.enqueue(request, false);
        }
        let error = end.clone().unwrap_or(Error::Closed);
        for pending in std::mem::take(&mut self.pending) {
            pending.fail(error.clone());
        }
        lock(&self.shared.presence).clear();
        self.set_status(Status::Closed { error: end });
    }

    /// One connection, from TCP to its end. `Ok` means that this side closed it.
    async fn attempt(&mut self) -> Result<(), Error> {
        let connected = loop {
            let options = self.options.clone();
            let start = self.start.clone();
            let sync = match (self.options.mode, self.resume_from()) {
                (Mode::Once, _) | (Mode::Watch { .. }, None) => Sync::None,
                (Mode::Live, None) => Sync::Snapshot,
                (_, Some(seq)) => Sync::Since(seq),
            };
            let startup = self.startup;
            let mut sent = false;
            let result = tokio::select! {
                result = before(startup, establish(&options, start, sync, &mut sent)) => result,
                () = self.offline() => return Ok(()),
            };
            let repeated = self.start_sent;
            self.start_sent |= sent;
            match result {
                // The first create or join did commit; only its answer was lost.
                Err(Error::Server(e))
                    if repeated
                        && matches!(
                            e.code,
                            ErrorCode::WorkspaceExists | ErrorCode::AlreadyMember
                        ) =>
                {
                    self.start = Start::Authenticate;
                    self.start_sent = false;
                }
                result => break result?,
            }
        };
        let Connected {
            mut socket,
            tls,
            welcome,
        } = connected;
        *lock(&self.shared.tls) = tls;
        self.start = Start::Authenticate;
        self.start_sent = false;
        let result = self.serve(&mut socket, *welcome).await;
        if let Err(Error::Protocol(why)) = &result {
            let frame = CloseFrame {
                code: close::BAD_MESSAGE.into(),
                reason: snip(why).into(),
            };
            timeout(CLOSE_TIMEOUT, socket.close(Some(frame))).await.ok();
        }
        result
    }

    /// Accepts requests and expires old ones while there is no connection. Returns on close.
    async fn offline(&mut self) {
        loop {
            let deadline = self.next_deadline();
            tokio::select! {
                request = self.requests.recv() => match request {
                    None | Some(Request::Close) => return,
                    Some(request) => drop(self.enqueue(request, false)),
                },
                () = expired(deadline) => self.expire(),
            }
        }
    }

    async fn serve(&mut self, socket: &mut Socket, welcome: Welcome) -> Result<(), Error> {
        if let Some(sync) = self.welcomed(welcome) {
            send(socket, &ClientMessage::Resync { sync }).await?;
        }
        if self.presence != PresenceUpdate::default() {
            send(socket, &ClientMessage::Presence(self.presence.clone())).await?;
        }
        self.pending.retain(|p| !p.reply.is_closed());
        for pending in &mut self.pending {
            pending.ops = None;
            pending.sent = true;
            write(socket, pending.text.clone()).await?;
        }

        // Last frame received, or last request written.
        let mut last_active = Instant::now();
        let mut pinged: Option<Instant> = None;
        loop {
            self.check_ready();
            // Reading pauses while a `watch` subscriber is behind, so that nothing is dropped.
            let backlogged = matches!(self.options.mode, Mode::Watch { .. })
                && self.updates.len() > WATCH_BACKLOG;
            let ping_after = if self.pending.is_empty() {
                IDLE_PING
            } else {
                BUSY_PING
            };
            let ping_due = pinged.map_or(last_active + ping_after, |at| at + PONG_TIMEOUT);
            let give_up = self.sync_deadline.into_iter().chain(self.startup).min();
            let wake = give_up
                .into_iter()
                .chain(self.next_deadline())
                .chain([ping_due])
                .min();
            tokio::select! {
                frame = socket.next(), if !backlogged => {
                    last_active = Instant::now();
                    pinged = None;
                    if let Some(message) = read(frame)?
                        && let Some(sync) = self.received(message)?
                    {
                        send(socket, &ClientMessage::Resync { sync }).await?;
                    }
                }
                () = sleep(BACKLOG_CHECK), if backlogged => {
                    last_active = Instant::now();
                    self.sync_deadline = self.sync_deadline.map(|_| last_active + SYNC_TIMEOUT);
                }
                request = self.requests.recv() => match request {
                    None | Some(Request::Close) => {
                        timeout(CLOSE_TIMEOUT, async {
                            socket.close(None).await.ok();
                            while let Some(Ok(_)) = socket.next().await {}
                        }).await.ok();
                        return Ok(());
                    }
                    Some(request) => if let Some(text) = self.enqueue(request, true) {
                        write(socket, text).await?;
                        last_active = Instant::now();
                    }
                },
                () = expired(wake) => {
                    let now = Instant::now();
                    self.expire();
                    if give_up.is_some_and(|at| at <= now) {
                        return Err(Error::Unreachable("the workspace did not load in time".into()));
                    }
                    if ping_due <= now {
                        if pinged.is_some() {
                            return Err(Error::Unreachable("the connection stopped responding".into()));
                        }
                        write(socket, PING.into()).await?;
                        pinged = Some(now);
                    }
                }
            }
        }
    }

    /// Returns what to ask the server for, if its answer to the authentication is not enough.
    fn welcomed(&mut self, welcome: Welcome) -> Option<Sync> {
        let seq = welcome.seq;
        self.shared
            .clock_offset
            .store(welcome.server_time - local_now(), Ordering::Relaxed);
        *lock(&self.shared.presence) = welcome
            .presence
            .iter()
            .map(|p| (p.session_id.clone(), p.clone()))
            .collect();
        *lock(&self.shared.welcome) = Some(Arc::new(welcome));
        self.deferred.clear();
        self.sync_deadline = None;
        self.target = seq;
        match (self.options.mode, self.resume_from()) {
            (Mode::Once, _) => None,
            (Mode::Live, None) => {
                self.loading = Some(State::default());
                None
            }
            (Mode::Watch { .. }, None) => {
                self.seq = Some(seq);
                Some(Sync::Since(seq))
            }
            (_, Some(mine)) if mine <= seq => None,
            // The server has less history than this client, so it was restored to an earlier point.
            (Mode::Live, Some(_)) => {
                self.loading = Some(State::default());
                Some(Sync::Snapshot)
            }
            (Mode::Watch { .. }, Some(_)) => {
                self.seq = Some(seq);
                self.update(Update::Reset { seq });
                Some(Sync::Since(seq))
            }
        }
    }

    /// `None` if events alone cannot complete what this client has.
    fn resume_from(&self) -> Option<i64> {
        self.seq.filter(|_| self.loading.is_none())
    }

    fn synced(&self) -> bool {
        self.options.mode == Mode::Once
            || self.loading.is_none() && self.seq.is_some_and(|seq| seq >= self.target)
    }

    fn check_ready(&mut self) {
        let synced = self.synced();
        if synced {
            self.sync_deadline = None;
        } else {
            self.sync_deadline
                .get_or_insert_with(|| Instant::now() + SYNC_TIMEOUT);
        }
        // Watching is ready before it caught up. A long backlog is only read as fast as the caller
        // takes it, and the caller may still be waiting for `connect`.
        let ready = synced || matches!(self.options.mode, Mode::Watch { .. });
        if ready && self.ready_since.is_none() {
            self.ready_since = Some(Instant::now());
            self.startup = None;
            self.set_status(Status::Ready);
        }
    }

    /// Handles one message. Returns a resync request if events are missing.
    fn received(&mut self, message: ServerMessage) -> Result<Option<Sync>, Error> {
        match message {
            ServerMessage::Snapshot(page) => self.snapshot(page),
            ServerMessage::Events { events } => {
                // `UPDATE_BUFFER` relies on this limit.
                if events.len() > MAX_RESYNC_EVENTS {
                    return Err(Error::Protocol("too many events in one message".into()));
                }
                let mut resync = None;
                for event in events {
                    resync = resync.or(self.event(Arc::new(event)));
                }
                Ok(resync)
            }
            ServerMessage::Ack { event, duplicate } => {
                let event = Arc::new(event);
                let resync = self.event(event.clone());
                let id = event.op_id.clone();
                self.answer(&id, Ok(Answer::Ack(Ack { event, duplicate })));
                Ok(resync)
            }
            ServerMessage::Reply { request_id, result } => {
                let result = match *result {
                    QueryResult::OpsPart { records, last } => {
                        let Some(request) = self.pending.iter_mut().find(|r| r.id == request_id)
                        else {
                            return Ok(None); // the caller timed out
                        };
                        let board = request.ops.get_or_insert_default();
                        for record in records {
                            board.put(record);
                        }
                        if !last {
                            return Ok(None);
                        }
                        Box::new(QueryResult::Ops(request.ops.take().unwrap()))
                    }
                    other => Box::new(other),
                };
                if let (Mode::Live, QueryResult::Task(detail)) = (self.options.mode, &*result) {
                    let changes = detail.clone().into_changes();
                    match &mut self.loading {
                        Some(state) => changes.for_each(|c| state.put(c)),
                        None => self.shared.change_state(|s| changes.for_each(|c| s.put(c))),
                    }
                }
                self.answer(&request_id, Ok(Answer::Reply(result)));
                Ok(None)
            }
            ServerMessage::Presence { session_id, entry } => {
                let mut presence = lock(&self.shared.presence);
                match entry.clone() {
                    Some(entry) => drop(presence.insert(session_id.clone(), entry)),
                    None => drop(presence.remove(&session_id)),
                }
                drop(presence);
                self.update(Update::Presence { session_id, entry });
                Ok(None)
            }
            ServerMessage::Error {
                reply_to: Some(id),
                error,
            } => {
                self.answer(&id, Err(error.into()));
                Ok(None)
            }
            // Not about a request. Only a loss of access is final.
            ServerMessage::Error {
                reply_to: None,
                error,
            } => match error.code {
                ErrorCode::RateLimited => Ok(None),
                ErrorCode::Revoked | ErrorCode::Unauthenticated => Err(error.into()),
                _ => Err(Error::Protocol(snip(&error.message))),
            },
            ServerMessage::Challenge { .. } | ServerMessage::Welcome(_) => {
                Err(Error::Protocol("unexpected authentication message".into()))
            }
        }
    }

    fn snapshot(&mut self, page: SnapshotPage) -> Result<Option<Sync>, Error> {
        self.sync_deadline = None;
        let (seq, last) = (page.seq, page.last);
        if let Mode::Watch { .. } = self.options.mode {
            // The gap was too large for events.
            if last {
                self.seq = Some(seq);
                self.update(Update::Reset { seq });
            }
            return Ok(None);
        }
        if page.first {
            self.loading = Some(State::default());
        }
        let Some(state) = &mut self.loading else {
            return Err(Error::Protocol("a snapshot started in the middle".into()));
        };
        if !page.first && state.seq != seq {
            return Err(Error::Protocol(
                "a snapshot mixes two sequence numbers".into(),
            ));
        }
        if !state.load_page(page) {
            return Ok(None);
        }
        self.shared
            .replace_state(self.loading.take().unwrap_or_default());
        self.seq = Some(seq);
        self.update(Update::Reset { seq });
        let mut resync = None;
        for event in std::mem::take(&mut self.deferred) {
            resync = resync.or(self.event(event));
        }
        // More events arrived during the snapshot than were kept.
        let behind = resync.is_none() && self.loading.is_none() && !self.synced();
        Ok(resync.or(behind.then(|| Sync::Since(self.seq.unwrap_or(seq)))))
    }

    /// Applies an event that is next in sequence. Returns a resync request if more is needed.
    fn event(&mut self, event: Arc<Event>) -> Option<Sync> {
        if self.options.mode == Mode::Once {
            return None;
        }
        let seq = event.seq();
        if self.loading.is_some() {
            self.target = self.target.max(seq);
            if self.deferred.len() < MAX_RESYNC_EVENTS {
                self.deferred.push(event);
            }
            return None;
        }
        let mine = self.seq.unwrap_or(0);
        if seq <= mine {
            return None;
        }
        if seq > mine + 1 {
            let already_asked = !self.synced();
            self.target = self.target.max(seq);
            return (!already_asked).then_some(Sync::Since(mine));
        }
        let incomplete = self.options.mode == Mode::Live
            && self.shared.change_state(|state| {
                state.apply(&event);
                reopened_without_context(state, &event)
            });
        self.seq = Some(seq);
        self.sync_deadline = None;
        self.update(Update::Event(event));
        incomplete.then(|| {
            self.loading = Some(State::default());
            Sync::Snapshot
        })
    }

    /// Returns the text to write if `connected`. Otherwise it is written after the next welcome.
    fn enqueue(&mut self, request: Request, connected: bool) -> Option<String> {
        match request {
            Request::Send {
                id,
                text,
                command,
                deadline,
                reply,
            } => {
                let refusal = if self.pending.len() >= MAX_PENDING {
                    Some(Error::Unreachable("too many unfinished requests".into()))
                } else if self.pending.iter().any(|p| p.id == id) {
                    let why = "this operation is still running";
                    Some(DomainError::new(ErrorCode::OpConflict, why).into())
                } else {
                    None
                };
                if let Some(error) = refusal {
                    reply.send(Err(error)).ok();
                    return None;
                }
                let line = connected.then(|| text.clone());
                self.pending.push(Pending {
                    id,
                    text,
                    command,
                    ops: None,
                    sent: connected,
                    deadline,
                    reply,
                });
                line
            }
            Request::Presence(presence) => {
                self.presence = presence.clone();
                encode(&ClientMessage::Presence(presence)).ok()
            }
            Request::Close => None,
        }
    }

    /// Late and unknown answers are ignored: their caller already gave up.
    fn answer(&mut self, id: &str, answer: Result<Answer, Error>) {
        if let Some(index) = self.pending.iter().position(|p| p.id == id) {
            self.pending.remove(index).reply.send(answer).ok();
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.pending.iter().map(|p| p.deadline).min()
    }

    fn expire(&mut self) {
        let now = Instant::now();
        for pending in self.pending.extract_if(.., |p| p.deadline <= now) {
            pending.fail(Error::Unreachable(
                "the server did not answer in time".into(),
            ));
        }
    }

    fn update(&self, update: Update) {
        self.updates.send(update).ok();
    }

    fn set_status(&self, status: Status) {
        self.status.send_replace(status.clone());
        self.update(Update::Status(status));
    }
}

/// Snapshots leave out old closed tasks with their submissions, reviews and questions. The event that
/// reopens one contains only the task, so its open reviews and questions would be missing.
fn reopened_without_context(state: &State, event: &Event) -> bool {
    let task = match (event.activity.kind, &event.activity.task_id) {
        (ActivityKind::TaskReopened, Some(id)) => state.tasks.get(id),
        _ => None,
    };
    task.is_some_and(|task| {
        let submissions = state.submissions.values().filter(|s| s.task_id == task.id);
        let questions = state.questions.values().filter(|q| q.task_id == task.id);
        submissions.count() < task.latest_version as usize
            || questions.count() < task.question_count as usize
    })
}

/// Everything up to and including the welcome message.
async fn establish(
    options: &ConnectOptions,
    start: Start,
    sync: Sync,
    sent: &mut bool,
) -> Result<Connected, Error> {
    let path = workspace_path(&options.workspace_id);
    let (mut socket, tls) = options
        .connector
        .websocket(&options.endpoint, &path, MAX_MESSAGE_BYTES)
        .await?;
    let authenticate = async {
        let ServerMessage::Challenge {
            protocol,
            challenge,
            ..
        } = receive(&mut socket).await?
        else {
            return Err(Error::Protocol(
                "the server did not send a challenge".into(),
            ));
        };
        if protocol != PROTOCOL_VERSION {
            let why = format!(
                "the server speaks protocol {protocol}, this client {PROTOCOL_VERSION}; update War Room"
            );
            return Err(DomainError::new(ErrorCode::UnsupportedVersion, why).into());
        }
        let prove_with = |key: &war_identity::PrivateIdentity, purpose| {
            // The authority is the one TLS verified, never a value from the server. It keeps another
            // host from forwarding this challenge and using the answer.
            let authority = options.endpoint.authority();
            key.prove(&challenge, &options.workspace_id, purpose, authority)
                .map_err(|e| Error::Protocol(e.to_string()))
        };
        let prove = |purpose| prove_with(&options.identity, purpose);
        let message = match start {
            Start::EnrollAgent { pass, label } => ClientMessage::EnrollAgent {
                proof: prove(AuthPurpose::EnrollAgent)?,
                pass,
                label,
                sync,
            },
            Start::Authenticate => ClientMessage::Authenticate {
                proof: prove(AuthPurpose::Authenticate)?,
                sync,
            },
            Start::CreateWorkspace {
                op_id,
                workspace_name,
                member_name,
                device_label,
                restore,
            } => ClientMessage::CreateWorkspace {
                proof: prove(AuthPurpose::CreateWorkspace)?,
                op_id,
                workspace_name,
                member_name,
                device_label,
                restore,
                sync,
            },
            Start::JoinWorkspace {
                op_id,
                invitation,
                link_key,
                member_name,
                device_label,
            } => ClientMessage::JoinWorkspace {
                proof: prove(AuthPurpose::JoinWorkspace)?,
                link_proof: link_key
                    .map(|key| prove_with(&key, AuthPurpose::JoinWorkspace))
                    .transpose()?,
                op_id,
                invitation: *invitation,
                member_name,
                device_label,
                sync,
            },
        };
        *sent = !matches!(message, ClientMessage::Authenticate { .. });
        send(&mut socket, &message).await?;
        match receive(&mut socket).await? {
            ServerMessage::Welcome(welcome)
                if welcome.workspace.id == options.workspace_id
                    && welcome.identity.public.id == options.identity.public().id =>
            {
                Ok(welcome)
            }
            ServerMessage::Welcome(_) => Err(Error::Protocol("welcomed as someone else".into())),
            ServerMessage::Error { error, .. } => Err(error.into()),
            _ => Err(Error::Protocol(
                "the server did not answer the authentication".into(),
            )),
        }
    };
    let welcome = timeout(AUTH_TIMEOUT, authenticate)
        .await
        .map_err(|_| Error::Unreachable("the server did not finish signing in".into()))??;
    Ok(Connected {
        socket,
        tls,
        welcome,
    })
}

type Frame = Option<Result<Message, tokio_tungstenite::tungstenite::Error>>;

/// `None` for control frames.
fn read(frame: Frame) -> Result<Option<ServerMessage>, Error> {
    match frame {
        Some(Ok(Message::Text(text))) if text.as_str() == PONG => Ok(None),
        Some(Ok(Message::Text(text))) => decode(&text)
            .map(Some)
            .map_err(|e| Error::Protocol(e.message)),
        Some(Ok(Message::Close(frame))) => Err(closed_by_server(frame)),
        Some(Ok(Message::Binary(_))) => Err(Error::Protocol("unexpected binary message".into())),
        Some(Ok(_)) => Ok(None),
        Some(Err(e)) => Err(Error::Unreachable(format!("connection lost: {e}"))),
        None => Err(Error::Unreachable(
            "the server closed the connection".into(),
        )),
    }
}

async fn receive(socket: &mut Socket) -> Result<ServerMessage, Error> {
    loop {
        if let Some(message) = read(socket.next().await)? {
            return Ok(message);
        }
    }
}

fn closed_by_server(frame: Option<CloseFrame>) -> Error {
    let Some(frame) = frame else {
        return Error::Unreachable("the server closed the connection".into());
    };
    let rejected = |code, otherwise: &str| {
        let reason = match frame.reason.as_str() {
            "" => otherwise,
            reason => reason,
        };
        DomainError::new(code, snip(reason)).into()
    };
    match u16::from(frame.code) {
        close::UNAUTHENTICATED => rejected(ErrorCode::Unauthenticated, "authentication failed"),
        close::REVOKED => rejected(ErrorCode::Revoked, "this key no longer has access"),
        code => Error::Unreachable(format!("the server closed the connection ({code})")),
    }
}

async fn send(socket: &mut Socket, message: &ClientMessage) -> Result<(), Error> {
    write(socket, encode(message)?).await
}

async fn write(socket: &mut Socket, text: String) -> Result<(), Error> {
    match timeout(WRITE_TIMEOUT, socket.send(Message::text(text))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(Error::Unreachable(format!("connection lost: {e}"))),
        Err(_) => Err(Error::Unreachable("the connection is too slow".into())),
    }
}

async fn before<T>(
    deadline: Option<Instant>,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    match deadline {
        Some(at) => timeout_at(at, work).await.unwrap_or_else(|_| {
            Err(Error::Unreachable(
                "the server did not respond in time".into(),
            ))
        }),
        None => work.await,
    }
}

async fn expired(deadline: Option<Instant>) {
    match deadline {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
}

/// Exponential with jitter, so that clients do not all return at the same moment after a deployment.
fn backoff(attempt: u32) -> Duration {
    let limit = BACKOFF_MIN
        .saturating_mul(1 << attempt.min(10))
        .min(BACKOFF_MAX);
    // The low half of a version 7 UUID is random. Good enough for jitter, and needs no other crate.
    let random = uuid::Uuid::now_v7().as_u64_pair().1 as u32;
    limit / 2 + (limit / 2).mul_f64(f64::from(random) / f64::from(u32::MAX))
}

/// Close reasons are limited to 123 bytes, and text from the server should stay short in errors.
fn snip(text: &str) -> String {
    war_core::snippet(text, 120)
}
