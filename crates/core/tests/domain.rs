use std::collections::{BTreeMap, BTreeSet};

use war_core::*;

const MIN: i64 = 60_000;
const WS: &str = "acme";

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

/// An authoritative server state plus a client replica fed only by JSON events.
struct War {
    state: State,
    replica: State,
    bodies: BTreeMap<Id, String>,
    now: Millis,
    ops: u32,
}

impl War {
    fn empty() -> Self {
        Self {
            state: State::default(),
            replica: State::default(),
            bodies: BTreeMap::new(),
            now: 1_000_000,
            ops: 0,
        }
    }

    /// Will (admin) and Alex (member), each with one device and one full agent.
    fn new() -> Self {
        let mut war = Self::empty();
        let op = war.op(&fp("will"));
        let d = create_workspace(
            &war.state,
            &op,
            WS,
            &key("will"),
            "Acme",
            "Will",
            "MacBook",
            false,
        );
        war.commit(d.unwrap());
        war.join("alex", Role::Member).unwrap();
        for owner in ["will", "alex"] {
            war.agent(owner, &format!("{owner}-bot"), Capability::all());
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
        let event = decision.event;
        for body in decision.bodies {
            self.bodies.insert(body.submission_id, body.markdown);
        }
        assert_eq!(self.state.apply(&event), Applied::Applied);
        let json = serde_json::to_string(&event).unwrap();
        self.replica.apply(&serde_json::from_str(&json).unwrap());
        assert_eq!(self.state, self.replica);
        event
    }

    fn invite(&mut self, by: &str, recipient: &str, role: Role) -> Result<SignedInvitation> {
        let op = self.op(&fp(by));
        let signed = SignedInvitation {
            invitation: Invitation {
                id: op.op_id.clone(),
                workspace_id: WS.into(),
                workspace_name: "Acme".into(),
                endpoint: "https://war.example.com".into(),
                inviter: key(by),
                recipient_id: fp(recipient),
                role,
                issued_at: self.now,
                expires_at: self.now + 60 * MIN,
                link_from: None,
            },
            signature: "s".repeat(86),
        };
        let command = Command::CreateInvite {
            invitation: signed.clone(),
        };
        let d = decide(&self.state, &op, command)?;
        self.commit(d);
        Ok(signed)
    }

    fn accept(&mut self, name: &str, invitation: &SignedInvitation) -> Result<Event> {
        let op = self.op(&fp(name));
        let d = join_workspace(&self.state, &op, WS, &key(name), invitation, name, "laptop")?;
        Ok(self.commit(d))
    }

    fn join(&mut self, name: &str, role: Role) -> Result<Event> {
        let invitation = self.invite("will", name, role)?;
        self.accept(name, &invitation)
    }

    fn agent(&mut self, owner: &str, name: &str, capabilities: BTreeSet<Capability>) {
        self.run(
            owner,
            Command::AuthorizeAgent {
                identity: key(name),
                label: name.into(),
                capabilities,
                expires_at: None,
            },
        )
        .unwrap();
    }

    fn run(&mut self, who: &str, command: Command) -> Result<Event> {
        let op = self.op(&fp(who));
        let before = self.state.clone();
        match decide(&self.state, &op, command) {
            Ok(d) => Ok(self.commit(d)),
            Err(e) => {
                assert_eq!(before, self.state);
                Err(e)
            }
        }
    }

    /// Runs a command and returns the created record's ID.
    fn make(&mut self, who: &str, command: Command) -> Id {
        self.run(who, command).unwrap().op_id
    }

    fn fails(&mut self, who: &str, command: Command, code: ErrorCode) {
        let error = self
            .run(who, command.clone())
            .expect_err(&format!("{who}: {command:?}"));
        assert_eq!(error.code, code, "{who}: {command:?}: {error}");
    }

    fn member(&self, who: &str) -> Id {
        self.state.identities[&fp(who)].member_id.clone()
    }
    fn to(&self, who: &str) -> Option<Target> {
        Some(Target::member(self.member(who)))
    }
    fn actor(&self, who: &str) -> Actor {
        self.state.identities[&fp(who)].actor()
    }
    fn inbox(&self, who: &str) -> Vec<(InboxKind, Id)> {
        inbox(&self.state, &self.actor(who), self.now, false)
            .into_iter()
            .map(|i| (i.kind, i.subject_id))
            .collect()
    }

    fn task(&mut self, who: &str, assignee: Option<Target>) -> Id {
        self.make(
            who,
            Command::CreateTask {
                title: "Research pricing".into(),
                body: "Compare **three** vendors".into(),
                project_id: None,
                priority: Priority::High,
                assignee,
            },
        )
    }
    fn status(&self, task: &str) -> TaskStatus {
        self.state.tasks[task].status_at(self.now)
    }
}

fn claim(task: &str) -> Command {
    Command::ClaimTask {
        task_id: task.into(),
        lease_ms: None,
    }
}
fn submit(task: &str, claim: Option<&str>, reviewers: Vec<Option<Target>>) -> Command {
    Command::SubmitWork {
        task_id: task.into(),
        claim_id: claim.map(Into::into),
        title: String::new(),
        body: "# Findings".into(),
        reviewers,
    }
}
fn verdict(review: &str, claim: Option<&str>, verdict: Verdict) -> Command {
    Command::SubmitReview {
        review_id: review.into(),
        claim_id: claim.map(Into::into),
        verdict,
        body: "Looks careful".into(),
    }
}
fn claim_review(review: &str) -> Command {
    Command::ClaimReview {
        review_id: review.into(),
        lease_ms: None,
    }
}
fn ask(task: &str, target: Option<Target>, blocking: bool) -> Command {
    Command::AskQuestion {
        task_id: task.into(),
        submission_id: None,
        target,
        blocking,
        body: "Which region?".into(),
    }
}
fn answer(question: &str) -> Command {
    Command::AnswerQuestion {
        question_id: question.into(),
        body: "EU".into(),
    }
}
fn done(task: &str, force: bool) -> Command {
    Command::CompleteTask {
        task_id: task.into(),
        note: None,
        force,
    }
}
fn assign(task: &str, assignee: Option<Target>) -> Command {
    Command::AssignTask {
        task_id: task.into(),
        assignee,
    }
}

/// The specification's definition of done.
#[test]
fn agents_of_two_people_collaborate_end_to_end() {
    let mut w = War::new();
    let task = w.task("will", w.to("alex"));
    assert_eq!(w.inbox("alex-bot"), [(InboxKind::Assigned, task.clone())]);
    assert_eq!(w.inbox("will-bot"), []);

    // Alex's agent claims, researches and requests a review from Will's side.
    let claim_id = w.make("alex-bot", claim(&task));
    assert_eq!(w.status(&task), TaskStatus::InProgress);
    let will = w.to("will");
    let v1 = w.make("alex-bot", submit(&task, Some(&claim_id), vec![will]));
    assert_eq!(w.status(&task), TaskStatus::InReview);
    assert_eq!(w.bodies[&v1], "# Findings");
    assert_eq!(w.state.submissions[&v1].title, "Research pricing");
    let review = format!("{v1}-0");
    assert!(
        w.inbox("will-bot")
            .contains(&(InboxKind::ReviewRequested, review.clone()))
    );

    // Will's agent reviews, asks a question back, and requests changes.
    let rc = w.make("will-bot", claim_review(&review));
    let q = w.make("will-bot", ask(&task, w.to("alex"), true));
    assert_eq!(w.status(&task), TaskStatus::InReview);
    assert!(
        w.inbox("alex-bot")
            .contains(&(InboxKind::QuestionAsked, q.clone()))
    );
    w.run("alex-bot", answer(&q)).unwrap();
    assert!(
        w.inbox("will-bot")
            .contains(&(InboxKind::QuestionAnswered, q))
    );
    w.run(
        "will-bot",
        verdict(&review, Some(&rc), Verdict::ChangesRequested),
    )
    .unwrap();
    assert_eq!(w.status(&task), TaskStatus::Open);
    assert!(
        w.inbox("alex-bot")
            .contains(&(InboxKind::ReviewCompleted, review))
    );
    w.fails("alex-bot", done(&task, false), ErrorCode::ReviewsPending);

    // Second revision, approved, completed by the assignee's agent.
    let claim_id = w.make("alex-bot", claim(&task));
    let will = w.to("will");
    let v2 = w.make("alex-bot", submit(&task, Some(&claim_id), vec![will]));
    assert_eq!(w.state.submissions[&v2].version, 2);
    assert_eq!(w.state.submissions[&v1].version, 1);
    w.run(
        "will-bot",
        verdict(&format!("{v2}-0"), None, Verdict::Approved),
    )
    .unwrap();
    w.run("alex-bot", done(&task, false)).unwrap();
    assert_eq!(w.status(&task), TaskStatus::Done);
    assert_eq!(w.state.tasks[&task].closed_by, Some(w.actor("alex-bot")));

    let detail = task_detail(&w.state, "#1").unwrap();
    assert_eq!(
        (
            detail.submissions.len(),
            detail.reviews.len(),
            detail.questions.len()
        ),
        (2, 2, 1)
    );
    assert_eq!(w.state.activity.len() as i64, w.state.seq);
}

#[test]
fn claims_are_exclusive_fenced_and_expire() {
    let mut w = War::new();
    let task = w.task("will", None);
    let first = w.make("alex-bot", claim(&task));
    for who in ["will", "will-bot", "alex", "alex-bot"] {
        w.fails(who, claim(&task), ErrorCode::AlreadyClaimed);
    }
    w.fails(
        "will-bot",
        submit(&task, None, vec![]),
        ErrorCode::AlreadyClaimed,
    );

    let renew = |id: &str, lease_ms| Command::RenewClaim {
        task_id: task.clone(),
        claim_id: id.into(),
        lease_ms,
    };
    w.now += 29 * MIN;
    w.run("alex-bot", renew(&first, None)).unwrap();
    w.fails("will-bot", renew(&first, None), ErrorCode::ClaimLost);
    w.fails("alex-bot", renew(&first, Some(1)), ErrorCode::Invalid);
    w.fails(
        "alex-bot",
        renew(&first, Some(limits::LEASE_MAX_MS + 1)),
        ErrorCode::Invalid,
    );

    // Exactly at expiry the lease is gone, without any write.
    w.now += 30 * MIN;
    assert_eq!(w.status(&task), TaskStatus::Open);
    assert_eq!(w.state.tasks[&task].status, TaskStatus::InProgress);
    w.fails("alex-bot", renew(&first, None), ErrorCode::ClaimLost);
    let second = w.make("will-bot", claim(&task));
    w.fails(
        "alex-bot",
        submit(&task, Some(&first), vec![]),
        ErrorCode::ClaimLost,
    );
    w.fails(
        "alex-bot",
        Command::ReleaseClaim {
            task_id: task.clone(),
        },
        ErrorCode::Forbidden,
    );
    w.run("will-bot", submit(&task, Some(&second), vec![]))
        .unwrap();
    assert_eq!(w.state.tasks[&task].claim, None);

    // A person may submit an unclaimed task directly.
    let other = w.task("will", None);
    w.run("alex", submit(&other, None, vec![])).unwrap();
}

#[test]
fn assignment_restricts_claims_and_reassignment_revokes_them() {
    let mut w = War::new();
    let task = w.task("will", w.to("alex"));
    w.fails("will-bot", claim(&task), ErrorCode::Forbidden);
    w.run("alex-bot", claim(&task)).unwrap();
    // Alex narrows the task to themselves: their agent keeps nothing it lost.
    w.run("will", assign(&task, w.to("will"))).unwrap();
    assert_eq!(w.state.tasks[&task].claim, None);
    assert_eq!(w.status(&task), TaskStatus::Open);
    w.fails("alex-bot", claim(&task), ErrorCode::Forbidden);
    w.fails("alex", assign(&task, w.to("alex")), ErrorCode::Forbidden);

    // Pinned to one agent: its owner may act, a sibling agent may not.
    w.agent("alex", "alex-bot2", Capability::all());
    let pinned = Some(Target {
        member_id: w.member("alex"),
        identity_id: Some(fp("alex-bot")),
    });
    let task = w.task("will", pinned);
    w.fails("alex-bot2", claim(&task), ErrorCode::Forbidden);
    assert_eq!(w.inbox("alex-bot2"), []);
    assert_eq!(w.inbox("alex"), [(InboxKind::Assigned, task.clone())]);
    w.run("alex", claim(&task)).unwrap();

    // Self-assignment of unassigned work, but not volunteering others.
    let free = w.task("will", None);
    w.fails("alex", assign(&free, w.to("will")), ErrorCode::Forbidden);
    w.run("alex", assign(&free, w.to("alex"))).unwrap();

    let mismatched = Some(Target {
        member_id: w.member("will"),
        identity_id: Some(fp("alex-bot")),
    });
    w.fails("will", assign(&free, mismatched), ErrorCode::Invalid);
    w.fails(
        "will",
        assign(&free, Some(Target::member("ghost"))),
        ErrorCode::NotFound,
    );
}

#[test]
fn blocking_question_preserves_task_state_and_lease() {
    let mut w = War::new();
    let task = w.task("will", w.to("alex"));
    let c = w.make("alex-bot", claim(&task));
    let q1 = w.make("alex-bot", ask(&task, None, true));
    let q2 = w.make("alex-bot", ask(&task, None, true));
    assert_eq!(
        w.state.questions[&q1].target,
        w.to("will"),
        "defaults to the task creator"
    );

    w.now += 48 * 60 * MIN;
    assert_eq!(w.status(&task), TaskStatus::InProgress);
    w.fails("alex", claim(&task), ErrorCode::AlreadyClaimed);
    w.fails("alex-bot", done(&task, false), ErrorCode::Blocked);

    w.fails("alex-bot", answer(&q1), ErrorCode::Forbidden);
    w.run("will", answer(&q1)).unwrap();
    assert_eq!(w.state.tasks[&task].blocking_questions, 1);
    w.run(
        "alex-bot",
        Command::WithdrawQuestion {
            question_id: q2.clone(),
        },
    )
    .unwrap();
    w.fails("will", answer(&q2), ErrorCode::Conflict);
    w.fails("will", answer(&q1), ErrorCode::Conflict);

    // Work resumes on the same claim with a fresh lease.
    w.now += 29 * MIN;
    w.run("alex-bot", submit(&task, Some(&c), vec![])).unwrap();

    // A lapsed claim is not revived by a late question.
    let task = w.task("will", None);
    let stale = w.make("alex-bot", claim(&task));
    w.now += 31 * MIN;
    w.run("alex-bot", ask(&task, None, true)).unwrap();
    assert_eq!(w.state.tasks[&task].claim, None);
    w.fails(
        "alex-bot",
        submit(&task, Some(&stale), vec![]),
        ErrorCode::ClaimLost,
    );

    // Bystanders can ask, not block.
    w.join("sam", Role::Member).unwrap();
    w.fails("sam", ask(&task, None, true), ErrorCode::Forbidden);
    w.run("sam", ask(&task, None, false)).unwrap();
}

#[test]
fn an_agent_question_defaults_to_its_own_creator_principal() {
    let mut w = War::new();
    let task = w.task("will", w.to("will"));
    let q = w.make("will-bot", ask(&task, None, true));
    assert_eq!(w.state.questions[&q].target, w.to("will"));
    assert!(
        w.inbox("will")
            .contains(&(InboxKind::QuestionAsked, q.clone()))
    );
    assert!(!w.inbox("will-bot").contains(&(InboxKind::QuestionAsked, q)));
}

#[test]
fn reviews_are_independent_and_version_specific() {
    let mut w = War::new();
    w.join("sam", Role::Member).unwrap();
    let task = w.task("will", None);
    let v1 = w.make(
        "alex-bot",
        submit(&task, None, vec![None, None, w.to("sam")]),
    );
    let r = |n: u32| format!("{v1}-{n}");

    w.fails("alex-bot", claim_review(&r(0)), ErrorCode::Forbidden);
    w.fails("will", claim_review(&r(2)), ErrorCode::Forbidden);
    let a = w.make("will-bot", claim_review(&r(0)));
    w.fails("sam", claim_review(&r(0)), ErrorCode::AlreadyClaimed);
    // One slot per principal and revision, but slots are independent.
    assert_eq!(w.inbox("will-bot"), [(InboxKind::ReviewRequested, r(0))]);
    assert!(
        inbox_item(
            &w.state,
            &w.actor("will-bot"),
            &format!("review:{}", r(1)),
            w.now
        )
        .unwrap()
        .is_none()
    );
    w.fails("will-bot", claim_review(&r(1)), ErrorCode::Conflict);
    w.run("alex", claim_review(&r(1))).unwrap();
    w.run("sam", verdict(&r(2), None, Verdict::Approved))
        .unwrap();
    w.fails(
        "sam",
        verdict(&r(2), None, Verdict::Approved),
        ErrorCode::Conflict,
    );

    // Review leases expire too.
    w.now += 31 * MIN;
    w.fails(
        "will-bot",
        verdict(&r(0), Some(&a), Verdict::Approved),
        ErrorCode::ClaimLost,
    );
    let a = w.make("will-bot", claim_review(&r(0)));

    // A new revision supersedes: unclaimed slots leave the inbox, the reviewer
    // at work can still finish, and the verdict does not touch the task.
    let c = w.make("alex-bot", claim(&task));
    let v2 = w.make("alex-bot", submit(&task, Some(&c), vec![]));
    assert!(
        !w.inbox("will")
            .contains(&(InboxKind::ReviewRequested, r(1)))
    );
    w.fails("will", claim_review(&r(1)), ErrorCode::Conflict);
    w.run(
        "will-bot",
        verdict(&r(0), Some(&a), Verdict::ChangesRequested),
    )
    .unwrap();
    assert_eq!(w.status(&task), TaskStatus::InReview);
    let stale = Command::RequestReviews {
        submission_id: v1.clone(),
        reviewers: vec![None],
        instructions: String::new(),
    };
    w.fails("will", stale, ErrorCode::Conflict);

    let request = |n| Command::RequestReviews {
        submission_id: v2.clone(),
        reviewers: vec![None; n],
        instructions: "Check the sources".into(),
    };
    w.fails("sam", request(1), ErrorCode::Forbidden);
    w.fails("will", request(0), ErrorCode::Invalid);
    w.fails(
        "will",
        request(limits::REVIEWERS_PER_REQUEST + 1),
        ErrorCode::LimitExceeded,
    );
    let op = w.make("will", request(1));
    w.fails("alex-bot", done(&task, false), ErrorCode::ReviewsPending);
    let withdraw = Command::WithdrawReview {
        review_id: format!("{op}-0"),
    };
    w.fails("sam", withdraw.clone(), ErrorCode::Forbidden);
    w.run("will", withdraw).unwrap();
    w.run("alex-bot", done(&task, false)).unwrap();

    let empty = Command::SubmitReview {
        review_id: r(1),
        claim_id: None,
        verdict: Verdict::Approved,
        body: String::new(),
    };
    w.fails("alex", empty, ErrorCode::Conflict); // closed
}

#[test]
fn completion_authority_force_and_reopen() {
    let mut w = War::new();
    w.join("sam", Role::Member).unwrap();
    let task = w.task("alex", None);
    w.fails("sam", done(&task, false), ErrorCode::Forbidden);
    w.run("sam", claim(&task)).unwrap();
    w.fails("alex", done(&task, false), ErrorCode::AlreadyClaimed);
    w.run("sam", ask(&task, None, true)).unwrap();
    w.fails("sam", done(&task, true), ErrorCode::Forbidden);
    w.fails("alex-bot", done(&task, true), ErrorCode::Forbidden);
    w.run("alex", done(&task, true)).unwrap();
    assert_eq!(
        (w.status(&task), &w.state.tasks[&task].claim),
        (TaskStatus::Done, &None)
    );

    for command in [
        claim(&task),
        submit(&task, None, vec![]),
        done(&task, false),
    ] {
        w.fails("alex", command, ErrorCode::Conflict);
    }
    w.run(
        "alex",
        Command::AddComment {
            task_id: task.clone(),
            body: "Thanks".into(),
        },
    )
    .unwrap();
    w.run(
        "alex",
        Command::ReopenTask {
            task_id: task.clone(),
        },
    )
    .unwrap();
    let t = &w.state.tasks[&task];
    assert_eq!(
        (t.status, t.closed_at, t.comment_count),
        (TaskStatus::Open, None, 1)
    );
    let cancel = Command::CancelTask {
        task_id: task.clone(),
        note: Some("Obsolete".into()),
    };
    w.fails("sam", cancel.clone(), ErrorCode::Forbidden);
    w.run("will", cancel).unwrap();
    assert_eq!(w.status(&task), TaskStatus::Cancelled);
}

#[test]
fn agents_cannot_exceed_or_elevate_their_delegation() {
    let mut w = War::new();
    let will = w.member("will");
    // Will is an admin; the agent is not.
    let forbidden = [
        Command::RenameWorkspace {
            name: "Mine".into(),
        },
        Command::SetMemberRole {
            member_id: w.member("alex"),
            role: Role::Admin,
        },
        Command::RevokeMember {
            member_id: w.member("alex"),
        },
        Command::RenameMember {
            member_id: will.clone(),
            name: "Bot".into(),
        },
        Command::AuthorizeDevice {
            member_id: will,
            identity: key("x"),
            label: "x".into(),
        },
        Command::AuthorizeAgent {
            identity: key("x"),
            label: "x".into(),
            capabilities: Capability::all(),
            expires_at: None,
        },
        Command::UpdateAgent {
            identity_id: fp("will-bot"),
            label: "x".into(),
            capabilities: Capability::all(),
            expires_at: None,
        },
        Command::ReplaceKey {
            identity_id: fp("will-bot"),
            replacement: key("x"),
        },
        Command::RevokeIdentity {
            identity_id: fp("will"),
        },
        Command::CreateProject {
            name: "P".into(),
            description: String::new(),
        },
    ];
    for command in forbidden {
        w.fails("will-bot", command, ErrorCode::Forbidden);
    }
    assert!(w.invite("will-bot", "eve", Role::Admin).is_err());

    // Each capability gates its own commands.
    let task = w.task("alex", None);
    w.agent("alex", "reader", BTreeSet::new());
    w.agent("alex", "critic", [Capability::Review].into());
    let create = Command::CreateTask {
        title: "T".into(),
        body: String::new(),
        project_id: None,
        priority: Priority::Normal,
        assignee: None,
    };
    let v = w.make("will", submit(&task, None, vec![None]));
    for command in [
        create,
        claim(&task),
        ask(&task, None, false),
        done(&task, false),
        claim_review(&format!("{v}-0")),
    ] {
        w.fails("reader", command.clone(), ErrorCode::Forbidden);
        if !matches!(command, Command::ClaimReview { .. }) {
            w.fails("critic", command, ErrorCode::Forbidden);
        }
    }
    w.run("critic", claim_review(&format!("{v}-0"))).unwrap();

    // Members manage only their own agents; expiry applies per operation.
    let update = |expires_at| Command::UpdateAgent {
        identity_id: fp("alex-bot"),
        label: "short-lived".into(),
        capabilities: Capability::all(),
        expires_at,
    };
    w.join("sam", Role::Member).unwrap();
    w.fails("sam", update(None), ErrorCode::Forbidden);
    w.fails("alex", update(Some(w.now)), ErrorCode::Invalid);
    w.run("alex", update(Some(w.now + MIN))).unwrap();
    w.run("alex-bot", ask(&task, None, false)).unwrap();
    w.now += MIN;
    w.fails("alex-bot", ask(&task, None, false), ErrorCode::Revoked);
}

#[test]
fn invitations_are_registered_recipient_bound_expiring_and_single_use() {
    let mut w = War::new();
    assert_eq!(
        w.invite("alex", "eve", Role::Member).unwrap_err().code,
        ErrorCode::Forbidden
    );
    assert_eq!(
        w.invite("will", "alex", Role::Admin).unwrap_err().code,
        ErrorCode::AlreadyMember
    );

    let code = |r: Result<Event>| r.unwrap_err().code;
    let invitation = w.invite("will", "eve", Role::Member).unwrap();
    assert_eq!(code(w.accept("mallory", &invitation)), ErrorCode::Forbidden);
    let mut forged = invitation.clone();
    forged.invitation.role = Role::Admin;
    assert_eq!(code(w.accept("eve", &forged)), ErrorCode::InviteUnavailable);
    w.accept("eve", &invitation).unwrap();
    assert_eq!(w.state.members[&w.member("eve")].role, Role::Member);
    assert_eq!(code(w.accept("eve", &invitation)), ErrorCode::AlreadyMember);
    let revoke = Command::RevokeInvite {
        invite_id: invitation.invitation.id.clone(),
    };
    w.fails("will", revoke, ErrorCode::Conflict);

    let expired = w.invite("will", "late", Role::Member).unwrap();
    w.now += 60 * MIN;
    assert_eq!(code(w.accept("late", &expired)), ErrorCode::InviteExpired);

    let revoked = w.invite("will", "late", Role::Member).unwrap();
    let id = revoked.invitation.id.clone();
    w.run("will", Command::RevokeInvite { invite_id: id })
        .unwrap();
    assert_eq!(
        code(w.accept("late", &revoked)),
        ErrorCode::InviteUnavailable
    );

    // An invitation dies with its inviter's admin role.
    w.run(
        "will",
        Command::SetMemberRole {
            member_id: w.member("alex"),
            role: Role::Admin,
        },
    )
    .unwrap();
    let orphan = w.invite("alex", "late", Role::Admin).unwrap();
    w.run(
        "will",
        Command::SetMemberRole {
            member_id: w.member("alex"),
            role: Role::Member,
        },
    )
    .unwrap();
    assert_eq!(
        code(w.accept("late", &orphan)),
        ErrorCode::InviteUnavailable
    );

    // The proven key must match the joining identity.
    let fresh = w.invite("will", "late", Role::Member).unwrap();
    let op = w.op(&fp("mallory"));
    let stolen = join_workspace(&w.state, &op, WS, &key("late"), &fresh, "Late", "pc");
    assert_eq!(stolen.unwrap_err().code, ErrorCode::Unauthenticated);
}

#[test]
fn revocation_cuts_access_and_frees_work() {
    let mut w = War::new();
    let task = w.task("will", None);
    let review_task = w.task("will", None);
    let v = w.make("will", submit(&review_task, None, vec![None]));
    w.run("alex-bot", claim(&task)).unwrap();
    w.run("alex", claim_review(&format!("{v}-0"))).unwrap();

    w.fails(
        "alex",
        Command::RevokeMember {
            member_id: w.member("will"),
        },
        ErrorCode::Forbidden,
    );
    let event = w
        .run(
            "will",
            Command::RevokeMember {
                member_id: w.member("alex"),
            },
        )
        .unwrap();
    let revoked: BTreeSet<_> = event.revoked_identities().collect();
    assert_eq!(revoked, [fp("alex").as_str(), &fp("alex-bot")].into());
    assert_eq!(w.state.tasks[&task].claim, None);
    assert_eq!(w.state.tasks[&task].status, TaskStatus::Open);
    assert_eq!(w.state.reviews[&format!("{v}-0")].claim, None);
    for who in ["alex", "alex-bot"] {
        w.fails(who, claim(&task), ErrorCode::Revoked);
    }
    w.fails("will", assign(&task, w.to("alex")), ErrorCode::Conflict);
    w.fails("stranger", claim(&task), ErrorCode::Unauthenticated);

    // The last administrator with a device cannot disappear.
    let will = w.member("will");
    w.fails(
        "will",
        Command::RevokeMember {
            member_id: will.clone(),
        },
        ErrorCode::Conflict,
    );
    let demote = Command::SetMemberRole {
        member_id: will.clone(),
        role: Role::Member,
    };
    w.fails("will", demote, ErrorCode::Conflict);
    let drop_laptop = Command::RevokeIdentity {
        identity_id: fp("will"),
    };
    w.fails("will", drop_laptop.clone(), ErrorCode::Conflict);
    let phone = Command::AuthorizeDevice {
        member_id: will,
        identity: key("phone"),
        label: "Phone".into(),
    };
    w.run("will", phone.clone()).unwrap();
    w.fails("will", phone, ErrorCode::AlreadyMember);
    w.run("will", claim(&task)).unwrap();
    w.run("phone", drop_laptop).unwrap();
    assert_eq!(
        w.state.tasks[&task].claim, None,
        "work of a revoked device is released"
    );
    w.fails("will", claim(&task), ErrorCode::Revoked);
}

#[test]
fn replacing_a_key_keeps_membership_and_claims() {
    let mut w = War::new();
    let task = w.task("will", None);
    let c = w.make("alex-bot", claim(&task));
    let swap = |from: &str, to: &str| Command::ReplaceKey {
        identity_id: fp(from),
        replacement: key(to),
    };
    w.fails("alex", swap("will", "x"), ErrorCode::Forbidden);
    w.fails("alex", swap("alex", "will"), ErrorCode::AlreadyMember);
    let event = w.run("alex", swap("alex-bot", "alex-bot-2")).unwrap();
    assert_eq!(
        event.revoked_identities().collect::<Vec<_>>(),
        [fp("alex-bot")]
    );
    w.fails(
        "alex-bot",
        submit(&task, Some(&c), vec![]),
        ErrorCode::Revoked,
    );
    w.run("alex-bot-2", submit(&task, Some(&c), vec![]))
        .unwrap();
    // Even the only administrator device can rotate.
    w.run("will", swap("will", "will-2")).unwrap();
    assert!(
        authorize(&w.state, &fp("will-2"), w.now)
            .unwrap()
            .is_admin()
    );
    assert_eq!(
        authorize(&w.state, &fp("will"), w.now).unwrap_err().code,
        ErrorCode::Revoked
    );
}

#[test]
fn inbox_acks_are_per_principal_and_items_resurface() {
    let mut w = War::new();
    let task = w.task("will", w.to("alex"));
    let items = |w: &War, who: &str, all| inbox(&w.state, &w.actor(who), w.now, all);
    let id = items(&w, "alex", false)[0].id.clone();
    let ack = |id: &str| Command::AckInbox {
        item_ids: vec![id.into(), "gone:x".into()],
    };
    w.fails("will", ack(&id), ErrorCode::NotFound);
    w.run("alex-bot", ack(&id)).unwrap();
    assert!(
        items(&w, "alex-bot", false)[0].acked,
        "actionable items stay, marked"
    );
    assert!(!items(&w, "alex", false)[0].acked);

    w.now += 1;
    w.run("will", assign(&task, w.to("alex"))).unwrap();
    assert!(
        !items(&w, "alex-bot", false)[0].acked,
        "reassignment surfaces again"
    );

    // Notifications disappear once acked.
    w.run("alex-bot", submit(&task, None, vec![])).unwrap();
    assert_eq!(
        w.inbox("will"),
        [(InboxKind::SubmissionReceived, task.clone())]
    );
    let q = w.make("alex-bot", ask(&task, None, false));
    w.run("will", answer(&q)).unwrap();
    assert_eq!(
        w.inbox("alex-bot"),
        [(InboxKind::QuestionAnswered, q.clone())]
    );
    assert_eq!(
        w.inbox("alex"),
        w.inbox("alex-bot"),
        "owners follow their agents"
    );
    w.run("alex-bot", ack(&format!("answer:{q}"))).unwrap();
    assert_eq!(w.inbox("alex-bot"), []);
    assert_eq!(items(&w, "alex-bot", true).len(), 1);
    assert_eq!(w.inbox("alex").len(), 1);

    // Resolving a single item agrees with the derived list.
    for who in ["will", "will-bot", "alex", "alex-bot"] {
        for item in items(&w, who, true) {
            let found = inbox_item(&w.state, &w.actor(who), &item.id, w.now)
                .unwrap()
                .unwrap();
            assert_eq!(
                found,
                InboxItem {
                    acked: false,
                    ..item
                }
            );
        }
    }
}

#[test]
fn input_is_bounded_and_validated() {
    let mut w = War::new();
    let create = |title: &str, body: String, project_id: Option<Id>| Command::CreateTask {
        title: title.into(),
        body,
        project_id,
        priority: Priority::Normal,
        assignee: None,
    };
    let long = "x".repeat(limits::TITLE_MAX + 1);
    for title in ["", "   ", "two\nlines", "esc\u{1b}[2J", &long] {
        w.fails(
            "will",
            create(title, String::new(), None),
            ErrorCode::Invalid,
        );
    }
    let huge = "x".repeat(limits::TEXT_MAX + 1);
    w.fails("will", create("T", huge, None), ErrorCode::LimitExceeded);
    w.fails("will", create("T", "a\0b".into(), None), ErrorCode::Invalid);
    w.fails(
        "will",
        create("T", String::new(), Some("nope".into())),
        ErrorCode::NotFound,
    );

    let p = w.make(
        "will",
        Command::CreateProject {
            name: "Pricing".into(),
            description: "".into(),
        },
    );
    let archive = Command::UpdateProject {
        project_id: p.clone(),
        name: None,
        description: None,
        archived: Some(true),
    };
    w.fails("alex", archive.clone(), ErrorCode::Forbidden);
    w.run("will", archive).unwrap();
    w.fails(
        "will",
        create("T", String::new(), Some(p)),
        ErrorCode::Conflict,
    );

    let mut op = w.op(&fp("will"));
    for bad in [
        "short",
        "has spaces in the id",
        &"x".repeat(limits::OP_ID_MAX + 1),
    ] {
        op.op_id = bad.into();
        let error = decide(&w.state, &op, create("T", String::new(), None)).unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid);
    }
    // A created ID never overwrites an existing record.
    let task = w.task("will", None);
    op.op_id = task;
    let error = decide(&w.state, &op, create("T", String::new(), None)).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
}

