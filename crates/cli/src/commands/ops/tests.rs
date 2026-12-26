use super::*;
use crate::args::Cli;
use clap::Parser;
use war_core::ops::{Lease, Outcome, Reservation, Trigger};

const HOUR: Millis = 3_600_000;

fn identity(id: &str, member: &str, label: &str) -> Identity {
    Identity {
        public: PublicIdentity {
            id: id.into(),
            algorithm: Algorithm::Ed25519,
            public_key: String::new(),
        },
        member_id: member.into(),
        kind: ActorKind::Agent,
        label: label.into(),
        capabilities: [Capability::Work].into(),
        authorized_by: member.into(),
        created_at: 0,
        expires_at: None,
        revoked_at: None,
    }
}

fn people() -> People {
    let member = |id: &str, name: &str| Member {
        id: id.into(),
        name: name.into(),
        role: Role::Member,
        joined_at: 0,
        revoked_at: None,
    };
    People {
        me: me(),
        members: vec![member("m1", "Will"), member("m2", "Alex")],
        identities: vec![
            identity("a1", "m1", "codex"),
            identity("a2", "m2", "codex"),
            identity("a3", "m2", "scout"),
            identity("a4", "m1", "twin"),
            identity("a5", "m1", "twin"),
        ],
    }
}

fn me() -> Actor {
    Actor {
        member_id: "m1".into(),
        identity_id: "d1".into(),
        kind: ActorKind::Human,
    }
}

fn a_run(id: &str, number: i64, status: RunStatus) -> Run {
    Run {
        id: id.into(),
        accountable: "m1".into(),
        target: Target::member("m1"),
        operator: "a1".into(),
        trigger: Trigger::Assigned,
        task_id: format!("t{number}"),
        task_number: number,
        subject_id: format!("t{number}"),
        project_id: None,
        work_type: None,
        priority: Priority::Normal,
        requested_by: me(),
        parent: None,
        root: id.into(),
        depth: 0,
        status,
        attempts: 0,
        not_before: 0,
        reservation: None,
        claim_id: None,
        stop: None,
        wake: None,
        wakes: 0,
        outcome: None,
        exit_code: None,
        note: String::new(),
        created_at: 0,
        updated_at: 0,
        finished_at: None,
    }
}

fn board_of(runs: impl IntoIterator<Item = Run>) -> Board {
    let mut board = Board::default();
    runs.into_iter().for_each(|r| board.put(Record::Run(r)));
    board
}

fn permit(args: &str) -> std::result::Result<Permit, clap::Error> {
    let line = format!("war agent capabilities codex {args}");
    match Cli::try_parse_from(line.split_whitespace())?.command {
        Some(crate::args::Cmd::Agent(crate::args::AgentCmd::Ops(AgentCmd::Capabilities {
            change,
            ..
        }))) => Ok(change),
        _ => panic!("{line}"),
    }
}

#[test]
fn every_listed_name_exists_on_the_wire() {
    fn all<T: DeserializeOwned>(names: &[&str]) {
        for name in names {
            let wire = json!(name.replace('-', "_"));
            assert!(serde_json::from_value::<T>(wire).is_ok(), "{name}");
        }
    }
    all::<Category>(CATEGORIES);
    all::<RunStatus>(STATUSES);
    all::<Outcome>(&["succeeded", "failed", "rejected", "timed-out", "stopped"]);
}

#[test]
fn the_documented_commands_parse() {
    for line in include_str!("../../../../../docs/v2-ops.md").lines() {
        let Some(command) = line.strip_prefix("$ ") else {
            continue;
        };
        // Up to a comment or a pipe: these examples quote nothing.
        let end = command.find([';', '|', '<', '#']).unwrap_or(command.len());
        let words = command[..end].split_whitespace();
        if let Err(e) = Cli::try_parse_from(words) {
            panic!("{command}\n{e}");
        }
    }
}

#[test]
fn ambiguous_or_incomplete_commands_are_refused() {
    for line in [
        "deploy 12",
        "deploy --to codex",
        "deploy 12 --to codex --group all",
        "agent pause",
        "agent pause codex --all",
        "agent capabilities --enable",
        "agent capabilities codex --enable --disable",
        "agent capabilities codex --max-concurrent 17",
        "agent capabilities codex --category everything",
        "agent capabilities codex --project A --any-project",
        "routing budget",
        "routing set sometimes",
        "routing set manual --work-type Engineering",
        "create x --work-type a_b",
        "assign 1 me --work-type research --no-work-type",
        "agent host finish r1 x1",
        "agent host heartbeat h1 --running r1",
    ] {
        let words = std::iter::once("war").chain(line.split_whitespace());
        assert!(Cli::try_parse_from(words).is_err(), "{line}");
    }
}

