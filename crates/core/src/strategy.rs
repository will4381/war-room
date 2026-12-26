//! Strategy: objectives, dependencies, discoveries, decisions and
//! investigations around ordinary projects and tasks. Nothing here starts work:
//! tasks are created by a person or agent asking for one, through the base rules.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::types::*;

mod action;
mod graph;
mod rules;
#[cfg(test)]
mod tests;

pub use action::*;
pub(crate) use graph::check_gates;
pub use graph::{Gate, Progress, Status, Waiting, WaitingKind, gates, guard, progress, waiting};
pub(crate) use rules::guard_assignment;
pub use rules::{decide, restored, validate_restored};

/// Byte limits are UTF-8 bytes unless they say JSON.
pub mod bounds {
    pub const OBJECTIVES: usize = 200;
    pub const PLANS: usize = 2_000;
    pub const DISCOVERIES: usize = 500;
    pub const DECISIONS: usize = 200;
    pub const INVESTIGATIONS: usize = 200;

    // ponytail: the whole board is one query reply of at most 2 MiB and records
    // are never deleted. Page the query and archive closed records before
    // raising this.
    /// JSON bytes of the board, with room set aside for sealed contributions.
    pub const BOARD: usize = 1_700_000;
    /// New records stop here, so that existing ones can still be resolved.
    pub const BOARD_NEW: usize = 1_500_000;
    /// JSON bytes of one record, and of one that was just created. The room
    /// between them is for votes, findings and remarks.
    pub const RECORD: usize = 256 * 1024;
    pub const RECORD_NEW: usize = 64 * 1024;
    /// JSON bytes of one finding or vote. Reserved before it is sealed, so
    /// publishing can never fail for lack of room.
    pub const FINDING: usize = 10 * 1024;
    pub const VOTE: usize = 3 * 1024;

    pub const SUMMARY: usize = 500;
    pub const NOTE: usize = 1_000;
    pub const DETAIL: usize = 2 * 1024;
    pub const FINDING_DETAIL: usize = 6 * 1024;
    pub const URL: usize = 1_000;

    pub const CRITERIA: usize = 12;
    pub const PEOPLE: usize = 10;
    pub const DEPENDENCIES: usize = 20;
    pub const BLOCKERS: usize = 20;
    pub const EVIDENCE: usize = 8;
    pub const OPTIONS: usize = 8;
    pub const POINTS: usize = 8;
    pub const RECOMMENDATIONS: usize = 10;
    /// Votes including changed ones: history is kept, not overwritten.
    pub const VOTES: usize = 40;
    pub const FOLLOW_UPS: usize = 10;
    pub const REMARKS: usize = 30;
}

// ---------------------------------------------------------------- shared

/// Something that can be done, and that other things can wait for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    Objective(Id),
    Task(Id),
}

/// Required dependencies hold back the start. Optional ones only inform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    pub on: Node,
    #[serde(default)]
    pub optional: bool,
}

/// Where evidence can be checked. Everything but a URL must exist here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Task(Id),
    Submission(Id),
    Comment(Id),
    Discovery(Id),
    Investigation(Id),
    /// `http` or `https`. Untrusted; never fetched.
    Url(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub summary: String,
    #[serde(default)]
    pub source: Option<Source>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Low,
    #[default]
    Medium,
    High,
}

/// Who did something, when, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub by: Actor,
    pub at: Millis,
    pub note: String,
}

// ---------------------------------------------------------------- objectives

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectiveStatus {
    /// Waits for a person to start it. Its tasks cannot be claimed.
    Proposed,
    Active,
    Completed,
    Abandoned,
}

impl ObjectiveStatus {
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Completed | Self::Abandoned)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    /// Stable while the objective is edited.
    pub id: u32,
    pub text: String,
    /// Empty until met. At least one entry has a source.
    pub evidence: Vec<Evidence>,
    pub met: Option<Mark>,
}

/// Something outside the workspace that holds up an objective, or one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub id: Id,
    /// `None`: everything in the objective.
    pub task_id: Option<Id>,
    pub reported: Mark,
    pub cleared: Option<Mark>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Objective {
    pub id: Id,
    /// Short reference (`O3`), unique among objectives.
    pub number: u32,
    pub title: String,
    /// The state of the world that is wanted.
    pub outcome: String,
    pub criteria: Vec<Criterion>,
    pub project_id: Option<Id>,
    /// The objective this one is a branch of.
    pub parent: Option<Id>,
    /// The parent can complete without this branch.
    pub optional: bool,
    pub responsible: Vec<Target>,
    pub depends_on: Vec<Dependency>,
    pub blockers: Vec<Blocker>,
    pub status: ObjectiveStatus,
    pub created_by: Actor,
    pub created_at: Millis,
    pub updated_at: Millis,
    /// Completion or abandonment.
    pub closed: Option<Mark>,
}

