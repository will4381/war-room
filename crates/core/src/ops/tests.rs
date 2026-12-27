use super::*;
use crate::{Applied, State, create_workspace, decide, join_workspace};

const MIN: Millis = 60_000;

fn fp(name: &str) -> Id {
    format!("fp-{name:_<40}")
}

fn key(name: &str) -> PublicIdentity {
    PublicIdentity {
        id: fp(name),
        algorithm: Algorithm::Ed25519,
        public_key: format!("{name:A<43}"),
    }
}

/// An authority, and a replica that only sees events as JSON.
struct War {
    state: State,
    replica: State,
    now: Millis,
    ops: u32,
}

impl War {
    /// Will (admin) with agents `a` and `b`, Alex (member) with agent `x`.
    fn new() -> Self {
        let mut war = Self {
            state: State::default(),
            replica: State::default(),
            now: 10 * DAY_MS,
            ops: 0,
        };
        let op = war.op(&fp("will"));
        let d = create_workspace(
            &war.state,
            &op,
            "acme",
            &key("will"),
            "Acme",
            "Will",
            "Mac",
            false,
        );
        war.commit(d.unwrap());
        let op = war.op(&fp("will"));
        let signed = SignedInvitation {
            invitation: Invitation {
                id: op.op_id.clone(),
                workspace_id: "acme".into(),
                workspace_name: "Acme".into(),
                endpoint: "https://war.example.com".into(),
                inviter: key("will"),
                recipient_id: fp("alex"),
                role: Role::Member,
                issued_at: war.now,
                expires_at: war.now + 60 * MIN,
                link_from: None,
            },
            signature: "s".repeat(86),
        };
        let invitation = signed.clone();
        let d = decide(&war.state, &op, Command::CreateInvite { invitation });
        war.commit(d.unwrap());
        let op = war.op(&fp("alex"));
        let d = join_workspace(&war.state, &op, "acme", &key("alex"), &signed, "Alex", "PC");
        war.commit(d.unwrap());
        for (owner, agent) in [("will", "a"), ("will", "b"), ("alex", "x")] {
            war.run(
                owner,
                Command::AuthorizeAgent {
                    identity: key(agent),
                    label: agent.into(),
                    capabilities: Capability::all(),
                    expires_at: None,
                },
            )
            .unwrap();
        }
        war
    }

    /// Opted in for everything, with one host each called `h`.
    fn ready() -> Self {
        let mut war = Self::new();
        for (owner, agent) in [("will", "a"), ("will", "b"), ("alex", "x")] {
            war.configure(owner, agent, every());
            war.host(agent, "h", 4).unwrap();
        }
        war
    }

    fn op(&mut self, identity: &str) -> Op {
        self.ops += 1;
        Op {
            op_id: format!("op-{:016}", self.ops),
            identity_id: identity.into(),
            seq: self.state.seq + 1,
            now: self.now,
        }
    }

    fn commit(&mut self, decision: Decision) -> Event {
        let event = decision.event.clone();
        assert_eq!(self.state.commit(&decision), Applied::Applied);
        let json = serde_json::to_string(&event).unwrap();
        self.replica.apply(&serde_json::from_str(&json).unwrap());
        assert_eq!(self.state.ops, self.replica.ops);
        assert_eq!(self.state.tasks, self.replica.tasks);
        event
    }

    fn run(&mut self, who: &str, command: Command) -> Result<Event> {
        let op = self.op(&fp(who));
        let decision = decide(&self.state, &op, command)?;
        Ok(self.commit(decision))
    }
    fn act(&mut self, who: &str, action: Action) -> Result<Event> {
        self.run(who, Command::Ops(Box::new(action)))
    }

    fn member(&self, name: &str) -> Id {
        self.state.identities[&fp(name)].member_id.clone()
    }
    fn agent(&self, name: &str) -> Option<Target> {
        Some(Target {
            member_id: self.member(name),
            identity_id: Some(fp(name)),
        })
    }
    fn person(&self, name: &str) -> Option<Target> {
        Some(Target::member(self.member(name)))
    }

    fn configure(&mut self, owner: &str, agent: &str, settings: Settings) {
        let operator = fp(agent);
        self.act(owner, Action::ConfigureOperator { operator, settings })
            .unwrap();
    }
    fn route(&mut self, owner: &str, category: Option<Category>, route: Route) {
        let rules = vec![Rule {
            project_id: None,
            work_type: None,
            category,
            route,
            repo: None,
        }];
        let budget = big();
        self.act(owner, Action::SetPolicy { rules, budget })
            .unwrap();
    }
    fn host(&mut self, agent: &str, id: &str, capacity: u32) -> Result<Event> {
        self.restrict_host(agent, id, capacity, Category::all())
    }
    fn restrict_host(
        &mut self,
        agent: &str,
        id: &str,
        capacity: u32,
        categories: BTreeSet<Category>,
    ) -> Result<Event> {
        self.act(
            agent,
            Action::RegisterHost {
                model: None,
                on_demand: false,
                host_id: id.into(),
                label: "Mac".into(),
                platform: "macos".into(),
                adapter: "codex".into(),
                capacity,
                categories,
                repos: ["acme/app".to_owned()].into(),
            },
        )
    }
    fn beat(&mut self, agent: &str, host: &str, run: Option<&Run>) -> Event {
        let running = run.into_iter().map(|r| Lease {
            run_id: r.id.clone(),
            reservation_id: r.reservation.clone().unwrap().id,
        });
        let running = running.collect();
        let host_id = host.into();
        self.act(
            agent,
            Action::Heartbeat {
                host_id,
                draining: false,
                running,
            },
        )
        .unwrap()
    }
    fn task(&mut self, by: &str, assignee: Option<Target>) -> Id {
        self.run(
            by,
            Command::CreateTask {
                title: "Fix it".into(),
                body: String::new(),
                project_id: None,
                priority: Priority::Normal,
                assignee,
            },
        )
        .unwrap()
        .op_id
    }
    fn reserve(&mut self, agent: &str, host: &str) -> Result<Run> {
        let host_id = host.into();
        let run_id = None;
        let event = self.act(agent, Action::Reserve { host_id, run_id })?;
        Ok(self.state.ops.reserved_by(&event.op_id).unwrap().clone())
    }
    fn start(&mut self, agent: &str, run: &Run) -> Result<Run> {
        let reservation_id = run.reservation.clone().unwrap().id;
        let run_id = run.id.clone();
        self.act(
            agent,
            Action::Start {
                run_id,
                reservation_id,
            },
        )?;
        Ok(self.get(&run.id))
    }
    fn begin(&mut self, agent: &str) -> Run {
        let run = self.reserve(agent, "h").unwrap();
        self.start(agent, &run).unwrap()
    }
    fn finish(&mut self, agent: &str, run: &Run, outcome: Outcome) -> Result<Run> {
        self.act(
            agent,
            Action::Finish {
                run_id: run.id.clone(),
                reservation_id: run.reservation.clone().unwrap().id,
                outcome,
                exit_code: Some(0),
                note: String::new(),
            },
        )?;
        Ok(self.get(&run.id))
    }
    fn submit(&mut self, who: &str, task: &str, reviewers: Vec<Option<Target>>) -> Id {
        self.run(
            who,
            Command::SubmitWork {
                task_id: task.into(),
                claim_id: None,
                title: String::new(),
                body: "done".into(),
                reviewers,
            },
        )
        .unwrap()
        .op_id
    }
    fn get(&self, id: &str) -> Run {
        self.state.ops.runs[id].clone()
    }
    /// Runs in the order in which they were created.
    fn runs(&self) -> Vec<Run> {
        let mut runs: Vec<Run> = self.state.ops.runs.values().cloned().collect();
        runs.sort_by(|a, b| a.id.cmp(&b.id));
        runs
    }
    fn only(&self) -> Run {
        assert_eq!(self.runs().len(), 1);
        self.runs().remove(0)
    }
    fn tick(&mut self) -> Option<Event> {
        let op = self.op(SYSTEM);
        let decision = tick(&self.state, &op).unwrap()?;
        Some(self.commit(decision))
    }
    fn pass(&mut self, ms: Millis) {
        self.now += ms;
        self.tick();
    }
    fn wake(&mut self, delivered: bool) -> Result<WakeJob> {
        let job = due_wakes(&self.state, self.now)?.remove(0);
        let op = self.op(SYSTEM);
        let d = wake_started(&self.state, &op, &job)?;
        self.commit(d);
        let op = self.op(SYSTEM);
        let d = wake_finished(&self.state, &op, &job, delivered)?;
        self.commit(d);
        Ok(job)
    }
}

