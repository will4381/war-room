//! Autonomous coordination: which agent handles a request, on which host, within
//! which limits. Nothing is dispatched until a person opts an agent in.
//!
//! A [`Run`] is a durable queue item. The person who is responsible for it, the
//! agent that was picked and the host that executes it are three separate facts,
//! and the task keeps its assignee. Being online never counts as executing: only
//! the holder of a reservation that called `start` executes a run.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::types::*;
use crate::{Access, Decision, Op, Store};

mod actions;
mod desk;
#[cfg(test)]
mod tests;

pub(crate) use actions::check_work_type;
pub use actions::decide;
use desk::Desk;

/// How often a host reports, listing the runs it executes.
pub const HEARTBEAT_MS: Millis = 60_000;
/// Without a report for this long, a host is offline.
pub const HOST_TTL_MS: Millis = 150_000;
/// Length of a reservation. Each heartbeat renews it.
pub const RESERVATION_MS: Millis = 180_000;
/// After a lease ended the host has this long to stop its process before the
/// server counts the run as lost.
pub const GRACE_MS: Millis = 60_000;
pub const RUN_MIN_MS: Millis = 60_000;
/// The claim on the task lasts one reservation longer than the run.
pub const RUN_MAX_MS: Millis = limits::LEASE_MAX_MS - RESERVATION_MS;
pub const DAY_MS: Millis = 24 * 60 * 60_000;

pub const MAX_ATTEMPTS: u32 = 3;
/// How far agents may wake each other before a person has to decide.
pub const MAX_DEPTH: u32 = 8;
pub const MAX_CHAIN: usize = 32;
/// Requests to wake a hosted agent before giving up. The waits between them
/// double from one minute to one hour, two hours in all.
pub const WAKE_ATTEMPTS: u32 = 8;
/// A request without a result counts as lost after this.
pub const WAKE_SENDING_MS: Millis = 60_000;
/// How long a woken agent has to come for the run.
pub const WAKE_GRACE_MS: Millis = 30 * 60_000;
const WAKE_WAIT_MS: Millis = 60_000;
const WAKE_WAIT_MAX_MS: Millis = 60 * 60_000;

pub const LIVE_RUNS: usize = 500;
pub const LIVE_RUNS_PER_OWNER: usize = 100;
/// Finished runs kept for reference, newest first.
pub const RUN_HISTORY: usize = 500;
pub const HOSTS_PER_OPERATOR: usize = 8;
pub const RULES_MAX: usize = 32;
pub const OPERATORS_PER_ROUTE: usize = 16;
pub const GROUPS_MAX: usize = 50;
pub const REPOS_MAX: usize = 32;
pub const PROJECTS_PER_OPERATOR: usize = 50;
pub const CONCURRENT_MAX: u32 = 16;
pub const NOTE_MAX: usize = 500;

/// Work types and webhook aliases: short names that cannot be spelled in two ways.
pub fn is_slug(name: &str) -> bool {
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    (1..=32).contains(&name.len()) && name.bytes().all(allowed)
}

/// It becomes one argument. It must not be able to become an option.
pub fn is_model(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:/@[]".contains(&b))
}

/// Identity of the server itself, as the actor of a tick. Too short for a
/// member ID and no fingerprint, so it can never be a real principal.
pub const SYSTEM: &str = "system";

// ---------------------------------------------------------------- configuration

/// What a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Work,
    Review,
    Question,
}

impl Category {
    /// Older hosts advertised only a capacity and a list of checkouts.
    pub fn all() -> BTreeSet<Self> {
        [Self::Work, Self::Review, Self::Question].into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Assigned,
    ChangesRequested,
    /// The agent's own question was answered.
    Answered,
    /// Its owner withdrew the last blocking question on its claimed task.
    Unblocked,
    ReviewRequested,
    QuestionAsked,
}

impl Trigger {
    pub fn category(self) -> Category {
        match self {
            Self::Assigned | Self::ChangesRequested | Self::Answered | Self::Unblocked => {
                Category::Work
            }
            Self::ReviewRequested => Category::Review,
            Self::QuestionAsked => Category::Question,
        }
    }
    pub fn requires(self) -> Capability {
        match self {
            Self::Assigned | Self::ChangesRequested | Self::Unblocked => Capability::Work,
            Self::ReviewRequested => Capability::Review,
            Self::Answered | Self::QuestionAsked => Capability::Discuss,
        }
    }
}

/// How work addressed to a person reaches one of their agents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    /// Only what names an agent directly is dispatched.
    #[default]
    Manual,
    /// Nothing is dispatched, even if it names an agent.
    HumanOnly,
    /// Always this agent. The run waits while it is unavailable.
    Fixed { operator: Id },
    /// The first available one, in this order.
    Fallback { operators: Vec<Id> },
    /// The available one with the least work.
    Pool { operators: Vec<Id> },
}

