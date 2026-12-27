//! A workspace in memory, for visual QA. It exists only in builds with the `demo` feature.
//!
//! The story below is told through real commands, and `decide` judges them exactly as the server does, so every
//! view and form works on it. Nothing here opens the Keychain, the configuration or a socket.

mod operations;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{Action, App, Entity, Window};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use war_client::{Ack, Error, Status, Update};
use war_core::{
    Actor, ActorKind, Algorithm, Capability, Command, DomainError, Event, Id, Millis, Op, Priority,
    PublicIdentity, Result as Decided, State, SubmissionBody, Target, Verdict, limits,
};
use war_identity::PrivateIdentity;
use war_protocol::{PresenceEntry, PresenceStatus, Query, QueryResult, Welcome, query_limit};

use crate::{
    app,
    keys::{Commands, DocumentActions, Go, NewTask, Read, ShowSettings},
    lists::View,
    session::{Session, SessionEvent},
};

const MINUTE: Millis = 60_000;
const HOUR: i64 = 60;
const DAY: i64 = 24 * HOUR;

/// What to show first. `--demo` alone opens the inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    Inbox,
    Projects,
    Tasks,
    Activity,
    Map,
    Operators,
    Briefing,
    Engineering,
    Reading,
    Review,
    NewTask,
    Palette,
    Settings,
    Offline,
    Empty,
    Onboarding,
    Splash,
    /// The task list at `limits::TASKS_MAX`, for `scripts/measure.sh`.
    ManyTasks,
    /// The reader at `limits::SUBMISSION_BODY_MAX`, for `scripts/measure.sh`.
    LongReading,
}

impl Scene {
    pub const ALL: [(&str, Self); 19] = [
        ("inbox", Self::Inbox),
        ("projects", Self::Projects),
        ("tasks", Self::Tasks),
        ("activity", Self::Activity),
        ("map", Self::Map),
        ("operators", Self::Operators),
        ("briefing", Self::Briefing),
        ("engineering", Self::Engineering),
        ("reading", Self::Reading),
        ("review", Self::Review),
        ("new-task", Self::NewTask),
        ("palette", Self::Palette),
        ("settings", Self::Settings),
        ("offline", Self::Offline),
        ("empty", Self::Empty),
        ("onboarding", Self::Onboarding),
        ("splash", Self::Splash),
        ("many-tasks", Self::ManyTasks),
        ("long-reading", Self::LongReading),
    ];

    /// `--demo`, `--demo tasks` or `--demo=tasks`. `None` without the flag, `Err` for an unknown scene.
    pub fn from_args(args: impl IntoIterator<Item = String>) -> Result<Option<Self>, String> {
        let mut args = args.into_iter();
        let name = loop {
            let Some(arg) = args.next() else {
                return Ok(None);
            };
            if arg == "--demo" {
                break args
                    .next()
                    .filter(|name| !name.starts_with('-'))
                    .unwrap_or_else(|| "inbox".into());
            }
            if let Some(name) = arg.strip_prefix("--demo=") {
                break name.to_owned();
            }
        };
        if name == "objectives" {
            return Ok(Some(Self::Map));
        }
        let known = Self::ALL.iter().find(|(n, _)| *n == name);
        known.map(|(_, scene)| Some(*scene)).ok_or_else(|| {
            let names: Vec<_> = Self::ALL.iter().map(|(n, _)| *n).collect();
            format!("unknown scene {name:?}; use one of: {}", names.join(", "))
        })
    }
}

/// Opens the window on a scene. The workspace is complete before the first frame.
pub fn start(scene: Scene, session: &Entity<Session>, cx: &mut App) {
    open(scene, session, cx);
    app::watch_menu_bar(session, cx);
    let shown = app::show(cx);
    cx.spawn(async move |cx| {
        shown.await;
        cx.update(|cx| {
            if let Some(window) = cx.windows().first() {
                window
                    .update(cx, |_, window, cx| stage(scene, window, cx))
                    .ok();
            }
        });
    })
    .detach();
}

/// Gives the session its workspace. The key exists only in memory.
pub fn open(scene: Scene, session: &Entity<Session>, cx: &mut App) {
    let key =
        Arc::new(PrivateIdentity::ephemeral(ActorKind::Human).expect("the system has randomness"));
    let server = match scene {
        Scene::Onboarding => return session.update(cx, |session, cx| session.onboard(cx)),
        Scene::Empty => Server::found(
            "demo-workspace-new",
            key.public(),
            "Relative Research",
            "Will",
            "Will's MacBook Pro",
        )
        .expect("a valid workspace"),
        Scene::Splash => Server::research(key.public()).connecting(),
        Scene::Map | Scene::Projects | Scene::Operators | Scene::Briefing | Scene::Engineering => {
            operations::server(key.public())
        }
        Scene::ManyTasks => Server::many_tasks(key.public()),
        Scene::LongReading => Server::long_reading(key.public()),
        _ => Server::research(key.public()),
    };
    session.update(cx, |session, cx| session.start_demo(key, server, cx));
}