fn every() -> Settings {
    Settings {
        enabled: true,
        categories: [Category::Work, Category::Review, Category::Question].into(),
        ..Settings::default()
    }
}
fn big() -> Budget {
    Budget {
        max_concurrent: 8,
        daily_runs: 1_000,
        daily_ms: 8 * DAY_MS,
    }
}
fn pool() -> Route {
    Route::Pool {
        operators: vec![fp("a"), fp("b")],
    }
}
fn code<T: std::fmt::Debug>(result: Result<T>) -> ErrorCode {
    result.unwrap_err().code
}

#[test]
fn nothing_runs_without_opting_in() {
    let mut war = War::new();
    let agent = war.agent("a");
    war.task("will", agent);
    assert_eq!(war.state.ops, Board::default());
    let configure = |operator| Action::ConfigureOperator {
        operator,
        settings: every(),
    };
    // Only the owner in person: neither an admin, nor the agent.
    assert_eq!(
        code(war.act("will", configure(fp("x")))),
        ErrorCode::Forbidden
    );
    assert_eq!(code(war.act("a", configure(fp("a")))), ErrorCode::Forbidden);
    assert_eq!(code(war.host("a", "h", 1)), ErrorCode::Forbidden);

    war.configure("will", "a", every());
    // Work that names only the person stays with the person.
    let person = war.person("will");
    war.task("alex", person);
    assert!(war.runs().is_empty());
    let agent = war.agent("a");
    let task = war.task("alex", agent.clone());
    let run = war.only();
    assert_eq!((run.status, &run.operator), (RunStatus::Queued, &fp("a")));
    assert_eq!(run.accountable, war.member("will"));
    assert_eq!(war.state.tasks[&task].assignee, agent);
    // An agent does not wake itself, and comments wake nobody.
    let agent = war.agent("a");
    war.task("a", agent);
    let body = "@a please".into();
    war.run(
        "alex",
        Command::AddComment {
            task_id: task,
            body,
        },
    )
    .unwrap();
    assert_eq!(war.runs().len(), 1);
}

#[test]
fn the_most_specific_rule_decides() {
    let mut war = War::ready();
    let create = Command::CreateProject {
        name: "Secret".into(),
        description: String::new(),
    };
    let secret = war.run("will", create).unwrap().op_id;
    let rule = |project_id: Option<&Id>, category, route| Rule {
        project_id: project_id.cloned(),
        work_type: None,
        category,
        route,
        repo: None,
    };
    let rules = vec![
        rule(None, None, pool()),
        rule(Some(&secret), None, Route::HumanOnly),
        rule(
            Some(&secret),
            Some(Category::Work),
            Route::Fixed { operator: fp("b") },
        ),
    ];
    let budget = big();
    war.act(
        "will",
        Action::SetPolicy {
            rules: rules.clone(),
            budget: budget.clone(),
        },
    )
    .unwrap();
    let policy = war.state.ops.policies[&war.member("will")].clone();
    let route = |p: Option<&Id>, c| policy.rule(p, None, c).unwrap().route.clone();
    assert_eq!(
        route(Some(&secret), Category::Work),
        Route::Fixed { operator: fp("b") }
    );
    assert_eq!(route(Some(&secret), Category::Review), Route::HumanOnly);
    assert_eq!(route(None, Category::Work), pool());

    // Human-only also covers work that names an agent.
    war.route("will", None, Route::HumanOnly);
    let agent = war.agent("a");
    war.task("alex", agent);
    assert!(war.runs().is_empty());

    let bad = |rules| Action::SetPolicy {
        rules,
        budget: budget.clone(),
    };
    let twice = vec![rule(None, None, pool()), rule(None, None, Route::Manual)];
    assert_eq!(code(war.act("will", bad(twice))), ErrorCode::Invalid);
    let foreign = vec![rule(None, None, Route::Fixed { operator: fp("x") })];
    assert_eq!(code(war.act("will", bad(foreign))), ErrorCode::Forbidden);
    let answers = vec![rule(None, Some(Category::Question), pool())];
    assert_eq!(code(war.act("will", bad(answers))), ErrorCode::Invalid);
}

#[test]
fn an_explicit_work_type_routes_and_is_never_guessed() {
    let mut war = War::ready();
    let create = Command::CreateProject {
        name: "App".into(),
        description: String::new(),
    };
    let app = war.run("will", create).unwrap().op_id;
    let rule = |project_id: Option<&Id>, work_type: Option<&str>, route| Rule {
        project_id: project_id.cloned(),
        work_type: work_type.map(Into::into),
        category: None,
        route,
        repo: None,
    };
    let fixed = |name: &str| Route::Fixed { operator: fp(name) };
    let rules = vec![
        rule(None, None, fixed("a")),
        rule(None, Some("engineering"), fixed("b")),
        rule(None, Some("commercial"), Route::HumanOnly),
        rule(None, Some("research"), pool()),
        rule(Some(&app), None, fixed("b")),
        rule(
            Some(&app),
            Some("engineering"),
            Route::Fallback {
                operators: vec![fp("a"), fp("b")],
            },
        ),
    ];
    let budget = big();
    war.act("will", Action::SetPolicy { rules, budget })
        .unwrap();

    // The agent that the creation itself woke, if any.
    let create = |war: &mut War, project: Option<&Id>, assignee, work_type: Option<&str>| {
        let action = Action::CreateTask {
            title: "Engineering: fix the commercial offer".into(),
            body: "research".into(),
            project_id: project.cloned(),
            priority: Priority::Normal,
            assignee,
            work_type: work_type.map(Into::into),
        };
        let event = war.act("alex", action).unwrap();
        let runs = event.changes.iter().filter_map(|c| match c {
            Change::Ops(r) => match &**r {
                Record::Run(run) => Some(run.operator.clone()),
                _ => None,
            },
            _ => None,
        });
        (event.op_id.clone(), runs.collect::<Vec<_>>())
    };
    let will = war.person("will");
    for (project, work_type, agents) in [
        (None, None, vec![fp("a")]),
        (None, Some("engineering"), vec![fp("b")]),
        (None, Some("commercial"), vec![]),
        // No rule of its own: like any other work.
        (None, Some("architecture"), vec![fp("a")]),
        (Some(&app), Some("engineering"), vec![fp("a")]),
        // A project counts more than a type.
        (Some(&app), Some("commercial"), vec![fp("b")]),
    ] {
        let found = create(&mut war, project, will.clone(), work_type).1;
        assert_eq!(found, agents, "{project:?} {work_type:?}");
    }
    // Human-only also covers a named agent, and routing never opts anybody in.
    let named = war.agent("a");
    assert!(
        create(&mut war, None, named, Some("commercial"))
            .1
            .is_empty()
    );
    let off = Settings::default();
    war.configure("will", "b", off);
    let (task, runs) = create(&mut war, None, will.clone(), Some("engineering"));
    assert!(runs.is_empty());
    war.configure("will", "b", every());

    // The ordinary commands keep the type, and a new one moves the waiting run.
    let assign = |assignee: &Option<Target>, work_type: Option<&str>| Action::AssignTask {
        task_id: task.clone(),
        assignee: assignee.clone(),
        work_type: work_type.map(Into::into),
    };
    let live = |war: &War| {
        let mut runs = war.runs().into_iter();
        let run = runs.find(|r| r.task_id == task && r.status.is_live());
        run.map(|r| (r.operator, r.work_type))
    };
    let plain = Command::AssignTask {
        task_id: task.clone(),
        assignee: will.clone(),
    };
    war.now += 1;
    war.run("alex", plain).unwrap();
    assert_eq!(live(&war), Some((fp("b"), Some("engineering".into()))));
    war.act("alex", assign(&will, None)).unwrap();
    assert_eq!(live(&war), Some((fp("a"), None)));
    war.act("alex", assign(&will, Some("commercial"))).unwrap();
    assert_eq!(live(&war), None);

    let bad = assign(&will, Some("Engineering "));
    assert_eq!(code(war.act("alex", bad)), ErrorCode::Invalid);
    // The usual permissions.
    let foreign = Action::AssignTask {
        task_id: war.task("will", will.clone()),
        assignee: will,
        work_type: Some("research".into()),
    };
    assert_eq!(code(war.act("alex", foreign)), ErrorCode::Forbidden);
}

