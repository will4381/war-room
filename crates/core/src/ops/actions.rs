//! What people and hosts ask for. The consequences for other runs follow in
//! [`super::after`], within the same event.

use super::*;
use crate::extension::{base, decision};

pub fn decide(store: &impl Store, op: &Op, access: &Access, action: Action) -> Result<Decision> {
    let cx = Cx { store, op, access };
    match action {
        // The transaction returns a prior commit by this identity before deciding.
        Action::ConfirmOperation => Err(DomainError::not_found("operation")),
        Action::ConfigureOperator { operator, settings } => cx.configure(operator, settings),
        Action::SetPolicy { rules, budget } => cx.set_policy(rules, budget),
        Action::RetryRun { run_id } => cx.retry(&run_id),
        Action::PauseOperator {
            operator,
            paused,
            reason,
        } => cx.pause(&operator, paused, &reason),
        Action::CancelRun { run_id, reason } => cx.cancel(&run_id, &reason),
        Action::EmergencyPause { paused, reason } => cx.emergency(paused, &reason),
        Action::SaveGroup {
            group_id,
            name,
            operators,
        } => cx.save_group(group_id, &name, operators),
        Action::Deploy { task_id, to } => cx.deploy(&task_id, to),
        Action::CreateTask {
            title,
            body,
            project_id,
            priority,
            assignee,
            work_type,
        } => {
            let command = Command::CreateTask {
                title,
                body,
                project_id,
                priority,
                assignee,
            };
            cx.typed(command, work_type)
        }
        Action::AssignTask {
            task_id,
            assignee,
            work_type,
        } => cx.typed(Command::AssignTask { task_id, assignee }, work_type),
        Action::RegisterHost {
            host_id,
            label,
            platform,
            adapter,
            model,
            on_demand,
            capacity,
            categories,
            repos,
        } => {
            let host = Host {
                operator: String::new(),
                id: host_id,
                label,
                platform,
                adapter,
                model,
                on_demand,
                capacity,
                categories,
                repos,
                registered_at: op.now,
                last_seen_at: op.now,
                draining: false,
            };
            cx.register(host)
        }
        Action::Heartbeat {
            host_id,
            draining,
            running,
        } => cx.heartbeat(&host_id, draining, &running),
        Action::Reserve { host_id, run_id } => cx.reserve(&host_id, run_id.as_deref()),
        Action::Start {
            run_id,
            reservation_id,
        } => cx.start(&run_id, &reservation_id),
        Action::Finish {
            run_id,
            reservation_id,
            outcome,
            exit_code,
            note,
        } => {
            let note = short("note", &note, NOTE_MAX)?;
            cx.finish(&run_id, &reservation_id, outcome, exit_code, note)
        }
    }
}

/// One line of text from outside, possibly empty.
fn short(what: &str, text: &str, max: usize) -> Result<String> {
    let text = text.trim();
    if text.len() > max || text.chars().any(char::is_control) {
        return Err(DomainError::invalid(format!(
            "{what} must be at most {max} bytes on one line"
        )));
    }
    Ok(text.to_owned())
}

fn named(what: &str, text: &str) -> Result<String> {
    match short(what, text, limits::NAME_MAX)? {
        name if name.is_empty() => Err(DomainError::invalid(format!("{what} must not be empty"))),
        name => Ok(name),
    }
}

fn require(ok: bool, why: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(DomainError::invalid(why))
    }
}

/// `owner/name` style. Never a path on somebody's computer.
fn check_repo(name: &str) -> Result<()> {
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with('.')
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    require(
        name.len() <= limits::NAME_MAX && name.split('/').all(part),
        "a repository is a name such as acme/app",
    )
}

pub(crate) fn check_work_type(name: Option<&String>) -> Result<()> {
    require(
        name.is_none_or(|n| is_slug(n)),
        "a work type has up to 32 lowercase letters, digits and dashes",
    )
}

fn check_repos(repos: &BTreeSet<String>) -> Result<()> {
    require(repos.len() <= REPOS_MAX, "too many repositories")?;
    repos.iter().try_for_each(|r| check_repo(r))
}