/// Goes from the tree to the scene, through the same actions as the keyboard.
pub fn stage(scene: Scene, window: &mut Window, cx: &mut App) {
    let session = Session::global(cx);
    if matches!(scene, Scene::Reading | Scene::Review | Scene::Inbox) {
        window.dispatch_action(Box::new(Go(View::Inbox)), cx);
    }
    if let Scene::Reading | Scene::LongReading | Scene::Review = scene {
        let state = session.read(cx).state();
        let long = state
            .tasks
            .values()
            .find(|t| t.title.starts_with("Compare"))
            .map(|t| t.id.clone());
        session.update(cx, |_, cx| {
            long.into_iter()
                .for_each(|id| cx.emit(SessionEvent::Show(id)))
        });
    }
    let action: Box<dyn Action> = match scene {
        Scene::Map => Box::new(crate::keys::ShowMap),
        Scene::Operators => Box::new(crate::keys::ShowOperators),
        Scene::Briefing => Box::new(crate::keys::ShowBriefing),
        Scene::Engineering => {
            let id = session
                .read(cx)
                .state()
                .tasks
                .values()
                .find(|t| t.title == operations::BENCHMARK)
                .unwrap()
                .id
                .clone();
            return session.update(cx, |_, cx| cx.emit(SessionEvent::Show(id)));
        }
        Scene::Projects => Box::new(crate::keys::ShowMap),
        Scene::Tasks | Scene::ManyTasks => Box::new(Go(View::Tasks)),
        Scene::Activity => Box::new(Go(View::Activity)),
        Scene::Reading | Scene::LongReading => Box::new(Read),
        Scene::Review => Box::new(DocumentActions),
        Scene::NewTask => Box::new(NewTask),
        Scene::Palette => Box::new(Commands),
        Scene::Settings => Box::new(ShowSettings),
        Scene::Offline => {
            return session
                .read(cx)
                .demo()
                .into_iter()
                .for_each(Server::go_offline);
        }
        Scene::Inbox | Scene::Empty | Scene::Onboarding | Scene::Splash => return,
    };
    window.dispatch_action(action, cx);
}

#[derive(Clone)]
pub struct Server(Arc<Mutex<Inner>>);

struct Inner {
    files: HashMap<Id, Arc<war_client::files::File>>,
    state: Arc<State>,
    bodies: HashMap<Id, String>,
    me: PublicIdentity,
    presence: Vec<PresenceEntry>,
    feed: Option<UnboundedSender<Update>>,
    /// The first status, sent when somebody starts to listen.
    first: Status,
    moves: usize,
}

impl Server {
    /// Will's view of a small research group.
    pub fn research(me: &PublicIdentity) -> Self {
        let mut lab = Lab::new(now());
        tell(&mut lab, me);
        let presence = lab.presence();
        Self::over(lab, me, presence)
    }

    /// A new workspace with one member.
    pub fn found(
        id: &str,
        me: &PublicIdentity,
        name: &str,
        member: &str,
        device: &str,
    ) -> Decided<Self> {
        let mut lab = Lab::new(now());
        lab.found(id, me, name, member, device, 0)?;
        Ok(Self::over(lab, me, vec![]))
    }

    /// As many tasks as a workspace may hold, all open. Nobody works on them, so nothing animates at rest.
    pub fn many_tasks(me: &PublicIdentity) -> Self {
        let (mut lab, first) = Lab::alone(me);
        // `decide` scans every task for the next number, so 10,000 commands would be quadratic. Copies are not.
        let first = lab.state.tasks[&first].clone();
        let priorities = [
            Priority::Normal,
            Priority::High,
            Priority::Low,
            Priority::Urgent,
        ];
        for number in 2..=limits::TASKS_MAX {
            let (index, at) = (
                number as usize,
                lab.now - (limits::TASKS_MAX - number) * MINUTE,
            );
            lab.state.put(war_core::Change::Task(war_core::Task {
                id: format!("demo-scale-{number:08}"),
                number,
                title: format!("{}, run {number}", ARCHIVE[index % ARCHIVE.len()].1),
                priority: priorities[index % priorities.len()],
                created_at: at,
                updated_at: at,
                ..first.clone()
            }));
        }
        Self::over(lab, me, vec![])
    }

    /// One task whose submission is as long as the rules allow.
    pub fn long_reading(me: &PublicIdentity) -> Self {
        let (mut lab, task_id) = Lab::alone(me);
        let mut body = COMPARE_R2.repeat(limits::SUBMISSION_BODY_MAX.div_ceil(COMPARE_R2.len()));
        // The text is ASCII, so this cannot split a character.
        body.truncate(limits::SUBMISSION_BODY_MAX);
        lab.run(
            me,
            0,
            Command::SubmitWork {
                task_id,
                claim_id: None,
                title: String::new(),
                body,
                reviewers: vec![],
            },
        );
        Self::over(lab, me, vec![])
    }

