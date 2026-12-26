//! The running host: one connection, one queue, a few runs. The server decides what may run and when; this side
//! decides how, and stops whatever it can no longer prove it may continue.

use super::process::{self, Ending};
use crate::commands::{
    inbox::emit,
    wake::{self, Listener, Request},
};
use crate::output::{Code, Error, Result};
use crate::session::{Ctx, Place, keys, unexpected};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout},
};
use war_client::{
    Ack, Client, ConnectOptions, Mode, Start, Status, Update, Updates, new_id,
    runtime::{MAX_RUNS_PER_HOUR, PendingFinish, Phase, Report, RunReport, Settings, Store},
};
use war_core::{
    ActorKind, Change, Command, ErrorCode, Event, Id, Millis, is_valid_id,
    ops::{
        Action, Board, HEARTBEAT_MS, Lease, Outcome, RUN_HISTORY, Record, Run, RunStatus,
        StopReason,
    },
};
use war_identity::PrivateIdentity;
use war_protocol::{Query, QueryResult};

type Try<T, E> = std::result::Result<T, E>;

const HEARTBEAT: Duration = Duration::from_millis(HEARTBEAT_MS as u64);
const RETRY: Duration = Duration::from_secs(5);
/// Below the time that the service managers give us.
const SHUTDOWN: Duration = Duration::from_secs(15);
const HOUR_MS: Millis = 60 * 60_000;
/// A conversation between agents must not keep a terminal's listener starting paid runs.
const BURST: (usize, Millis) = (10, 5 * 60_000);
/// Reported before the server's own deadline, so that a timeout is known as one.
const MARGIN: Duration = Duration::from_secs(10);

/// Why a process has to end before it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// Someone asked for it, or the work is no longer wanted.
    Requested,
    /// The reservation ended or moved. Somebody else may run this now.
    LeaseLost,
    Shutdown,
}

struct Host {
    client: Client,
    store: Store,
    id: String,
    place: Place,
    me: Id,
    war: PathBuf,
    config_dir: PathBuf,
    service: bool,
    /// Set for `agent wake`.
    wake: Option<Listener>,
    /// Why a listener stopped by itself.
    ended: Mutex<Option<Error>>,
    board: Mutex<Known>,
    report: Mutex<Report>,
    /// Runs whose process this instance started and still watches.
    leases: Mutex<BTreeMap<Id, Id>>,
    /// Grows when everything has to be read again.
    changed: watch::Sender<u64>,
    stop: watch::Sender<bool>,
}

/// The server's records as far as they arrived here.
#[derive(Default)]
struct Known {
    board: Board,
    /// Sequence of the event behind each run. Our own acknowledgements can overtake older events.
    seen: BTreeMap<Id, i64>,
}

impl Known {
    fn apply(&mut self, event: &Event) {
        let seq = event.seq();
        for change in &event.changes {
            let Change::Ops(record) = change else {
                continue;
            };
            if let Record::Run(new) = &**record {
                let old = self.board.runs.get(&new.id);
                let stale = match self.seen.get(&new.id) {
                    Some(seen) => *seen > seq,
                    // It came with a complete read, which has no sequence.
                    None => old.is_some_and(|old| old.updated_at > new.updated_at),
                };
                if stale {
                    continue;
                }
                self.seen.insert(new.id.clone(), seq);
                if self.seen.len() > 4 * RUN_HISTORY {
                    let runs = &self.board.runs;
                    self.seen.retain(|id, _| runs.contains_key(id));
                }
            }
            self.board.put((**record).clone());
        }
    }

    /// `Err` as soon as the process has to end, else the time until the lease does.
    fn may_continue(&self, run_id: &str, reservation_id: &str, now: Millis) -> Try<Millis, Why> {
        let run = self.board.runs.get(run_id).ok_or(Why::LeaseLost)?;
        let lease = run.reservation.as_ref().filter(|r| r.id == reservation_id);
        match (run.status, lease) {
            (RunStatus::Running, Some(r)) if now < r.expires_at => Ok(r.expires_at - now),
            (RunStatus::Stopping, Some(_)) => Err(Why::Requested),
            _ => Err(Why::LeaseLost),
        }
    }
}

fn hold<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn local_now() -> Millis {
    crate::commands::local_now()
}

/// Until a signal, or until somebody has to change something first.
pub(super) async fn run(ctx: &Ctx, store: Store, id: String, service: bool) -> Result<()> {
    let settings = store.load(&id)?;
    let (place, key) = open_key(&settings)?;
    // The same lock as `agent wake`: two listeners would start two agents for one request.
    let _lock = wake::lock(&wake::history_path(ctx, &place, &settings.identity_id))?;
    let mut options = ConnectOptions::new(
        place.endpoint.clone(),
        place.workspace_id.clone(),
        Arc::new(key),
    );
    options.timeout = ctx.global.timeout;
    options.mode = Mode::Watch { since: None };
    // Unlike other commands this one waits for the network, for example right after login.
    let client = Client::open(options)?;
    host(ctx, store, client, place, settings, service, None).await
}

