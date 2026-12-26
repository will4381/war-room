//! Routing and the life of a run. A [`Desk`] shows the state as it will be once
//! the event commits, and adds its own changes to that event.

use std::cell::{OnceCell, RefCell};

use super::*;

pub(super) struct Desk<'a, S> {
    store: &'a S,
    pub now: Millis,
    op_id: Id,
    /// Who caused the event.
    actor: Actor,
    pub board: Board,
    pub changes: Vec<Change>,
    plans: OnceCell<Result<crate::strategy::Board>>,
    identities: RefCell<BTreeMap<Id, Option<Identity>>>,
    members: RefCell<BTreeMap<Id, Option<Member>>>,
}

// Only cache the backing store during this decision. Pending changes (including
// revoked keys) always take precedence, and the next transaction starts fresh.
fn cached<T: Clone>(
    records: &RefCell<BTreeMap<Id, Option<T>>>,
    id: &str,
    read: impl FnOnce() -> Result<Option<T>>,
) -> Result<Option<T>> {
    if let Some(value) = records.borrow().get(id) {
        return Ok(value.clone());
    }
    let value = read()?;
    records.borrow_mut().insert(id.into(), value.clone());
    Ok(value)
}

/// Whether the request behind a run still stands.
enum Want {
    Yes { claimed: bool },
    Wait(Hold),
    No(&'static str),
}

pub(super) struct Hold {
    pub why: String,
    /// When that may change without an event.
    until: Option<Millis>,
}

fn hold(why: impl Into<String>) -> Hold {
    Hold {
        why: why.into(),
        until: None,
    }
}

fn is(actor: &Actor, operator: &str) -> bool {
    actor.principal_id() == operator
}

/// Drops the claim like `release_claim` does.
fn release(task: &mut Task) {
    task.claim = None;
    if task.status == TaskStatus::InProgress {
        task.status = TaskStatus::Open;
    }
}

impl<'a, S: Store> Desk<'a, S> {
    /// `changes` are those of the event so far, on top of `store`.
    pub fn new(
        store: &'a S,
        op: &Op,
        actor: Actor,
        mut board: Board,
        changes: Vec<Change>,
    ) -> Self {
        for change in &changes {
            if let Change::Ops(record) = change {
                board.put((**record).clone());
            }
        }
        Self {
            store,
            now: op.now,
            op_id: op.op_id.clone(),
            actor,
            board,
            changes,
            plans: OnceCell::new(),
            identities: RefCell::default(),
            members: RefCell::default(),
        }
    }

    /// For questions about the present.
    pub fn reading(store: &'a S, now: Millis) -> Result<Self> {
        let op = Op {
            op_id: SYSTEM.into(),
            identity_id: SYSTEM.into(),
            seq: 0,
            now,
        };
        let nobody = Actor {
            member_id: SYSTEM.into(),
            identity_id: SYSTEM.into(),
            kind: ActorKind::Agent,
        };
        Ok(Self::new(store, &op, nobody, store.ops()?, vec![]))
    }

    // ------------------------------------------------------------ records

    pub fn task(&self, id: &str) -> Result<Option<Task>> {
        let new = self.changes.iter().rev().find_map(|c| match c {
            Change::Task(t) if t.id == id => Some(t.clone()),
            _ => None,
        });
        new.map_or_else(|| self.store.task(id), |t| Ok(Some(t)))
    }
    fn review(&self, id: &str) -> Result<Option<Review>> {
        let new = self.changes.iter().rev().find_map(|c| match c {
            Change::Review(r) if r.id == id => Some(r.clone()),
            _ => None,
        });
        new.map_or_else(|| self.store.review(id), |r| Ok(Some(r)))
    }
    fn question(&self, id: &str) -> Result<Option<Question>> {
        let new = self.changes.iter().rev().find_map(|c| match c {
            Change::Question(q) if q.id == id => Some(q.clone()),
            _ => None,
        });
        new.map_or_else(|| self.store.question(id), |q| Ok(Some(q)))
    }
    fn identity(&self, id: &str) -> Result<Option<Identity>> {
        let new = self.changes.iter().rev().find_map(|c| match c {
            Change::Identity(i) if i.public.id == id => Some(i.clone()),
            _ => None,
        });
        new.map_or_else(
            || cached(&self.identities, id, || self.store.identity(id)),
            |i| Ok(Some(i)),
        )
    }
    fn member(&self, id: &str) -> Result<Option<Member>> {
        let new = self.changes.iter().rev().find_map(|c| match c {
            Change::Member(m) if m.id == id => Some(m.clone()),
            _ => None,
        });
        new.map_or_else(
            || cached(&self.members, id, || self.store.member(id)),
            |m| Ok(Some(m)),
        )
    }
    fn reviews(&self, task_id: &str) -> Result<Vec<Review>> {
        let mut all: BTreeMap<Id, Review> = BTreeMap::new();
        for review in self.store.reviews_for_task(task_id)? {
            all.insert(review.id.clone(), review);
        }
        for change in &self.changes {
            if let Change::Review(review) = change
                && review.task_id == task_id
            {
                all.insert(review.id.clone(), review.clone());
            }
        }
        Ok(all.into_values().collect())
    }

    pub fn save(&mut self, record: Record) {
        self.board.put(record.clone());
        let key = record.key();
        self.changes
            .retain(|c| !matches!(c, Change::Ops(old) if old.key() == key));
        self.changes.push(Change::Ops(Box::new(record)));
    }
    fn save_run(&mut self, mut run: Run) {
        if self.board.runs.get(&run.id) != Some(&run) {
            run.updated_at = self.now;
            self.save(Record::Run(run));
        }
    }

