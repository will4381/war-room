use std::collections::BTreeSet;

use super::*;
use crate::state::{Applied, State};

const HOUR: i64 = 60 * 60_000;

fn sha_of(c: char) -> String {
    c.to_string().repeat(40)
}

/// Will (admin) and Alex, and an agent of each. The replica only ever sees JSON events.
struct War {
    state: State,
    replica: State,
    now: Millis,
}

fn key(name: &str) -> Id {
    format!("key-{name:_<39}")
}
fn member(name: &str) -> Id {
    format!("member-{name:_<16}")
}

impl War {
    fn new() -> Self {
        let mut state = State {
            workspace: Some(Workspace {
                id: "acme".into(),
                name: "Acme".into(),
                created_at: 0,
                restoring: false,
            }),
            ..State::default()
        };
        for (name, role) in [("will", Role::Admin), ("alex", Role::Member)] {
            state.put(Change::Member(Member {
                id: member(name),
                name: name.into(),
                role,
                joined_at: 0,
                revoked_at: None,
            }));
            for (label, kind) in [
                (name.to_owned(), ActorKind::Human),
                (format!("{name}-bot"), ActorKind::Agent),
            ] {
                state.put(Change::Identity(Identity {
                    public: PublicIdentity {
                        id: key(&label),
                        algorithm: Algorithm::Ed25519,
                        public_key: String::new(),
                    },
                    member_id: member(name),
                    kind,
                    label,
                    capabilities: Capability::all(),
                    authorized_by: key(name),
                    created_at: 0,
                    expires_at: None,
                    revoked_at: None,
                }));
            }
        }
        Self {
            replica: state.clone(),
            state,
            now: 100 * HOUR,
        }
    }

    fn run(&mut self, who: &str, command: Command) -> Result<Event> {
        self.now += 1;
        let op = Op {
            op_id: format!("op-{:016}", self.state.seq + 1),
            identity_id: key(who),
            seq: self.state.seq + 1,
            now: self.now,
        };
        let decision = crate::decide(&self.state, &op, command)?;
        assert_eq!(self.state.commit(&decision), Applied::Applied);
        let json = serde_json::to_string(&decision.event).unwrap();
        self.replica.apply(&serde_json::from_str(&json).unwrap());
        assert_eq!(self.state.intel, self.replica.intel);
        Ok(decision.event)
    }
    fn act(&mut self, who: &str, action: Action) -> Result<Event> {
        self.run(who, Command::Intel(Box::new(action)))
    }
    fn task(&mut self, who: &str, title: &str) -> Id {
        let create = Command::CreateTask {
            title: title.into(),
            body: String::new(),
            project_id: None,
            priority: Priority::Normal,
            assignee: None,
        };
        self.run(who, create).unwrap().activity.subject_id
    }
    fn actor(&self, who: &str) -> Actor {
        self.state.identities[&key(who)].actor()
    }
    fn pr(&self, number: u32) -> &PullRequest {
        let pr = PrRef::new("acme/api", number).unwrap();
        self.state.intel.pull_request(&pr).unwrap()
    }
    fn concerns(&self, number: u32) -> Vec<Concern> {
        self.pr(number).concerns(&self.state.intel, self.now)
    }
}

fn seen(task_id: &str, number: u32, head: char) -> Report {
    Report {
        task_id: task_id.into(),
        repo: "Acme/API".into(),
        number,
        title: "Add retry".into(),
        state: PrState::Ready,
        head_sha: sha_of(head),
        mergeable: Mergeable::Clean,
        checks: None,
        reviews: None,
        depends_on: None,
        verified_at: None,
        source: "gh pr view".into(),
    }
}
fn review(reviewer: &str, verdict: Verdict, head: char) -> PrReview {
    PrReview {
        reviewer: reviewer.into(),
        verdict,
        sha: sha_of(head),
    }
}
fn code<T: fmt::Debug>(result: Result<T>) -> ErrorCode {
    result.unwrap_err().code
}
fn publish_to(task_id: &str, refs: Vec<Reference>) -> Action {
    Action::Publish(Publish {
        task_id: task_id.into(),
        claim_id: None,
        title: String::new(),
        body: "# Today\n\nAll of it.".into(),
        summary: "One line".into(),
        since: Some(0),
        until: Some(1),
        refs,
    })
}

