//! A simulated team on real WebSockets. Each local operator takes its cue only
//! from the server queue and discovers the IDs from its own synchronized state.
//! No runner talks directly to another. No external models or Web services.

use super::*;
use war_core::{
    Id,
    ops::{self, Action as Op, Category, Run, RunStatus, Trigger},
    strategy::{self as s, Action as Plan},
};

fn ops(action: Op) -> Command {
    Command::Ops(Box::new(action))
}
fn strategy(action: Plan) -> Command {
    Command::Strategy(Box::new(action))
}

struct Sim<'a> {
    peer: &'a Peer,
    host: Id,
}

impl<'a> Sim<'a> {
    async fn register(agent: &'a Peer, owner: &Peer, categories: &[Category]) -> Self {
        let operator = agent.actor().identity_id;
        let settings = ops::Settings {
            enabled: true,
            categories: categories.iter().copied().collect(),
            max_run_ms: 300_000,
            ..Default::default()
        };
        owner
            .does(
                "opt in to simulated execution",
                ops(Op::ConfigureOperator { operator, settings }),
            )
            .await;
        Self::connect(agent).await
    }

    async fn connect(peer: &'a Peer) -> Self {
        let host = new_id();
        peer.does(
            "register the simulated host",
            ops(Op::RegisterHost {
                model: None,
                on_demand: false,
                host_id: host.clone(),
                label: "local test".into(),
                platform: "test".into(),
                adapter: "custom".into(),
                capacity: 1,
                categories: war_core::ops::Category::all(),
                repos: Default::default(),
            }),
        )
        .await;
        Self { peer, host }
    }

    /// Subscribe before checking, so an assignment between these two operations
    /// cannot be missed. There is no interval timer or inbox polling.
    async fn next(&self, expected: Trigger) -> Run {
        let peer = self.peer;
        let mut changes = peer.client.updates();
        let operator = peer.actor().identity_id;
        let id = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let snapshot = peer.client.state();
                let now = peer.client.server_now();
                let queue = snapshot.ops.queued_for(&operator, now);
                if let Some(run) = queue.first() {
                    assert_eq!(run.trigger, expected);
                    return run.id.clone();
                }
                // A deadline can expire without an event. Match the real listener
                // and never poll the server or assume zero clock offset.
                if let Some(at) = snapshot.ops.next_due(&operator, now) {
                    tokio::select! {
                        update = changes.next() => { update.expect("operator connection"); }
                        () = tokio::time::sleep(Duration::from_millis((at - now) as u64)) => {}
                    }
                } else {
                    changes.next().await.expect("operator connection");
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{} never received {expected:?}: {:?}",
                peer.name,
                peer.client.state().ops.runs
            )
        });
        let reservation = peer
            .does(
                "reserve the next run",
                ops(Op::Reserve {
                    host_id: self.host.clone(),
                    run_id: Some(id.clone()),
                }),
            )
            .await;
        let run = peer
            .client
            .state()
            .ops
            .reserved_by(&reservation.op_id)
            .unwrap()
            .clone();
        assert_eq!(run.id, id);
        assert_eq!(run.status, RunStatus::Reserved);
        if matches!(
            run.trigger,
            Trigger::Assigned | Trigger::ReviewRequested | Trigger::ChangesRequested
        ) {
            let state = peer.client.state();
            let claim = if run.trigger == Trigger::ReviewRequested {
                state.reviews[&run.subject_id].claim.as_ref()
            } else {
                state.tasks[&run.task_id].claim.as_ref()
            }
            .expect("atomic lease and claim");
            assert_eq!(claim.holder.identity_id, operator);
            assert_eq!(Some(&claim.id), run.claim_id.as_ref());
        }
        peer.does(
            "confirm start before executing",
            ops(Op::Start {
                run_id: id.clone(),
                reservation_id: reservation.op_id.clone(),
            }),
        )
        .await;
        assert_eq!(peer.client.state().ops.runs[&id].status, RunStatus::Running);
        run
    }

    async fn done(&self, run: Run) {
        self.peer
            .does(
                "report execution",
                ops(Op::Finish {
                    run_id: run.id.clone(),
                    reservation_id: run.reservation.unwrap().id,
                    outcome: ops::Outcome::Succeeded,
                    exit_code: Some(0),
                    note: "Fixture completed".into(),
                }),
            )
            .await;
        assert_eq!(
            self.peer.client.state().ops.runs[&run.id].status,
            RunStatus::Succeeded
        );
    }
}

