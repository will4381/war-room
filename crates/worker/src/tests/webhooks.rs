//! Which destinations are trusted, and what the alarm does with wake-ups. The rules for runs have their own
//! tests in `war-core`. No request is sent: the tests play the runtime.

use super::*;
use crate::webhook::{BATCH, Bindings, Delivery, Rung};

const TOKEN: &str = "test-token-0123456789";
const URL: &str = "https://hooks.example.com/routine/1?x=y";

fn entry(agent: &str, member: &str, url: &str) -> serde_json::Value {
    serde_json::json!([{
        "workspace": WORKSPACE, "member": member, "agent": agent,
        "alias": "grok", "url": url, "token": TOKEN,
    }])
}

fn refusal(secret: &str, local: bool) -> &'static str {
    match Bindings::parse(secret, local) {
        Ok(_) => panic!("accepted {secret}"),
        Err(problem) => problem,
    }
}

#[test]
fn only_exact_public_https_destinations_are_trusted() {
    let key = agent().public().id.clone();
    let with = |url: &str| entry(&key, "member-1", url).to_string();
    for url in [
        URL,
        "https://a.b.example",
        "https://xn--bcher-kva.example/a_b/%20",
    ] {
        assert!(Bindings::parse(&with(url), false).is_ok(), "{url}");
    }
    for url in [
        "http://hooks.example.com/",
        "HTTPS://hooks.example.com/",
        "https://",
        "https:///x",
        "https://localhost/",
        "https://metadata.internal/",
        "https://printer.local/",
        "https://127.0.0.1/",
        "https://2130706433/",
        "https://0x7f.0x1/",
        "https://1.2.3.0x4/",
        "https://[::1]/",
        "https://example.com./",
        "https://example.com:8443/",
        "https://hooks.example.com@evil.example/",
        "https://hooks.example.com\\@evil.example/",
        "https://hooks.example.com?x",
        "https://hooks.example.com/#x",
        "https://hooks.example.com/a b",
        "https://hooks.example.com/\n",
        "https://Hooks.example.com/",
        "https://exämple.com/",
        "file:///etc/passwd",
        "http://127.0.0.1:9/hook",
    ] {
        let problem = refusal(&with(url), false);
        assert!(problem.contains("not public HTTPS"), "{url}: {problem}");
    }
    // A mock on this computer, and only in local runs.
    assert!(Bindings::parse(&with("http://127.0.0.1:9/hook"), true).is_ok());
    for url in [
        "http://127.0.0.1/",
        "http://127.0.0.1:0/",
        "http://127.0.0.1:9@evil.example/",
        "http://10.0.0.1:9/",
        "http://localhost:9/",
    ] {
        refusal(&with(url), true);
    }
}

#[test]
fn a_mistake_in_the_secret_disables_it_and_is_not_quoted() {
    let key = agent().public().id.clone();
    let good = entry(&key, "member-1", URL);
    assert!(Bindings::parse(" ", false).is_ok());
    assert!(Bindings::parse(&good.to_string(), false).is_ok());

    let mut twice = good.clone();
    let copy = twice[0].clone();
    twice.as_array_mut().unwrap().push(copy);
    let mut secrets = vec![twice, serde_json::json!({}), serde_json::json!([{}])];
    for (field, value) in [
        ("token", "short"),
        ("token", "with a space and enough length"),
        ("token", "line\r\nbreak: injected-header"),
        ("agent", "not-a-fingerprint"),
        ("alias", "Grok!"),
        ("workspace", ""),
        ("surprise", "field"),
    ] {
        let mut bad = good.clone();
        // The good entry does not survive beside it.
        bad.as_array_mut().unwrap().push(good[0].clone());
        bad[1]["alias"] = "other".into();
        bad[1][field] = value.into();
        secrets.push(bad);
    }
    for secret in secrets {
        let problem = refusal(&secret.to_string(), false);
        assert!(!problem.contains(TOKEN) && !problem.contains("example"));
    }
    refusal(&format!("[{}]", " ".repeat(6000)), false);
}

/// A person whose hosted agent is bound to the destination, with one task for it.
struct Hosted {
    world: World,
    owner: Peer,
    agent: Id,
    bindings: Bindings,
    task: Id,
}

