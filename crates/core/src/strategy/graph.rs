//! What waits for what. Pure functions over the board and task statuses, shared
//! by the rules, the CLI and the desktop.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::state::Store;

/// The current status of a task, or `None` if it is unknown.
pub type Status<'a> = &'a dyn Fn(&str) -> Option<TaskStatus>;

/// One reason that something cannot start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gate {
    /// A required dependency is not completed.
    WaitsFor(Node),
    /// The objective around it is still a proposal.
    NotStarted(Id),
    /// The objective around it was abandoned.
    Abandoned(Id),
    Blocked {
        objective_id: Id,
        blocker_id: Id,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub criteria_met: usize,
    pub criteria: usize,
    /// Required tasks.
    pub tasks_done: usize,
    pub tasks: usize,
    pub gates: Vec<Gate>,
    /// Open tasks that can all be claimed now, in parallel.
    pub ready: Vec<Id>,
    /// Why it cannot be completed yet, for people. Empty: it can.
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingKind {
    /// A decision needs your answer.
    Vote,
    /// Everyone answered, and not alike.
    Disagreement,
    /// The chosen option has work a person can approve.
    FollowUp,
    /// An investigation needs your finding.
    Finding,
    /// Findings that you asked for are ready to compare.
    Comparison,
    /// A proposed objective needs a person to start or abandon it.
    Proposal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub kind: WaitingKind,
    pub id: Id,
    pub number: u32,
    pub title: String,
}

fn is_met(board: &Board, node: &Node, status: Status) -> bool {
    match node {
        Node::Task(id) => status(id) == Some(TaskStatus::Done),
        Node::Objective(id) => board
            .objectives
            .get(id)
            .is_some_and(|o| o.status == ObjectiveStatus::Completed),
    }
}

/// Everything that stops `node` from starting. Empty: it is unlocked.
pub fn gates(board: &Board, node: &Node, status: Status) -> Vec<Gate> {
    let mut out = Vec::new();
    let unmet = |depends_on: &[Dependency], out: &mut Vec<Gate>| {
        for d in depends_on {
            if !d.optional && !is_met(board, &d.on, status) {
                out.push(Gate::WaitsFor(d.on.clone()));
            }
        }
    };
    let (mut next, task) = match node {
        Node::Objective(id) => (Some(id), None),
        Node::Task(id) => match board.plans.get(id) {
            Some(plan) => {
                unmet(&plan.depends_on, &mut out);
                (plan.objective_id.as_ref(), Some(id))
            }
            None => return out,
        },
    };
    let mut seen = BTreeSet::new();
    while let Some(o) = next.and_then(|id| board.objectives.get(id)) {
        if !seen.insert(&o.id) {
            break;
        }
        // Whether the node itself was started is its status, not a gate.
        if *node != Node::Objective(o.id.clone()) {
            match o.status {
                ObjectiveStatus::Proposed => out.push(Gate::NotStarted(o.id.clone())),
                ObjectiveStatus::Abandoned => out.push(Gate::Abandoned(o.id.clone())),
                ObjectiveStatus::Active | ObjectiveStatus::Completed => {}
            }
        }
        unmet(&o.depends_on, &mut out);
        for b in &o.blockers {
            if b.cleared.is_none() && (b.task_id.is_none() || b.task_id.as_ref() == task) {
                out.push(Gate::Blocked {
                    objective_id: o.id.clone(),
                    blocker_id: b.id.clone(),
                });
            }
        }
        next = o.parent.as_ref();
    }
    out
}

pub fn progress(board: &Board, objective: &Objective, status: Status) -> Progress {
    let mut p = Progress {
        criteria: objective.criteria.len(),
        gates: gates(board, &Node::Objective(objective.id.clone()), status),
        ..Progress::default()
    };
    for c in &objective.criteria {
        let unfinished = c.evidence.iter().any(|e| match &e.source {
            Some(Source::Task(id)) => status(id) != Some(TaskStatus::Done),
            _ => false,
        });
        if c.met.is_none() {
            p.missing.push(format!("criterion {} needs evidence", c.id));
        } else if unfinished {
            p.missing
                .push(format!("criterion {} relies on an unfinished task", c.id));
        } else {
            p.criteria_met += 1;
        }
    }
    for plan in board.plans.values() {
        if plan.objective_id.as_ref() != Some(&objective.id) {
            continue;
        }
        let task = status(&plan.task_id);
        if !plan.optional {
            p.tasks += 1;
            p.tasks_done += usize::from(task == Some(TaskStatus::Done));
        }
        if objective.status == ObjectiveStatus::Active
            && task == Some(TaskStatus::Open)
            && gates(board, &Node::Task(plan.task_id.clone()), status).is_empty()
        {
            p.ready.push(plan.task_id.clone());
        }
    }
    if p.tasks_done < p.tasks {
        let left = p.tasks - p.tasks_done;
        p.missing.push(format!("required tasks not done: {left}"));
    }
    // A proposal is nobody's obligation yet, and an abandoned branch no longer is.
    for branch in board.objectives.values() {
        if branch.parent.as_ref() == Some(&objective.id)
            && !branch.optional
            && branch.status == ObjectiveStatus::Active
        {
            p.missing
                .push(format!("required branch O{} is active", branch.number));
        }
    }
    let open = |b: &&Blocker| b.cleared.is_none();
    let blockers = objective.blockers.iter().filter(open).count();
    if blockers > 0 {
        p.missing.push(format!("open blockers: {blockers}"));
    }
    let own = |g: &&Gate| matches!(g, Gate::Blocked { objective_id, .. } if *objective_id == objective.id);
    let around = p.gates.iter().filter(|g| !own(g)).count();
    if around > 0 {
        p.missing
            .push(format!("unmet dependencies or gates: {around}"));
    }
    p
}

/// What needs this person or agent now. Never reveals sealed content.
pub fn waiting(board: &Board, actor: &Actor) -> Vec<Waiting> {
    let mut out = Vec::new();
    let mut push = |kind, id: &Id, number, title: &String| {
        out.push(Waiting {
            kind,
            id: id.clone(),
            number,
            title: title.clone(),
        });
    };
    for d in board.decisions.values() {
        let party = actor.is_human() && d.parties.contains(&actor.member_id);
        if party && d.status == DecisionStatus::Open {
            if !d.responded.contains(&actor.member_id) {
                push(WaitingKind::Vote, &d.id, d.number, &d.title);
            } else if d.responded.len() == d.parties.len() {
                push(WaitingKind::Disagreement, &d.id, d.number, &d.title);
            }
        } else if actor.is_human()
            && (party || d.created_by.as_target().includes(actor))
            && d.status == DecisionStatus::Agreed
            && d.follow_ups.iter().any(|step| {
                step.approved.is_none() && (step.option.is_none() || step.option == d.outcome)
            })
        {
            // An admin can also approve, but don't summon uninvolved admins.
            push(WaitingKind::FollowUp, &d.id, d.number, &d.title);
        }
    }
    let me = actor.principal_id();
    for i in board.investigations.values() {
        let asked = i.participants.iter().any(|t| principal(t) == me);
        if i.status == InvestigationStatus::Open && asked && !i.submitted.iter().any(|s| s == me) {
            push(WaitingKind::Finding, &i.id, i.number, &i.title);
        }
        if i.status == InvestigationStatus::Comparing && i.created_by.principal_id() == me {
            push(WaitingKind::Comparison, &i.id, i.number, &i.title);
        }
    }
    for o in board.objectives.values() {
        // A branch is started by whoever answers for its parent.
        let owner = o.parent.as_ref().and_then(|id| board.objectives.get(id));
        if o.status == ObjectiveStatus::Proposed
            && actor.is_human()
            && is_steward(owner.unwrap_or(o), actor)
        {
            push(WaitingKind::Proposal, &o.id, o.number, &o.title);
        }
    }
    out
}

/// The creator's side, or a responsible participant. Admins are extra.
pub(super) fn is_steward(o: &Objective, actor: &Actor) -> bool {
    o.created_by.as_target().includes(actor) || o.responsible.iter().any(|t| t.includes(actor))
}

/// `Actor::principal_id` of the one who can answer for this target in person.
pub(super) fn principal(target: &Target) -> &str {
    target.identity_id.as_ref().unwrap_or(&target.member_id)
}

/// Whether anything would wait for itself. Every node has a start and an end:
/// it ends after it starts, starts after its dependencies end, a branch or task
/// starts after the objective around it starts, and an objective ends after
/// everything inside it. That also finds deadlocks across objectives, such as a
/// task that waits for the completion of its own objective.
pub(super) fn has_cycle(board: &Board) -> bool {
    type Point<'a> = (&'a Node, bool);
    let objectives = board.objectives.values().map(|o| {
        let node = Node::Objective(o.id.clone());
        (node, o.parent.clone(), &o.depends_on)
    });
    let plans = board.plans.values().map(|p| {
        let node = Node::Task(p.task_id.clone());
        (node, p.objective_id.clone(), &p.depends_on)
    });
    let nodes: Vec<(Node, Option<Node>, &Vec<Dependency>)> = objectives
        .chain(plans)
        .map(|(node, inside, on)| (node, inside.map(Node::Objective), on))
        .collect();
    const START: bool = false;
    const END: bool = true;
    let mut waits: Vec<(Point, Point)> = Vec::new();
    for (node, inside, depends_on) in &nodes {
        waits.push(((node, END), (node, START)));
        for d in *depends_on {
            waits.push(((node, START), (&d.on, END)));
        }
        if let Some(objective) = inside {
            waits.push(((node, START), (objective, START)));
            waits.push(((objective, END), (node, END)));
        }
    }
    // Repeatedly take what waits for nothing. Anything left over is in a cycle.
    let mut left: BTreeMap<Point, usize> = BTreeMap::new();
    let mut followers: BTreeMap<Point, Vec<Point>> = BTreeMap::new();
    for (from, to) in &waits {
        *left.entry(*from).or_default() += 1;
        left.entry(*to).or_default();
        followers.entry(*to).or_default().push(*from);
    }
    let free = left.iter().filter(|(_, n)| **n == 0);
    let mut ready: Vec<Point> = free.map(|(p, _)| *p).collect();
    let mut taken = 0;
    while let Some(point) = ready.pop() {
        taken += 1;
        for follower in followers.get(&point).into_iter().flatten() {
            if let Some(n) = left.get_mut(follower) {
                *n -= 1;
                if *n == 0 {
                    ready.push(*follower);
                }
            }
        }
    }
    taken != left.len()
}