    // ------------------------------------------------------------ routing

    pub fn rule(&self, run: &Run) -> Option<&Rule> {
        let policy = self.board.policies.get(&run.accountable)?;
        policy.rule(
            run.project_id.as_ref(),
            run.work_type.as_deref(),
            run.trigger.category(),
        )
    }

    /// Whether this agent may ever take the run. Being busy, paused or offline is
    /// temporary and does not matter here.
    fn permitted(&self, run: &Run, operator: &str) -> Result<bool> {
        let Some(op) = self.board.operators.get(operator) else {
            return Ok(false);
        };
        let s = &op.settings;
        let repo = self.rule(run).and_then(|r| r.repo.as_ref());
        let project = || {
            run.project_id
                .as_ref()
                .is_some_and(|p| s.projects.contains(p))
        };
        // An agent that asked something may always hear the answer.
        let opted_in =
            run.trigger == Trigger::Answered || s.categories.contains(&run.trigger.category());
        if !s.enabled
            || op.member_id != run.accountable
            || !opted_in
            || !(s.projects.is_empty() || project())
            || repo.is_some_and(|r| !s.repos.contains(r))
        {
            return Ok(false);
        }
        let key = self.identity(operator)?.filter(|i| {
            i.is_active(self.now)
                && i.kind == ActorKind::Agent
                && i.member_id == run.accountable
                && i.capabilities.contains(&run.trigger.requires())
        });
        if key.is_none()
            || self
                .member(&run.accountable)?
                .is_none_or(|m| m.revoked_at.is_some())
        {
            return Ok(false);
        }
        if run.trigger != Trigger::ReviewRequested {
            return Ok(true);
        }
        // Nobody reviews their own work, or the same revision twice.
        let Some(review) = self.review(&run.subject_id)? else {
            return Ok(false);
        };
        let engaged = |other: &Review| {
            let holder = other.active_claim(self.now).map(|c| &c.holder);
            let reviewer = other.outcome.as_ref().map(|o| &o.reviewer).or(holder);
            other.id != review.id
                && other.submission_id == review.submission_id
                && reviewer.is_some_and(|a| is(a, operator))
        };
        Ok(!is(&review.author, operator) && !self.reviews(&run.task_id)?.iter().any(engaged))
    }

    /// Whether it could begin about now.
    fn available(&self, run: &Run, operator: &str) -> bool {
        let Some(op) = self.board.operators.get(operator) else {
            return false;
        };
        op.paused.is_none()
            && (self.has_host(run, operator) || op.settings.webhook.is_some())
            && self.busy(run, operator) < op.settings.max_concurrent as usize
    }
    // Routing, diagnostics and delivery must agree on whether a local listener
    // can actually reserve this kind of work right now.
    fn has_host(&self, run: &Run, operator: &str) -> bool {
        let repo = self.rule(run).and_then(|r| r.repo.as_deref());
        self.board.hosts_of(operator).any(|h| {
            !h.on_demand
                && h.takes(run.trigger.category(), repo, self.now)
                && self.board.host_has_room(h)
        })
    }

    fn busy(&self, run: &Run, operator: &str) -> usize {
        self.board
            .active(operator)
            .filter(|r| r.id != run.id)
            .count()
    }
    fn load(&self, run: &Run, operator: &str) -> usize {
        let runs = self.board.runs.values();
        runs.filter(|r| r.id != run.id && r.status.is_live() && r.operator == operator)
            .count()
    }

    /// The agent for this run. `None`: it stays with the person.
    pub fn choose(&self, run: &Run) -> Result<Option<Id>> {
        let rule = self.rule(run);
        let route = rule.map_or(&Route::Manual, |r| &r.route);
        if *route == Route::HumanOnly {
            return Ok(None);
        }
        if let Some(id) = &run.target.identity_id {
            return Ok(self.permitted(run, id)?.then(|| id.clone()));
        }
        // What asks for a person's judgment is never delegated by a general rule:
        // questions not at all, reviews only by a rule about reviews.
        let delegated = match run.trigger {
            Trigger::ReviewRequested => rule.is_some_and(|r| r.category == Some(Category::Review)),
            trigger => trigger == Trigger::Assigned,
        };
        if !delegated {
            return Ok(None);
        }
        let mut able = vec![];
        for id in route.operators() {
            if self.permitted(run, id)? {
                able.push(id);
            }
        }
        // Do not move a run back and forth between agents that can take it.
        if able.contains(&&run.operator) && self.available(run, &run.operator) {
            return Ok(Some(run.operator.clone()));
        }
        let busy = |id: &&&Id| !self.available(run, id);
        let best = match route {
            // Stable, so the order of the route decides.
            Route::Pool { .. } => able
                .iter()
                .min_by_key(|id| (busy(id), self.load(run, id), **id)),
            _ => able.iter().min_by_key(busy),
        };
        Ok(best.map(|id| (*id).clone()))
    }

    /// The best of these for a task that nobody has yet.
    pub fn pick(&self, task: &Task, operators: &[Id]) -> Result<Option<Target>> {
        let mut best = None;
        for id in operators {
            let Some(owner) = self.board.operators.get(id).map(|o| o.member_id.clone()) else {
                continue;
            };
            let target = Target {
                member_id: owner,
                identity_id: Some(id.clone()),
            };
            let run = self.draft(Trigger::Assigned, task, &task.id, target.clone());
            if self.choose(&run)?.is_some() {
                let rank = (!self.available(&run, id), self.load(&run, id), id.clone());
                if best.as_ref().is_none_or(|(other, _)| rank < *other) {
                    best = Some((rank, target));
                }
            }
        }
        Ok(best.map(|(_, target)| target))
    }

