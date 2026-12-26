use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::types::*;

/// Read access that the rules need. Implemented by the in-memory [`State`] and
/// by the Worker over SQLite. Lists are bounded by `limits`.
pub trait Store {
    fn ops(&self) -> Result<crate::ops::Board>;
    fn strategy(&self) -> Result<crate::strategy::Board>;
    fn investigation_work(
        &self,
        task_id: &str,
    ) -> Result<Option<crate::strategy::InvestigationWork>>;
    fn intel(&self) -> Result<crate::intel::Board>;
    fn sealed(&self, group: &str) -> Result<Vec<Sealed>>;
    fn tasks(&self) -> Result<Vec<Task>>;
    fn workspace(&self) -> Result<Option<Workspace>>;
    fn member(&self, id: &str) -> Result<Option<Member>>;
    fn members(&self) -> Result<Vec<Member>>;
    fn identity(&self, id: &str) -> Result<Option<Identity>>;
    fn identities(&self) -> Result<Vec<Identity>>;
    fn invite(&self, id: &str) -> Result<Option<Invite>>;
    /// Invites that are neither consumed, revoked nor expired.
    fn pending_invite_count(&self, now: Millis) -> Result<usize>;
    fn project(&self, id: &str) -> Result<Option<Project>>;
    fn projects(&self) -> Result<Vec<Project>>;
    fn task(&self, id: &str) -> Result<Option<Task>>;
    /// Highest `Task::number` in use, or 0.
    fn max_task_number(&self) -> Result<i64>;
    fn submission(&self, id: &str) -> Result<Option<Submission>>;
    /// The task's revision with this number.
    fn submission_version(&self, task_id: &str, version: u32) -> Result<Option<Submission>>;
    fn review(&self, id: &str) -> Result<Option<Review>>;
    fn reviews_for_task(&self, task_id: &str) -> Result<Vec<Review>>;
    fn question(&self, id: &str) -> Result<Option<Question>>;
    fn comment(&self, id: &str) -> Result<Option<Comment>>;
    /// Every task whose stored `claim.holder.member_id` matches, lapsed or not.
    ///
    /// Takes no `now` and needs no `LIMIT`: claiming keeps the stored claims of
    /// a member, lapsed ones included, within `limits::CLAIMS_PER_MEMBER` over
    /// this and `reviews_claimed_by`, and restoring drops claims. So the event
    /// of a revocation or key replacement always lists every claim it changed.
    /// Implementations must not settle, release or move claims themselves.
    fn tasks_claimed_by(&self, member_id: &str) -> Result<Vec<Task>>;
    /// Pending reviews whose stored `claim.holder.member_id` matches.
    fn reviews_claimed_by(&self, member_id: &str) -> Result<Vec<Review>>;
}

/// In-memory workspace. May be partial: clients hold what the snapshot and
/// events delivered, the Worker may load only the rows a view needs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub ops: crate::ops::Board,
    pub strategy: crate::strategy::Board,
    pub intel: crate::intel::Board,
    /// Used only by an in-memory authority. Always empty on network clients.
    pub sealed: BTreeMap<(Id, Id), Sealed>,
    pub seq: i64,
    pub workspace: Option<Workspace>,
    pub members: BTreeMap<Id, Member>,
    pub identities: BTreeMap<Id, Identity>,
    pub invites: BTreeMap<Id, Invite>,
    pub projects: BTreeMap<Id, Project>,
    pub tasks: BTreeMap<Id, Task>,
    pub submissions: BTreeMap<Id, Submission>,
    pub reviews: BTreeMap<Id, Review>,
    pub questions: BTreeMap<Id, Question>,
    /// Only what was queried or arrived live.
    pub comments: BTreeMap<Id, Comment>,
    /// (`principal_id`, `item_id`)
    pub inbox_acks: BTreeMap<(Id, String), InboxAck>,
    /// Oldest first, at most `limits::ACTIVITY_WINDOW`.
    pub activity: VecDeque<Activity>,
    /// Last to first sequence of each consecutive span of runtime heartbeats.
    /// At most one span between visible entries. Only the ordered event stream
    /// and complete timeline reads may establish these gaps.
    pub runtime_spans: BTreeMap<i64, i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    Applied,
    /// Already reflected; nothing changed.
    Duplicate,
    /// Events are missing before this one; nothing changed. Resync.
    Gap,
}