/// A task reserved for one participant. Its result goes through SubmitFinding,
/// never through the public revision or comment stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvestigationWork {
    pub investigation_id: Id,
    pub operator: Id,
}

/// The place of an ordinary task in the plan, keyed by task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPlan {
    pub task_id: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub investigation: Option<InvestigationWork>,
    pub objective_id: Option<Id>,
    /// The objective can complete without this task.
    pub optional: bool,
    /// What this task is responsible for within the objective.
    pub role: String,
    pub depends_on: Vec<Dependency>,
    pub updated_at: Millis,
}

// ---------------------------------------------------------------- discoveries

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryKind {
    Opportunity,
    Threat,
    Unknown,
    Blocker,
    Insight,
    Capability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    New,
    Investigating,
    Saved,
    Discussing,
    Dismissed,
    /// Final. See `Discovery::became`.
    Converted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovery {
    pub id: Id,
    /// `F3`
    pub number: u32,
    pub kind: DiscoveryKind,
    pub title: String,
    pub detail: String,
    pub evidence: Vec<Evidence>,
    pub confidence: Level,
    /// What is not known.
    pub uncertainty: String,
    pub impact: Level,
    pub impact_detail: String,
    /// A suggestion. It never runs by itself.
    pub next_action: String,
    pub project_id: Option<Id>,
    pub objective_id: Option<Id>,
    pub by: Actor,
    pub created_at: Millis,
    pub updated_at: Millis,
    pub disposition: Disposition,
    pub disposed: Option<Mark>,
    /// The task or objective created from it.
    pub became: Option<Node>,
    pub remarks: Vec<Mark>,
}

// ---------------------------------------------------------------- decisions

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub title: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub pros: Vec<String>,
    #[serde(default)]
    pub cons: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recommendation {
    /// 1-based.
    pub option: u32,
    pub reason: Mark,
}

/// A person's answer. `None` agrees to none of the options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vote {
    pub option: Option<u32>,
    pub reason: Mark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUp {
    pub task: TaskDraft,
    /// Only if this option (1-based) was agreed.
    pub option: Option<u32>,
    pub approved: Option<Mark>,
    pub task_id: Option<Id>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    Open,
    /// Every party chose the same option.
    Agreed,
    Withdrawn,
    /// Was agreed, then replaced by `superseded_by`.
    Superseded,
}

/// Immutable question and options, so nobody's consent can be moved to
/// different terms. To change them, withdraw or supersede.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: Id,
    /// `D3`
    pub number: u32,
    pub title: String,
    pub context: String,
    pub options: Vec<Choice>,
    pub recommendations: Vec<Recommendation>,
    pub project_id: Option<Id>,
    pub objective_ids: Vec<Id>,
    /// Members who must all agree in person.
    pub parties: Vec<Id>,
    /// First votes stay private until every party has answered.
    pub sealed: bool,
    /// Parties who have answered. This is all that is public about sealed votes.
    pub responded: Vec<Id>,
    /// Oldest first, including changed votes. Empty while sealed.
    pub votes: Vec<Vote>,
    pub status: DecisionStatus,
    /// 1-based, once agreed.
    pub outcome: Option<u32>,
    pub agreed_at: Option<Millis>,
    pub withdrawn: Option<Mark>,
    pub supersedes: Option<Id>,
    pub superseded_by: Option<Id>,
    pub follow_ups: Vec<FollowUp>,
    pub created_by: Actor,
    pub created_at: Millis,
    pub updated_at: Millis,
    pub remarks: Vec<Mark>,
}

impl Decision {
    /// Sealed votes are still being collected.
    pub fn is_hidden(&self) -> bool {
        self.sealed && self.status == DecisionStatus::Open && self.votes.is_empty()
    }
    /// The vote of a member that counts: their latest.
    pub fn vote_of(&self, member_id: &str) -> Option<&Vote> {
        let mut votes = self.votes.iter().rev();
        votes.find(|v| v.reason.by.member_id == member_id)
    }
}