    // ------------------------------------------------------------ validity

    /// A claim left by an earlier run of the same agent, which this one continues.
    /// Any other claim belongs to somebody who is working, perhaps this very agent
    /// in a session that its owner opened.
    pub fn resumes(&self, operator: &str, claim: &Claim) -> bool {
        is(&claim.holder, operator)
            && self.board.runs.values().any(|r| {
                !r.status.is_live()
                    && r.operator == operator
                    && r.claim_id.as_ref() == Some(&claim.id)
            })
    }

    fn want(&self, run: &Run) -> Result<Want> {
        let Some(task) = self.task(&run.task_id)? else {
            return Ok(Want::No("the task is gone"));
        };
        if task.status.is_closed() {
            return Ok(Want::No("the task is closed"));
        }
        let me = run.operator.as_str();
        let taken = |claim: Option<&Claim>| {
            let other = claim.filter(|c| !self.resumes(me, c));
            other.map(|c| Hold {
                why: "somebody is working on it".into(),
                until: Some(c.expires_at),
            })
        };
        let claim = task.active_claim(self.now);
        let ready = Want::Yes {
            claimed: claim.is_some(),
        };
        let mine = |a: &Actor| is(a, me);
        // `None`: unassigned, or an unknown key. Neither names somebody else.
        let elsewhere = match (&task.assignee, self.identity(me)?) {
            (Some(target), Some(key)) => !target.includes(&key.actor()),
            _ => false,
        };
        let held = match run.trigger {
            Trigger::Assigned => {
                if task.assignee.as_ref() != Some(&run.target) {
                    return Ok(Want::No("the task was reassigned"));
                }
                if task.status_at(self.now) == TaskStatus::InReview {
                    return Ok(Want::No("the work was already submitted"));
                }
                taken(claim)
            }
            Trigger::ChangesRequested => {
                let current = self.review(&run.subject_id)?.is_some_and(|r| {
                    r.submission_version == task.latest_version
                        && r.outcome
                            .is_some_and(|o| o.verdict == Verdict::ChangesRequested)
                });
                if !current {
                    return Ok(Want::No("there is a newer revision"));
                }
                if elsewhere {
                    return Ok(Want::No("the task was reassigned"));
                }
                taken(claim)
            }
            Trigger::Unblocked => {
                // A withdrawal resumes work already entrusted to the asker. It
                // neither grants a fresh assignment nor invents an answer.
                if elsewhere
                    || task.is_blocked()
                    || !task.worker.as_ref().is_some_and(mine)
                    || task.submitted_at.is_some_and(|at| at >= run.created_at)
                {
                    return Ok(Want::No(
                        "the original task is no longer waiting on this question",
                    ));
                }
                taken(claim)
            }
            Trigger::Answered => {
                let answer = self.question(&run.subject_id)?.and_then(|q| q.answer);
                let Some(answer) = answer else {
                    return Ok(Want::No("the question is gone"));
                };
                if task.worker.as_ref().is_some_and(mine) {
                    if task.submitted_at.is_some_and(|at| at >= answer.at) {
                        return Ok(Want::No("the work was already submitted"));
                    }
                    if elsewhere {
                        return Ok(Want::No("the task was reassigned"));
                    }
                }
                // A reviewer may ask too, while somebody else has the task.
                taken(claim.filter(|c| mine(&c.holder)))
            }
            Trigger::ReviewRequested => {
                let review = self.review(&run.subject_id)?;
                let Some(review) = review.filter(|r| r.status == ReviewStatus::Pending) else {
                    return Ok(Want::No("the review is finished"));
                };
                if review.submission_version != task.latest_version {
                    return Ok(Want::No("there is a newer revision"));
                }
                // Blocking questions hold up the work, not its review.
                return Ok(taken(review.active_claim(self.now)).map_or(ready, Want::Wait));
            }
            Trigger::QuestionAsked => {
                let open = self
                    .question(&run.subject_id)?
                    .is_some_and(|q| q.status == QuestionStatus::Open);
                return Ok(match open {
                    true => ready,
                    false => Want::No("the question is resolved"),
                });
            }
        };
        Ok(if task.is_blocked() {
            Want::Wait(hold("a blocking question is open"))
        } else {
            held.map_or(ready, Want::Wait)
        })
    }