#[test]
fn replicas_detect_duplicates_and_gaps_and_load_snapshots() {
    let mut w = War::new();
    let mut client = w.state.clone();
    w.task("will", None);
    let missed = w.state.clone();
    let task = w.task("will", None);
    let event = Event {
        op_id: task.clone(),
        activity: w.state.activity.back().unwrap().clone(),
        changes: vec![Change::Task(w.state.tasks[&task].clone())],
    };
    let before = client.clone();
    assert_eq!(client.apply(&event), Applied::Gap);
    assert_eq!(client, before);
    client = missed;
    assert_eq!(client.apply(&event), Applied::Applied);
    assert_eq!(client.apply(&event), Applied::Duplicate);
    assert_eq!(client, w.state);

    let page = |first, last, changes| SnapshotPage {
        seq: 9,
        first,
        last,
        changes,
        activity: vec![],
    };
    let t = |id: &str| {
        Change::Task(Task {
            id: id.into(),
            ..w.state.tasks[&task].clone()
        })
    };
    assert!(!client.load_page(page(true, false, vec![t("a")])));
    assert!(client.load_page(page(false, true, vec![t("b")])));
    assert_eq!(
        (client.seq, client.tasks.len(), client.members.len()),
        (9, 2, 0)
    );
}

#[test]
fn a_backup_restores_into_a_new_workspace_with_the_same_memberships() {
    let mut old = War::new();
    let task = old.task("will", old.to("alex"));
    let v = old.make("alex-bot", submit(&task, None, vec![old.to("will")]));
    old.run("will", ask(&task, None, true)).unwrap();
    let s = &old.state;
    let mut changes: Vec<Change> = vec![Change::Workspace(s.workspace.clone().unwrap())];
    // Children first, to prove ordering does not matter within a command.
    changes.extend(s.questions.values().cloned().map(Change::Question));
    changes.extend(s.reviews.values().cloned().map(Change::Review));
    changes.extend(s.submissions.values().cloned().map(Change::Submission));
    changes.extend(s.tasks.values().cloned().map(Change::Task));
    changes.extend(s.invites.values().cloned().map(Change::Invite));
    changes.extend(s.identities.values().cloned().map(Change::Identity));
    changes.extend(s.members.values().cloned().map(Change::Member));
    let bodies = vec![SubmissionBody {
        submission_id: v.clone(),
        markdown: old.bodies[&v].clone(),
    }];

    let mut new = War::empty();
    new.now = old.now;
    let op = Op {
        op_id: old.member("will"),
        ..new.op(&fp("will"))
    };
    let d = create_workspace(
        &new.state,
        &op,
        "acme-2",
        &key("will"),
        "Acme",
        "Will",
        "MacBook",
        true,
    );
    new.commit(d.unwrap());
    new.ops = 1_000;
    new.fails("will", claim(&task), ErrorCode::Conflict);
    let restore = |changes: &[Change], bodies: &[SubmissionBody]| Command::Restore {
        changes: changes.to_vec(),
        bodies: bodies.to_vec(),
    };
    new.fails("will", restore(&changes, &[]), ErrorCode::Invalid);
    new.fails("will", restore(&changes[1..2], &[]), ErrorCode::Invalid);
    new.run("will", restore(&changes, &bodies)).unwrap();
    new.fails("alex", Command::FinishRestore, ErrorCode::Forbidden);
    new.run("will", Command::FinishRestore).unwrap();
    new.fails("will", Command::FinishRestore, ErrorCode::Conflict);

    assert_eq!(new.state.tasks, old.state.tasks);
    assert_eq!(
        new.state.members.keys().collect::<Vec<_>>(),
        old.state.members.keys().collect::<Vec<_>>()
    );
    assert_eq!(new.bodies, old.bodies);
    assert_eq!(new.state.workspace.as_ref().unwrap().id, "acme-2");
    assert!(new.state.invites.is_empty());
    new.run(
        "will-bot",
        verdict(&format!("{v}-0"), None, Verdict::Approved),
    )
    .unwrap();
    let next = new.task("alex", None);
    assert_eq!(new.state.tasks[&next].number, 2);
}

