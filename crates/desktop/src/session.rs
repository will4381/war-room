//! The connection to one workspace, and what every view shares. It outlives the window, because the menu bar
//! item keeps counting after the window is closed.
//!
//! Sockets, signing and the Keychain never run on the UI thread. This entity only awaits their answers.

#[cfg(all(test, feature = "live-test"))]
mod live_test;

use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{self, Write as _},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    pin::pin,
    rc::Rc,
    sync::Arc,
    task::{Context as TaskContext, Poll, Waker},
    time::Duration,
};

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Task};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use war_client::{Ack, Client, Config, ConfigStore, ConnectOptions, Endpoint, Error, Profile, Start};
use war_client::{Status, TlsReport, Update, Updates, new_id};
use war_core::{
    Actor, ActorKind, Command, DomainError, ErrorCode, Event, Id, Millis, Op, SignedInvitation, State, Target, Task as
    WorkTask, TaskStatus,
};
use war_identity::{IdentityStore, PrivateIdentity, StoreError};
use war_motion::MotionPreference;
use war_protocol::{PresenceEntry, PresenceStatus, PresenceUpdate, Query, QueryResult, Welcome};

use crate::time;

/// Keychain names to try, in order. A key that the CLI made for an agent cannot act for a person.
const IDENTITY_NAMES: [&str; 2] = ["default", "desktop"];
/// Where this app keeps its own values in the shared preferences.
const PREFS_KEY: &str = "desktop";
const SAVE_DELAY: Duration = Duration::from_millis(400);
const NOTICE_TIME: Duration = Duration::from_secs(6);
/// Enough for a full catch-up, so that it is drawn once and not event by event.
const MAX_BATCH: usize = 1024;

// ---------------------------------------------------------------- link

/// Where the workspace comes from. Every view goes through this, whatever is behind it.
#[derive(Clone)]
pub enum Link {
    Live(Client),
    #[cfg(feature = "demo")]
    Demo(crate::demo::Server),
}

/// Changes in order. See [`war_client::Updates`].
pub enum Feed {
    Live(Updates),
    #[cfg(feature = "demo")]
    Demo(tokio::sync::mpsc::UnboundedReceiver<Update>),
}

impl Link {
    fn feed(&self) -> Feed {
        match self {
            Self::Live(client) => Feed::Live(client.updates()),
            #[cfg(feature = "demo")]
            Self::Demo(server) => Feed::Demo(server.feed()),
        }
    }
    fn state(&self) -> Arc<State> {
        match self {
            Self::Live(client) => client.state(),
            #[cfg(feature = "demo")]
            Self::Demo(server) => server.state(),
        }
    }
    fn presence(&self) -> Vec<PresenceEntry> {
        match self {
            Self::Live(client) => client.presence(),
            #[cfg(feature = "demo")]
            Self::Demo(server) => server.presence(),
        }
    }
    fn welcome(&self) -> Option<Arc<Welcome>> {
        match self {
            Self::Live(client) => client.welcome(),
            #[cfg(feature = "demo")]
            Self::Demo(server) => server.welcome(),
        }
    }
    fn tls(&self) -> Option<TlsReport> {
        match self {
            Self::Live(client) => client.tls(),
            #[cfg(feature = "demo")]
            Self::Demo(_) => None,
        }
    }
    fn now(&self) -> Millis {
        match self {
            Self::Live(client) => client.server_now(),
            #[cfg(feature = "demo")]
            Self::Demo(server) => server.now(),
        }
    }
    fn retry(&self) {
        match self {
            Self::Live(client) => client.retry_now(),
            #[cfg(feature = "demo")]
            Self::Demo(server) => server.reconnect(),
        }
    }
    async fn command(&self, op_id: Id, command: Command) -> Result<Ack, Error> {
        match self {
            Self::Live(client) => client.command_with_id(op_id, command).await,
            #[cfg(feature = "demo")]
            Self::Demo(server) => server.command(op_id, command),
        }
    }
    async fn query(&self, query: Query) -> Result<QueryResult, Error> {
        match self {
            Self::Live(client) => client.query(query).await,
            #[cfg(feature = "demo")]
            Self::Demo(server) => server.query(query),
        }
    }
    async fn announce(&self, presence: PresenceUpdate) {
        match self {
            Self::Live(client) => drop(client.set_presence(presence).await),
            #[cfg(feature = "demo")]
            Self::Demo(_) => {}
        }
    }
}

impl Feed {
    async fn next(&mut self) -> Option<Update> {
        match self {
            Self::Live(updates) => updates.next().await,
            #[cfg(feature = "demo")]
            Self::Demo(updates) => updates.recv().await,
        }
    }

