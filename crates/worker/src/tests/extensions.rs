//! Mixed versions, public replication, sealed contributions and recovery across
//! separate Durable Object activations. The harness makes a fresh Server per call.

use super::*;
use war_core::strategy::{
    Action, Choice, DecisionDraft, FindingDraft, InvestigationDraft, ObjectiveDraft,
};

fn strategy(action: Action) -> Command {
    Command::Strategy(Box::new(action))
}

fn objective() -> Command {
    strategy(Action::CreateObjective(ObjectiveDraft {
        title: "Launch readiness".into(),
        outcome: "A first customer can check out".into(),
        criteria: vec!["The test order settles".into()],
        ..ObjectiveDraft::default()
    }))
}

fn classic(world: &World, admin: &Peer, before: Option<State>) -> Peer {
    let mut peer = world.dial(&admin.key);
    let sync = match before {
        Some(state) => {
            peer.state = state;
            Sync::Since(peer.state.seq)
        }
        None => Sync::Snapshot,
    };
    let mut proof = peer.proof(AuthPurpose::Authenticate);
    proof.extensions = false;
    // A legacy proof omits the negotiation bit entirely.
    let auth = ClientMessage::Authenticate { proof, sync };
    assert!(!encode(&auth).unwrap().contains("extensions"));
    peer.say(&auth);
    peer.welcomed();
    peer
}

#[test]
fn a_snapshot_keeps_required_work_older_than_its_recent_closed_tasks() {
    let world = World::new();
    let mut admin = world.found();
    let id = admin.run(objective()).unwrap().op_id;
    let task = admin
        .run(strategy(Action::AddTask {
            task: war_core::strategy::TaskDraft {
                title: "Approve the package".into(),
                objective_id: Some(id.clone()),
                ..Default::default()
            },
        }))
        .unwrap()
        .op_id;
    admin
        .run(Command::CompleteTask {
            task_id: task.clone(),
            note: None,
            force: false,
        })
        .unwrap();
    // Populate only the snapshot window. These rows have no strategy records.
    let mut newer = admin.state.tasks[&task].clone();
    for n in 0..war_core::limits::SNAPSHOT_CLOSED_TASKS + 1 {
        newer.number += 1;
        newer.updated_at += 1;
        newer.id = format!("unrelated-{n:016}");
        world
            .0
            .sqlite
            .execute(
                "INSERT INTO tasks (id, data) VALUES (?1, ?2)",
                [&newer.id, &serde_json::to_string(&newer).unwrap()],
            )
            .unwrap();
    }
    let restored = world.login(&admin.key, Sync::Snapshot);
    assert_eq!(
        restored.state.tasks.len(),
        war_core::limits::SNAPSHOT_CLOSED_TASKS + 1
    );
    assert_eq!(restored.state.tasks[&task], admin.state.tasks[&task]);
    assert_eq!(restored.state.strategy, admin.state.strategy);
    assert!(
        !restored
            .state
            .tasks
            .contains_key("unrelated-0000000000000000")
    );
}

#[test]
fn an_old_client_can_follow_and_edit_tasks_across_new_events() {
    let world = World::new();
    let mut admin = world.found();
    let mut previous = classic(&world, &admin, None);
    let start = previous.state.clone();
    let objective_id = admin.run(objective()).unwrap().op_id;
    let task = admin.task("Approve the package");
    let messages = previous.read();
    assert!(
        !serde_json::to_string(&messages)
            .unwrap()
            .contains("Launch readiness")
    );
    assert_eq!(previous.state.seq, admin.state.seq);
    assert!(previous.state.strategy.objectives.is_empty());
    assert_eq!(previous.state.tasks[&task], admin.state.tasks[&task]);
    for mut old in [
        classic(&world, &admin, Some(start)),
        classic(&world, &admin, None),
    ] {
        assert_eq!(old.state.seq, admin.state.seq);
        assert_eq!(old.state.tasks, admin.state.tasks);
        assert!(old.state.strategy.objectives.is_empty());
        assert!(
            old.state
                .activity
                .iter()
                .all(|a| a.kind != ActivityKind::Strategy)
        );
        let mut cursor = None;
        // A legacy exporter must not return a successful, incomplete backup.
        loop {
            match old.ask(Query::Export {
                cursor,
                files: true,
            }) {
                Err(error) => {
                    assert_eq!(error.code, ErrorCode::UnsupportedVersion);
                    break;
                }
                Ok(QueryResult::Export(page)) if page.next.is_some() => cursor = page.next,
                other => panic!("unexpected old export {other:?}"),
            }
        }
    }
    let added = previous.task("Follow up");
    admin.read();
    assert!(admin.state.tasks.contains_key(&added));
    let fresh = world.login(&admin.key, Sync::Snapshot);
    assert_eq!(
        fresh.state.strategy.objectives[&objective_id].title,
        "Launch readiness"
    );
    assert_eq!(fresh.state.seq, previous.state.seq);
}