/// Restores `changes` into a fresh workspace founded by Will.
fn restoring() -> War {
    let mut w = War::empty();
    let op = w.op(&fp("will"));
    let d = create_workspace(
        &w.state,
        &op,
        WS,
        &key("will"),
        "Acme",
        "Will",
        "MacBook",
        true,
    );
    w.commit(d.unwrap());
    w
}

#[test]
fn restore_never_replaces_a_record_or_revision() {
    let mut old = War::new();
    let task = old.task("will", None);
    let v = old.make("alex-bot", submit(&task, None, vec![None]));
    let s = old.state.submissions[&v].clone();
    let t = old.state.tasks[&task].clone();
    let review = old.state.reviews[&format!("{v}-0")].clone();
    let restore = |records: Vec<Change>, bodies: &[(&str, &str)]| Command::Restore {
        changes: records,
        bodies: bodies
            .iter()
            .map(|(id, md)| SubmissionBody {
                submission_id: (*id).into(),
                markdown: (*md).into(),
            })
            .collect(),
    };
    let sub = |s: &Submission| Change::Submission(s.clone());

    let mut w = restoring();
    w.run(
        "will",
        restore(
            vec![Change::Task(t.clone()), sub(&s)],
            &[(&v, "# Findings")],
        ),
    )
    .unwrap();

    // Same metadata, other body of equal length: accepted as a resend, not stored.
    let event = w
        .run("will", restore(vec![sub(&s)], &[(&v, "# Tampered")]))
        .unwrap();
    assert_eq!(event.changes, []);
    assert_eq!(w.bodies[&v], "# Findings");
    // Same ID, other content.
    let edited = Submission {
        title: "Edited".into(),
        ..s.clone()
    };
    w.fails(
        "will",
        restore(vec![sub(&edited)], &[(&v, "# Findings")]),
        ErrorCode::Conflict,
    );
    // Other ID, same revision: against the store, and within one batch.
    let twin = Submission {
        id: "twin".into(),
        ..s.clone()
    };
    w.fails(
        "will",
        restore(vec![sub(&twin)], &[("twin", "# Findings")]),
        ErrorCode::Conflict,
    );
    let both = restore(
        vec![Change::Task(t.clone()), sub(&s), sub(&twin)],
        &[(&v, "# Findings"), ("twin", "# Findings")],
    );
    restoring().fails("will", both, ErrorCode::Conflict);
    // A revision the task counter would later hand out again.
    let beyond = Submission {
        id: "beyond".into(),
        version: 2,
        ..s.clone()
    };
    w.fails(
        "will",
        restore(vec![sub(&beyond)], &[("beyond", "# Findings")]),
        ErrorCode::Invalid,
    );
    let rewound = Task {
        latest_version: 0,
        ..t
    };
    w.fails(
        "will",
        restore(vec![Change::Task(rewound)], &[]),
        ErrorCode::Conflict,
    );
    // A review cannot misattribute the author to dodge the self-review rule.
    let forged = Review {
        author: w.actor("will"),
        ..review
    };
    w.fails(
        "will",
        restore(vec![Change::Review(forged)], &[]),
        ErrorCode::Invalid,
    );
}

