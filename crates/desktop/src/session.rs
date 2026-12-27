//! The connection to one workspace, and what every view shares. It outlives the window, because the menu bar
//! item keeps counting after the window is closed.
//!
//! Sockets, signing and the Keychain never run on the UI thread. This entity only awaits their answers.

mod feedback;
mod files;
#[cfg(all(test, feature = "live-test"))]
mod live_test;
#[cfg(all(test, feature = "demo"))]
mod switch_test;

use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{self, Write as _},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    pin::pin,
    rc::Rc,
    sync::{Arc, Mutex, PoisonError, mpsc},
    task::{Context as TaskContext, Poll, Waker},
    time::Duration,
};

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Task};
use serde::{Deserialize, Serialize};
use tokio::{runtime::Handle, sync::watch};
use war_client::{
    Ack, Client, Config, ConfigStore, ConnectOptions, Endpoint, Error, Profile, Start,
};
use war_client::{Status, TlsReport, Update, Updates, new_id};
use war_core::{
    Actor, ActorKind, Command, DomainError, ErrorCode, Event, Id, Millis, Op, SignedInvitation,
    State, Target, Task as WorkTask, TaskStatus,
};
use war_identity::{IdentityStore, PrivateIdentity, StoreError};
use war_protocol::{PresenceEntry, PresenceStatus, PresenceUpdate, Query, QueryResult, Welcome};
use war_ui::Presence;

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
        std::iter::from_fn(|| ready(self.next()).flatten())
            .take(MAX_BATCH)
            .collect()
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
    /// A visible change by someone else. Renewals, receipts and heartbeats stay silent.
    Live(Arc<Event>),
    /// The state was replaced. Anything read through queries is stale.
    Reset,
    /// Asks the window to show a task.
    Show(Id),
}

type NoticeAction = (
    SharedString,
    Rc<dyn Fn(&mut Session, &mut Context<Session>)>,
);

/// One line at the bottom of the window. The next one replaces it.
#[derive(Clone)]
pub struct Notice {
    pub text: SharedString,
    pub failed: bool,
    pub action: Option<NoticeAction>,
}

impl Notice {
    pub fn info(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            failed: false,
            action: None,
        }
    }
    pub fn error(text: impl Into<SharedString>) -> Self {
        Self {
            failed: true,
            ..Self::info(text)
        }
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
    /// Just a sequence per local profile. No task or participant data goes to disk.
    seen: std::collections::BTreeMap<String, i64>,
    pub audio: crate::audio::AudioSettings,
    pub list_width: f32,
    /// x, y, width, height
    pub bounds: Option<[f32; 4]>,
    pub menu_bar: bool,
    /// Somebody let War Room look for updates in Downloads, so that macOS does not ask when it looks by itself.
    pub downloads: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            seen: Default::default(),
            audio: crate::audio::AudioSettings::default(),
            list_width: 440.,
            bounds: None,
            menu_bar: true,
            downloads: false,
        }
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
    Join {
        op_id: Id,
        invitation: Box<SignedInvitation>,
        /// The key inside an invitation link.
        link_key: Option<Arc<PrivateIdentity>>,
    },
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

/// One key in one workspace on one server. Unsent text and late answers belong to it, and to no other.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scope {
    profile: Option<Id>,
    workspace: Option<Id>,
    endpoint: Option<String>,
    identity: Option<Id>,
}

/// The keys of the drafts that a form consists of.
pub type Form = [String; 2];

/// What became of a form. `true` if its text has changed since it was sent, so that it is still a draft.
pub type Answer = Result<(Arc<Event>, bool), Error>;

/// Has a value as soon as there is an answer. Closed without one if another workspace is open by then.
pub type Answers = watch::Receiver<Option<Answer>>;

/// A form that was sent. It stays until it is known what became of it, whatever is open meanwhile.
struct Sent {
    /// To send it again is to repeat this operation, which is never applied twice.
    op_id: Id,
    command: Command,
    /// The drafts as they were sent.
    texts: [Option<String>; 2],
    /// An answer was lost. Only the same operation again can tell whether it was committed.
    unsure: bool,
    /// For everyone who waits. `None` if no answer is on its way.
    answer: Option<watch::Sender<Option<Answer>>>,
}

/// A change to the shared file.
type Edit = Box<dyn FnOnce(&mut Config) + Send>;

pub struct Session {
    runtime: Handle,
    /// `None` keeps everything in memory, for the demo and for tests.
    store: Option<ConfigStore>,
    #[cfg(all(test, feature = "demo"))]
    pub(crate) keychain_unavailable: bool,
    config: Config,
    /// Changes on their way to the file. Until they are there, memory is newer.
    writing: usize,
    edits: mpsc::Sender<Edit>,
    /// Whoever writes holds this until the file has the changes, so that they arrive in order.
    waiting: Arc<Mutex<mpsc::Receiver<Edit>>>,
    pub prefs: Prefs,