fn decision(owner: &Peer, second: &Peer) -> Command {
    let choice = |title: &str| Choice {
        title: title.into(),
        detail: String::new(),
        pros: vec![],
        cons: vec![],
        evidence: vec![],
    };
    strategy(Action::ProposeDecision(DecisionDraft {
        title: "Which market first?".into(),
        options: vec![choice("Spain"), choice("Portugal")],
        parties: vec![owner.actor().member_id, second.actor().member_id],
        sealed: true,
        ..DecisionDraft::default()
    }))
}

fn export(peer: &mut Peer) -> Vec<ExportPage> {
    let mut cursor = None;
    let mut pages = Vec::new();
    loop {
        let QueryResult::Export(page) = peer
            .ask(Query::Export {
                cursor,
                files: true,
            })
            .unwrap()
        else {
            panic!("missing export");
        };
        cursor = page.next.clone();
        pages.push(page);
        if cursor.is_none() {
            return pages;
        }
    }
}

fn check_hidden(world: &World, admin: &mut Peer, second: &mut Peer, secret: &str) {
    assert_eq!(world.count("sealed_contributions"), 1);
    assert!(
        !serde_json::to_string(&second.read())
            .unwrap()
            .contains(secret)
    );
    let mut reconnected = world.dial(&second.key);
    reconnected.say(&reconnected.authenticate(Sync::Snapshot));
    assert!(
        !serde_json::to_string(&reconnected.read())
            .unwrap()
            .contains(secret)
    );
    let mut replay = world.dial(&admin.key);
    replay.state.seq = admin.state.seq - 1;
    replay.say(&replay.authenticate(Sync::Since(replay.state.seq)));
    assert!(
        !serde_json::to_string(&replay.read())
            .unwrap()
            .contains(secret)
    );
    for query in [
        Query::Strategy,
        Query::Activity {
            before_seq: None,
            project_id: None,
            task_id: None,
            limit: None,
        },
    ] {
        assert!(
            !serde_json::to_string(&second.ask(query).unwrap())
                .unwrap()
                .contains(secret)
        );
    }
    assert!(
        !serde_json::to_string(&export(admin))
            .unwrap()
            .contains(secret)
    );
}

#[test]
fn a_sealed_vote_reveals_once_on_agreement_even_after_a_crash() {
    let world = World::new();
    let mut admin = world.found();
    let mut second = admin.admit();
    let proposal = decision(&admin, &second);
    let id = admin.run(proposal).unwrap().op_id;
    let vote = |reason: &str| {
        strategy(Action::Vote {
            decision_id: id.clone(),
            option: Some(2),
            reason: reason.into(),
        })
    };
    let secret = "Portugal has two leads";
    let first = world.op();
    let (ack, again) = admin.command(&first, vote(secret)).unwrap();
    assert!(!again);
    assert!(!serde_json::to_string(&ack).unwrap().contains(secret));
    check_hidden(&world, &mut admin, &mut second, secret);
    let last = world.op();
    let final_vote = || vote("Existing reseller");
    world.0.broken.set(Some("INSERT INTO activity"));
    assert_eq!(
        second.command(&last, final_vote()).unwrap_err().code,
        ErrorCode::Internal
    );
    world.0.broken.set(None);
    check_hidden(&world, &mut admin, &mut second, secret);
    let (revealed, duplicate) = second.command(&last, final_vote()).unwrap();
    assert!(!duplicate);
    assert_eq!(world.count("sealed_contributions"), 0);
    assert_eq!(
        second.command(&last, final_vote()).unwrap(),
        (revealed, true)
    );
    assert_eq!(admin.command(&first, vote(secret)).unwrap(), (ack, true));
    let fresh = world.login(&admin.key, Sync::Snapshot);
    let decision = &fresh.state.strategy.decisions[&id];
    assert_eq!(decision.outcome, Some(2));
    assert_eq!(decision.votes.len(), 2);
    assert!(serde_json::to_string(decision).unwrap().contains(secret));
}