#[test]
fn a_type_that_becomes_human_only_stops_the_agent() {
    let mut war = War::ready();
    let rules = vec![Rule {
        project_id: None,
        work_type: Some("commercial".into()),
        category: None,
        route: Route::HumanOnly,
        repo: None,
    }];
    let budget = big();
    war.act("will", Action::SetPolicy { rules, budget })
        .unwrap();
    let agent = war.agent("a");
    let task_id = war.task("alex", agent.clone());
    war.begin("a");
    let action = Action::AssignTask {
        task_id,
        assignee: agent,
        work_type: Some("commercial".into()),
    };
    war.act("alex", action).unwrap();
    let run = war.only();
    assert_eq!(run.status, RunStatus::Stopping);
    assert_eq!(run.stop.unwrap().reason, StopReason::Ineligible);
}

#[test]
fn records_from_before_work_types_still_decode() {
    let rule: Rule = serde_json::from_str(r#"{"route":"manual"}"#).unwrap();
    assert_eq!(rule.work_type, None);
    let mut war = War::ready();
    let agent = war.agent("a");
    let id = war.task("alex", agent);
    // Without a type, nothing changes on the wire either.
    for json in [
        serde_json::to_string(&rule).unwrap(),
        serde_json::to_string(&war.only()).unwrap(),
        serde_json::to_string(&war.state.tasks[&id]).unwrap(),
    ] {
        assert!(!json.contains("work_type"), "{json}");
    }
}

#[test]
fn judgment_is_not_delegated_by_a_general_rule() {
    let mut war = War::ready();
    war.route("will", None, pool());
    let task = war.task("alex", None);
    let ask = Command::AskQuestion {
        task_id: task.clone(),
        submission_id: None,
        target: war.person("will"),
        blocking: false,
        body: "Ship it?".into(),
    };
    war.run("alex", ask).unwrap();
    let will = war.person("will");
    war.submit("alex", &task, vec![will.clone()]);
    assert!(war.runs().is_empty());

    war.route("will", Some(Category::Review), pool());
    war.submit("alex", &task, vec![will]);
    assert_eq!(war.only().trigger, Trigger::ReviewRequested);
}

#[test]
fn a_pool_spreads_and_a_fallback_moves_on() {
    let mut war = War::ready();
    war.route("will", None, pool());
    let will = war.person("will");
    war.task("alex", will.clone());
    war.task("alex", will.clone());
    let operators: BTreeSet<Id> = war.runs().into_iter().map(|r| r.operator).collect();
    assert_eq!(operators, [fp("a"), fp("b")].into());

    let mut war = War::ready();
    let operators = vec![fp("b"), fp("a")];
    war.route("will", None, Route::Fallback { operators });
    war.task("alex", will.clone());
    assert_eq!(war.only().operator, fp("b"));
    // Only b goes offline.
    war.now += HOST_TTL_MS - 1;
    war.beat("a", "h", None);
    let at = next_tick(&war.state, war.now).unwrap().unwrap();
    assert_eq!(at, war.now + 1);
    war.pass(1);
    assert_eq!(war.only().operator, fp("a"));
    // A fixed route waits instead.
    war.route("will", None, Route::Fixed { operator: fp("b") });
    let run = war.only();
    assert_eq!(
        (run.operator.clone(), run.status),
        (fp("b"), RunStatus::Queued)
    );
    let why = waiting(&war.state, &run, war.now).unwrap();
    assert_eq!(why.as_deref(), Some("the agent is offline"));
}

#[test]
fn routing_respects_the_live_hosts_local_filters_and_spare_slots() {
    let mut war = War::ready();
    war.configure(
        "will",
        "a",
        Settings {
            max_concurrent: 3,
            ..every()
        },
    );
    let operators = vec![fp("a"), fp("b")];
    war.route("will", None, Route::Fallback { operators });
    war.restrict_host("a", "h", 1, [Category::Review].into())
        .unwrap();
    war.task("alex", war.person("will"));
    assert_eq!(war.only().operator, fp("b"));
    let id = war.task("alex", war.agent("a"));
    let fixed = war.runs().into_iter().find(|r| r.task_id == id).unwrap();
    assert_eq!(
        waiting(&war.state, &fixed, war.now).unwrap().as_deref(),
        Some("no online host accepts this category")
    );
    assert!(war.reserve("a", "h").is_err());

    war.host("a", "h", 1).unwrap();
    assert_eq!(war.begin("a").task_id, id);
    let id = war.task("alex", war.person("will"));
    let queued = war.runs().into_iter().find(|r| r.task_id == id).unwrap();
    assert_eq!(queued.operator, fp("b"));
    let id = war.task("alex", war.agent("a"));
    let fixed = war.runs().into_iter().find(|r| r.task_id == id).unwrap();
    assert_eq!(
        waiting(&war.state, &fixed, war.now).unwrap().as_deref(),
        Some("no eligible host has a free slot")
    );
}

#[test]
fn an_ineligible_listener_does_not_hide_a_durable_wake() {
    let mut war = War::ready();
    war.configure(
        "will",
        "a",
        Settings {
            webhook: Some("grok".into()),
            ..every()
        },
    );
    war.restrict_host("a", "h", 1, [Category::Review].into())
        .unwrap();
    war.task("alex", war.agent("a"));
    assert_eq!(due_wakes(&war.state, war.now).unwrap().len(), 1);
    war.host("a", "h", 1).unwrap();
    assert!(due_wakes(&war.state, war.now).unwrap().is_empty());
}

#[test]
fn only_one_host_executes() {
    let mut war = War::ready();
    war.host("a", "h2", 4).unwrap();
    let agent = war.agent("a");
    let task = war.task("alex", agent);
    let run = war.reserve("a", "h").unwrap();
    // The usual claim, in the same event.
    let claim = war.state.tasks[&task].claim.clone().unwrap();
    assert_eq!(Some(claim.id), run.claim_id);
    assert_eq!(claim.holder.identity_id, fp("a"));
    assert_eq!(code(war.reserve("a", "h2")), ErrorCode::NotFound);
    assert_eq!(code(war.reserve("b", "h")), ErrorCode::NotFound);

    // It never started, so another host may have it after the lease.
    war.pass(RESERVATION_MS);
    assert_eq!(code(war.start("a", &run)), ErrorCode::ClaimLost);
    assert!(war.state.tasks[&task].claim.is_none());
    war.pass(MIN);
    war.beat("a", "h2", None);
    let second = war.reserve("a", "h2").unwrap();
    assert_eq!((second.id.as_str(), second.attempts), (run.id.as_str(), 2));
    let second = war.start("a", &second).unwrap();
    assert_eq!(
        code(war.finish("a", &run, Outcome::Succeeded)),
        ErrorCode::ClaimLost
    );
    // The other host cannot renew it either.
    war.now += MIN;
    war.beat("a", "h", Some(&second));
    assert_eq!(war.get(&run.id).reservation, second.reservation);
    war.beat("a", "h2", Some(&second));
    let renewed = war.get(&run.id).reservation.unwrap();
    assert_eq!(renewed.expires_at, war.now + RESERVATION_MS);
}

#[test]
fn a_silent_run_is_lost_and_not_repeated() {
    let mut war = War::ready();
    let agent = war.agent("a");
    let task = war.task("alex", agent);
    let run = war.begin("a");
    war.pass(RESERVATION_MS);
    assert_eq!(war.only().status, RunStatus::Running);
    // Too late to renew, even before the server gave up on it.
    war.beat("a", "h", Some(&run));
    assert_eq!(war.only().reservation, run.reservation);
    let state = |war: &War| {
        let identity = &war.state.identities[&fp("a")];
        war.state.ops.operator_state(identity, war.now)
    };
    assert_eq!(state(&war), OperatorState::Unresponsive);
    war.pass(GRACE_MS);
    assert_eq!(war.only().status, RunStatus::Lost);
    assert!(war.state.tasks[&task].claim.is_none());
    assert_eq!(code(war.reserve("a", "h")), ErrorCode::NotFound);
    // A late stop says nothing about side effects before the disconnection.
    let again = war.finish("a", &run, Outcome::Stopped).unwrap();
    assert_eq!(again.status, RunStatus::Failed);
    war.pass(30_000);
    assert!(war.state.ops.queued_for(&fp("a"), war.now).is_empty());
    war.act(
        "will",
        Action::RetryRun {
            run_id: run.id.clone(),
        },
    )
    .unwrap();
    war.beat("a", "h", None);
    let run = war.begin("a");
    war.pass(RESERVATION_MS + GRACE_MS);
    let run_id = run.id.clone();
    assert_eq!(
        code(war.act("alex", Action::RetryRun { run_id })),
        ErrorCode::Forbidden
    );
    let run_id = run.id.clone();
    war.act("will", Action::RetryRun { run_id }).unwrap();
    assert_eq!(war.only().status, RunStatus::Queued);
    // Nobody waits for that report now.
    assert_eq!(
        code(war.finish("a", &run, Outcome::Failed)),
        ErrorCode::ClaimLost
    );
}

#[test]
fn a_run_ends_at_its_deadline() {
    let mut war = War::ready();
    let settings = Settings {
        max_run_ms: 5 * MIN,
        ..every()
    };
    war.configure("will", "a", settings);
    let agent = war.agent("a");
    war.task("alex", agent);
    let run = war.begin("a");
    for _ in 0..4 {
        war.now += MIN;
        war.beat("a", "h", Some(&run));
    }
    let lease = war.only().reservation.unwrap();
    assert_eq!(Some(lease.expires_at), lease.deadline());
    let run = war.finish("a", &run, Outcome::TimedOut).unwrap();
    assert_eq!(run.status, RunStatus::Failed);
    let usage = war.state.ops.usage_today(&run.accountable, war.now);
    assert_eq!((usage.runs, usage.ms), (1, 4 * MIN));
}

#[test]
fn failures_before_start_back_off_and_end() {
    let mut war = War::ready();
    let agent = war.agent("a");
    war.task("alex", agent);
    for (attempt, wait) in [(1, 30_000), (2, 60_000), (3, 0)] {
        let run = war.reserve("a", "h").unwrap();
        assert_eq!(run.attempts, attempt);
        let run = war.finish("a", &run, Outcome::Failed).unwrap();
        if attempt < MAX_ATTEMPTS {
            assert_eq!(run.not_before, war.now + wait);
            assert_eq!(code(war.reserve("a", "h")), ErrorCode::Conflict);
            war.now += wait;
        } else {
            assert_eq!(run.status, RunStatus::Failed);
        }
        war.beat("a", "h", None);
    }
}

#[test]
fn stopping_is_requested_then_confirmed() {
    let mut war = War::ready();
    let agent = war.agent("a");
    let task = war.task("alex", agent.clone());
    // Before the start it is certain.
    let run = war.reserve("a", "h").unwrap();
    let cancel = |run: &Run| Action::CancelRun {
        run_id: run.id.clone(),
        reason: String::new(),
    };
    assert_eq!(code(war.act("alex", cancel(&run))), ErrorCode::Forbidden);
    war.act("will", cancel(&run)).unwrap();
    let run = war.only();
    assert_eq!(run.status, RunStatus::Cancelled);
    assert!(run.stop.unwrap().confirmed_at.is_some());
    assert!(war.state.tasks[&task].claim.is_none());

    let task = war.task("alex", agent);
    let run = war.begin("a");
    let task_id = task.clone();
    let assignee = war.agent("x");
    war.run("alex", Command::AssignTask { task_id, assignee })
        .unwrap();
    let stopping = war.get(&run.id);
    assert_eq!(stopping.status, RunStatus::Stopping);
    let stop = stopping.stop.unwrap();
    assert_eq!(
        (stop.reason, stop.confirmed_at),
        (StopReason::Superseded, None)
    );
    // Until then nobody else begins.
    assert_eq!(code(war.reserve("x", "h")), ErrorCode::Conflict);
    let run = war.finish("a", &run, Outcome::Stopped).unwrap();
    assert_eq!(war.begin("x").task_id, task);
    assert_eq!(run.status, RunStatus::Cancelled);
    assert!(run.stop.unwrap().confirmed_at.is_some());
    let holder = war.state.tasks[&task].claim.clone().unwrap().holder;
    assert_eq!(holder.identity_id, fp("x"));
}

#[test]
fn closing_the_task_stops_others_but_not_the_agent_itself() {
    let mut war = War::ready();
    let agent = war.agent("a");
    let task = war.task("alex", agent.clone());
    let run = war.begin("a");
    let done = |task: &Id| Command::CompleteTask {
        task_id: task.clone(),
        note: None,
        force: false,
    };
    war.run("a", done(&task)).unwrap();
    let body = "thanks".into();
    war.run(
        "alex",
        Command::AddComment {
            task_id: task,
            body,
        },
    )
    .unwrap();
    assert_eq!(war.get(&run.id).status, RunStatus::Running);
    war.finish("a", &run, Outcome::Succeeded).unwrap();

    let task_id = war.task("alex", agent.clone());
    let run = war.begin("a");
    war.run(
        "alex",
        Command::CancelTask {
            task_id,
            note: None,
        },
    )
    .unwrap();
    assert_eq!(war.get(&run.id).status, RunStatus::Stopping);
    // It may have finished before it heard of that.
    let run = war.finish("a", &run, Outcome::Succeeded).unwrap();
    assert_eq!(run.status, RunStatus::Succeeded);

    // Queued ones just end.
    let task_id = war.task("alex", agent);
    war.run(
        "alex",
        Command::CancelTask {
            task_id,
            note: None,
        },
    )
    .unwrap();
    assert_eq!(war.runs().pop().unwrap().status, RunStatus::Cancelled);
}

#[test]
fn a_started_failure_or_lost_host_never_triggers_an_implicit_replay() {
    let mut war = War::ready();
    let agent = war.agent("a");
    war.task("alex", agent);
    let run = war.begin("a");
    assert_eq!(
        war.finish("a", &run, Outcome::Failed).unwrap().status,
        RunStatus::Failed
    );
    war.pass(2 * MIN);
    assert_eq!(war.only().status, RunStatus::Failed);
    war.act(
        "will",
        Action::RetryRun {
            run_id: run.id.clone(),
        },
    )
    .unwrap();
    war.beat("a", "h", None);
    let next = war.begin("a");
    war.pass(RESERVATION_MS + GRACE_MS);
    assert_eq!(war.only().status, RunStatus::Lost);
    war.act(
        "will",
        Action::CancelRun {
            run_id: next.id.clone(),
            reason: "Handled manually".into(),
        },
    )
    .unwrap();
    let cancelled = war.only();
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    assert_eq!(cancelled.stop.as_ref().unwrap().confirmed_at, None);
    assert_eq!(
        code(war.finish("a", &next, Outcome::Stopped)),
        ErrorCode::ClaimLost
    );
}

#[test]
fn pauses_stop_and_resume() {
    let mut war = War::ready();
    let emergency = |paused| Action::EmergencyPause {
        paused,
        reason: "incident".into(),
    };
    let pause = |paused| Action::PauseOperator {
        operator: fp("x"),
        paused,
        reason: String::new(),
    };
    let agent = war.agent("x");
    let task = war.task("will", agent);
    let run = war.begin("x");
    assert_eq!(code(war.act("alex", emergency(true))), ErrorCode::Forbidden);
    war.act("will", emergency(true)).unwrap();
    assert_eq!(war.only().status, RunStatus::Stopping);
    war.finish("x", &run, Outcome::Stopped).unwrap();
    // Stopping a live process cannot establish that a second execution is safe.
    let run = war.only();
    assert_eq!((run.status, run.attempts), (RunStatus::Held, 1));
    war.act(
        "alex",
        Action::RetryRun {
            run_id: run.id.clone(),
        },
    )
    .unwrap();
    assert_eq!(code(war.reserve("x", "h")), ErrorCode::Conflict);
    war.act("will", emergency(false)).unwrap();

    // Reserved but not started: the pause itself is the confirmation.
    let run = war.reserve("x", "h").unwrap();
    war.act("will", pause(true)).unwrap();
    assert_eq!(war.only().status, RunStatus::Queued);
    assert!(war.state.tasks[&task].claim.is_none());
    assert_eq!(code(war.start("x", &run)), ErrorCode::ClaimLost);
    // An owner cannot lift an admin's pause.
    assert_eq!(code(war.act("alex", pause(false))), ErrorCode::Forbidden);
    war.act("will", pause(false)).unwrap();
    war.begin("x");
}

#[test]
fn revoked_and_expired_agents_lose_their_runs() {
    let mut war = War::ready();
    let agent = war.agent("a");
    let task = war.task("alex", agent.clone());
    war.task("alex", agent);
    let run = war.begin("a");
    let identity_id = fp("a");
    war.run("will", Command::RevokeIdentity { identity_id })
        .unwrap();
    // The host can no longer confirm, so nobody claims that it stopped.
    let stopping = war.get(&run.id);
    assert_eq!(stopping.status, RunStatus::Stopping);
    assert_eq!(stopping.stop.unwrap().reason, StopReason::Ineligible);
    assert_eq!(war.runs()[1].status, RunStatus::Cancelled);
    assert!(war.state.tasks[&task].claim.is_none());
    war.pass(RESERVATION_MS + GRACE_MS);
    let lost = war.get(&run.id);
    assert_eq!(lost.status, RunStatus::Lost);
    assert_eq!(lost.stop.unwrap().confirmed_at, None);

    let expires_at = Some(war.now + MIN);
    let update = Command::UpdateAgent {
        identity_id: fp("b"),
        label: "b".into(),
        capabilities: Capability::all(),
        expires_at,
    };
    war.run("will", update).unwrap();
    let agent = war.agent("b");
    war.task("alex", agent);
    let queued = war.runs().pop().unwrap();
    assert_eq!(queued.status, RunStatus::Queued);
    assert_eq!(next_tick(&war.state, war.now).unwrap(), expires_at);
    war.pass(MIN);
    assert_eq!(war.get(&queued.id).status, RunStatus::Cancelled);
}

#[test]
fn an_answer_resumes_the_work_under_the_same_claim() {
    let mut war = War::ready();
    let agent = war.agent("a");
    let task = war.task("alex", agent);
    let run = war.begin("a");
    let ask = Command::AskQuestion {
        task_id: task.clone(),
        submission_id: None,
        target: None,
        blocking: true,
        body: "Which one?".into(),
    };
    let question = war.run("a", ask).unwrap().op_id;
    war.finish("a", &run, Outcome::Succeeded).unwrap();
    let claim = war.state.tasks[&task].claim.clone().unwrap().id;
    // Nothing to do while it is blocked, however long that takes.
    war.pass(3 * DAY_MS);
    war.beat("a", "h", None);
    assert_eq!(code(war.reserve("a", "h")), ErrorCode::NotFound);
    let answer = Command::AnswerQuestion {
        question_id: question,
        body: "The first".into(),
    };
    war.run("alex", answer).unwrap();
    let next = war.begin("a");
    assert_eq!(next.trigger, Trigger::Answered);
    assert_eq!(next.claim_id, Some(claim));
    // A person answered, so this is not a chain of agents.
    assert_eq!((next.parent, next.depth), (None, 0));
}

#[test]
fn only_the_last_blocking_withdrawal_resumes_a_waiting_worker() {
    let mut war = War::ready();
    let task_id = war.task("alex", war.agent("a"));
    let run = war.begin("a");
    let ask = || Command::AskQuestion {
        task_id: task_id.clone(),
        submission_id: None,
        target: None,
        blocking: true,
        body: "Which size?".into(),
    };
    let first = war.run("a", ask()).unwrap().op_id;
    let second = war.run("a", ask()).unwrap().op_id;
    war.finish("a", &run, Outcome::Succeeded).unwrap();
    war.run("will", Command::WithdrawQuestion { question_id: first })
        .unwrap();
    assert!(war.reserve("a", "h").is_err());
    war.run(
        "will",
        Command::WithdrawQuestion {
            question_id: second.clone(),
        },
    )
    .unwrap();
    let next = war.begin("a");
    assert_eq!(next.trigger, Trigger::Unblocked);
    assert_eq!(next.subject_id, second);
    assert!(next.claim_id.is_some());
    assert_eq!(next.claim_id, run.claim_id);
}

#[test]
fn a_session_of_the_owner_is_not_taken_over() {
    let mut war = War::ready();
    let task_id = war.task("alex", None);
    let claim = Command::ClaimTask {
        task_id: task_id.clone(),
        lease_ms: None,
    };
    war.run("a", claim).unwrap();
    let ask = Command::AskQuestion {
        task_id,
        submission_id: None,
        target: None,
        blocking: false,
        body: "Which one?".into(),
    };
    let question_id = war.run("a", ask).unwrap().op_id;
    let body = "The first".into();
    war.run("alex", Command::AnswerQuestion { question_id, body })
        .unwrap();
    assert_eq!(war.only().status, RunStatus::Queued);
    let error = war.reserve("a", "h").unwrap_err();
    assert_eq!(error.message, "somebody is working on it");
}

#[test]
fn reviews_and_requested_changes_go_back_and_forth() {
    let mut war = War::ready();
    let agent = war.agent("a");
    let task = war.task("alex", agent);
    let run = war.begin("a");
    let reviewer = war.agent("x");
    war.submit("a", &task, vec![reviewer]);
    war.finish("a", &run, Outcome::Succeeded).unwrap();
    let review = war.begin("x");
    assert_eq!(review.trigger, Trigger::ReviewRequested);
    // The author's run caused it, and Alex answers for it.
    assert_eq!((&review.root, review.depth), (&run.id, 1));
    assert_eq!(review.accountable, war.member("alex"));
    let submit = Command::SubmitReview {
        review_id: review.subject_id.clone(),
        claim_id: review.claim_id.clone(),
        verdict: Verdict::ChangesRequested,
        body: "Not yet".into(),
    };
    war.run("x", submit).unwrap();
    war.finish("x", &review, Outcome::Succeeded).unwrap();
    let fix = war.begin("a");
    assert_eq!((fix.trigger, fix.depth), (Trigger::ChangesRequested, 2));
    assert_eq!(fix.root, run.id);
}

#[test]
fn agents_cannot_wake_each_other_forever() {
    let mut war = War::ready();
    war.task("alex", war.agent("a"));
    let mut names = ["a", "x"].into_iter().cycle();
    let mut held = None;
    for _ in 0..20 {
        let me = names.next().unwrap();
        let other = if me == "a" { "x" } else { "a" };
        let Ok(run) = war.reserve(me, "h") else {
            held = war.runs().into_iter().find(|r| r.status == RunStatus::Held);
            break;
        };
        let run = war.start(me, &run).unwrap();
        let target = war.agent(other);
        war.task(me, target);
        war.finish(me, &run, Outcome::Succeeded).unwrap();
    }
    let held = held.unwrap();
    assert_eq!(held.depth, MAX_DEPTH + 1);
    // A person may let it go on, as a new chain.
    let owner = if held.operator == fp("a") {
        "will"
    } else {
        "alex"
    };
    let run_id = held.id.clone();
    war.act(owner, Action::RetryRun { run_id }).unwrap();
    let run = war.get(&held.id);
    assert_eq!(
        (run.status, run.depth, &run.root),
        (RunStatus::Queued, 0, &run.id)
    );
}

#[test]
fn budgets_and_slots_are_enforced() {
    let mut war = War::ready();
    let settings = Settings {
        max_concurrent: 4,
        ..every()
    };
    war.configure("will", "a", settings);
    let budget = |max_concurrent, daily_runs, daily_ms| Action::SetPolicy {
        rules: vec![],
        budget: Budget {
            max_concurrent,
            daily_runs,
            daily_ms,
        },
    };
    let agent = war.agent("a");
    for _ in 0..4 {
        war.task("alex", agent.clone());
    }
    war.act("will", budget(1, 100, 30 * MIN)).unwrap();
    let error = war.reserve("a", "h").unwrap_err();
    assert_eq!(
        error.message,
        "the run limit exceeds the owner's entire daily time budget"
    );
    war.act("will", budget(1, 100, DAY_MS)).unwrap();
    war.begin("a");
    assert_eq!(code(war.reserve("a", "h")), ErrorCode::Conflict);
    // What runs may still take its full hour.
    war.act("will", budget(4, 100, 90 * MIN)).unwrap();
    assert_eq!(code(war.reserve("a", "h")), ErrorCode::Conflict);
    war.act("will", budget(4, 2, DAY_MS)).unwrap();
    war.begin("a");
    let error = war.reserve("a", "h").unwrap_err();
    assert_eq!(error.message, "the owner's daily budget is used up");
    war.now += DAY_MS;
    war.tick();
    war.beat("a", "h", None);
    war.begin("a");
}

#[test]
fn urgent_work_goes_first_and_needs_its_repository() {
    let mut war = War::ready();
    let agent = war.agent("a");
    war.task("alex", agent.clone());
    let urgent = war.task("alex", agent);
    let update = Command::UpdateTask {
        task_id: urgent.clone(),
        title: None,
        body: None,
        priority: Some(Priority::Urgent),
    };
    war.run("alex", update).unwrap();
    assert_eq!(war.reserve("a", "h").unwrap().task_id, urgent);

    let mut war = War::ready();
    let rules = vec![Rule {
        project_id: None,
        work_type: None,
        category: None,
        route: pool(),
        repo: Some("acme/app".into()),
    }];
    let budget = big();
    war.act("will", Action::SetPolicy { rules, budget })
        .unwrap();
    let will = war.person("will");
    war.task("alex", will.clone());
    assert!(war.runs().is_empty(), "nobody has the repository");
    let settings = Settings {
        repos: ["acme/app".to_owned()].into(),
        ..every()
    };
    war.configure("will", "b", settings);
    war.task("alex", will);
    assert_eq!(war.only().operator, fp("b"));
    war.reserve("b", "h").unwrap();
    for bad in ["/etc", "../up", "a//b", ""] {
        let settings = Settings {
            repos: [bad.to_owned()].into(),
            ..every()
        };
        let operator = fp("b");
        let action = Action::ConfigureOperator { operator, settings };
        assert_eq!(code(war.act("will", action)), ErrorCode::Invalid);
    }
}

#[test]
fn a_plan_holds_work_back_until_its_dependency_is_done() {
    let mut war = War::new();
    let settings = Settings {
        webhook: Some("grok".into()),
        ..every()
    };
    war.configure("will", "a", settings);
    let first = war.task("will", None);
    let agent = war.agent("a");
    let second = war.task("will", agent);
    assert_eq!(due_wakes(&war.state, war.now).unwrap().len(), 1);
    let plan = crate::strategy::TaskPlan {
        task_id: second,
        investigation: None,
        objective_id: None,
        optional: false,
        role: String::new(),
        depends_on: vec![crate::strategy::Dependency {
            on: crate::strategy::Node::Task(first.clone()),
            optional: false,
        }],
        updated_at: war.now,
    };
    war.state.strategy.put(crate::strategy::Record::Plan(plan));
    let why = waiting(&war.state, &war.only(), war.now).unwrap().unwrap();
    assert!(why.contains("waits for #1"), "{why}");
    assert!(due_wakes(&war.state, war.now).unwrap().is_empty());
    let done = Command::CompleteTask {
        task_id: first,
        note: None,
        force: false,
    };
    war.run("will", done).unwrap();
    assert_eq!(next_tick(&war.state, war.now).unwrap(), Some(war.now));
    assert_eq!(due_wakes(&war.state, war.now).unwrap().len(), 1);
}

#[test]
fn a_group_deploys_several_tasks() {
    let mut war = War::ready();
    let save = Action::SaveGroup {
        group_id: None,
        name: "Backend".into(),
        operators: vec![fp("a"), fp("b"), fp("x")],
    };
    let group = war.act("will", save).unwrap().op_id;
    for _ in 0..3 {
        let task_id = war.task("will", None);
        let to = Deployment::Group(group.clone());
        war.act("will", Action::Deploy { task_id, to }).unwrap();
    }
    let operators: BTreeSet<Id> = war.runs().into_iter().map(|r| r.operator).collect();
    assert_eq!(operators.len(), 3);
    // The usual permissions for assigning still apply.
    let task_id = war.task("will", None);
    let to = Deployment::Operator(fp("a"));
    assert_eq!(
        code(war.act("alex", Action::Deploy { task_id, to })),
        ErrorCode::Forbidden
    );
}

#[test]
fn hosted_agents_are_woken_until_they_come() {
    let mut war = War::new();
    let settings = Settings {
        webhook: Some("grok".into()),
        ..every()
    };
    war.configure("will", "a", settings.clone());
    let agent = war.agent("a");
    war.task("alex", agent.clone());
    war.task("alex", agent);
    // One slot, so one wake-up.
    assert_eq!(due_wakes(&war.state, war.now).unwrap().len(), 1);
    assert_eq!(next_tick(&war.state, war.now).unwrap(), Some(war.now));
    let first = war.wake(false).unwrap();
    let wake = war.get(&first.run_id).wake.unwrap();
    assert!((MIN..=MIN * 5 / 4).contains(&(wake.next_at - war.now)));
    // A failure frees the slot for the other one, but not for long.
    war.now = wake.next_at;
    let second = due_wakes(&war.state, war.now).unwrap().remove(0);
    assert_eq!(
        (second.attempt, &second.delivery_id),
        (2, &first.delivery_id)
    );
    war.wake(true).unwrap();
    // Accepted is not executing, and nobody is woken twice meanwhile.
    assert_eq!(war.get(&first.run_id).status, RunStatus::Queued);
    assert!(due_wakes(&war.state, war.now).unwrap().is_empty());
    let next = war.get(&first.run_id).wake.unwrap().next_at;
    assert_eq!(next_tick(&war.state, war.now).unwrap(), Some(next));
    war.now = next;
    let third = due_wakes(&war.state, war.now).unwrap().remove(0);
    assert_ne!(third.delivery_id, first.delivery_id);

    // A pause withdraws it, and resuming wakes it at once.
    let op = war.op(SYSTEM);
    let started = wake_started(&war.state, &op, &third).unwrap();
    war.commit(started);
    let pause = |paused| Action::PauseOperator {
        operator: fp("a"),
        paused,
        reason: String::new(),
    };
    war.act("will", pause(true)).unwrap();
    assert!(due_wakes(&war.state, war.now).unwrap().is_empty());
    assert_eq!(next_tick(&war.state, war.now).unwrap(), None);
    let op = war.op(SYSTEM);
    let stale = wake_finished(&war.state, &op, &third, true);
    assert_eq!(code(stale), ErrorCode::Conflict);
    war.act("will", pause(false)).unwrap();
    let fourth = due_wakes(&war.state, war.now).unwrap().remove(0);
    assert_eq!(fourth.attempt, 1);
    assert_ne!(fourth.delivery_id, third.delivery_id);

    // The agent comes: from then on its host asks by itself.
    war.host("a", "h", 1).unwrap();
    assert!(due_wakes(&war.state, war.now).unwrap().is_empty());
    war.begin("a");
    assert!(due_wakes(&war.state, war.now).unwrap().is_empty());

    for bad in ["https://example.com", "Grok", ""] {
        let settings = Settings {
            webhook: Some(bad.into()),
            ..settings.clone()
        };
        let operator = fp("a");
        let action = Action::ConfigureOperator { operator, settings };
        assert_eq!(code(war.act("will", action)), ErrorCode::Invalid);
    }
}

#[test]
fn waking_gives_up_after_two_hours() {
    let mut war = War::new();
    let settings = Settings {
        webhook: Some("grok".into()),
        ..every()
    };
    war.configure("will", "a", settings);
    let agent = war.agent("a");
    war.task("alex", agent);
    let begin = war.now;
    let mut requests = 0;
    while let Some(at) = next_tick(&war.state, war.now).unwrap() {
        war.now = war.now.max(at);
        war.wake(false).unwrap();
        requests += 1;
        // A host that comes and goes does not start this over.
        if requests == 3 {
            war.host("a", "h", 1).unwrap();
            war.pass(HOST_TTL_MS);
        }
    }
    assert_eq!(requests, WAKE_ATTEMPTS);
    assert!((60 * MIN..4 * 60 * MIN).contains(&(war.now - begin)));
    let why = waiting(&war.state, &war.only(), war.now + 2 * 60 * MIN).unwrap();
    assert_eq!(why.as_deref(), Some("the hosted agent never came for it"));
}

#[test]
fn history_is_bounded_and_independent_of_order() {
    let mut war = War::ready();
    let agent = war.agent("a");
    war.task("alex", agent);
    let run = war.only();
    let old = |n: usize| Run {
        id: format!("old-{n:04}"),
        status: RunStatus::Succeeded,
        updated_at: n as Millis,
        ..run.clone()
    };
    let (mut one, mut other) = (Board::default(), Board::default());
    one.put(Record::Run(run.clone()));
    for n in 0..RUN_HISTORY + 20 {
        one.put(Record::Run(old(n)));
        other.put(Record::Run(old(RUN_HISTORY + 19 - n)));
    }
    assert_eq!(one.runs.len(), RUN_HISTORY + 1);
    // What waits is never dropped.
    assert!(one.runs.contains_key(&run.id));
    assert!(!one.runs.contains_key("old-0019") && one.runs.contains_key("old-0020"));
    let board: Board = serde_json::from_str(&serde_json::to_string(&one).unwrap()).unwrap();
    assert_eq!(board, one);
}

/// xorshift, so that a failure repeats.
struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) as usize % sides
    }
}