#[test]
fn a_new_head_invalidates_reviews_and_checks_but_hides_neither() {
    let mut war = War::new();
    let task = war.task("alex", "Retry");
    let mut first = seen(&task, 1, 'a');
    first.checks = Some(Checks {
        passed: 3,
        ..Checks::default()
    });
    first.reviews = Some(vec![
        review("kim", Verdict::Approved, 'a'),
        review("lee", Verdict::ChangesRequested, 'a'),
    ]);
    let event = war.act("alex-bot", Action::Report(first.clone())).unwrap();
    assert_eq!(event.activity.kind, ActivityKind::Intelligence);
    assert_eq!(event.activity.task_id.as_ref(), Some(&task));
    assert_eq!(war.pr(1).reported_by, war.actor("alex-bot"));
    assert_eq!(war.concerns(1), [Concern::ChangesRequested]);

    // Same commit, checks and reviews not looked at: they stay, with the time they were seen.
    let at = war.pr(1).checks_at;
    let event = war
        .act("alex-bot", Action::Report(seen(&task, 1, 'a')))
        .unwrap();
    assert_eq!(event.activity.kind, ActivityKind::RuntimeTick, "no news");
    assert_eq!(war.pr(1).checks_at, at);
    assert!(war.pr(1).verified_at > at.unwrap());

    // New commit: checks are unknown, and the request for changes counts no more than the approval.
    let event = war
        .act("alex-bot", Action::Report(seen(&task, 1, 'b')))
        .unwrap();
    assert!(event.activity.detail.contains("2 reviews are stale"));
    let pr = war.pr(1);
    assert_eq!((&pr.checks, pr.checks_at), (&None, None));
    assert_eq!((pr.reviews.len(), pr.current_reviews().count()), (2, 0));
    assert_eq!(war.concerns(1), [Concern::StaleReviews]);

    // Looking and finding none is not the same as not looking.
    let mut none = seen(&task, 1, 'b');
    none.reviews = Some(vec![]);
    war.act("alex-bot", Action::Report(none)).unwrap();
    assert!(war.pr(1).reviews.is_empty() && war.pr(1).reviews_at.is_some());
    assert_eq!(war.state.intel.pull_requests.len(), 1);
}

#[test]
fn reports_are_dated_and_never_go_back() {
    let mut war = War::new();
    let task = war.task("alex", "Retry");
    let at = |time| Report {
        verified_at: Some(time),
        ..seen(&task, 1, 'a')
    };
    let now = war.now;
    assert_eq!(
        code(war.act("alex", Action::Report(at(now + HOUR)))),
        ErrorCode::Invalid
    );
    // A clock that is slightly ahead cannot date a report into the future.
    war.act("alex", Action::Report(at(now + 30_000))).unwrap();
    assert_eq!(war.pr(1).verified_at, war.now);
    assert_eq!(
        code(war.act("alex", Action::Report(at(now - HOUR)))),
        ErrorCode::Conflict
    );
    war.now += 25 * HOUR;
    assert_eq!(war.concerns(1), [Concern::Outdated]);
}

#[test]
fn only_participants_report_and_a_pull_request_cannot_be_taken_away() {
    let mut war = War::new();
    let (hers, wills) = (war.task("alex", "Hers"), war.task("will", "His"));
    war.act("alex", Action::Report(seen(&hers, 1, 'a')))
        .unwrap();
    for (who, task) in [
        ("alex-bot", &wills),
        ("will-bot", &hers),
        ("will-bot", &wills),
    ] {
        assert_eq!(
            code(war.act(who, Action::Report(seen(task, 1, 'b')))),
            ErrorCode::Forbidden,
            "{who}"
        );
    }
    // An administrator can move it, in person.
    war.act("will", Action::Report(seen(&wills, 1, 'b')))
        .unwrap();
    assert_eq!(war.pr(1).task_id, wills);

    let bot = war.state.identities.get_mut(&key("alex-bot")).unwrap();
    bot.capabilities = BTreeSet::from([Capability::Create, Capability::Discuss]);
    assert_eq!(
        code(war.act("alex-bot", Action::Report(seen(&hers, 2, 'a')))),
        ErrorCode::Forbidden
    );
}

