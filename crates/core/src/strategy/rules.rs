use std::collections::BTreeSet;

use serde::de::DeserializeOwned;

use super::graph::{has_cycle, is_steward, principal, with_status};
use super::*;
use crate::extension;
use crate::rules::{Access, Decision as Commit, Op};
use crate::state::Store;

/// Authorizes and evaluates one action. The caller has authenticated `access`.
pub fn decide(store: &impl Store, op: &Op, access: &Access, action: Action) -> Result<Commit> {
    let board = store.strategy()?;
    let cx = Cx {
        store,
        op,
        access,
        board: &board,
    };
    let draft = cx.run(action)?;
    cx.check(&draft)?;
    let changes = draft
        .records
        .into_iter()
        .map(|r| Change::Strategy(Box::new(r)));
    let mut commit = match draft.task {
        Some(mut commit) => {
            commit.event.changes.extend(changes);
            commit
        }
        None => {
            let mut commit = extension::decision(
                op,
                access,
                ActivityKind::Strategy,
                &draft.subject,
                &draft.detail,
                changes.collect(),
            );
            commit.event.activity.project_id = draft.project_id;
            commit.event.activity.task_id = draft.task_id;
            commit
        }
    };
    commit.sealed.extend(draft.sealed);
    Ok(commit)
}

/// An investigator task is a reservation for a named participant. Keep its
/// public history free of findings, even when a V1 client uses a generic
/// submission, attachment or comment command. The nested completion below is
/// the only completion route. A creator can still cancel the task.
pub(crate) fn guard_assignment(
    store: &impl Store,
    command: &Command,
    actor: &Actor,
    direct: bool,
) -> Result<()> {
    let task = match command {
        Command::UpdateTask { task_id, .. }
        | Command::MoveTask { task_id, .. }
        | Command::AssignTask { task_id, .. }
        | Command::ClaimTask { task_id, .. }
        | Command::SubmitWork { task_id, .. }
        | Command::AddComment { task_id, .. }
        | Command::AttachFile { task_id, .. }
        | Command::AskQuestion { task_id, .. }
        | Command::CompleteTask { task_id, .. }
        | Command::ReopenTask { task_id } => task_id,
        _ => return Ok(()),
    };
    let Some(work) = store.investigation_work(task)? else {
        return Ok(());
    };
    if actor.principal_id() == work.operator
        && (matches!(command, Command::ClaimTask { .. })
            || (!direct && matches!(command, Command::CompleteTask { force: false, .. })))
    {
        return Ok(());
    }
    Err(DomainError::forbidden(
        "independent investigation; only the named agent may claim it and submit through investigations submit",
    ))
}

/// Checks one record from a backup. Sealed contributions are never exported, so
/// whoever had answered a hidden vote or investigation must answer again.
pub fn restored(mut record: Record) -> Result<Record> {
    let evidence: Vec<&Evidence> = match &record {
        Record::Objective(r) => r.criteria.iter().flat_map(|c| &c.evidence).collect(),
        Record::Plan(_) => vec![],
        Record::Discovery(r) => r.evidence.iter().collect(),
        Record::Decision(r) => r.options.iter().flat_map(|o| &o.evidence).collect(),
        Record::Investigation(r) => r
            .findings
            .iter()
            .flat_map(|f| &f.content.evidence)
            .collect(),
    };
    for e in evidence {
        if let Some(Source::Url(url)) = &e.source {
            check_url(url)?;
        }
    }
    let id = match &mut record {
        Record::Objective(r) => &r.id,
        Record::Plan(r) => &r.task_id,
        Record::Discovery(r) => &r.id,
        Record::Decision(r) => {
            if r.is_hidden() {
                r.responded.clear();
            }
            &r.id
        }
        Record::Investigation(r) => {
            if r.is_hidden() {
                r.submitted.clear();
            }
            &r.id
        }
    };
    if !is_valid_id(id) || json_len(&record)? > bounds::RECORD {
        return Err(DomainError::invalid("malformed restored strategy record"));
    }
    Ok(record)
}