    /// What keeps a queued run from being reserved now, apart from its hosts and
    /// its retry time.
    pub fn held(&self, run: &Run, operator: &str) -> Result<Option<Hold>> {
        let Some(op) = self.board.operators.get(operator) else {
            return Ok(Some(hold("the agent is not opted in")));
        };
        if self.board.control.paused.is_some() {
            return Ok(Some(hold("all agents in this workspace are paused")));
        }
        if op.paused.is_some() {
            return Ok(Some(hold("the agent is paused")));
        }
        let mut run = run.clone();
        run.operator = operator.to_owned();
        match self.want(&run)? {
            // Work that continues under its claim is not interrupted by new gates.
            Want::Yes { claimed: true } => {}
            Want::Yes { claimed: false } => {
                if let Some(gate) = self.gate(&run)? {
                    return Ok(Some(gate));
                }
            }
            Want::Wait(hold) => return Ok(Some(hold)),
            Want::No(why) => return Ok(Some(hold(why))),
        }
        if self
            .board
            .active(operator)
            .any(|r| r.id != run.id && r.task_id == run.task_id)
        {
            return Ok(Some(hold("the agent is already at work on this task")));
        }
        // Until an earlier agent confirms the stop, or its lease ends, both could be
        // changing the same things.
        let work = |r: &Run| r.trigger.category() == Category::Work;
        let stopping = self.board.runs.values().any(|r| {
            r.status == RunStatus::Stopping && r.task_id == run.task_id && work(r) && work(&run)
        });
        if stopping {
            return Ok(Some(hold(
                "the previous agent has not confirmed that it stopped",
            )));
        }
        if self.busy(&run, operator) >= op.settings.max_concurrent as usize {
            return Ok(Some(hold("the agent has no free slot")));
        }
        let owner = &run.accountable;
        let budget = self.board.budget(owner);
        if op.settings.max_run_ms > budget.daily_ms {
            return Ok(Some(hold(
                "the run limit exceeds the owner's entire daily time budget",
            )));
        }
        let usage = self.board.usage_today(owner, self.now);
        let active: Vec<&Run> = self
            .board
            .runs
            .values()
            .filter(|r| r.status.is_active() && r.accountable == *owner && r.id != run.id)
            .collect();
        if active.len() >= budget.max_concurrent as usize {
            return Ok(Some(hold("the owner's agents have no free slot")));
        }
        // What is under way may still use all the time it was given.
        let promised: Millis = active
            .iter()
            .filter_map(|r| r.reservation.as_ref())
            .map(|r| r.max_run_ms)
            .sum();
        if usage.runs >= budget.daily_runs
            || usage.ms + promised + op.settings.max_run_ms > budget.daily_ms
        {
            return Ok(Some(Hold {
                why: "the owner's daily budget is used up".into(),
                until: Some((usage.day + 1) * DAY_MS),
            }));
        }
        Ok(None)
    }

    /// The plan of the task may not let anybody claim it yet.
    fn gate(&self, run: &Run) -> Result<Option<Hold>> {
        if run.trigger.category() != Category::Work {
            return Ok(None);
        }
        // One plan read per transaction, even when an alarm checks many runs.
        let board = self
            .plans
            .get_or_init(|| self.store.strategy())
            .as_ref()
            .map_err(Clone::clone)?;
        if !board.plans.contains_key(&run.task_id) {
            return Ok(None);
        }
        match crate::strategy::check_gates(self.store, board, &run.task_id, self.now) {
            Err(e) if e.code == ErrorCode::Blocked => Ok(Some(hold(e.message))),
            other => other.map(|()| None),
        }
    }

    /// Why a run that a host already has must not go on.
    pub fn interrupted(&self, run: &Run) -> Result<Option<(StopReason, &'static str)>> {
        use StopReason as R;
        if self.board.control.paused.is_some() {
            return Ok(Some((R::WorkspacePaused, "all agents were paused")));
        }
        if self.board.paused(&run.operator) {
            return Ok(Some((R::OperatorPaused, "the agent was paused")));
        }
        let me = run.operator.as_str();
        let human_only = self.rule(run).is_some_and(|r| r.route == Route::HumanOnly);
        if human_only || !self.permitted(run, me)? {
            return Ok(Some((R::Ineligible, "the agent may no longer do this")));
        }
        let gone = |why| Ok(Some((R::Superseded, why)));
        let Some(task) = self.task(&run.task_id)? else {
            return gone("the task is gone");
        };
        if task.status.is_closed() && !task.closed_by.as_ref().is_some_and(|a| is(a, me)) {
            return gone("the task was closed");
        }
        // Submitting consumes the claim, and the agent may release it. Only when
        // others take it away does the work have to stop.
        if let Some(claim) = &run.claim_id
            && !is(&self.actor, me)
        {
            let has = |c: &Option<Claim>| c.as_ref().is_some_and(|c| c.id == *claim);
            let before = self.store.task(&run.task_id)?;
            let mut lost = before.is_some_and(|t| has(&t.claim)) && !has(&task.claim);
            for review in self.store.reviews_for_task(&run.task_id)? {
                lost |=
                    has(&review.claim) && !self.review(&review.id)?.is_some_and(|r| has(&r.claim));
            }
            if lost {
                return gone("the claim was released");
            }
        }
        match run.trigger {
            Trigger::Assigned | Trigger::ChangesRequested | Trigger::Unblocked => {
                let key = self.identity(me)?;
                let elsewhere = task
                    .assignee
                    .is_some_and(|t| key.is_none_or(|k| !t.includes(&k.actor())));
                if elsewhere {
                    return gone("the task was reassigned");
                }
            }
            Trigger::Answered => {}
            Trigger::ReviewRequested => {
                let current = self.review(&run.subject_id)?.is_some_and(|r| {
                    r.status != ReviewStatus::Withdrawn
                        && (r.outcome.is_some() || r.submission_version == task.latest_version)
                });
                if !current {
                    return gone("the review is no longer wanted");
                }
            }
            Trigger::QuestionAsked => {
                let wanted = self.question(&run.subject_id)?.is_some_and(|q| {
                    q.status == QuestionStatus::Open || q.answer.is_some_and(|a| is(&a.by, me))
                });
                if !wanted {
                    return gone("the question is resolved");
                }
            }
        }
        Ok(None)
    }

    // ------------------------------------------------------------ transitions