    /// Everything that can be read without waiting.
    fn arrived(&mut self) -> Vec<Update> {
        std::iter::from_fn(|| ready(self.next()).flatten()).take(MAX_BATCH).collect()
    }
}

/// The value of a future that is already finished.
fn ready<T>(future: impl Future<Output = T>) -> Option<T> {
    match pin!(future).poll(&mut TaskContext::from_waker(Waker::noop())) {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    }
}

// ---------------------------------------------------------------- session

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// On the way to the first complete state.
    Starting,
    /// No workspace is set up here, or the user is adding one.
    Onboarding,
    /// Nothing will change until the user does something.
    Stuck(SharedString),
    Ready,
}

pub enum SessionEvent {
    /// Somebody else committed this while we were connected.
    Live(Arc<Event>),
    /// The state was replaced. Anything read through queries is stale.
    Reset,
    /// Asks the window to show a task.
    Show(Id),
}

/// One line at the bottom of the window. The next one replaces it.
#[derive(Clone)]
pub struct Notice {
    pub text: SharedString,
    pub failed: bool,
    pub action: Option<(SharedString, Rc<dyn Fn(&mut Session, &mut Context<Session>)>)>,
}

impl Notice {
    pub fn info(text: impl Into<SharedString>) -> Self {
        Self { text: text.into(), failed: false, action: None }
    }
    pub fn error(text: impl Into<SharedString>) -> Self {
        Self { failed: true, ..Self::info(text) }
    }
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Session, &mut Context<Session>) + 'static,
    ) -> Self {
        self.action = Some((label.into(), Rc::new(run)));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub list_width: f32,
    /// x, y, width, height
    pub bounds: Option<[f32; 4]>,
    pub menu_bar: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { list_width: 440., bounds: None, menu_bar: true }
    }
}

impl Prefs {
    fn put(&self, config: &mut Config) {
        if let Ok(value) = serde_json::to_value(self) {
            config.preferences.extra.insert(PREFS_KEY.into(), value);
        }
    }
}

/// How to enter a workspace that this device does not know yet.
#[derive(Clone)]
pub enum Entry {
    /// The ID is also the operation ID, as in the CLI, so that a retry reaches the same workspace.
    Create { id: Id, name: String },
    Join { op_id: Id, invitation: Box<SignedInvitation> },
    /// The key is already a member, because another device authorized it.
    Open { id: Id },
}

/// A person or agent with at least one open connection.
#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    pub actor: Actor,
    pub status: PresenceStatus,
    pub task_id: Option<Id>,
}

pub struct Session {
    runtime: Handle,
    /// `None` keeps everything in memory, for the demo and for tests.
    store: Option<ConfigStore>,
    config: Config,
    pub prefs: Prefs,

    phase: Phase,
    /// Counts workspaces opened since the start, so that views know when to begin again.
    epoch: usize,
    link: Option<Link>,
    status: Status,
    profile: Option<Profile>,
    endpoint: Option<Endpoint>,
    identity: Option<Arc<PrivateIdentity>>,
    me: Actor,

    /// Operations without an answer yet, with the record that each one is about.
    sending: HashMap<Id, Id>,
    notice: Option<Notice>,
    /// Unsent text, by what it was written for.
    drafts: HashMap<String, String>,
    window_active: bool,
    announced: PresenceUpdate,

    opening: Option<Task<()>>,
    pump: Option<Task<()>>,
    /// Fires once, when the next claim lapses. Nothing else would redraw it.
    expiry: Option<Task<()>>,
    saving: Option<Task<()>>,
    clearing: Option<Task<()>>,
}

impl EventEmitter<SessionEvent> for Session {}

struct Shared(Entity<Session>);
impl Global for Shared {}

impl Session {
    pub fn new(runtime: Handle, store: Option<ConfigStore>) -> Self {
        Self {
            runtime,
            store,
            config: Config::default(),
            prefs: Prefs::default(),
            phase: Phase::Starting,
            epoch: 0,
            link: None,
            status: Status::Connecting { error: None },
            profile: None,
            endpoint: None,
            identity: None,
            me: Actor { member_id: Id::new(), identity_id: Id::new(), kind: ActorKind::Human },
            sending: HashMap::new(),
            notice: None,
            drafts: HashMap::new(),
            window_active: true,
            announced: PresenceUpdate::default(),
            opening: None,
            pump: None,
            expiry: None,
            saving: None,
            clearing: None,
        }
    }

    pub fn share(session: Entity<Self>, cx: &mut App) {
        cx.set_global(Shared(session));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Shared>().0.clone()
    }