/// Hosts that crash, forget, hurry and pause, against the rules that must hold
/// whatever they do.
#[test]
fn random_histories_never_execute_twice() {
    let mut finished = 0;
    let mut seen = BTreeSet::new();
    for seed in 1..=40 {
        let mut dice = Dice(0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seed));
        let mut war = War::ready();
        war.host("a", "h2", 1).unwrap();
        war.route("will", None, pool());
        let hosts = [("a", "h"), ("a", "h2"), ("b", "h"), ("x", "h")];
        for _ in 0..250 {
            let (agent, host) = hosts[dice.roll(hosts.len())];
            let mine: Vec<Run> = war
                .runs()
                .into_iter()
                .filter(|r| r.operator == fp(agent) && r.reservation.is_some())
                .filter(|r| r.reservation.as_ref().unwrap().host_id == host)
                .filter(|r| r.status.is_active() || r.status == RunStatus::Lost)
                .collect();
            let run = (!mine.is_empty()).then(|| mine[dice.roll(mine.len())].clone());
            // Refusals are fine. Wrong states are not.
            match (dice.roll(14), run) {
                (0, _) => {
                    let to = [war.person("will"), war.agent("a"), war.agent("x")];
                    war.task("alex", to[dice.roll(3)].clone());
                }
                (1, Some(run)) => {
                    let to = war.agent(if agent == "x" { "a" } else { "x" });
                    let task = &war.state.tasks[&run.task_id];
                    let holds = task.claim.as_ref().map(|c| &c.id) == run.claim_id.as_ref();
                    if holds && !task.status.is_closed() && run.trigger == Trigger::Assigned {
                        war.submit(agent, &run.task_id, vec![to]);
                    }
                }
                (2, _) if !war.state.tasks.is_empty() => {
                    let n = dice.roll(war.state.tasks.len());
                    let task_id = war.state.tasks.keys().nth(n).unwrap().clone();
                    let assignee = war.agent(["a", "b", "x"][dice.roll(3)]);
                    let _ = war.run("alex", Command::AssignTask { task_id, assignee });
                }
                (3, _) => {
                    let paused = dice.roll(5) == 0;
                    let reason = String::new();
                    war.act("will", Action::EmergencyPause { paused, reason })
                        .unwrap();
                }
                (4..=6, _) => drop(war.reserve(agent, host)),
                (7 | 8, Some(run)) => drop(war.start(agent, &run)),
                (9 | 10, Some(run)) => {
                    let outcomes = [Outcome::Succeeded, Outcome::Failed, Outcome::Stopped];
                    let done = war.finish(agent, &run, outcomes[dice.roll(3)]);
                    finished += usize::from(done.is_ok());
                }
                (11, run) => drop(war.beat(agent, host, run.as_ref())),
                (12, _) => war.pass(dice.roll(200_000) as Millis),
                _ => {}
            }
            check(&war);
        }
        // Left alone, time brings everything to rest.
        let mut steps = 0;
        while let Some(at) = next_tick(&war.state, war.now).unwrap() {
            war.now = war.now.max(at);
            war.tick();
            check(&war);
            steps += 1;
            assert!(steps < 200, "seed {seed} never rests");
        }
        assert!(!war.runs().iter().any(|r| r.status.is_active()));
        seen.extend(war.runs().iter().map(|r| format!("{:?}", r.status)));
    }
    assert!(finished > 100, "only {finished} runs finished");
    for status in ["Succeeded", "Failed", "Cancelled", "Lost"] {
        assert!(seen.contains(status), "no run was {status}");
    }
}