struct Cx<'a, S> {
    store: &'a S,
    op: &'a Op,
    access: &'a Access,
}

impl<'a, S: Store> Cx<'a, S> {
    fn me(&self) -> &Actor {
        &self.access.actor
    }
    fn person(&self) -> Result<()> {
        if self.me().is_human() {
            Ok(())
        } else {
            Err(DomainError::forbidden("only a person can do this"))
        }
    }
    /// Only for one's own agents. Not even an admin opts in for others.
    fn own_agent(&self, id: &str) -> Result<Identity> {
        let key = self.agent(id)?;
        if key.member_id != self.me().member_id {
            return Err(DomainError::forbidden("the agent belongs to someone else"));
        }
        Ok(key)
    }
    fn agent(&self, id: &str) -> Result<Identity> {
        let key = self.store.identity(id)?;
        let key = key.filter(|i| i.kind == ActorKind::Agent);
        let key = key.ok_or_else(|| DomainError::not_found("agent"))?;
        if !key.is_active(self.op.now) {
            return Err(DomainError::conflict("the agent was revoked or expired"));
        }
        Ok(key)
    }
    fn owner_or_admin(&self, member_id: &str) -> Result<()> {
        self.person()?;
        if self.me().member_id == member_id || self.access.is_admin() {
            Ok(())
        } else {
            Err(DomainError::forbidden(
                "only the owner or an admin can do this",
            ))
        }
    }