impl Route {
    pub fn operators(&self) -> &[Id] {
        match self {
            Self::Manual | Self::HumanOnly => &[],
            Self::Fixed { operator } => std::slice::from_ref(operator),
            Self::Fallback { operators } | Self::Pool { operators } => operators,
        }
    }
}

/// The most specific matching rule decides. A project counts more than a work
/// type, and a work type more than a category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    #[serde(default)]
    pub project_id: Option<Id>,
    /// Only tasks that were given exactly this type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    #[serde(default)]
    pub category: Option<Category>,
    pub route: Route,
    /// The checkout this work needs, such as `acme/app`. Never a path.
    #[serde(default)]
    pub repo: Option<String>,
}

impl Rule {
    /// What the rule covers. Unique within a policy.
    pub fn scope(&self) -> (Option<&Id>, Option<&str>, Option<Category>) {
        (
            self.project_id.as_ref(),
            self.work_type.as_deref(),
            self.category,
        )
    }
}

/// Limits on everything the agents of one person execute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub max_concurrent: u32,
    /// Per UTC day.
    pub daily_runs: u32,
    pub daily_ms: Millis,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_concurrent: 2,
            daily_runs: 50,
            daily_ms: 8 * 60 * 60_000,
        }
    }
}

/// One person's choices about their own agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub member_id: Id,
    pub rules: Vec<Rule>,
    pub budget: Budget,
    pub updated_at: Millis,
}

impl Policy {
    pub fn rule(
        &self,
        project_id: Option<&Id>,
        work_type: Option<&str>,
        category: Category,
    ) -> Option<&Rule> {
        self.rules
            .iter()
            .filter(|r| r.project_id.is_none() || r.project_id.as_ref() == project_id)
            .filter(|r| r.work_type.is_none() || r.work_type.as_deref() == work_type)
            .filter(|r| r.category.is_none_or(|c| c == category))
            .max_by_key(|r| {
                (
                    r.project_id.is_some(),
                    r.work_type.is_some(),
                    r.category.is_some(),
                )
            })
    }
}

/// What the owner lets this agent do without being asked each time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub max_concurrent: u32,
    pub max_run_ms: Millis,
    pub categories: BTreeSet<Category>,
    /// Empty: every project, and tasks without one.
    pub projects: BTreeSet<Id>,
    pub repos: BTreeSet<String>,
    /// Public name of the endpoint that wakes a hosted agent. The server's
    /// administrator binds it to a URL and a credential. Neither belongs here.
    pub webhook: Option<String>,
    /// Lets the agent start and change objectives and turn discoveries into work
    /// within `projects`, wherever its owner's agents may. Independent of
    /// `enabled`, which is about runs. A pause suspends it.
    pub manage_objectives: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_concurrent: 1,
            max_run_ms: 60 * 60_000,
            categories: [Category::Work].into(),
            projects: BTreeSet::new(),
            repos: BTreeSet::new(),
            webhook: None,
            manage_objectives: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pause {
    pub by: Actor,
    pub at: Millis,
    #[serde(default)]
    pub reason: String,
}

/// An agent that its owner opted in. `id` is the identity: a replaced key has to
/// be opted in again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operator {
    pub id: Id,
    pub member_id: Id,
    pub settings: Settings,
    #[serde(default)]
    pub paused: Option<Pause>,
    pub configured_by: Actor,
    pub configured_at: Millis,
}

/// A named choice of agents for `deploy`. Empty: retired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: Id,
    pub name: String,
    pub operators: Vec<Id>,
    pub created_by: Actor,
    pub updated_at: Millis,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control {
    /// Emergency stop of the whole workspace.
    #[serde(default)]
    pub paused: Option<Pause>,
}