fn choice(title: &str, benefit: &str, cost: &str) -> s::Choice {
    s::Choice {
        title: title.into(),
        detail: String::new(),
        pros: vec![benefit.into()],
        cons: vec![cost.into()],
        evidence: vec![],
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an isolated loopback Worker"]
async fn an_opportunity_reaches_a_two_person_decision_and_verified_outcome() {
    let (room, will) = Room::found().await;
    let alex = room.admit(&will, "Alex").await;
    let grok = room
        .delegate(
            &alex,
            "Commercial",
            [Capability::Create, Capability::Discuss],
            None,
        )
        .await;
    let codex = room
        .delegate(
            &will,
            "Engineering",
            [Capability::Work, Capability::Discuss],
            None,
        )
        .await;
    let claude = room
        .delegate(
            &will,
            "Review",
            [Capability::Review, Capability::Create, Capability::Discuss],
            None,
        )
        .await;
    let developer = Sim::register(&codex, &will, &[Category::Work]).await;
    let reviewer = Sim::register(&claude, &will, &[Category::Review, Category::Work]).await;
    let commercial = Sim::register(&grok, &alex, &[Category::Question]).await;
    let choose = |category, peer: &Peer| ops::Rule {
        category: Some(category),
        work_type: None,
        project_id: None,
        repo: None,
        route: ops::Route::Fixed {
            operator: peer.actor().identity_id,
        },
    };
    will.does(
        "enable work and review routing",
        ops(Op::SetPolicy {
            rules: vec![
                choose(Category::Work, &codex),
                choose(Category::Review, &claude),
            ],
            budget: ops::Budget {
                max_concurrent: 2,
                daily_runs: 5,
                daily_ms: 3_600_000,
            },
        }),
    )
    .await;
    let order = will
        .does(
            "prepare the objective",
            strategy(Plan::CreateObjective(s::ObjectiveDraft {
                title: "Choose an integration".into(),
                outcome: "A sandbox order can be imported".into(),
                criteria: vec!["The test order is imported once".into()],
                responsible: vec![will.target(), alex.target()],
                ..Default::default()
            })),
        )
        .await;
    let objective = &order.op_id;
    let previous = order.seq();
    let scout = async {
        let discovery = grok
            .does(
                "report the market signal",
                strategy(Plan::RecordDiscovery(s::DiscoveryDraft {
                    kind: s::DiscoveryKind::Opportunity,
                    title: "Recover abandoned carts".into(),
                    detail: "Both pilot stores use the same checkout.".into(),
                    confidence: s::Level::Medium,
                    uncertainty: "Two pilots only".into(),
                    impact: s::Level::High,
                    impact_detail: "Two pilots can share one connector".into(),
                    evidence: vec![s::Evidence {
                        summary: "Pilot interviews".into(),
                        source: Some(s::Source::Url("https://example.org/pilots".into())),
                    }],
                    next_action: "Check webhook support".into(),
                    objective_id: Some(objective.clone()),
                    project_id: None,
                })),
            )
            .await;
        grok.does(
            "ask Will for an investigation",
            // Request feasibility work within the delegated Create permission.
            // Only a person can adopt the discovery or approve a follow-up.
            Command::CreateTask {
                title: "Can we import a checkout?".into(),
                body: format!("Investigate discovery {}", discovery.op_id),
                project_id: None,
                priority: war_core::Priority::Normal,
                assignee: Some(will.target()),
            },
        )
        .await;
        let run = commercial.next(Trigger::QuestionAsked).await;
        assert_eq!(run.accountable, alex.member_id());
        grok.does(
            "answer from the pilot notes",
            Command::AnswerQuestion {
                question_id: run.subject_id.clone(),
                body: "Both stores use Shopify.".into(),
            },
        )
        .await;
        commercial.done(run).await;
    };
    let investigate = async {
        let run = developer.next(Trigger::Assigned).await;
        assert_eq!(run.accountable, will.member_id());
        assert_eq!(run.requested_by, grok.actor());
        assert_eq!(
            codex.client.state().tasks[&run.task_id].assignee,
            Some(will.target())
        );
        codex
            .does(
                "publish evidence and request independent review",
                submit(
                    &run.task_id,
                    run.claim_id.as_deref(),
                    "A stable event ID lets us deduplicate deliveries.",
                    Some(&will),
                ),
            )
            .await;
        let task = run.task_id.clone();
        developer.done(run).await;
        task
    };
    let evaluate = async {
        let run = reviewer.next(Trigger::ReviewRequested).await;
        assert_ne!(run.requested_by, claude.actor());
        let task_id = run.task_id.clone();
        claude
            .does(
                "approve the evidence",
                Command::SubmitReview {
                    review_id: run.subject_id.clone(),
                    claim_id: run.claim_id.clone(),
                    verdict: Verdict::Approved,
                    body: "Checked retry semantics against the test fixture.".into(),
                },
            )
            .await;
        claude
            .does(
                "request commercial evidence",
                Command::AskQuestion {
                    task_id: task_id.clone(),
                    submission_id: None,
                    target: Some(grok.target()),
                    blocking: false,
                    body: "Which checkout do the pilot stores use?".into(),
                },
            )
            .await;
        reviewer.done(run).await;
        let next = reviewer.next(Trigger::Answered).await;
        assert_eq!(next.task_id, task_id);
        let snapshot = claude.client.state();
        let answer = snapshot.questions[&next.subject_id]
            .answer
            .as_ref()
            .unwrap();
        assert_eq!(answer.body, "Both stores use Shopify.");
        let source = snapshot.tasks[&task_id]
            .body
            .strip_prefix("Investigate discovery ")
            .unwrap();
        let discovery = &snapshot.strategy.discoveries[source];
        let mut shopify = choice("Shopify", "Covers both pilots", "Specific to one platform");
        shopify.evidence.push(s::Evidence {
            summary: discovery.title.clone(),
            source: Some(s::Source::Discovery(discovery.id.clone())),
        });
        let decision = claude
            .does(
                "give both people the choice",
                strategy(Plan::ProposeDecision(s::DecisionDraft {
                    title: "Which integration goes first?".into(),
                    context: answer.body.clone(),
                    options: vec![
                        shopify,
                        choice("Pixel", "More flexible", "Requires custom setup"),
                    ],
                    recommend: Some((1, "Both pilots can use it now".into())),
                    objective_ids: vec![objective.clone()],
                    parties: vec![will.member_id(), alex.member_id()],
                    sealed: true,
                    follow_ups: vec![s::FollowUpDraft {
                        option: Some(1),
                        task: s::TaskDraft {
                            title: "Import the test order".into(),
                            role: "Verify the sandbox".into(),
                            assignee: Some(will.target()),
                            objective_id: Some(objective.clone()),
                            ..Default::default()
                        },
                    }],
                    ..Default::default()
                })),
            )
            .await;
        reviewer.done(next).await;
        decision.op_id.clone()
    };
    let ((), investigation, decision) = tokio::join!(scout, investigate, evaluate);
    will.does(
        "accept the independent review",
        complete(&investigation, None),
    )
    .await;
    let vote = |reason: &str| {
        strategy(Plan::Vote {
            decision_id: decision.clone(),
            option: Some(1),
            reason: reason.into(),
        })
    };
    claude
        .cannot("vote for a person", vote("I decide"), ErrorCode::Forbidden)
        .await;
    let ballot = will
        .does(
            "record the technical preference",
            vote("Bounded implementation"),
        )
        .await;
    alex.catches_up(ballot.seq()).await;
    assert!(
        alex.client.state().strategy.decisions[&decision]
            .votes
            .is_empty()
    );
    let resolution = alex
        .does(
            "record the commercial preference",
            vote("Both pilots benefit"),
        )
        .await;
    will.catches_up(resolution.seq()).await;
    let agreed = &will.client.state().strategy.decisions[&decision];
    assert_eq!(agreed.outcome, Some(1));
    assert_eq!(agreed.votes.len(), 2);
    assert!(agreed.follow_ups[0].task_id.is_none());
    let approve = || {
        strategy(Plan::ApproveFollowUp {
            decision_id: decision.clone(),
            index: 0,
            assignee: None,
        })
    };
    claude
        .cannot("approve its own proposal", approve(), ErrorCode::Forbidden)
        .await;
    let (approved, verification) = tokio::join!(
        will.does("authorize one sandbox check", approve()),
        developer.next(Trigger::Assigned)
    );
    assert_eq!(verification.task_id, approved.op_id);
    will.cannot("approve twice", approve(), ErrorCode::Conflict)
        .await;
    codex
        .does(
            "record the test results",
            submit(
                &verification.task_id,
                verification.claim_id.as_deref(),
                "Two deliveries with the same ID produced one order.",
                None,
            ),
        )
        .await;
    developer.done(verification).await;
    will.does("accept the sandbox result", complete(&approved.op_id, None))
        .await;
    assert_eq!(
        will.client.state().strategy.objectives[objective].status,
        s::ObjectiveStatus::Active
    );
    let criterion = will.client.state().strategy.objectives[objective].criteria[0].id;
    will.does(
        "attach success evidence",
        strategy(Plan::ProveCriterion {
            objective_id: objective.clone(),
            criterion,
            note: "One order".into(),
            evidence: vec![s::Evidence {
                summary: "Verified sandbox import".into(),
                source: Some(s::Source::Task(approved.op_id.clone())),
            }],
        }),
    )
    .await;
    let end = will
        .does(
            "accept the outcome",
            strategy(Plan::CompleteObjective {
                objective_id: objective.clone(),
                note: "Pilot connector verified".into(),
            }),
        )
        .await;
    for peer in [&alex, &will, &codex, &claude, &grok] {
        peer.assert_unbroken_until(end.seq()).await;
    }
    let returning = room.enter("Alex returns", &alex.key).await.unwrap();
    for peer in [&returning, &will, &alex] {
        let state = peer.client.state();
        assert_eq!(
            state.strategy.objectives[objective].status,
            s::ObjectiveStatus::Completed
        );
        assert_eq!(state.strategy.decisions[&decision].outcome, Some(1));
        let summary =
            war_core::intel::recap(&state, &peer.actor(), previous, peer.client.server_now());
        assert!(!summary.strategy.items.is_empty());
        assert_eq!(state.ops.runs.len(), 5);
        assert!(
            state
                .ops
                .runs
                .values()
                .all(|r| r.status == RunStatus::Succeeded)
        );
        assert_eq!(
            state
                .ops
                .usage_today(&will.member_id(), peer.client.server_now())
                .runs,
            4
        );
    }
}

/// Two listeners for one delegated key must compete at the Worker even when
/// each machine has its own independent lock, cache and transport.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an isolated loopback Worker"]
async fn two_hosts_reserve_once_and_only_a_confirmed_stop_frees_the_run() {
    let (room, owner) = Room::found().await;
    let primary = room.delegate(&owner, "Dev", [Capability::Work], None).await;
    let other = room.enter("Dev laptop", &primary.key).await.unwrap();
    let a = Sim::register(&primary, &owner, &[Category::Work]).await;
    let b = Sim::connect(&other).await;
    let assignment = owner
        .does(
            "delegate one job",
            Command::CreateTask {
                title: "Only once".into(),
                body: String::new(),
                assignee: Some(primary.target()),
                project_id: None,
                priority: war_core::Priority::Normal,
            },
        )
        .await;
    let task = assignment.op_id.clone();
    let run_id = owner
        .client
        .state()
        .ops
        .runs
        .values()
        .find(|r| r.task_id == task)
        .unwrap()
        .id
        .clone();
    for peer in [&primary, &other] {
        peer.catches_up(assignment.seq()).await;
    }
    let reserve = |host: &Sim<'_>| {
        ops(Op::Reserve {
            host_id: host.host.clone(),
            run_id: Some(run_id.clone()),
        })
    };
    let (one, two) = tokio::join!(
        primary.client.command(reserve(&a)),
        other.client.command(reserve(&b))
    );
    let (winner, lease, loser) = match (one, two) {
        (Ok(ack), failure @ Err(_)) => (&a, ack.event.op_id.clone(), failure),
        (failure @ Err(_), Ok(ack)) => (&b, ack.event.op_id.clone(), failure),
        result => panic!("expected one lease: {result:?}"),
    };
    refused("already reserved", loser, ErrorCode::NotFound);
    let start = || {
        ops(Op::Start {
            run_id: run_id.clone(),
            reservation_id: lease.clone(),
        })
    };
    let started = winner.peer.does("start once", start()).await;
    owner.catches_up(started.seq()).await;
    let pause = |paused| {
        ops(Op::EmergencyPause {
            paused,
            reason: "exercise the stop switch".into(),
        })
    };
    primary
        .cannot("pause a whole workspace", pause(true), ErrorCode::Forbidden)
        .await;
    let stopped = owner.does("request stop", pause(true)).await;
    for peer in [&primary, &other] {
        peer.catches_up(stopped.seq()).await;
        let state = peer.client.state();
        let run = &state.ops.runs[&run_id];
        assert_eq!(run.status, RunStatus::Stopping);
        assert_eq!(run.reservation.as_ref().unwrap().id, lease);
    }
    let ack = winner
        .peer
        .does(
            "acknowledge stop",
            ops(Op::Finish {
                run_id: run_id.clone(),
                reservation_id: lease.clone(),
                outcome: ops::Outcome::Stopped,
                exit_code: None,
                note: "Stopped locally".into(),
            }),
        )
        .await;
    owner.catches_up(ack.seq()).await;
    let snapshot = owner.client.state();
    assert_eq!(snapshot.ops.runs[&run_id].status, RunStatus::Held);
    assert!(snapshot.tasks[&task].claim.is_none());
    owner
        .does(
            "confirm that a repeat is safe",
            ops(Op::RetryRun {
                run_id: run_id.clone(),
            }),
        )
        .await;
    primary
        .cannot("reserve while paused", reserve(&a), ErrorCode::Conflict)
        .await;
    owner.does("unpause", pause(false)).await;
    other.does("resume on another host", reserve(&b)).await;
    winner
        .peer
        .cannot("replay the stale start", start(), ErrorCode::ClaimLost)
        .await;
    let revoke = owner
        .does(
            "revoke this operator",
            Command::RevokeIdentity {
                identity_id: primary.actor().identity_id,
            },
        )
        .await;
    let _ = tokio::join!(
        primary.is_cut_off("key revocation"),
        other.is_cut_off("key revocation")
    );
    let returning = room.enter("Owner returns", &owner.key).await.unwrap();
    returning.catches_up(revoke.seq()).await;
    let state = returning.client.state();
    assert!(!state.ops.runs[&run_id].status.is_active());
    assert!(state.tasks[&task].claim.is_none());
    assert!(
        state
            .ops
            .queued_for(&primary.actor().identity_id, returning.client.server_now())
            .is_empty()
    );
}
