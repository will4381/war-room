use std::cmp::Reverse;
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::rules::{Access, authorize};
use crate::state::{State, Store};
use crate::types::*;

// ---------------------------------------------------------------- inbox

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxKind {
    /// Work assigned to you that is open or in progress.
    Assigned,
    /// A task you created has a new revision to look at.
    SubmissionReceived,
    ReviewRequested,
    /// A review of your work, or one you requested, finished.
    ReviewCompleted,
    QuestionAsked,
    QuestionAnswered,
}

impl InboxKind {
    fn requires(self) -> Option<Capability> {
        match self {
            Self::Assigned => Some(Capability::Work),
            Self::ReviewRequested => Some(Capability::Review),
            Self::QuestionAsked => Some(Capability::Discuss),
            Self::SubmissionReceived | Self::QuestionAnswered | Self::ReviewCompleted => None,
        }
    }

    /// Notifications leave the inbox when acked; the rest when handled.
    pub fn is_notification(self) -> bool {
        matches!(self, Self::ReviewCompleted | Self::QuestionAnswered)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    /// Stable; pass to `ack_inbox`.
    pub id: String,
    pub kind: InboxKind,
    pub task_id: Id,
    pub task_number: i64,
    pub project_id: Option<Id>,
    /// Task title.
    pub title: String,
    pub priority: Priority,
    /// The task, submission task, review or question this is about.
    pub subject_id: Id,
    /// Who caused it.
    pub from: Actor,
    pub at: Millis,
    pub acked: bool,
    /// Only an unanswered question that currently holds up an open task.
    #[serde(default)]
    pub blocking: bool,
}

impl InboxItem {
    /// Stable order shared by the desktop, the server and its page cursors.
    pub fn sort_key(&self) -> (u8, Reverse<Millis>, &str) {
        let group = 2 * u8::from(!self.blocking) + u8::from(self.acked);
        (group, Reverse(self.at), &self.id)
    }
}

fn item(
    id: String,
    kind: InboxKind,
    task: &Task,
    subject: &str,
    from: &Actor,
    at: i64,
) -> InboxItem {
    InboxItem {
        id,
        kind,
        task_id: task.id.clone(),
        task_number: task.number,
        project_id: task.project_id.clone(),
        title: task.title.clone(),
        priority: task.priority,
        subject_id: subject.to_owned(),
        from: from.clone(),
        at,
        acked: false,
        blocking: false,
    }
}

// Addressed work can go to any capable agent of the member. Results go back
// to the principal that initiated the exchange and to its human owner.
fn follows(actor: &Actor, initiator: &Actor) -> bool {
    actor.principal_id() == initiator.principal_id()
        || (actor.is_human() && actor.member_id == initiator.member_id)
}

fn task_items(t: &Task, actor: &Actor, now: Millis) -> Vec<InboxItem> {
    let mut items = Vec::new();
    let mine = t.assignee.as_ref().is_some_and(|a| a.includes(actor));
    // Owners keep oversight. Sibling agents can pick up the work once the lease ends.
    let available = actor.is_human()
        || t.active_claim(now)
            .is_none_or(|c| c.holder.principal_id() == actor.principal_id());
    if mine && available && matches!(t.status_at(now), TaskStatus::Open | TaskStatus::InProgress) {
        let at = t.assigned_at.unwrap_or(t.created_at);
        let from = t.assigned_by.as_ref().unwrap_or(&t.creator);
        items.push(item(
            format!("assigned:{}:{at}", t.id),
            InboxKind::Assigned,
            t,
            &t.id,
            from,
            at,
        ));
    }
    if let (TaskStatus::InReview, Some(worker), Some(at)) = (t.status, &t.worker, t.submitted_at)
        && follows(actor, &t.creator)
        && worker.principal_id() != actor.principal_id()
    {
        let id = format!("submission:{}:{}", t.id, t.latest_version);
        items.push(item(
            id,
            InboxKind::SubmissionReceived,
            t,
            &t.id,
            worker,
            at,
        ));
    }
    items
}

/// Only one review per principal and revision. A named slot takes precedence
/// over an open one, and a held slot takes precedence over every alternative.
fn review_choices<'a>(
    reviews: impl Iterator<Item = &'a Review> + Clone,
    actor: &Actor,
    now: Millis,
) -> impl Iterator<Item = &'a Review> {
    let mut engaged = BTreeSet::new();
    let mut assigned = BTreeSet::new();
    for r in reviews.clone() {
        let reviewer = r
            .outcome
            .as_ref()
            .map(|o| &o.reviewer)
            .or_else(|| r.active_claim(now).map(|c| &c.holder));
        if reviewer.is_some_and(|a| a.principal_id() == actor.principal_id()) {
            engaged.insert(&r.submission_id);
        }
        if r.waiting_for(actor, now) {
            assigned.insert(&r.submission_id);
        }
    }
    reviews.filter(move |r| {
        r.outcome.is_some()
            || r.active_claim(now).is_some()
            || (!engaged.contains(&r.submission_id)
                && (r.reviewer.is_some() || !assigned.contains(&r.submission_id)))
    })
}