impl Hosted {
    fn new() -> Self {
        let world = World::new();
        let mut owner = world.found();
        let agent = owner.delegate(None).public().id.clone();
        let member = owner.actor().member_id;
        let secret = entry(&agent, &member, URL).to_string();
        let mut hosted = Self {
            bindings: Bindings::parse(&secret, false).ok().unwrap(),
            task: String::new(),
            world,
            owner,
            agent,
        };
        hosted.opt_in();
        hosted.task = hosted.assign("SECRET PLAN");
        hosted
    }
    fn opt_in(&mut self) {
        let settings = ops::Settings {
            enabled: true,
            webhook: Some("grok".into()),
            max_concurrent: BATCH as u32 + 1,
            ..Default::default()
        };
        let operator = self.agent.clone();
        self.ops(ops::Action::ConfigureOperator { operator, settings });
    }
    fn ops(&mut self, action: ops::Action) {
        self.owner.run(Command::Ops(Box::new(action))).unwrap();
    }
    fn assign(&mut self, title: &str) -> Id {
        let target = Target {
            member_id: self.owner.actor().member_id,
            identity_id: Some(self.agent.clone()),
        };
        self.owner
            .run(new_task(title, "SECRET BODY", Some(target)))
            .unwrap()
            .op_id
    }
    /// The alarm rings when it was set to, and not before.
    fn ring(&self) -> Rung {
        let at = self.world.server().next_alarm().unwrap();
        let at = at.expect("an alarm");
        self.world.0.now.set(self.world.now().max(at));
        self.world.server().ring(&self.bindings)
    }
    /// Rings until something is to be sent.
    fn next(&self) -> Option<Delivery> {
        for _ in 0..50 {
            self.world.server().next_alarm().unwrap()?;
            let mut rung = self.ring();
            assert!(!rung.pause, "an alarm without progress");
            if let Some(delivery) = rung.deliveries.pop() {
                assert!(rung.deliveries.is_empty());
                return Some(delivery);
            }
        }
        panic!("the alarm never ends");
    }
    fn activity(&self) -> i64 {
        self.world.count("activity")
    }
}

#[test]
fn a_wake_up_says_only_that_there_is_work() {
    let mut hosted = Hosted::new();
    let delivery = hosted.next().unwrap();
    assert_eq!(delivery.destination.url, URL);
    assert_eq!(
        delivery.destination.authorization,
        format!("Bearer {TOKEN}")
    );
    let body: serde_json::Value = serde_json::from_str(&delivery.body).unwrap();
    let mut fields: Vec<_> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort();
    let expected = [
        "agent_id",
        "delivery_id",
        "run_id",
        "type",
        "version",
        "workspace_id",
    ];
    assert_eq!(fields, expected);
    assert_eq!(body["agent_id"], *hosted.agent);
    assert_eq!(body["workspace_id"], WORKSPACE);
    assert!(!delivery.body.contains("SECRET"));

    hosted.world.server().answered(&delivery, Some(200));
    // Everybody follows without a gap, and nobody ever sees the destination.
    hosted.owner.read();
    assert_eq!(hosted.owner.state.seq, hosted.activity());
    let everything = format!("{:?}", hosted.owner.state);
    assert!(!everything.contains(TOKEN) && !everything.contains("hooks.example"));
    // It was only told. The task is still open.
    assert_eq!(
        hosted.owner.state.tasks[&hosted.task].status,
        TaskStatus::Open
    );
}

#[test]
fn attempts_are_bounded_and_repeat_the_same_delivery() {
    // Refused, redirected, or never answered because the object stopped.
    for status in [
        Some(Some(500)),
        Some(Some(307)),
        Some(Some(202)),
        Some(None),
        None,
    ] {
        let hosted = Hosted::new();
        let first = hosted.next().unwrap();
        let (mut attempts, mut at) = (1, hosted.world.now());
        let mut last = Some(first);
        let body = last.as_ref().unwrap().body.clone();
        while let Some(delivery) = last {
            assert_eq!(delivery.body, body);
            // While it is under way, the alarm does not send it again.
            let before = hosted.world.server().next_alarm().unwrap();
            assert!(before.is_none_or(|next| next > hosted.world.now()));
            if let Some(status) = status {
                hosted.world.server().answered(&delivery, status);
            }
            last = hosted.next();
            if last.is_some() {
                assert!(hosted.world.now() > at, "attempts without a pause");
                at = hosted.world.now();
                attempts += 1;
            }
        }
        assert_eq!(attempts, ops::WAKE_ATTEMPTS, "{status:?}");
    }
}

#[test]
fn a_late_answer_changes_nothing() {
    let hosted = Hosted::new();
    let late = hosted.next().unwrap();
    let current = hosted.next().unwrap();
    let before = hosted.activity();
    hosted.world.server().answered(&late, Some(200));
    assert_eq!(hosted.activity(), before);
    hosted.world.server().answered(&current, Some(200));
    assert_eq!(hosted.activity(), before + 1);
    hosted.world.server().answered(&current, Some(200));
    assert_eq!(hosted.activity(), before + 1);
}

#[test]
fn nobody_is_woken_without_authority() {
    type Change = fn(&mut Hosted);
    let changes: [Change; 5] = [
        |h| {
            let identity_id = h.agent.clone();
            h.owner
                .run(Command::RevokeIdentity { identity_id })
                .unwrap();
        },
        |h| {
            let (operator, reason) = (h.agent.clone(), String::new());
            h.ops(ops::Action::PauseOperator {
                operator,
                paused: true,
                reason,
            });
        },
        |h| {
            let reason = String::new();
            h.ops(ops::Action::EmergencyPause {
                paused: true,
                reason,
            });
        },
        |h| {
            let (operator, settings) = (h.agent.clone(), ops::Settings::default());
            h.ops(ops::Action::ConfigureOperator { operator, settings });
        },
        |h| {
            let (task_id, note) = (h.task.clone(), None);
            h.owner.run(Command::CancelTask { task_id, note }).unwrap();
        },
    ];
    for (n, change) in changes.iter().enumerate() {
        // Before the first attempt, and between two.
        for tried in [false, true] {
            let mut hosted = Hosted::new();
            if tried {
                let delivery = hosted.next().unwrap();
                hosted.world.server().answered(&delivery, Some(503));
            }
            change(&mut hosted);
            hosted.world.wait(DAY);
            let rung = hosted.world.server().ring(&hosted.bindings);
            assert!(rung.deliveries.is_empty(), "change {n}, tried: {tried}");
        }
    }
}