    fn over(lab: Lab, me: &PublicIdentity, presence: Vec<PresenceEntry>) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            files: HashMap::new(),
            state: Arc::new(lab.state),
            bodies: lab.bodies,
            me: me.clone(),
            presence,
            feed: None,
            first: Status::Ready,
            moves: 0,
        })))
    }

    /// Never gets past the splash.
    pub fn connecting(self) -> Self {
        self.lock().first = Status::Connecting { error: None };
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0
            .lock()
            .expect("no demo code panics while it holds this")
    }

    pub fn feed(&self) -> UnboundedReceiver<Update> {
        let (sender, receiver) = unbounded_channel();
        let mut inner = self.lock();
        sender.send(Update::Status(inner.first.clone())).ok();
        inner.feed = Some(sender);
        receiver
    }

    pub fn state(&self) -> Arc<State> {
        self.lock().state.clone()
    }

    pub fn presence(&self) -> Vec<PresenceEntry> {
        self.lock().presence.clone()
    }

    /// A connection opens, changes or, without an `entry`, closes.
    #[cfg(test)]
    pub fn meet(&self, session_id: &str, entry: Option<PresenceEntry>) {
        let mut inner = self.lock();
        inner.presence.retain(|p| p.session_id != session_id);
        inner.presence.extend(entry.clone());
        inner.send(Update::Presence {
            session_id: session_id.into(),
            entry,
        });
    }

    pub fn now(&self) -> Millis {
        now()
    }

    pub fn welcome(&self) -> Option<Arc<Welcome>> {
        let inner = self.lock();
        let identity = inner.state.identities.get(&inner.me.id)?.clone();
        Some(Arc::new(Welcome {
            session_id: "demo".into(),
            workspace: inner.state.workspace.clone()?,
            member: inner.state.members.get(&identity.member_id)?.clone(),
            identity,
            seq: inner.state.seq,
            server_time: now(),
            presence: vec![],
        }))
    }

    pub fn upload(
        &self,
        id: Id,
        task_id: Id,
        file: Arc<war_client::files::File>,
    ) -> Result<(), Error> {
        self.command(
            id.clone(),
            Command::AttachFile {
                task_id,
                attachment: file.metadata().clone(),
            },
        )?;
        self.lock().files.insert(id, file);
        Ok(())
    }
    pub fn file(&self, id: &str) -> Result<Arc<war_client::files::File>, Error> {
        self.lock()
            .files
            .get(id)
            .cloned()
            .ok_or_else(|| DomainError::not_found("file").into())
    }

    pub fn command(&self, op_id: Id, command: Command) -> Result<Ack, Error> {
        let mut inner = self.lock();
        if matches!(inner.first, Status::Offline { .. }) {
            return Err(Error::Unreachable("The demo is offline".into()));
        }
        let me = inner.me.id.clone();
        let event = inner.commit(op_id, &me, now(), command)?;
        Ok(Ack {
            event,
            duplicate: false,
        })
    }

    pub fn query(&self, query: Query) -> Result<QueryResult, Error> {
        let inner = self.lock();
        let state = &inner.state;
        let missing = |what| Error::from(DomainError::not_found(what));
        Ok(match query {
            Query::Ops => QueryResult::Ops(Box::new(state.ops.clone())),
            Query::Strategy => QueryResult::Strategy(Box::new(state.strategy.clone())),
            Query::Intel => QueryResult::Intel(Box::new(state.intel.clone())),
            Query::Task { task } => QueryResult::Task(
                war_core::task_detail(state, &task).ok_or_else(|| missing("task"))?,
            ),
            Query::Submission { submission_id } => QueryResult::Submission {
                submission: state
                    .submissions
                    .get(&submission_id)
                    .cloned()
                    .ok_or_else(|| missing("submission"))?,
                markdown: inner
                    .bodies
                    .get(&submission_id)
                    .cloned()
                    .unwrap_or_default(),
            },
            Query::Activity {
                before_seq, limit, ..
            } => {
                let limit = query_limit(limit);
                let older = state
                    .activity
                    .iter()
                    .rev()
                    .filter(|a| before_seq.is_none_or(|seq| a.seq < seq));
                let activity: Vec<_> = older.take(limit).cloned().collect();
                let next = activity
                    .last()
                    .map(|a| a.seq)
                    .filter(|seq| activity.len() == limit && *seq > 1);
                QueryResult::Activity { activity, next }
            }
            Query::Search { text, limit } => QueryResult::Search {
                hits: war_core::search(state, &text, query_limit(limit)),
            },
            _ => return Err(missing("answer in the demo")),
        })
    }

    pub fn go_offline(&self) {
        let error = Error::Unreachable("cannot reach the server: network is down".into());
        self.lock().status(Status::Offline {
            error,
            retry_in: std::time::Duration::from_secs(30),
        });
    }

    pub fn reconnect(&self) {
        let mut inner = self.lock();
        if matches!(inner.first, Status::Offline { .. }) {
            inner.status(Status::Ready);
        }
    }

    /// Something that Alex or an agent does next, as it would arrive over the network.
    pub fn next_move(&self) {
        let mut inner = self.lock();
        let step = inner.moves;
        inner.moves += 1;
        if let Some((identity, command)) = next_move(&inner.state, step) {
            let op_id = format!("demo-move-{step:010}");
            inner.commit(op_id, &identity, now(), command).ok();
        }
    }
}

impl Inner {
    fn status(&mut self, status: Status) {
        self.first = status.clone();
        self.send(Update::Status(status));
    }

    fn send(&self, update: Update) {
        if let Some(feed) = &self.feed {
            feed.send(update).ok();
        }
    }

    fn commit(
        &mut self,
        op_id: Id,
        identity_id: &str,
        now: Millis,
        command: Command,
    ) -> Decided<Arc<Event>> {
        let op = Op {
            op_id,
            identity_id: identity_id.to_owned(),
            seq: self.state.seq + 1,
            now,
        };
        let decision = war_core::decide(&*self.state, &op, command)?;
        Arc::make_mut(&mut self.state).commit(&decision);
        keep(&mut self.bodies, decision.bodies);
        let event = Arc::new(decision.event);
        self.send(Update::Event(event.clone()));
        Ok(event)
    }
}

fn keep(bodies: &mut HashMap<Id, String>, new: Vec<SubmissionBody>) {
    bodies.extend(new.into_iter().map(|b| (b.submission_id, b.markdown)));
}

fn now() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Millis)
}

/// A fixed public key. Only Will's key is real, because only Will signs anything.
fn key(seed: char) -> PublicIdentity {
    let text = |tail: &str| format!("{}{tail}", seed.to_string().repeat(43 - tail.len()));
    PublicIdentity {
        id: text("9fQ2vK"),
        algorithm: Algorithm::Ed25519,
        public_key: text("aX7"),
    }
}

// ---------------------------------------------------------------- story

/// Builds a state by committing commands in the past.
struct Lab {
    state: State,
    bodies: HashMap<Id, String>,
    now: Millis,
    ops: usize,
    /// Minutes before now of the last command. Time only moves forward.
    at: i64,
}

impl Lab {
    fn new(now: Millis) -> Self {
        Self {
            state: State::default(),
            bodies: HashMap::new(),
            now,
            ops: 0,
            at: i64::MAX,
        }
    }