    /// Ends what a host was doing, or what nobody began. `counted`: this attempt
    /// counts towards `MAX_ATTEMPTS`.
    pub fn settle(&mut self, mut run: Run, mut status: RunStatus, counted: bool) -> Result<()> {
        if run.status.is_active()
            && let Some(r) = &run.reservation
            && let Some(started) = r.started_at
        {
            let mut usage = self.board.usage_today(&run.accountable, self.now);
            usage.ms += (self.now.min(r.expires_at) - started).max(0);
            self.save(Record::Usage(usage));
        }
        // An agent that asked and left keeps its claim until the answer arrives.
        let blocked = self.task(&run.task_id)?.is_some_and(|t| t.is_blocked());
        if !(status == RunStatus::Succeeded && blocked) {
            self.drop_claim(&run)?;
        }
        if status == RunStatus::Queued {
            if counted && run.attempts >= MAX_ATTEMPTS {
                status = RunStatus::Failed;
            } else {
                if counted {
                    let doublings = run.attempts.saturating_sub(1).min(6);
                    run.not_before = self.now + (30_000 << doublings);
                } else {
                    run.attempts = run.attempts.saturating_sub(1);
                    run.not_before = self.now;
                }
                (run.reservation, run.claim_id, run.stop, run.wake) = (None, None, None, None);
            }
        }
        run.status = status;
        run.finished_at = (!status.is_live()).then_some(self.now);
        let id = run.id.clone();
        self.save_run(run);
        self.review_run(&id)
    }

    fn drop_claim(&mut self, run: &Run) -> Result<()> {
        let Some(id) = &run.claim_id else {
            return Ok(());
        };
        let has = |c: &Option<Claim>| c.as_ref().is_some_and(|c| c.id == *id);
        if let Some(mut task) = self.task(&run.task_id)?
            && has(&task.claim)
        {
            release(&mut task);
            task.updated_at = self.now;
            self.changes
                .retain(|c| !matches!(c, Change::Task(t) if t.id == task.id));
            self.changes.push(Change::Task(task));
            return Ok(());
        }
        for mut review in self.reviews(&run.task_id)? {
            if has(&review.claim) {
                review.claim = None;
                self.changes
                    .retain(|c| !matches!(c, Change::Review(r) if r.id == review.id));
                self.changes.push(Change::Review(review));
            }
        }
        Ok(())
    }

    /// Cancels at once what no process can be executing. Otherwise records the
    /// request, and the host confirms.
    pub fn stop(&mut self, mut run: Run, reason: StopReason, detail: &str) -> Result<()> {
        let mut stop = Stop {
            reason,
            detail: detail.to_owned(),
            requested_by: self.actor.principal_id().to_owned(),
            requested_at: self.now,
            confirmed_at: None,
        };
        match run.status {
            RunStatus::Running => {
                run.status = RunStatus::Stopping;
                run.stop = Some(stop);
                self.save_run(run);
                Ok(())
            }
            // A pause that turns into something final.
            RunStatus::Stopping => {
                if !stop.resumes() && run.stop.as_ref().is_some_and(Stop::resumes) {
                    run.stop = Some(stop);
                    self.save_run(run);
                }
                Ok(())
            }
            RunStatus::Reserved if stop.resumes() => self.settle(run, RunStatus::Queued, false),
            RunStatus::Lost if reason == StopReason::Requested => {
                // Withdraw authorization without claiming to have observed a stop.
                run.stop = Some(stop);
                self.settle(run, RunStatus::Cancelled, true)
            }
            RunStatus::Reserved | RunStatus::Queued | RunStatus::Held => {
                stop.confirmed_at = Some(self.now);
                run.stop = Some(stop);
                self.settle(run, RunStatus::Cancelled, false)
            }
            _ => Err(DomainError::conflict("the run is already over")),
        }
    }

    /// Checks one run against the state after the event.
    fn review_run(&mut self, id: &str) -> Result<()> {
        let Some(mut run) = self.board.runs.get(id).cloned() else {
            return Ok(());
        };
        if !run.status.is_live() {
            return Ok(());
        }
        let task = self.task(&run.task_id)?;
        // Also while it runs: the new type may be one that no agent should touch.
        if let Some(task) = &task {
            run.work_type.clone_from(&task.work_type);
        }
        if run.status.is_active() {
            return match self.interrupted(&run)? {
                Some((reason, why)) => self.stop(run, reason, why),
                None => {
                    self.save_run(run);
                    Ok(())
                }
            };
        }
        if let Some(task) = task {
            run.priority = task.priority;
            run.project_id = task.project_id;
        }
        if let Want::No(why) = self.want(&run)? {
            return self.stop(run, StopReason::Superseded, why);
        }
        let Some(operator) = self.choose(&run)? else {
            let why = "none of the owner's agents may take this";
            return self.stop(run, StopReason::Ineligible, why);
        };
        if run.operator != operator {
            run.operator = operator;
            run.wake = None;
        }
        // After a pause, or with another endpoint, it is woken afresh. A host that
        // comes and goes changes nothing here, so it cannot cause endless requests.
        let alias = self.board.operators.get(&run.operator);
        let alias = alias.and_then(|o| o.settings.webhook.as_ref());
        if self.board.paused(&run.operator)
            || run.wake.as_ref().is_some_and(|w| Some(&w.alias) != alias)
        {
            run.wake = None;
        }
        self.save_run(run);
        Ok(())
    }

    // ------------------------------------------------------------ waking