    // ------------------------------------------------------------ reading

    pub fn phase(&self) -> &Phase {
        &self.phase
    }
    pub fn epoch(&self) -> usize {
        self.epoch
    }
    pub fn status(&self) -> &Status {
        &self.status
    }
    pub fn is_online(&self) -> bool {
        self.status == Status::Ready
    }
    /// Use it and let it go: while somebody holds the state, every event has to copy it.
    pub fn state(&self) -> Arc<State> {
        self.link.as_ref().map(Link::state).unwrap_or_default()
    }
    /// The server's clock, which decides whether a claim has lapsed.
    pub fn now(&self) -> Millis {
        self.link.as_ref().map_or(0, Link::now)
    }
    pub fn me(&self) -> &Actor {
        &self.me
    }
    pub fn profile(&self) -> Option<&Profile> {
        self.profile.as_ref()
    }
    pub fn profiles(&self) -> &[Profile] {
        &self.config.profiles
    }
    pub fn endpoint(&self) -> Option<&Endpoint> {
        self.endpoint.as_ref()
    }
    pub fn identity(&self) -> Option<&Arc<PrivateIdentity>> {
        self.identity.as_ref()
    }
    pub fn tls(&self) -> Option<TlsReport> {
        self.link.as_ref().and_then(Link::tls)
    }
    pub fn reduced_motion(&self) -> Option<bool> {
        self.config.preferences.reduced_motion
    }
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }
    pub fn is_sending(&self, subject: &str) -> bool {
        self.sending.values().any(|id| id == subject)
    }
    #[cfg(feature = "demo")]
    pub fn demo(&self) -> Option<&crate::demo::Server> {
        match &self.link {
            Some(Link::Demo(server)) => Some(server),
            _ => None,
        }
    }

    /// Nothing is written anywhere, as in the demo.
    pub fn is_in_memory(&self) -> bool {
        self.store.is_none()
    }

    /// Everyone else who is connected, busiest first. One entry each, however many devices they use.
    pub fn people(&self) -> Vec<Person> {
        let mut people: Vec<Person> = Vec::new();
        // Without a connection nobody knows.
        if !self.is_online() {
            return people;
        }
        let rank = |status| match status {
            PresenceStatus::Working => 0,
            PresenceStatus::Online => 1,
            PresenceStatus::Idle => 2,
        };
        for entry in self.link.as_ref().map(Link::presence).unwrap_or_default() {
            if entry.actor.principal_id() == self.me.principal_id() {
                continue;
            }
            let same = people.iter_mut().find(|p| p.actor.principal_id() == entry.actor.principal_id());
            let person = Person { actor: entry.actor, status: entry.status, task_id: entry.task_id };
            match same {
                Some(known) if rank(known.status) <= rank(person.status) => {}
                Some(known) => *known = person,
                None => people.push(person),
            }
        }
        people.sort_by(|a, b| {
            (rank(a.status), a.actor.principal_id()).cmp(&(rank(b.status), b.actor.principal_id()))
        });
        people
    }

    /// `You`, or a name.
    pub fn who(&self, state: &State, actor: &Actor) -> SharedString {
        if actor.principal_id() == self.me.principal_id() { "You".into() } else { actor_name(state, actor) }
    }

    pub fn whom(&self, state: &State, target: &Target) -> SharedString {
        if target.identity_id.is_none() && target.member_id == self.me.member_id {
            "You".into()
        } else {
            target_name(state, target)
        }
    }

    /// Asks the server's own rules. `Err` is what the server would answer now, for people to read.
    pub fn check(&self, state: &State, command: Command) -> Result<Command, SharedString> {
        let op = Op {
            op_id: "a-command-that-is-never-sent".into(),
            identity_id: self.me.identity_id.clone(),
            seq: state.seq + 1,
            now: self.now(),
        };
        match war_core::decide(state, &op, command.clone()) {
            Ok(_) => Ok(command),
            Err(error) => Err(readable(state, &error.message)),
        }
    }

    pub fn explain(&self, error: &Error) -> SharedString {
        match error {
            Error::OutcomeUnknown { .. } => {
                "Sent, but not confirmed. Retry to find out: it is never applied twice.".into()
            }
            Error::Server(DomainError { code: ErrorCode::Revoked, .. }) => {
                "This key no longer has access to the workspace.".into()
            }
            other => readable(&self.state(), &other.to_string()),
        }
    }

    // ------------------------------------------------------------ opening

    /// Reads the shared configuration. A damaged file is reported and never replaced.
    fn load(&mut self) {
        let Some(store) = &self.store else { return };
        match store.load() {
            Ok(config) => {
                let own = config.preferences.extra.get(PREFS_KEY).cloned();
                self.prefs = own.and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default();
                self.config = config;
            }
            Err(error) => self.phase = Phase::Stuck(error.to_string().into()),
        }
    }

    /// Opens the selected workspace, or asks for one.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        self.load();
        apply_motion(self.reduced_motion(), cx);
        if let Phase::Stuck(_) = self.phase
            && self.config.profiles.is_empty()
        {
            return cx.notify();
        }
        let profiles = &self.config.profiles;
        let active = profiles.iter().find(|p| Some(&p.id) == self.config.active.as_ref());
        match active.or(profiles.first()).cloned() {
            Some(profile) => self.open(profile, cx),
            None => self.onboard(cx),
        }
    }

    /// Opens a workspace, and closes the one before.
    pub fn open(&mut self, profile: Profile, cx: &mut Context<Self>) {
        self.close();
        self.phase = Phase::Starting;
        self.profile = Some(profile.clone());
        self.config.active = Some(profile.id.clone());
        let endpoint = self.config.endpoint(Some(&profile));
        let id = profile.id.clone();
        self.edit_config(move |config| config.active = Some(id), cx);
        cx.notify();
        self.opening = Some(cx.spawn(async move |this, cx| {
            let name = profile.identity.clone();
            let identity = cx.background_spawn(async move { load_key(&name) }).await;
            this.update(cx, |this, cx| {
                let opened = identity.map_err(|e| e.to_string()).and_then(|identity| {
                    let endpoint = endpoint.map_err(|e| e.to_string())?;
                    let identity = Arc::new(identity);
                    this.identity = Some(identity.clone());
                    this.endpoint = Some(endpoint.clone());
                    let _runtime = this.runtime.enter();
                    Client::open(ConnectOptions::new(endpoint, profile.workspace_id, identity))
                        .map_err(|e| e.to_string())
                });
                match opened {
                    Ok(client) => this.attach(Link::Live(client), cx),
                    Err(why) => this.phase = Phase::Stuck(readable(&State::default(), &why)),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Tries again after [`Phase::Stuck`], or skips the wait before the next connection attempt.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        match (&self.phase, &self.link, self.profile.clone()) {
            (Phase::Stuck(_), _, Some(profile)) => self.open(profile, cx),
            (Phase::Stuck(_), _, None) => {
                self.phase = Phase::Starting;
                self.start(cx);
            }
            (_, Some(link), _) => link.retry(),
            _ => {}
        }
    }

    pub fn onboard(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Onboarding;
        cx.notify();
    }

    pub fn can_leave_onboarding(&self) -> bool {
        self.link.is_some()
    }

    pub fn leave_onboarding(&mut self, cx: &mut Context<Self>) {
        if self.can_leave_onboarding() {
            self.phase = match &self.status {
                Status::Closed { error: Some(error) } => Phase::Stuck(self.explain(error)),
                _ => Phase::Ready,
            };
            cx.notify();
        }
    }

    /// This device's key, made on first use. The OS may ask the user to unlock the Keychain.
    pub fn make_key(&self, cx: &App) -> Task<Result<(String, Arc<PrivateIdentity>), SharedString>> {
        let in_memory = self.store.is_none();
        let known = self.profile.as_ref().map(|p| p.identity.clone()).zip(self.identity.clone());
        cx.background_spawn(async move {
            if let Some(known) = known {
                return Ok(known);
            }
            let made = if in_memory {
                PrivateIdentity::ephemeral(ActorKind::Human).map(|key| ("demo".to_owned(), key))
            } else {
                create_key()
            };
            made.map(|(name, key)| (name, Arc::new(key))).map_err(|e| sentence(&e.to_string()))
        })
    }

    /// Writes this device's key to a new file, encrypted with the password.
    pub fn export_recovery(&self, password: String, path: PathBuf, cx: &App) -> Task<Result<(), SharedString>> {
        let name = self.store.as_ref().and(self.profile.as_ref()).map(|p| p.identity.clone());
        let Some(name) = name else { return Task::ready(Err("The demo has no key to keep.".into())) };
        cx.background_spawn(async move {
            let code = name.parse().and_then(|name| IdentityStore::open()?.export_recovery(&name, &password));
            let code = code.map_err(|error| sentence(&error.to_string()))?;
            write_private(&path, &code).map_err(|error| sentence(&format!("could not write the file: {error}")))
        })
    }

    pub fn default_endpoint(&self) -> Result<Endpoint, Error> {
        self.config.endpoint(None)
    }

    /// Creates or joins a workspace, remembers it like the CLI does, and opens it.
    pub fn enter(
        &mut self,
        entry: Entry,
        endpoint: Endpoint,
        (key_name, identity): (String, Arc<PrivateIdentity>),
        member_name: String,
        device_label: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), SharedString>> {
        #[cfg(feature = "demo")]
        if self.store.is_none() {
            return self.enter_demo(entry, identity, member_name, device_label, cx);
        }
        let (workspace_id, start) = match entry {
            Entry::Create { id, name } => {
                let (op_id, workspace_name) = (id.clone(), name);
                (id, Start::CreateWorkspace { op_id, workspace_name, member_name, device_label, restore: false })
            }
            Entry::Join { op_id, invitation } => {
                let id = invitation.invitation.workspace_id.clone();
                (id, Start::JoinWorkspace { op_id, invitation, member_name, device_label })
            }
            Entry::Open { id } => (id, Start::Authenticate),
        };
        let mut options = ConnectOptions::new(endpoint.clone(), workspace_id.clone(), identity.clone());
        // An earlier attempt can have succeeded without this device hearing about it. Then signing in is enough.
        let again = options.clone();
        options.start = start;
        let connecting = self.runtime.spawn(async move {
            match Client::connect(options).await {
                Err(error) if matches!(error.code(), Some(ErrorCode::WorkspaceExists | ErrorCode::AlreadyMember)) => {
                    Client::connect(again).await.map_err(|_| error)
                }
                first => first,
            }
        });
        cx.spawn(async move |this, cx| {
            let client = match connecting.await {
                Ok(Ok(client)) => client,
                Ok(Err(error)) => {
                    return Err(this
                        .read_with(cx, |this, _| this.explain(&error))
                        .unwrap_or_else(|_| error.to_string().into()));
                }
                Err(_) => return Err("The connection task stopped. Try again.".into()),
            };
            let name = client.welcome().map(|w| w.workspace.name.clone()).unwrap_or_default();
            this.update(cx, |this, cx| {
                let profile = this.remember(&name, &workspace_id, &key_name, &endpoint);
                let saved = profile.clone();
                this.edit_config(
                    move |config| {
                        config.active = Some(saved.id.clone());
                        config.insert(saved).ok();
                    },
                    cx,
                );
                this.close();
                this.profile = Some(profile);
                this.identity = Some(identity);
                this.endpoint = Some(endpoint);
                this.phase = Phase::Starting;
                this.attach(Link::Live(client), cx);
            })
            .ok();
            Ok(())
        })
    }

    #[cfg(feature = "demo")]
    fn enter_demo(
        &mut self,
        entry: Entry,
        identity: Arc<PrivateIdentity>,
        member_name: String,
        device_label: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), SharedString>> {
        let founded = match entry {
            Entry::Create { id, name } => {
                crate::demo::Server::found(&id, identity.public(), &name, &member_name, &device_label)
            }
            _ => Err(DomainError::invalid("The demo has nobody to invite you.")),
        };
        match founded {
            Ok(server) => {
                self.close();
                self.identity = Some(identity);
                self.phase = Phase::Starting;
                self.attach(Link::Demo(server), cx);
                Task::ready(Ok(()))
            }
            Err(error) => Task::ready(Err(sentence(&error.message))),
        }
    }

    /// Shows a workspace in memory, without the Keychain, the configuration or a socket.
    #[cfg(feature = "demo")]
    pub fn start_demo(&mut self, identity: Arc<PrivateIdentity>, server: crate::demo::Server, cx: &mut Context<Self>) {
        self.identity = Some(identity);
        self.attach(Link::Demo(server), cx);
    }

    /// Adds the workspace to the profiles in memory. One profile per workspace and key, with a unique name.
    fn remember(&mut self, name: &str, workspace_id: &str, identity: &str, endpoint: &Endpoint) -> Profile {
        let profiles = &self.config.profiles;
        let known = profiles.iter().find(|p| p.workspace_id == workspace_id && p.identity == identity);
        let mut profile = known.cloned().unwrap_or_else(|| {
            let taken = |name: &str| profiles.iter().any(|p| p.name == name);
            let unique = if taken(name) { format!("{name} ({workspace_id})") } else { name.to_owned() };
            Profile::new(&unique, workspace_id, identity, None)
        });
        profile.endpoint = Some(endpoint.clone());
        self.config.active = Some(profile.id.clone());
        self.config.insert(profile.clone()).ok();
        profile
    }

    /// Forgets a workspace on this device. The key and the membership stay.
    pub fn forget(&mut self, profile_id: &str, cx: &mut Context<Self>) {
        let current = self.profile.as_ref().is_some_and(|p| p.id == profile_id);
        self.config.remove(profile_id);
        let id = profile_id.to_owned();
        self.edit_config(move |config| drop(config.remove(&id)), cx);
        if current {
            self.close();
            self.profile = None;
            match self.config.profiles.first().cloned() {
                Some(next) => self.open(next, cx),
                None => self.onboard(cx),
            }
        }
        cx.notify();
    }

    fn close(&mut self) {
        (self.opening, self.pump, self.expiry) = (None, None, None);
        // Dropping the last handle closes the socket.
        self.link = None;
        self.identity = None;
        self.endpoint = None;
        self.status = Status::Connecting { error: None };
        self.sending.clear();
        self.notice = None;
        self.announced = PresenceUpdate::default();
    }

    pub(crate) fn attach(&mut self, link: Link, cx: &mut Context<Self>) {
        let mut feed = link.feed();
        self.link = Some(link);
        // A client that is already connected has everything, so the first frame can show it.
        let arrived = feed.arrived();
        self.receive(arrived, cx);
        self.pump = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = feed.next().await {
                let mut batch = vec![first];
                batch.extend(feed.arrived());
                if this.update(cx, |this, cx| this.receive(batch, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    fn receive(&mut self, batch: Vec<Update>, cx: &mut Context<Self>) {
        let mut changed = false;
        for update in batch {
            match update {
                Update::Status(status) => self.set_status(status),
                Update::Event(event) => {
                    changed = true;
                    if event.activity.actor.identity_id != self.me.identity_id {
                        cx.emit(SessionEvent::Live(event));
                    }
                }
                Update::Reset { .. } => {
                    changed = true;
                    cx.emit(SessionEvent::Reset);
                }
                Update::Presence { .. } => {}
            }
        }
        if changed {
            self.settle(cx);
        }
        cx.notify();
    }

    fn set_status(&mut self, status: Status) {
        match &status {
            Status::Ready => {
                if let Some(welcome) = self.link.as_ref().and_then(Link::welcome) {
                    self.me = welcome.identity.actor();
                }
                if matches!(self.phase, Phase::Starting | Phase::Stuck(_)) {
                    self.epoch += 1;
                    self.phase = Phase::Ready;
                }
            }
            Status::Closed { error: Some(error) } if self.phase != Phase::Onboarding => {
                self.phase = Phase::Stuck(self.explain(error));
            }
            _ => {}
        }
        self.status = status;
    }

    /// After every change of the state: tells others what we work on, and wakes up when a claim lapses.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let (state, now) = (self.state(), self.now());
        self.announce(&state, now, cx);
        let tasks = state.tasks.values().filter_map(|t| t.claim.as_ref());
        let reviews = state.reviews.values().filter_map(|r| r.claim.as_ref());
        let next = tasks.chain(reviews).map(|c| c.expires_at).filter(|at| *at > now).min();
        self.expiry = next.map(|at| {
            let wait = Duration::from_millis((at - now) as u64 + 100);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |this, cx| {
                    this.settle(cx);
                    cx.notify();
                })
                .ok();
            })
        });
    }

    fn announce(&mut self, state: &State, now: Millis, cx: &mut Context<Self>) {
        let mine = |t: &&WorkTask| {
            t.active_claim(now).is_some_and(|c| c.holder.principal_id() == self.me.principal_id())
        };
        let working = state.tasks.values().filter(mine).max_by_key(|t| t.claim.as_ref().map(|c| c.claimed_at));
        let presence = PresenceUpdate {
            status: match (self.window_active, &working) {
                (false, _) => PresenceStatus::Idle,
                (true, Some(_)) => PresenceStatus::Working,
                (true, None) => PresenceStatus::Online,
            },
            task_id: working.map(|t| t.id.clone()),
        };
        if presence != self.announced
            && let Some(link) = self.link.clone()
        {
            self.announced = presence.clone();
            cx.spawn(async move |_, _| link.announce(presence).await).detach();
        }
    }

    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.window_active = active;
        if active && matches!(self.status, Status::Offline { .. }) {
            self.retry(cx);
        }
        self.settle(cx);
    }

    /// Timers stand still while the computer sleeps, and the socket is usually gone.
    pub fn woke(&mut self, cx: &mut Context<Self>) {
        if let Some(link) = &self.link {
            link.retry();
        }
        self.settle(cx);
        cx.notify();
    }

    // ------------------------------------------------------------ commands

    /// Commits a command. The caller keeps the operation ID, so that a retry is never applied twice.
    pub fn commit(&mut self, op_id: Id, command: Command, cx: &mut Context<Self>) -> Task<Result<Ack, Error>> {
        let Some(link) = self.link.clone() else { return Task::ready(Err(Error::Closed)) };
        self.sending.insert(op_id.clone(), subject(&command));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = link.command(op_id.clone(), command).await;
            this.update(cx, |this, cx| {
                this.sending.remove(&op_id);
                cx.notify();
            })
            .ok();
            result
        })
    }

    /// Commits a command that has no form of its own. A failure becomes a notice with a retry.
    pub fn act(&mut self, command: Command, done: Option<Notice>, cx: &mut Context<Self>) {
        self.act_with_id(new_id(), command, done, cx);
    }

    fn act_with_id(&mut self, op_id: Id, command: Command, done: Option<Notice>, cx: &mut Context<Self>) {
        let answer = self.commit(op_id.clone(), command.clone(), cx);
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| match result {
                Ok(_) => {
                    if done.is_some() || this.notice.as_ref().is_some_and(|n| n.failed) {
                        this.set_notice(done, cx);
                    }
                }
                Err(error) => {
                    let mut notice = Notice::error(this.explain(&error));
                    if error.is_retryable() {
                        notice = notice.action("Retry", move |this, cx| {
                            this.act_with_id(op_id.clone(), command.clone(), done.clone(), cx);
                        });
                    }
                    this.set_notice(Some(notice), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn query(&self, query: Query, cx: &App) -> Task<Result<QueryResult, Error>> {
        let Some(link) = self.link.clone() else { return Task::ready(Err(Error::Closed)) };
        cx.spawn(async move |_| link.query(query).await)
    }

    pub fn set_notice(&mut self, notice: Option<Notice>, cx: &mut Context<Self>) {
        let passing = notice.as_ref().is_some_and(|n| !n.failed);
        self.notice = notice;
        self.clearing = passing.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(NOTICE_TIME).await;
                this.update(cx, |this, cx| this.set_notice(None, cx)).ok();
            })
        });
        cx.notify();
    }

    pub fn run_notice_action(&mut self, cx: &mut Context<Self>) {
        if let Some((_, run)) = self.notice.take().and_then(|n| n.action) {
            run(self, cx);
        }
        cx.notify();
    }

    pub fn draft(&self, key: &str) -> Option<&String> {
        self.drafts.get(key)
    }

    pub fn set_draft(&mut self, key: String, text: String) {
        if text.trim().is_empty() { drop(self.drafts.remove(&key)) } else { drop(self.drafts.insert(key, text)) }
    }

    // ------------------------------------------------------------ preferences

    pub fn edit_prefs(&mut self, edit: impl FnOnce(&mut Prefs), cx: &mut Context<Self>) {
        let before = self.prefs.clone();
        edit(&mut self.prefs);
        if self.prefs == before {
            return;
        }
        cx.notify();
        // Dragging changes the width many times a second. One write follows the last change.
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_prefs(cx)).ok();
        }));
    }

    fn save_prefs(&mut self, cx: &mut Context<Self>) {
        let prefs = self.prefs.clone();
        self.edit_config(move |config| prefs.put(config), cx);
    }

    /// Writes what the delay above still holds back. For the moment before the app quits.
    pub fn flush(&mut self) {
        if self.saving.take().is_some_and(|task| !task.is_ready())
            && let Some(store) = &self.store
        {
            store.update(|config| {
                self.prefs.put(config);
                Ok(())
            })
            .ok();
        }
    }

    pub fn set_reduced_motion(&mut self, reduced: Option<bool>, cx: &mut Context<Self>) {
        self.config.preferences.reduced_motion = reduced;
        apply_motion(reduced, cx);
        self.edit_config(move |config| config.preferences.reduced_motion = reduced, cx);
        cx.notify();
    }

    /// Applies one change to the shared file, which the CLI may have changed since it was read.
    fn edit_config(&mut self, edit: impl FnOnce(&mut Config) + Send + 'static, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else { return };
        let write = cx.background_spawn(async move {
            store.update(|config| {
                edit(config);
                Ok(())
            })
        });
        cx.spawn(async move |this, cx| {
            if let Err(error) = write.await {
                let notice = Notice::error(format!("Could not save: {error}"));
                this.update(cx, |this, cx| this.set_notice(Some(notice), cx)).ok();
            }
        })
        .detach();
    }
}