fn check(war: &War) {
    let board = &war.state.ops;
    let active = || board.runs.values().filter(|r| r.status.is_active());
    let mut fences = BTreeSet::new();
    let mut claims = BTreeSet::new();
    for run in active() {
        let lease = run.reservation.as_ref().unwrap();
        assert!(fences.insert(&lease.id), "one reservation, one run");
        assert!(run.claim_id.is_none() || claims.insert(&run.claim_id));
        assert_eq!(
            lease.started_at.is_some(),
            run.status != RunStatus::Reserved
        );
        assert!(lease.deadline().is_none_or(|at| lease.expires_at <= at));
        let same = |r: &&Run| r.task_id == run.task_id && r.operator == run.operator;
        assert_eq!(
            active().filter(same).count(),
            1,
            "one run per agent and task"
        );
        assert_eq!(board.operators[&run.operator].member_id, run.accountable);
        let work = |r: &&Run| r.task_id == run.task_id && r.trigger.category() == Category::Work;
        assert!(active().filter(work).count() <= 1, "one worker per task");
        // Nobody else executes on a claim that is still held.
        let task = &war.state.tasks[&run.task_id];
        if let Some(claim) = &task.claim
            && run.status == RunStatus::Running
            && run.trigger == Trigger::Assigned
            && run.claim_id.as_ref() != Some(&claim.id)
        {
            assert_eq!(claim.holder.identity_id, run.operator);
        }
    }
    for operator in board.operators.values() {
        let n = active().filter(|r| r.operator == operator.id).count();
        assert!(n <= operator.settings.max_concurrent as usize);
    }
    for run in board.runs.values() {
        assert_eq!(run.finished_at.is_some(), !run.status.is_live());
        if run.status == RunStatus::Queued {
            assert!(run.reservation.is_none() && run.claim_id.is_none() && run.stop.is_none());
            assert!(!war.state.tasks[&run.task_id].status.is_closed());
        }
        if run.status == RunStatus::Cancelled {
            assert!(run.stop.as_ref().unwrap().confirmed_at.is_some());
        }
    }
}