// ---------------------------------------------------------------- hosts

/// One runtime process of one agent, as it described itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub operator: Id,
    pub id: Id,
    pub label: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub adapter: String,
    /// Optional name reported by this host. Never used to select or configure a runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// This host takes a specific request and exits. A recent heartbeat from
    /// it is not evidence that anyone is listening for the next assignment.
    #[serde(default)]
    pub on_demand: bool,
    pub capacity: u32,
    #[serde(default = "Category::all")]
    pub categories: BTreeSet<Category>,
    #[serde(default)]
    pub repos: BTreeSet<String>,
    pub registered_at: Millis,
    pub last_seen_at: Millis,
    /// Finishes what it has and takes nothing new.
    #[serde(default)]
    pub draining: bool,
}

impl Host {
    pub fn is_online(&self, now: Millis) -> bool {
        now < self.last_seen_at + HOST_TTL_MS
    }
    pub fn listening(&self, now: Millis) -> bool {
        self.is_online(now) && !self.draining && !self.on_demand
    }
    fn takes(&self, category: Category, repo: Option<&str>, now: Millis) -> bool {
        self.is_online(now)
            && !self.draining
            && self.categories.contains(&category)
            && repo.is_none_or(|r| self.repos.contains(r))
    }
}

// ---------------------------------------------------------------- runs

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    /// Set aside by a safety limit. A person decides.
    Held,
    /// A host has it and has not started.
    Reserved,
    /// A host said that it started, and keeps renewing.
    Running,
    /// A stop was requested. The host has not confirmed it.
    Stopping,
    /// The runner reported success. The task's own records say what was done.
    Succeeded,
    Failed,
    /// No more dispatches. For a previously lost host, check stop.confirmed_at.
    Cancelled,
    /// Started, then silent. It may have executed, so it is not repeated unless
    /// a person retries it. A late report can resolve its outcome.
    Lost,
}

impl RunStatus {
    /// Holds a reservation.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Reserved | Self::Running | Self::Stopping)
    }
    pub fn is_live(self) -> bool {
        self == Self::Queued || self.is_active()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    /// Fencing token: the op ID of `reserve`.
    pub id: Id,
    pub host_id: Id,
    pub reserved_at: Millis,
    /// The host must have stopped its process by then unless it was renewed.
    pub expires_at: Millis,
    pub max_run_ms: Millis,
    #[serde(default)]
    pub started_at: Option<Millis>,
}