#[test]
fn malformed_reports_are_refused() {
    let mut war = War::new();
    let task = war.task("alex", "Retry");
    let broken: [fn(&mut Report); 12] = [
        |r| r.repo = "acme".into(),
        |r| r.repo = "acme/../api".into(),
        |r| r.repo = "acme/api?x".into(),
        |r| r.number = 0,
        |r| r.head_sha = "abc1234".into(),
        |r| r.head_sha = "é".repeat(20),
        |r| r.title = "two\nlines".into(),
        |r| r.source = " ".into(),
        |r| {
            r.reviews = Some(vec![
                review("kim", Verdict::Approved, 'a'),
                review("Kim", Verdict::ChangesRequested, 'a'),
            ]);
        },
        |r| r.depends_on = Some(vec![PrRef::new("acme/api", 1).unwrap()]),
        |r| {
            r.checks = Some(Checks {
                failing: vec!["unit".into()],
                ..Checks::default()
            });
        },
        |r| {
            let many = |n| PrRef::new("acme/api", n).unwrap();
            r.depends_on = Some((2..=12).map(many).collect());
        },
    ];
    for (i, spoil) in broken.iter().enumerate() {
        let mut report = seen(&task, 1, 'a');
        spoil(&mut report);
        assert!(war.act("alex", Action::Report(report)).is_err(), "{i}");
    }
    assert!(war.state.intel.pull_requests.is_empty());

    for good in ["Acme/API#7", "https://github.com/acme/api/pull/7/"] {
        assert_eq!(good.parse(), PrRef::new("acme/api", 7), "{good}");
    }
    for bad in [
        "https://evil.example/acme/api/pull/7",
        "acme/api",
        "a/b/c#1",
    ] {
        assert!(bad.parse::<PrRef>().is_err(), "{bad}");
    }
}

#[test]
fn a_dependency_waits_until_it_is_reported_merged() {
    let mut war = War::new();
    let task = war.task("alex", "Stack");
    let mut top = seen(&task, 2, 'b');
    top.depends_on = Some(vec![PrRef {
        repo: "ACME/api".into(),
        number: 1,
    }]);
    war.act("alex", Action::Report(top)).unwrap();
    assert_eq!(war.concerns(2), [Concern::WaitingOnDependency]);
    war.act("alex", Action::Report(seen(&task, 1, 'a')))
        .unwrap();
    assert_eq!(war.concerns(2), [Concern::WaitingOnDependency]);
    let mut merged = seen(&task, 1, 'a');
    merged.state = PrState::Merged;
    war.act("alex", Action::Report(merged)).unwrap();
    assert!(war.concerns(2).is_empty());
    let restored_merge = restored(Record::PullRequest(war.pr(1).clone())).unwrap();
    war.state.intel.put(restored_merge);
    assert_eq!(war.concerns(2), [Concern::WaitingOnDependency]);
}

