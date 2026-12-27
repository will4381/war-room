use serde::{Deserialize, Serialize};

use super::*;

// Drafts reject unknown fields. A server that silently ignored a field such as
// `sealed` would publish what the author meant to keep private. Types that are
// also stored (`TaskDraft`, `FindingDraft`) stay readable by older clients.

/// An ordinary task to create, with its place in the plan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDraft {
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub project_id: Option<Id>,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default)]
    pub assignee: Option<Target>,
    #[serde(default)]
    pub objective_id: Option<Id>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub depends_on: Vec<Dependency>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectiveDraft {
    pub title: String,
    pub outcome: String,
    pub criteria: Vec<String>,
    /// Defaults to the parent's.
    #[serde(default)]
    pub project_id: Option<Id>,
    #[serde(default)]
    pub parent: Option<Id>,
    #[serde(default)]
    pub optional: bool,
    /// Empty: the creator.
    #[serde(default)]
    pub responsible: Vec<Target>,
    #[serde(default)]
    pub depends_on: Vec<Dependency>,
    /// Leave it as a proposal. Always the case for agents that may not manage
    /// objectives.
    #[serde(default)]
    pub propose: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryDraft {
    pub kind: DiscoveryKind,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub confidence: Level,
    #[serde(default)]
    pub uncertainty: String,
    #[serde(default)]
    pub impact: Level,
    #[serde(default)]
    pub impact_detail: String,
    #[serde(default)]
    pub next_action: String,
    #[serde(default)]
    pub project_id: Option<Id>,
    #[serde(default)]
    pub objective_id: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpDraft {
    pub task: TaskDraft,
    #[serde(default)]
    pub option: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionDraft {
    pub title: String,
    #[serde(default)]
    pub context: String,
    pub options: Vec<Choice>,
    /// The proposer's own recommendation: option (1-based) and reason.
    #[serde(default)]
    pub recommend: Option<(u32, String)>,
    #[serde(default)]
    pub project_id: Option<Id>,
    #[serde(default)]
    pub objective_ids: Vec<Id>,
    /// Member IDs.
    pub parties: Vec<Id>,
    #[serde(default)]
    pub sealed: bool,
    /// An agreed decision that this one replaces once it is agreed itself. All
    /// its remaining parties must be parties here too.
    #[serde(default)]
    pub supersedes: Option<Id>,
    #[serde(default)]
    pub follow_ups: Vec<FollowUpDraft>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvestigationDraft {
    pub title: String,
    pub question: String,
    pub participants: Vec<Target>,
    #[serde(default)]
    pub concealed: bool,
    #[serde(default)]
    pub project_id: Option<Id>,
    #[serde(default)]
    pub objective_id: Option<Id>,
    /// Marks the discovery as being investigated.
    #[serde(default)]
    pub discovery_id: Option<Id>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingDraft {
    pub conclusion: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub confidence: Level,
    #[serde(default)]
    pub uncertainty: String,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
}

/// What a remark is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Discovery(Id),
    Decision(Id),
    Investigation(Id),
}

/// A created record's ID is the op ID, as for every command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    // Objectives. A steward is the creator, a responsible participant or an admin.
    // A manager is a person, or an agent with `ops::Settings::manage_objectives`.
    CreateObjective(ObjectiveDraft),
    /// Steward. Absent fields are unchanged. Once started, managers only.
    /// An agent can drop criteria only from an objective that it created.
    EditObjective {
        objective_id: Id,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        outcome: Option<String>,
        /// Replaces the list. Criteria with unchanged text keep their evidence.
        #[serde(default)]
        criteria: Option<Vec<String>>,
        #[serde(default)]
        responsible: Option<Vec<Target>>,
    },
    /// Steward. Makes it a branch of `parent`, or top level. Once started,
    /// managers only.
    MoveObjective {
        objective_id: Id,
        parent: Option<Id>,
        #[serde(default)]
        optional: bool,
    },
    /// Manager who is a steward of its parent, or of it if it has none.
    StartObjective {
        objective_id: Id,
    },
    /// Steward. Empty evidence takes it back.
    ProveCriterion {
        objective_id: Id,
        criterion: u32,
        evidence: Vec<Evidence>,
        #[serde(default)]
        note: String,
    },
    /// Steward. Needs evidence for every criterion, finished required tasks and
    /// branches, met dependencies and no open blockers.
    CompleteObjective {
        objective_id: Id,
        #[serde(default)]
        note: String,
    },
    /// Steward who is a manager, or the agent that proposed it before it starts.
    /// Once started, an agent can only abandon what it created.
    AbandonObjective {
        objective_id: Id,
        reason: String,
    },
    /// Steward who is a manager. An agent only reopens what it closed.
    ReopenObjective {
        objective_id: Id,
    },
    /// Steward, or a participant of `task_id`.
    ReportBlocker {
        objective_id: Id,
        #[serde(default)]
        task_id: Option<Id>,
        note: String,
    },
    /// Whoever reported it, or a steward.
    ClearBlocker {
        objective_id: Id,
        blocker_id: Id,
        #[serde(default)]
        note: String,
    },

    // Plan
    /// Creates a task with an objective or prerequisites.
    AddTask {
        task: TaskDraft,
    },
    /// A separate wire variant prevents older servers from ignoring a type and
    /// automatically routing the assignment to the wrong operator.
    AddTypedTask {
        task: TaskDraft,
        work_type: String,
    },
    /// Task participant and steward. `None` unlinks it.
    LinkTask {
        task_id: Id,
        objective_id: Option<Id>,
        #[serde(default)]
        optional: bool,
        #[serde(default)]
        role: String,
    },
    /// `of` waits for `on`. Repeat it to change `optional`.
    AddDependency {
        of: Node,
        on: Node,
        #[serde(default)]
        optional: bool,
    },
    RemoveDependency {
        of: Node,
        on: Node,
    },

    // Discoveries
    RecordDiscovery(DiscoveryDraft),
    /// Any manager, or the agent that reported it. Not `new` or `converted`.
    DisposeDiscovery {
        discovery_id: Id,
        disposition: Disposition,
        #[serde(default)]
        note: String,
    },
    /// Managers only.
    DiscoveryToTask {
        discovery_id: Id,
        task: TaskDraft,
    },
    /// Managers only.
    DiscoveryToObjective {
        discovery_id: Id,
        objective: ObjectiveDraft,
    },

    // Decisions
    ProposeDecision(DecisionDraft),
    Recommend {
        decision_id: Id,
        option: u32,
        reason: String,
    },
    /// Named people only. Can change until everyone agrees.
    Vote {
        decision_id: Id,
        option: Option<u32>,
        reason: String,
    },
    /// Proposer, a party or an admin, while open.
    WithdrawDecision {
        decision_id: Id,
        reason: String,
    },
    /// People only: proposer, a party or an admin. Creates one proposed task
    /// (0-based `index`) of an agreed decision. `assignee` overrides the draft.
    ApproveFollowUp {
        decision_id: Id,
        index: u32,
        #[serde(default)]
        assignee: Option<Target>,
    },

    // Investigations
    OpenInvestigation(InvestigationDraft),
    /// Explicit human authorization, one task per named operator.
    DeployInvestigator {
        investigation_id: Id,
        participant: Target,
    },
    /// A participant, in person. Replaces an earlier one until all are in.
    SubmitFinding {
        investigation_id: Id,
        finding: FindingDraft,
    },
    /// Human opener or admin: stop waiting for someone who has not submitted.
    ExcuseParticipant {
        investigation_id: Id,
        participant: Target,
    },
    /// Opener or admin, after comparing.
    ConcludeInvestigation {
        investigation_id: Id,
        summary: String,
    },
    /// Opener or admin. Concealed findings are discarded, not published.
    CancelInvestigation {
        investigation_id: Id,
        reason: String,
    },

    /// Refused while votes or findings are hidden, where it could leak them.
    Remark {
        on: Subject,
        body: String,
    },
}

impl Action {
    /// Keep the existing wire representation when no routing type is requested.
    pub fn add_task(task: TaskDraft, work_type: Option<String>) -> Self {
        match work_type {
            Some(work_type) => Self::AddTypedTask { task, work_type },
            None => Self::AddTask { task },
        }
    }
}