#[test]
fn a_binding_counts_for_one_workspace_owner_key_and_alias() {
    for field in ["workspace", "member", "agent", "alias"] {
        let mut hosted = Hosted::new();
        let member = hosted.owner.actor().member_id;
        let mut secret = entry(&hosted.agent, &member, URL);
        secret[0][field] = agent().public().id[..32]
            .to_lowercase()
            .replace('_', "-")
            .into();
        if field == "agent" {
            secret[0][field] = agent().public().id.clone().into();
        }
        hosted.bindings = Bindings::parse(&secret.to_string(), false).ok().unwrap();
        let rung = hosted.world.server().ring(&hosted.bindings);
        assert!(rung.deliveries.is_empty(), "wrong {field}");
        assert!(!rung.pause);
        // It is tried again later, not at once.
        let next = hosted.world.server().next_alarm().unwrap();
        assert!(next.is_none_or(|at| at > hosted.world.now()));
    }
}

#[test]
fn one_alarm_starts_a_few_and_the_next_one_the_rest() {
    let mut hosted = Hosted::new();
    for n in 0..BATCH {
        hosted.assign(&format!("another {n}"));
    }
    let first = hosted.ring().deliveries;
    assert_eq!(first.len(), BATCH);
    let rest = hosted.ring().deliveries;
    assert_eq!(rest.len(), 1);
    let bodies: BTreeSet<_> = first.iter().chain(&rest).map(|d| &d.body).collect();
    assert_eq!(bodies.len(), BATCH + 1);
}

#[test]
fn a_failing_database_pauses_the_alarm_and_loses_nothing() {
    let hosted = Hosted::new();
    hosted.world.0.broken.set(Some("INSERT INTO activity"));
    let rung = hosted.world.server().ring(&hosted.bindings);
    assert!(rung.pause && rung.deliveries.is_empty());
    hosted.world.0.broken.set(None);
    assert!(hosted.next().is_some());
}

#[test]
fn without_a_workspace_or_an_operator_there_is_no_alarm() {
    let world = World::new();
    let rings = |world: &World| {
        let rung = world.server().ring(&Bindings::default());
        assert!(!rung.pause && rung.deliveries.is_empty());
        assert_eq!(world.server().next_alarm().unwrap(), None);
    };
    rings(&world);
    assert_eq!(world.server().seq().unwrap(), 0);
    assert_eq!(world.count("sqlite_master"), 0);
    let mut owner = world.found();
    owner.task("plain");
    rings(&world);
    assert_eq!(world.count("activity"), 2);
}

#[test]
fn one_alarm_scan_reads_the_plan_once_for_the_entire_queue() {
    let mut hosted = Hosted::new();
    let objective = strategy::ObjectiveDraft {
        title: "Check performance".into(),
        outcome: "Use one read per alarm".into(),
        criteria: vec!["Measure database reads".into()],
        responsible: vec![Target {
            member_id: hosted.owner.actor().member_id,
            identity_id: None,
        }],
        ..Default::default()
    };
    let id = hosted
        .owner
        .run(Command::Strategy(Box::new(
            strategy::Action::CreateObjective(objective),
        )))
        .unwrap()
        .op_id;
    for n in 1..=16 {
        let task = strategy::TaskDraft {
            title: format!("Independent part {n}"),
            objective_id: Some(id.clone()),
            role: "Measure".into(),
            assignee: Some(Target {
                member_id: hosted.owner.actor().member_id,
                identity_id: Some(hosted.agent.clone()),
            }),
            ..Default::default()
        };
        hosted
            .owner
            .run(Command::Strategy(Box::new(strategy::Action::AddTask {
                task,
            })))
            .unwrap();
    }
    let world = &hosted.world;
    world.statements();
    let started = std::time::Instant::now();
    assert_eq!(world.server().next_alarm().unwrap(), Some(world.now()));
    let took = started.elapsed();
    let queries = world.statements();
    let scans = queries
        .iter()
        .filter(|q| q.contains("FROM strategy ORDER BY id"))
        .count();
    eprintln!(
        "17 queued, {} SQLite statements, {scans} strategy scan(s) in {took:?}",
        queries.len()
    );
    assert_eq!(scans, 1);
    for table in ["identities", "members"] {
        let lookup = format!("FROM {table} WHERE id =");
        let reads = queries.iter().filter(|q| q.contains(&lookup)).count();
        assert_eq!(reads, 1, "repeated lookup for the same {table} record");
    }
}