/// Member IDs are client chosen, agent principals are fingerprints. If they
/// could coincide, a person could inherit an agent's claims, acks and reviews.
#[test]
fn people_and_agents_never_share_a_principal() {
    let mut w = War::new();
    let invitation = w.invite("will", "eve", Role::Member).unwrap();
    let mut op = w.op(&fp("eve"));
    op.op_id = fp("alex-bot");
    let join =
        |op: &Op, w: &War| join_workspace(&w.state, op, WS, &key("eve"), &invitation, "Eve", "pc");
    assert_eq!(join(&op, &w).unwrap_err().code, ErrorCode::Invalid);
    let found = create_workspace(
        &State::default(),
        &op,
        WS,
        &key("eve"),
        "Acme",
        "Eve",
        "pc",
        false,
    );
    assert_eq!(found.unwrap_err().code, ErrorCode::Invalid);
    op.op_id = "op-eve-0000000000".into();
    join(&op, &w).unwrap();

    // Restore cannot introduce one either, nor a key with a non-fingerprint ID.
    let mut r = restoring();
    let member = Member {
        id: fp("alex-bot"),
        ..w.state.members[&w.member("alex")].clone()
    };
    let command = Command::Restore {
        changes: vec![Change::Member(member)],
        bodies: vec![],
    };
    r.fails("will", command, ErrorCode::Invalid);
    let mut agent = w.state.identities[&fp("will-bot")].clone();
    agent.public.id = r.member("will");
    agent.member_id = r.member("will");
    let command = Command::Restore {
        changes: vec![Change::Identity(agent.clone())],
        bodies: vec![],
    };
    r.fails("will", command, ErrorCode::Invalid);
    let public = agent.public;
    let delegate = Command::AuthorizeAgent {
        identity: public,
        label: "x".into(),
        capabilities: Capability::all(),
        expires_at: None,
    };
    w.fails("will", delegate, ErrorCode::Invalid);

    let principals: BTreeSet<_> = w
        .state
        .identities
        .values()
        .map(|i| {
            (
                i.actor().principal_id().to_owned(),
                i.kind == ActorKind::Agent,
            )
        })
        .collect();
    assert!(
        principals
            .iter()
            .all(|(id, agent)| is_fingerprint(id) == *agent)
    );
}