// ---------------------------------------------------------------- keys

fn load_key(name: &str) -> Result<PrivateIdentity, StoreError> {
    IdentityStore::open()?.load(&name.parse()?)
}

fn create_key() -> Result<(String, PrivateIdentity), StoreError> {
    let store = IdentityStore::open()?;
    for name in IDENTITY_NAMES {
        let key = match store.create(&name.parse()?, ActorKind::Human) {
            Err(StoreError::ProfileExists(name)) => store.load(&name)?,
            other => other?,
        };
        if key.kind() == ActorKind::Human {
            return Ok((name.to_owned(), key));
        }
    }
    Err(StoreError::ProfileExists(IDENTITY_NAMES[1].parse()?))
}

/// Only this user can read the file. The save dialog has already asked whether to replace an old one.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let temporary = path.with_extension("part");
    std::fs::remove_file(&temporary).ok();
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
    writeln!(file, "{text}")?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

fn apply_motion(reduced: Option<bool>, cx: &mut App) {
    let preference = match reduced {
        None => MotionPreference::System,
        Some(true) => MotionPreference::Reduced,
        Some(false) => MotionPreference::Full,
    };
    war_motion::set_preference(preference, cx);
}

// ---------------------------------------------------------------- words

pub fn member_name(state: &State, id: &str) -> SharedString {
    match state.members.get(id) {
        Some(member) => member.name.clone().into(),
        None => format!("{}…", id.get(..8).unwrap_or(id)).into(),
    }
}