    /// When the agent has to be woken for this run, if ever. Not in the future: now.
    fn wake_at(&self, run: &Run) -> Result<Option<Millis>> {
        let Some(op) = self.board.operators.get(&run.operator) else {
            return Ok(None);
        };
        if op.settings.webhook.is_none() || run.status != RunStatus::Queued {
            return Ok(None);
        }
        if let Some(hold) = self.held(run, &run.operator)? {
            return Ok(hold.until.filter(|at| *at > self.now));
        }
        // Only a host with a free slot for this request will ask by itself.
        if self.has_host(run, &run.operator) || self.choose(run)?.as_ref() != Some(&run.operator) {
            return Ok(None);
        }
        let due = match &run.wake {
            Some(w) if w.attempt >= WAKE_ATTEMPTS => return Ok(None),
            Some(w) => w.next_at.max(run.not_before),
            None => run.not_before,
        };
        // One wake-up per free slot. The woken agent takes the most urgent run.
        let coming = self.coming(run);
        let busy = self.busy(run, &run.operator) + coming.len();
        Ok(Some(match coming.iter().min() {
            Some(next) if busy >= op.settings.max_concurrent as usize => due.max(*next),
            _ => due,
        }))
    }

    /// Other wake-ups of the same agent that it may still answer.
    fn coming(&self, run: &Run) -> Vec<Millis> {
        let others = self.board.runs.values().filter(|r| {
            r.id != run.id && r.status == RunStatus::Queued && r.operator == run.operator
        });
        others
            .filter_map(|r| r.wake.as_ref())
            .filter(|w| w.state != WakeState::Failed && w.next_at > self.now)
            .map(|w| w.next_at)
            .collect()
    }

    pub fn due_wakes(&self) -> Result<Vec<WakeJob>> {
        let mut jobs: Vec<WakeJob> = vec![];
        for run in self.board.queue() {
            if self.wake_at(run)?.is_none_or(|at| at > self.now) {
                continue;
            }
            let settings = &self.board.operators[&run.operator].settings;
            let same = jobs.iter().filter(|j| j.operator == run.operator).count();
            let busy = self.busy(run, &run.operator) + self.coming(run).len() + same;
            let Some(alias) = &settings.webhook else {
                continue;
            };
            if busy >= settings.max_concurrent as usize {
                continue;
            }
            // Until the endpoint accepted it, it is the same request.
            let again = run.wake.as_ref().filter(|w| w.state != WakeState::Accepted);
            let new = || format!("{}-w{}", run.id, run.wakes + 1);
            jobs.push(WakeJob {
                run_id: run.id.clone(),
                operator: run.operator.clone(),
                alias: alias.clone(),
                attempt: run.wake.as_ref().map_or(1, |w| w.attempt + 1),
                delivery_id: again.map_or_else(new, |w| w.delivery_id.clone()),
            });
        }
        Ok(jobs)
    }

    pub fn wake_started(&mut self, job: &WakeJob) -> Result<Id> {
        let due = self.due_wakes()?;
        // Another one for this agent may have been started since the list was made.
        if !due.contains(job) {
            return Err(DomainError::conflict("the wake-up is no longer due"));
        }
        let mut run = self.board.runs[&job.run_id].clone();
        if run.wake.as_ref().map(|w| &w.delivery_id) != Some(&job.delivery_id) {
            run.wakes += 1;
        }
        run.wake = Some(Wake {
            delivery_id: job.delivery_id.clone(),
            alias: job.alias.clone(),
            attempt: job.attempt,
            state: WakeState::Sending,
            at: self.now,
            next_at: self.now + WAKE_SENDING_MS,
        });
        self.save_run(run);
        Ok(job.run_id.clone())
    }

    pub fn wake_finished(&mut self, job: &WakeJob, delivered: bool) -> Result<Id> {
        let run = self.board.runs.get(&job.run_id).cloned();
        let mut run = run.ok_or_else(|| DomainError::not_found("run"))?;
        let queued = run.status == RunStatus::Queued;
        let wake = run.wake.as_mut().filter(|w| {
            queued
                && w.state == WakeState::Sending
                && (w.attempt, &w.delivery_id) == (job.attempt, &job.delivery_id)
        });
        let wake = wake.ok_or_else(|| DomainError::conflict("the run went on without it"))?;
        let wait = (WAKE_WAIT_MS << (job.attempt - 1).min(6)).min(WAKE_WAIT_MAX_MS);
        (wake.state, wake.next_at) = if delivered {
            (WakeState::Accepted, self.now + wait.max(WAKE_GRACE_MS))
        } else {
            let jitter = wait / 4 * jitter(&job.run_id, job.attempt) / 100;
            (WakeState::Failed, self.now + wait + jitter)
        };
        self.save_run(run);
        Ok(job.run_id.clone())
    }

    // ------------------------------------------------------------ events

    /// `everything`: agents, people or settings changed, so check every run.
    /// Otherwise only those about a task in this event.
    pub fn follow(&mut self, everything: bool) -> Result<()> {
        let requests = self.requests()?;
        let mut tasks = BTreeSet::new();
        for change in &self.changes {
            match change {
                Change::Task(t) => tasks.insert(t.id.clone()),
                Change::Review(r) => tasks.insert(r.task_id.clone()),
                Change::Question(q) => tasks.insert(q.task_id.clone()),
                _ => false,
            };
        }
        // Most urgent first, so that these get the free agents.
        let queued = self.board.queue().into_iter().map(|r| r.id.clone());
        let active = self.board.runs.values().filter(|r| r.status.is_active());
        let ids: Vec<Id> = active.map(|r| r.id.clone()).chain(queued).collect();
        for id in ids {
            let about = |r: &Run| everything || tasks.contains(&r.task_id);
            if self.board.runs.get(&id).is_some_and(about) {
                self.review_run(&id)?;
            }
        }
        for (trigger, task, subject, target) in requests {
            self.enqueue(trigger, &task, &subject, target)?;
        }
        Ok(())
    }

