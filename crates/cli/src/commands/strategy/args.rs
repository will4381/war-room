//! The strategy command surface. `docs/v2-strategy.md` documents it.

use crate::args::{Body, Description, PriorityArg};
use clap::{Args, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// Outcomes with success criteria, evidence, branches and grouped tasks
    #[command(visible_alias = "objective")]
    Objectives {
        #[command(subcommand)]
        action: Option<ObjectiveCmd>,
    },
    /// What waits for what, and what is unlocked
    #[command(visible_alias = "deps")]
    Dependencies {
        #[command(subcommand)]
        action: Option<DependencyCmd>,
    },
    /// Record an opportunity, threat, unknown, blocker, insight or capability
    Discover(Discover),
    /// Triage discoveries and turn them into work
    #[command(visible_alias = "discovery")]
    Discoveries {
        #[command(subcommand)]
        action: Option<DiscoveryCmd>,
    },
    /// Choices that named people agree to
    #[command(visible_alias = "decision")]
    Decisions {
        #[command(subcommand)]
        action: Option<DecisionCmd>,
    },
    /// Independent findings, optionally concealed until all are in
    #[command(visible_alias = "investigation")]
    Investigations {
        #[command(subcommand)]
        action: Option<InvestigationCmd>,
    },
}

/// How a task fits the plan.
#[derive(Args)]
pub(crate) struct Place {
    /// What the task is responsible for within the objective
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub role: String,
    /// The objective can complete without it
    #[arg(long)]
    pub optional: bool,
}

#[derive(Args)]
pub(crate) struct NewObjective {
    #[arg(required_unless_present = "input")]
    pub title: Option<String>,
    /// The state of the world that is wanted
    #[arg(long, value_name = "TEXT", required_unless_present = "input")]
    pub outcome: Option<String>,
    /// How to tell that it was reached. Repeat for more
    #[arg(
        long = "criterion",
        value_name = "TEXT",
        required_unless_present = "input"
    )]
    pub criteria: Vec<String>,
    /// Project ID or name
    #[arg(long, short, hide = true)]
    pub project: Option<String>,
    /// Make it a branch of this objective
    #[arg(long, value_name = "OBJECTIVE")]
    pub parent: Option<String>,
    /// The parent can complete without this branch
    #[arg(long, requires = "parent")]
    pub optional: bool,
    /// Participant name, ID or `me`. Repeat for more
    #[arg(long, value_name = "WHO")]
    pub responsible: Vec<String>,
    /// Wait for this objective (O2) or task (#12). Repeat for more
    #[arg(long, value_name = "WORK")]
    pub after: Vec<String>,
    /// Leave it as a proposal. Always the case for agents that may not manage objectives
    #[arg(long)]
    pub propose: bool,
    /// Read all of it as JSON from a file, or - for stdin
    #[arg(long, value_name = "PATH", conflicts_with_all = ["title", "outcome", "criteria", "project", "parent", "optional", "responsible", "after", "propose"])]
    pub input: Option<PathBuf>,
}