/// Checks the whole board once every record of a backup is in. Whether tasks,
/// members and projects exist is up to the caller, who also restores those.
pub fn validate_restored(board: &Board) -> Result<()> {
    let ensure = |ok: bool, what: &str| {
        if ok {
            Ok(())
        } else {
            Err(DomainError::invalid(format!("inconsistent backup: {what}")))
        }
    };
    for (count, (max, what)) in counts(board).into_iter().zip(COUNTS) {
        limit(count <= max, what)?;
    }
    if weight(board)? > bounds::BOARD {
        return Err(DomainError::new(
            ErrorCode::LimitExceeded,
            "the strategy board in this backup is too large",
        ));
    }

    let objective = |id: &Id| board.objectives.contains_key(id);
    let known = |d: &Dependency| match &d.on {
        Node::Objective(id) => objective(id),
        Node::Task(_) => true,
    };
    let unique = |numbers: Vec<u32>| numbers.iter().collect::<BTreeSet<_>>().len() == numbers.len();
    ensure(
        unique(board.objectives.values().map(|r| r.number).collect())
            && unique(board.discoveries.values().map(|r| r.number).collect())
            && unique(board.decisions.values().map(|r| r.number).collect())
            && unique(board.investigations.values().map(|r| r.number).collect()),
        "two records share a number",
    )?;
    for o in board.objectives.values() {
        ensure(
            o.parent.as_ref().is_none_or(objective) && o.depends_on.iter().all(known),
            "an objective refers to a missing one",
        )?;
        ensure(
            o.status.is_closed() == o.closed.is_some()
                && !o.criteria.is_empty()
                && o.criteria
                    .iter()
                    .all(|c| c.met.is_some() != c.evidence.is_empty())
                && (o.status != ObjectiveStatus::Completed
                    || o.criteria.iter().all(|c| c.met.is_some())),
            "the status of an objective",
        )?;
    }
    for p in board.plans.values() {
        if let Some(work) = &p.investigation {
            ensure(
                board
                    .investigations
                    .get(&work.investigation_id)
                    .is_some_and(|i| {
                        i.participants
                            .iter()
                            .chain(&i.excused)
                            .any(|t| t.identity_id.as_ref() == Some(&work.operator))
                    }),
                "an investigation task has no matching participant",
            )?;
        }
        ensure(
            p.objective_id.as_ref().is_none_or(objective) && p.depends_on.iter().all(known),
            "a task refers to a missing objective",
        )?;
    }
    ensure(!has_cycle(board), "work waits for itself")?;
    for d in board.discoveries.values() {
        ensure(
            d.objective_id.as_ref().is_none_or(objective)
                && (d.disposition == Disposition::Converted) == d.became.is_some(),
            "the disposition of a discovery",
        )?;
    }
    for d in board.decisions.values() {
        // Agreement must follow from recorded votes of the named people.
        let by_parties = d.votes.iter().all(|v| {
            v.reason.by.is_human()
                && d.parties.contains(&v.reason.by.member_id)
                && v.option
                    .is_none_or(|n| n >= 1 && n as usize <= d.options.len())
        });
        let agreed = matches!(
            d.status,
            DecisionStatus::Agreed | DecisionStatus::Superseded
        );
        ensure(
            !d.parties.is_empty()
                && by_parties
                && d.objective_ids.iter().all(objective)
                && agreed == d.outcome.is_some()
                && agreed == (agreement(d).is_some() && d.outcome == agreement(d))
                && (d.status == DecisionStatus::Withdrawn) == d.withdrawn.is_some()
                && (!d.is_hidden() || d.responded.is_empty()),
            "the outcome of a decision",
        )?;
        let successor = d.superseded_by.as_ref();
        ensure(
            (d.status == DecisionStatus::Superseded) == successor.is_some()
                && successor.is_none_or(|id| {
                    let new = board.decisions.get(id);
                    new.is_some_and(|n| n.supersedes.as_ref() == Some(&d.id))
                })
                && d.supersedes
                    .as_ref()
                    .is_none_or(|id| board.decisions.contains_key(id)),
            "the history of a decision",
        )?;
        ensure(
            d.follow_ups.iter().all(|f| {
                f.approved.is_some() == f.task_id.is_some() && (f.task_id.is_none() || agreed)
            }),
            "an approved follow-up",
        )?;
    }
    for i in board.investigations.values() {
        let asked = |id: &str| i.participants.iter().any(|t| principal(t) == id);
        let authors: BTreeSet<&str> = i.findings.iter().map(|f| f.by.principal_id()).collect();
        let complete = authors.len() == i.participants.len();
        let status = match i.status {
            InvestigationStatus::Open if i.concealed => {
                authors.is_empty() && i.submitted.is_empty()
            }
            InvestigationStatus::Open => !complete,
            InvestigationStatus::Comparing | InvestigationStatus::Concluded => complete,
            InvestigationStatus::Cancelled => true,
        };
        let closed = matches!(
            i.status,
            InvestigationStatus::Concluded | InvestigationStatus::Cancelled
        );
        ensure(
            !i.participants.is_empty()
                && status
                && closed == i.closed.is_some()
                && authors.len() == i.findings.len()
                && authors.iter().all(|a| asked(a))
                && i.objective_id.as_ref().is_none_or(objective)
                && i.discovery_id
                    .as_ref()
                    .is_none_or(|id| board.discoveries.contains_key(id)),
            "the findings of an investigation",
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------- plumbing

const COUNTS: [(usize, &str); 5] = [
    (bounds::OBJECTIVES, "objectives"),
    (bounds::PLANS, "planned tasks"),
    (bounds::DISCOVERIES, "discoveries"),
    (bounds::DECISIONS, "decisions"),
    (bounds::INVESTIGATIONS, "investigations"),
];

/// In the order of `COUNTS`.
fn counts(b: &Board) -> [usize; 5] {
    [
        b.objectives.len(),
        b.plans.len(),
        b.discoveries.len(),
        b.decisions.len(),
        b.investigations.len(),
    ]
}

/// The option that the latest vote of every party names.
fn agreement(d: &Decision) -> Option<u32> {
    let first = d.vote_of(d.parties.first()?)?.option?;
    let same = |p: &Id| d.vote_of(p).is_some_and(|v| v.option == Some(first));
    d.parties.iter().all(same).then_some(first)
}

/// What an action changes.
#[derive(Default)]
struct Draft {
    subject: Id,
    detail: String,
    project_id: Option<Id>,
    task_id: Option<Id>,
    records: Vec<Record>,
    sealed: Vec<Sealed>,
    /// The base command it is part of, if it creates a task.
    task: Option<Commit>,
}

impl Draft {
    fn new(record: Record, did: &str) -> Self {
        let (subject, project_id, name) = match &record {
            Record::Objective(r) => (&r.id, &r.project_id, format!("O{} {}", r.number, r.title)),
            Record::Plan(r) => (&r.task_id, &None, String::new()),
            Record::Discovery(r) => (&r.id, &r.project_id, format!("F{} {}", r.number, r.title)),
            Record::Decision(r) => (&r.id, &r.project_id, format!("D{} {}", r.number, r.title)),
            Record::Investigation(r) => {
                (&r.id, &r.project_id, format!("I{} {}", r.number, r.title))
            }
        };
        Self {
            subject: subject.clone(),
            project_id: project_id.clone(),
            detail: format!("{did}: {name}"),
            records: vec![record],
            ..Self::default()
        }
    }
    fn of_plan(plan: TaskPlan, task: &Task, did: &str) -> Self {
        Self {
            detail: format!("{did}: #{} {}", task.number, task.title),
            project_id: task.project_id.clone(),
            task_id: Some(task.id.clone()),
            ..Self::new(Record::Plan(plan), did)
        }
    }
    fn and(mut self, record: Record) -> Self {
        self.records.push(record);
        self
    }
}

fn json_len(value: &impl Serialize) -> Result<usize> {
    match serde_json::to_vec(value) {
        Ok(json) => Ok(json.len()),
        Err(e) => Err(DomainError::internal(e.to_string())),
    }
}

fn limit(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(DomainError::new(
            ErrorCode::LimitExceeded,
            format!("too many {what}"),
        ))
    }
}

/// Trimmed Markdown without control characters, possibly empty.
fn text(what: &str, value: &str, max: usize) -> Result<String> {
    let value = value.replace("\r\n", "\n").trim().to_owned();
    if value.len() > max {
        return Err(DomainError::new(
            ErrorCode::LimitExceeded,
            format!("{what} exceeds {max} bytes"),
        ));
    }
    if value
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(DomainError::invalid(format!(
            "{what} contains control characters"
        )));
    }
    Ok(value)
}

fn required(what: &str, value: &str, max: usize) -> Result<String> {
    let value = text(what, value, max)?;
    if value.is_empty() {
        return Err(DomainError::invalid(format!("{what} must not be empty")));
    }
    Ok(value)
}

fn title(value: &str) -> Result<String> {
    let value = required("title", value, limits::TITLE_MAX)?;
    if value.contains(['\n', '\t']) {
        return Err(DomainError::invalid("title must be on one line"));
    }
    Ok(value)
}

fn check_url(url: &str) -> Result<()> {
    let rest = ["https://", "http://"]
        .iter()
        .find_map(|scheme| url.strip_prefix(scheme));
    let ok = rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/'))
        && url.len() <= bounds::URL
        && url.bytes().all(|b| b.is_ascii_graphic());
    if ok {
        Ok(())
    } else {
        Err(DomainError::invalid(
            "an evidence URL must be an http(s) address without spaces",
        ))
    }
}

/// Next short number of a kind.
fn next(numbers: impl Iterator<Item = u32>) -> u32 {
    numbers.max().unwrap_or(0) + 1
}

fn vote_group(id: &str) -> Id {
    format!("vote:{id}")
}
fn finding_group(id: &str) -> Id {
    format!("finding:{id}")
}

/// Board size with the most that hidden contributions can add when published.
/// Independent of what was submitted, so that it reveals nothing about it.
fn weight(board: &Board) -> Result<usize> {
    let votes: usize = board
        .decisions
        .values()
        .filter(|d| d.is_hidden())
        .map(|d| d.parties.len() * (bounds::VOTE + 128))
        .sum();
    let findings: usize = board
        .investigations
        .values()
        .filter(|i| i.is_hidden())
        .map(|i| i.participants.len() * (bounds::FINDING + 128))
        .sum();
    Ok(json_len(board)? + votes + findings)
}

struct Cx<'a, S> {
    store: &'a S,
    op: &'a Op,
    access: &'a Access,
    board: &'a Board,
}