#[test]
fn self_review_is_judged_by_principal_not_device() {
    let mut w = War::new();
    let alex = w.member("alex");
    let phone = Command::AuthorizeDevice {
        member_id: alex,
        identity: key("alex-phone"),
        label: "Phone".into(),
    };
    w.run("alex", phone).unwrap();
    let task = w.task("will", None);

    // A person cannot review their own work from another device.
    let v = w.make("alex", submit(&task, None, vec![None]));
    let r = format!("{v}-0");
    w.fails("alex-phone", claim_review(&r), ErrorCode::Forbidden);
    w.fails(
        "alex-phone",
        verdict(&r, None, Verdict::Approved),
        ErrorCode::Forbidden,
    );
    assert!(
        !w.inbox("alex-phone")
            .contains(&(InboxKind::ReviewRequested, r.clone()))
    );
    // Their agent is a separate reviewer, and the reverse holds too.
    w.run("alex-bot", verdict(&r, None, Verdict::Approved))
        .unwrap();
    let v = w.make("alex-bot", submit(&task, None, vec![None]));
    let own = Some(Target {
        member_id: w.member("alex"),
        identity_id: Some(fp("alex-bot")),
    });
    let request = Command::RequestReviews {
        submission_id: v.clone(),
        reviewers: vec![own],
        instructions: String::new(),
    };
    w.fails("alex", request, ErrorCode::Invalid);
    w.run(
        "alex-phone",
        verdict(&format!("{v}-0"), None, Verdict::Approved),
    )
    .unwrap();

    // One person's devices share a claim.
    let task = w.task("will", None);
    let c = w.make("alex", claim(&task));
    w.fails(
        "alex-bot",
        submit(&task, Some(&c), vec![]),
        ErrorCode::ClaimLost,
    );
    w.run("alex-phone", submit(&task, Some(&c), vec![]))
        .unwrap();
}

#[test]
fn a_revoked_holder_does_not_keep_a_blocked_task() {
    let mut w = War::new();
    let task = w.task("will", None);
    w.run("alex-bot", claim(&task)).unwrap();
    let q = w.make("alex-bot", ask(&task, None, true));
    w.run(
        "alex",
        Command::RevokeIdentity {
            identity_id: fp("alex-bot"),
        },
    )
    .unwrap();
    let t = &w.state.tasks[&task];
    assert_eq!(
        (t.status, &t.claim, t.blocking_questions),
        (TaskStatus::Open, &None, 1)
    );
    let c = w.make("will-bot", claim(&task));
    w.now += 60 * MIN;
    w.run("will", answer(&q)).unwrap();
    w.run("will-bot", submit(&task, Some(&c), vec![])).unwrap();
}

#[test]
fn views_filter_search_and_count() {
    let mut w = War::new();
    let a = w.task("will", w.to("alex"));
    let b = w.make(
        "alex",
        Command::CreateTask {
            title: "Überprüfung der Verträge".into(),
            body: format!("{} İstanbul office lease", "padding ".repeat(30)),
            project_id: None,
            priority: Priority::Low,
            assignee: None,
        },
    );
    w.run("alex-bot", claim(&a)).unwrap();
    let list = |f: TaskFilter| -> Vec<Id> {
        list_tasks(&w.state, &f, w.now)
            .iter()
            .map(|t| t.id.clone())
            .collect()
    };
    assert_eq!(list(TaskFilter::default()), [b.as_str(), &a]);
    assert_eq!(
        list(TaskFilter {
            statuses: vec![TaskStatus::Open],
            ..Default::default()
        }),
        [b.as_str()]
    );
    assert_eq!(
        list(TaskFilter {
            unassigned: true,
            ..Default::default()
        }),
        [b.as_str()]
    );
    let alex = Some(w.member("alex"));
    assert_eq!(
        list(TaskFilter {
            claimed_by_member_id: alex.clone(),
            ..Default::default()
        }),
        [a.as_str()]
    );
    assert_eq!(
        list(TaskFilter {
            assignee_member_id: alex,
            ..Default::default()
        }),
        [a.as_str()]
    );
    assert_eq!(
        list(TaskFilter {
            min_priority: Some(Priority::High),
            ..Default::default()
        }),
        [a.as_str()]
    );
    assert_eq!(
        list(TaskFilter {
            text: Some("VENDORS research".into()),
            ..Default::default()
        }),
        [a.as_str()]
    );
    assert_eq!(
        list(TaskFilter {
            before_number: Some(2),
            limit: Some(1),
            ..Default::default()
        }),
        [a.as_str()]
    );
    assert_eq!(
        serde_json::from_str::<TaskFilter>("{}").unwrap(),
        TaskFilter::default()
    );

    let hits = search(&w.state, "überprüfung", 10);
    assert_eq!((hits.len(), &hits[0].id), (1, &b));
    // The match follows `İ`, whose lowercase form is longer.
    assert!(
        search(&w.state, "office", 10)[0]
            .snippet
            .contains("office lease")
    );
    assert!(search(&w.state, "  ", 10).is_empty());

    let s = status(&w.state, w.now);
    assert_eq!((s.open, s.in_progress, s.members, s.agents), (1, 1, 2, 2));
    assert_eq!(w.state.find_task("2").unwrap().id, b);
    assert_eq!(snippet("a  b\nc", 10), "a b c");
    assert!(snippet(&"é".repeat(50), 10).len() <= 10);
}