#[test]
fn a_concealed_finding_is_absent_from_every_public_read_until_the_last_submission() {
    let world = World::new();
    let mut admin = world.found();
    let mut second = admin.admit();
    let participants = [&admin, &second]
        .map(|p| Target::member(p.actor().member_id))
        .to_vec();
    let id = admin
        .run(strategy(Action::OpenInvestigation(InvestigationDraft {
            title: "Validate latency".into(),
            question: "Which step is slow?".into(),
            participants,
            concealed: true,
            ..InvestigationDraft::default()
        })))
        .unwrap()
        .op_id;
    let finding = |conclusion: &str| {
        strategy(Action::SubmitFinding {
            investigation_id: id.clone(),
            finding: FindingDraft {
                conclusion: conclusion.into(),
                ..FindingDraft::default()
            },
        })
    };
    let secret = "The tablet needs twice the memory";
    let ack = admin.run(finding(secret)).unwrap();
    assert!(!serde_json::to_string(&ack).unwrap().contains(secret));
    check_hidden(&world, &mut admin, &mut second, secret);
    second.run(finding("The first image is too large")).unwrap();
    assert_eq!(world.count("sealed_contributions"), 0);
    let newest = world.login(&second.key, Sync::Snapshot);
    let report = &newest.state.strategy.investigations[&id];
    assert_eq!(report.findings.len(), 2);
    assert!(serde_json::to_string(report).unwrap().contains(secret));
}

#[test]
fn operators_stream_as_one_consistent_read_when_they_outgrow_a_frame() {
    let world = World::new();
    world.found();
    let db = world.db();
    let mut expected = ops::Board::default();
    let mut total = 0;
    let repos: BTreeSet<_> = (0..24)
        .map(|i| format!("org/{i}{}", "a".repeat(80)))
        .collect();
    for i in 0..1024 {
        let row = ops::Record::Host(ops::Host {
            model: None,
            on_demand: false,
            operator: format!("op-{}", i / 4),
            id: format!("host-{i}"),
            label: "build machine".into(),
            platform: "linux".into(),
            adapter: "custom".into(),
            capacity: 1,
            categories: war_core::ops::Category::all(),
            repos: repos.clone(),
            registered_at: 1,
            last_seen_at: 1,
            draining: false,
        });
        let data = encode(&row).unwrap();
        total += data.len();
        db.run(
            "INSERT INTO operators(id, data) VALUES (?1, ?2)",
            vec![row.key().into(), data.into()],
        )
        .unwrap();
        expected.put(row);
    }
    assert!(total > MAX_MESSAGE_BYTES);
    let mut observed = ops::Board::default();
    let mut pages = 0;
    let mut complete = false;
    db.send_ops(|part| {
        assert!(!complete);
        assert!(encode(&part)?.len() < MAX_MESSAGE_BYTES);
        let QueryResult::OpsPart { records, last } = part else {
            panic!("expected multiple parts")
        };
        assert!(!records.is_empty());
        pages += 1;
        complete = last;
        for row in records {
            observed.put(row);
        }
        Ok(())
    })
    .unwrap();
    assert!(complete && pages > 1);
    assert_eq!(observed, expected);
}

#[test]
fn a_warm_objects_operator_cache_follows_commits_and_rollbacks() {
    let world = World::new();
    let mut owner = world.found();
    let db = world.db();
    let pause = |paused| {
        Command::Ops(Box::new(ops::Action::EmergencyPause {
            paused,
            reason: "test".into(),
        }))
    };
    assert!(db.ops().unwrap().control.paused.is_none());
    owner.run(pause(true)).unwrap();
    let paused = db.ops().unwrap();
    assert!(paused.control.paused.is_some());
    world.0.broken.set(Some("INSERT INTO activity"));
    assert!(owner.run(pause(false)).is_err());
    world.0.broken.set(None);
    assert_eq!(db.ops().unwrap(), paused);
    owner.run(pause(false)).unwrap();
    assert!(db.ops().unwrap().control.paused.is_none());
}

#[test]
fn migration_keeps_the_briefing_and_requires_a_new_sealed_vote() {
    let world = World::new();
    let mut admin = world.found();
    let second = admin.admit();
    let id = admin.run(decision(&admin, &second)).unwrap().op_id;
    admin
        .run(strategy(Action::Vote {
            decision_id: id.clone(),
            option: Some(1),
            reason: "not included in the export".into(),
        }))
        .unwrap();
    let task_id = admin.task("Market briefing");
    admin.run(claim(&task_id)).unwrap();
    admin
        .run(Command::Intel(Box::new(intel::Action::Publish(
            intel::Publish {
                task_id,
                claim_id: None,
                title: "Monday".into(),
                body: "The team is deciding.".into(),
                summary: "Market update".into(),
                since: None,
                until: None,
                refs: vec![intel::Reference::Decision(id.clone())],
            },
        ))))
        .unwrap();
    assert_eq!(admin.state.strategy.decisions[&id].responded.len(), 1);
    assert_eq!(admin.state.intel.briefings.len(), 1);
    assert_eq!(moved(&world, &admin), 0);
    assert_eq!(world.count("sealed_contributions"), 1);
}