#[test]
fn independent_assignments_reserve_and_publish_only_after_all_report() {
    use crate::strategy::{Action as S, FindingDraft, InvestigationDraft, InvestigationStatus};
    let strategy = |action| Command::Strategy(Box::new(action));
    let mut war = War::new();
    let agents = ["a", "x"].map(|name| war.agent(name).unwrap());
    let id = war
        .run(
            "will",
            strategy(S::OpenInvestigation(InvestigationDraft {
                title: "Compare two sources".into(),
                question: "Which segment did the logs omit?".into(),
                participants: agents.to_vec(),
                concealed: true,
                ..Default::default()
            })),
        )
        .unwrap()
        .op_id;
    let deploy = |idx: usize| {
        strategy(S::DeployInvestigator {
            investigation_id: id.clone(),
            participant: agents[idx].clone(),
        })
    };
    let report = |words: &str| {
        strategy(S::SubmitFinding {
            investigation_id: id.clone(),
            finding: FindingDraft {
                conclusion: words.into(),
                ..Default::default()
            },
        })
    };
    // Opening the investigation alone never launches work. No stray task
    // survives a deployment that cannot route.
    assert!(war.run("will", deploy(0)).is_err());
    assert!(war.state.tasks.is_empty());
    for (owner, agent) in [("will", "a"), ("alex", "x")] {
        war.configure(owner, agent, every());
        war.host(agent, "h", 1).unwrap();
    }
    assert!(war.run("a", deploy(1)).is_err());
    let first = war.run("will", deploy(0)).unwrap().op_id;
    assert!(war.run("will", deploy(0)).is_err());
    let second = war.run("will", deploy(1)).unwrap().op_id;
    assert_eq!(war.runs().len(), 2);
    assert_eq!(war.state.tasks.len(), 2);
    let conflict = war.run("a", report("early")).unwrap_err();
    assert_eq!(conflict.code, ErrorCode::ClaimLost);
    let a = war.begin("a");
    let x = war.begin("x");
    assert_eq!(a.task_id, first);
    assert_eq!(x.task_id, second);
    for command in [
        Command::AddComment {
            task_id: first.clone(),
            body: "public".into(),
        },
        Command::CompleteTask {
            task_id: first.clone(),
            note: None,
            force: true,
        },
        Command::AssignTask {
            task_id: first.clone(),
            assignee: Some(agents[1].clone()),
        },
        strategy(S::ExcuseParticipant {
            investigation_id: id.clone(),
            participant: agents[0].clone(),
        }),
        strategy(S::CancelInvestigation {
            investigation_id: id.clone(),
            reason: "later".into(),
        }),
    ] {
        assert!(war.run("will", command).is_err());
    }
    let event = war.run("a", report("missing Sundays")).unwrap();
    assert!(
        !serde_json::to_string(&event)
            .unwrap()
            .contains("missing Sundays")
    );
    assert_eq!(war.replica.tasks[&first].status, TaskStatus::Done);
    assert!(war.replica.strategy.investigations[&id].findings.is_empty());
    war.finish("a", &a, Outcome::Succeeded).unwrap();
    war.run("a", report("missing Mondays")).unwrap();
    assert!(war.replica.strategy.investigations[&id].findings.is_empty());
    war.run("x", report("outage")).unwrap();
    war.finish("x", &x, Outcome::Succeeded).unwrap();
    let i = &war.replica.strategy.investigations[&id];
    assert_eq!(i.status, InvestigationStatus::Comparing);
    assert_eq!(i.findings.len(), 2);
    assert_eq!(i.findings[0].content.conclusion, "missing Mondays");
    assert_eq!(war.replica.tasks[&second].status, TaskStatus::Done);
    assert_eq!(war.replica.strategy, war.state.strategy);
    assert!(
        war.run("will", Command::ReopenTask { task_id: first })
            .is_err()
    );
}