    /// Will in a workspace of his own, with one open task. `stage` finds it by its title.
    fn alone(me: &PublicIdentity) -> (Self, Id) {
        let (mut lab, ago) = (Self::new(now()), limits::TASKS_MAX);
        lab.found(
            "demo-workspace-scale",
            me,
            "Relative Research",
            "Will",
            "Will's MacBook Pro",
            ago,
        )
        .expect("a valid workspace");
        let task = lab.run(
            me,
            ago,
            Command::CreateTask {
                title: "Compare sparse attention variants at 1M tokens".into(),
                body: COMPARE_BRIEF.into(),
                project_id: None,
                priority: Priority::High,
                assignee: None,
            },
        );
        (lab, task)
    }

    fn op(&mut self, identity_id: &str, ago: i64) -> Op {
        assert!(
            ago <= self.at,
            "the story goes back in time at step {}",
            self.ops
        );
        self.at = ago;
        self.ops += 1;
        Op {
            op_id: format!("demo-{:012}", self.ops),
            identity_id: identity_id.to_owned(),
            seq: self.state.seq + 1,
            now: self.now - ago * MINUTE,
        }
    }

    fn found(
        &mut self,
        id: &str,
        me: &PublicIdentity,
        name: &str,
        member: &str,
        device: &str,
        ago: i64,
    ) -> Decided<Id> {
        let op = self.op(&me.id, ago);
        let decision =
            war_core::create_workspace(&self.state, &op, id, me, name, member, device, false)?;
        self.state.apply(&decision.event);
        Ok(op.op_id)
    }

    /// Commits as `who`, `ago` minutes before now, and returns the ID of the record it creates.
    fn run(&mut self, who: &PublicIdentity, ago: i64, command: Command) -> Id {
        let op = self.op(&who.id, ago);
        let what = format!("{command:?}");
        let decision = war_core::decide(&self.state, &op, command).unwrap_or_else(|e| {
            panic!(
                "step {} ({}): {}",
                self.ops,
                &what[..what.len().min(120)],
                e.message
            )
        });
        self.state.commit(&decision);
        keep(&mut self.bodies, decision.bodies);
        op.op_id
    }

    fn presence(&self) -> Vec<PresenceEntry> {
        let working = |label: &str| {
            let identity = self.state.identities.values().find(|i| i.label == label)?;
            let claimed = |t: &&war_core::Task| {
                t.active_claim(self.now)
                    .is_some_and(|c| c.holder.identity_id == identity.public.id)
            };
            Some(PresenceEntry {
                objective_id: None,
                session_id: format!("demo-{label}"),
                actor: identity.actor(),
                status: PresenceStatus::Working,
                task_id: self
                    .state
                    .tasks
                    .values()
                    .find(claimed)
                    .map(|t| t.id.clone()),
                connected_at: self.now - 90 * MINUTE,
            })
        };
        let alex = self
            .state
            .identities
            .values()
            .find(|i| i.label == "Alex's Studio")
            .map(|i| PresenceEntry {
                objective_id: None,
                session_id: "demo-alex".into(),
                actor: i.actor(),
                status: PresenceStatus::Online,
                task_id: None,
                connected_at: self.now - 200 * MINUTE,
            });
        alex.into_iter()
            .chain(working("scout"))
            .chain(working("atlas"))
            .collect()
    }
}

fn person(id: &Id) -> Option<Target> {
    Some(Target::member(id))
}

/// Finished work from the weeks before: author, title, days ago.
const ARCHIVE: [(char, &str, i64); 22] = [
    ('t', "Set up the evaluation harness for 1M-token inputs", 41),
    ('w', "Pin tokenizer versions across all runs", 40),
    ('s', "Reproduce the dense attention baseline at 128k", 38),
    ('a', "Collect needle tests that do not leak the answer", 37),
    ('s', "Measure memory use of block-sparse attention", 35),
    ('a', "Check the licences of the long-document corpora", 34),
    ('t', "BM25 baseline over 4k chunks", 33),
    ('w', "Decide on seeds and how to report variance", 31),
    ('s', "Deduplicate the book corpus", 30),
    ('t', "Dense retriever baseline with query rewriting", 28),
    (
        'a',
        "Agree on the accuracy metric for multi-needle tests",
        27,
    ),
    ('s', "Port the attention masks to the new kernel", 25),
    ('w', "Outline the paper", 24),
    ('t', "Write a loader for the 2M-token legal set", 22),
    ('a', "Find out why evaluation stalls on batch 3", 21),
    ('s', "Rerun the 256k sweep with corrected positions", 19),
    ('w', "Name the method", 18),
    ('t', "Automate figure builds from raw results", 16),
    ('a', "Summarize feedback from the reading group", 15),
    ('s', "Profile the KV cache at 1M tokens", 13),
    ('w', "Move results to one table format", 12),
    ('a', "Fix the off-by-one in needle positions", 9),
];