#[test]
fn limits_never_opt_an_agent_in() {
    let limits = permit("--max-concurrent 3 --max-run 45m --category work,review").unwrap();
    let s = limits.apply(Settings::default(), vec![]);
    assert!(!s.enabled);
    assert_eq!((s.max_concurrent, s.max_run_ms), (3, 45 * 60_000));
    assert_eq!(s.categories, [Category::Work, Category::Review].into());

    let on = permit("--enable --repo acme/app --webhook hosted").unwrap();
    let on = on.apply(s, vec!["p1".into()]);
    assert!(on.enabled);
    assert_eq!(on.max_concurrent, 3, "what is not given stays");
    assert_eq!(on.projects, ["p1".to_owned()].into());

    let kept = permit("--max-concurrent 1")
        .unwrap()
        .apply(on.clone(), vec![]);
    assert!(kept.enabled);
    assert_eq!(kept.projects, on.projects, "a restriction is not dropped");
    assert_eq!(
        (kept.repos, kept.webhook),
        (on.repos.clone(), on.webhook.clone())
    );

    let off = permit("--disable --any-project --no-repos --no-webhook").unwrap();
    let off = off.apply(on, vec![]);
    assert!(!off.enabled && off.projects.is_empty() && off.repos.is_empty());
    assert_eq!(off.webhook, None);
}

#[test]
fn an_owner_command_never_reaches_a_foreign_agent() {
    let p = people();
    let own = |who| own_agent(&p, who).map(|i| i.public.id).map_err(|e| e.code);
    assert_eq!(own("codex"), Ok("a1".into()), "Alex has one as well");
    assert_eq!(own("twin"), Err(Code::Usage));
    assert_eq!(own("a5"), Ok("a5".into()));
    assert_eq!(own("scout"), Err(Code::Denied));
    assert_eq!(own("Alex/codex"), Err(Code::Denied));
    assert_eq!(own("nobody"), Err(Code::NotFound));
}

#[test]
fn a_task_number_means_one_run_or_none() {
    let board = board_of([
        a_run("r1", 12, RunStatus::Failed),
        a_run("r2", 12, RunStatus::Running),
        a_run("r3", 7, RunStatus::Queued),
        a_run("r4", 7, RunStatus::Held),
    ]);
    let find = |who| {
        find_run(&board, who, unfinished, "to cancel")
            .map(|r| r.id.as_str())
            .map_err(|e| e.code)
    };
    assert_eq!(find("12"), Ok("r2"));
    assert_eq!(find("#12"), Ok("r2"));
    assert_eq!(find("7"), Err(Code::Usage));
    assert_eq!(find("8"), Err(Code::NotFound));
    assert_eq!(
        find("r1"),
        Ok("r1"),
        "the server explains what is wrong with an exact run"
    );
    assert_eq!(find("r9"), Err(Code::NotFound));
}

#[test]
fn groups_are_found_by_name_unless_retired() {
    let group = |id: &str, name: &str, operators: &[&str]| {
        Record::Group(Group {
            id: id.into(),
            name: name.into(),
            operators: operators.iter().map(|o| o.to_string()).collect(),
            created_by: me(),
            updated_at: 0,
        })
    };
    let mut board = Board::default();
    board.put(group("g1", "Web", &["a1"]));
    board.put(group("g2", "web", &[]));
    board.put(group("g3", "Ops", &["a1"]));
    board.put(group("g4", "ops", &["a2"]));
    let find = |who| {
        find_group(&board, who)
            .map(|g| g.id.as_str())
            .map_err(|e| e.code)
    };
    assert_eq!(find("WEB"), Ok("g1"));
    assert_eq!(find("g2"), Ok("g2"));
    assert_eq!(find("ops"), Err(Code::Usage));
    assert_eq!(find("api"), Err(Code::NotFound));
}

#[test]
fn several_tasks_get_operations_that_can_be_repeated() {
    let base = "0199f0c0-0000-7000-8000-000000000001";
    assert_eq!(task_op_id(base, 12, false).unwrap(), base);
    let id = task_op_id(base, 12, true).unwrap();
    assert_eq!(id, task_op_id(base, 12, true).unwrap());
    assert_ne!(id, task_op_id(base, 13, true).unwrap());
    assert!(is_valid_op_id(&task_op_id(base, 99_999_999, true).unwrap()));
    assert_eq!(
        task_op_id(&"x".repeat(48), 1, true).unwrap_err().code,
        Code::Usage
    );

    let failed = Error::new(Code::UnknownOutcome, "not confirmed");
    let e = partial(failed, 13, base.into(), vec![12]);
    assert_eq!(
        e.op_id.as_deref(),
        Some(base),
        "the ID for the whole command"
    );
    assert!(e.retryable && e.message.contains("#12") && e.message.starts_with("#13"));
}