/// `Alex`, or `Alex/scout` for one of Alex's agents.
pub fn target_name(state: &State, target: &Target) -> SharedString {
    let member = member_name(state, &target.member_id);
    let agent = target.identity_id.as_ref().and_then(|id| state.identities.get(id));
    match agent.filter(|i| i.kind == ActorKind::Agent) {
        Some(agent) => format!("{member}/{}", agent.label).into(),
        None => member,
    }
}

pub fn actor_name(state: &State, actor: &Actor) -> SharedString {
    target_name(state, &actor.as_target())
}

/// The record that a command is about, to show that it is on its way.
fn subject(command: &Command) -> Id {
    use Command as C;
    match command {
        C::UpdateTask { task_id, .. }
        | C::MoveTask { task_id, .. }
        | C::AssignTask { task_id, .. }
        | C::ClaimTask { task_id, .. }
        | C::RenewClaim { task_id, .. }
        | C::ReleaseClaim { task_id }
        | C::CompleteTask { task_id, .. }
        | C::CancelTask { task_id, .. }
        | C::ReopenTask { task_id }
        | C::SubmitWork { task_id, .. }
        | C::AskQuestion { task_id, .. }
        | C::AddComment { task_id, .. } => task_id.clone(),
        C::ClaimReview { review_id, .. }
        | C::RenewReview { review_id, .. }
        | C::ReleaseReview { review_id }
        | C::SubmitReview { review_id, .. }
        | C::WithdrawReview { review_id } => review_id.clone(),
        C::AnswerQuestion { question_id, .. } | C::WithdrawQuestion { question_id } => question_id.clone(),
        C::UpdateProject { project_id, .. } => project_id.clone(),
        C::RevokeInvite { invite_id } => invite_id.clone(),
        C::RenameMember { member_id, .. } | C::SetMemberRole { member_id, .. } | C::RevokeMember { member_id } => {
            member_id.clone()
        }
        C::UpdateAgent { identity_id, .. } | C::RevokeIdentity { identity_id } => identity_id.clone(),
        _ => Id::new(),
    }
}

/// Server messages name people by ID and times in milliseconds. People do not.
pub fn readable(state: &State, message: &str) -> SharedString {
    let word = |word: &str| -> String {
        if let Some(member) = state.members.get(word) {
            return member.name.clone();
        }
        if let Some(identity) = state.identities.get(word) {
            return actor_name(state, &identity.actor()).to_string();
        }
        match word.parse::<i64>() {
            Ok(ms) if word.len() == 13 => time::short(ms),
            _ => word.to_owned(),
        }
    };
    sentence(&message.split(' ').map(word).collect::<Vec<_>>().join(" "))
}

/// Starts with a capital and ends with a full stop.
pub fn sentence(text: &str) -> SharedString {
    let mut chars = text.trim().chars();
    let Some(first) = chars.next() else { return SharedString::default() };
    let mut out: String = first.to_uppercase().chain(chars).collect();
    if !out.ends_with(['.', '!', '?', '…']) {
        out.push('.');
    }
    out.into()
}

pub fn status_word(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Open => "Open",
        TaskStatus::InProgress => "In progress",
        TaskStatus::InReview => "In review",
        TaskStatus::Done => "Done",
        TaskStatus::Cancelled => "Cancelled",
    }
}