fn review_item(r: &Review, t: &Task, actor: &Actor, now: Millis) -> Option<InboxItem> {
    match (r.status, &r.outcome) {
        (ReviewStatus::Pending, _) => {
            let claim = r.active_claim(now);
            let held = claim.is_some_and(|c| c.holder.principal_id() == actor.principal_id());
            let available = claim.is_none()
                && r.submission_version == t.latest_version
                && r.reviewer
                    .as_ref()
                    .is_none_or(|target| target.includes(actor));
            let wanted = !t.status.is_closed()
                && r.author.principal_id() != actor.principal_id()
                && (held || available);
            wanted.then(|| {
                let id = format!("review:{}", r.id);
                item(
                    id,
                    InboxKind::ReviewRequested,
                    t,
                    &r.id,
                    &r.requested_by,
                    r.created_at,
                )
            })
        }
        (ReviewStatus::Completed, Some(outcome)) => {
            let audience = follows(actor, &r.author) || follows(actor, &r.requested_by);
            (audience && outcome.reviewer.principal_id() != actor.principal_id()).then(|| {
                let id = format!("outcome:{}", r.id);
                item(
                    id,
                    InboxKind::ReviewCompleted,
                    t,
                    &r.id,
                    &outcome.reviewer,
                    outcome.at,
                )
            })
        }
        _ => None,
    }
}

fn question_item(q: &Question, t: &Task, actor: &Actor) -> Option<InboxItem> {
    match (q.status, &q.answer) {
        (QuestionStatus::Open, _) => {
            let audience = match &q.target {
                Some(target) => target.includes(actor),
                None => true,
            };
            (audience && q.asker.principal_id() != actor.principal_id()).then(|| {
                let id = format!("question:{}", q.id);
                let mut row = item(
                    id,
                    InboxKind::QuestionAsked,
                    t,
                    &q.id,
                    &q.asker,
                    q.created_at,
                );
                row.blocking = q.blocking && !t.status.is_closed();
                row
            })
        }
        (QuestionStatus::Answered, Some(answer)) => {
            let audience =
                follows(actor, &q.asker) && answer.by.principal_id() != actor.principal_id();
            audience.then(|| {
                let id = format!("answer:{}", q.id);
                item(
                    id,
                    InboxKind::QuestionAnswered,
                    t,
                    &q.id,
                    &answer.by,
                    answer.at,
                )
            })
        }
        _ => None,
    }
}

/// Open blockers first, then other items. Within each group, unseen first and newest first.
pub fn inbox(state: &State, actor: &Actor, now: Millis, include_acked: bool) -> Vec<InboxItem> {
    if actor.is_human() {
        return inbox_rows(state, actor, now, include_acked, |_| true);
    }
    match authorize(state, &actor.identity_id, now) {
        Ok(access) => access.inbox(state, now, include_acked),
        Err(_) => vec![],
    }
}

impl Access {
    /// For an already authorized reader, including a Worker processing a single task
    /// whose partial state has no copy of the workspace directory.
    pub fn inbox(&self, state: &State, now: Millis, include_acked: bool) -> Vec<InboxItem> {
        inbox_rows(state, &self.actor, now, include_acked, |cap| self.can(cap))
    }
}