#[test]
fn full_boards_reuse_finished_slots_and_fit_one_reply() {
    let mut war = War::new();
    let task = war.task("alex", "Many");
    let nasty = |n: usize| "\"".repeat(n);
    for n in 1..=bounds::PULL_REQUESTS {
        let mut r = seen(&task, n, 'a');
        r.repo = format!("{}/{}", "o".repeat(39), "r".repeat(100));
        r.title = nasty(limits::TITLE_MAX);
        r.source = nasty(limits::NAME_MAX);
        r.checks = Some(Checks {
            failed: u32::MAX,
            failing: vec![nasty(100); bounds::FAILING],
            ..Checks::default()
        });
        r.reviews = Some(
            (0..bounds::REVIEWS)
                .map(|i| PrReview {
                    reviewer: format!("{}{i:02}", nasty(58)),
                    verdict: Verdict::ChangesRequested,
                    sha: "a".repeat(64),
                })
                .collect(),
        );
        r.depends_on = Some(
            (0..bounds::DEPENDENCIES as u32)
                .map(|i| PrRef::new(&r.repo, 10_000 + i).unwrap())
                .collect(),
        );
        war.act("alex", Action::Report(r)).unwrap();
    }
    assert_eq!(
        code(war.act("alex", Action::Report(seen(&task, 999, 'a')))),
        ErrorCode::LimitExceeded
    );
    let mut briefing = Briefing {
        slot: 0,
        id: "i".repeat(64),
        task_id: "t".repeat(64),
        version: 100,
        title: nasty(limits::TITLE_MAX),
        summary: nasty(bounds::SUMMARY),
        author: war.actor("alex"),
        published_at: war.now,
        since: Some(i64::MAX),
        until: Some(i64::MAX),
        refs: vec![
            Reference::PullRequest(war.state.intel.pull_requests[&0].pr.clone());
            bounds::REFS
        ],
        converted: vec![],
        restored: false,
    };
    briefing.converted = vec![
        Converted {
            task_id: "t".repeat(64),
            reference: Some(briefing.refs[0].clone()),
            by: briefing.author.clone(),
            at: war.now,
        };
        bounds::CONVERTED
    ];
    let mut full = war.state.intel.clone();
    for slot in 0..bounds::BRIEFINGS {
        let record = Record::Briefing(Briefing {
            slot,
            ..briefing.clone()
        });
        record.validate().unwrap();
        full.put(record);
    }
    let bytes = serde_json::to_vec(&full).unwrap().len();
    // Leaves room for the envelope in `war_protocol::MAX_MESSAGE_BYTES`.
    assert!(bytes < 2 * 1024 * 1024 - 1024, "{bytes}");
    assert_eq!(
        serde_json::from_slice::<Board>(&serde_json::to_vec(&full).unwrap()).unwrap(),
        full
    );

    let repo = war.state.intel.pull_requests[&5].pr.repo.clone();
    let mut done = seen(&task, 6, 'a');
    done.repo = repo;
    done.state = PrState::Closed;
    war.act("alex", Action::Report(done)).unwrap();
    war.act("alex", Action::Report(seen(&task, 999, 'a')))
        .unwrap();
    assert_eq!(war.pr(999).slot, 5);
    assert_eq!(
        war.state.intel.pull_requests.len(),
        bounds::PULL_REQUESTS as usize
    );
}

#[test]
fn briefings_are_versioned_submissions_with_checked_references() {
    let mut war = War::new();
    let series = war.task("alex", "Daily briefing");
    let work = war.task("alex", "Work");
    war.act("alex-bot", Action::Report(seen(&work, 1, 'a')))
        .unwrap();
    let pr = Reference::PullRequest(PrRef {
        repo: "Acme/Api".into(),
        number: 1,
    });
    let refs = vec![Reference::Task(work.clone()), pr.clone(), pr];
    let event = war.act("alex-bot", publish_to(&series, refs)).unwrap();
    assert_eq!(event.activity.kind, ActivityKind::WorkSubmitted);
    let first = war.state.intel.briefing(&event.op_id).unwrap().clone();
    assert_eq!((first.version, first.refs.len()), (1, 2));
    assert_eq!(first.title, "Daily briefing");
    assert_eq!(war.state.submissions[&first.id].task_id, series);
    let json = serde_json::to_string(&event).unwrap();
    assert!(!json.contains("All of it"), "the text is not broadcast");

    for missing in [
        Reference::Task("nope".into()),
        Reference::Objective("nope".into()),
        Reference::Discovery("nope".into()),
        Reference::Decision("nope".into()),
        Reference::PullRequest(PrRef::new("acme/api", 9).unwrap()),
    ] {
        let publish = publish_to(&series, vec![missing]);
        assert_eq!(code(war.act("alex-bot", publish)), ErrorCode::NotFound);
    }
    for (since, until) in [
        (Some(0), Some(1_000)),
        (Some(2), Some(1)),
        (Some(-1), Some(1)),
        (Some(0), None),
        (None, Some(1)),
    ] {
        let mut publish = publish_to(&series, vec![]);
        if let Action::Publish(p) = &mut publish {
            (p.since, p.until) = (since, until);
        }
        assert_eq!(code(war.act("alex-bot", publish)), ErrorCode::Invalid);
    }

    // Only recent versions stay on the board; the task keeps every one.
    for _ in 0..5 {
        war.act("alex-bot", publish_to(&series, vec![])).unwrap();
    }
    assert_eq!(war.state.intel.briefings.len(), bounds::VERSIONS);
    assert_eq!(war.state.intel.latest_briefings()[0].version, 6);
    assert!(war.state.intel.briefing(&first.id).is_none());
    assert_eq!(war.state.submissions.len(), 6);

    // The base rules still apply: someone else holds the task.
    let claim = Command::ClaimTask {
        task_id: series.clone(),
        lease_ms: None,
    };
    war.run("alex-bot", claim).unwrap();
    assert_eq!(
        code(war.act("will-bot", publish_to(&series, vec![]))),
        ErrorCode::AlreadyClaimed
    );
}