    /// What this event asks somebody to do, from the records themselves. Comments
    /// never ask for anything.
    fn requests(&self) -> Result<Vec<(Trigger, Task, Id, Target)>> {
        let mut found = vec![];
        for change in &self.changes {
            match change {
                Change::Task(task) => {
                    let before = self.store.task(&task.id)?;
                    let new = before.is_none_or(|b| {
                        (&b.assignee, b.assigned_at, &b.work_type)
                            != (&task.assignee, task.assigned_at, &task.work_type)
                            || b.status.is_closed()
                    });
                    if let Some(target) = &task.assignee
                        && new
                        && task.status_at(self.now) == TaskStatus::Open
                    {
                        let subject = task.id.clone();
                        found.push((Trigger::Assigned, task.clone(), subject, target.clone()));
                    }
                }
                Change::Review(review) => {
                    let before = self.store.review(&review.id)?;
                    let Some(task) = self.task(&review.task_id)? else {
                        continue;
                    };
                    let subject = review.id.clone();
                    let done = before.as_ref().is_some_and(|b| b.outcome.is_some());
                    match (&review.outcome, &review.reviewer) {
                        (None, Some(target))
                            if before.is_none() && review.status == ReviewStatus::Pending =>
                        {
                            found.push((Trigger::ReviewRequested, task, subject, target.clone()));
                        }
                        (Some(outcome), _)
                            if !done
                                && outcome.verdict == Verdict::ChangesRequested
                                && !review.author.is_human() =>
                        {
                            let author = review.author.as_target();
                            found.push((Trigger::ChangesRequested, task, subject, author));
                        }
                        _ => {}
                    }
                }
                Change::Question(question) => {
                    let before = self.store.question(&question.id)?.map(|q| q.status);
                    let Some(task) = self.task(&question.task_id)? else {
                        continue;
                    };
                    let subject = question.id.clone();
                    match (question.status, &question.target) {
                        (QuestionStatus::Open, Some(target)) if before.is_none() => {
                            found.push((Trigger::QuestionAsked, task, subject, target.clone()));
                        }
                        (QuestionStatus::Answered, _)
                            if before == Some(QuestionStatus::Open)
                                && !question.asker.is_human() =>
                        {
                            let asker = question.asker.as_target();
                            found.push((Trigger::Answered, task, subject, asker));
                        }
                        (QuestionStatus::Withdrawn, _)
                            if before == Some(QuestionStatus::Open)
                                && question.blocking
                                && !task.is_blocked()
                                && !question.asker.is_human()
                                && self.actor.is_human()
                                && task.active_claim(self.now).is_some_and(|c| {
                                    self.resumes(question.asker.principal_id(), c)
                                }) =>
                        {
                            let asker = question.asker.as_target();
                            found.push((Trigger::Unblocked, task, subject, asker));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Ok(found)
    }

    fn draft(&self, trigger: Trigger, task: &Task, subject: &str, target: Target) -> Run {
        // An op has at most a few requests, so the number stays short.
        let mine = format!("{}-r", self.op_id);
        let n = self
            .board
            .runs
            .keys()
            .filter(|id| id.starts_with(&mine))
            .count();
        let id = format!("{mine}{n}");
        Run {
            root: id.clone(),
            id,
            accountable: target.member_id.clone(),
            operator: target.identity_id.clone().unwrap_or_default(),
            target,
            trigger,
            task_id: task.id.clone(),
            task_number: task.number,
            subject_id: subject.to_owned(),
            project_id: task.project_id.clone(),
            work_type: task.work_type.clone(),
            priority: task.priority,
            requested_by: self.actor.clone(),
            parent: None,
            depth: 0,
            status: RunStatus::Queued,
            attempts: 0,
            not_before: self.now,
            reservation: None,
            claim_id: None,
            stop: None,
            wake: None,
            wakes: 0,
            outcome: None,
            exit_code: None,
            note: String::new(),
            created_at: self.now,
            updated_at: self.now,
            finished_at: None,
        }
    }

    fn enqueue(
        &mut self,
        trigger: Trigger,
        task: &Task,
        subject: &str,
        target: Target,
    ) -> Result<()> {
        // It knows what it asked of itself.
        if target.identity_id.as_deref() == Some(self.actor.principal_id()) {
            return Ok(());
        }
        // One run reads the whole task, so a second request for the same agent adds
        // nothing unless the first run may already have passed it by.
        let waiting = |r: &Run| matches!(r.status, RunStatus::Queued | RunStatus::Reserved);
        let covered = self.board.runs.values().any(|r| {
            let same = r.target == target || Some(&r.operator) == target.identity_id.as_ref();
            let running = r.status == RunStatus::Running;
            r.task_id == task.id
                && same
                && match trigger {
                    Trigger::Assigned => {
                        r.trigger.category() == Category::Work && (waiting(r) || running)
                    }
                    Trigger::ChangesRequested | Trigger::Answered | Trigger::Unblocked => {
                        r.trigger.category() == Category::Work && waiting(r)
                    }
                    _ => r.subject_id == subject && (waiting(r) || running),
                }
        });
        if covered {
            return Ok(());
        }
        let mut run = self.draft(trigger, task, subject, target);
        let Some(operator) = self.choose(&run)? else {
            return Ok(());
        };
        run.operator = operator;
        if let Want::No(_) = self.want(&run)? {
            return Ok(());
        }
        if let Some(cause) = self.cause(&task.id) {
            run.parent = Some(cause.id.clone());
            run.root = cause.root.clone();
            run.depth = cause.depth + 1;
        }
        let runs = || self.board.runs.values();
        let live = |r: &&Run| r.status.is_live();
        let limit = if run.depth > MAX_DEPTH
            || runs().filter(|r| r.root == run.root).count() >= MAX_CHAIN
        {
            Some("agents kept waking each other")
        } else if runs().filter(live).count() >= LIVE_RUNS
            || runs()
                .filter(live)
                .filter(|r| r.accountable == run.accountable)
                .count()
                >= LIVE_RUNS_PER_OWNER
        {
            Some("the queue is full")
        } else {
            None
        };
        if let Some(why) = limit {
            run.status = RunStatus::Held;
            run.note = why.into();
            run.finished_at = Some(self.now);
        }
        self.save(Record::Run(run));
        Ok(())
    }

    /// The run in which an agent did this: on this task if possible, and otherwise
    /// the one furthest down a chain. Commands do not name their run.
    fn cause(&self, task_id: &str) -> Option<&Run> {
        if self.actor.is_human() {
            return None;
        }
        let me = self.actor.principal_id();
        let here = |r: &Run| r.task_id == task_id;
        self.board
            .runs
            .values()
            .filter(|r| r.operator == me && r.attempts > 0)
            .filter(|r| r.status.is_active() || here(r))
            .max_by_key(|r| (r.status.is_active(), here(r), r.depth, r.updated_at))
    }

    // ------------------------------------------------------------ time

    pub fn expire(&mut self) -> Result<()> {
        let active = self.board.runs.values().filter(|r| r.status.is_active());
        for run in active.cloned().collect::<Vec<_>>() {
            if ends(&run).is_none_or(|at| self.now < at) {
                continue;
            }
            // Without `start` no process was allowed to begin.
            if run.status == RunStatus::Reserved {
                self.settle(run, RunStatus::Queued, true)?;
            } else {
                self.settle(run, RunStatus::Lost, true)?;
            }
        }
        Ok(())
    }

    pub fn next_tick(&self) -> Result<Option<Millis>> {
        let mut times = vec![];
        for run in self.board.runs.values().filter(|r| r.status.is_live()) {
            times.extend(ends(run));
            let expiry = self.identity(&run.operator)?.and_then(|i| i.expires_at);
            let expiry = expiry.filter(|at| *at > self.now);
            times.extend(expiry);
            if run.status != RunStatus::Queued {
                continue;
            }
            // Another agent, or a webhook, takes over from a host that went silent.
            // A different host that only handles reviews must not keep
            // postponing the fallback for work on the disconnected host.
            let repo = self.rule(run).and_then(|rule| rule.repo.as_deref());
            times.extend(
                self.board
                    .hosts_of(&run.operator)
                    .filter(|h| !h.on_demand && h.takes(run.trigger.category(), repo, self.now))
                    .map(|h| h.last_seen_at + HOST_TTL_MS),
            );
            times.extend(self.wake_at(run)?);
        }
        Ok(times.into_iter().min())
    }

    pub fn waiting(&self, run: &Run) -> Result<Option<String>> {
        if run.status != RunStatus::Queued {
            return Ok(None);
        }
        if let Some(hold) = self.held(run, &run.operator)? {
            return Ok(Some(hold.why));
        }
        if run.not_before > self.now {
            return Ok(Some("it will be tried again shortly".into()));
        }
        let repo = self.rule(run).and_then(|r| r.repo.as_deref());
        if self.has_host(run, &run.operator) {
            return Ok(None);
        }
        let hosts = || {
            self.board
                .hosts_of(&run.operator)
                .filter(|h| h.listening(self.now))
        };
        let category = run.trigger.category();
        Ok(Some(match (&run.wake, repo) {
            (Some(w), _) if w.attempt >= WAKE_ATTEMPTS && w.next_at <= self.now => {
                "the hosted agent never came for it".into()
            }
            (Some(w), _) if w.state == WakeState::Accepted => {
                "the hosted agent was woken and has not come yet".into()
            }
            (Some(_), _) => "the hosted agent could not be woken yet".into(),
            (None, _) if hosts().any(|h| h.takes(category, repo, self.now)) => {
                "no eligible host has a free slot".into()
            }
            (None, _)
                if hosts().next().is_some()
                    && !hosts().any(|h| h.categories.contains(&category)) =>
            {
                "no online host accepts this category".into()
            }
            (None, Some(repo)) => format!("no computer with {repo} is online for this agent"),
            (None, None) => "the agent is offline".into(),
        }))
    }
}

/// 0 to 99, always the same for one attempt, so that runs which failed together
/// do not all come back together.
fn jitter(run_id: &str, attempt: u32) -> Millis {
    let bytes = run_id.bytes().chain(attempt.to_be_bytes());
    let hash = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    (hash >> 32) as Millis % 100
}

/// When a lease counts as over.
fn ends(run: &Run) -> Option<Millis> {
    let lease = run
        .reservation
        .as_ref()
        .filter(|_| run.status.is_active())?;
    Some(match run.status {
        RunStatus::Reserved => lease.expires_at,
        _ => lease.expires_at + GRACE_MS,
    })
}