fn tell(lab: &mut Lab, will: &PublicIdentity) {
    use Command as C;
    let (alex, scout, atlas) = (key('a'), key('s'), key('t'));
    let will_id = lab
        .found(
            "demo-workspace-research",
            will,
            "Relative Research",
            "Will",
            "Will's MacBook Pro",
            42 * DAY,
        )
        .expect("a valid workspace");

    // People. Alex joins the way everyone does, except that nobody signs in a story.
    let alex_id = Id::from("demo-member-alex-0001");
    for change in [
        war_core::Change::Member(war_core::Member {
            id: alex_id.clone(),
            name: "Alex".into(),
            role: war_core::Role::Admin,
            joined_at: lab.now - 42 * DAY * MINUTE,
            revoked_at: None,
        }),
        war_core::Change::Identity(war_core::Identity {
            public: alex.clone(),
            member_id: alex_id.clone(),
            kind: ActorKind::Human,
            label: "Alex's Studio".into(),
            capabilities: Default::default(),
            authorized_by: alex.id.clone(),
            created_at: lab.now - 42 * DAY * MINUTE,
            expires_at: None,
            revoked_at: None,
        }),
    ] {
        lab.state.put(change);
    }
    let agent = |identity: &PublicIdentity, label: &str| C::AuthorizeAgent {
        identity: identity.clone(),
        label: label.into(),
        capabilities: Capability::all(),
        expires_at: None,
    };
    lab.run(&alex, 42 * DAY - 30, agent(&scout, "scout"));
    lab.run(will, 42 * DAY - 50, agent(&atlas, "atlas"));

    let project = |name: &str, description: &str| C::CreateProject {
        name: name.into(),
        description: description.into(),
    };
    let eval = lab.run(
        will,
        42 * DAY - 60,
        project("Long-context evaluation", EVALUATION),
    );
    let paper = lab.run(
        &alex,
        42 * DAY - 70,
        project("Sparse attention paper", PAPER),
    );
    let retrieval = lab.run(
        will,
        42 * DAY - 80,
        project("Retrieval baselines", RETRIEVAL),
    );

    let task = |title: &str, body: &str, project_id: &Id, priority, assignee| C::CreateTask {
        title: title.into(),
        body: body.into(),
        project_id: Some(project_id.clone()),
        priority,
        assignee,
    };
    let submit = |task_id: &Id, body: &str, reviewers| C::SubmitWork {
        task_id: task_id.clone(),
        claim_id: None,
        title: String::new(),
        body: body.into(),
        reviewers,
    };
    let claim = |task_id: &Id, hours: i64| C::ClaimTask {
        task_id: task_id.clone(),
        lease_ms: Some(hours * HOUR * MINUTE),
    };
    let comment = |task_id: &Id, body: &str| C::AddComment {
        task_id: task_id.clone(),
        body: body.into(),
    };
    let ask = |task_id: &Id, target, blocking, body: &str| C::AskQuestion {
        task_id: task_id.clone(),
        submission_id: None,
        target,
        blocking,
        body: body.into(),
    };
    let review = |submission: &Id, index: usize, verdict, body: &str| C::SubmitReview {
        review_id: format!("{submission}-{index}"),
        claim_id: None,
        verdict,
        body: body.into(),
    };
    let complete = |task_id: &Id, note: Option<&str>| C::CompleteTask {
        task_id: task_id.clone(),
        note: note.map(str::to_owned),
        force: false,
    };

    for (index, (who, title, days)) in ARCHIVE.into_iter().enumerate() {
        let author = match who {
            'w' => will,
            'a' => &alex,
            's' => &scout,
            _ => &atlas,
        };
        let project = [&eval, &paper, &retrieval][if title.contains("baseline") {
            2
        } else {
            index % 5 / 4
        }];
        let id = lab.run(
            author,
            days * DAY - 60,
            task(title, "", project, Priority::Normal, None),
        );
        lab.run(author, days * DAY - 200, claim(&id, 8));
        lab.run(author, days * DAY - 420, submit(&id, SHORT, vec![]));
        lab.run(author, days * DAY - 440, complete(&id, None));
    }

    // The paper's reading order: written early, reviewed late.
    let related = lab.run(
        &alex,
        8 * DAY,
        task(
            "Related work: sparse and linear attention",
            RELATED_BRIEF,
            &paper,
            Priority::Normal,
            person(&will_id),
        ),
    );
    let compare = lab.run(
        will,
        7 * DAY,
        task(
            "Compare sparse attention variants at 1M tokens",
            COMPARE_BRIEF,
            &eval,
            Priority::High,
            None,
        ),
    );
    lab.run(&scout, 7 * DAY - 30, claim(&compare, 24));
    let contamination = lab.run(
        will,
        6 * DAY,
        task(
            "Check the 2026 test split for contamination",
            CONTAMINATION,
            &eval,
            Priority::High,
            person(&alex_id),
        ),
    );
    let related_r1 = lab.run(
        will,
        6 * DAY - 40,
        submit(&related, RELATED_R1, vec![person(&alex_id)]),
    );
    let licence = lab.run(
        will,
        5 * DAY,
        task(
            "Choose a licence for the released checkpoints",
            LICENCE,
            &paper,
            Priority::Normal,
            person(&will_id),
        ),
    );
    lab.run(
        &alex,
        5 * DAY - 90,
        review(&related_r1, 0, Verdict::ChangesRequested, RELATED_REVIEW),
    );
    let limitations = lab.run(
        &alex,
        4 * DAY,
        task(
            "Draft the limitations section",
            LIMITATIONS,
            &paper,
            Priority::High,
            person(&will_id),
        ),
    );
    let latency = lab.run(
        &alex,
        4 * DAY - 20,
        task(
            "Measure latency on consumer hardware",
            LATENCY,
            &eval,
            Priority::Low,
            None,
        ),
    );
    let figure = lab.run(
        &alex,
        3 * DAY,
        task(
            "Figure 3: accuracy against needle depth",
            FIGURE,
            &paper,
            Priority::Normal,
            person(&will_id),
        ),
    );
    let compare_r1 = lab.run(
        &scout,
        3 * DAY - 60,
        submit(&compare, COMPARE_R1, vec![person(&will_id)]),
    );
    lab.run(
        will,
        3 * DAY - 200,
        review(&compare_r1, 0, Verdict::ChangesRequested, COMPARE_REVIEW),
    );
    lab.run(&scout, 3 * DAY - 230, claim(&compare, 24));
    let cost = lab.run(
        will,
        2 * DAY,
        task(
            "Cost per million tokens, all variants",
            COST_BRIEF,
            &eval,
            Priority::Normal,
            person(&alex_id),
        ),
    );
    let ablation = lab.run(
        will,
        2 * DAY - 30,
        task(
            "Ablation: window sizes 2k, 4k and 8k",
            ABLATION,
            &eval,
            Priority::Normal,
            None,
        ),
    );
    let figure_r1 = lab.run(
        will,
        2 * DAY - 90,
        submit(&figure, FIGURE_R1, vec![person(&alex_id)]),
    );
    let prompts = lab.run(
        &alex,
        2 * DAY - 120,
        task(
            "Release the evaluation prompts",
            "Clean them up first: some still name internal machines.",
            &paper,
            Priority::Low,
            None,
        ),
    );
    let related_r2 = lab.run(
        will,
        DAY + 7 * HOUR,
        submit(&related, RELATED_R2, vec![person(&alex_id)]),
    );
    let drop = lab.run(
        will,
        DAY + 6 * HOUR,
        task(
            "Explain the accuracy drop between 512k and 768k",
            DROP,
            &eval,
            Priority::Urgent,
            None,
        ),
    );
    let response = lab.run(
        &alex,
        DAY + 5 * HOUR,
        task(
            "Retrieval with 32k of context against full 1M",
            RESPONSE,
            &retrieval,
            Priority::High,
            person(&will_id),
        ),
    );
    let licence_question = lab.run(
        will,
        DAY + 4 * HOUR,
        ask(&licence, person(&alex_id), false, "Apache 2.0 or the RAIL licence? The corpus terms allow both, but the second makes our industry partners nervous."),
    );
    lab.run(
        &alex,
        DAY + 3 * HOUR,
        comment(
            &compare,
            "The 1M runs finish tonight. Hold the second revision until they are in.",
        ),
    );
    let abstract_ = lab.run(
        &alex,
        DAY + 2 * HOUR,
        task(
            "Write the abstract",
            ABSTRACT,
            &paper,
            Priority::Normal,
            None,
        ),
    );

    // Today.
    lab.run(&atlas, 7 * HOUR, claim(&drop, 24));
    lab.run(&scout, 6 * HOUR, claim(&ablation, 24));
    lab.run(
        &scout,
        6 * HOUR,
        submit(&compare, COMPARE_R2, vec![person(&will_id)]),
    );
    lab.run(&alex, 5 * HOUR + 30, claim(&contamination, 24));
    lab.run(
        will,
        5 * HOUR,
        comment(
            &drop,
            "Start with the position encoding. It is the only thing that changes at 524,288.",
        ),
    );
    lab.run(
        &alex,
        4 * HOUR,
        C::AnswerQuestion {
            question_id: licence_question,
            body: LICENCE_ANSWER.into(),
        },
    );
    lab.run(
        &alex,
        3 * HOUR + 20,
        review(&related_r2, 0, Verdict::Approved, RELATED_APPROVAL),
    );
    lab.run(&alex, 2 * HOUR + 40, submit(&cost, COST, vec![]));
    lab.run(
        &alex,
        2 * HOUR,
        review(&figure_r1, 0, Verdict::ChangesRequested, FIGURE_REVIEW),
    );
    lab.run(
        &alex,
        HOUR + 10,
        ask(&response, person(&will_id), false, RESPONSE_QUESTION),
    );
    lab.run(
        &atlas,
        24,
        ask(&drop, person(&will_id), true, DROP_QUESTION),
    );
    lab.run(
        &scout,
        11,
        comment(
            &compare,
            "Raw results for both seeds are in `runs/1m-sweep`. Table 2 is built from them.",
        ),
    );

    let _ = (limitations, latency, prompts, abstract_);
    // Will has seen the older assignments.
    let me = Actor {
        member_id: will_id,
        identity_id: will.id.clone(),
        kind: ActorKind::Human,
    };
    let seen: Vec<String> = war_core::inbox(&lab.state, &me, lab.now, false)
        .into_iter()
        .filter(|item| item.at < lab.now - 2 * DAY * MINUTE)
        .map(|item| item.id)
        .take(limits::ACKS_PER_COMMAND)
        .collect();
    lab.run(will, 10, C::AckInbox { item_ids: seen });
}