fn inbox_rows(
    state: &State,
    actor: &Actor,
    now: Millis,
    include_acked: bool,
    can: impl Fn(Capability) -> bool,
) -> Vec<InboxItem> {
    let task = |id: &str| state.tasks.get(id);

    let tasks = state.tasks.values().flat_map(|t| task_items(t, actor, now));
    let reviews = review_choices(state.reviews.values(), actor, now)
        .filter_map(|r| review_item(r, task(&r.task_id)?, actor, now));
    let questions = state
        .questions
        .values()
        .filter_map(|q| question_item(q, task(&q.task_id)?, actor));

    let mut items: Vec<_> = tasks
        .chain(reviews)
        .chain(questions)
        .filter(|item| item.kind.requires().is_none_or(&can))
        .map(|mut item| {
            let key = (actor.principal_id().to_owned(), item.id.clone());
            item.acked = state.inbox_acks.contains_key(&key);
            item
        })
        .filter(|item| include_acked || !item.acked || !item.kind.is_notification())
        .collect();
    items.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    items
}

/// Resolves one item ID for this actor, if it is currently in their inbox.
pub fn inbox_item(
    store: &impl Store,
    actor: &Actor,
    item_id: &str,
    now: Millis,
) -> Result<Option<InboxItem>> {
    let mut parts = item_id.split(':');
    let (Some(prefix), Some(subject)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let found = match prefix {
        "assigned" | "submission" => store
            .task(subject)?
            .map(|t| task_items(&t, actor, now))
            .unwrap_or_default(),
        "review" | "outcome" => match store.review(subject)? {
            Some(r) => match store.task(&r.task_id)? {
                Some(t) => {
                    if r.status == ReviewStatus::Pending && r.active_claim(now).is_none() {
                        let slots = store.reviews_for_task(&r.task_id)?;
                        if !review_choices(slots.iter(), actor, now).any(|slot| slot.id == r.id) {
                            return Ok(None);
                        }
                    }
                    review_item(&r, &t, actor, now).into_iter().collect()
                }
                None => vec![],
            },
            None => vec![],
        },
        "question" | "answer" => match store.question(subject)? {
            Some(q) => match store.task(&q.task_id)? {
                Some(t) => question_item(&q, &t, actor).into_iter().collect(),
                None => vec![],
            },
            None => vec![],
        },
        _ => vec![],
    };
    let row = found.into_iter().find(|item| item.id == item_id);
    if !actor.is_human()
        && let Some(required) = row.as_ref().and_then(|i| i.kind.requires())
        && !authorize(store, &actor.identity_id, now)?.can(required)
    {
        return Ok(None);
    }
    Ok(row)
}

// ---------------------------------------------------------------- tasks

/// All conditions must hold. Default matches everything, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskFilter {
    pub project_id: Option<Id>,
    /// Any of these, compared with `status_at(now)`. Empty: any status.
    pub statuses: Vec<TaskStatus>,
    pub assignee_member_id: Option<Id>,
    /// Match exactly this device or agent in addition to the member.
    pub assignee_identity_id: Option<Id>,
    pub creator_member_id: Option<Id>,
    /// Holds the active claim.
    pub claimed_by_member_id: Option<Id>,
    pub unassigned: bool,
    pub blocked: Option<bool>,
    pub min_priority: Option<Priority>,
    /// Every word must occur in the title or body, or be the task number.
    pub text: Option<String>,
    /// Keyset cursor: only tasks with a smaller number.
    pub before_number: Option<i64>,
    pub limit: Option<usize>,
}

impl TaskFilter {
    pub fn matches(&self, t: &Task, now: Millis) -> bool {
        let assignee = t.assignee.as_ref();
        let is = |want: &Option<Id>, have: Option<&Id>| want.is_none() || want.as_ref() == have;
        is(&self.project_id, t.project_id.as_ref())
            && (self.statuses.is_empty() || self.statuses.contains(&t.status_at(now)))
            && is(&self.assignee_member_id, assignee.map(|a| &a.member_id))
            && is(
                &self.assignee_identity_id,
                assignee.and_then(|a| a.identity_id.as_ref()),
            )
            && is(&self.creator_member_id, Some(&t.creator.member_id))
            && is(
                &self.claimed_by_member_id,
                t.active_claim(now).map(|c| &c.holder.member_id),
            )
            && (!self.unassigned || assignee.is_none())
            && self.blocked.is_none_or(|b| b == t.is_blocked())
            && self.min_priority.is_none_or(|p| t.priority >= p)
            && self.before_number.is_none_or(|n| t.number < n)
            && self
                .text
                .as_ref()
                .is_none_or(|q| text_matches(q, &[&t.title, &t.body, &format!("#{}", t.number)]))
    }
}