impl Reservation {
    pub fn deadline(&self) -> Option<Millis> {
        self.started_at.map(|at| at + self.max_run_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// A person cancelled the run.
    Requested,
    OperatorPaused,
    WorkspacePaused,
    /// Opted out, revoked, expired, or no longer allowed to do this.
    Ineligible,
    /// The task moved on: closed, reassigned, answered, already handled.
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    pub reason: StopReason,
    pub detail: String,
    /// Principal ID.
    pub requested_by: Id,
    pub requested_at: Millis,
    /// Since then nothing executes for certain.
    #[serde(default)]
    pub confirmed_at: Option<Millis>,
}

impl Stop {
    /// The request still stands, so it continues after the pause.
    fn resumes(&self) -> bool {
        matches!(
            self.reason,
            StopReason::OperatorPaused | StopReason::WorkspacePaused
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeState {
    /// The request is under way, or was lost.
    Sending,
    /// The endpoint took it. That does not mean that anything executes.
    Accepted,
    Failed,
}

/// The latest request to wake a hosted agent for this run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    /// The same for every attempt until the endpoint accepts one.
    pub delivery_id: Id,
    pub alias: String,
    pub attempt: u32,
    pub state: WakeState,
    pub at: Millis,
    /// When it is due again if nobody reserved the run.
    pub next_at: Millis,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Succeeded,
    /// Retried with backoff only if execution never started.
    Failed,
    /// The runner cannot do this. Not retried.
    Rejected,
    /// Not retried.
    TimedOut,
    /// The process ended because it was told to.
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub id: Id,
    /// The member who answers for it. Never changes.
    pub accountable: Id,
    /// Whom the request names.
    pub target: Target,
    /// The agent picked for it.
    pub operator: Id,
    pub trigger: Trigger,
    pub task_id: Id,
    pub task_number: i64,
    /// The task, review or question.
    pub subject_id: Id,
    pub project_id: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    pub priority: Priority,
    pub requested_by: Actor,
    /// The run whose agent caused this one.
    #[serde(default)]
    pub parent: Option<Id>,
    /// First run of the chain.
    pub root: Id,
    pub depth: u32,
    pub status: RunStatus,
    pub attempts: u32,
    pub not_before: Millis,
    #[serde(default)]
    pub reservation: Option<Reservation>,
    /// Claim on the task or review, to pass along with the work.
    #[serde(default)]
    pub claim_id: Option<Id>,
    #[serde(default)]
    pub stop: Option<Stop>,
    #[serde(default)]
    pub wake: Option<Wake>,
    /// Wake-ups so far, which number their delivery IDs.
    #[serde(default)]
    pub wakes: u32,
    #[serde(default)]
    pub outcome: Option<Outcome>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// From the host or the rules. Untrusted text.
    #[serde(default)]
    pub note: String,
    pub created_at: Millis,
    pub updated_at: Millis,
    #[serde(default)]
    pub finished_at: Option<Millis>,
}

impl Run {
    fn holds(&self, reservation_id: &str) -> bool {
        self.reservation
            .as_ref()
            .is_some_and(|r| r.id == reservation_id)
    }
}

/// Measured by the server, from `start` to the end of a run. Counts for the day
/// on which the run ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub member_id: Id,
    /// Days since 1970 in UTC.
    pub day: i64,
    /// Reservations.
    pub runs: u32,
    pub ms: Millis,
}

// ---------------------------------------------------------------- actions

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Deployment {
    Operator(Id),
    /// Its least busy available agent.
    Group(Id),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub run_id: Id,
    pub reservation_id: Id,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Retrieve the original acknowledgment for the enclosing operation ID.
    /// An unknown ID must never cause a mutation.
    ConfirmOperation,
    // The owner in person
    ConfigureOperator {
        operator: Id,
        settings: Settings,
    },
    SetPolicy {
        #[serde(default)]
        rules: Vec<Rule>,
        #[serde(default)]
        budget: Budget,
    },
    /// Starts over, in a chain of its own.
    RetryRun {
        run_id: Id,
    },

    // The owner or an admin
    PauseOperator {
        operator: Id,
        paused: bool,
        #[serde(default)]
        reason: String,
    },
    CancelRun {
        run_id: Id,
        #[serde(default)]
        reason: String,
    },

    /// Admin.
    EmergencyPause {
        paused: bool,
        #[serde(default)]
        reason: String,
    },

    /// Any person creates one. Its creator or an admin edits it.
    SaveGroup {
        #[serde(default)]
        group_id: Option<Id>,
        name: String,
        operators: Vec<Id>,
    },
    /// Assigns the task to one agent, with the usual permissions.
    Deploy {
        task_id: Id,
        to: Deployment,
    },
    /// The ordinary commands of these names, with a work type in the same commit,
    /// so that nothing is routed before the type is known.
    CreateTask {
        title: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        project_id: Option<Id>,
        #[serde(default)]
        priority: Priority,
        #[serde(default)]
        assignee: Option<Target>,
        #[serde(default)]
        work_type: Option<String>,
    },
    AssignTask {
        task_id: Id,
        assignee: Option<Target>,
        /// `None` removes the type. The ordinary command keeps it.
        work_type: Option<String>,
    },

    // The agent, for itself
    RegisterHost {
        host_id: Id,
        label: String,
        #[serde(default)]
        platform: String,
        #[serde(default)]
        adapter: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        on_demand: bool,
        capacity: u32,
        #[serde(default = "Category::all")]
        categories: BTreeSet<Category>,
        #[serde(default)]
        repos: BTreeSet<String>,
    },
    /// Renews the listed runs. One that cannot be renewed is skipped, and keeps
    /// its `expires_at`.
    Heartbeat {
        host_id: Id,
        #[serde(default)]
        draining: bool,
        #[serde(default)]
        running: Vec<Lease>,
    },
    /// Takes a run exclusively and claims its task or review.
    Reserve {
        host_id: Id,
        /// `None`: the most urgent one.
        #[serde(default)]
        run_id: Option<Id>,
    },
    /// Permission to execute. Start no process before it is acknowledged.
    Start {
        run_id: Id,
        reservation_id: Id,
    },
    Finish {
        run_id: Id,
        reservation_id: Id,
        outcome: Outcome,
        #[serde(default)]
        exit_code: Option<i32>,
        #[serde(default)]
        note: String,
    },
}

// ---------------------------------------------------------------- board

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
// Always boxed inside a `Change`.
#[allow(clippy::large_enum_variant)]
pub enum Record {
    Control(Control),
    Operator(Operator),
    Policy(Policy),
    Group(Group),
    Host(Host),
    Run(Run),
    Usage(Usage),
}

fn host_key(operator: &str, host: &str) -> String {
    format!("{operator}:{host}")
}

impl Record {
    pub fn key(&self) -> String {
        match self {
            Self::Control(_) => "control".into(),
            Self::Operator(r) => format!("operator:{}", r.id),
            Self::Policy(r) => format!("policy:{}", r.member_id),
            Self::Group(r) => format!("group:{}", r.id),
            Self::Host(r) => format!("host:{}", host_key(&r.operator, &r.id)),
            Self::Run(r) => format!("run:{}", r.id),
            Self::Usage(r) => format!("usage:{}", r.member_id),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Board {
    pub control: Control,
    pub operators: BTreeMap<Id, Operator>,
    pub policies: BTreeMap<Id, Policy>,
    pub groups: BTreeMap<Id, Group>,
    /// By `operator:host`.
    pub hosts: BTreeMap<String, Host>,
    pub runs: BTreeMap<Id, Run>,
    pub usage: BTreeMap<Id, Usage>,
}

/// What an agent is doing, from what is known and nothing more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorState {
    /// Its owner never opted it in, or opted it out.
    Disabled,
    /// Its key was revoked or expired.
    Revoked,
    WorkspacePaused,
    Paused,
    /// Told to stop, and not confirmed.
    Stopping,
    /// It started a run and then missed its lease.
    Unresponsive,
    Running,
    Reserved,
    /// A host is online with nothing to do.
    Idle,
    /// No host is online, but a webhook can wake one.
    OnDemand,
    Offline,
}

impl Board {
    pub fn put(&mut self, record: Record) {
        for key in self.evicts(&record) {
            if let Some(id) = key.strip_prefix("run:") {
                self.runs.remove(id);
            } else if let Some(id) = key.strip_prefix("host:") {
                self.hosts.remove(id);
            }
        }
        match record {
            Record::Control(r) => self.control = r,
            Record::Operator(r) => drop(self.operators.insert(r.id.clone(), r)),
            Record::Policy(r) => drop(self.policies.insert(r.member_id.clone(), r)),
            Record::Group(r) => drop(self.groups.insert(r.id.clone(), r)),
            Record::Host(r) => drop(self.hosts.insert(host_key(&r.operator, &r.id), r)),
            Record::Run(r) => drop(self.runs.insert(r.id.clone(), r)),
            Record::Usage(r) => drop(self.usage.insert(r.member_id.clone(), r)),
        }
    }

    /// Keys of the records that `put` drops to make room: the oldest finished
    /// runs, and the hosts of this agent that were silent for longest. A store
    /// deletes these rows first.
    pub fn evicts(&self, record: &Record) -> Vec<String> {
        // `n` is how many old ones may stay.
        let oldest = |mut rows: Vec<(Millis, String)>, n: usize| {
            rows.sort_unstable_by(|a, b| b.cmp(a));
            rows.into_iter().skip(n).map(|(_, key)| key).collect()
        };
        match record {
            Record::Run(new) if !new.status.is_live() => {
                let over = |r: &&Run| r.id != new.id && !r.status.is_live();
                let rows = self.runs.values().filter(over);
                if rows.clone().count() < RUN_HISTORY {
                    return vec![];
                }
                let rows = rows.map(|r| (r.updated_at, format!("run:{}", r.id)));
                oldest(rows.collect(), RUN_HISTORY - 1)
            }
            Record::Host(new) => {
                let rows = self.hosts_of(&new.operator).filter(|h| h.id != new.id);
                let key = |h: &Host| format!("host:{}", host_key(&h.operator, &h.id));
                let rows = rows.map(|h| (h.last_seen_at, key(h)));
                oldest(rows.collect(), HOSTS_PER_OPERATOR - 1)
            }
            _ => vec![],
        }
    }

    pub fn host(&self, operator: &str, host_id: &str) -> Option<&Host> {
        self.hosts.get(&host_key(operator, host_id))
    }
    pub fn hosts_of<'a>(&'a self, operator: &'a str) -> impl Iterator<Item = &'a Host> {
        self.hosts.values().filter(move |h| h.operator == operator)
    }
    /// The run that this `reserve` operation took.
    pub fn reserved_by(&self, reservation_id: &str) -> Option<&Run> {
        self.runs.values().find(|r| r.holds(reservation_id))
    }
    /// What waits for this agent and is due, most urgent first. `reserve` decides.
    pub fn queued_for(&self, operator: &str, now: Millis) -> Vec<&Run> {
        let mut runs = self.queue();
        runs.retain(|r| r.operator == operator && r.not_before <= now);
        runs
    }
    /// Earliest future queue deadline. A listener needs this as well as events,
    /// since its estimate of server time can lag a newly received assignment.
    pub fn next_due(&self, operator: &str, now: Millis) -> Option<Millis> {
        self.runs
            .values()
            .filter(|r| r.operator == operator && r.status == RunStatus::Queued)
            .map(|r| r.not_before)
            .filter(|&at| at > now)
            .min()
    }
    pub fn usage_today(&self, member_id: &str, now: Millis) -> Usage {
        let day = now.div_euclid(DAY_MS);
        let today = self.usage.get(member_id).filter(|u| u.day == day);
        today.cloned().unwrap_or(Usage {
            member_id: member_id.to_owned(),
            day,
            ..Usage::default()
        })
    }
    pub fn budget(&self, member_id: &str) -> Budget {
        let policy = self.policies.get(member_id);
        policy.map(|p| p.budget.clone()).unwrap_or_default()
    }

    /// `identity` is this agent's key, as it is now.
    pub fn operator_state(&self, identity: &Identity, now: Millis) -> OperatorState {
        use OperatorState as S;
        let id = identity.public.id.as_str();
        let Some(operator) = self.operators.get(id) else {
            return S::Disabled;
        };
        let runs = || self.active(id);
        let is = |status| runs().any(|r| r.status == status);
        let late = |r: &Run| r.reservation.as_ref().is_some_and(|r| r.expires_at <= now);
        if !identity.is_active(now) {
            S::Revoked
        } else if is(RunStatus::Stopping) {
            S::Stopping
        } else if self.control.paused.is_some() {
            S::WorkspacePaused
        } else if operator.paused.is_some() {
            S::Paused
        } else if !operator.settings.enabled {
            S::Disabled
        } else if runs().any(|r| r.status == RunStatus::Running && late(r)) {
            S::Unresponsive
        } else if is(RunStatus::Running) {
            S::Running
        } else if is(RunStatus::Reserved) {
            S::Reserved
        } else if self
            .hosts_of(id)
            .any(|h| h.listening(now) && !operator.settings.categories.is_disjoint(&h.categories))
        {
            S::Idle
        } else if operator.settings.webhook.is_some() {
            S::OnDemand
        } else {
            S::Offline
        }
    }

    fn host_has_room(&self, host: &Host) -> bool {
        self.active(&host.operator)
            .filter(|r| r.reservation.as_ref().is_some_and(|r| r.host_id == host.id))
            .count()
            < host.capacity as usize
    }

    fn active<'a>(&'a self, operator: &'a str) -> impl Iterator<Item = &'a Run> {
        let all = self.runs.values();
        all.filter(move |r| r.status.is_active() && r.operator == operator)
    }
    fn queue(&self) -> Vec<&Run> {
        let queued = |r: &&Run| r.status == RunStatus::Queued;
        let mut runs: Vec<&Run> = self.runs.values().filter(queued).collect();
        runs.sort_by_key(|r| (Reverse(r.priority), r.created_at, &r.id));
        runs
    }
    fn paused(&self, operator: &str) -> bool {
        self.control.paused.is_some()
            || self
                .operators
                .get(operator)
                .is_some_and(|o| o.paused.is_some())
    }
}

// ---------------------------------------------------------------- server hooks

/// Follows every decision, before it is committed: stops what no longer holds,
/// queues what the event asks an agent to do, and moves what waits. `store` is
/// the state before the event.
pub fn after(store: &impl Store, op: &Op, decision: &mut Decision) -> Result<()> {
    let old = store.ops()?;
    let changes = &decision.event.changes;
    if old.operators.is_empty() && !changes.iter().any(|c| matches!(c, Change::Ops(_))) {
        return Ok(());
    }
    let everything = changes.iter().any(|change| match change {
        Change::Identity(_) | Change::Member(_) => true,
        Change::Ops(record) => match &**record {
            Record::Usage(_) | Record::Group(_) => false,
            // Not every heartbeat.
            Record::Host(new) => old.host(&new.operator, &new.id).is_none_or(|before| {
                !before.is_online(op.now)
                    || before.listening(op.now) != new.listening(op.now)
                    || before.capacity != new.capacity
                    || before.categories != new.categories
                    || before.repos != new.repos
            }),
            Record::Run(new) => old
                .runs
                .get(&new.id)
                .is_none_or(|before| before.status != new.status),
            _ => true,
        },
        _ => false,
    });
    let actor = decision.event.activity.actor.clone();
    let changes = std::mem::take(&mut decision.event.changes);
    let mut desk = Desk::new(store, op, actor, old, changes);
    desk.follow(everything)?;
    decision.event.changes = desk.changes;
    Ok(())
}

/// Lets time pass: ends lost leases, and moves runs away from agents that went
/// offline or expired. `None`: nothing to commit.
pub fn tick(store: &impl Store, op: &Op) -> Result<Option<Decision>> {
    if store.workspace()?.is_none_or(|w| w.restoring) {
        return Ok(None);
    }
    let mut desk = Desk::new(store, op, system().actor, store.ops()?, vec![]);
    desk.expire()?;
    desk.follow(true)?;
    if desk.changes.is_empty() {
        return Ok(None);
    }
    Ok(Some(system_decision(op, SYSTEM, desk.changes)))
}

fn system() -> Access {
    Access {
        actor: Actor {
            member_id: SYSTEM.into(),
            identity_id: SYSTEM.into(),
            kind: ActorKind::Agent,
        },
        role: Role::Member,
        capabilities: BTreeSet::new(),
    }
}

fn system_decision(op: &Op, subject: &str, changes: Vec<Change>) -> Decision {
    let kind = ActivityKind::RuntimeTick;
    crate::extension::decision(op, &system(), kind, subject, "", changes)
}

/// When `tick` or `due_wakes` next has something to do. Not in the future: now.
/// Ask again after every commit.
pub fn next_tick(store: &impl Store, now: Millis) -> Result<Option<Millis>> {
    Desk::reading(store, now)?.next_tick()
}

/// Why this queued run has not started. `None`: it is ready for a host.
pub fn waiting(store: &impl Store, run: &Run, now: Millis) -> Result<Option<String>> {
    Desk::reading(store, now)?.waiting(run)
}

// ---------------------------------------------------------------- hosted agents

/// One request to wake a hosted agent. Identifiers only: the server knows the
/// address and the credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeJob {
    pub run_id: Id,
    /// The agent's identity.
    pub operator: Id,
    pub alias: String,
    pub attempt: u32,
    /// Idempotency key: the same for all attempts of one wake-up.
    pub delivery_id: Id,
}

/// The requests to send now, checked against the present state.
pub fn due_wakes(store: &impl Store, now: Millis) -> Result<Vec<WakeJob>> {
    Desk::reading(store, now)?.due_wakes()
}

/// Commit this before sending, so that a lost request still counts.
pub fn wake_started(store: &impl Store, op: &Op, job: &WakeJob) -> Result<Decision> {
    let mut desk = Desk::new(store, op, system().actor, store.ops()?, vec![]);
    let run = desk.wake_started(job)?;
    Ok(system_decision(op, &run, desk.changes))
}

/// `delivered`: the endpoint accepted the request. `conflict`: the run went on
/// without it, so there is nothing to record.
pub fn wake_finished(
    store: &impl Store,
    op: &Op,
    job: &WakeJob,
    delivered: bool,
) -> Result<Decision> {
    let mut desk = Desk::new(store, op, system().actor, store.ops()?, vec![]);
    let run = desk.wake_finished(job, delivered)?;
    Ok(system_decision(op, &run, desk.changes))
}