    fn desk(&self) -> Result<Desk<'a, S>> {
        let board = self.store.ops()?;
        Ok(Desk::new(
            self.store,
            self.op,
            self.me().clone(),
            board,
            vec![],
        ))
    }
    fn done(&self, subject: &str, detail: &str, changes: Vec<Change>) -> Result<Decision> {
        let kind = ActivityKind::Operator;
        Ok(decision(
            self.op,
            self.access,
            kind,
            subject,
            detail,
            changes,
        ))
    }
    fn one(&self, subject: &str, detail: &str, record: Record) -> Result<Decision> {
        self.done(subject, detail, vec![Change::Ops(Box::new(record))])
    }
    /// About one run, on its task.
    fn on_run(&self, run: &Run, detail: &str, changes: Vec<Change>) -> Result<Decision> {
        let mut decision = self.done(&run.id, detail, changes)?;
        decision.event.activity.task_id = Some(run.task_id.clone());
        decision.event.activity.project_id = run.project_id.clone();
        Ok(decision)
    }

    // ------------------------------------------------------------ people

    fn configure(&self, id: Id, settings: Settings) -> Result<Decision> {
        self.person()?;
        let key = self.own_agent(&id)?;
        let s = &settings;
        require(
            (1..=CONCURRENT_MAX).contains(&s.max_concurrent),
            "an agent can have 1 to 16 runs at once",
        )?;
        require(
            (RUN_MIN_MS..=RUN_MAX_MS).contains(&s.max_run_ms),
            "a run can last from 1 minute to 23 hours and 57 minutes",
        )?;
        require(
            s.projects.len() <= PROJECTS_PER_OPERATOR,
            "too many projects",
        )?;
        for project in &s.projects {
            if self.store.project(project)?.is_none() {
                return Err(DomainError::not_found("project"));
            }
        }
        check_repos(&s.repos)?;
        require(
            s.webhook.as_deref().is_none_or(is_slug),
            "a webhook alias has up to 32 lowercase letters, digits and dashes. \
             The address and credential belong in the server's settings",
        )?;
        let detail = match (s.enabled, s.manage_objectives) {
            (true, false) => "opted in",
            (false, false) => "opted out",
            (true, true) => "opted in, manages objectives",
            (false, true) => "opted out, manages objectives",
        };
        let paused = self
            .store
            .ops()?
            .operators
            .remove(&id)
            .and_then(|o| o.paused);
        let record = Operator {
            id: id.clone(),
            member_id: key.member_id,
            settings,
            paused,
            configured_by: self.me().clone(),
            configured_at: self.op.now,
        };
        let detail = format!("{}: {detail}", key.label);
        self.one(&id, &detail, Record::Operator(record))
    }

    fn set_policy(&self, rules: Vec<Rule>, budget: Budget) -> Result<Decision> {
        self.person()?;
        require(rules.len() <= RULES_MAX, "too many rules")?;
        for (n, rule) in rules.iter().enumerate() {
            let same = |r: &Rule| r.scope() == rule.scope();
            require(
                !rules[..n].iter().any(same),
                "two rules cover the same work",
            )?;
            check_work_type(rule.work_type.as_ref())?;
            if let Some(id) = &rule.project_id
                && self.store.project(id)?.is_none()
            {
                return Err(DomainError::not_found("project"));
            }
            if let Some(repo) = &rule.repo {
                check_repo(repo)?;
            }
            let operators = rule.route.operators();
            let unique: BTreeSet<&Id> = operators.iter().collect();
            let direct = matches!(rule.route, Route::Manual | Route::HumanOnly);
            require(
                (direct || !operators.is_empty())
                    && operators.len() <= OPERATORS_PER_ROUTE
                    && unique.len() == operators.len(),
                "a route needs 1 to 16 different agents",
            )?;
            require(
                rule.category != Some(Category::Question) || direct,
                "questions to a person are never answered by an agent for them",
            )?;
            for id in operators {
                self.own_agent(id)?;
            }
        }
        require(
            (1..=CONCURRENT_MAX).contains(&budget.max_concurrent)
                && budget.daily_runs <= 1_000
                && (0..=CONCURRENT_MAX as Millis * DAY_MS).contains(&budget.daily_ms),
            "the budget is out of range",
        )?;
        let member_id = self.me().member_id.clone();
        let policy = Policy {
            member_id: member_id.clone(),
            rules,
            budget,
            updated_at: self.op.now,
        };
        self.one(&member_id, "routing", Record::Policy(policy))
    }

    fn pause(&self, id: &str, paused: bool, reason: &str) -> Result<Decision> {
        let operator = self.store.ops()?.operators.remove(id);
        let mut operator = operator.ok_or_else(|| DomainError::not_found("operator"))?;
        self.owner_or_admin(&operator.member_id)?;
        // Somebody else paused it, so as an admin.
        let by_admin = operator
            .paused
            .as_ref()
            .is_some_and(|p| p.by.member_id != operator.member_id);
        if by_admin && !self.access.is_admin() {
            return Err(DomainError::forbidden("an administrator paused this agent"));
        }
        operator.paused = self.new_pause(paused, reason)?;
        let detail = if paused {
            "agent paused"
        } else {
            "agent resumed"
        };
        self.one(id, detail, Record::Operator(operator))
    }

    fn new_pause(&self, paused: bool, reason: &str) -> Result<Option<Pause>> {
        let pause = Pause {
            by: self.me().clone(),
            at: self.op.now,
            reason: short("reason", reason, NOTE_MAX)?,
        };
        Ok(paused.then_some(pause))
    }

    fn emergency(&self, paused: bool, reason: &str) -> Result<Decision> {
        if !self.access.is_admin() {
            return Err(DomainError::forbidden("administrators only"));
        }
        let control = Control {
            paused: self.new_pause(paused, reason)?,
        };
        let detail = if paused {
            "all agents paused"
        } else {
            "all agents resumed"
        };
        self.one("control", detail, Record::Control(control))
    }

    fn cancel(&self, id: &str, reason: &str) -> Result<Decision> {
        let reason = short("reason", reason, NOTE_MAX)?;
        let mut desk = self.desk()?;
        let run = desk.board.runs.get(id).cloned();
        let run = run.ok_or_else(|| DomainError::not_found("run"))?;
        self.owner_or_admin(&run.accountable)?;
        if run.status == RunStatus::Stopping && run.stop.as_ref().is_some_and(|s| !s.resumes()) {
            return Err(DomainError::conflict("the run was already told to stop"));
        }
        desk.stop(run.clone(), StopReason::Requested, &reason)?;
        self.on_run(&run, "run cancelled", desk.changes)
    }

    fn retry(&self, id: &str) -> Result<Decision> {
        self.person()?;
        let mut desk = self.desk()?;
        let run = desk.board.runs.get(id).cloned();
        let mut run = run.ok_or_else(|| DomainError::not_found("run"))?;
        if run.accountable != self.me().member_id {
            return Err(DomainError::forbidden("only the owner can run this again"));
        }
        if run.status.is_live() {
            return Err(DomainError::conflict("the run is not over"));
        }
        // An answer can carry the previous run's task claim into a new run.
        // Clearing it here would interrupt the new host.
        if desk.board.runs.values().any(|other| {
            other.status.is_live()
                && other.task_id == run.task_id
                && other.operator == run.operator
                && (other.subject_id == run.subject_id
                    || (other.trigger.category() == Category::Work
                        && run.trigger.category() == Category::Work))
        }) {
            return Err(DomainError::conflict("the agent already has this work"));
        }
        let live = desk.board.runs.values().filter(|r| r.status.is_live());
        let (all, own) = live.fold((0, 0), |(all, own), r| {
            (all + 1, own + usize::from(r.accountable == run.accountable))
        });
        if all >= LIVE_RUNS || own >= LIVE_RUNS_PER_OWNER {
            return Err(DomainError::new(
                ErrorCode::LimitExceeded,
                "the queue is full",
            ));
        }
        run.root = run.id.clone();
        (run.parent, run.depth, run.attempts) = (None, 0, 0);
        (run.outcome, run.exit_code, run.note) = (None, None, String::new());
        // Clears the rest, and checks whether anybody still wants it.
        desk.settle(run.clone(), RunStatus::Queued, false)?;
        if let Some(now) = desk.board.runs.get(id)
            && let (RunStatus::Cancelled, Some(stop)) = (now.status, &now.stop)
        {
            return Err(DomainError::conflict(stop.detail.clone()));
        }
        self.on_run(&run, "run queued again", desk.changes)
    }

    fn save_group(&self, id: Option<Id>, name: &str, operators: Vec<Id>) -> Result<Decision> {
        self.person()?;
        let board = self.store.ops()?;
        let created_by = match &id {
            Some(id) => {
                let group = board.groups.get(id);
                let group = group.ok_or_else(|| DomainError::not_found("group"))?;
                self.owner_or_admin(&group.created_by.member_id)?;
                group.created_by.clone()
            }
            None if board.groups.len() >= GROUPS_MAX => {
                return Err(DomainError::new(
                    ErrorCode::LimitExceeded,
                    "too many groups",
                ));
            }
            None => self.me().clone(),
        };
        let unique: BTreeSet<&Id> = operators.iter().collect();
        require(
            operators.len() <= OPERATORS_PER_ROUTE && unique.len() == operators.len(),
            "a group has up to 16 different agents",
        )?;
        for id in &operators {
            self.agent(id)?;
        }
        let group = Group {
            id: id.unwrap_or_else(|| self.op.op_id.clone()),
            name: named("name", name)?,
            operators,
            created_by,
            updated_at: self.op.now,
        };
        let (id, name) = (group.id.clone(), group.name.clone());
        self.one(&id, &name, Record::Group(group))
    }

    fn deploy(&self, task_id: &str, to: Deployment) -> Result<Decision> {
        let desk = self.desk()?;
        let task = desk.task(task_id)?;
        let task = task.ok_or_else(|| DomainError::not_found("task"))?;
        let operators = match to {
            Deployment::Operator(id) => vec![id],
            Deployment::Group(id) => {
                let group = desk.board.groups.get(&id);
                let group = group.ok_or_else(|| DomainError::not_found("group"))?;
                group.operators.clone()
            }
        };
        let target = desk.pick(&task, &operators)?.ok_or_else(|| {
            DomainError::conflict("no selected agent is opted in to this kind of work here")
        })?;
        let command = Command::AssignTask {
            task_id: task.id,
            assignee: Some(target),
        };
        base(self.store, self.op, command)
    }

    fn typed(&self, command: Command, work_type: Option<String>) -> Result<Decision> {
        check_work_type(work_type.as_ref())?;
        let mut decision = base(self.store, self.op, command)?;
        for change in &mut decision.event.changes {
            if let Change::Task(task) = change {
                task.work_type.clone_from(&work_type);
            }
        }
        Ok(decision)
    }

    // ------------------------------------------------------------ hosts

    /// The caller's own opt-in.
    fn operator(&self, board: &Board) -> Result<Operator> {
        if self.me().is_human() {
            return Err(DomainError::forbidden("only an agent can run a host"));
        }
        let mine = board.operators.get(&self.me().identity_id);
        mine.filter(|o| o.settings.enabled)
            .cloned()
            .ok_or_else(|| DomainError::forbidden("the owner has not opted this agent in"))
    }

    fn register(&self, mut host: Host) -> Result<Decision> {
        let board = self.store.ops()?;
        host.operator = self.operator(&board)?.id;
        require(is_valid_id(&host.id), "invalid host ID")?;
        host.label = named("label", &host.label)?;
        host.platform = short("platform", &host.platform, limits::NAME_MAX)?;
        host.adapter = short("adapter", &host.adapter, limits::NAME_MAX)?;
        require(
            host.model.as_deref().is_none_or(is_model),
            "invalid model name",
        )?;
        check_repos(&host.repos)?;
        require(
            !host.categories.is_empty(),
            "a host needs at least one category",
        )?;
        require(
            (1..=CONCURRENT_MAX).contains(&host.capacity),
            "a host takes 1 to 16 runs",
        )?;
        let now = self.op.now;
        match board.host(&host.operator, &host.id) {
            Some(before) => host.registered_at = before.registered_at,
            None => {
                let online = board.hosts_of(&host.operator).filter(|h| h.is_online(now));
                if online.count() >= HOSTS_PER_OPERATOR {
                    return Err(DomainError::new(
                        ErrorCode::LimitExceeded,
                        "this agent already has 8 hosts online",
                    ));
                }
            }
        }
        let (id, label) = (host.operator.clone(), format!("host {}", host.label));
        self.one(&id, &label, Record::Host(host))
    }

    fn heartbeat(&self, host_id: &str, draining: bool, running: &[Lease]) -> Result<Decision> {
        let mut desk = self.desk()?;
        let me = self.me().identity_id.clone();
        let host = desk.board.host(&me, host_id).cloned();
        let mut host = host.ok_or_else(|| DomainError::not_found("host"))?;
        require(running.len() <= CONCURRENT_MAX as usize, "too many runs")?;
        let now = self.op.now;
        (host.last_seen_at, host.draining) = (now, draining);
        desk.save(Record::Host(host));
        for lease in running {
            let Some(mut run) = desk.board.runs.get(&lease.run_id).cloned() else {
                continue;
            };
            if !matches!(run.status, RunStatus::Running | RunStatus::Stopping) || run.operator != me
            {
                continue;
            }
            // An ended lease stays ended: its host has to stop the process.
            if let Some(r) = &mut run.reservation
                && r.id == lease.reservation_id
                && r.host_id == host_id
                && now < r.expires_at
            {
                let end = now + RESERVATION_MS;
                r.expires_at = r.deadline().map_or(end, |deadline| end.min(deadline));
                run.updated_at = now;
                desk.save(Record::Run(run));
            }
        }
        let mut decision = self.done(&me, "", desk.changes)?;
        decision.event.activity.kind = ActivityKind::RuntimeTick;
        Ok(decision)
    }

    fn reserve(&self, host_id: &str, wanted: Option<&str>) -> Result<Decision> {
        let mut desk = self.desk()?;
        let now = self.op.now;
        let operator = self.operator(&desk.board)?;
        let me = operator.id.as_str();
        let host = desk.board.host(me, host_id).cloned();
        let host = host.ok_or_else(|| DomainError::not_found("host"))?;
        if !host.is_online(now) || host.draining {
            return Err(DomainError::conflict("the host is offline or draining"));
        }
        if !desk.board.host_has_room(&host) {
            return Err(DomainError::conflict("the host has no free slot"));
        }
        let mut why = DomainError::not_found("a run for this host");
        let mut first = true;
        let mut refuse = |error: DomainError| {
            if std::mem::take(&mut first) {
                why = error;
            }
        };
        let queue: Vec<Run> = desk.board.queue().into_iter().cloned().collect();
        for mut run in queue {
            if run.accountable != operator.member_id || wanted.is_some_and(|id| id != run.id) {
                continue;
            }
            let repo = desk.rule(&run).and_then(|r| r.repo.as_deref());
            if !host.takes(run.trigger.category(), repo, now)
                || desk.choose(&run)?.as_deref() != Some(me)
            {
                continue;
            }
            if run.not_before > now {
                refuse(DomainError::conflict("it is too early to try again"));
                continue;
            }
            if let Some(hold) = desk.held(&run, me)? {
                refuse(DomainError::conflict(hold.why));
                continue;
            }
            let lease_ms = Some(operator.settings.max_run_ms + RESERVATION_MS);
            // One that cannot be claimed must not hold up those behind it.
            let (mut decision, claim_id) = match self.claim(&desk, &run, lease_ms)? {
                None => (self.on_run(&run, "run reserved", vec![])?, None),
                Some((command, claim_id)) => match base(self.store, self.op, command) {
                    Ok(decision) => (decision, Some(claim_id)),
                    Err(error) => {
                        refuse(error);
                        continue;
                    }
                },
            };
            run.operator = me.to_owned();
            run.status = RunStatus::Reserved;
            run.attempts += 1;
            run.claim_id = claim_id;
            run.wake = None;
            run.updated_at = now;
            run.reservation = Some(Reservation {
                id: self.op.op_id.clone(),
                host_id: host.id.clone(),
                reserved_at: now,
                expires_at: now + RESERVATION_MS,
                max_run_ms: operator.settings.max_run_ms,
                started_at: None,
            });
            let mut usage = desk.board.usage_today(&run.accountable, now);
            usage.runs += 1;
            desk.save(Record::Usage(usage));
            desk.save(Record::Run(run));
            decision.event.changes.extend(desk.changes);
            return Ok(decision);
        }
        Err(why)
    }

    /// The ordinary command that takes the work, and the ID of the resulting claim.
    fn claim(
        &self,
        desk: &Desk<'a, S>,
        run: &Run,
        lease_ms: Option<Millis>,
    ) -> Result<Option<(Command, Id)>> {
        let (now, me) = (self.op.now, self.me());
        let mine = |c: &&Claim| c.holder.principal_id() == me.principal_id();
        let new = self.op.op_id.clone();
        let task_id = run.task_id.clone();
        if run.trigger == Trigger::QuestionAsked {
            return Ok(None);
        }
        if run.trigger == Trigger::ReviewRequested || run.trigger == Trigger::Answered {
            // The review itself, or the one during which the agent asked.
            for review in self.store.reviews_for_task(&task_id)? {
                let this = run.trigger == Trigger::Answered || review.id == run.subject_id;
                if review.status == ReviewStatus::Pending
                    && this
                    && let Some(claim) = review.active_claim(now).filter(mine)
                    && desk.resumes(me.principal_id(), claim)
                {
                    let claim_id = claim.id.clone();
                    let command = Command::RenewReview {
                        review_id: review.id.clone(),
                        claim_id: claim_id.clone(),
                        lease_ms,
                    };
                    return Ok(Some((command, claim_id)));
                }
            }
        }
        if run.trigger == Trigger::ReviewRequested {
            let review_id = run.subject_id.clone();
            return Ok(Some((
                Command::ClaimReview {
                    review_id,
                    lease_ms,
                },
                new,
            )));
        }
        let task = self.store.task(&task_id)?;
        let task = task.ok_or_else(|| DomainError::not_found("task"))?;
        if let Some(claim) = task.active_claim(now).filter(mine) {
            let claim_id = claim.id.clone();
            let command = Command::RenewClaim {
                task_id,
                claim_id: claim_id.clone(),
                lease_ms,
            };
            return Ok(Some((command, claim_id)));
        }
        // Someone who only asked about the task does not take it over.
        let worker = task
            .worker
            .as_ref()
            .is_some_and(|w| w.principal_id() == me.principal_id());
        let assigned = task.assignee.as_ref().is_some_and(|t| t.includes(me));
        let takes = task.active_claim(now).is_none()
            && task.status_at(now) == TaskStatus::Open
            && self.access.can(Capability::Work)
            && (worker || assigned);
        if run.trigger == Trigger::Answered && !takes {
            return Ok(None);
        }
        Ok(Some((Command::ClaimTask { task_id, lease_ms }, new)))
    }

    /// The caller's run under this reservation.
    fn reserved(&self, desk: &Desk<'a, S>, id: &str, reservation_id: &str) -> Result<Run> {
        let run = desk.board.runs.get(id).cloned();
        let run = run.ok_or_else(|| DomainError::not_found("run"))?;
        if self.me().is_human() || run.operator != self.me().identity_id {
            return Err(DomainError::forbidden("the run belongs to another agent"));
        }
        let settled = !(run.status.is_active() || run.status == RunStatus::Lost);
        if settled || !run.holds(reservation_id) {
            return Err(DomainError::new(
                ErrorCode::ClaimLost,
                "the reservation is over",
            ));
        }
        Ok(run)
    }

    fn start(&self, id: &str, reservation_id: &str) -> Result<Decision> {
        let mut desk = self.desk()?;
        let now = self.op.now;
        let mut run = self.reserved(&desk, id, reservation_id)?;
        if run.status != RunStatus::Reserved {
            return Err(DomainError::conflict("the run was already started"));
        }
        if let Some((_, why)) = desk.interrupted(&run)? {
            return Err(DomainError::conflict(why));
        }
        let blocked = desk.task(&run.task_id)?.is_some_and(|t| t.is_blocked());
        if blocked && run.trigger.category() == Category::Work {
            return Err(DomainError::new(
                ErrorCode::Blocked,
                "a blocking question is open",
            ));
        }
        let lease = run.reservation.as_mut().filter(|r| now < r.expires_at);
        let lease = lease
            .ok_or_else(|| DomainError::new(ErrorCode::ClaimLost, "the reservation is over"))?;
        lease.started_at = Some(now);
        lease.expires_at = now + RESERVATION_MS.min(lease.max_run_ms);
        run.status = RunStatus::Running;
        run.updated_at = now;
        desk.save(Record::Run(run.clone()));
        self.on_run(&run, "run started", desk.changes)
    }

    fn finish(
        &self,
        id: &str,
        reservation_id: &str,
        outcome: Outcome,
        exit_code: Option<i32>,
        note: String,
    ) -> Result<Decision> {
        let mut desk = self.desk()?;
        let mut run = self.reserved(&desk, id, reservation_id)?;
        if run.status == RunStatus::Reserved
            && matches!(outcome, Outcome::Succeeded | Outcome::TimedOut)
        {
            return Err(DomainError::conflict("the run was never started"));
        }
        (run.outcome, run.exit_code, run.note) = (Some(outcome), exit_code, note);
        let resumes = run.stop.as_ref().map(Stop::resumes);
        // A stopped process may have completed an external action. The only
        // intrinsically safe replay is a reservation that never reached Start.
        let started = run
            .reservation
            .as_ref()
            .is_some_and(|r| r.started_at.is_some());
        let (status, counted) = match (outcome, resumes) {
            // It may have finished before it heard of the stop.
            (Outcome::Succeeded, _) => (RunStatus::Succeeded, true),
            (_, Some(false)) => (RunStatus::Cancelled, true),
            (Outcome::Stopped, Some(true)) if started => (RunStatus::Held, true),
            (Outcome::Rejected | Outcome::TimedOut, _) => (RunStatus::Failed, true),
            _ if started => (RunStatus::Failed, true),
            (_, Some(true)) => (RunStatus::Queued, false),
            (Outcome::Failed | Outcome::Stopped, None) => (RunStatus::Queued, true),
        };
        if let Some(stop) = &mut run.stop {
            stop.confirmed_at = Some(self.op.now);
        }
        let detail = match outcome {
            Outcome::Succeeded => "run finished",
            Outcome::Stopped => "run stopped",
            _ => "run failed",
        };
        desk.settle(run.clone(), status, counted)?;
        self.on_run(&run, detail, desk.changes)
    }
}