#[test]
fn a_full_board_keeps_the_last_word_of_open_series() {
    let mut war = War::new();
    let series: Vec<Id> = (0..bounds::BRIEFINGS)
        .map(|i| war.task("alex", &format!("Series {i}")))
        .collect();
    war.act("alex", publish_to(&series[0], vec![])).unwrap();
    for task in &series[..series.len() - 1] {
        war.act("alex", publish_to(task, vec![])).unwrap();
    }
    // Full: the superseded first version goes, though its series is the oldest and open.
    war.act("alex", publish_to(&series[series.len() - 1], vec![]))
        .unwrap();
    assert_eq!(war.state.intel.latest_briefings().len(), series.len());

    let extra = war.task("alex", "One more");
    assert_eq!(
        code(war.act("alex", publish_to(&extra, vec![]))),
        ErrorCode::LimitExceeded
    );
    let cancel = Command::CancelTask {
        task_id: series[7].clone(),
        note: None,
    };
    war.run("alex", cancel).unwrap();
    war.act("alex", publish_to(&extra, vec![])).unwrap();
    let latest = war.state.intel.latest_briefings();
    assert!(latest.iter().any(|b| b.task_id == extra));
    assert!(!latest.iter().any(|b| b.task_id == series[7]));
}

#[test]
fn converting_creates_one_ordinary_task_per_reference() {
    let mut war = War::new();
    let series = war.task("alex", "Daily briefing");
    let work = war.task("alex", "Work");
    let subject = Reference::Task(work);
    let publish = publish_to(&series, vec![subject.clone()]);
    let id = war.act("alex-bot", publish).unwrap().op_id;
    let convert = |reference: Option<Reference>| {
        Action::Convert(Convert {
            briefing_id: id.clone(),
            reference,
            title: "Do it".into(),
            body: "Because.".into(),
            project_id: None,
            priority: Priority::High,
            assignee: None,
        })
    };
    let event = war.act("will-bot", convert(Some(subject.clone()))).unwrap();
    assert_eq!(event.activity.kind, ActivityKind::TaskCreated);
    let task = &war.state.tasks[&event.activity.subject_id];
    assert_eq!(task.creator, war.actor("will-bot"));
    assert_eq!(task.body, "Because.\n\nFrom briefing #1 v1.");
    let briefing = war.state.intel.briefing(&id).unwrap();
    assert_eq!(briefing.converted[0].task_id, task.id);
    assert_eq!(briefing.converted[0].by, war.actor("will-bot"));

    assert_eq!(
        code(war.act("alex-bot", convert(Some(subject)))),
        ErrorCode::Conflict
    );
    assert_eq!(
        code(war.act("alex", convert(Some(Reference::Task(series))))),
        ErrorCode::Invalid
    );
    war.act("alex", convert(None)).unwrap();

    let bot = war.state.identities.get_mut(&key("will-bot")).unwrap();
    bot.capabilities = BTreeSet::from([Capability::Work]);
    assert_eq!(
        code(war.act("will-bot", convert(None))),
        ErrorCode::Forbidden
    );
}