    phase: Phase,
    destination: Option<war_client::Destination>,
    /// An opened invitation link, until the form takes it. Private, so it is never logged or saved.
    invitation: Option<String>,
    /// Only this request may replace the clipboard in the current session.
    pub(crate) copying_invite: Option<Id>,
    /// Counts workspaces opened since the start, so that views know when to begin again.
    epoch: usize,
    link: Option<Link>,
    status: Status,
    profile: Option<Profile>,
    endpoint: Option<Endpoint>,
    identity: Option<Arc<PrivateIdentity>>,
    me: Actor,

    /// Whatever is on its way holds a clone until there is an answer, also after another workspace was opened.
    flying: Arc<()>,
    /// Open setup and settings forms keep a token after an edit. Their values stay in the form.
    editing: Arc<()>,
    notice: Option<Notice>,
    /// Unsent text, by where and what it was written for. Only in memory.
    drafts: HashMap<Scope, HashMap<String, String>>,
    /// Forms on their way, and those without a clear answer, by where and what they were written for.
    sent: HashMap<(Scope, Form), Sent>,
    /// Everyone with an open connection, this device included, by `principal_id`. Empty while we are offline.
    here: HashMap<Id, Person>,
    window_active: bool,
    announced: PresenceUpdate,
    focused_objective: Option<Id>,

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
        let (edits, waiting) = mpsc::channel();
        Self {
            runtime,
            store,
            #[cfg(all(test, feature = "demo"))]
            keychain_unavailable: false,
            config: Config::default(),
            writing: 0,
            edits,
            waiting: Arc::new(Mutex::new(waiting)),
            prefs: Prefs::default(),
            phase: Phase::Starting,
            destination: None,
            invitation: None,
            epoch: 0,
            link: None,
            status: Status::Connecting { error: None },
            profile: None,
            endpoint: None,
            identity: None,
            me: Actor {
                member_id: Id::new(),
                identity_id: Id::new(),
                kind: ActorKind::Human,
            },
            flying: Arc::default(),
            editing: Arc::default(),
            notice: None,
            copying_invite: None,
            drafts: HashMap::new(),
            sent: HashMap::new(),
            here: HashMap::new(),
            window_active: true,
            announced: PresenceUpdate::default(),
            focused_objective: None,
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
    pub fn location(&self, destination: war_client::Destination) -> Option<war_client::Location> {
        let active = self.profile.as_ref();
        let endpoint = self.endpoint.clone().or_else(|| {
            #[cfg(feature = "demo")]
            if self.demo().is_some() {
                return Endpoint::parse("wss://demo.invalid").ok();
            }
            self.config.endpoint(Some(active?)).ok()
        })?;
        let state = self.state();
        let workspace = state
            .workspace
            .as_ref()
            .map(|w| &w.id)
            .or_else(|| active.map(|p| &p.workspace_id))?;
        Some(war_client::Location::new(&endpoint, workspace, destination))
    }

    pub fn take_destination(&mut self) -> Option<war_client::Destination> {
        self.destination.take()
    }

    pub fn navigate(&mut self, destination: war_client::Destination, cx: &mut Context<Self>) {
        if Arc::strong_count(&self.editing) > 1 {
            return self.set_notice(
                Some(Notice::info("Finish editing before opening a link.")),
                cx,
            );
        }
        self.destination = Some(destination);
        cx.notify();
    }

    /// External links can only address an existing membership. A different workspace
    /// always requires a click, and the link can never supply a key or a new server.
    pub fn open_location(&mut self, link: war_client::Location, cx: &mut Context<Self>) {
        if self.location(link.destination.clone()).as_ref() == Some(&link) {
            return self.navigate(link.destination, cx);
        }
        let saved = self.profiles().iter().find(|p| {
            self.profile
                .as_ref()
                .is_some_and(|current| current.identity == p.identity)
                && self
                    .config
                    .endpoint(Some(p))
                    .is_ok_and(|e| link.matches(&e, &p.workspace_id))
        });
        let Some(profile) = saved.cloned() else {
            return self.set_notice(
                Some(Notice::error(
                    "This link is for a workspace you haven’t opened with this identity.",
                )),
                cx,
            );
        };
        let notice = Notice::info(format!("Open this link in {}?", profile.name)).action(
            "Open",
            move |session, cx| {
                if Arc::strong_count(&session.editing) > 1 {
                    return session.set_notice(
                        Some(Notice::info("Finish editing before switching workspaces.")),
                        cx,
                    );
                }
                if session.profiles().contains(&profile)
                    && session
                        .config
                        .endpoint(Some(&profile))
                        .is_ok_and(|e| link.matches(&e, &profile.workspace_id))
                {
                    session.open(profile.clone(), cx);
                    session.navigate(link.destination.clone(), cx);
                } else {
                    session.set_notice(
                        Some(Notice::error("That workspace is no longer available.")),
                        cx,
                    );
                }
            },
        );
        self.set_notice(Some(notice), cx);
    }

    /// Shows who invites and to what. Nothing connects before the user joins.
    pub fn open_invitation(&mut self, link: String, cx: &mut Context<Self>) {
        if self.phase != Phase::Onboarding && Arc::strong_count(&self.editing) > 1 {
            return self.set_notice(
                Some(Notice::info("Finish editing before opening a link.")),
                cx,
            );
        }
        self.invitation = Some(link);
        self.onboard(cx);
    }

    pub fn take_invitation(&mut self) -> Option<String> {
        self.invitation.take()
    }

    pub fn identity(&self) -> Option<&Arc<PrivateIdentity>> {
        self.identity.as_ref()
    }
    pub fn tls(&self) -> Option<TlsReport> {
        self.link.as_ref().and_then(Link::tls)
    }
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }
    /// The open connection. Every other one has another ID, also to the same workspace.
    pub fn connection(&self) -> Option<Id> {
        let link = self.link.as_ref().filter(|_| self.is_online())?;
        Some(link.welcome()?.session_id.clone())
    }
    /// The connection that can fetch a release. The server gives one only to people.
    pub fn release_client(&self) -> Option<(Handle, Client)> {
        match &self.link {
            Some(Link::Live(client)) if self.is_online() && self.me.kind == ActorKind::Human => {
                Some((self.runtime.clone(), client.clone()))
            }
            _ => None,
        }
    }
    /// Something is on its way to a server, from any workspace.
    pub fn is_busy(&self) -> bool {
        Arc::strong_count(&self.flying) > 1 || self.sent.values().any(|s| s.answer.is_some())
    }
    pub fn protect_form(&self) -> Arc<()> {
        self.editing.clone()
    }
    /// A relaunch would lose a draft, an edited form or a send without confirmation.
    pub fn has_unsent(&self) -> bool {
        Arc::strong_count(&self.editing) > 1
            || self.sent.values().any(|s| s.unsure)
            || self.drafts.values().any(|d| !d.is_empty())
    }
    #[cfg(feature = "demo")]
    pub fn demo(&self) -> Option<&crate::demo::Server> {
        match &self.link {
            Some(Link::Demo(server)) => Some(server),
            _ => None,
        }
    }