/// All pages of one snapshot share `seq` and arrive in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotPage {
    pub seq: i64,
    pub first: bool,
    pub last: bool,
    pub changes: Vec<Change>,
    /// Oldest first.
    pub activity: Vec<Activity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPage {
    pub seq: i64,
    pub changes: Vec<Change>,
    pub bodies: Vec<SubmissionBody>,
    pub activity: Vec<Activity>,
    /// `None` on the last page.
    pub next: Option<String>,
}

/// Complete backup file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceExport {
    pub format: u32,
    pub exported_at: Millis,
    pub seq: i64,
    pub changes: Vec<Change>,
    pub bodies: Vec<SubmissionBody>,
    pub activity: Vec<Activity>,
    /// Format 2 only. Standard Base64 chunks in order, by attachment comment ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<Id, Vec<String>>,
}

impl WorkspaceExport {
    pub const FORMAT: u32 = 1;
    pub const FILES_FORMAT: u32 = 2;
}

impl State {
    /// Apply a decision as an in-memory authority (simulations and tests).
    /// Replicas only consume public events through `apply`.
    pub fn commit(&mut self, decision: &crate::Decision) -> Applied {
        let applied = self.apply(&decision.event);
        if applied == Applied::Applied {
            for row in &decision.sealed {
                let key = (row.group.clone(), row.author.clone());
                if row.value.is_empty() {
                    self.sealed.remove(&key);
                } else {
                    self.sealed.insert(key, row.clone());
                }
            }
        }
        applied
    }

    /// Applies a committed event exactly once, in sequence order.
    pub fn apply(&mut self, event: &Event) -> Applied {
        let seq = event.seq();
        if seq <= self.seq {
            return Applied::Duplicate;
        }
        if seq != self.seq + 1 {
            return Applied::Gap;
        }
        self.seq = seq;
        for change in &event.changes {
            self.put(change.clone());
        }
        self.push_activity(event.activity.clone());
        Applied::Applied
    }

    /// Returns `true` once the snapshot is complete and consistent.
    pub fn load_page(&mut self, page: SnapshotPage) -> bool {
        if page.first {
            *self = Self::default();
        }
        self.seq = page.seq;
        for change in page.changes {
            self.put(change);
        }
        for activity in page.activity {
            self.push_activity(activity);
        }
        if page.last {
            self.index_timeline();
        }
        page.last
    }

    /// Upserts one record without touching `seq`.
    pub fn put(&mut self, change: Change) {
        match change {
            Change::Ops(record) => self.ops.put(*record),
            Change::Strategy(record) => self.strategy.put(*record),
            Change::Intel(record) => self.intel.put(*record),
            Change::Workspace(r) => self.workspace = Some(r),
            Change::Member(r) => drop(self.members.insert(r.id.clone(), r)),
            Change::Identity(r) => drop(self.identities.insert(r.public.id.clone(), r)),
            Change::Invite(r) => drop(self.invites.insert(r.id().to_owned(), r)),
            Change::Project(r) => drop(self.projects.insert(r.id.clone(), r)),
            Change::Task(r) => drop(self.tasks.insert(r.id.clone(), r)),
            Change::Submission(r) => drop(self.submissions.insert(r.id.clone(), r)),
            Change::Review(r) => drop(self.reviews.insert(r.id.clone(), r)),
            Change::Question(r) => drop(self.questions.insert(r.id.clone(), r)),
            Change::Comment(r) => drop(self.comments.insert(r.id.clone(), r)),
            Change::InboxAck(r) => drop(
                self.inbox_acks
                    .insert((r.principal_id.clone(), r.item_id.clone()), r),
            ),
        }
    }

    /// Snapshots and contiguous Activity pages exclude RuntimeTick. Remember
    /// exactly those skipped ranges, so a later missing event still makes the
    /// recap partial. Never call this on a filtered task or project history.
    pub fn index_timeline(&mut self) {
        self.runtime_spans.clear();
        let mut next = self.seq.saturating_add(1);
        for a in self.activity.iter().rev() {
            if a.seq < next - 1 {
                self.runtime_spans.insert(next - 1, a.seq + 1);
            }
            next = a.seq;
        }
    }

    fn push_activity(&mut self, activity: Activity) {
        if activity.kind == ActivityKind::RuntimeTick {
            let first = self
                .runtime_spans
                .remove(&(activity.seq - 1))
                .unwrap_or(activity.seq);
            self.runtime_spans.insert(activity.seq, first);
            return;
        }
        if self.activity.len() == limits::ACTIVITY_WINDOW
            && let Some(removed) = self.activity.pop_front()
        {
            self.runtime_spans.remove(&(removed.seq - 1));
        }
        self.activity.push_back(activity);
    }