#[test]
fn a_recap_groups_what_others_did_and_admits_gaps() {
    let mut war = War::new();
    let task = war.task("alex", "Retry");
    let left = war.state.seq;
    let alex = war.actor("alex");
    assert_eq!(last_action(&war.state, &alex), Some(left));

    let say = |body: &str| Command::AddComment {
        task_id: task.clone(),
        body: body.into(),
    };
    war.run("will", say("one")).unwrap();
    war.run("alex-bot", say("two")).unwrap();
    let mut conflicting = seen(&task, 1, 'a');
    conflicting.mergeable = Mergeable::Conflicting;
    war.act("alex-bot", Action::Report(conflicting.clone()))
        .unwrap();
    war.act("alex-bot", Action::Report(conflicting)).unwrap();
    let ask = Command::AskQuestion {
        task_id: task.clone(),
        submission_id: None,
        target: None,
        blocking: true,
        body: "Which?".into(),
    };
    war.run("will", ask).unwrap();

    let r = recap(&war.replica, &alex, left, war.now);
    assert!(r.complete);
    assert_eq!((r.since, r.until), (left, war.state.seq));
    assert_eq!(r.updates.total, 1, "one task, however often it changed");
    // The repeated report is bookkeeping, not an event worth counting.
    assert_eq!(r.updates.items[0].events, 4);
    assert_eq!(r.attention_total, 2);
    assert!(matches!(&r.attention[0], Attention::Inbox(i) if i.blocking));
    assert!(matches!(
        &r.attention[1],
        Attention::PullRequest { concerns, .. } if concerns == &[Concern::Conflicts]
    ));
    // Will has no part in the task's pull requests, and his own question is no news to him.
    let wills = recap(&war.state, &war.actor("will"), left, war.now);
    assert_eq!(wills.attention_total, 0);
    assert_eq!(wills.updates.items[0].events, 2);
    let json = serde_json::to_string(&r).unwrap();
    assert_eq!(serde_json::from_str::<Recap>(&json).unwrap(), r);

    // Nothing new is complete, and so is a client that saw everything.
    let idle = recap(&war.state, &alex, war.state.seq, war.now);
    assert!(idle.complete && idle.updates.total == 0);

    // A gap anywhere after `since` makes it partial, even if older events are at hand.
    war.state.activity.remove(2);
    let gap = recap(&war.state, &alex, left, war.now);
    assert!(!gap.complete);
    assert_eq!(gap.covered_from, war.state.activity[2].seq);
    assert!(recap(&war.state, &alex, gap.covered_from - 1, war.now).complete);
    // A sequence from before a restore says nothing about this history.
    assert!(!recap(&war.state, &alex, 10_000, war.now).complete);
    war.state.activity.clear();
    assert!(!recap(&war.state, &alex, left, war.now).complete);
}

#[test]
fn a_partial_report_cannot_refresh_unverified_fields_from_a_backup() {
    let mut war = War::new();
    let task = war.task("alex", "Retry");
    let mut report = seen(&task, 1, 'a');
    report.checks = Some(Checks {
        passed: 1,
        ..Checks::default()
    });
    report.reviews = Some(vec![review("kim", Verdict::Approved, 'a')]);
    report.depends_on = Some(vec![PrRef::new("acme/api", 8).unwrap()]);
    war.act("alex", Action::Report(report)).unwrap();
    let archived = restored(Record::PullRequest(war.pr(1).clone())).unwrap();
    war.state.intel.put(archived);
    war.replica = war.state.clone();
    war.act("alex", Action::Report(seen(&task, 1, 'a')))
        .unwrap();
    let fresh = war.pr(1);
    assert!(!fresh.restored);
    assert!(fresh.checks.is_none() && fresh.checks_at.is_none());
    assert!(fresh.reviews.is_empty() && fresh.reviews_at.is_none());
    assert!(fresh.depends_on.is_empty());
}