    /// Another workspace to switch to, on a server that does not answer.
    #[cfg(all(test, feature = "demo"))]
    pub fn add_profile(&mut self, name: &str) {
        let nowhere = Endpoint::parse("wss://127.0.0.1:9").ok();
        let profile = Profile::new(name, name, "demo", nowhere);
        self.config.insert(profile).unwrap();
    }

    /// Nothing is written anywhere, as in the demo.
    pub fn is_in_memory(&self) -> bool {
        self.store.is_none()
    }

    /// Everyone else who is connected, busiest first. One entry each, however many devices they use.
    pub fn people(&self) -> Vec<&Person> {
        let me = self.me.principal_id();
        let others = self.here.values().filter(|p| p.actor.principal_id() != me);
        let mut people: Vec<_> = others.collect();
        people.sort_by_key(|p| (rank(p.status), p.actor.principal_id()));
        people
    }

    /// How a member or an agent is here, by their `principal_id`. A lookup, so every row can ask.
    pub fn presence(&self, id: &str) -> Presence {
        match self.here.get(id).map(|person| person.status) {
            Some(PresenceStatus::Working) => Presence::Active,
            Some(PresenceStatus::Online) => Presence::Online,
            Some(PresenceStatus::Idle) => Presence::Away,
            None => Presence::Offline,
        }
    }

    /// Finds out who is here. Of several devices of one person, the busiest counts.
    fn look_around(&mut self) {
        self.here.clear();
        // Without a connection nobody knows.
        let Some(link) = self.link.as_ref().filter(|_| self.is_online()) else {
            return;
        };
        // The server names only the other connections.
        let me = Person {
            actor: self.me.clone(),
            status: PresenceStatus::Online,
            task_id: None,
        };
        let others = link.presence().into_iter().map(|entry| Person {
            actor: entry.actor,
            status: entry.status,
            task_id: entry.task_id,
        });
        for person in std::iter::once(me).chain(others) {
            let id = person.actor.principal_id();
            let known = self.here.get(id);
            if known.is_none_or(|known| rank(person.status) < rank(known.status)) {
                self.here.insert(id.to_owned(), person);
            }
        }
    }