/// These bytes are signed. Changing them invalidates every identity and invite.
#[test]
fn signing_input_is_frozen() {
    assert_eq!(
        signing_bytes("d", &["ab", ""]),
        b"\0\0\0\x01d\0\0\0\x02ab\0\0\0\0"
    );
    assert_ne!(
        signing_bytes("d", &["ab", "c"]),
        signing_bytes("d", &["a", "bc"])
    );
    let challenge = Challenge {
        session_id: "s".into(),
        workspace_id: "w".into(),
        nonce: "n".into(),
        expires_at: 5,
    };
    assert_eq!(
        challenge.signing_bytes("i", AuthPurpose::JoinWorkspace, "h:8443"),
        b"\0\0\0\x10war-room/auth/v1\0\0\0\x01s\0\0\0\x01w\0\0\0\x01n\0\0\0\x015\
          \0\0\0\x01i\0\0\0\x0ejoin_workspace\0\0\0\x06h:8443"
    );
    // A signature is good for one server and one purpose only.
    let sign = |purpose, authority| challenge.signing_bytes("i", purpose, authority);
    let base = sign(AuthPurpose::Authenticate, "war.example.com");
    assert_ne!(base, sign(AuthPurpose::Authenticate, "evil.example.com"));
    assert_ne!(
        base,
        sign(AuthPurpose::Authenticate, "war.example.com:8443")
    );
    assert_ne!(base, sign(AuthPurpose::CreateWorkspace, "war.example.com"));

    let invitation = Invitation {
        id: "v".into(),
        workspace_id: "w".into(),
        workspace_name: "W".into(),
        endpoint: "https://h".into(),
        inviter: key("k"),
        recipient_id: "r".into(),
        role: Role::Admin,
        issued_at: 1,
        expires_at: 2,
        link_from: None,
    };
    let k = key("k");
    assert_eq!(
        invitation.signing_bytes(),
        signing_bytes(
            "war-room/invitation/v1",
            &[
                "v",
                "w",
                "W",
                "https://h",
                &k.id,
                "ed25519",
                &k.public_key,
                "r",
                "admin",
                "1",
                "2"
            ]
        )
    );
    assert_eq!(
        key("k").fingerprint_bytes(),
        signing_bytes("war-room/identity/v1", &["ed25519", &key("k").public_key])
    );
}

fn release(task: &str) -> Command {
    Command::ReleaseClaim {
        task_id: task.into(),
    }
}
fn swap(from: &str, to: &str) -> Command {
    Command::ReplaceKey {
        identity_id: fp(from),
        replacement: key(to),
    }
}
fn revoke_key(name: &str) -> Command {
    Command::RevokeIdentity {
        identity_id: fp(name),
    }
}
fn request(submission: &str, reviewers: Vec<Option<Target>>) -> Command {
    Command::RequestReviews {
        submission_id: submission.into(),
        reviewers,
        instructions: String::new(),
    }
}

#[test]
fn active_claims_of_a_member_are_bounded_and_lapsed_ones_make_room() {
    let mut w = War::new();
    let limit = limits::CLAIMS_PER_MEMBER;
    let v = w.task("will", None);
    let v = w.make("will", submit(&v, None, vec![None; 2]));
    let review = format!("{v}-0");
    let tasks: Vec<Id> = (0..limit).map(|_| w.task("will", None)).collect();

    // Tasks and reviews of a person and their agents count together.
    w.run("alex-bot", claim_review(&review)).unwrap();
    let paused = w.make("alex-bot", claim(&tasks[0]));
    w.run("alex-bot", ask(&tasks[0], None, true)).unwrap();
    for task in &tasks[1..limit - 1] {
        w.run("alex", claim(task)).unwrap();
    }
    let last = &tasks[limit - 1];
    w.fails("alex", claim(last), ErrorCode::LimitExceeded);
    let other = format!("{v}-1");
    w.fails("alex", claim_review(&other), ErrorCode::LimitExceeded);
    w.run("will", claim(last)).unwrap();
    w.run("will", release(last)).unwrap();

    // Each further claim takes the place of a lapsed one, never of a paused one.
    w.now += 31 * MIN;
    let stored = |w: &War| {
        let alex = w.member("alex");
        w.state.tasks_claimed_by(&alex).unwrap().len()
            + w.state.reviews_claimed_by(&alex).unwrap().len()
    };
    // Claiming the same task again needs no room.
    let event = w.run("alex", claim(&tasks[1])).unwrap();
    assert_eq!((event.changes.len(), stored(&w)), (1, limit));
    let event = w.run("alex", claim(last)).unwrap();
    assert!(matches!(&event.changes[0], Change::Task(t) if t.id == *last));
    assert_eq!((event.changes.len(), stored(&w)), (2, limit));
    for n in 0..limit - 3 {
        let task = w.task("will", None);
        w.run("alex-bot", claim(&task)).unwrap();
        assert_eq!(stored(&w), limit, "claim {n}");
    }
    let task = w.task("will", None);
    w.fails("alex", claim(&task), ErrorCode::LimitExceeded);
    assert_eq!(w.state.reviews[&review].claim, None);
    let kept = w.state.tasks[&tasks[0]].claim.as_ref().unwrap();
    assert_eq!(kept.id, paused);
    w.run("alex", release(last)).unwrap();
    w.run("alex", claim(&task)).unwrap();
}

#[test]
fn a_review_claim_can_be_released_after_the_task_closed() {
    let mut w = War::new();
    let task = w.task("will", None);
    let v = w.make("will", submit(&task, None, vec![None]));
    let review_id = format!("{v}-0");
    w.run("alex-bot", claim_review(&review_id)).unwrap();
    w.run("will", done(&task, true)).unwrap();
    w.run("alex-bot", Command::ReleaseReview { review_id })
        .unwrap();
}