/// The next thing that somebody else does. `None` once the story is over.
fn next_move(state: &State, step: usize) -> Option<(Id, Command)> {
    let (alex, scout, atlas) = (key('a').id, key('s').id, key('t').id);
    let task = |title: &str| {
        state
            .tasks
            .values()
            .find(|t| t.title.starts_with(title))
            .map(|t| t.id.clone())
    };
    let will = state
        .members
        .values()
        .find(|m| m.name == "Will")
        .map(|m| Target::member(&m.id));
    Some(match step {
        0 => (
            scout,
            Command::SubmitWork {
                task_id: task("Ablation")?,
                claim_id: None,
                title: String::new(),
                body: ABLATION_R1.into(),
                reviewers: vec![will],
            },
        ),
        1 => (
            alex,
            Command::AddComment {
                task_id: task("Compare")?,
                body: "Table 2 answers my question about variance. Good to go from my side.".into(),
            },
        ),
        2 => (
            atlas,
            Command::AddComment {
                task_id: task("Explain")?,
                body: "Third seed queued. It finishes in about 40 minutes.".into(),
            },
        ),
        3 => (
            alex,
            Command::CreateTask {
                title: "Reply to the program chairs before Friday".into(),
                body:
                    "They ask whether the artifact needs a GPU. It does not, for the small config."
                        .into(),
                project_id: None,
                priority: Priority::Urgent,
                assignee: will,
            },
        ),
        4 => (
            alex,
            Command::CompleteTask {
                task_id: task("Check the 2026")?,
                note: None,
                force: false,
            },
        ),
        _ => return None,
    })
}

const SHORT: &str = "Done as described. Results are in the shared table.";

const EVALUATION: &str = "\
How far does accuracy hold past 256k tokens, and what does it cost? The results become section 4 of the paper.

- One harness, three attention variants, two seeds each
- Every number in the paper has to come from a table in this project";