    /// `You`, or a name.
    pub fn who(&self, state: &State, actor: &Actor) -> SharedString {
        if actor.principal_id() == self.me.principal_id() {
            "You".into()
        } else {
            actor_name(state, actor)
        }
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
            Error::Server(DomainError {
                code: ErrorCode::Revoked,
                ..
            }) => "This key no longer has access to the workspace.".into(),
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
                self.prefs = own
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default();
                self.config = config;
            }
            Err(error) => self.phase = Phase::Stuck(error.to_string().into()),
        }
    }

    /// Finds the workspaces that the CLI has added since. It reads one small local file, and leaves the open
    /// workspace alone, listed there or not.
    pub fn refresh_profiles(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.as_ref().filter(|_| self.writing == 0) else {
            return;
        };
        match store.load() {
            Ok(config) => {
                self.config.profiles = config.profiles;
                self.config.preferences.endpoint = config.preferences.endpoint;
                if let Some(open) = &self.profile
                    && !self.config.profiles.iter().any(|p| p.id == open.id)
                {
                    self.config.profiles.push(open.clone());
                }
                cx.notify();
            }
            Err(error) => {
                let notice = Notice::error(format!("Could not look for new workspaces: {error}"));
                self.set_notice(Some(notice), cx);
            }
        }
    }

    /// Opens the selected workspace, or asks for one.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        self.load();
        if let Phase::Stuck(_) = self.phase
            && self.config.profiles.is_empty()
        {
            return cx.notify();
        }
        let profiles = &self.config.profiles;
        let active = profiles
            .iter()
            .find(|p| Some(&p.id) == self.config.active.as_ref());
        match active.or(profiles.first()).cloned() {
            Some(profile) => self.open(profile, cx),
            None => self.onboard(cx),
        }
    }

    /// Opens a workspace, and closes the one before.
    pub fn open(&mut self, profile: Profile, cx: &mut Context<Self>) {
        self.bookmark(cx);
        self.close();
        self.phase = Phase::Starting;
        self.profile = Some(profile.clone());
        self.config.active = Some(profile.id.clone());
        let endpoint = self.config.endpoint(Some(&profile));
        let id = profile.id.clone();
        self.edit_config(
            move |config| {
                // The CLI may have removed it since. An ID without a profile would leave the CLI with none.
                if config.profiles.iter().any(|p| p.id == id) {
                    config.active = Some(id);
                }
            },
            cx,
        );
        cx.notify();
        self.opening = Some(cx.spawn(async move |this, cx| {
            let name = profile.identity.clone();
            let identity = cx.background_spawn(async move { load_key(&name) }).await;
            this.update(cx, |this, cx| {
                let opened = identity.map_err(key_message).and_then(|identity| {
                    let endpoint = endpoint.map_err(|e| e.to_string())?;
                    this.identity = Some(identity.clone());
                    this.endpoint = Some(endpoint.clone());
                    let _runtime = this.runtime.enter();
                    Client::open(ConnectOptions::new(
                        endpoint,
                        profile.workspace_id,
                        identity,
                    ))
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
                // A link opened at launch can come before the workspace.
                _ if self
                    .link
                    .as_ref()
                    .is_some_and(|link| link.welcome().is_none()) =>
                {
                    Phase::Starting
                }
                _ => Phase::Ready,
            };
            cx.notify();
        }
    }

    /// This device's key, made on first use. The OS may ask the user to unlock the Keychain.
    pub fn make_key(&self, cx: &App) -> Task<Result<(String, Arc<PrivateIdentity>), SharedString>> {
        #[cfg(all(test, feature = "demo"))]
        if self.keychain_unavailable {
            return Task::ready(Err(
                key_message(StoreError::Unavailable(String::new())).into()
            ));
        }
        let in_memory = self.store.is_none();
        let known = self
            .profile
            .as_ref()
            .map(|p| p.identity.clone())
            .zip(self.identity.clone());
        cx.background_spawn(async move {
            if let Some(known) = known {
                return Ok(known);
            }
            let made = if in_memory {
                PrivateIdentity::ephemeral(ActorKind::Human).map(|key| ("demo".to_owned(), key))
            } else {
                create_key()
            };
            made.map(|(name, key)| (name, Arc::new(key)))
                .map_err(|e| sentence(&key_message(e)))
        })
    }

    /// Writes this device's key to a new file, encrypted with the password.
    pub fn export_recovery(
        &self,
        password: String,
        path: PathBuf,
        cx: &App,
    ) -> Task<Result<(), SharedString>> {
        let name = self
            .store
            .as_ref()
            .and(self.profile.as_ref())
            .map(|p| p.identity.clone());
        let Some(name) = name else {
            return Task::ready(Err("The demo has no key to keep.".into()));
        };
        cx.background_spawn(async move {
            let code = name
                .parse()
                .and_then(|name| IdentityStore::open()?.export_recovery(&name, &password));
            let code = code.map_err(|error| sentence(&error.to_string()))?;
            write_private(&path, &code)
                .map_err(|error| sentence(&format!("could not write the file: {error}")))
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
                (
                    id,
                    Start::CreateWorkspace {
                        op_id,
                        workspace_name,
                        member_name,
                        device_label,
                        restore: false,
                    },
                )
            }
            Entry::Join {
                op_id,
                invitation,
                link_key,
            } => {
                let id = invitation.invitation.workspace_id.clone();
                (
                    id,
                    Start::JoinWorkspace {
                        op_id,
                        invitation,
                        link_key,
                        member_name,
                        device_label,
                    },
                )
            }
            Entry::Open { id } => (id, Start::Authenticate),
        };
        let mut options =
            ConnectOptions::new(endpoint.clone(), workspace_id.clone(), identity.clone());
        // An earlier attempt can have succeeded without this device hearing about it. Then signing in is enough.
        let again = options.clone();
        options.start = start;
        let connecting = self.runtime.spawn(async move {
            match Client::connect(options).await {
                Err(error)
                    if matches!(
                        error.code(),
                        Some(ErrorCode::WorkspaceExists | ErrorCode::AlreadyMember)
                    ) =>
                {
                    Client::connect(again).await.map_err(|_| error)
                }
                first => first,
            }
        });
        let flying = self.flying.clone();
        cx.spawn(async move |this, cx| {
            let _flying = flying;
            let client = match connecting.await {
                Ok(Ok(client)) => client,
                Ok(Err(error)) => {
                    return Err(this
                        .read_with(cx, |this, _| this.explain(&error))
                        .unwrap_or_else(|_| error.to_string().into()));
                }
                Err(_) => return Err("The connection task stopped. Try again.".into()),
            };
            let name = client
                .welcome()
                .map(|w| w.workspace.name.clone())
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                // The CLI may have added this workspace, or taken its name.
                this.refresh_profiles(cx);
                let profile = this.remember(&name, &workspace_id, &key_name, &endpoint);
                let saved = profile.clone();
                this.edit_config(
                    move |config| {
                        let id = saved.id.clone();
                        if config.insert(saved).is_ok() {
                            config.active = Some(id);
                        }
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
            Entry::Create { id, name } => crate::demo::Server::found(
                &id,
                identity.public(),
                &name,
                &member_name,
                &device_label,
            ),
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
    pub fn start_demo(
        &mut self,
        identity: Arc<PrivateIdentity>,
        server: crate::demo::Server,
        cx: &mut Context<Self>,
    ) {
        self.identity = Some(identity);
        self.attach(Link::Demo(server), cx);
    }

    /// Adds the workspace to the profiles in memory. One profile per workspace and key, with a unique name.
    fn remember(
        &mut self,
        name: &str,
        workspace_id: &str,
        identity: &str,
        endpoint: &Endpoint,
    ) -> Profile {
        let profiles = &self.config.profiles;
        let known = profiles
            .iter()
            .find(|p| p.workspace_id == workspace_id && p.identity == identity);
        let mut profile = known.cloned().unwrap_or_else(|| {
            let taken = |name: &str| profiles.iter().any(|p| p.name == name);
            let unique = if taken(name) {
                format!("{name} ({workspace_id})")
            } else {
                name.to_owned()
            };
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
        self.edit_prefs(
            |p| {
                p.seen.remove(profile_id);
            },
            cx,
        );
        self.drafts
            .retain(|scope, _| scope.profile.as_deref() != Some(profile_id));
        self.sent
            .retain(|(scope, _), _| scope.profile.as_deref() != Some(profile_id));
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
        self.destination = None;
        (self.opening, self.pump, self.expiry) = (None, None, None);
        // Dropping the last handle closes the socket.
        self.link = None;
        self.identity = None;
        self.endpoint = None;
        self.status = Status::Connecting { error: None };
        self.here.clear();
        self.notice = None;
        self.copying_invite = None;
        self.announced = PresenceUpdate::default();
        self.focused_objective = None;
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
        // A replay, a replacement snapshot and the initial roster are silent.
        let live = self.is_online()
            && !batch
                .iter()
                .any(|u| matches!(u, Update::Reset { .. } | Update::Status(_)));
        for update in batch {
            match update {
                Update::Status(status) => self.set_status(status),
                Update::Event(event) => {
                    changed = true;
                    if live && let Some(cue) = feedback::cue(&event, &self.me) {
                        crate::audio::play(cue, cx);
                    }
                    if live
                        && !event.activity.kind.is_noise()
                        && event.activity.actor.identity_id != self.me.identity_id
                    {
                        cx.emit(SessionEvent::Live(event));
                    }
                }
                Update::Reset { .. } => {
                    changed = true;
                    cx.emit(SessionEvent::Reset);
                }
                Update::Presence {
                    entry: Some(person),
                    ..
                } if live
                    && person.actor.principal_id() != self.me.principal_id()
                    && !self.here.contains_key(person.actor.principal_id()) =>
                {
                    crate::audio::play(crate::audio::Cue::Arrival, cx);
                }
                Update::Presence { .. } => {}
            }
        }
        // After every batch: a new connection and a reset also replace who is here, without a word for each of them.
        self.look_around();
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
        let next = tasks
            .chain(reviews)
            .map(|c| c.expires_at)
            .filter(|at| *at > now)
            .min();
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
            t.active_claim(now)
                .is_some_and(|c| c.holder.principal_id() == self.me.principal_id())
        };
        let working = state
            .tasks
            .values()
            .filter(mine)
            .max_by_key(|t| t.claim.as_ref().map(|c| c.claimed_at));
        let presence = PresenceUpdate {
            objective_id: self
                .focused_objective
                .as_ref()
                .filter(|id| self.window_active && state.strategy.objectives.contains_key(*id))
                .cloned(),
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
            cx.spawn(async move |_, _| link.announce(presence).await)
                .detach();
        }
    }

    pub fn focus_objective(&mut self, id: Option<Id>, cx: &mut Context<Self>) {
        if self.focused_objective != id {
            self.focused_objective = id;
            self.announce(&self.state(), self.now(), cx);
        }
    }

    pub fn objective_viewers(&self) -> Vec<(Id, Actor)> {
        if !self.is_online() {
            return Vec::new();
        }
        let mut seen = std::collections::BTreeSet::new();
        self.link
            .iter()
            .flat_map(Link::presence)
            .filter(|p| {
                p.status != PresenceStatus::Idle && p.actor.principal_id() != self.me.principal_id()
            })
            .filter_map(|p| Some((p.objective_id?, p.actor)))
            .filter(|(id, a)| seen.insert((id.clone(), a.principal_id().to_owned())))
            .collect()
    }

    pub fn since_last_visit(&self, state: &State) -> Option<i64> {
        let seq = *self.prefs.seen.get(&self.profile()?.id)?;
        (0..=state.seq).contains(&seq).then_some(seq)
    }

    fn cursor(&self) -> Option<(String, i64)> {
        if !self.window_active || !matches!(self.phase, Phase::Ready) {
            return None;
        }
        let id = &self.profile()?.id;
        let seq = self.link.as_ref()?.state().seq;
        (self.prefs.seen.get(id) != Some(&seq)).then(|| (id.clone(), seq))
    }

    fn bookmark(&mut self, cx: &mut Context<Self>) {
        if let Some((profile, seq)) = self.cursor() {
            self.edit_prefs(
                |p| {
                    p.seen.insert(profile, seq);
                },
                cx,
            );
        }
    }

    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if !active {
            self.bookmark(cx);
        }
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
    pub fn commit(
        &mut self,
        op_id: Id,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Task<Result<Ack, Error>> {
        let Some(link) = self.link.clone() else {
            return Task::ready(Err(Error::Closed));
        };
        let flying = self.flying.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = link.command(op_id, command).await;
            drop(flying);
            this.update(cx, |_, cx| {
                cx.notify();
            })
            .ok();
            result
        })
    }

    /// Sends a form that was written in `scope`, and goes on whether or not anybody waits for the answer. The drafts
    /// are gone once it is committed, unless they have changed. A form without a clear answer is sent again as it was.
    pub fn submit(
        &mut self,
        scope: &Scope,
        form: Form,
        command: Command,
        cx: &mut Context<Self>,
    ) -> Answers {
        // The link below leads to the workspace that is open now, and to no other.
        if *scope != self.scope() {
            return watch::channel(Some(Err(Error::Closed))).1;
        }
        if let Some(answer) = self.answer(&form) {
            return answer;
        }
        let texts = form.each_ref().map(|key| self.draft(key).cloned());
        let key = (scope.clone(), form);
        let mut sent = self.sent.remove(&key).unwrap_or_else(|| Sent {
            op_id: new_id(),
            command,
            texts,
            unsure: false,
            answer: None,
        });
        let (sender, answers) = watch::channel(None);
        sent.answer = Some(sender);
        let op_id = sent.op_id.clone();
        let result = self.commit(op_id.clone(), sent.command.clone(), cx);
        self.sent.insert(key.clone(), sent);
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |this, cx| this.answered(key, &op_id, result, cx))
                .ok();
        })
        .detach();
        answers
    }

    /// The answer to a form that is still on its way.
    pub fn answer(&self, form: &Form) -> Option<Answers> {
        let sent = self.sent.get(&(self.scope(), form.clone()))?;
        sent.answer.as_ref().map(watch::Sender::subscribe)
    }

    /// What was sent without a clear answer. [`Session::submit`] repeats it to find out.
    pub fn unsure(&self, form: &Form) -> Option<&Command> {
        let sent = self.sent.get(&(self.scope(), form.clone()))?;
        sent.unsure.then_some(&sent.command)
    }

    fn answered(
        &mut self,
        key: (Scope, Form),
        op_id: &str,
        result: Result<Ack, Error>,
        cx: &mut Context<Self>,
    ) {
        // A forgotten profile can be imported again while its old connection is closing.
        let std::collections::hash_map::Entry::Occupied(entry) = self.sent.entry(key.clone())
        else {
            return;
        };
        if entry.get().op_id != op_id {
            return;
        }
        let mut sent = entry.remove();
        let waiting = sent.answer.take();
        let (scope, form) = &key;
        let answer = result.map(|ack| {
            let mut changed = false;
            if let Some(drafts) = self.drafts.get_mut(scope) {
                let mut texts = form.iter().zip(&sent.texts);
                changed = texts.any(|(key, text)| drafts.get(key) != text.as_ref());
                if !changed {
                    form.iter().for_each(|key| drop(drafts.remove(key)));
                }
            }
            (ack.event, changed)
        });
        if let Err(error) = &answer {
            let lost = matches!(error, Error::OutcomeUnknown { .. });
            // That a retry did not get through says nothing about the attempt before.
            sent.unsure = lost || sent.unsure && !is_verdict(error);
            if sent.unsure {
                self.sent.insert(key.clone(), sent);
            }
        }
        // Another workspace is open now, and this is not about it.
        if *scope != self.scope() {
            return;
        }
        if let Some(waiting) = waiting.filter(|w| w.receiver_count() > 0) {
            waiting.send(Some(answer)).ok();
            return;
        }
        // The form was closed meanwhile.
        let notice = match answer {
            Ok(_) => Notice::info("Sent."),
            Err(error) => {
                // No retry from here: an open form would not hear of it, and could be sent a second time.
                Notice::error(match self.unsure(form) {
                    Some(_) => "Sent, but not confirmed. Open the form again and retry.".into(),
                    None => self.explain(&error),
                })
            }
        };
        self.set_notice(Some(notice), cx);
    }

    /// Commits a command that has no form of its own. A failure becomes a notice with a retry.
    pub fn act(&mut self, command: Command, done: Option<Notice>, cx: &mut Context<Self>) {
        self.act_with_id(new_id(), command, done, cx);
    }

    fn act_with_id(
        &mut self,
        op_id: Id,
        command: Command,
        done: Option<Notice>,
        cx: &mut Context<Self>,
    ) {
        let scope = self.scope();
        let answer = self.commit(op_id.clone(), command.clone(), cx);
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| match result {
                // Another workspace is open now. A retry there would commit this to it.
                _ if this.scope() != scope => {}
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
        let Some(link) = self.link.clone() else {
            return Task::ready(Err(Error::Closed));
        };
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

    pub fn scope(&self) -> Scope {
        Scope {
            profile: self.profile.as_ref().map(|p| p.id.clone()),
            workspace: self.profile.as_ref().map(|p| p.workspace_id.clone()),
            endpoint: self.endpoint.as_ref().map(|e| e.as_str().to_owned()),
            identity: self.identity.as_ref().map(|key| key.public().id.clone()),
        }
    }

    pub fn draft(&self, key: &str) -> Option<&String> {
        self.drafts.get(&self.scope())?.get(key)
    }

    pub fn set_draft(&mut self, key: String, text: String) {
        let drafts = self.drafts.entry(self.scope()).or_default();
        if text.trim().is_empty() {
            drop(drafts.remove(&key))
        } else {
            drop(drafts.insert(key, text))
        }
    }

    // ------------------------------------------------------------ preferences

    pub fn edit_prefs(&mut self, edit: impl FnOnce(&mut Prefs), cx: &mut Context<Self>) {
        let before = self.prefs.clone();
        edit(&mut self.prefs);
        if self.prefs.audio != before.audio {
            crate::audio::configure(self.prefs.audio.clone(), cx);
        }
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

    /// Writes what the delay above still holds back, and whatever else waits. For the moment before the app quits.
    pub fn flush(&mut self) {
        let Some(store) = &self.store else { return };
        let mut dirty = self.saving.take().is_some_and(|task| !task.is_ready());
        if let Some((profile, seq)) = self.cursor() {
            self.prefs.seen.insert(profile, seq);
            dirty = true;
        }
        if dirty {
            let prefs = self.prefs.clone();
            self.edits
                .send(Box::new(move |config| prefs.put(config)))
                .ok();
        }
        write_edits(store, &self.waiting).ok();
    }

    /// Applies one change to the shared file, which the CLI may have changed since it was read. Changes arrive there
    /// in the order of the calls.
    fn edit_config(
        &mut self,
        edit: impl FnOnce(&mut Config) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        self.writing += 1;
        self.edits.send(Box::new(edit)).ok();
        let waiting = self.waiting.clone();
        let write = cx.background_spawn(async move { write_edits(&store, &waiting) });
        cx.spawn(async move |this, cx| {
            let written = write.await;
            this.update(cx, |this, cx| {
                this.writing -= 1;
                if let Err(error) = written {
                    let notice = Notice::error(format!("Could not save: {error}"));
                    this.set_notice(Some(notice), cx);
                }
            })
            .ok();
        })
        .detach();
    }
}

/// Writes every change that waits, in order. Who comes second waits for the first, and may find nothing left to do.
fn write_edits(store: &ConfigStore, waiting: &Mutex<mpsc::Receiver<Edit>>) -> Result<(), Error> {
    let waiting = waiting.lock().unwrap_or_else(PoisonError::into_inner);
    let mut edits = waiting.try_iter().peekable();
    if edits.peek().is_none() {
        return Ok(());
    }
    store.update(|config| {
        edits.for_each(|edit| edit(config));
        Ok(())
    })
}

/// Whether the server has judged the operation itself. It looks for an earlier one with the same ID first, so there
/// is none. The other errors are about the connection, the key or the moment.
fn is_verdict(error: &Error) -> bool {
    use ErrorCode as C;
    !error.is_retryable()
        && error.code().is_some_and(|code| {
            !matches!(
                code,
                C::Unauthenticated
                    | C::Revoked
                    | C::UnsupportedVersion
                    | C::OpConflict
                    | C::Unknown
            )
        })
}

// ---------------------------------------------------------------- keys

/// Keep platform diagnostics out of the form. These messages apply both when
/// opening a saved workspace and when preparing an identity for an invitation.
fn key_message(error: StoreError) -> String {
    match error {
        StoreError::Unavailable(_) => "Can’t access your login keychain.".into(),
        StoreError::NotPersisted => "Keychain couldn’t save your identity.".into(),
        other => other.to_string(),
    }
}

#[cfg(not(test))]
fn load_key(name: &str) -> Result<Arc<PrivateIdentity>, StoreError> {
    IdentityStore::open()?.load(&name.parse()?).map(Arc::new)
}

/// Tests leave the Keychain alone. A name stands for one key in memory until they end.
#[cfg(test)]
fn load_key(name: &str) -> Result<Arc<PrivateIdentity>, StoreError> {
    use std::collections::BTreeMap;
    static KEYS: Mutex<BTreeMap<String, Arc<PrivateIdentity>>> = Mutex::new(BTreeMap::new());
    let make = || Arc::new(PrivateIdentity::ephemeral(ActorKind::Human).unwrap());
    let mut keys = KEYS.lock().unwrap();
    Ok(keys.entry(name.to_owned()).or_insert_with(make).clone())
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
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    writeln!(file, "{text}")?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

// ---------------------------------------------------------------- words

/// Busiest first.
fn rank(status: PresenceStatus) -> u8 {
    match status {
        PresenceStatus::Working => 0,
        PresenceStatus::Online => 1,
        PresenceStatus::Idle => 2,
    }
}

pub fn member_name(state: &State, id: &str) -> SharedString {
    match state.members.get(id) {
        Some(member) => member.name.clone().into(),
        None => format!("{}…", id.get(..8).unwrap_or(id)).into(),
    }
}

/// `Alex`, or `Alex/scout` for one of Alex's agents.
pub fn target_name(state: &State, target: &Target) -> SharedString {
    let member = member_name(state, &target.member_id);
    let agent = target
        .identity_id
        .as_ref()
        .and_then(|id| state.identities.get(id));
    match agent.filter(|i| i.kind == ActorKind::Agent) {
        Some(agent) => format!("{member}/{}", agent.label).into(),
        None => member,
    }
}

pub fn actor_name(state: &State, actor: &Actor) -> SharedString {
    target_name(state, &actor.as_target())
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
    let Some(first) = chars.next() else {
        return SharedString::default();
    };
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