/// Runs a view with task statuses from the store.
pub(super) fn with_status<T>(
    store: &impl Store,
    now: Millis,
    view: impl FnOnce(Status) -> T,
) -> Result<T> {
    let failed = RefCell::new(None);
    let result = view(&|id| match store.task(id) {
        Ok(task) => task.map(|t| t.status_at(now)),
        Err(e) => {
            failed.replace(Some(e));
            None
        }
    });
    match failed.into_inner() {
        Some(e) => Err(e),
        None => Ok(result),
    }
}

/// Enforces the plan. Call it before every base command: a gated task cannot be
/// claimed, submitted without a claim, or completed without any work. Work that
/// already started, and a creator's forced completion, are not interrupted.
pub fn guard(store: &impl Store, command: &Command, now: Millis) -> Result<()> {
    if let Command::ReopenTask { task_id } = command {
        let board = store.strategy()?;
        let required_by = board
            .plans
            .get(task_id)
            .filter(|plan| !plan.optional)
            .and_then(|plan| plan.objective_id.as_ref());
        for o in board
            .objectives
            .values()
            .filter(|o| o.status == ObjectiveStatus::Completed)
        {
            let mut evidence = o.criteria.iter().flat_map(|c| &c.evidence);
            if required_by == Some(&o.id)
                || evidence.any(|e| matches!(&e.source, Some(Source::Task(id)) if id == task_id))
                || o.depends_on
                    .iter()
                    .any(|d| !d.optional && matches!(&d.on, Node::Task(id) if id == task_id))
            {
                return Err(DomainError::new(
                    ErrorCode::Blocked,
                    format!("reopen O{} before reopening this task", o.number),
                ));
            }
        }
        return Ok(());
    }
    let (id, starts) = match command {
        Command::ClaimTask { task_id, .. } => (task_id, true),
        Command::SubmitWork { task_id, .. } => (task_id, false),
        Command::CompleteTask {
            task_id,
            force: false,
            ..
        } => (task_id, false),
        _ => return Ok(()),
    };
    let board = store.strategy()?;
    if !board.plans.contains_key(id) {
        return Ok(());
    }
    let Some(task) = store.task(id)? else {
        return Ok(());
    };
    let submitting = matches!(command, Command::SubmitWork { .. });
    let underway = task.active_claim(now).is_some() || (!submitting && task.latest_version > 0);
    if underway && !starts {
        return Ok(());
    }
    check_gates(store, &board, id, now)
}