#[test]
fn a_rule_replaces_only_its_own_scope() {
    let rule = |project: Option<&str>, category, route| Rule {
        project_id: project.map(Into::into),
        work_type: None,
        category,
        route,
        repo: None,
    };
    let mut rules = vec![];
    set_rule(&mut rules, rule(None, None, Route::Manual));
    set_rule(&mut rules, rule(Some("p1"), None, Route::HumanOnly));
    let fixed = make_route(RouteArg::Fixed, vec!["a1".into()]).unwrap();
    set_rule(&mut rules, rule(None, None, fixed.clone()));
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].route, fixed);
    assert_eq!(rules[1].route, Route::HumanOnly);
    let mut typed = rule(None, None, Route::HumanOnly);
    typed.work_type = Some("commercial".into());
    set_rule(&mut rules, typed.clone());
    set_rule(&mut rules, typed);
    assert_eq!(rules.len(), 3, "a type has a rule of its own");

    let agents = |n: usize| vec!["a".to_owned(); n];
    for (route, n) in [
        (RouteArg::HumanOnly, 1),
        (RouteArg::Manual, 1),
        (RouteArg::Fixed, 0),
        (RouteArg::Fixed, 2),
        (RouteArg::Pool, 0),
        (RouteArg::Fallback, 0),
    ] {
        assert!(make_route(route, agents(n)).is_err(), "{route:?} {n}");
    }
}

#[test]
fn a_routing_document_is_strict_and_accepts_its_own_output() {
    let plan = read_plan(
        r#"{"rules": [{"project": "Site", "category": "review", "route": {"fallback": {"operators": ["codex"]}}},
            {"route": "human_only"}]}"#,
    )
    .unwrap();
    assert!(plan.budget.is_none());
    let route = with_agents(plan.rules[0].route.clone(), |who| {
        Ok(own_agent(&people(), who)?.public.id)
    });
    assert_eq!(
        route.unwrap(),
        Route::Fallback {
            operators: vec!["a1".into()]
        }
    );
    for bad in [
        r#"{"rules": [{"categry": "review", "route": "manual"}]}"#,
        r#"{"rules": [{"route": "anything"}]}"#,
        r#"{"rules": [], "budgets": {}}"#,
        r#"{"rules": [], "budget": {"daily_runs": 5}}"#,
        "{}",
    ] {
        assert_eq!(
            read_plan(bad).err().map(|e| e.code),
            Some(Code::Usage),
            "{bad}"
        );
    }

    let p = people();
    let v = View {
        people: &p,
        board: Board::default(),
        projects: BTreeMap::new(),
        now: 0,
    };
    let shown = v.routing_json("m1");
    let again = json!({ "rules": shown["rules"], "budget": shown["budget"] });
    assert_eq!(
        read_plan(&again.to_string()).unwrap().budget,
        Some(Budget::default())
    );
}

#[test]
fn a_host_keeps_only_what_it_still_holds() {
    let mut run = a_run("r1", 1, RunStatus::Running);
    run.reservation = Some(Reservation {
        id: "x1".into(),
        host_id: "h1".into(),
        reserved_at: 0,
        expires_at: 100,
        max_run_ms: HOUR,
        started_at: Some(0),
    });
    let held = host::lease("r1:x1").unwrap();
    let keeps = |run: &Run, host: &str, lease: &Lease, now| {
        host::keeps(&board_of([run.clone()]), host, lease, now)
    };
    assert!(keeps(&run, "h1", &held, 99));
    assert!(!keeps(&run, "h1", &held, 100), "the lease ended");
    assert!(!keeps(&run, "h2", &held, 99));
    assert!(!keeps(&run, "h1", &host::lease("r1:x2").unwrap(), 99));
    assert!(!keeps(&run, "h1", &host::lease("r2:x1").unwrap(), 99));
    run.status = RunStatus::Stopping;
    assert!(!keeps(&run, "h1", &held, 99), "a stop was requested");
}

#[test]
fn output_does_not_claim_more_than_is_known() {
    let p = people();
    let mut lost = a_run("r1", 3, RunStatus::Lost);
    lost.note = "x\nforged row".into();
    let mut board = board_of([lost, a_run("r2", 4, RunStatus::Stopping)]);
    let settings = Settings {
        enabled: true,
        max_run_ms: 9 * HOUR,
        categories: [Category::Work, Category::Review].into(),
        ..Settings::default()
    };
    board.put(Record::Operator(war_core::ops::Operator {
        id: "a1".into(),
        member_id: "m1".into(),
        settings,
        paused: None,
        configured_by: me(),
        configured_at: 0,
    }));
    let v = View {
        people: &p,
        board,
        projects: BTreeMap::new(),
        now: 0,
    };
    let all: Vec<&Run> = v.board.runs.values().collect();
    let table = v.runs(&all);
    assert!(
        table.contains("lost, may have run") && table.contains("not confirmed"),
        "{table}"
    );
    assert_eq!(table.lines().count(), 3, "{table}");

    let problems = v.problems().join("\n");
    for expected in [
        "#3: lost on Will/codex",
        "review capability",
        "daily budget of 8h",
        "confirmed a stop",
    ] {
        assert!(problems.contains(expected), "{expected}: {problems}");
    }
    assert!(v.routing("m1").contains("(default)"));
    assert_eq!(
        [view::span(0), view::span(90_000), view::span(HOUR)],
        ["0h", "90s", "1h"]
    );
}