impl<S: Store> Cx<'_, S> {
    fn actor(&self) -> &Actor {
        &self.access.actor
    }
    fn mark(&self, note: String) -> Mark {
        Mark {
            by: self.actor().clone(),
            at: self.op.now,
            note,
        }
    }
    /// This principal, the person behind it, or that person's agent.
    fn is_mine(&self, other: &Actor) -> bool {
        other.as_target().includes(self.actor())
    }
    fn is_me(&self, other: &Actor) -> bool {
        other.principal_id() == self.actor().principal_id()
    }
    fn can(&self, capability: Capability) -> Result<()> {
        if self.access.can(capability) {
            Ok(())
        } else {
            Err(DomainError::forbidden(format!(
                "agent lacks the {capability:?} capability"
            )))
        }
    }
    fn human(&self, what: &str) -> Result<()> {
        if self.actor().is_human() {
            Ok(())
        } else {
            Err(DomainError::forbidden(format!("only a person can {what}")))
        }
    }
    /// People, and agents whose owner lets them manage objectives in this project
    /// and that of the parent. Stewardship and capabilities are checked apart.
    fn manages(&self, project: Option<&Id>, parent: Option<&Id>) -> Result<bool> {
        let me = self.actor();
        if me.is_human() {
            return Ok(true);
        }
        let ops = self.store.ops()?;
        let operator = ops.operators.get(&me.identity_id).filter(|o| {
            o.member_id == me.member_id
                && o.settings.manage_objectives
                && o.paused.is_none()
                && ops.control.paused.is_none()
        });
        let Some(operator) = operator else {
            return Ok(false);
        };
        let allowed = &operator.settings.projects;
        let within = |p: Option<&Id>| allowed.is_empty() || p.is_some_and(|p| allowed.contains(p));
        let parent = parent.and_then(|id| self.board.objectives.get(id));
        Ok(within(project) && parent.is_none_or(|p| within(p.project_id.as_ref())))
    }
    fn manage(&self, project: Option<&Id>, parent: Option<&Id>, what: &str) -> Result<()> {
        if self.manages(project, parent)? {
            Ok(())
        } else {
            Err(DomainError::forbidden(format!(
                "only a person, or an agent whose owner lets it manage objectives here, can {what}"
            )))
        }
    }
    fn manage_objective(&self, o: &Objective, what: &str) -> Result<()> {
        self.manage(o.project_id.as_ref(), o.parent.as_ref(), what)
    }
    fn allow(&self, ok: bool, why: &str) -> Result<()> {
        if ok || self.access.is_admin() {
            Ok(())
        } else {
            Err(DomainError::forbidden(why))
        }
    }

    /// Bounds and acyclicity of the board that `draft` leads to.
    fn check(&self, draft: &Draft) -> Result<()> {
        let mut board = self.board.clone();
        for record in &draft.records {
            let key = record.key();
            let known = match record {
                Record::Objective(r) => self.board.objectives.contains_key(&r.id),
                Record::Plan(r) => self.board.plans.contains_key(&r.task_id),
                Record::Discovery(r) => self.board.discoveries.contains_key(&r.id),
                Record::Decision(r) => self.board.decisions.contains_key(&r.id),
                Record::Investigation(r) => self.board.investigations.contains_key(&r.id),
            };
            let max = if known {
                bounds::RECORD
            } else {
                bounds::RECORD_NEW
            };
            if json_len(record)? > max {
                let kind = key.split(':').next().unwrap_or_default();
                return Err(DomainError::new(
                    ErrorCode::LimitExceeded,
                    format!("this {kind} is too large; shorten it or link to a submission"),
                ));
            }
            board.put(record.clone());
        }
        let (before, after) = (counts(self.board), counts(&board));
        for (i, (max, what)) in COUNTS.into_iter().enumerate() {
            limit(after[i] == before[i] || after[i] <= max, what)?;
        }
        let max = if after == before {
            bounds::BOARD
        } else {
            bounds::BOARD_NEW
        };
        let size = weight(&board)?;
        if size > max && size > weight(self.board)? {
            return Err(DomainError::new(
                ErrorCode::LimitExceeded,
                "the strategy board of this workspace is full",
            ));
        }
        let planned = |r: &Record| matches!(r, Record::Objective(_) | Record::Plan(_));
        if draft.records.iter().any(planned) && has_cycle(&board) {
            return Err(DomainError::conflict(
                "that would make work wait for itself",
            ));
        }
        Ok(())
    }

    // ------------------------------------------------------------ lookups

    fn objective(&self, id: &str) -> Result<Objective> {
        let found = self.board.objectives.get(id).cloned();
        let mut o = found.ok_or_else(|| DomainError::not_found("objective"))?;
        o.updated_at = self.op.now;
        Ok(o)
    }
    fn open_objective(&self, id: &str) -> Result<Objective> {
        let o = self.objective(id)?;
        if o.status.is_closed() {
            return Err(DomainError::conflict("objective is closed"));
        }
        Ok(o)
    }
    fn stewards(&self, o: &Objective) -> Result<()> {
        self.allow(
            is_steward(o, self.actor()),
            "only the creator, a responsible participant or an admin can do that to this objective",
        )
    }
    fn stewarded(&self, id: &str, capability: Capability) -> Result<Objective> {
        self.can(capability)?;
        let o = self.open_objective(id)?;
        self.stewards(&o)?;
        Ok(o)
    }
    fn discovery(&self, id: &str) -> Result<Discovery> {
        let found = self.board.discoveries.get(id).cloned();
        let mut d = found.ok_or_else(|| DomainError::not_found("discovery"))?;
        d.updated_at = self.op.now;
        Ok(d)
    }
    fn open_discovery(&self, id: &str) -> Result<Discovery> {
        let d = self.discovery(id)?;
        if d.disposition == Disposition::Converted {
            return Err(DomainError::conflict("discovery was already converted"));
        }
        Ok(d)
    }
    fn decision(&self, id: &str) -> Result<Decision> {
        let found = self.board.decisions.get(id).cloned();
        let mut d = found.ok_or_else(|| DomainError::not_found("decision"))?;
        d.updated_at = self.op.now;
        Ok(d)
    }
    fn open_decision(&self, id: &str) -> Result<Decision> {
        let d = self.decision(id)?;
        if d.status != DecisionStatus::Open {
            return Err(DomainError::conflict(
                "decision is closed; propose one that supersedes it",
            ));
        }
        Ok(d)
    }
    fn investigation(&self, id: &str) -> Result<Investigation> {
        let found = self.board.investigations.get(id).cloned();
        let mut i = found.ok_or_else(|| DomainError::not_found("investigation"))?;
        i.updated_at = self.op.now;
        Ok(i)
    }
    fn open_investigation(&self, id: &str) -> Result<Investigation> {
        let i = self.investigation(id)?;
        if i.status != InvestigationStatus::Open {
            return Err(DomainError::conflict(
                "investigation no longer accepts findings",
            ));
        }
        Ok(i)
    }
    fn task(&self, id: &str) -> Result<Task> {
        let task = self.store.task(id)?;
        task.ok_or_else(|| DomainError::not_found("task"))
    }
    fn plan(&self, task_id: &str) -> TaskPlan {
        let mut plan = self.board.plans.get(task_id).cloned().unwrap_or(TaskPlan {
            task_id: task_id.to_owned(),
            investigation: None,
            objective_id: None,
            optional: false,
            role: String::new(),
            depends_on: vec![],
            updated_at: 0,
        });
        plan.updated_at = self.op.now;
        plan
    }
    fn works_on(&self, task: &Task) -> bool {
        self.is_mine(&task.creator)
            || task
                .assignee
                .as_ref()
                .is_some_and(|a| a.includes(self.actor()))
            || task.worker.as_ref().is_some_and(|w| self.is_mine(w))
    }
    /// An agent cannot lift a restriction on its own work, only on what it made.
    fn loosen(&self, creator: &Actor) -> Result<()> {
        if self.actor().is_human() || self.is_me(creator) {
            Ok(())
        } else {
            Err(DomainError::forbidden(
                "an agent can only lift what it set itself; ask a person",
            ))
        }
    }

    // ------------------------------------------------------------ input

    fn project(&self, id: Option<Id>) -> Result<Option<Id>> {
        if let Some(id) = &id {
            let project = self.store.project(id)?;
            let project = project.ok_or_else(|| DomainError::not_found("project"))?;
            if project.archived_at.is_some() {
                return Err(DomainError::conflict("project is archived"));
            }
        }
        Ok(id)
    }
    /// The given project, or that of the objective.
    fn scope(&self, project: Option<Id>, objective: Option<&Id>) -> Result<Option<Id>> {
        let inherited = match objective {
            Some(id) => self.objective(id)?.project_id,
            None => None,
        };
        match project {
            Some(_) => self.project(project),
            None => Ok(inherited),
        }
    }
    fn active_member(&self, id: &str) -> Result<()> {
        let member = self.store.member(id)?;
        let member = member.ok_or_else(|| DomainError::not_found("member"))?;
        if member.revoked_at.is_some() {
            return Err(DomainError::conflict("member is revoked"));
        }
        Ok(())
    }
    /// Existing and active. A person is always the member, never one device.
    fn target(&self, mut target: Target, needs: Capability) -> Result<Target> {
        self.active_member(&target.member_id)?;
        if let Some(id) = &target.identity_id {
            let identity = self.store.identity(id)?;
            let identity = identity.ok_or_else(|| DomainError::not_found("identity"))?;
            if identity.member_id != target.member_id {
                return Err(DomainError::invalid("identity belongs to another member"));
            }
            if !identity.is_active(self.op.now) {
                return Err(DomainError::conflict("identity is revoked or expired"));
            }
            match identity.kind {
                ActorKind::Human => target.identity_id = None,
                ActorKind::Agent if !identity.capabilities.contains(&needs) => {
                    return Err(DomainError::conflict(format!(
                        "{} needs the {needs:?} capability",
                        identity.label
                    )));
                }
                ActorKind::Agent => {}
            }
        }
        Ok(target)
    }
    fn people(&self, targets: Vec<Target>, needs: Capability) -> Result<Vec<Target>> {
        limit(targets.len() <= bounds::PEOPLE, "participants")?;
        let mut out: Vec<Target> = Vec::new();
        for target in targets {
            let target = self.target(target, needs)?;
            if !out.contains(&target) {
                out.push(target);
            }
        }
        Ok(out)
    }
    fn evidence(&self, evidence: Vec<Evidence>) -> Result<Vec<Evidence>> {
        limit(evidence.len() <= bounds::EVIDENCE, "pieces of evidence")?;
        let check = |e: Evidence| {
            let missing = |what| Err(DomainError::not_found(what));
            match &e.source {
                None => {}
                Some(Source::Url(url)) => check_url(url)?,
                Some(Source::Task(id)) => drop(self.task(id)?),
                Some(Source::Discovery(id)) => drop(self.discovery(id)?),
                Some(Source::Investigation(id)) => drop(self.investigation(id)?),
                Some(Source::Submission(id)) if self.store.submission(id)?.is_none() => {
                    return missing("submission");
                }
                Some(Source::Comment(id)) if self.store.comment(id)?.is_none() => {
                    return missing("comment");
                }
                Some(Source::Submission(_) | Source::Comment(_)) => {}
            }
            Ok(Evidence {
                summary: required("evidence summary", &e.summary, bounds::SUMMARY)?,
                source: e.source,
            })
        };
        evidence.into_iter().map(check).collect()
    }
    fn node(&self, node: &Node) -> Result<()> {
        match node {
            Node::Objective(id) => drop(self.objective(id)?),
            Node::Task(id) => drop(self.task(id)?),
        }
        Ok(())
    }
    fn dependencies(&self, depends_on: Vec<Dependency>) -> Result<Vec<Dependency>> {
        limit(depends_on.len() <= bounds::DEPENDENCIES, "dependencies")?;
        let mut seen = BTreeSet::new();
        for d in &depends_on {
            self.node(&d.on)?;
            if !seen.insert(&d.on) {
                return Err(DomainError::invalid("a dependency is listed twice"));
            }
        }
        Ok(depends_on)
    }
    /// Unique texts. Known ones keep their ID and evidence.
    fn criteria(&self, texts: &[String], old: &[Criterion]) -> Result<Vec<Criterion>> {
        limit(texts.len() <= bounds::CRITERIA, "success criteria")?;
        if texts.is_empty() {
            return Err(DomainError::invalid(
                "an objective needs at least one success criterion",
            ));
        }
        let mut id = next(old.iter().map(|c| c.id));
        let mut out: Vec<Criterion> = Vec::new();
        for value in texts {
            let value = required("success criterion", value, bounds::SUMMARY)?;
            if out.iter().any(|c| c.text == value) {
                return Err(DomainError::invalid("a success criterion is listed twice"));
            }
            out.push(match old.iter().find(|c| c.text == value) {
                Some(known) => known.clone(),
                None => {
                    id += 1;
                    Criterion {
                        id: id - 1,
                        text: value,
                        evidence: vec![],
                        met: None,
                    }
                }
            });
        }
        Ok(out)
    }

    // ------------------------------------------------------------ actions

    fn run(&self, action: Action) -> Result<Draft> {
        use Action as A;
        match action {
            A::CreateObjective(draft) => {
                let o = self.new_objective(draft)?;
                let did = match o.status {
                    ObjectiveStatus::Proposed => "Objective proposed",
                    _ => "Objective started",
                };
                Ok(Draft::new(Record::Objective(o), did))
            }
            A::EditObjective {
                objective_id,
                title: new_title,
                outcome,
                criteria,
                responsible,
            } => {
                let mut o = self.stewarded(&objective_id, Capability::Create)?;
                if o.status == ObjectiveStatus::Active {
                    self.manage_objective(&o, "change an objective that has started")?;
                }
                if let Some(value) = new_title {
                    o.title = title(&value)?;
                }
                if let Some(value) = outcome {
                    o.outcome = required("outcome", &value, bounds::DETAIL)?;
                }
                if let Some(texts) = criteria {
                    let criteria = self.criteria(&texts, &o.criteria)?;
                    let kept = |old: &Criterion| criteria.iter().any(|c| c.text == old.text);
                    if !o.criteria.iter().all(kept) {
                        self.loosen(&o.created_by)?;
                    }
                    o.criteria = criteria;
                }
                if let Some(targets) = responsible {
                    o.responsible = self.people(targets, Capability::Work)?;
                }
                Ok(Draft::new(Record::Objective(o), "Objective edited"))
            }
            A::MoveObjective {
                objective_id,
                parent,
                optional,
            } => {
                let mut o = self.stewarded(&objective_id, Capability::Create)?;
                if o.status == ObjectiveStatus::Active {
                    const MOVE: &str = "move an objective that has started";
                    self.manage_objective(&o, MOVE)?;
                    self.manage(o.project_id.as_ref(), parent.as_ref(), MOVE)?;
                    // An active branch counts toward its parent.
                    if let Some(old) = &o.parent {
                        self.stewards(&self.objective(old)?)?;
                        if !o.optional && (optional || parent.as_ref() != Some(old)) {
                            self.loosen(&o.created_by)?;
                        }
                    }
                    if let Some(new) = &parent {
                        self.stewards(&self.objective(new)?)?;
                    }
                }
                if let Some(new) = &parent {
                    self.open_objective(new)?;
                }
                o.optional = optional && parent.is_some();
                o.parent = parent;
                Ok(Draft::new(Record::Objective(o), "Objective moved"))
            }
            A::StartObjective { objective_id } => {
                self.can(Capability::Create)?;
                let mut o = self.objective(&objective_id)?;
                self.manage_objective(&o, "start an objective")?;
                if o.status != ObjectiveStatus::Proposed {
                    return Err(DomainError::conflict("objective is not a proposal"));
                }
                match &o.parent {
                    Some(parent) => self.stewards(&self.open_objective(parent)?)?,
                    None => self.stewards(&o)?,
                }
                o.status = ObjectiveStatus::Active;
                Ok(Draft::new(Record::Objective(o), "Objective started"))
            }
            A::ProveCriterion {
                objective_id,
                criterion,
                evidence,
                note,
            } => self.prove(&objective_id, criterion, evidence, &note),
            A::CompleteObjective { objective_id, note } => {
                let mut o = self.stewarded(&objective_id, Capability::Work)?;
                if o.status != ObjectiveStatus::Active {
                    return Err(DomainError::conflict("objective has not been started"));
                }
                let progress =
                    with_status(self.store, self.op.now, |s| progress(self.board, &o, s))?;
                if !progress.missing.is_empty() {
                    return Err(DomainError::new(
                        ErrorCode::Blocked,
                        format!("not complete yet: {}", progress.missing.join("; ")),
                    ));
                }
                o.status = ObjectiveStatus::Completed;
                o.closed = Some(self.mark(text("note", &note, bounds::NOTE)?));
                Ok(Draft::new(Record::Objective(o), "Objective completed"))
            }
            A::AbandonObjective {
                objective_id,
                reason,
            } => {
                self.can(Capability::Create)?;
                let mut o = self.open_objective(&objective_id)?;
                // The person accountable for the parent can also decline a
                // branch, including after the parent was completed.
                let parent = o
                    .parent
                    .as_ref()
                    .and_then(|id| self.board.objectives.get(id));
                if !parent.is_some_and(|p| is_steward(p, self.actor())) {
                    self.stewards(&o)?;
                }
                if !(o.status == ObjectiveStatus::Proposed && self.is_me(&o.created_by)) {
                    self.manage_objective(&o, "abandon this objective")?;
                    if o.status == ObjectiveStatus::Active {
                        self.loosen(&o.created_by)?;
                    }
                }
                o.status = ObjectiveStatus::Abandoned;
                o.closed = Some(self.mark(required("reason", &reason, bounds::NOTE)?));
                Ok(Draft::new(Record::Objective(o), "Objective abandoned"))
            }
            A::ReopenObjective { objective_id } => {
                self.can(Capability::Create)?;
                let mut o = self.objective(&objective_id)?;
                self.manage_objective(&o, "reopen an objective")?;
                self.stewards(&o)?;
                if !o.status.is_closed() {
                    return Err(DomainError::conflict("objective is not closed"));
                }
                // An agent cannot undo someone else's decision to close it.
                if let Some(closed) = &o.closed {
                    self.loosen(&closed.by)?;
                }
                if let Some(parent) = &o.parent {
                    self.stewards(&self.open_objective(parent)?)?;
                }
                o.status = ObjectiveStatus::Active;
                o.closed = None;
                Ok(Draft::new(Record::Objective(o), "Objective reopened"))
            }
            A::ReportBlocker {
                objective_id,
                task_id,
                note,
            } => self.report_blocker(&objective_id, task_id, &note),
            A::ClearBlocker {
                objective_id,
                blocker_id,
                note,
            } => {
                self.can(Capability::Discuss)?;
                let mut o = self.objective(&objective_id)?;
                let steward = self.stewards(&o);
                let mark = self.mark(text("note", &note, bounds::NOTE)?);
                let blocker = o.blockers.iter_mut().find(|b| b.id == blocker_id);
                let blocker = blocker.ok_or_else(|| DomainError::not_found("blocker"))?;
                if !self.is_mine(&blocker.reported.by) {
                    steward?;
                }
                self.loosen(&blocker.reported.by)?;
                if blocker.cleared.is_some() {
                    return Err(DomainError::conflict("blocker was already cleared"));
                }
                blocker.cleared = Some(mark);
                Ok(Draft::new(Record::Objective(o), "Blocker cleared"))
            }

            A::AddTask { task } => self.planned_task(task, None),
            A::AddTypedTask { task, work_type } => self.planned_task(task, Some(work_type)),
            A::LinkTask {
                task_id,
                objective_id,
                optional,
                role,
            } => self.link_task(&task_id, objective_id, optional, &role),
            A::AddDependency { of, on, optional } => {
                self.node(&on)?;
                self.edit_dependencies(&of, |depends_on| {
                    match depends_on.iter_mut().find(|d| d.on == on) {
                        Some(known) => {
                            let looser = optional && !known.optional;
                            known.optional = optional;
                            Ok(looser)
                        }
                        None => {
                            limit(depends_on.len() < bounds::DEPENDENCIES, "dependencies")?;
                            depends_on.push(Dependency {
                                on: on.clone(),
                                optional,
                            });
                            Ok(false)
                        }
                    }
                })
            }
            A::RemoveDependency { of, on } => self.edit_dependencies(&of, |depends_on| {
                let at = depends_on.iter().position(|d| d.on == on);
                let at = at.ok_or_else(|| DomainError::not_found("dependency"))?;
                Ok(!depends_on.remove(at).optional)
            }),

            A::RecordDiscovery(draft) => self.record_discovery(draft),
            A::DisposeDiscovery {
                discovery_id,
                disposition,
                note,
            } => {
                self.can(Capability::Discuss)?;
                let mut d = self.open_discovery(&discovery_id)?;
                if !self.is_me(&d.by) {
                    self.manage(
                        d.project_id.as_ref(),
                        None,
                        "triage someone else's discovery",
                    )?;
                }
                let did = match disposition {
                    Disposition::Investigating => "Investigating discovery",
                    Disposition::Saved => "Discovery saved",
                    Disposition::Discussing => "Discussing discovery",
                    Disposition::Dismissed => "Discovery dismissed",
                    Disposition::New | Disposition::Converted => {
                        return Err(DomainError::invalid(
                            "choose investigating, saved, discussing or dismissed",
                        ));
                    }
                };
                d.disposition = disposition;
                d.disposed = Some(self.mark(text("note", &note, bounds::NOTE)?));
                Ok(Draft::new(Record::Discovery(d), did))
            }
            A::DiscoveryToTask {
                discovery_id,
                mut task,
            } => {
                let d = self.open_discovery(&discovery_id)?;
                if task.project_id.is_none() && task.objective_id.is_none() {
                    task.project_id = d.project_id.clone();
                }
                let objective = task.objective_id.as_ref();
                self.convert(&d, task.project_id.clone(), objective)?;
                let became = Node::Task(self.op.op_id.clone());
                Ok(self
                    .create_task(task, None, false)?
                    .and(self.converted(d, became)))
            }
            A::DiscoveryToObjective {
                discovery_id,
                mut objective,
            } => {
                let d = self.open_discovery(&discovery_id)?;
                if objective.project_id.is_none() && objective.parent.is_none() {
                    objective.project_id = d.project_id.clone();
                }
                let parent = objective.parent.as_ref();
                self.convert(&d, objective.project_id.clone(), parent)?;
                let o = self.new_objective(objective)?;
                let became = Node::Objective(o.id.clone());
                Ok(
                    Draft::new(Record::Objective(o), "Objective created from a discovery")
                        .and(self.converted(d, became)),
                )
            }

            A::ProposeDecision(draft) => self.propose_decision(draft),
            A::Recommend {
                decision_id,
                option,
                reason,
            } => {
                self.can(Capability::Discuss)?;
                let mut d = self.open_decision(&decision_id)?;
                self.recommend(&mut d, option, &reason)?;
                Ok(Draft::new(Record::Decision(d), "Option recommended"))
            }
            A::Vote {
                decision_id,
                option,
                reason,
            } => self.vote(&decision_id, option, &reason),
            A::WithdrawDecision {
                decision_id,
                reason,
            } => {
                let mut d = self.open_decision(&decision_id)?;
                if !self.is_me(&d.created_by) {
                    self.human("withdraw this decision")?;
                    self.allow(
                        self.is_party(&d) || self.is_mine(&d.created_by),
                        "only the proposer, a party or an admin can withdraw a decision",
                    )?;
                }
                let sealed = self.erase(&vote_group(&d.id))?;
                d.status = DecisionStatus::Withdrawn;
                d.withdrawn = Some(self.mark(required("reason", &reason, bounds::NOTE)?));
                Ok(Draft {
                    sealed,
                    ..Draft::new(Record::Decision(d), "Decision withdrawn")
                })
            }
            A::ApproveFollowUp {
                decision_id,
                index,
                assignee,
            } => self.approve_follow_up(&decision_id, index, assignee),

            A::OpenInvestigation(draft) => self.open_new_investigation(draft),
            A::DeployInvestigator {
                investigation_id,
                participant,
            } => self.deploy_investigator(&investigation_id, participant),
            A::SubmitFinding {
                investigation_id,
                finding,
            } => {
                let mut draft = self.submit_finding(&investigation_id, finding)?;
                // The first contribution and its task completion must commit
                // together. Replacing a sealed finding is not another run.
                let me = self.actor().principal_id();
                if let Some(task) = self.active_investigation_task(&investigation_id, me)? {
                    if task
                        .active_claim(self.op.now)
                        .is_none_or(|c| !self.is_me(&c.holder))
                    {
                        return Err(DomainError::new(
                            ErrorCode::ClaimLost,
                            "claim your investigation task before submitting",
                        ));
                    }
                    draft.task = Some(extension::base(
                        self.store,
                        self.op,
                        Command::CompleteTask {
                            task_id: task.id,
                            force: false,
                            note: None,
                        },
                    )?);
                } else if self
                    .board
                    .investigation_tasks(&investigation_id, me)
                    .next()
                    .is_some()
                    && !self.board.investigations[&investigation_id]
                        .submitted
                        .iter()
                        .any(|id| id == me)
                {
                    return Err(DomainError::new(
                        ErrorCode::ClaimLost,
                        "the assignment ended; ask the organizer to deploy it again",
                    ));
                }
                Ok(draft)
            }
            A::ExcuseParticipant {
                investigation_id,
                participant,
            } => self.excuse(&investigation_id, &participant),
            A::ConcludeInvestigation {
                investigation_id,
                summary,
            } => {
                let mut i = self.investigation(&investigation_id)?;
                self.runs(&i)?;
                if i.status != InvestigationStatus::Comparing {
                    return Err(DomainError::conflict(
                        "findings are not ready to compare, or it is already closed",
                    ));
                }
                i.status = InvestigationStatus::Concluded;
                i.closed = Some(self.mark(required("summary", &summary, bounds::DETAIL)?));
                Ok(Draft::new(
                    Record::Investigation(i),
                    "Investigation concluded",
                ))
            }
            A::CancelInvestigation {
                investigation_id,
                reason,
            } => {
                let mut i = self.investigation(&investigation_id)?;
                self.runs(&i)?;
                if i.closed.is_some() {
                    return Err(DomainError::conflict("investigation is closed"));
                }
                for person in &i.participants {
                    self.ensure_investigator_stopped(&i, principal(person))?;
                }
                let sealed = self.erase(&finding_group(&i.id))?;
                i.status = InvestigationStatus::Cancelled;
                i.closed = Some(self.mark(required("reason", &reason, bounds::NOTE)?));
                Ok(Draft {
                    sealed,
                    ..Draft::new(Record::Investigation(i), "Investigation cancelled")
                })
            }
            A::Remark { on, body } => self.remark(on, &body),
        }
    }

    // ------------------------------------------------------------ objectives

    fn new_objective(&self, draft: ObjectiveDraft) -> Result<Objective> {
        self.can(Capability::Create)?;
        let project_id = self.scope(draft.project_id, draft.parent.as_ref())?;
        let proposed =
            draft.propose || !self.manages(project_id.as_ref(), draft.parent.as_ref())?;
        if let Some(id) = &draft.parent {
            let parent = self.open_objective(id)?;
            if !proposed {
                self.allow(
                    is_steward(&parent, self.actor()),
                    "only a steward can start a branch here; propose it instead",
                )?;
            }
        }
        let mut responsible = self.people(draft.responsible, Capability::Work)?;
        if responsible.is_empty() {
            responsible.push(self.actor().as_target());
        }
        Ok(Objective {
            id: self.op.op_id.clone(),
            number: next(self.board.objectives.values().map(|o| o.number)),
            title: title(&draft.title)?,
            outcome: required("outcome", &draft.outcome, bounds::DETAIL)?,
            criteria: self.criteria(&draft.criteria, &[])?,
            project_id,
            optional: draft.optional && draft.parent.is_some(),
            parent: draft.parent,
            responsible,
            depends_on: self.dependencies(draft.depends_on)?,
            blockers: vec![],
            status: if proposed {
                ObjectiveStatus::Proposed
            } else {
                ObjectiveStatus::Active
            },
            created_by: self.actor().clone(),
            created_at: self.op.now,
            updated_at: self.op.now,
            closed: None,
        })
    }

    fn prove(
        &self,
        objective_id: &str,
        criterion: u32,
        evidence: Vec<Evidence>,
        note: &str,
    ) -> Result<Draft> {
        let mut o = self.stewarded(objective_id, Capability::Work)?;
        if o.status != ObjectiveStatus::Active {
            return Err(DomainError::conflict("objective has not been started"));
        }
        let evidence = self.evidence(evidence)?;
        for e in &evidence {
            match &e.source {
                Some(Source::Task(id)) if self.task(id)?.status != TaskStatus::Done => {
                    return Err(DomainError::conflict("a task is evidence once it is done"));
                }
                Some(Source::Investigation(id)) if self.investigation(id)?.findings.is_empty() => {
                    return Err(DomainError::conflict(
                        "an investigation is evidence once its findings are public",
                    ));
                }
                _ => {}
            }
        }
        let met = !evidence.is_empty();
        if met && evidence.iter().all(|e| e.source.is_none()) {
            return Err(DomainError::invalid(
                "at least one piece of evidence needs a source that others can check",
            ));
        }
        let mark = self.mark(text("note", note, bounds::NOTE)?);
        let c = o.criteria.iter_mut().find(|c| c.id == criterion);
        let c = c.ok_or_else(|| DomainError::not_found("success criterion"))?;
        c.evidence = evidence;
        c.met = met.then_some(mark);
        let did = if met {
            "Criterion met"
        } else {
            "Criterion evidence withdrawn"
        };
        Ok(Draft::new(Record::Objective(o), did))
    }

    fn report_blocker(&self, id: &str, task_id: Option<Id>, note: &str) -> Result<Draft> {
        self.can(Capability::Discuss)?;
        let mut o = self.open_objective(id)?;
        let mut participant = false;
        if let Some(id) = &task_id {
            if self.plan(id).objective_id.as_ref() != Some(&o.id) {
                return Err(DomainError::invalid("task is not part of this objective"));
            }
            participant = self.works_on(&self.task(id)?);
        }
        if !participant {
            self.stewards(&o)?;
        }
        if o.blockers.len() >= bounds::BLOCKERS {
            // Make room by forgetting the oldest one that was cleared.
            let cleared = o.blockers.iter().position(|b| b.cleared.is_some());
            limit(cleared.is_some(), "open blockers on this objective")?;
            cleared.map(|i| o.blockers.remove(i));
        }
        o.blockers.push(Blocker {
            id: self.op.op_id.clone(),
            task_id,
            reported: self.mark(required("blocker", note, bounds::NOTE)?),
            cleared: None,
        });
        Ok(Draft::new(Record::Objective(o), "Blocker reported"))
    }

    // ------------------------------------------------------------ plan

    fn planned_task(&self, task: TaskDraft, work_type: Option<String>) -> Result<Draft> {
        if task.objective_id.is_none() && task.depends_on.is_empty() {
            return Err(DomainError::invalid(
                "name an objective or a prerequisite for this task",
            ));
        }
        self.create_task(task, work_type, false)
    }

    /// Approved follow-ups and investigation assignments already have authorization.
    fn create_task(
        &self,
        draft: TaskDraft,
        work_type: Option<String>,
        approved: bool,
    ) -> Result<Draft> {
        let assignee = draft.assignee;
        if let Some(id) = &draft.objective_id {
            let o = self.open_objective(id)?;
            if !approved {
                self.stewards(&o)?;
            }
            // Assigning notifies people and can wake agents.
            if o.status == ObjectiveStatus::Proposed && assignee.is_some() {
                return Err(DomainError::conflict(
                    "start the objective before assigning its tasks",
                ));
            }
        }
        let id = self.op.op_id.clone();
        let mut plan = self.plan(&id);
        plan.role = text("role", &draft.role, bounds::SUMMARY)?;
        plan.depends_on = self.dependencies(draft.depends_on)?;
        plan.optional = draft.optional && draft.objective_id.is_some();
        let project_id = self.scope(draft.project_id, draft.objective_id.as_ref())?;
        plan.objective_id = draft.objective_id;
        let task = crate::ops::decide(
            self.store,
            self.op,
            self.access,
            crate::ops::Action::CreateTask {
                work_type,
                title: draft.title,
                body: draft.body,
                project_id,
                priority: draft.priority,
                assignee,
            },
        )?;
        let planned =
            plan.objective_id.is_some() || !plan.depends_on.is_empty() || !plan.role.is_empty();
        Ok(Draft {
            task: Some(task),
            records: planned.then_some(Record::Plan(plan)).into_iter().collect(),
            ..Draft::default()
        })
    }

    fn link_task(
        &self,
        task_id: &str,
        objective_id: Option<Id>,
        optional: bool,
        role: &str,
    ) -> Result<Draft> {
        self.can(Capability::Create)?;
        let task = self.task(task_id)?;
        let mut plan = self.plan(task_id);
        if objective_id.is_none() && plan.objective_id.is_none() {
            return Err(DomainError::conflict("task is not part of an objective"));
        }
        let moved = plan.objective_id != objective_id;
        let mut steward = false;
        if let Some(old) = &plan.objective_id {
            steward = self.stewards(&self.objective(old)?).is_ok();
            if moved || (optional && !plan.optional) {
                self.loosen(&task.creator)?;
            }
        }
        // Linking someone's task holds back their work, so it takes both sides.
        if moved || !steward {
            self.allow(
                self.works_on(&task) || (objective_id.is_none() && steward),
                "only a participant of the task can move it to an objective",
            )?;
        }
        if let Some(new) = &objective_id {
            self.stewards(&self.open_objective(new)?)?;
        }
        plan.optional = optional && objective_id.is_some();
        plan.role = text("role", role, bounds::SUMMARY)?;
        plan.objective_id = objective_id;
        let did = if plan.objective_id.is_some() {
            "Task linked"
        } else {
            "Task unlinked"
        };
        Ok(Draft::of_plan(plan, &task, did))
    }

    /// `edit` says whether it lifted a restriction.
    fn edit_dependencies(
        &self,
        of: &Node,
        edit: impl FnOnce(&mut Vec<Dependency>) -> Result<bool>,
    ) -> Result<Draft> {
        const DID: &str = "Dependencies changed";
        match of {
            Node::Objective(id) => {
                let mut o = self.stewarded(id, Capability::Create)?;
                if edit(&mut o.depends_on)? {
                    self.loosen(&o.created_by)?;
                }
                Ok(Draft::new(Record::Objective(o), DID))
            }
            Node::Task(id) => {
                self.can(Capability::Create)?;
                let task = self.task(id)?;
                if task.status.is_closed() {
                    return Err(DomainError::conflict("task is closed"));
                }
                let mut plan = self.plan(id);
                let steward = match &plan.objective_id {
                    Some(id) => self.stewards(&self.objective(id)?).is_ok(),
                    None => false,
                };
                self.allow(
                    steward || self.works_on(&task),
                    "only a participant of the task or a steward of its objective can do that",
                )?;
                if edit(&mut plan.depends_on)? {
                    self.loosen(&task.creator)?;
                }
                Ok(Draft::of_plan(plan, &task, DID))
            }
        }
    }

    // ------------------------------------------------------------ discoveries

    fn record_discovery(&self, draft: DiscoveryDraft) -> Result<Draft> {
        self.can(Capability::Discuss)?;
        let d = Discovery {
            id: self.op.op_id.clone(),
            number: next(self.board.discoveries.values().map(|d| d.number)),
            kind: draft.kind,
            title: title(&draft.title)?,
            detail: text("detail", &draft.detail, bounds::DETAIL)?,
            evidence: self.evidence(draft.evidence)?,
            confidence: draft.confidence,
            uncertainty: text("uncertainty", &draft.uncertainty, bounds::NOTE)?,
            impact: draft.impact,
            impact_detail: text("impact detail", &draft.impact_detail, bounds::NOTE)?,
            next_action: text("next action", &draft.next_action, bounds::NOTE)?,
            project_id: self.scope(draft.project_id, draft.objective_id.as_ref())?,
            objective_id: draft.objective_id,
            by: self.actor().clone(),
            created_at: self.op.now,
            updated_at: self.op.now,
            disposition: Disposition::New,
            disposed: None,
            became: None,
            remarks: vec![],
        };
        Ok(Draft::new(Record::Discovery(d), "Discovery"))
    }

    /// Whether the actor may turn `d` into work in this place.
    fn convert(&self, d: &Discovery, project: Option<Id>, objective: Option<&Id>) -> Result<()> {
        const WHAT: &str = "turn a discovery into work";
        self.can(Capability::Create)?;
        self.manage(d.project_id.as_ref(), None, WHAT)?;
        let project = self.scope(project, objective)?;
        self.manage(project.as_ref(), objective, WHAT)
    }

    fn converted(&self, mut d: Discovery, became: Node) -> Record {
        d.disposition = Disposition::Converted;
        d.disposed = Some(self.mark(String::new()));
        d.became = Some(became);
        Record::Discovery(d)
    }

    // ------------------------------------------------------------ decisions

    fn is_party(&self, d: &Decision) -> bool {
        d.parties.contains(&self.actor().member_id)
    }

    fn propose_decision(&self, draft: DecisionDraft) -> Result<Draft> {
        self.can(Capability::Discuss)?;
        limit(draft.options.len() <= bounds::OPTIONS, "options")?;
        limit(draft.parties.len() <= bounds::PEOPLE, "parties")?;
        limit(draft.follow_ups.len() <= bounds::FOLLOW_UPS, "follow-ups")?;
        limit(
            draft.objective_ids.len() <= bounds::DEPENDENCIES,
            "objectives",
        )?;
        if draft.options.is_empty() {
            return Err(DomainError::invalid("a decision needs at least one option"));
        }
        let mut parties: Vec<Id> = Vec::new();
        for id in draft.parties {
            self.active_member(&id)?;
            if !parties.contains(&id) {
                parties.push(id);
            }
        }
        if parties.is_empty() {
            return Err(DomainError::invalid("name at least one person who decides"));
        }
        for id in &draft.objective_ids {
            self.objective(id)?;
        }
        if let Some(id) = &draft.supersedes {
            self.can_supersede(id, &parties)?;
        }
        let mut options = Vec::new();
        for option in draft.options {
            let points = |what: &str, points: Vec<String>| {
                limit(points.len() <= bounds::POINTS, what)?;
                let points = points.iter().map(|p| required(what, p, bounds::SUMMARY));
                points.collect::<Result<Vec<_>>>()
            };
            options.push(Choice {
                title: title(&option.title)?,
                detail: text("option detail", &option.detail, bounds::DETAIL)?,
                pros: points("pros", option.pros)?,
                cons: points("cons", option.cons)?,
                evidence: self.evidence(option.evidence)?,
            });
        }
        let mut follow_ups = Vec::new();
        for f in draft.follow_ups {
            if f.option
                .is_some_and(|n| n == 0 || n as usize > options.len())
            {
                return Err(DomainError::invalid("a follow-up names no such option"));
            }
            let mut task = f.task;
            task.title = title(&task.title)?;
            task.body = text("follow-up description", &task.body, bounds::DETAIL)?;
            task.role = text("role", &task.role, bounds::SUMMARY)?;
            task.depends_on = self.dependencies(task.depends_on)?;
            task.project_id = self.project(task.project_id)?;
            if let Some(id) = &task.objective_id {
                self.objective(id)?;
            }
            if let Some(target) = task.assignee {
                task.assignee = Some(self.target(target, Capability::Work)?);
            }
            follow_ups.push(FollowUp {
                task,
                option: f.option,
                approved: None,
                task_id: None,
            });
        }
        let mut d = Decision {
            id: self.op.op_id.clone(),
            number: next(self.board.decisions.values().map(|d| d.number)),
            title: title(&draft.title)?,
            context: text("context", &draft.context, bounds::DETAIL)?,
            options,
            recommendations: vec![],
            project_id: self.scope(draft.project_id, draft.objective_ids.first())?,
            objective_ids: draft.objective_ids,
            parties,
            sealed: draft.sealed,
            responded: vec![],
            votes: vec![],
            status: DecisionStatus::Open,
            outcome: None,
            agreed_at: None,
            withdrawn: None,
            supersedes: draft.supersedes,
            superseded_by: None,
            follow_ups,
            created_by: self.actor().clone(),
            created_at: self.op.now,
            updated_at: self.op.now,
            remarks: vec![],
        };
        if let Some((option, reason)) = draft.recommend {
            self.recommend(&mut d, option, &reason)?;
        }
        Ok(Draft::new(Record::Decision(d), "Decision proposed"))
    }

    /// Whoever agreed to something must be asked before it is replaced.
    fn can_supersede(&self, id: &str, parties: &[Id]) -> Result<()> {
        let old = self.decision(id)?;
        if old.status != DecisionStatus::Agreed {
            return Err(DomainError::conflict(
                "only an agreed decision can be superseded",
            ));
        }
        for party in &old.parties {
            let member = self.store.member(party)?;
            let active = member.is_some_and(|m| m.revoked_at.is_none());
            if active && !parties.contains(party) {
                return Err(DomainError::forbidden(
                    "everyone who agreed to the old decision must be a party to the new one",
                ));
            }
        }
        let rival = self
            .board
            .decisions
            .values()
            .any(|d| d.status == DecisionStatus::Open && d.supersedes.as_deref() == Some(id));
        if rival {
            return Err(DomainError::conflict(
                "another open decision already supersedes this one",
            ));
        }
        Ok(())
    }

    /// Replaces the actor's earlier recommendation.
    fn recommend(&self, d: &mut Decision, option: u32, reason: &str) -> Result<()> {
        if d.is_hidden() && self.actor().is_human() && self.is_party(d) {
            return Err(DomainError::conflict(
                "parties can recommend once everyone has answered the sealed decision",
            ));
        }
        self.option(d, option)?;
        d.recommendations.retain(|r| !self.is_me(&r.reason.by));
        limit(
            d.recommendations.len() < bounds::RECOMMENDATIONS,
            "recommendations",
        )?;
        d.recommendations.push(Recommendation {
            option,
            reason: self.mark(required("reason", reason, bounds::NOTE)?),
        });
        Ok(())
    }

    fn option(&self, d: &Decision, option: u32) -> Result<()> {
        if option == 0 || option as usize > d.options.len() {
            return Err(DomainError::invalid(format!(
                "choose an option from 1 to {}",
                d.options.len()
            )));
        }
        Ok(())
    }

    fn vote(&self, id: &str, option: Option<u32>, reason: &str) -> Result<Draft> {
        self.human("agree to a decision")?;
        let mut d = self.open_decision(id)?;
        // Not even an admin can agree for someone else.
        if !self.is_party(&d) {
            return Err(DomainError::forbidden("you are not named in this decision"));
        }
        if let Some(option) = option {
            self.option(&d, option)?;
        }
        let vote = Vote {
            option,
            reason: self.mark(required("reason", reason, bounds::NOTE)?),
        };
        let me = self.actor().member_id.clone();
        let mut sealed = Vec::new();
        if d.is_hidden() {
            let group = vote_group(&d.id);
            let mut votes: Vec<(Id, Vote)> = self.unseal(&group)?;
            votes.retain(|(by, _)| *by != me && d.parties.contains(by));
            let value = seal(&vote, bounds::VOTE)?;
            votes.push((me.clone(), vote));
            d.responded = in_order(&d.parties, |id| votes.iter().any(|(by, _)| by == id));
            if d.responded.len() < d.parties.len() {
                sealed.push(Sealed {
                    group,
                    author: me,
                    value,
                });
                return Ok(Draft {
                    sealed,
                    ..Draft::new(Record::Decision(d), "Sealed vote received")
                });
            }
            votes.sort_by_key(|(by, _)| d.parties.iter().position(|p| p == by));
            d.votes = votes.into_iter().map(|(_, v)| v).collect();
            sealed = self.erase(&group)?;
        } else {
            if d.vote_of(&me).is_some_and(|v| v.option == option) {
                return Err(DomainError::conflict("that is already your vote"));
            }
            limit(d.votes.len() < bounds::VOTES, "changed votes; withdraw it")?;
            d.votes.push(vote);
            d.responded = in_order(&d.parties, |id| d.vote_of(id).is_some());
        }

        let agreed = agreement(&d);
        let mut old = None;
        let did = if agreed.is_some() {
            d.status = DecisionStatus::Agreed;
            d.outcome = agreed;
            d.agreed_at = Some(self.op.now);
            if let Some(id) = &d.supersedes {
                let mut replaced = self.decision(id)?;
                replaced.status = DecisionStatus::Superseded;
                replaced.superseded_by = Some(d.id.clone());
                old = Some(Record::Decision(replaced));
            }
            "Decision agreed"
        } else if d.responded.len() == d.parties.len() {
            "No agreement yet"
        } else {
            "Vote cast"
        };
        let mut draft = Draft::new(Record::Decision(d), did);
        draft.records.extend(old);
        draft.sealed = sealed;
        Ok(draft)
    }

    fn approve_follow_up(&self, id: &str, index: u32, assignee: Option<Target>) -> Result<Draft> {
        self.human("approve follow-up work")?;
        let mut d = self.decision(id)?;
        self.allow(
            self.is_party(&d) || self.is_mine(&d.created_by),
            "only the proposer, a party or an admin can approve follow-ups",
        )?;
        if d.status != DecisionStatus::Agreed {
            return Err(DomainError::conflict(
                "follow-ups can be approved while the decision is agreed",
            ));
        }
        let outcome = d.outcome;
        let mark = self.mark(String::new());
        let follow_up = d.follow_ups.get_mut(index as usize);
        let follow_up = follow_up.ok_or_else(|| DomainError::not_found("follow-up"))?;
        if follow_up.option.is_some() && follow_up.option != outcome {
            return Err(DomainError::conflict(
                "that follow-up belongs to an option that was not agreed",
            ));
        }
        if follow_up.approved.is_some() {
            return Err(DomainError::conflict("follow-up was already approved"));
        }
        follow_up.approved = Some(mark);
        follow_up.task_id = Some(self.op.op_id.clone());
        let mut task = follow_up.task.clone();
        if task.project_id.is_none() && task.objective_id.is_none() {
            task.project_id = d.project_id.clone();
        }
        task.assignee = assignee.or(task.assignee);
        Ok(self.create_task(task, None, true)?.and(Record::Decision(d)))
    }

    // ------------------------------------------------------------ investigations

    /// The opener in person, their owner, or an admin.
    fn runs(&self, i: &Investigation) -> Result<()> {
        if self.is_me(&i.created_by) {
            return Ok(());
        }
        self.human("close this investigation")?;
        self.allow(
            self.is_mine(&i.created_by),
            "only whoever opened it or an admin can do that",
        )
    }

    fn open_new_investigation(&self, draft: InvestigationDraft) -> Result<Draft> {
        self.can(Capability::Discuss)?;
        let participants = self.people(draft.participants, Capability::Discuss)?;
        if participants.is_empty() {
            return Err(DomainError::invalid("name at least one participant"));
        }
        let mut project_id = self.scope(draft.project_id, draft.objective_id.as_ref())?;
        let mut discovery = None;
        if let Some(id) = &draft.discovery_id {
            let mut d = self.open_discovery(id)?;
            project_id = project_id.or_else(|| d.project_id.clone());
            // Linking an investigation must not erase someone else's triage.
            if d.disposition == Disposition::New {
                d.disposition = Disposition::Investigating;
                d.disposed = Some(self.mark(String::new()));
                discovery = Some(Record::Discovery(d));
            }
        }
        let i = Investigation {
            id: self.op.op_id.clone(),
            number: next(self.board.investigations.values().map(|i| i.number)),
            title: title(&draft.title)?,
            question: required("question", &draft.question, bounds::DETAIL)?,
            project_id,
            objective_id: draft.objective_id,
            discovery_id: draft.discovery_id,
            participants,
            excused: vec![],
            concealed: draft.concealed,
            submitted: vec![],
            findings: vec![],
            status: InvestigationStatus::Open,
            closed: None,
            created_by: self.actor().clone(),
            created_at: self.op.now,
            updated_at: self.op.now,
            remarks: vec![],
        };
        let mut draft = Draft::new(Record::Investigation(i), "Investigation opened");
        draft.records.extend(discovery);
        Ok(draft)
    }

    fn active_investigation_task(&self, id: &str, operator: &str) -> Result<Option<Task>> {
        for task_id in self.board.investigation_tasks(id, operator) {
            let task = self.task(task_id)?;
            if !task.status.is_closed() {
                return Ok(Some(task));
            }
        }
        Ok(None)
    }

    fn ensure_investigator_stopped(&self, i: &Investigation, who: &str) -> Result<()> {
        if let Some(task) = self.active_investigation_task(&i.id, who)? {
            return Err(DomainError::conflict(format!(
                "cancel investigation task #{} first",
                task.number
            )));
        }
        Ok(())
    }

    fn deploy_investigator(&self, id: &str, participant: Target) -> Result<Draft> {
        self.human("deploy an investigator")?;
        let i = self.open_investigation(id)?;
        self.runs(&i)?;
        let agent = self.target(participant, Capability::Discuss)?;
        let Some(operator) = agent.identity_id.clone() else {
            return Err(DomainError::invalid("choose an agent participant"));
        };
        if !i.participants.contains(&agent) || i.submitted.contains(&operator) {
            return Err(DomainError::conflict(
                "choose a participant who still owes a finding",
            ));
        }
        self.ensure_investigator_stopped(&i, &operator)?;
        let mut draft = self.create_task(TaskDraft {
            title: i.title,
            assignee: Some(agent),
            body: format!("Independent investigation I{0}. Read it with war investigations show I{0}. Return your finding only with war investigations submit I{0}. Keep the analysis out of shared tasks, comments and attachments.", i.number),
            project_id: i.project_id,
            objective_id: i.objective_id,
            role: format!("Independent investigation I{}", i.number),
            optional: true,
            ..TaskDraft::default()
        }, None, true)?;
        let [Record::Plan(plan)] = draft.records.as_mut_slice() else {
            return Err(DomainError::conflict("missing investigation plan"));
        };
        plan.investigation = Some(InvestigationWork {
            investigation_id: i.id,
            operator,
        });
        Ok(draft)
    }

    fn submit_finding(&self, id: &str, draft: FindingDraft) -> Result<Draft> {
        self.can(Capability::Discuss)?;
        let mut i = self.open_investigation(id)?;
        let me = self.actor().principal_id().to_owned();
        // Independent work: neither owners nor admins can answer for someone.
        if !i.participants.iter().any(|t| principal(t) == me) {
            return Err(DomainError::forbidden(
                "you are not a participant of this investigation",
            ));
        }
        let finding = Finding {
            by: self.actor().clone(),
            at: self.op.now,
            content: FindingDraft {
                conclusion: required("conclusion", &draft.conclusion, bounds::DETAIL)?,
                detail: text("detail", &draft.detail, bounds::FINDING_DETAIL)?,
                confidence: draft.confidence,
                uncertainty: text("uncertainty", &draft.uncertainty, bounds::NOTE)?,
                evidence: self.evidence(draft.evidence)?,
            },
        };
        let value = seal(&finding, bounds::FINDING)?;
        if !i.concealed {
            i.findings.retain(|f| f.by.principal_id() != me);
            i.findings.push(finding);
            return Ok(Self::collected(i, vec![]));
        }
        let group = finding_group(&i.id);
        let mut findings = self.sealed_findings(&i)?;
        findings.retain(|f| f.by.principal_id() != me);
        findings.push(finding);
        let own = Sealed {
            group,
            author: me,
            value,
        };
        self.reveal_if_complete(i, findings, Some(own))
    }

    fn excuse(&self, id: &str, participant: &Target) -> Result<Draft> {
        self.human("excuse a participant")?;
        let mut i = self.open_investigation(id)?;
        self.runs(&i)?;
        let who = principal(participant);
        let at = i.participants.iter().position(|t| principal(t) == who);
        let at = at.ok_or_else(|| DomainError::not_found("participant"))?;
        let findings = if i.concealed {
            self.sealed_findings(&i)?
        } else {
            i.findings.clone()
        };
        if findings.iter().any(|f| f.by.principal_id() == who) {
            return Err(DomainError::conflict("they have already submitted"));
        }
        self.ensure_investigator_stopped(&i, who)?;
        let excused = i.participants.remove(at);
        i.excused.push(excused);
        if i.participants.is_empty() {
            return Err(DomainError::conflict(
                "nobody would be left; cancel the investigation instead",
            ));
        }
        if i.concealed {
            self.reveal_if_complete(i, findings, None)
        } else {
            Ok(Self::collected(i, vec![]))
        }
    }

    /// Publishes everything at once, or only who has submitted.
    fn reveal_if_complete(
        &self,
        mut i: Investigation,
        findings: Vec<Finding>,
        own: Option<Sealed>,
    ) -> Result<Draft> {
        let has = |t: &&Target| findings.iter().any(|f| f.by.principal_id() == principal(t));
        let submitted = i.participants.iter().filter(has);
        i.submitted = submitted.map(|t| principal(t).to_owned()).collect();
        if i.submitted.len() < i.participants.len() {
            let did = if own.is_some() {
                "Concealed finding received"
            } else {
                "Participant excused"
            };
            return Ok(Draft {
                sealed: own.into_iter().collect(),
                ..Draft::new(Record::Investigation(i), did)
            });
        }
        i.findings = findings;
        let sealed = self.erase(&finding_group(&i.id))?;
        Ok(Self::collected(i, sealed))
    }

    /// Findings are public. Puts them in the order of participants.
    fn collected(mut i: Investigation, sealed: Vec<Sealed>) -> Draft {
        let of = |id: &str| i.participants.iter().position(|t| principal(t) == id);
        i.findings.sort_by_key(|f| of(f.by.principal_id()));
        let submitted = i.findings.iter();
        i.submitted = submitted.map(|f| f.by.principal_id().to_owned()).collect();
        let did = if i.submitted.len() == i.participants.len() {
            i.status = InvestigationStatus::Comparing;
            "Findings ready to compare"
        } else {
            "Finding received"
        };
        Draft {
            sealed,
            ..Draft::new(Record::Investigation(i), did)
        }
    }

    fn sealed_findings(&self, i: &Investigation) -> Result<Vec<Finding>> {
        let all: Vec<(Id, Finding)> = self.unseal(&finding_group(&i.id))?;
        let asked = |id: &Id| i.participants.iter().any(|t| principal(t) == id);
        Ok(all
            .into_iter()
            .filter(|(by, _)| asked(by))
            .map(|(_, f)| f)
            .collect())
    }

    fn remark(&self, on: Subject, body: &str) -> Result<Draft> {
        self.can(Capability::Discuss)?;
        let mark = self.mark(required("remark", body, bounds::NOTE)?);
        let hidden = |hidden: bool| {
            if hidden {
                return Err(DomainError::conflict(
                    "contributions are still sealed; discuss them once everyone has answered",
                ));
            }
            Ok(())
        };
        let mut record = match on {
            Subject::Discovery(id) => Record::Discovery(self.discovery(&id)?),
            Subject::Decision(id) => {
                let d = self.decision(&id)?;
                hidden(d.is_hidden())?;
                Record::Decision(d)
            }
            Subject::Investigation(id) => {
                let i = self.investigation(&id)?;
                hidden(i.is_hidden())?;
                Record::Investigation(i)
            }
        };
        let remarks = match &mut record {
            Record::Discovery(r) => &mut r.remarks,
            Record::Decision(r) => &mut r.remarks,
            Record::Investigation(r) => &mut r.remarks,
            Record::Objective(_) | Record::Plan(_) => unreachable!("not a remark subject"),
        };
        limit(remarks.len() < bounds::REMARKS, "remarks")?;
        remarks.push(mark);
        Ok(Draft::new(record, "Remark"))
    }

    // ------------------------------------------------------------ sealed

    /// Contributions by author.
    fn unseal<T: DeserializeOwned>(&self, group: &str) -> Result<Vec<(Id, T)>> {
        let rows = self.store.sealed(group)?;
        let rows = rows.into_iter().filter(|s| !s.value.is_empty());
        rows.map(|s| match serde_json::from_str(&s.value) {
            Ok(value) => Ok((s.author, value)),
            // Never include the parser's message: it can quote the content.
            Err(_) => Err(DomainError::internal("unreadable sealed contribution")),
        })
        .collect()
    }
    /// Removes the private copies in the same commit that publishes or drops them.
    fn erase(&self, group: &str) -> Result<Vec<Sealed>> {
        let rows = self.store.sealed(group)?.into_iter();
        Ok(rows
            .filter(|s| !s.value.is_empty())
            .map(|s| Sealed {
                value: String::new(),
                ..s
            })
            .collect())
    }
}

/// JSON within what `weight` sets aside for it.
fn seal(value: &impl Serialize, max: usize) -> Result<String> {
    let json = serde_json::to_string(value).map_err(|e| DomainError::internal(e.to_string()))?;
    if json.len() > max {
        return Err(DomainError::new(
            ErrorCode::LimitExceeded,
            format!("this contribution exceeds {max} bytes; shorten it"),
        ));
    }
    Ok(json)
}

fn in_order(ids: &[Id], has: impl Fn(&str) -> bool) -> Vec<Id> {
    ids.iter().filter(|id| has(id)).cloned().collect()
}