const PAPER: &str = "\
The submission for the spring deadline. Sections are tasks. A section is done when the other person has approved it.";

const RETRIEVAL: &str = "The cheaper alternatives that reviewers will ask about.";

const RELATED_BRIEF: &str = "Two pages at most. Group by mechanism, not by year.";

const RELATED_R1: &str = "\
## Related work

Work on long inputs falls into three groups: fixed patterns, learned patterns, and models that avoid attention.

**Fixed patterns.** Sliding windows and block-sparse masks are cheap and easy to batch. They lose information that \
is far from both the query and the global tokens.

**Learned patterns.** Routing and hashing pick the keys that matter. They cost more per token and are harder to batch.

**Without attention.** State space models read the input once. They are fast, but weaker at exact recall.";

const RELATED_REVIEW: &str = "\
The grouping works. Two gaps:

1. Nothing on hybrid models, and reviewers will know three of them.
2. \"Weaker at exact recall\" needs a citation or a number of our own.";

const RELATED_R2: &str = "\
## Related work

Work on long inputs falls into four groups: fixed patterns, learned patterns, models that avoid attention, and hybrids.

**Fixed patterns.** Sliding windows and block-sparse masks are cheap and easy to batch. They lose information that \
is far from both the query and the global tokens.

**Learned patterns.** Routing and hashing pick the keys that matter. They cost more per token and are harder to batch.

**Without attention.** State space models read the input once. In our own runs they recall a single needle at 1M \
tokens in 61% of cases, against 94% for block-sparse attention.

**Hybrids.** A few dense layers on top of a linear model recover most of that gap. We compare with one of them in \
section 4.3.";

const RELATED_APPROVAL: &str =
    "Both gaps are closed, and the 61% figure is stronger than a citation. Ship it.";

const COMPARE_BRIEF: &str = "\
We need one table that says which variant to use at 1M tokens, and why.

**Compare**

- Sliding window, 4k
- Block-sparse with 64 global tokens
- Learned routing, top 128 keys

**Rules**

- [x] Same checkpoint and tokenizer for all three
- [x] Needles at ten depths, not only at the start and the end
- [ ] Two seeds, with the spread in the table";

const COMPARE_R1: &str = "\
## Result

Block-sparse attention wins at 1M tokens. Routing is close, and costs twice as much.

One seed so far.";

const COMPARE_REVIEW: &str = "\
The conclusion is probably right, but one seed cannot carry it. Please add:

1. a second seed, with the spread
2. accuracy by depth, because an average hides the middle of the document";

const COMPARE_R2: &str = r#"# Sparse attention at 1M tokens

Block-sparse attention with 64 global tokens is the variant to use. It keeps 94% accuracy at 1M tokens, and costs less than half as much as learned routing. A sliding window is cheaper still, but loses everything in the middle of the document.

## Setup

All three variants share one checkpoint, one tokenizer and one set of 400 documents. Needles sit at ten depths. Every number below is the mean of two seeds.

> Dense attention does not fit in memory at this length, so it appears only up to 128k, as a reference.

## Results

| Variant | 128k | 512k | 1M | Spread | Cost |
| --- | ---: | ---: | ---: | ---: | ---: |
| Dense | 97.8 | n/a | n/a | 0.3 | 1.00 |
| Sliding window, 4k | 91.2 | 74.6 | 58.1 | 1.9 | 0.08 |
| **Block-sparse, 64 global** | **97.1** | **95.6** | **94.0** | **0.6** | **0.14** |
| Learned routing, top 128 | 97.4 | 95.9 | 93.2 | 1.1 | 0.31 |

Cost is relative to dense attention at 128k.

### Accuracy by depth

The average hides one thing. The sliding window finds needles in the last 10% of the document as often as the others do, and almost never finds them in the middle:

- **Start:** 71% for the window, 95% for block-sparse
- **Middle:** 12% for the window, 93% for block-sparse
- **End:** 96% for both

Routing is weakest between 512k and 768k. That is the same range as the drop in the dense runs, so the cause is likely shared, and tracked in its own task.

## What the global tokens do

They carry a summary between blocks. With fewer than 32, accuracy falls sharply. With more than 64, only the cost grows.

```python
def block_sparse_mask(length: int, block: int = 4096, global_tokens: int = 64):
    """True where a query may attend to a key."""
    blocks = torch.arange(length) // block
    mask = blocks[:, None] == blocks[None, :]
    mask[:, :global_tokens] = True  # everyone reads the summary
    mask[:global_tokens, :] = True  # the summary reads everyone
    return mask
```

## Recommendation

1. Use block-sparse attention with 64 global tokens for every 1M-token run in the paper.
2. Keep routing as a comparison, not as a candidate.
3. Drop the sliding window from the main table, and explain it in one sentence.

## Limits

Two seeds are enough to rank the variants, but not to claim the 0.8 points between block-sparse and routing. We tested one model size. Raw results are in `runs/1m-sweep`.
"#;

const CONTAMINATION: &str = "\
Two of the 2026 documents look like they were on the web before our training cutoff. Compare n-gram overlap with the \
training index, and drop anything above 5%.";

const LICENCE: &str = "We cannot release anything until this is settled. The corpus terms are linked in the project notes.";

const LICENCE_ANSWER: &str = "\
Apache 2.0. I asked both partners this morning, and neither would touch the other one. I will add the notice to the \
repository.";

const LIMITATIONS: &str = "\
Half a page. Be direct about these three:

1. One model size
2. Synthetic needles are easier than real questions
3. No results past 1M tokens";

const LATENCY: &str =
    "Time to first token and tokens per second on one consumer GPU, at 128k and 256k.";

const FIGURE: &str =
    "One line per variant, ten depths on the x axis. It has to read in black and white.";

const FIGURE_R1: &str = "\
The figure is in `figures/depth.pdf`. Solid, dashed and dotted lines, no color.