#[derive(Subcommand)]
pub(crate) enum ObjectiveCmd {
    /// List objectives with their progress
    List {
        /// Include completed and abandoned ones
        #[arg(long)]
        all: bool,
    },
    /// Show criteria, tasks, what is ready and what is missing
    Show { objective: String },
    /// Create an objective, or a branch of one
    Create(NewObjective),
    /// Change the text or the responsible participants
    #[command(group = clap::ArgGroup::new("change").multiple(true).required(true))]
    Edit {
        objective: String,
        #[arg(long, group = "change")]
        title: Option<String>,
        #[arg(long, value_name = "TEXT", group = "change")]
        outcome: Option<String>,
        /// The new full list. Unchanged criteria keep their evidence
        #[arg(long = "criterion", value_name = "TEXT", group = "change")]
        criteria: Vec<String>,
        /// The new full list
        #[arg(long, value_name = "WHO", group = "change")]
        responsible: Vec<String>,
    },
    /// Make it a branch of another objective, or top level
    Move {
        objective: String,
        #[arg(
            long,
            value_name = "OBJECTIVE",
            required_unless_present = "top",
            conflicts_with = "top"
        )]
        parent: Option<String>,
        #[arg(long, conflicts_with = "optional")]
        top: bool,
        /// The parent can complete without this branch
        #[arg(long)]
        optional: bool,
    },
    /// Accept a proposal (people, and agents that may manage objectives)
    Start { objective: String },
    /// Meet a criterion with evidence that others can check
    Prove {
        objective: String,
        /// Criterion number
        criterion: u32,
        /// `SUMMARY :: SOURCE`, where SOURCE is #12, F3, I2, submission:ID, comment:ID or a URL
        #[arg(long, short, value_name = "TEXT", required_unless_present = "retract")]
        evidence: Vec<String>,
        #[arg(long, value_name = "TEXT", default_value = "")]
        note: String,
        /// Take the evidence back
        #[arg(long, conflicts_with = "evidence")]
        retract: bool,
    },
    /// Complete it once every criterion has evidence and nothing is missing
    Complete {
        objective: String,
        #[arg(long, value_name = "TEXT", default_value = "")]
        note: String,
    },
    /// Give up on an objective or branch
    Abandon { objective: String, reason: String },
    /// Reopen a completed or abandoned objective
    Reopen { objective: String },
    /// Create an ordinary task inside an objective
    Task {
        objective: String,
        title: String,
        /// Assign it: participant name, ID or `me`
        #[arg(long, short, value_name = "WHO")]
        assignee: Option<String>,
        #[arg(long, value_enum, default_value_t = PriorityArg::Normal)]
        priority: PriorityArg,
        /// Work type used by the assignee's routing rules
        #[arg(long, value_parser = crate::args::work_type)]
        work_type: Option<String>,
        /// Wait for this objective (O2) or task (#12). Repeat for more
        #[arg(long, value_name = "WORK")]
        after: Vec<String>,
        #[command(flatten)]
        place: Place,
        #[command(flatten)]
        description: Description,
    },
    /// Put an existing task into an objective, or change its place there
    Link {
        objective: String,
        task: String,
        #[command(flatten)]
        place: Place,
    },
    /// Take a task out of its objective
    Unlink { task: String },
    /// Report something outside the workspace that holds it up
    Block {
        objective: String,
        reason: String,
        /// It only holds up this task
        #[arg(long)]
        task: Option<String>,
    },
    /// Clear a blocker
    Unblock {
        objective: String,
        /// Blocker number from `show`, or ID
        blocker: String,
        #[arg(long, value_name = "TEXT", default_value = "")]
        note: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum DependencyCmd {
    /// List dependencies, optionally of one objective or task
    List { work: Option<String> },
    /// Make WORK wait. Both are an objective (O2) or a task (#12)
    Add {
        work: String,
        #[arg(long = "on", value_name = "WORK")]
        on: String,
        /// Inform only; do not hold back the start
        #[arg(long)]
        optional: bool,
    },
    /// Remove a dependency
    Remove {
        work: String,
        #[arg(long = "on", value_name = "WORK")]
        on: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum KindArg {
    Opportunity,
    Threat,
    Unknown,
    Blocker,
    Insight,
    Capability,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum LevelArg {
    Low,
    Medium,
    High,
}

#[derive(Args)]
pub(crate) struct Discover {
    #[arg(value_enum, required_unless_present = "input")]
    pub kind: Option<KindArg>,
    #[arg(required_unless_present = "input")]
    pub title: Option<String>,
    #[command(flatten)]
    pub description: Description,
    /// `SUMMARY`, or `SUMMARY :: SOURCE` with #12, F3, I2, submission:ID, comment:ID or a URL
    #[arg(long, short, value_name = "TEXT")]
    pub evidence: Vec<String>,
    #[arg(long, value_enum, default_value_t = LevelArg::Medium)]
    pub confidence: LevelArg,
    /// What is not known
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub uncertainty: String,
    #[arg(long, value_enum, default_value_t = LevelArg::Medium)]
    pub impact: LevelArg,
    /// Who or what it affects
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub impact_detail: String,
    /// Suggested next action. Nothing starts by itself
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub next: String,
    #[arg(long, value_name = "OBJECTIVE")]
    pub objective: Option<String>,
    /// Project ID or name
    #[arg(long, short, hide = true)]
    pub project: Option<String>,
    /// Read all of it as JSON from a file, or - for stdin
    #[arg(long, value_name = "PATH", conflicts_with_all = ["kind", "title", "body", "file", "evidence", "confidence", "uncertainty", "impact", "impact_detail", "next", "objective", "project"])]
    pub input: Option<PathBuf>,
}

#[derive(Subcommand)]
pub(crate) enum DiscoveryCmd {
    /// List discoveries, newest first
    List {
        /// Include dismissed and converted ones
        #[arg(long)]
        all: bool,
        #[arg(long, value_enum)]
        kind: Option<KindArg>,
        #[arg(long, value_name = "OBJECTIVE")]
        objective: Option<String>,
    },
    Show {
        discovery: String,
    },
    /// Mark it as being investigated. See `war investigations open --discovery`
    Investigate {
        discovery: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Keep it for later
    Save {
        discovery: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Mark it for discussion, starting with this remark
    Discuss {
        discovery: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    Dismiss {
        discovery: String,
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Add a remark
    Remark {
        discovery: String,
        #[command(flatten)]
        body: Body,
    },
    /// Turn it into an ordinary task (people, and agents that may manage objectives). Shows the task until --confirm
    Task {
        discovery: String,
        /// Defaults to the suggested next action
        #[arg(long)]
        title: Option<String>,
        #[command(flatten)]
        description: Description,
        #[arg(long, value_name = "OBJECTIVE")]
        objective: Option<String>,
        /// Participant name, ID or `me`
        #[arg(long, short, value_name = "WHO")]
        assignee: Option<String>,
        #[arg(long, value_enum, default_value_t = PriorityArg::Normal)]
        priority: PriorityArg,
        #[arg(long)]
        confirm: bool,
    },
    /// Turn it into an objective (people, and agents that may manage objectives). Shows it until --confirm
    Objective {
        discovery: String,
        /// Defaults to the title of the discovery
        #[arg(long)]
        title: Option<String>,
        #[arg(long, value_name = "TEXT")]
        outcome: String,
        #[arg(long = "criterion", value_name = "TEXT", required = true)]
        criteria: Vec<String>,
        #[arg(long, value_name = "OBJECTIVE")]
        parent: Option<String>,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Args)]
pub(crate) struct Propose {
    #[arg(required_unless_present = "input")]
    pub title: Option<String>,
    /// Why this has to be decided
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub context: String,
    /// Repeat for more. Use --input for pros, cons, evidence and follow-ups
    #[arg(
        long = "option",
        value_name = "TITLE",
        required_unless_present = "input"
    )]
    pub options: Vec<String>,
    /// A person who must agree: name, ID or `me`. Repeat for more
    #[arg(long = "party", value_name = "WHO", required_unless_present = "input")]
    pub parties: Vec<String>,
    /// Keep votes private until everyone has answered
    #[arg(long)]
    pub sealed: bool,
    /// An affected objective. Repeat for more
    #[arg(long = "objective", value_name = "OBJECTIVE")]
    pub objectives: Vec<String>,
    /// Replace this agreed decision once the new one is agreed
    #[arg(long, value_name = "DECISION")]
    pub supersedes: Option<String>,
    /// Read all of it as JSON from a file, or - for stdin
    #[arg(long, value_name = "PATH", conflicts_with_all = ["title", "context", "options", "parties", "sealed", "objectives", "supersedes"])]
    pub input: Option<PathBuf>,
}

#[derive(Subcommand)]
pub(crate) enum DecisionCmd {
    /// List decisions, newest first
    List {
        /// Include withdrawn and superseded ones
        #[arg(long)]
        all: bool,
    },
    Show {
        decision: String,
    },
    /// Ask named people to agree on one option
    Propose(Propose),
    /// Recommend an option, with a reason
    Recommend {
        decision: String,
        #[arg(long, value_name = "N")]
        option: u32,
        #[command(flatten)]
        body: Body,
    },
    /// Answer for yourself (named people only), with a reason
    #[command(group = clap::ArgGroup::new("choice").required(true).args(["option", "none"]))]
    Vote {
        decision: String,
        #[arg(long, value_name = "N")]
        option: Option<u32>,
        /// Agree to none of the options
        #[arg(long)]
        none: bool,
        #[command(flatten)]
        body: Body,
    },
    /// Close an open decision without an outcome. Sealed votes are discarded
    Withdraw {
        decision: String,
        reason: String,
    },
    /// Create one proposed follow-up task (people only). Shows the task until --confirm
    Approve {
        decision: String,
        /// Follow-up number from `show`
        follow_up: u32,
        /// Assign someone other than proposed
        #[arg(long, short, value_name = "WHO")]
        assignee: Option<String>,
        #[arg(long)]
        confirm: bool,
    },
    /// Add a remark. Refused while votes are sealed
    Remark {
        decision: String,
        #[command(flatten)]
        body: Body,
    },
}

#[derive(Args)]
pub(crate) struct Open {
    #[arg(required_unless_present = "input")]
    pub title: Option<String>,
    /// What everyone should find out on their own
    #[arg(long, value_name = "TEXT", required_unless_present = "input")]
    pub question: Option<String>,
    /// Participant name, ID or `me`. Repeat for more
    #[arg(
        long = "participant",
        value_name = "WHO",
        required_unless_present = "input"
    )]
    pub participants: Vec<String>,
    /// Keep findings private until everyone has submitted
    #[arg(long)]
    pub concealed: bool,
    #[arg(long, value_name = "OBJECTIVE")]
    pub objective: Option<String>,
    #[arg(long, value_name = "DISCOVERY")]
    pub discovery: Option<String>,
    /// Project ID or name
    #[arg(long, short, hide = true)]
    pub project: Option<String>,
    /// Read all of it as JSON from a file, or - for stdin
    #[arg(long, value_name = "PATH", conflicts_with_all = ["title", "question", "participants", "concealed", "objective", "discovery", "project"])]
    pub input: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct Finding {
    pub investigation: String,
    /// Your conclusion in a few sentences
    #[arg(required_unless_present = "input")]
    pub conclusion: Option<String>,
    #[command(flatten)]
    pub description: Description,
    /// `SUMMARY`, or `SUMMARY :: SOURCE` with #12, F3, I2, submission:ID, comment:ID or a URL
    #[arg(long, short, value_name = "TEXT")]
    pub evidence: Vec<String>,
    #[arg(long, value_enum, default_value_t = LevelArg::Medium)]
    pub confidence: LevelArg,
    /// What is not known
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub uncertainty: String,
    /// Read all of it as JSON from a file, or - for stdin
    #[arg(long, value_name = "PATH", conflicts_with_all = ["conclusion", "body", "file", "evidence", "confidence", "uncertainty"])]
    pub input: Option<PathBuf>,
}

#[derive(Subcommand)]
pub(crate) enum InvestigationCmd {
    /// List investigations, newest first
    List {
        /// Include concluded and cancelled ones
        #[arg(long)]
        all: bool,
    },
    /// Compare the findings, or see who has not submitted
    Show { investigation: String },
    /// Ask several participants the same question
    Open(Open),
    /// Preview or dispatch one named agent to investigate independently
    Deploy {
        investigation: String,
        participant: String,
        /// Queue the task. The agent may start immediately.
        #[arg(long)]
        confirm: bool,
    },
    /// Submit your own finding. Repeat it to replace yours until all are in
    Submit(Finding),
    /// Critique findings after they are published
    Critique {
        investigation: String,
        #[command(flatten)]
        body: Body,
    },
    /// Stop waiting for a participant who has not submitted
    Excuse {
        investigation: String,
        participant: String,
    },
    /// Close it with what was learned
    Conclude {
        investigation: String,
        #[command(flatten)]
        body: Body,
    },
    /// Close it without publishing concealed findings
    Cancel {
        investigation: String,
        reason: String,
    },
}