// ---------------------------------------------------------------- investigations

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub by: Actor,
    pub at: Millis,
    #[serde(flatten)]
    pub content: FindingDraft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvestigationStatus {
    /// Collecting findings.
    Open,
    /// All findings are in and public, for comparison and critique.
    Comparing,
    Concluded,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Investigation {
    pub id: Id,
    /// `I3`
    pub number: u32,
    pub title: String,
    pub question: String,
    pub project_id: Option<Id>,
    pub objective_id: Option<Id>,
    pub discovery_id: Option<Id>,
    /// Each one submits in person: a member target is that person, not their agents.
    pub participants: Vec<Target>,
    pub excused: Vec<Target>,
    /// Findings stay private until every participant has submitted.
    pub concealed: bool,
    /// Principal IDs. This is all that is public about concealed findings.
    pub submitted: Vec<Id>,
    /// Empty while concealed.
    pub findings: Vec<Finding>,
    pub status: InvestigationStatus,
    /// Conclusion or cancellation.
    pub closed: Option<Mark>,
    pub created_by: Actor,
    pub created_at: Millis,
    pub updated_at: Millis,
    /// Critique of the findings.
    pub remarks: Vec<Mark>,
}

impl Investigation {
    /// Concealed findings are still being collected.
    pub fn is_hidden(&self) -> bool {
        self.concealed && self.status == InvestigationStatus::Open
    }
}

// ---------------------------------------------------------------- board

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // Always boxed by `Change`.
pub enum Record {
    Objective(Objective),
    Plan(TaskPlan),
    Discovery(Discovery),
    Decision(Decision),
    Investigation(Investigation),
}

impl Record {
    pub fn key(&self) -> String {
        match self {
            Self::Objective(r) => format!("objective:{}", r.id),
            Self::Plan(r) => format!("plan:{}", r.task_id),
            Self::Discovery(r) => format!("discovery:{}", r.id),
            Self::Decision(r) => format!("decision:{}", r.id),
            Self::Investigation(r) => format!("investigation:{}", r.id),
        }
    }
}

/// Keyed by record ID; `plans` by task ID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Board {
    pub objectives: BTreeMap<Id, Objective>,
    pub plans: BTreeMap<Id, TaskPlan>,
    pub discoveries: BTreeMap<Id, Discovery>,
    pub decisions: BTreeMap<Id, Decision>,
    pub investigations: BTreeMap<Id, Investigation>,
}

impl Board {
    /// There may be older cancelled attempts for the same participant.
    pub fn investigation_tasks<'a>(
        &'a self,
        id: &'a str,
        operator: &'a str,
    ) -> impl Iterator<Item = &'a Id> {
        self.plans.values().filter_map(move |plan| {
            let work = plan.investigation.as_ref()?;
            (work.investigation_id == id && work.operator == operator).then_some(&plan.task_id)
        })
    }

    /// Include these tasks even after they leave the recent closed-task
    /// window. A missing prerequisite must not change the graph on reconnect.
    pub fn planned_tasks(&self) -> BTreeSet<Id> {
        let on = |d: &'_ Dependency| match &d.on {
            Node::Task(id) => Some(id.clone()),
            Node::Objective(_) => None,
        };
        let plans = self.plans.values();
        let mut ids: BTreeSet<Id> = plans
            .flat_map(|p| {
                p.depends_on
                    .iter()
                    .filter_map(on)
                    .chain([p.task_id.clone()])
            })
            .collect();
        for o in self.objectives.values() {
            ids.extend(o.depends_on.iter().filter_map(on));
            for e in o.criteria.iter().flat_map(|c| &c.evidence) {
                if let Some(Source::Task(id)) = &e.source {
                    ids.insert(id.clone());
                }
            }
        }
        ids
    }

    pub fn put(&mut self, record: Record) {
        match record {
            Record::Objective(r) => drop(self.objectives.insert(r.id.clone(), r)),
            Record::Plan(r) => drop(self.plans.insert(r.task_id.clone(), r)),
            Record::Discovery(r) => drop(self.discoveries.insert(r.id.clone(), r)),
            Record::Decision(r) => drop(self.decisions.insert(r.id.clone(), r)),
            Record::Investigation(r) => drop(self.investigations.insert(r.id.clone(), r)),
        }
    }
}