Block-sparse and routing overlap for most of the range, so I offset the markers.";

const FIGURE_REVIEW: &str = "\
Reads well when printed. Two changes before it goes in:

- Start the y axis at 0. From 50 the window looks worse than it is.
- Label the lines directly, and drop the legend.";

const COST_BRIEF: &str =
    "Dollars, not relative units. Use the price of the machines that we really rent.";

const COST: &str = "\
## Cost per million input tokens

| Variant | GPU hours | Cost |
| --- | ---: | ---: |
| Sliding window | 0.02 | $0.05 |
| Block-sparse | 0.04 | $0.10 |
| Learned routing | 0.09 | $0.22 |

Prices are from our November invoice. Reading the document once and caching it cuts block-sparse to **$0.03** for every \
question after the first.";

const ABLATION: &str = "Does a bigger window close the gap with fewer global tokens? Same documents as the main table.";

const ABLATION_R1: &str = "\
## Window size

| Window | 32 global | 64 global |
| --- | ---: | ---: |
| 2k | 88.4 | 92.7 |
| 4k | 91.0 | 94.0 |
| 8k | 91.3 | 94.1 |

A bigger window does not replace global tokens. 4k is enough.";

const DROP: &str = "\
Every variant loses 2 to 3 points between 512k and 768k, then recovers. That is not what a capacity limit looks like.";

const DROP_QUESTION: &str = "\
The drop disappears when I rescale the rotary positions, but only with seed 1. Seed 2 still shows it.

May I spend about 6 GPU hours on a third seed, or should I first check that both seeds saw the same documents?";

const RESPONSE: &str = "\
Reviewer 2 will ask why anyone needs 1M tokens when retrieval exists. Answer it with an experiment before they do.";

const RESPONSE_QUESTION: &str = "\
Should the retriever index each document alone, or all 400 together? The second is harder, but closer to how people \
would use it.";

const ABSTRACT: &str = "150 words. Lead with the result, not the problem.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::Reader;
    use war_core::{ErrorCode, InboxKind, TaskStatus};
    use war_identity::PrivateIdentity;

    #[test]
    fn the_story_obeys_the_rules_and_fills_the_inbox() {
        let will = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
        let server = Server::research(will.public());
        let (state, me) = (server.state(), server.welcome().unwrap().identity.actor());
        let kinds: Vec<_> = war_core::inbox(&state, &me, now(), false)
            .iter()
            .filter(|i| !i.acked)
            .map(|i| i.kind)
            .collect();
        use InboxKind::*;
        for kind in [
            Assigned,
            SubmissionReceived,
            ReviewRequested,
            ReviewCompleted,
            QuestionAsked,
            QuestionAnswered,
        ] {
            assert!(kinds.contains(&kind), "{kind:?} is missing from {kinds:?}");
        }
        assert!(state.tasks.values().any(|t| t.is_blocked()));
        assert_eq!(
            server
                .presence()
                .iter()
                .filter(|p| p.task_id.is_some())
                .count(),
            2
        );

        // Every later move is legal too.
        let mut feed = server.feed();
        (0..5).for_each(|_| server.next_move());
        let events =
            std::iter::from_fn(|| feed.try_recv().ok()).filter(|u| matches!(u, Update::Event(_)));
        assert_eq!(events.count(), 5);
    }

    #[test]
    fn the_large_scenes_are_exactly_at_the_limits() {
        let will = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
        let refused = |server: &Server, command: Command| {
            server
                .command("demo-one-too-many".into(), command)
                .err()
                .and_then(|error| error.code())
        };

        let server = Server::many_tasks(will.public());
        let state = server.state();
        assert_eq!(state.tasks.len(), 10_000);
        assert!(state.tasks.values().map(|t| t.number).eq(1..=10_000));
        assert!(
            state
                .tasks
                .values()
                .all(|t| t.status == TaskStatus::Open && war_core::is_valid_id(&t.id))
        );
        let one_more = Command::CreateTask {
            title: "One more".into(),
            body: String::new(),
            project_id: None,
            priority: Priority::Normal,
            assignee: None,
        };
        assert_eq!(refused(&server, one_more), Some(ErrorCode::LimitExceeded));

        let server = Server::long_reading(will.public());
        let submission_id = server.state().submissions.keys().next().unwrap().clone();
        let answer = server.query(Query::Submission { submission_id });
        let Ok(QueryResult::Submission {
            submission,
            markdown,
        }) = answer
        else {
            panic!("the submission is missing");
        };
        assert_eq!(
            (markdown.len(), submission.body_bytes),
            (256 * 1024, 256 * 1024)
        );
        // Many blocks, or the reader would have nothing to virtualize.
        assert!(Reader::parse(&markdown).len() > 1_000);
        let one_byte_more = Command::SubmitWork {
            task_id: submission.task_id,
            claim_id: None,
            title: String::new(),
            body: markdown + "x",
            reviewers: vec![],
        };
        assert_eq!(
            refused(&server, one_byte_more),
            Some(ErrorCode::LimitExceeded)
        );
    }

    #[test]
    fn scenes_come_from_the_command_line() {
        let parse = |args: &[&str]| Scene::from_args(args.iter().map(|a| a.to_string()));
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(parse(&["--demo"]), Ok(Some(Scene::Inbox)));
        assert_eq!(parse(&["--demo", "tasks"]), Ok(Some(Scene::Tasks)));
        assert_eq!(parse(&["--demo=empty"]), Ok(Some(Scene::Empty)));
        assert_eq!(parse(&["--demo", "many-tasks"]), Ok(Some(Scene::ManyTasks)));
        assert_eq!(
            parse(&["--demo", "long-reading"]),
            Ok(Some(Scene::LongReading))
        );
        assert!(parse(&["--demo", "nope"]).is_err());
    }
}