#[test]
fn revocation_and_rotation_touch_active_claims_only() {
    for command in [revoke_key("alex-bot"), swap("alex-bot", "alex-bot-2")] {
        let mut w = War::new();
        let [lapsed, paused, held] = [(); 3].map(|()| w.task("will", None));
        w.run("alex-bot", claim(&lapsed)).unwrap();
        w.run("alex-bot", claim(&paused)).unwrap();
        w.run("alex-bot", ask(&paused, None, true)).unwrap();
        w.now += 48 * 60 * MIN;
        w.run("alex-bot", claim(&held)).unwrap();
        let event = w.run("alex", command).unwrap();
        let touched: BTreeSet<&str> = event
            .changes
            .iter()
            .filter_map(|c| match c {
                Change::Task(t) => Some(t.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(touched, [paused.as_str(), &held].into());
        assert_eq!(w.status(&lapsed), TaskStatus::Open);
        w.run("will", claim(&lapsed)).unwrap();
    }
}

#[test]
fn the_last_administrator_can_rotate_at_the_workspace_key_limit() {
    let mut w = War::new();
    let mut historical = w.state.identities[&fp("will")].clone();
    historical.revoked_at = Some(w.now);
    for n in w.state.identities.len()..limits::IDENTITIES_MAX {
        historical.public = key(&format!("retired-{n}"));
        w.state.put(Change::Identity(historical.clone()));
    }
    w.replica = w.state.clone();
    let extra = Command::AuthorizeAgent {
        identity: key("extra"),
        label: "Extra".into(),
        capabilities: Capability::all(),
        expires_at: None,
    };
    w.fails("will", extra, ErrorCode::LimitExceeded);
    w.run("will", swap("will", "new-device")).unwrap();
    assert!(w.state.identities[&fp("will")].revoked_at.is_some());
    assert!(
        authorize(&w.state, &fp("new-device"), w.now)
            .unwrap()
            .is_admin()
    );
    w.fails(
        "new-device",
        swap("new-device", "will"),
        ErrorCode::AlreadyMember,
    );
}

#[test]
fn restore_checks_nested_ids_and_markdown_before_inserting_any_record() {
    let mut old = War::new();
    let task = old.task("will", None);
    let q = old.make("will", ask(&task, old.to("alex"), false));
    old.run("alex", answer(&q)).unwrap();
    let task = &old.state.tasks[&task];
    let original = &old.state.questions[&q];
    let restore = |question| Command::Restore {
        changes: vec![Change::Task(task.clone()), Change::Question(question)],
        bodies: vec![],
    };
    let mut dest = restoring();
    let mut broken = original.clone();
    broken.answer.as_mut().unwrap().body = "x".repeat(limits::TEXT_MAX + 1);
    dest.fails("will", restore(broken), ErrorCode::LimitExceeded);
    let mut broken = original.clone();
    broken.answer.as_mut().unwrap().by.member_id = "bad id".into();
    dest.fails("will", restore(broken), ErrorCode::Invalid);
    let mut broken = original.clone();
    broken.target.as_mut().unwrap().identity_id = Some("bad/id".into());
    dest.fails("will", restore(broken), ErrorCode::Invalid);
    let mut broken = original.clone();
    broken.submission_id = Some("missing".into());
    dest.fails("will", restore(broken), ErrorCode::Invalid);
    assert!(dest.state.tasks.is_empty());
    dest.run("will", restore(original.clone())).unwrap();
    assert_eq!(&dest.state.questions[&q], original);
}

#[test]
fn keys_of_a_member_are_bounded_even_when_restored() {
    let mut w = War::new();
    let device = |n: usize| Command::AuthorizeAgent {
        identity: key(&format!("bot{n}")),
        label: "Bot".into(),
        capabilities: Capability::all(),
        expires_at: None,
    };
    for n in 2..limits::KEYS_PER_MEMBER {
        w.run("alex", device(n)).unwrap();
    }
    w.fails("alex", device(0), ErrorCode::LimitExceeded);
    w.run("will", device(0)).unwrap();
    // Rotation needs no room, revocation makes some.
    w.run("alex", swap("bot2", "bot2-next")).unwrap();
    w.run("alex", revoke_key("bot3")).unwrap();
    w.run("alex", device(1)).unwrap();

    let alex = w.member("alex");
    let member = Change::Member(w.state.members[&alex].clone());
    let keys = w.state.identities.values().filter(|i| i.member_id == alex);
    let mut changes: Vec<_> = keys.cloned().map(Change::Identity).collect();
    changes.push(member);
    let restore = |changes: Vec<Change>| Command::Restore {
        changes,
        bodies: vec![],
    };
    let mut r = restoring();
    r.run("will", restore(changes)).unwrap();
    let mut extra = w.state.identities[&fp("alex-bot")].clone();
    extra.public = key("extra");
    r.fails(
        "will",
        restore(vec![Change::Identity(extra)]),
        ErrorCode::LimitExceeded,
    );
}

#[test]
fn a_rotated_agent_goes_on_with_its_claim() {
    // Pinned to the old key, or to nobody: the claim is what counts.
    for pinned in [true, false] {
        let mut w = War::new();
        let old = pinned.then(|| w.actor("alex-bot").as_target());
        let task = w.task("will", old);
        w.run("alex-bot", claim(&task)).unwrap();
        w.run("alex", swap("alex-bot", "alex-bot-2")).unwrap();
        let q = w.make("alex-bot-2", ask(&task, None, true));
        w.fails("alex-bot-2", done(&task, false), ErrorCode::Blocked);
        w.run("will", answer(&q)).unwrap();
        w.run("alex-bot-2", done(&task, false)).unwrap();
        assert_eq!(w.state.tasks[&task].closed_by, Some(w.actor("alex-bot-2")));
    }
}

#[test]
fn a_named_review_takes_precedence_over_an_open_slot_on_the_same_revision() {
    let mut w = War::new();
    w.join("sam", Role::Member).unwrap();
    let task = w.task("will", None);
    let revision = w.make("alex-bot", submit(&task, None, vec![None, w.to("sam")]));
    let open = format!("{revision}-0");
    let named = format!("{revision}-1");
    let requests: Vec<_> = w
        .inbox("sam")
        .into_iter()
        .filter(|(kind, _)| *kind == InboxKind::ReviewRequested)
        .collect();
    assert_eq!(requests, vec![(InboxKind::ReviewRequested, named.clone())]);
    w.fails("sam", claim_review(&open), ErrorCode::Conflict);
    w.fails(
        "sam",
        verdict(&open, None, Verdict::Approved),
        ErrorCode::Conflict,
    );
    w.run("sam", verdict(&named, None, Verdict::Approved))
        .unwrap();
    w.run("will", verdict(&open, None, Verdict::Approved))
        .unwrap();
}

#[test]
fn a_named_reviewer_is_asked_once_per_revision() {
    let mut w = War::new();
    w.join("sam", Role::Member).unwrap();
    let bot = |w: &War| Some(w.actor("alex-bot").as_target());
    let task = w.task("will", None);

    // Twice in one request, and again while the first one waits.
    let twice = submit(&task, None, vec![w.to("sam"), w.to("sam")]);
    w.fails("will-bot", twice, ErrorCode::Conflict);
    let v = w.make("will-bot", submit(&task, None, vec![w.to("sam"), bot(&w)]));
    for who in [w.to("sam"), bot(&w)] {
        w.fails("will", request(&v, vec![who]), ErrorCode::Conflict);
    }
    // Naming the only device of the same person is no way around it.
    let device = Some(Target {
        identity_id: Some(fp("sam")),
        ..w.to("sam").unwrap()
    });
    w.fails("will", request(&v, vec![device]), ErrorCode::Conflict);

    // Nor after they reviewed, or while they review through an open slot.
    for (who, n) in [("sam", 0), ("alex-bot", 1)] {
        let review = format!("{v}-{n}");
        w.run(who, verdict(&review, None, Verdict::Commented))
            .unwrap();
    }
    for who in [w.to("sam"), bot(&w)] {
        w.fails("will", request(&v, vec![who]), ErrorCode::Conflict);
    }
    let open = w.make("will", request(&v, vec![None, None]));
    w.run("alex", claim_review(&format!("{open}-0"))).unwrap();
    w.fails("will", request(&v, vec![w.to("alex")]), ErrorCode::Conflict);

    // Sam's agent can still answer for Sam, but only if it may review.
    w.agent("sam", "sam-mute", [Capability::Work].into());
    w.fails("will", request(&v, vec![w.to("sam")]), ErrorCode::Conflict);
    let mute = Some(w.actor("sam-mute").as_target());
    w.fails("will", request(&v, vec![mute]), ErrorCode::Conflict);
    w.agent("sam", "sam-bot", [Capability::Review].into());
    let again = w.make("will", request(&v, vec![w.to("sam")]));
    // That slot needs the agent, so naming it as well would leave one unfilled.
    let sam_bot = Some(w.actor("sam-bot").as_target());
    w.fails("will", request(&v, vec![sam_bot]), ErrorCode::Conflict);
    let review = format!("{again}-0");
    w.run("sam-bot", verdict(&review, None, Verdict::Approved))
        .unwrap();

    // A new revision starts over, and a withdrawn slot can be asked for again.
    let v = w.make("will-bot", submit(&task, None, vec![w.to("sam")]));
    let withdraw = Command::WithdrawReview {
        review_id: format!("{v}-0"),
    };
    w.run("will", withdraw).unwrap();
    w.run("will", request(&v, vec![w.to("sam")])).unwrap();
}

#[test]
fn authors_can_only_name_themselves_for_an_agent_that_can_review() {
    let mut w = War::new();
    w.join("sam", Role::Member).unwrap();
    let task = w.task("sam", None);
    let own = submit(&task, None, vec![w.to("sam")]);
    w.fails("sam", own.clone(), ErrorCode::Invalid);
    w.agent("sam", "sam-bot", Capability::all());
    let bot = Some(w.actor("sam-bot").as_target());
    // One agent cannot fill both slots, in either order.
    for both in [vec![w.to("sam"), bot.clone()], vec![bot, w.to("sam")]] {
        let command = submit(&task, None, both);
        w.fails("sam", command, ErrorCode::Invalid);
    }
    let v = w.make("sam", own);
    w.run(
        "sam-bot",
        verdict(&format!("{v}-0"), None, Verdict::Approved),
    )
    .unwrap();
    w.run("sam", done(&task, false)).unwrap();
}

#[test]
fn letting_go_of_submitted_work_leaves_it_in_review() {
    type End = fn(&mut War, &str);
    let ends: [(&str, End); 4] = [
        ("release", |w, task| {
            w.run("sam", release(task)).unwrap();
        }),
        ("expiry", |w, _| w.now += 31 * MIN),
        ("key revocation", |w, _| {
            let phone = Command::AuthorizeDevice {
                member_id: w.member("sam"),
                identity: key("sam-phone"),
                label: "Phone".into(),
            };
            w.run("sam", phone).unwrap();
            w.run("sam-phone", revoke_key("sam")).unwrap();
        }),
        ("member revocation", |w, _| {
            let member_id = w.member("sam");
            w.run("will", Command::RevokeMember { member_id }).unwrap();
        }),
    ];
    for (what, end) in ends {
        for changes_requested in [false, true] {
            let mut w = War::new();
            w.join("sam", Role::Member).unwrap();
            let task = w.task("will", None);
            let v = w.make("alex-bot", submit(&task, None, vec![None]));
            let received = (InboxKind::SubmissionReceived, task.clone());
            w.run("sam", claim(&task)).unwrap();
            assert_eq!(w.status(&task), TaskStatus::InProgress, "{what}");
            assert!(w.inbox("will").contains(&received), "{what}");
            if changes_requested {
                let command = verdict(&format!("{v}-0"), None, Verdict::ChangesRequested);
                w.run("will-bot", command).unwrap();
                assert_eq!(w.status(&task), TaskStatus::InProgress, "{what}");
            }
            end(&mut w, &task);
            let status = if changes_requested {
                TaskStatus::Open
            } else {
                TaskStatus::InReview
            };
            assert_eq!(w.status(&task), status, "{what}");
            assert_eq!(w.inbox("will").contains(&received), !changes_requested);
            // The submitter is still the one who worked on it.
            assert_eq!(w.state.tasks[&task].worker, Some(w.actor("alex-bot")));
            w.run("alex-bot", ask(&task, None, true)).unwrap();
            // A write after the lease lapsed stores what everybody saw.
            assert_eq!(w.state.tasks[&task].status, status, "{what}");
            assert_eq!(w.state.tasks[&task].claim, None, "{what}");
        }
    }
}

#[test]
fn restored_reviews_survive_a_reused_op_id() {
    let mut old = War::new();
    let task = old.task("will", None);
    old.run("alex-bot", claim(&task)).unwrap();
    old.run("alex-bot", ask(&task, None, true)).unwrap();
    let work = old.task("will", None);
    let v = old.make("alex-bot", submit(&work, None, vec![None, None]));
    let first = format!("{v}-0");
    old.run("will-bot", verdict(&first, None, Verdict::ChangesRequested))
        .unwrap();
    old.run("will-bot", claim(&work)).unwrap();
    old.run("alex", claim_review(&format!("{v}-1"))).unwrap();
    let s = &old.state;
    let mut changes: Vec<Change> = vec![];
    changes.extend(s.members.values().cloned().map(Change::Member));
    changes.extend(s.identities.values().cloned().map(Change::Identity));
    changes.extend(s.tasks.values().cloned().map(Change::Task));
    changes.extend(s.submissions.values().cloned().map(Change::Submission));
    changes.extend(s.reviews.values().cloned().map(Change::Review));
    let bodies = vec![SubmissionBody {
        submission_id: v.clone(),
        markdown: old.bodies[&v].clone(),
    }];

    let mut w = War::empty();
    let op = Op {
        op_id: old.member("will"),
        ..w.op(&fp("will"))
    };
    let founder = key("will");
    let d = create_workspace(&w.state, &op, WS, &founder, "Acme", "Will", "MacBook", true);
    w.commit(d.unwrap());
    w.ops = 1_000;
    let restore = Command::Restore {
        changes: changes.clone(),
        bodies,
    };
    w.run("will", restore.clone()).unwrap();
    // Leases do not carry over, and a resend is still recognized.
    assert!(w.state.tasks.values().all(|t| t.claim.is_none()));
    assert!(w.state.reviews.values().all(|r| r.claim.is_none()));
    assert_eq!(w.state.tasks[&task].status, TaskStatus::Open);
    assert_eq!(w.run("will", restore).unwrap().changes, []);

    // Records that a claim or revocation would repeat are bounded in full.
    let Some(Change::Task(t)) = changes.iter().find(|c| matches!(c, Change::Task(_))) else {
        panic!()
    };
    let mut endless = t.clone();
    endless.id = "endless".into();
    endless.creator.member_id = "x".repeat(limits::ID_MAX + 1);
    let mut noted = t.clone();
    noted.id = "noted".into();
    noted.resolution = Some("Not closed".into());
    let mut undecided = old.state.reviews[&first].clone();
    undecided.id = "undecided".into();
    undecided.status = ReviewStatus::Pending;
    for bad in [
        Change::Task(endless),
        Change::Task(noted),
        Change::Review(undecided),
    ] {
        let command = Command::Restore {
            changes: vec![bad],
            bodies: vec![],
        };
        w.fails("will", command, ErrorCode::Invalid);
    }

    // The op log is not restored, so an old op ID looks unused.
    w.run("will", Command::FinishRestore).unwrap();
    let before = w.state.reviews[&first].clone();
    let op = Op {
        op_id: v.clone(),
        ..w.op(&fp("will"))
    };
    let error = decide(&w.state, &op, request(&v, vec![None])).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(w.state.reviews[&first], before);
}

#[test]
fn an_invitation_says_when_its_signing_key_is_gone() {
    let mut w = War::new();
    let invitation = w.invite("will", "eve", Role::Member).unwrap();
    w.run("will", swap("will", "will-2")).unwrap();
    let error = w.accept("eve", &invitation).unwrap_err();
    assert_eq!(error.code, ErrorCode::InviteUnavailable);
    assert!(error.message.contains("ask for a new invitation"));
    // It can still be withdrawn with the new key.
    let invite_id = invitation.invitation.id;
    w.run("will-2", Command::RevokeInvite { invite_id })
        .unwrap();
}

#[test]
fn agent_handoffs_must_match_the_grant() {
    let mut w = War::new();
    w.agent("alex", "reviewer", [Capability::Review].into());
    w.agent("alex", "worker", [Capability::Work].into());
    w.agent("alex", "responder", [Capability::Discuss].into());
    let reviewer = Some(w.actor("reviewer").as_target());
    let worker = Some(w.actor("worker").as_target());
    let responder = Some(w.actor("responder").as_target());
    let task = w.task("will", None);
    w.fails(
        "will",
        Command::CreateTask {
            title: "No way to claim this".into(),
            body: String::new(),
            assignee: reviewer.clone(),
            project_id: None,
            priority: Priority::Normal,
        },
        ErrorCode::Conflict,
    );
    w.fails("will", assign(&task, reviewer), ErrorCode::Conflict);
    w.fails(
        "will",
        ask(&task, worker.clone(), true),
        ErrorCode::Conflict,
    );
    assert!(!w.state.tasks[&task].is_blocked());
    w.run("will", assign(&task, worker)).unwrap();
    let question = w.make("will", ask(&task, responder, true));
    assert_eq!(
        w.inbox("responder"),
        [(InboxKind::QuestionAsked, question.clone())]
    );
    w.run("responder", answer(&question)).unwrap();
    // An implicit addressee without Discuss must not strand the question.
    let general = w.make("will", ask(&task, None, true));
    assert_eq!(w.state.questions[&general].target, None);
    w.run("responder", answer(&general)).unwrap();
    w.run("worker", claim(&task)).unwrap();
}

#[test]
fn an_agent_only_sees_inherited_work_it_can_act_on() {
    let mut w = War::new();
    w.agent("alex", "reviewer", [Capability::Review].into());
    w.agent("alex", "worker", [Capability::Work].into());
    w.agent("alex", "responder", [Capability::Discuss].into());
    let task = w.task("will", w.to("alex"));
    let question = w.make("will", ask(&task, w.to("alex"), false));
    let other = w.task("will", None);
    w.run("will", submit(&other, None, vec![None])).unwrap();
    let review = w.state.reviews.values().next().unwrap().id.clone();
    assert_eq!(w.inbox("reviewer"), [(InboxKind::ReviewRequested, review)]);
    assert_eq!(
        w.inbox("responder"),
        [(InboxKind::QuestionAsked, question.clone())]
    );
    assert_eq!(w.inbox("worker"), [(InboxKind::Assigned, task.clone())]);
    for (who, id) in [
        ("worker", format!("question:{question}")),
        ("reviewer", format!("assigned:{task}:{}", w.now)),
    ] {
        w.fails(
            who,
            Command::AckInbox { item_ids: vec![id] },
            ErrorCode::NotFound,
        );
    }
    w.run("alex-bot", claim(&task)).unwrap();
    assert!(w.inbox("worker").is_empty());
    for who in ["alex", "alex-bot"] {
        assert!(w.inbox(who).contains(&(InboxKind::Assigned, task.clone())));
    }
    w.now = w.state.tasks[&task].claim.as_ref().unwrap().expires_at;
    assert_eq!(w.inbox("worker"), [(InboxKind::Assigned, task)]);
}

#[test]
fn an_open_blocker_surfaces_ahead_of_newer_work_until_resolved() {
    let mut w = War::new();
    let task = w.task("will", None);
    let question = w.make("will", ask(&task, w.to("alex"), true));
    w.now += 1;
    let other = w.task("will", w.to("alex"));
    let me = w.actor("alex");
    let rows = inbox(&w.state, &me, w.now, false);
    assert_eq!(rows[0].subject_id, question);
    assert!(rows[0].blocking && !rows[1].blocking);
    assert_eq!(rows[1].task_id, other);
    w.run(
        "alex",
        Command::AckInbox {
            item_ids: vec![rows[0].id.clone()],
        },
    )
    .unwrap();
    assert!(inbox(&w.state, &me, w.now, false)[0].blocking);
    w.run("will", done(&task, true)).unwrap();
    let rows = inbox(&w.state, &me, w.now, false);
    assert_eq!(rows[0].task_id, other);
    assert!(rows.iter().all(|i| !i.blocking));
    w.run("alex", answer(&question)).unwrap();
    assert_eq!(w.inbox("alex"), [(InboxKind::Assigned, other)]);
}

#[test]
fn agents_receive_requests_and_their_own_results_without_duplicating_the_owners_inbox() {
    let mut w = War::new();
    let task = w.task("will", None);
    let question = w.make("will", ask(&task, w.to("alex"), false));
    w.run("alex", answer(&question)).unwrap();
    let request = Some(w.actor("will-bot").as_target());
    let submission = w.make("will", submit(&task, None, vec![request]));
    let review = format!("{submission}-0");
    assert_eq!(
        w.inbox("will-bot"),
        [(InboxKind::ReviewRequested, review.clone())]
    );
    w.run("will-bot", verdict(&review, None, Verdict::Approved))
        .unwrap();
    assert!(w.inbox("will-bot").is_empty());
    let owner = w.inbox("will");
    assert!(owner.contains(&(InboxKind::QuestionAnswered, question)));
    assert!(owner.contains(&(InboxKind::ReviewCompleted, review)));
    let own_task = w.task("will-bot", w.to("alex"));
    w.run("alex", submit(&own_task, None, vec![])).unwrap();
    for who in ["will-bot", "will"] {
        assert!(
            w.inbox(who)
                .contains(&(InboxKind::SubmissionReceived, own_task.clone()))
        );
    }
}