#[test]
fn one_shot_hosts_do_not_suppress_the_next_delivery() {
    let mut war = War::new();
    war.configure(
        "will",
        "a",
        Settings {
            webhook: Some("routine".into()),
            ..every()
        },
    );
    let agent = war.agent("a");
    war.task("will", agent.clone());
    let delivered = war.wake(true).unwrap();
    war.act(
        "a",
        Action::RegisterHost {
            host_id: "h".into(),
            label: "routine".into(),
            platform: "cloud".into(),
            adapter: "grok".into(),
            model: None,
            on_demand: true,
            capacity: 1,
            categories: Category::all(),
            repos: BTreeSet::new(),
        },
    )
    .unwrap();
    let run = war.begin("a");
    assert_eq!(run.id, delivered.run_id);
    let next = war.task("will", agent);
    assert!(due_wakes(&war.state, war.now).unwrap().is_empty());
    war.finish("a", &run, Outcome::Succeeded).unwrap();
    let state = &war.state;
    assert_eq!(
        state
            .ops
            .operator_state(&state.identities[&fp("a")], war.now),
        OperatorState::OnDemand
    );
    let ready = due_wakes(state, war.now).unwrap();
    assert_eq!(ready.len(), 1);
    assert_eq!(state.ops.runs[&ready[0].run_id].task_id, next);
    // A real listener, on the other hand, suppresses redundant delivery.
    war.host("a", "computer", 1).unwrap();
    assert!(due_wakes(&war.state, war.now).unwrap().is_empty());
}

#[test]
fn a_review_only_listener_does_not_delay_failover_for_work() {
    let mut war = War::new();
    war.configure(
        "will",
        "a",
        Settings {
            webhook: Some("backup".into()),
            ..every()
        },
    );
    war.restrict_host("a", "computer", 1, [Category::Work].into())
        .unwrap();
    let silent = war.now + HOST_TTL_MS;
    war.now += MIN;
    war.restrict_host("a", "other", 1, [Category::Review].into())
        .unwrap();
    war.task("will", war.agent("a"));
    assert_eq!(next_tick(&war.state, war.now).unwrap(), Some(silent));
    war.now = silent;
    assert_eq!(due_wakes(&war.state, war.now).unwrap().len(), 1);
}