/// `war agent wake`. The caller holds the lock.
pub(in crate::commands) async fn wake(
    ctx: &Ctx,
    store: Store,
    place: Place,
    key: PrivateIdentity,
    settings: Settings,
    listener: Listener,
) -> Result<()> {
    let mode = Mode::Watch { since: None };
    let client = ctx.connect(&place, key, Start::Authenticate, mode).await?;
    host(ctx, store, client, place, settings, false, Some(listener)).await
}

async fn host(
    ctx: &Ctx,
    store: Store,
    client: Client,
    place: Place,
    settings: Settings,
    service: bool,
    wake: Option<Listener>,
) -> Result<()> {
    let id = settings.id();
    let before = store.report(&id).unwrap_or_default();
    let report = Report {
        version: env!("CARGO_PKG_VERSION").into(),
        pid: std::process::id(),
        phase: Phase::Connecting,
        updated_at: local_now(),
        active: before.as_ref().map_or(vec![], |r| r.active.clone()),
        recent: before.map_or(vec![], |r| r.recent),
        error: None,
    };
    store.save_report(&id, &report)?;
    let updates = client.updates();
    let config = ctx.config.path();
    let host = Arc::new(Host {
        client,
        store,
        id,
        place,
        me: settings.identity_id,
        war: std::env::current_exe().map_err(io_error)?,
        config_dir: config.parent().map(Into::into).unwrap_or_default(),
        service,
        wake,
        ended: Mutex::default(),
        board: Mutex::default(),
        report: Mutex::new(report),
        leases: Mutex::default(),
        changed: watch::channel(0).0,
        stop: watch::channel(false).0,
    });
    let signals = signals(host.clone())?;
    let result = tokio::select! {
        biased;
        error = host.listen(updates) => Err(error),
        result = host.work() => result,
    };
    signals.abort();
    // A listener says why it ended in its terminal. The report is about the runtime.
    if result.is_ok() || host.wake.is_some() {
        host.edit(|report| (report.phase, report.error) = (Phase::Stopped, None));
    }
    timeout(Duration::from_secs(2), host.client.close())
        .await
        .ok();
    result
}

/// The key must still be the approved agent key, whatever its profile is called.
pub(super) fn open_key(settings: &Settings) -> Result<(Place, PrivateIdentity)> {
    let place = Place {
        workspace_id: settings.workspace_id.clone(),
        identity: settings.profile.parse()?,
        endpoint: settings.endpoint.clone(),
    };
    let key = keys()?.load(&place.identity)?;
    if key.kind() != ActorKind::Agent || key.public().id != settings.identity_id {
        return Err(Error::new(
            Code::Denied,
            format!(
                "profile {} no longer has the agent key that this runtime was set up for",
                place.identity
            ),
        ));
    }
    Ok((place, key))
}

/// Everything the server knows about runs, if the connection is this agent's.
pub(in crate::commands) async fn board(client: &Client, place: &Place, me: &str) -> Result<Board> {
    let welcome = client.welcome().ok_or_else(unexpected)?;
    if welcome.identity.kind != ActorKind::Agent
        || welcome.identity.public.id != me
        || welcome.workspace.id != place.workspace_id
    {
        return Err(Error::new(
            Code::Denied,
            "the connection does not match this agent",
        ));
    }
    match client.query(Query::Ops).await {
        Ok(QueryResult::Ops(board)) => Ok(*board),
        Ok(_) => Err(unexpected()),
        // It does not know the question.
        Err(e) if e.code() == Some(ErrorCode::Invalid) => Err(Error::usage(
            "this server cannot reserve work for agents; update it first",
        )),
        Err(e) => Err(e.into()),
    }
}

fn signals(host: Arc<Host>) -> Result<tokio::task::JoinHandle<()>> {
    let mut terminate = signal(SignalKind::terminate()).map_err(io_error)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(io_error)?;
    let mut hangup = signal(SignalKind::hangup()).map_err(io_error)?;
    Ok(tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
                _ = hangup.recv() => {}
            }
            host.stop.send_replace(true);
        }
    }))
}

fn io_error(error: impl std::fmt::Display) -> Error {
    Error::new(Code::Internal, format!("the runtime failed ({error})"))
}

/// The server answered, and the same request cannot succeed right now.
fn is_refusal(error: &war_client::Error) -> bool {
    error.code().is_some() && !error.is_retryable()
}