    /// Looks a task up by ID, `12` or `#12`.
    pub fn find_task(&self, reference: &str) -> Option<&Task> {
        self.tasks.get(reference).or_else(|| {
            let number: i64 = reference
                .strip_prefix('#')
                .unwrap_or(reference)
                .parse()
                .ok()?;
            self.tasks.values().find(|t| t.number == number)
        })
    }
}

// ponytail: per-task and per-holder lookups scan the maps. Fine at the bounded
// client sizes; the Worker uses SQL indexes.
impl Store for State {
    fn ops(&self) -> Result<crate::ops::Board> {
        Ok(self.ops.clone())
    }
    fn investigation_work(
        &self,
        task_id: &str,
    ) -> Result<Option<crate::strategy::InvestigationWork>> {
        Ok(self
            .strategy
            .plans
            .get(task_id)
            .and_then(|p| p.investigation.clone()))
    }
    fn strategy(&self) -> Result<crate::strategy::Board> {
        Ok(self.strategy.clone())
    }
    fn intel(&self) -> Result<crate::intel::Board> {
        Ok(self.intel.clone())
    }
    fn tasks(&self) -> Result<Vec<Task>> {
        Ok(self.tasks.values().cloned().collect())
    }
    fn sealed(&self, group: &str) -> Result<Vec<Sealed>> {
        Ok(self
            .sealed
            .values()
            .filter(|s| s.group == group)
            .cloned()
            .collect())
    }
    fn workspace(&self) -> Result<Option<Workspace>> {
        Ok(self.workspace.clone())
    }
    fn member(&self, id: &str) -> Result<Option<Member>> {
        Ok(self.members.get(id).cloned())
    }
    fn members(&self) -> Result<Vec<Member>> {
        Ok(self.members.values().cloned().collect())
    }
    fn identity(&self, id: &str) -> Result<Option<Identity>> {
        Ok(self.identities.get(id).cloned())
    }
    fn identities(&self) -> Result<Vec<Identity>> {
        Ok(self.identities.values().cloned().collect())
    }
    fn invite(&self, id: &str) -> Result<Option<Invite>> {
        Ok(self.invites.get(id).cloned())
    }
    fn pending_invite_count(&self, now: Millis) -> Result<usize> {
        Ok(self.invites.values().filter(|i| i.is_pending(now)).count())
    }
    fn project(&self, id: &str) -> Result<Option<Project>> {
        Ok(self.projects.get(id).cloned())
    }
    fn projects(&self) -> Result<Vec<Project>> {
        Ok(self.projects.values().cloned().collect())
    }
    fn task(&self, id: &str) -> Result<Option<Task>> {
        Ok(self.tasks.get(id).cloned())
    }
    fn max_task_number(&self) -> Result<i64> {
        Ok(self.tasks.values().map(|t| t.number).max().unwrap_or(0))
    }
    fn submission(&self, id: &str) -> Result<Option<Submission>> {
        Ok(self.submissions.get(id).cloned())
    }
    fn submission_version(&self, task_id: &str, version: u32) -> Result<Option<Submission>> {
        let is = |s: &&Submission| s.task_id == task_id && s.version == version;
        Ok(self.submissions.values().find(is).cloned())
    }
    fn review(&self, id: &str) -> Result<Option<Review>> {
        Ok(self.reviews.get(id).cloned())
    }
    fn reviews_for_task(&self, task_id: &str) -> Result<Vec<Review>> {
        Ok(self
            .reviews
            .values()
            .filter(|r| r.task_id == task_id)
            .cloned()
            .collect())
    }
    fn question(&self, id: &str) -> Result<Option<Question>> {
        Ok(self.questions.get(id).cloned())
    }
    fn comment(&self, id: &str) -> Result<Option<Comment>> {
        Ok(self.comments.get(id).cloned())
    }
    fn tasks_claimed_by(&self, member_id: &str) -> Result<Vec<Task>> {
        Ok(self
            .tasks
            .values()
            .filter(|t| {
                t.claim
                    .as_ref()
                    .is_some_and(|c| c.holder.member_id == member_id)
            })
            .cloned()
            .collect())
    }
    fn reviews_claimed_by(&self, member_id: &str) -> Result<Vec<Review>> {
        Ok(self
            .reviews
            .values()
            .filter(|r| r.status == ReviewStatus::Pending)
            .filter(|r| {
                r.claim
                    .as_ref()
                    .is_some_and(|c| c.holder.member_id == member_id)
            })
            .cloned()
            .collect())
    }
}