#[test]
fn restored_records_are_checked_and_never_trusted() {
    let mut war = War::new();
    let task = war.task("alex", "Retry");
    war.act("alex", Action::Report(seen(&task, 1, 'a')))
        .unwrap();
    let event = war.act("alex", publish_to(&task, vec![])).unwrap();
    let briefing = war.state.intel.briefing(&event.op_id).unwrap().clone();
    let Record::Briefing(b) = restored(Record::Briefing(briefing)).unwrap() else {
        panic!()
    };
    assert!(b.restored && b.since.is_none() && b.until.is_none());

    // Dated in the far future, it still counts as outdated and yields to a new report.
    let good = war.pr(1).clone();
    let forged = PullRequest {
        verified_at: i64::MAX,
        ..good.clone()
    };
    war.state
        .intel
        .put(restored(Record::PullRequest(forged)).unwrap());
    war.replica = war.state.clone();
    assert_eq!(war.concerns(1), [Concern::Outdated]);
    let event = war
        .act("alex", Action::Report(seen(&task, 1, 'a')))
        .unwrap();
    assert_eq!(event.activity.kind, ActivityKind::Intelligence);
    assert!(!war.pr(1).restored && war.concerns(1).is_empty());

    for bad in [
        PullRequest {
            slot: bounds::PULL_REQUESTS,
            ..good.clone()
        },
        PullRequest {
            verified_at: -1,
            ..good.clone()
        },
        PullRequest {
            head_sha: "short".into(),
            ..good.clone()
        },
        PullRequest {
            pr: PrRef {
                repo: "Acme/api".into(),
                number: 1,
            },
            ..good
        },
    ] {
        assert!(restored(Record::PullRequest(bad)).is_err());
    }
}

#[test]
fn a_recap_tells_the_accountable_person_about_unresolved_runs() {
    let mut war = War::new();
    let task = war.task("alex", "Retry");
    let run = |id: &str, status: &str, at: i64| -> crate::ops::Run {
        serde_json::from_value(serde_json::json!({
            "id": id, "accountable": member("alex"), "operator": key("alex-bot"),
            "target": { "member_id": member("alex") }, "trigger": "assigned",
            "task_id": task, "task_number": 1, "subject_id": task, "project_id": null,
            "priority": "normal", "requested_by": war.actor("alex"), "root": id, "depth": 0,
            "status": status, "attempts": 1, "not_before": 0, "created_at": at, "updated_at": at
        }))
        .unwrap()
    };
    let (first, second) = (run("one", "lost", 1), run("two", "succeeded", 2));
    let waiting = |war: &War, who: &str| {
        let r = recap(&war.state, &war.actor(who), 0, war.now);
        let is_run = |a: &&Attention| matches!(a, Attention::Run { .. });
        r.attention.iter().filter(is_run).count()
    };
    war.state.ops.runs.insert(first.id.clone(), first);
    assert_eq!(waiting(&war, "alex"), 1);
    // Only the person who answers for it: not the agent, not another administrator.
    assert_eq!((waiting(&war, "alex-bot"), waiting(&war, "will")), (0, 0));
    let bare = State {
        ops: war.state.ops.clone(),
        ..State::default()
    };
    assert_eq!(
        recap_tasks(&bare, &war.actor("alex"), war.now),
        BTreeSet::from([task.clone()])
    );
    // A later run for the same subject settles it.
    war.state.ops.runs.insert(second.id.clone(), second);
    assert_eq!(waiting(&war, "alex"), 0);
}

#[test]
fn a_night_of_heartbeat_traffic_cannot_displace_the_last_real_handoff() {
    let mut war = War::new();
    let alex = war.actor("alex");
    let task = war.task("alex", "Retry");
    let since = war.state.seq;
    let mut event = war
        .run(
            "will",
            Command::AddComment {
                task_id: task,
                body: "The pilot worked".into(),
            },
        )
        .unwrap();
    let visible = war.state.activity.len();
    let important = event.seq();
    event.activity.kind = ActivityKind::RuntimeTick;
    event.changes.clear();
    for _ in 0..crate::limits::ACTIVITY_WINDOW * 4 {
        event.activity.seq += 1;
        assert_eq!(war.state.apply(&event), Applied::Applied);
    }
    assert_eq!(war.state.activity.len(), visible);
    assert_eq!(war.state.runtime_spans.len(), 1);
    assert_eq!(war.state.activity.back().unwrap().seq, important);
    let r = recap(&war.state, &alex, since, war.now);
    assert!(r.complete);
    assert_eq!(r.updates.total, 1);
    assert_eq!(r.until, event.seq());

    // A replica returns from a snapshot with that same interval omitted.
    war.state.index_timeline();
    assert_eq!(recap(&war.state, &alex, since, war.now), r);
    war.state.activity.pop_back();
    assert!(!recap(&war.state, &alex, since, war.now).complete);
}