impl Host {
    fn emit(&self, row: Value) {
        if !self.service {
            emit(row).ok();
        }
    }

    /// Ends a listener's active run properly, and then the listener. A person who stopped it was first.
    fn end(&self, error: Option<Error>) {
        if !*self.stop.borrow() {
            *hold(&self.ended) = error;
            self.stop.send_replace(true);
        }
    }

    fn load(&self) -> Try<Settings, war_client::Error> {
        match &self.wake {
            Some(wake) => wake.settings(&self.store),
            None => self.store.load(&self.id),
        }
    }

    fn started_within(&self, time: Millis) -> usize {
        let since = local_now() - time;
        let report = hold(&self.report);
        let runs = report.active.iter().chain(&report.recent);
        runs.filter(|r| r.started_at > since).count()
    }

    fn edit(&self, change: impl FnOnce(&mut Report)) {
        if let Err(e) = self.record(change) {
            eprintln!("cannot write the runtime's status: {e}");
        }
    }

    fn record(&self, change: impl FnOnce(&mut Report)) -> Try<(), war_client::Error> {
        let mut report = hold(&self.report);
        let before = report.clone();
        change(&mut report);
        let now = local_now();
        if *report != before || now - before.updated_at >= HEARTBEAT_MS / 2 {
            report.updated_at = now;
            self.store.save_report(&self.id, &report)?;
        }
        Ok(())
    }

    /// Reads every update, always. A connection whose events back up stops answering.
    async fn listen(&self, mut updates: Updates) -> Error {
        while let Some(update) = updates.next().await {
            match update {
                Update::Status(Status::Closed { error }) => {
                    return error.unwrap_or(war_client::Error::Closed).into();
                }
                Update::Status(Status::Ready) | Update::Reset { .. } => {
                    self.changed.send_modify(|n| *n += 1);
                }
                Update::Status(status) => {
                    // A refused foreground command must leave stdout empty. The client's
                    // first update includes the connection made before this subscription.
                    if self.wake.is_none() || self.is_opted_in() {
                        self.emit(crate::commands::connection(&status));
                    }
                    self.edit(|report| {
                        report.phase = Phase::Connecting;
                        if let Status::Offline { error, .. } = &status {
                            report.error = Some(error.to_string());
                        }
                    });
                }
                Update::Event(event) => {
                    if event.changes.iter().any(|c| matches!(c, Change::Ops(_))) {
                        hold(&self.board).apply(&event);
                        self.changed.send_modify(|_| ());
                    }
                }
                Update::Presence { .. } => {}
            }
        }
        war_client::Error::Closed.into()
    }

    /// The same operation ID on every attempt, so that a lost answer cannot reserve or finish twice.
    async fn send(&self, action: Action, attempts: u32) -> Try<Ack, war_client::Error> {
        self.send_with_id(&new_id(), action, attempts).await
    }