/// Matching tasks, newest first, at most `filter.limit`.
pub fn list_tasks<'a>(state: &'a State, filter: &TaskFilter, now: Millis) -> Vec<&'a Task> {
    let mut tasks: Vec<_> = state
        .tasks
        .values()
        .filter(|t| filter.matches(t, now))
        .collect();
    tasks.sort_by_key(|t| Reverse(t.number));
    tasks.truncate(filter.limit.unwrap_or(usize::MAX));
    tasks
}

/// Task context except submission bodies. Oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDetail {
    pub task: Task,
    /// A reserved assignment. Never contains the participant's finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub investigation: Option<crate::strategy::InvestigationWork>,
    pub submissions: Vec<Submission>,
    pub reviews: Vec<Review>,
    pub questions: Vec<Question>,
    pub comments: Vec<Comment>,
    /// Older entries exist: pass this to `Query::TaskHistory`.
    #[serde(default)]
    pub older: Option<String>,
}

impl TaskDetail {
    /// For caching a reply in a client `State` with `State::put`.
    pub fn into_changes(self) -> impl Iterator<Item = Change> {
        std::iter::once(Change::Task(self.task))
            .chain(self.submissions.into_iter().map(Change::Submission))
            .chain(self.reviews.into_iter().map(Change::Review))
            .chain(self.questions.into_iter().map(Change::Question))
            .chain(self.comments.into_iter().map(Change::Comment))
    }
}