/// Check one task against the plan already loaded for this transaction.
pub(crate) fn check_gates(store: &impl Store, board: &Board, id: &Id, now: Millis) -> Result<()> {
    let gates = with_status(store, now, |s| gates(board, &Node::Task(id.clone()), s))?;
    let Some(first) = gates.first() else {
        return Ok(());
    };
    let name = |id: &str| {
        let o = board.objectives.get(id);
        o.map_or("its objective".into(), |o| format!("O{}", o.number))
    };
    let why = match first {
        Gate::WaitsFor(Node::Objective(id)) => format!("waits for {}", name(id)),
        Gate::WaitsFor(Node::Task(id)) => match store.task(id)? {
            Some(t) => format!("waits for #{}", t.number),
            None => "waits for a missing task".into(),
        },
        Gate::NotStarted(id) => format!("belongs to {}, which has not been started", name(id)),
        Gate::Abandoned(id) => format!("belongs to {}, which was abandoned", name(id)),
        Gate::Blocked { objective_id, .. } => {
            format!("is held up by a blocker on {}", name(objective_id))
        }
    };
    let more = match gates.len() {
        1 => String::new(),
        n => format!(" (and {} more)", n - 1),
    };
    Err(DomainError::new(
        ErrorCode::Blocked,
        format!("task {why}{more}"),
    ))
}