    async fn send_with_id(
        &self,
        op_id: &str,
        action: Action,
        attempts: u32,
    ) -> Try<Ack, war_client::Error> {
        let mut attempt = 1;
        loop {
            let command = Command::Ops(Box::new(action.clone()));
            match self.client.command_with_id(op_id, command).await {
                Ok(ack) => {
                    hold(&self.board).apply(&ack.event);
                    self.changed.send_modify(|_| ());
                    return Ok(ack);
                }
                Err(e) if e.is_retryable() && attempt < attempts => {
                    attempt += 1;
                    sleep(RETRY).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn read_board(&self) -> Result<()> {
        let board = board(&self.client, &self.place, &self.me).await?;
        if let Some(wake) = &self.wake {
            wake.look(&board, &self.me);
        }
        *hold(&self.board) = Known {
            board,
            seen: BTreeMap::new(),
        };
        Ok(())
    }

    /// What prevents new work here, if anything.
    fn obstacle(&self, settings: &Try<Settings, war_client::Error>) -> Option<String> {
        match settings {
            Err(e) => Some(e.to_string()),
            Ok(s) => {
                if let Err(e) = s.check_local() {
                    return Some(e.to_string());
                }
                (self.started_within(HOUR_MS) >= s.max_runs_per_hour as usize)
                    .then(|| format!("reached the limit of {} runs per hour", s.max_runs_per_hour))
            }
        }
    }

    async fn work(self: &Arc<Self>) -> Result<()> {
        let mut stop = self.stop.subscribe();
        let mut runs = JoinSet::new();
        let mut registered = None;
        tokio::select! {
            result = self.serve(&mut runs, &mut registered) => return result,
            _ = stop.wait_for(|stop| *stop) => {}
        }
        // The runs see the same signal. Nobody should pick this host while they end.
        let last = async {
            self.heartbeat(&registered, true).await.ok();
            while runs.join_next().await.is_some() {}
        };
        timeout(SHUTDOWN, last).await.ok();
        hold(&self.ended).take().map_or(Ok(()), Err)
    }

    /// Only returns with an error that a new connection does not repair.
    async fn serve(
        self: &Arc<Self>,
        runs: &mut JoinSet<()>,
        registered: &mut Option<Action>,
    ) -> Result<()> {
        let mut changed = self.changed.subscribe();
        let mut synced = 0;
        let mut register_at = Instant::now();
        let mut draining = false;
        let mut beat_at = Instant::now();
        // Refused since the last heartbeat. Trying again at once would give the same answer.
        let mut refused: BTreeMap<Id, (Millis, String)> = BTreeMap::new();
        let mut recovered = false;
        let mut said = None;
        loop {
            let generation = *changed.borrow_and_update();
            if generation != synced {
                match self.read_board().await {
                    Ok(()) => {
                        (synced, *registered) = (generation, None);
                        register_at = Instant::now();
                        if self.wake.is_none() || self.is_opted_in() {
                            self.emit(json!({"type": "ready"}));
                        }
                    }
                    // The connection repairs itself, and then the generation grows.
                    Err(e) if e.retryable => {
                        tokio::select! {
                            _ = changed.changed() => {}
                            () = sleep(RETRY) => {}
                        }
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            let mut wake_at = Instant::now() + HEARTBEAT;
            if synced > 0 {
                if !std::mem::replace(&mut recovered, true) {
                    let host = self.clone();
                    runs.spawn(async move { host.recover().await });
                }
                let loaded = self.load();
                let mut obstacle = self.obstacle(&loaded);
                let paused = loaded.as_ref().is_ok_and(|s| s.paused);
                let settings = loaded.ok();
                let drain = paused || obstacle.is_some();

                let blocked = wake::blocked(&hold(&self.board).board, &self.me);
                if !self.is_opted_in() {
                    if self.wake.is_some() {
                        self.end(Some(Error::new(Code::Denied, wake::NOT_ENABLED)));
                    }
                    *registered = None;
                    register_at = Instant::now();
                    obstacle = Some("the owner has not opted this agent in".into());
                } else if let Some(s) = &settings {
                    let action = Action::RegisterHost {
                        on_demand: false,
                        host_id: s.host_id.clone(),
                        label: s.label.clone(),
                        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
                        adapter: s.adapter.as_str().into(),
                        model: s.model.clone().filter(|_| s.share_model),
                        capacity: s.max_concurrent,
                        categories: s.categories.clone(),
                        repos: s.repos.clone(),
                    };
                    if registered.as_ref() != Some(&action) && Instant::now() >= register_at {
                        match self.send(action.clone(), 1).await {
                            Ok(_) => {
                                // Registering says that the host takes work.
                                (*registered, draining) = (Some(action), false);
                                // RegisterHost advertises availability but renews no leases.
                                // A reconnect near expiry cannot wait another beat.
                                beat_at = if hold(&self.leases).is_empty() {
                                    Instant::now() + HEARTBEAT
                                } else {
                                    Instant::now()
                                };
                                refused.clear();
                            }
                            Err(e) => {
                                *registered = None;
                                let pause = if is_refusal(&e) { HEARTBEAT } else { RETRY };
                                register_at = Instant::now() + pause;
                                wake_at = wake_at.min(register_at);
                                obstacle = Some(e.to_string());
                            }
                        }
                    }
                }
                if registered.is_some() && (Instant::now() >= beat_at || drain != draining) {
                    match self.heartbeat(registered, drain).await {
                        Ok(()) => {
                            draining = drain;
                            beat_at = Instant::now() + HEARTBEAT;
                            refused.clear();
                        }
                        Err(e) if e.code() == Some(ErrorCode::NotFound) => {
                            *registered = None;
                            register_at = Instant::now() + RETRY;
                            wake_at = wake_at.min(register_at);
                        }
                        Err(e) => {
                            beat_at = Instant::now() + RETRY;
                            obstacle = Some(e.to_string());
                        }
                    }
                }
                // The server refuses during a pause, and asking would delay the first run after it.
                let ready = registered.is_some() && !drain && !draining && blocked.is_none();
                if let Some(s) = settings.filter(|_| ready) {
                    // Arm the deadline first. A run can become due during take_work,
                    // even without another WebSocket message.
                    if let Some(due) = self.next_due() {
                        wake_at = wake_at.min(Instant::now() + due);
                    }
                    self.take_work(&s, &mut refused, runs).await;
                }
                if registered.is_some() {
                    wake_at = wake_at.min(beat_at);
                }
                if self.wake.is_some() && !*self.stop.borrow() {
                    let why = obstacle.clone();
                    let why = why.or(paused.then(|| wake::PAUSED_HERE.into()));
                    let why = why.or(blocked.map(Into::into));
                    let why = why.or(refused.values().next().map(|(_, why)| why.clone()));
                    if said != why {
                        if let Some(why) = &why {
                            self.emit(json!({"type": "waiting", "reason": why}));
                        }
                        said = why;
                    }
                }
                let connected = matches!(*self.client.status().borrow(), Status::Ready);
                self.edit(|report| {
                    report.error = obstacle;
                    if connected {
                        report.phase = if paused {
                            Phase::Paused
                        } else {
                            Phase::Listening
                        };
                    }
                });
            }
            tokio::select! {
                _ = changed.changed() => {}
                Some(_) = runs.join_next(), if !runs.is_empty() => {}
                () = sleep_until(wake_at) => {}
            }
        }
    }

    fn is_opted_in(&self) -> bool {
        let operators = &hold(&self.board).board.operators;
        operators.get(&self.me).is_some_and(|o| o.settings.enabled)
    }

    async fn heartbeat(
        &self,
        registered: &Option<Action>,
        draining: bool,
    ) -> Try<(), war_client::Error> {
        let Some(Action::RegisterHost { host_id, .. }) = registered else {
            return Ok(());
        };
        let running = hold(&self.leases)
            .iter()
            .map(|(run_id, reservation_id)| Lease {
                run_id: run_id.clone(),
                reservation_id: reservation_id.clone(),
            })
            .collect();
        let action = Action::Heartbeat {
            host_id: host_id.clone(),
            draining,
            running,
        };
        // A later heartbeat says more than a repeated one.
        self.send(action, 1).await.map(drop)
    }

    /// How long until something that waits for a retry is due.
    fn next_due(&self) -> Option<Duration> {
        let now = self.client.server_now();
        let known = hold(&self.board);
        known
            .board
            .next_due(&self.me, now)
            .map(|at| Duration::from_millis(at.saturating_sub(now) as u64))
    }

    async fn take_work(
        self: &Arc<Self>,
        settings: &Settings,
        refused: &mut BTreeMap<Id, (Millis, String)>,
        runs: &mut JoinSet<()>,
    ) {
        loop {
            // Each iteration starts at most one, so the limits hold for every single run.
            let busy = hold(&self.leases).len();
            if busy >= settings.max_concurrent as usize
                || *self.stop.borrow()
                || self.obstacle(&Ok(settings.clone())).is_some()
            {
                return;
            }
            let next = {
                let known = hold(&self.board);
                if let Some(wake) = &self.wake {
                    wake.look(&known.board, &self.me);
                }
                let queue = known.board.queued_for(&self.me, self.client.server_now());
                queue
                    .into_iter()
                    .find(|r| {
                        settings.categories.contains(&r.trigger.category())
                            && refused.get(&r.id).is_none_or(|(at, _)| *at != r.updated_at)
                            && self.wake.as_ref().is_none_or(|w| w.wants(r))
                    })
                    .map(|r| (r.id.clone(), r.updated_at))
            };
            let Some((run_id, version)) = next else {
                return;
            };
            if self.wake.is_some() && self.started_within(BURST.1) >= BURST.0 {
                let why =
                    "stopped after 10 runs in five minutes. Check the handoffs before restarting";
                return self.end(Some(Error::new(Code::Conflict, why)));
            }
            let action = Action::Reserve {
                host_id: settings.host_id.clone(),
                run_id: Some(run_id.clone()),
            };
            match self.send(action, 3).await {
                Ok(ack) => {
                    let run = ack.event.changes.iter().find_map(|c| match c {
                        Change::Ops(record) => match &**record {
                            Record::Run(run) if run.id == run_id => Some(run.clone()),
                            _ => None,
                        },
                        _ => None,
                    });
                    let Some((run, lease)) =
                        run.and_then(|r| r.reservation.clone().map(|l| (r, l)))
                    else {
                        return;
                    };
                    // Written before anything starts. After a crash it is the only trace of what may have run.
                    if let Err(e) = self.record(|report| {
                        report.active.push(RunReport {
                            run_id: run.id.clone(),
                            reservation_id: lease.id.clone(),
                            task_id: run.task_id.clone(),
                            task_number: run.task_number,
                            group: None,
                            started_at: local_now(),
                            finished_at: None,
                            exit_code: None,
                            outcome: None,
                            pending: None,
                        });
                    }) {
                        // Without a durable record we cannot safely launch. The unstarted
                        // reservation will expire and the server bounds retries.
                        self.settle(&lease.id, None, "could not record reservation");
                        return self.end(Some(e.into()));
                    }
                    hold(&self.leases).insert(run_id, lease.id);
                    let (host, settings) = (self.clone(), settings.clone());
                    runs.spawn(async move {
                        host.execute(&settings, &run).await;
                        hold(&host.leases).remove(&run.id);
                        // There is a free slot.
                        host.changed.send_modify(|_| ());
                    });
                }
                // Somebody else was faster, or a limit applies. The queue shows what is next.
                Err(e) if is_refusal(&e) => {
                    refused.insert(run_id, (version, e.to_string()));
                }
                Err(_) => return,
            }
        }
    }

    async fn execute(&self, settings: &Settings, run: &Run) {
        let Some(lease) = &run.reservation else {
            return;
        };
        let start = Action::Start {
            run_id: run.id.clone(),
            reservation_id: lease.id.clone(),
        };
        let (outcome, exit_code, note) = match self.send(start, 3).await {
            Ok(_) => match self.process(settings, run).await {
                Some(result) => result,
                // Keep the active record for recovery. Do not tell the server it
                // can release this slot while the process could still be alive.
                None => {
                    return self.end(Some(Error::new(
                        Code::Internal,
                        "could not confirm that the runner stopped",
                    )));
                }
            },
            Err(e) if e.code() == Some(ErrorCode::ClaimLost) => {
                return self.settle(&lease.id, None, "lost");
            }
            Err(_) => {
                let note = "the server did not let it start";
                return self
                    .finish(&run.id, &lease.id, Outcome::Stopped, None, note)
                    .await;
            }
        };
        self.finish(&run.id, &lease.id, outcome, exit_code, note)
            .await;
        let Some(wake) = &self.wake else {
            return;
        };
        self.emit(
            json!({"type": "finished", "item": wake::item(run), "outcome": outcome,
            "success": outcome == Outcome::Succeeded, "exit_code": exit_code}),
        );
        match outcome {
            Outcome::Succeeded if wake.once => self.end(None),
            Outcome::Stopped if wake.once => {
                let why = format!("the run did not finish: {note}");
                self.end(Some(Error::new(Code::Conflict, why)));
            }
            Outcome::Succeeded | Outcome::Stopped => {}
            _ => {
                let why = format!("{note}. Check its work before you start the listener again");
                self.end(Some(Error::new(Code::Internal, why)));
            }
        }
    }

    async fn process(
        &self,
        settings: &Settings,
        run: &Run,
    ) -> Option<(Outcome, Option<i32>, &'static str)> {
        let Some(lease) = &run.reservation else {
            return Some((Outcome::Rejected, None, "no reservation"));
        };
        // These go into a prompt and a command line that the agent copies.
        let ids = [&run.id, &lease.id, &run.task_id, &run.subject_id];
        if !ids
            .into_iter()
            .chain(&run.claim_id)
            .all(|id| is_valid_id(id))
            || run.task_number < 1
        {
            return Some((Outcome::Rejected, None, "invalid identifiers"));
        }
        let kind = match &self.wake {
            Some(_) => wake::kind(run.trigger),
            None => json!(run.trigger),
        };
        let request = Request {
            place: &self.place,
            kind: kind.as_str().unwrap_or_default(),
            task_id: &run.task_id,
            task_number: run.task_number,
            subject_id: &run.subject_id,
            claim_id: run.claim_id.as_deref(),
        };
        let prompt = request.prompt();
        let (mut command, input) = if self.wake.is_some() {
            let mut command = Listener::command(settings, &prompt);
            process::scrub(&mut command);
            (command, "")
        } else {
            (process::command(settings, &self.war), &*prompt)
        };
        request.environment(&mut command);
        command
            .env("WAR_CONFIG_DIR", &self.config_dir)
            .env("WAR_RUN_ID", &run.id);
        if let Some(claim) = &run.claim_id {
            command.env("WAR_CLAIM_ID", claim);
        }
        let open = || {
            let dir = self.store.logs(&self.id).map_err(std::io::Error::other)?;
            process::open_log(&dir, &lease.id)
        };
        // A terminal shows the output itself.
        let log = match self.wake.is_none().then(open).transpose() {
            Ok(log) => log,
            Err(e) => {
                eprintln!("cannot write a log: {e}");
                return Some((Outcome::Failed, None, "the runtime cannot write its log"));
            }
        };
        let most = Duration::from_millis(lease.max_run_ms.max(0) as u64);
        let limit = Duration::from_secs(settings.timeout_secs).min(most.saturating_sub(MARGIN));
        self.emit(match &self.wake {
            Some(_) => json!({"type": "started", "item": wake::item(run)}),
            None => json!({"type": "started", "run_id": run.id, "task_id": run.task_id,
                "task_number": run.task_number, "kind": run.trigger}),
        });
        let stop = self.until_stop(&run.id, &lease.id);
        let ending = process::supervise(command, input, log, limit, stop, |group| {
            self.edit(|report| {
                if let Some(row) = report
                    .active
                    .iter_mut()
                    .find(|r| r.reservation_id == lease.id)
                {
                    row.group = Some(group);
                }
            });
        });
        Some(match ending.await {
            Ok(Ending::Unconfirmed) => return None,
            Ok(Ending::Exited(Some(0))) => (Outcome::Succeeded, Some(0), ""),
            Ok(Ending::Exited(Some(code))) => (Outcome::Failed, Some(code), "the runner failed"),
            Ok(Ending::Exited(None)) => (Outcome::Failed, None, "a signal ended the runner"),
            Ok(Ending::TimedOut) => (Outcome::TimedOut, None, "the time limit was reached"),
            Ok(Ending::Stopped(why)) => {
                let note = match why {
                    Why::Requested => "stopped on request",
                    Why::LeaseLost => "stopped because the reservation could not be renewed",
                    Why::Shutdown => "the runtime was stopped",
                };
                (Outcome::Stopped, None, note)
            }
            // The message may name a local path, so it stays here.
            Err(e) => {
                eprintln!("run {}: {e}", run.id);
                (
                    Outcome::Failed,
                    None,
                    "the runner could not be started or watched",
                )
            }
        })
    }

    async fn until_stop(&self, run_id: &str, reservation_id: &str) -> Why {
        let mut changed = self.changed.subscribe();
        let mut stop = self.stop.subscribe();
        loop {
            if *stop.borrow_and_update() {
                return Why::Shutdown;
            }
            changed.borrow_and_update();
            let now = self.client.server_now();
            let left = match hold(&self.board).may_continue(run_id, reservation_id, now) {
                Ok(left) => Duration::from_millis(left as u64),
                Err(why) => return why,
            };
            // Timers stand still while a laptop sleeps, but leases do not.
            tokio::select! {
                _ = changed.changed() => {}
                _ = stop.changed() => {}
                () = sleep(left.min(Duration::from_secs(5))) => {}
            }
        }
    }

    /// Keeps trying: until the server knows, the slot and the task stay taken. If this process ends first, the next
    /// one reports it.
    async fn finish(
        &self,
        run_id: &str,
        reservation_id: &str,
        outcome: Outcome,
        exit_code: Option<i32>,
        note: &str,
    ) {
        let result = PendingFinish {
            op_id: new_id(),
            outcome,
            note: note.to_owned(),
        };
        // The host knows the result even if the socket drops or this service
        // is stopped during Finish. Persist the same id for a crash-safe retry.
        self.edit(|report| {
            if let Some(row) = report
                .active
                .iter_mut()
                .find(|r| r.reservation_id == reservation_id)
            {
                row.group = None;
                row.pending = Some(result.clone());
                row.exit_code = exit_code;
                row.finished_at = Some(local_now());
            }
        });
        self.deliver(run_id, reservation_id, exit_code, result)
            .await;
    }

    async fn deliver(
        &self,
        run_id: &str,
        reservation_id: &str,
        exit_code: Option<i32>,
        pending: PendingFinish,
    ) {
        let action = Action::Finish {
            run_id: run_id.into(),
            reservation_id: reservation_id.into(),
            outcome: pending.outcome,
            exit_code,
            note: pending.note,
        };
        let word = match self.send_with_id(&pending.op_id, action, u32::MAX).await {
            Ok(_) => json!(pending.outcome)
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            Err(e) if is_refusal(&e) => "lost".to_owned(),
            Err(_) => return,
        };
        self.settle(reservation_id, exit_code, &word);
    }

    fn settle(&self, reservation_id: &str, exit_code: Option<i32>, word: &str) {
        let mut ended = None;
        self.edit(|report| {
            let index = report
                .active
                .iter()
                .position(|r| r.reservation_id == reservation_id);
            if let Some(index) = index {
                let mut row = report.active.remove(index);
                row.finished_at.get_or_insert_with(local_now);
                row.pending = None;
                row.exit_code = exit_code;
                row.outcome = Some(word.to_owned());
                row.group = None;
                report.recent.insert(0, row.clone());
                report.recent.truncate(MAX_RUNS_PER_HOUR as usize);
                ended = Some(row);
            }
        });
        if let Some(row) = ended.filter(|_| self.wake.is_none()) {
            self.emit(
                json!({"type": "finished", "run_id": row.run_id, "task_id": row.task_id,
                "task_number": row.task_number, "outcome": word, "exit_code": exit_code}),
            );
        }
    }

    /// Runs of an earlier process that ended without a word. Only what is certainly dead is reported, because the
    /// server may then give the work to another host.
    async fn recover(&self) {
        let rows: Vec<RunReport> = {
            let leases = hold(&self.leases);
            let report = hold(&self.report);
            let old = |r: &&RunReport| leases.get(&r.run_id) != Some(&r.reservation_id);
            report.active.iter().filter(old).cloned().collect()
        };
        for row in rows {
            if let Some(result) = row.pending {
                self.deliver(&row.run_id, &row.reservation_id, row.exit_code, result)
                    .await;
                continue;
            }
            let Some(group) = row.group else {
                // It may have died between starting the process and writing down which one.
                self.settle(&row.reservation_id, None, "unknown");
                continue;
            };
            let mut dead = false;
            for _ in 0..15 {
                dead = !process::is_alive(group).await;
                if dead {
                    break;
                }
                sleep(Duration::from_secs(1)).await;
            }
            if !dead {
                self.settle(&row.reservation_id, None, "unknown");
                continue;
            }
            let stopped = {
                let known = hold(&self.board);
                let run = known.board.runs.get(&row.run_id);
                run.and_then(|r| r.stop.as_ref())
                    .is_some_and(|s| s.reason == StopReason::Requested)
            };
            let outcome = if stopped {
                Outcome::Stopped
            } else {
                Outcome::Failed
            };
            let note = "the runtime was interrupted";
            self.finish(&row.run_id, &row.reservation_id, outcome, None, note)
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use war_core::{
        Activity, ActivityKind, Actor, Priority, Target,
        ops::{Reservation, Trigger},
    };

    fn event(seq: i64, status: RunStatus, reservation: &str, expires_at: Millis) -> Event {
        let actor = Actor {
            member_id: "m".into(),
            identity_id: "agent".into(),
            kind: ActorKind::Agent,
        };
        let run = Run {
            id: "run".into(),
            accountable: "m".into(),
            target: Target::member("m"),
            operator: "agent".into(),
            trigger: Trigger::Assigned,
            task_id: "task".into(),
            task_number: 1,
            subject_id: "task".into(),
            project_id: None,
            work_type: None,
            priority: Priority::Normal,
            requested_by: actor.clone(),
            parent: None,
            root: "run".into(),
            depth: 0,
            status,
            attempts: 1,
            not_before: 0,
            reservation: Some(Reservation {
                id: reservation.into(),
                host_id: "host".into(),
                reserved_at: 0,
                expires_at,
                max_run_ms: 60_000,
                started_at: Some(0),
            }),
            claim_id: None,
            stop: None,
            wake: None,
            wakes: 0,
            outcome: None,
            exit_code: None,
            note: String::new(),
            created_at: 0,
            updated_at: seq,
            finished_at: None,
        };
        Event {
            op_id: format!("op-{seq}"),
            activity: Activity {
                seq,
                at: seq,
                actor,
                kind: ActivityKind::Operator,
                subject_id: "run".into(),
                task_id: None,
                project_id: None,
                detail: String::new(),
                attachment_name: None,
            },
            changes: vec![Change::Ops(Box::new(Record::Run(run)))],
        }
    }

    #[test]
    fn a_process_continues_only_with_its_own_unexpired_reservation() {
        let mut known = Known::default();
        assert_eq!(known.may_continue("run", "r1", 0), Err(Why::LeaseLost));
        known.apply(&event(5, RunStatus::Running, "r1", 100));
        assert_eq!(known.may_continue("run", "r1", 40), Ok(60));
        assert_eq!(known.may_continue("run", "r1", 100), Err(Why::LeaseLost));
        assert_eq!(known.may_continue("run", "r2", 40), Err(Why::LeaseLost));
        // An older event that arrives after our own acknowledgement changes nothing.
        known.apply(&event(4, RunStatus::Reserved, "r1", 50));
        assert_eq!(known.may_continue("run", "r1", 40), Ok(60));
        known.apply(&event(6, RunStatus::Stopping, "r1", 100));
        assert_eq!(known.may_continue("run", "r1", 40), Err(Why::Requested));
        known.apply(&event(7, RunStatus::Lost, "r1", 100));
        assert_eq!(known.may_continue("run", "r1", 40), Err(Why::LeaseLost));

        // After a complete read, only the time of the record tells which one is newer.
        known.seen.clear();
        known.apply(&event(6, RunStatus::Running, "r1", 100));
        assert_eq!(known.may_continue("run", "r1", 40), Err(Why::LeaseLost));
        known.apply(&event(8, RunStatus::Running, "r3", 100));
        assert_eq!(known.may_continue("run", "r3", 40), Ok(60));
    }
}