/// `reference` is a task ID, `12` or `#12`.
pub fn task_detail(state: &State, reference: &str) -> Option<TaskDetail> {
    let task = state.find_task(reference)?.clone();
    macro_rules! children {
        ($map:ident) => {{
            let mut rows: Vec<_> = state
                .$map
                .values()
                .filter(|r| r.task_id == task.id)
                .cloned()
                .collect();
            rows.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
            rows
        }};
    }
    Some(TaskDetail {
        investigation: state
            .strategy
            .plans
            .get(&task.id)
            .and_then(|p| p.investigation.clone()),
        submissions: children!(submissions),
        reviews: children!(reviews),
        questions: children!(questions),
        comments: children!(comments),
        older: None,
        task,
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSummary {
    pub seq: i64,
    pub members: usize,
    pub agents: usize,
    pub projects: usize,
    pub open: usize,
    pub in_progress: usize,
    pub in_review: usize,
    pub done: usize,
    pub cancelled: usize,
    /// Non-closed tasks with an open blocking question.
    pub blocked: usize,
    pub pending_reviews: usize,
    pub open_questions: usize,
}

/// Counts over the records present in `state`.
pub fn status(state: &State, now: Millis) -> StatusSummary {
    let active_member = |id: &str| {
        state
            .members
            .get(id)
            .is_some_and(|m| m.revoked_at.is_none())
    };
    let open_task = |id: &str| state.tasks.get(id).is_some_and(|t| !t.status.is_closed());
    let mut s = StatusSummary {
        seq: state.seq,
        members: state.members.keys().filter(|id| active_member(id)).count(),
        agents: state
            .identities
            .values()
            .filter(|i| {
                i.kind == ActorKind::Agent && i.is_active(now) && active_member(&i.member_id)
            })
            .count(),
        projects: state
            .projects
            .values()
            .filter(|p| p.archived_at.is_none())
            .count(),
        pending_reviews: state
            .reviews
            .values()
            .filter(|r| r.status == ReviewStatus::Pending && open_task(&r.task_id))
            .count(),
        open_questions: state
            .questions
            .values()
            .filter(|q| q.status == QuestionStatus::Open)
            .count(),
        ..Default::default()
    };
    for t in state.tasks.values() {
        match t.status_at(now) {
            TaskStatus::Open => s.open += 1,
            TaskStatus::InProgress => s.in_progress += 1,
            TaskStatus::InReview => s.in_review += 1,
            TaskStatus::Done => s.done += 1,
            TaskStatus::Cancelled => s.cancelled += 1,
        }
        s.blocked += usize::from(t.is_blocked() && !t.status.is_closed());
    }
    s
}

// ---------------------------------------------------------------- search

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchKind {
    Project,
    Task,
    Submission,
    Review,
    Question,
    Comment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub kind: SearchKind,
    pub id: Id,
    pub task_id: Option<Id>,
    pub project_id: Option<Id>,
    pub title: String,
    pub snippet: String,
    pub at: Millis,
}

/// Every whitespace-separated word occurs in some field, ignoring case.
/// An empty query matches nothing.
pub fn text_matches(query: &str, fields: &[&str]) -> bool {
    let fields: Vec<_> = fields.iter().map(|f| f.to_lowercase()).collect();
    let query = query.to_lowercase();
    let mut words = query.split_whitespace().peekable();
    words.peek().is_some() && words.all(|w| fields.iter().any(|f| f.contains(w)))
}

/// Short one-line excerpt around the first query word found in `text`.
pub fn snippet_around(text: &str, query: &str) -> String {
    const LEAD: usize = 40;
    const MAX: usize = 200;
    let lower = text.to_lowercase();
    let hit = query
        .to_lowercase()
        .split_whitespace()
        .filter_map(|w| lower.find(w))
        .min();
    // Lowercasing can change lengths, so this is an approximate char position.
    let start = lower[..hit.unwrap_or(0)]
        .chars()
        .count()
        .saturating_sub(LEAD);
    let rest: String = text.chars().skip(start).take(MAX).collect();
    let body = snippet(&rest, MAX);
    if start > 0 {
        format!("…{body}")
    } else {
        body
    }
}

/// Searches records present in `state`: title matches first, then newest.
/// Submission bodies are not in `State`; the Worker adds hits for those.
pub fn search(state: &State, query: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits: Vec<(bool, SearchHit)> = Vec::new();
    let mut add = |kind, id: &str, task: Option<&Task>, title: &str, text: &str, at| {
        if !text_matches(query, &[title, text]) {
            return;
        }
        let project_id = match kind {
            SearchKind::Project => Some(id.to_owned()),
            _ => task.and_then(|t| t.project_id.clone()),
        };
        hits.push((
            text_matches(query, &[title]),
            SearchHit {
                kind,
                id: id.to_owned(),
                task_id: task.map(|t| t.id.clone()),
                project_id,
                title: title.to_owned(),
                snippet: snippet_around(text, query),
                at,
            },
        ));
    };
    let task = |id: &str| state.tasks.get(id);
    for p in state.projects.values() {
        add(
            SearchKind::Project,
            &p.id,
            None,
            &p.name,
            &p.description,
            p.updated_at,
        );
    }
    for t in state.tasks.values() {
        add(
            SearchKind::Task,
            &t.id,
            Some(t),
            &t.title,
            &t.body,
            t.updated_at,
        );
    }
    for s in state.submissions.values() {
        add(
            SearchKind::Submission,
            &s.id,
            task(&s.task_id),
            &s.title,
            "",
            s.created_at,
        );
    }
    for r in state.reviews.values() {
        if let (Some(o), Some(t)) = (&r.outcome, task(&r.task_id)) {
            add(SearchKind::Review, &r.id, Some(t), "", &o.body, o.at);
        }
    }
    for q in state.questions.values() {
        let answer = q.answer.as_ref().map_or("", |a| &a.body);
        let text = format!("{}\n{answer}", q.body);
        add(
            SearchKind::Question,
            &q.id,
            task(&q.task_id),
            "",
            &text,
            q.created_at,
        );
    }
    for c in state.comments.values() {
        add(
            SearchKind::Comment,
            &c.id,
            task(&c.task_id),
            "",
            &c.body,
            c.created_at,
        );
    }
    hits.sort_by(|(ta, a), (tb, b)| {
        (Reverse(ta), Reverse(a.at), &a.id).cmp(&(Reverse(tb), Reverse(b.at), &b.id))
    });
    hits.truncate(limit);
    hits.into_iter()
        .map(|(_, mut hit)| {
            if hit.title.is_empty()
                && let Some(t) = hit.task_id.as_deref().and_then(task)
            {
                hit.title = t.title.clone();
            }
            hit
        })
        .collect()
}
