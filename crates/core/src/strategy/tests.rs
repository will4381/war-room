use super::*;
use crate::{Decision as Commit, Op, State, create_workspace, decide as run};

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

/// An authority, and a client replica that only sees public events.
struct War {
    state: State,
    replica: State,
    log: String,
    now: Millis,
    ops: u32,
}

impl War {
    /// Will (admin), Alex and Sam, each with one device and one full agent.
    fn new() -> Self {
        let mut w = Self {
            state: State::default(),
            replica: State::default(),
            log: String::new(),
            now: 1_000_000,
            ops: 0,
        };
        let op = w.op("will");
        let d = create_workspace(
            &w.state,
            &op,
            WS,
            &key("will"),
            "Acme",
            "Will",
            "Mac",
            false,
        );
        w.commit(d.unwrap());
        for name in ["alex", "sam"] {
            w.state.members.insert(
                format!("member-{name:_<16}"),
                Member {
                    id: format!("member-{name:_<16}"),
                    name: name.into(),
                    role: Role::Member,
                    joined_at: 0,
                    revoked_at: None,
                },
            );
            let mut identity = w.state.identities[&fp("will")].clone();
            identity.public = key(name);
            identity.member_id = format!("member-{name:_<16}");
            w.state.identities.insert(fp(name), identity);
        }
        w.replica = w.state.clone();
        for owner in ["will", "alex", "sam"] {
            let command = Command::AuthorizeAgent {
                identity: key(&format!("{owner}-bot")),
                label: format!("{owner}-bot"),
                capabilities: Capability::all(),
                expires_at: None,
            };
            w.command(owner, command).unwrap();
        }
        w
    }
    fn op(&mut self, who: &str) -> Op {
        self.ops += 1;
        self.now += 1;
        Op {
            op_id: format!("op-{:016}", self.ops),
            identity_id: fp(who),
            seq: self.state.seq + 1,
            now: self.now,
        }
    }
    fn commit(&mut self, commit: Commit) -> Id {
        let json = serde_json::to_string(&commit.event).unwrap();
        self.log += &json;
        self.state.commit(&commit);
        self.replica.apply(&serde_json::from_str(&json).unwrap());
        assert_eq!(self.state.strategy, self.replica.strategy);
        assert_eq!(self.state.tasks, self.replica.tasks);
        commit.event.op_id
    }
    fn command(&mut self, who: &str, command: Command) -> Result<Id> {
        let op = self.op(who);
        let commit = run(&self.state, &op, command)?;
        Ok(self.commit(commit))
    }
    fn act(&mut self, who: &str, action: Action) -> Result<Id> {
        self.command(who, Command::Strategy(Box::new(action)))
    }
    fn ok(&mut self, who: &str, action: Action) -> Id {
        self.act(who, action).unwrap()
    }
    fn fails(&mut self, who: &str, action: Action, code: ErrorCode) {
        let error = self
            .act(who, action.clone())
            .expect_err(&format!("{who}: {action:?}"));
        assert_eq!(error.code, code, "{who}: {action:?}: {error}");
    }

    fn member(&self, who: &str) -> Id {
        self.state.identities[&fp(who)].member_id.clone()
    }
    fn target(&self, who: &str) -> Target {
        self.state.identities[&fp(who)].actor().as_target()
    }
    fn board(&self) -> &Board {
        &self.state.strategy
    }
    fn task(&mut self, who: &str) -> Id {
        let command = Command::CreateTask {
            title: "Compare vendors".into(),
            body: String::new(),
            project_id: None,
            priority: Priority::Normal,
            assignee: None,
        };
        self.command(who, command).unwrap()
    }
    fn claim(&mut self, who: &str, task: &str) -> Result<Id> {
        let command = Command::ClaimTask {
            task_id: task.into(),
            lease_ms: None,
        };
        let now = self.now;
        guard(&self.state, &command, now)?;
        self.command(who, command)
    }
    fn finish(&mut self, who: &str, task: &str) {
        let command = Command::CompleteTask {
            task_id: task.into(),
            note: None,
            force: false,
        };
        guard(&self.state, &command, self.now).unwrap();
        self.command(who, command).unwrap();
    }
    fn waits(&self, who: &str) -> Vec<WaitingKind> {
        let actor = self.state.identities[&fp(who)].actor();
        let all = waiting(self.board(), &actor);
        all.into_iter().map(|w| w.kind).collect()
    }
    fn progress(&self, id: &str) -> Progress {
        let status = |id: &str| self.state.tasks.get(id).map(|t| t.status_at(self.now));
        progress(self.board(), &self.board().objectives[id], &status)
    }
}

fn objective(parent: Option<&str>) -> ObjectiveDraft {
    ObjectiveDraft {
        title: "Launch in the EU".into(),
        outcome: "Customers in the EU can pay".into(),
        criteria: vec!["A test payment settles".into()],
        parent: parent.map(Into::into),
        ..ObjectiveDraft::default()
    }
}
fn create(parent: Option<&str>) -> Action {
    Action::CreateObjective(objective(parent))
}
fn depend(of: Node, on: Node) -> Action {
    Action::AddDependency {
        of,
        on,
        optional: false,
    }
}
fn on(id: &str) -> Node {
    Node::Objective(id.into())
}
fn on_task(id: &str) -> Node {
    Node::Task(id.into())
}
fn add_task(objective: &str) -> Action {
    Action::AddTask {
        task: TaskDraft {
            title: "Integrate payments".into(),
            objective_id: Some(objective.into()),
            ..TaskDraft::default()
        },
    }
}
fn prove(objective: &str, source: Option<Source>) -> Action {
    Action::ProveCriterion {
        objective_id: objective.into(),
        criterion: 1,
        evidence: vec![Evidence {
            summary: "It settled".into(),
            source,
        }],
        note: String::new(),
    }
}
fn complete(id: &str) -> Action {
    Action::CompleteObjective {
        objective_id: id.into(),
        note: String::new(),
    }
}
fn start(id: &str) -> Action {
    Action::StartObjective {
        objective_id: id.into(),
    }
}
fn abandon(id: &str) -> Action {
    Action::AbandonObjective {
        objective_id: id.into(),
        reason: "Too costly".into(),
    }
}
fn vote(id: &str, option: Option<u32>, reason: &str) -> Action {
    Action::Vote {
        decision_id: id.into(),
        option,
        reason: reason.into(),
    }
}
fn withdraw(id: &str) -> Action {
    Action::WithdrawDecision {
        decision_id: id.into(),
        reason: "Moot".into(),
    }
}
fn finding(id: &str, conclusion: &str) -> Action {
    Action::SubmitFinding {
        investigation_id: id.into(),
        finding: FindingDraft {
            conclusion: conclusion.into(),
            ..FindingDraft::default()
        },
    }
}
fn choice(title: &str) -> Choice {
    Choice {
        title: title.into(),
        detail: String::new(),
        pros: vec!["Fast".into()],
        cons: vec![],
        evidence: vec![],
    }
}

impl War {
    fn decision(&self, sealed: bool, parties: &[&str]) -> DecisionDraft {
        DecisionDraft {
            title: "Which provider?".into(),
            options: vec![choice("Stripe"), choice("Adyen")],
            parties: parties.iter().map(|p| self.member(p)).collect(),
            sealed,
            ..DecisionDraft::default()
        }
    }
    fn investigation(&self, who: &[&str]) -> Action {
        Action::OpenInvestigation(InvestigationDraft {
            title: "Why did conversion drop?".into(),
            question: "Name the main cause".into(),
            participants: who.iter().map(|w| self.target(w)).collect(),
            concealed: true,
            ..InvestigationDraft::default()
        })
    }
}

#[test]
fn completion_needs_evidence_tasks_branches_and_no_blockers() {
    let mut w = War::new();
    let o = w.ok("will", create(None));
    let task = w.ok("will", add_task(&o));
    let branch = w.ok("will", create(Some(&o)));
    assert_eq!(w.progress(&o).ready, std::slice::from_ref(&task));
    w.fails("will", complete(&o), ErrorCode::Blocked);

    // Claims are not evidence; unfinished work is not either.
    w.fails("will", prove(&o, None), ErrorCode::Invalid);
    let source = Source::Task(task.clone());
    w.fails("will", prove(&o, Some(source.clone())), ErrorCode::Conflict);
    let script = Source::Url("javascript:alert(1)".into());
    w.fails("will", prove(&o, Some(script)), ErrorCode::Invalid);
    w.finish("will", &task);
    w.ok("will", prove(&o, Some(source)));

    let blocker = w.ok(
        "will",
        Action::ReportBlocker {
            objective_id: o.clone(),
            task_id: None,
            note: "Bank approval".into(),
        },
    );
    w.fails("will", complete(&o), ErrorCode::Blocked);
    w.ok(
        "will",
        Action::ClearBlocker {
            objective_id: o.clone(),
            blocker_id: blocker,
            note: "Approved".into(),
        },
    );
    let missing = w.progress(&o).missing;
    assert_eq!(missing, ["required branch O2 is active"]);
    w.ok("will", abandon(&branch));
    w.fails("alex", complete(&o), ErrorCode::Forbidden);
    w.ok("will", complete(&o));
    assert_eq!(w.board().objectives[&o].status, ObjectiveStatus::Completed);

    // A task that is reopened no longer proves anything.
    assert_eq!(
        w.command(
            "will",
            Command::ReopenTask {
                task_id: task.clone()
            }
        )
        .unwrap_err()
        .code,
        ErrorCode::Blocked
    );
    w.ok(
        "will",
        Action::ReopenObjective {
            objective_id: o.clone(),
        },
    );
    w.command("will", Command::ReopenTask { task_id: task })
        .unwrap();
    w.fails("will", complete(&o), ErrorCode::Blocked);
}

#[test]
fn cycles_are_refused_across_tasks_branches_and_objectives() {
    let mut w = War::new();
    let (a, b) = (w.ok("will", create(None)), w.ok("will", create(None)));
    let inner = w.ok("will", create(Some(&a)));
    let (ta, tb) = (w.ok("will", add_task(&inner)), w.ok("will", add_task(&b)));

    w.ok("will", depend(on(&b), on(&a)));
    for bad in [
        depend(on(&a), on(&a)),
        depend(on(&a), on(&b)),
        // A task cannot wait for the objective that needs it, at any depth,
        depend(on_task(&ta), on(&a)),
        // an objective cannot wait for its own branch before it starts,
        depend(on(&a), on(&inner)),
        // and work in A cannot wait for work in B, which waits for all of A.
        depend(on_task(&ta), on_task(&tb)),
        Action::MoveObjective {
            objective_id: a.clone(),
            parent: Some(inner.clone()),
            optional: false,
        },
        Action::MoveObjective {
            objective_id: a.clone(),
            parent: Some(b.clone()),
            optional: false,
        },
    ] {
        w.fails("will", bad, ErrorCode::Conflict);
    }
    let t1 = w.task("will");
    let t2 = w.task("will");
    w.ok("will", depend(on_task(&t1), on_task(&t2)));
    w.fails(
        "will",
        depend(on_task(&t2), on_task(&t1)),
        ErrorCode::Conflict,
    );
    w.ok("will", depend(on_task(&tb), on_task(&ta)));
}

#[test]
fn dependencies_gate_the_start_and_allow_parallel_work() {
    let mut w = War::new();
    let (first, second) = (w.ok("will", create(None)), w.ok("will", create(None)));
    let (a, b) = (
        w.ok("will", add_task(&first)),
        w.ok("will", add_task(&first)),
    );
    let later = w.ok("will", add_task(&second));
    w.ok("will", depend(on(&second), on(&first)));
    assert_eq!(w.progress(&first).ready, [a.clone(), b.clone()]);
    assert!(w.progress(&second).ready.is_empty());

    let error = w.claim("will-bot", &later).unwrap_err();
    assert_eq!(error.code, ErrorCode::Blocked);
    assert_eq!(error.message, "task waits for O1");
    // Neither a submission nor completion is a way around it.
    let submit = Command::SubmitWork {
        task_id: later.clone(),
        claim_id: None,
        title: String::new(),
        body: "Done".into(),
        reviewers: vec![],
    };
    assert!(guard(&w.state, &submit, w.now).is_err());
    let done = |force| Command::CompleteTask {
        task_id: later.clone(),
        note: None,
        force,
    };
    assert!(guard(&w.state, &done(false), w.now).is_err());
    assert!(guard(&w.state, &done(true), w.now).is_ok());

    // An agent cannot unlock its own work, whoever owns it.
    let lift = Action::RemoveDependency {
        of: on(&second),
        on: on(&first),
    };
    w.fails("will-bot", lift, ErrorCode::Forbidden);
    let weaken = Action::AddDependency {
        of: on(&second),
        on: on(&first),
        optional: true,
    };
    w.fails("will-bot", weaken.clone(), ErrorCode::Forbidden);

    w.claim("will-bot", &a).unwrap();
    // Work that started is not interrupted by a new blocker on it.
    w.ok(
        "will-bot",
        Action::ReportBlocker {
            objective_id: first.clone(),
            task_id: Some(a.clone()),
            note: "Vendor is down".into(),
        },
    );
    w.finish("will-bot", &a);
    w.finish("will", &b);
    w.ok("will", weaken);
    w.claim("will-bot", &later).unwrap();
}

#[test]
fn the_parent_steward_can_decline_a_proposal_or_end_an_accepted_branch() {
    let mut w = War::new();
    let parent = w.ok("sam", create(None));
    for accepted in [false, true] {
        let branch = w.ok("alex-bot", create(Some(&parent)));
        assert_eq!(w.waits("sam"), [WaitingKind::Proposal]);
        if accepted {
            w.ok("sam", start(&branch));
        }
        w.fails("sam-bot", abandon(&branch), ErrorCode::Forbidden);
        w.ok("sam", abandon(&branch));
        assert!(w.waits("sam").is_empty());
        assert_eq!(
            w.board().objectives[&branch].status,
            ObjectiveStatus::Abandoned
        );
    }
}

#[test]
fn proposals_start_nothing_until_a_person_accepts() {
    let mut w = War::new();
    let o = w.ok("will", create(None));
    // Anyone may propose a branch. Only a steward's person can start it.
    w.fails("alex", create(Some(&o)), ErrorCode::Forbidden);
    let branch = w.ok("alex-bot", create(Some(&o)));
    assert_eq!(
        w.board().objectives[&branch].status,
        ObjectiveStatus::Proposed
    );
    assert!(w.progress(&o).missing.iter().all(|m| !m.contains("branch")));
    let task = w.ok("alex-bot", add_task(&branch));
    let mut assigned = add_task(&branch);
    if let Action::AddTask { task } = &mut assigned {
        task.assignee = Some(w.target("alex-bot"));
    }
    w.fails("alex-bot", assigned, ErrorCode::Conflict);
    assert_eq!(
        w.claim("alex-bot", &task).unwrap_err().message,
        "task belongs to O2, which has not been started"
    );
    w.fails("alex-bot", start(&branch), ErrorCode::Forbidden);
    w.fails("will-bot", start(&branch), ErrorCode::Forbidden);
    w.fails("alex", start(&branch), ErrorCode::Forbidden);
    assert_eq!(w.waits("will"), [WaitingKind::Proposal]);
    w.ok("will", start(&branch));
    w.claim("alex-bot", &task).unwrap();

    // Once started, an agent cannot move the goalposts or drop it.
    let edit = Action::EditObjective {
        objective_id: branch.clone(),
        title: None,
        outcome: None,
        criteria: Some(vec!["Easier".into()]),
        responsible: None,
    };
    w.fails("alex-bot", edit.clone(), ErrorCode::Forbidden);
    w.fails("alex-bot", abandon(&branch), ErrorCode::Forbidden);
    w.fails("sam", edit, ErrorCode::Forbidden);
    // Someone else's task cannot be pulled into, and held back by, a plan.
    let theirs = w.task("sam");
    let link = Action::LinkTask {
        task_id: theirs,
        objective_id: Some(branch),
        optional: false,
        role: String::new(),
    };
    w.fails("alex", link, ErrorCode::Forbidden);
}

#[test]
fn edited_criteria_keep_evidence_only_for_the_same_text() {
    let mut w = War::new();
    let o = w.ok("will", create(None));
    let url = Source::Url("https://example.com/settled".into());
    w.ok("will", prove(&o, Some(url)));
    let edit = |criteria: &[&str]| Action::EditObjective {
        objective_id: o.clone(),
        title: None,
        outcome: None,
        criteria: Some(criteria.iter().map(|c| c.to_string()).collect()),
        responsible: None,
    };
    w.ok("will", edit(&["Refunds work", "A test payment settles"]));
    let c = &w.board().objectives[&o].criteria;
    assert_eq!((c[0].id, c[0].met.is_some()), (2, false));
    assert_eq!((c[1].id, c[1].met.is_some()), (1, true));
    w.ok("will", edit(&["A test payment settles twice"]));
    assert!(w.board().objectives[&o].criteria[0].met.is_none());
    w.fails("will", edit(&[]), ErrorCode::Invalid);
}

#[test]
fn discoveries_become_work_only_when_a_person_says_so() {
    let mut w = War::new();
    let draft = DiscoveryDraft {
        kind: DiscoveryKind::Opportunity,
        title: "Competitor left the EU".into(),
        detail: String::new(),
        evidence: vec![Evidence {
            summary: "Press release".into(),
            source: Some(Source::Url("https://example.com/news".into())),
        }],
        confidence: Level::High,
        uncertainty: "Timing".into(),
        impact: Level::High,
        impact_detail: String::new(),
        next_action: "Contact their customers".into(),
        project_id: None,
        objective_id: None,
    };
    let d = w.ok("alex-bot", Action::RecordDiscovery(draft));
    assert!(w.state.tasks.is_empty());
    let dispose = |disposition| Action::DisposeDiscovery {
        discovery_id: d.clone(),
        disposition,
        note: String::new(),
    };
    w.fails(
        "sam-bot",
        dispose(Disposition::Dismissed),
        ErrorCode::Forbidden,
    );
    w.fails("alex", dispose(Disposition::Converted), ErrorCode::Invalid);
    w.ok("alex", dispose(Disposition::Saved));
    let saved = w.board().discoveries[&d].clone();
    let mut investigate = w.investigation(&["sam-bot", "will-bot"]);
    if let Action::OpenInvestigation(ref mut draft) = investigate {
        draft.discovery_id = Some(d.clone());
    }
    let investigation = w.ok("sam-bot", investigate);
    assert_eq!(
        w.board().investigations[&investigation]
            .discovery_id
            .as_ref(),
        Some(&d)
    );
    assert_eq!(w.board().discoveries[&d], saved);
    let convert = Action::DiscoveryToTask {
        discovery_id: d.clone(),
        task: TaskDraft {
            title: "Contact customers".into(),
            ..TaskDraft::default()
        },
    };
    w.fails("alex-bot", convert.clone(), ErrorCode::Forbidden);
    let task = w.ok("alex", convert.clone());
    assert_eq!(w.state.tasks[&task].creator.member_id, w.member("alex"));
    assert_eq!(w.board().discoveries[&d].became, Some(on_task(&task)));
    w.fails("alex", convert, ErrorCode::Conflict);
    w.fails("alex", dispose(Disposition::Dismissed), ErrorCode::Conflict);
}

#[test]
fn only_the_named_people_can_agree_and_all_of_them_must() {
    let mut w = War::new();
    let draft = w.decision(false, &["will", "alex"]);
    let d = w.ok("alex-bot", Action::ProposeDecision(draft));
    // Not their agents, not someone else, and not an admin on their behalf.
    w.fails("alex-bot", vote(&d, Some(1), "ok"), ErrorCode::Forbidden);
    w.fails("sam", vote(&d, Some(1), "ok"), ErrorCode::Forbidden);
    w.fails("will", vote(&d, Some(3), "ok"), ErrorCode::Invalid);
    w.fails("will", vote(&d, Some(1), " "), ErrorCode::Invalid);
    w.ok("will", vote(&d, Some(1), "Cheaper"));
    w.fails("will", vote(&d, Some(1), "Cheaper"), ErrorCode::Conflict);
    assert_eq!(w.board().decisions[&d].status, DecisionStatus::Open);
    w.ok("alex", vote(&d, None, "Neither"));
    assert_eq!(w.board().decisions[&d].status, DecisionStatus::Open);
    assert_eq!(w.waits("alex"), [WaitingKind::Disagreement]);
    w.ok("alex", vote(&d, Some(1), "Convinced"));
    let agreed = &w.board().decisions[&d];
    assert_eq!(
        (agreed.status, agreed.outcome),
        (DecisionStatus::Agreed, Some(1))
    );
    assert_eq!(agreed.votes.len(), 3, "changed votes stay on record");
    w.fails("will", vote(&d, Some(2), "Regret"), ErrorCode::Conflict);
    w.fails("will", withdraw(&d), ErrorCode::Conflict);
}

#[test]
fn an_admin_who_is_not_a_party_cannot_consent() {
    let mut w = War::new();
    let draft = w.decision(true, &["alex", "sam"]);
    let d = w.ok("alex", Action::ProposeDecision(draft));
    w.fails("will", vote(&d, Some(1), "I decide"), ErrorCode::Forbidden);
}

#[test]
fn a_voter_cannot_publish_their_choice_in_a_sealed_proposal() {
    let mut w = War::new();
    let mut draft = w.decision(true, &["will", "alex"]);
    draft.recommend = Some((1, "Launch sooner".into()));
    w.fails(
        "alex",
        Action::ProposeDecision(draft.clone()),
        ErrorCode::Conflict,
    );
    w.ok("sam-bot", Action::ProposeDecision(draft));
}

#[test]
fn sealed_votes_stay_private_until_everyone_has_answered() {
    let mut w = War::new();
    let draft = w.decision(true, &["will", "alex"]);
    let d = w.ok("will", Action::ProposeDecision(draft));
    w.ok("will", vote(&d, Some(2), "SECRET-FIRST"));
    // Changing one's mind replaces it without showing that it changed.
    w.ok("will", vote(&d, Some(1), "SECRET-SECOND"));
    let hidden = &w.board().decisions[&d];
    assert!(hidden.is_hidden() && hidden.votes.is_empty());
    assert_eq!(hidden.responded, [w.member("will")]);
    assert!(!w.log.contains("SECRET"), "leaked into events or activity");
    assert!(w.replica.sealed.is_empty());
    let chat = Action::Remark {
        on: Subject::Decision(d.clone()),
        body: "I said 1".into(),
    };
    w.fails("will", chat.clone(), ErrorCode::Conflict);
    let hint = Action::Recommend {
        decision_id: d.clone(),
        option: 1,
        reason: "Vote like me".into(),
    };
    w.fails("will", hint.clone(), ErrorCode::Conflict);
    w.ok("sam-bot", hint);

    w.ok("alex", vote(&d, Some(2), "Other"));
    let shown = &w.board().decisions[&d];
    assert_eq!(shown.status, DecisionStatus::Open);
    assert_eq!(shown.votes.len(), 2);
    assert!(w.log.contains("SECRET-SECOND") && !w.log.contains("SECRET-FIRST"));
    assert!(w.state.sealed.is_empty(), "private copies are erased");
    w.ok("will", chat);
    w.ok("alex", vote(&d, Some(1), "Fine"));
    assert_eq!(w.board().decisions[&d].status, DecisionStatus::Agreed);
}

#[test]
fn withdrawing_never_publishes_sealed_votes() {
    let mut w = War::new();
    let draft = w.decision(true, &["will", "alex"]);
    let d = w.ok("alex", Action::ProposeDecision(draft));
    w.ok("will", vote(&d, Some(2), "SECRET"));
    w.fails("sam", withdraw(&d), ErrorCode::Forbidden);
    w.fails("alex-bot", withdraw(&d), ErrorCode::Forbidden);
    w.ok("alex", withdraw(&d));
    assert!(!w.log.contains("SECRET") && w.state.sealed.is_empty());
}

#[test]
fn superseding_needs_the_same_people_and_keeps_history() {
    let mut w = War::new();
    let draft = w.decision(false, &["will", "alex"]);
    let old = w.ok("will", Action::ProposeDecision(draft));
    w.ok("will", vote(&old, Some(1), "ok"));
    w.ok("alex", vote(&old, Some(1), "ok"));
    let mut next = w.decision(false, &["will"]);
    next.supersedes = Some(old.clone());
    w.fails(
        "will",
        Action::ProposeDecision(next.clone()),
        ErrorCode::Forbidden,
    );
    next.parties.push(w.member("alex"));
    let new = w.ok("will", Action::ProposeDecision(next.clone()));
    w.fails("will", Action::ProposeDecision(next), ErrorCode::Conflict);
    w.ok("will", vote(&new, Some(2), "ok"));
    assert_eq!(w.board().decisions[&old].status, DecisionStatus::Agreed);
    w.ok("alex", vote(&new, Some(2), "ok"));
    let before = &w.board().decisions[&old];
    assert_eq!(before.status, DecisionStatus::Superseded);
    assert_eq!(before.superseded_by, Some(new));
    assert_eq!((before.outcome, before.votes.len()), (Some(1), 2));
}

#[test]
fn follow_ups_need_agreement_and_a_person_and_run_once() {
    let mut w = War::new();
    let mut draft = w.decision(false, &["will"]);
    let task = |title: &str| TaskDraft {
        title: title.into(),
        assignee: Some(w.target("alex-bot")),
        ..TaskDraft::default()
    };
    draft.follow_ups = vec![
        FollowUpDraft {
            task: task("Sign Stripe"),
            option: Some(1),
        },
        FollowUpDraft {
            task: task("Sign Adyen"),
            option: Some(2),
        },
    ];
    let d = w.ok("will-bot", Action::ProposeDecision(draft));
    let approve = |index| Action::ApproveFollowUp {
        decision_id: d.clone(),
        index,
        assignee: None,
    };
    w.fails("will", approve(0), ErrorCode::Conflict);
    w.ok("will", vote(&d, Some(1), "ok"));
    assert!(w.state.tasks.is_empty(), "agreement alone starts nothing");
    w.fails("will-bot", approve(0), ErrorCode::Forbidden);
    w.fails("sam", approve(0), ErrorCode::Forbidden);
    w.fails("will", approve(1), ErrorCode::Conflict);
    let task = w.ok("will", approve(0));
    assert_eq!(w.state.tasks[&task].title, "Sign Stripe");
    assert_eq!(
        w.board().decisions[&d].follow_ups[0].task_id,
        Some(task.clone())
    );
    w.fails("will", approve(0), ErrorCode::Conflict);
}

#[test]
fn concealed_findings_appear_together() {
    let mut w = War::new();
    let open = w.investigation(&["will-bot", "alex-bot", "sam"]);
    let i = w.ok("will", open);
    // A person cannot answer for their agent, or an agent for its person.
    w.fails("alex", finding(&i, "x"), ErrorCode::Forbidden);
    w.fails("sam-bot", finding(&i, "x"), ErrorCode::Forbidden);
    w.ok("will-bot", finding(&i, "SECRET-A"));
    w.ok("alex-bot", finding(&i, "SECRET-B"));
    let shown = &w.board().investigations[&i];
    assert!(shown.is_hidden() && shown.findings.is_empty());
    assert_eq!(shown.submitted, [fp("will-bot"), fp("alex-bot")]);
    assert!(!w.log.contains("SECRET"));
    let conclude = Action::ConcludeInvestigation {
        investigation_id: i.clone(),
        summary: "Checkout latency".into(),
    };
    w.fails("will", conclude.clone(), ErrorCode::Conflict);
    let critique = Action::Remark {
        on: Subject::Investigation(i.clone()),
        body: "A ignores mobile".into(),
    };
    w.fails("alex-bot", critique.clone(), ErrorCode::Conflict);
    assert_eq!(w.waits("sam"), [WaitingKind::Finding]);

    w.ok("sam", finding(&i, "Third"));
    let shown = &w.board().investigations[&i];
    assert_eq!(shown.status, InvestigationStatus::Comparing);
    let all: Vec<_> = shown
        .findings
        .iter()
        .map(|f| &f.content.conclusion)
        .collect();
    assert_eq!(all, ["SECRET-A", "SECRET-B", "Third"]);
    assert!(w.state.sealed.is_empty());
    w.fails("sam", finding(&i, "Copy"), ErrorCode::Conflict);
    w.ok("alex-bot", critique);
    w.fails("sam", conclude.clone(), ErrorCode::Forbidden);
    w.ok("will", conclude);
}

#[test]
fn excusing_and_cancelling_respect_what_was_sealed() {
    let mut w = War::new();
    let open = w.investigation(&["alex-bot", "sam-bot"]);
    let excuse = |i: &str, participant| Action::ExcuseParticipant {
        investigation_id: i.into(),
        participant,
    };
    let (alex, sam) = (w.target("alex-bot"), w.target("sam-bot"));
    let i = w.ok("will", open.clone());
    w.ok("alex-bot", finding(&i, "Only one"));
    w.fails("alex", excuse(&i, sam.clone()), ErrorCode::Forbidden);
    w.fails("will-bot", excuse(&i, sam.clone()), ErrorCode::Forbidden);
    w.fails("will", excuse(&i, alex), ErrorCode::Conflict);
    w.ok("will", excuse(&i, sam));
    assert_eq!(w.board().investigations[&i].findings.len(), 1);

    let i = w.ok("will", open);
    w.ok("alex-bot", finding(&i, "SECRET"));
    let cancel = Action::CancelInvestigation {
        investigation_id: i.clone(),
        reason: "Moot".into(),
    };
    w.fails("alex", cancel.clone(), ErrorCode::Forbidden);
    w.ok("will", cancel);
    assert!(!w.log.contains("SECRET") && w.state.sealed.is_empty());
}

#[test]
fn a_backup_forgets_who_answered_a_hidden_investigation() {
    let mut w = War::new();
    let open = w.investigation(&["alex-bot", "sam-bot"]);
    let i = w.ok("will", open);
    w.ok("alex-bot", finding(&i, "Lost"));
    let record = Record::Investigation(w.board().investigations[&i].clone());
    let Record::Investigation(back) = restored(record).unwrap() else {
        panic!("another kind")
    };
    assert!(back.submitted.is_empty());
    let mut board = w.board().clone();
    assert!(validate_restored(&board).is_err());
    board.put(Record::Investigation(back));
    validate_restored(&board).unwrap();
    // Even if it was restored as it was, a listed name does not count as a finding.
    w.state.sealed.clear();
    w.ok("sam-bot", finding(&i, "Second"));
    assert!(w.board().investigations[&i].is_hidden());
}

#[test]
fn input_is_bounded_and_capabilities_apply() {
    let mut w = War::new();
    let mut long = objective(None);
    long.outcome = "x".repeat(bounds::DETAIL + 1);
    w.fails(
        "will",
        Action::CreateObjective(long),
        ErrorCode::LimitExceeded,
    );
    let mut odd = objective(None);
    odd.title = "two\nlines".into();
    w.fails("will", Action::CreateObjective(odd), ErrorCode::Invalid);

    let update = Command::UpdateAgent {
        identity_id: fp("will-bot"),
        label: "will-bot".into(),
        capabilities: [Capability::Review].into(),
        expires_at: None,
    };
    w.command("will", update).unwrap();
    w.fails("will-bot", create(None), ErrorCode::Forbidden);
    let open = w.investigation(&["will-bot"]);
    w.fails("will", open, ErrorCode::Conflict);
    let draft = w.decision(false, &["will"]);
    w.fails(
        "will-bot",
        Action::ProposeDecision(draft),
        ErrorCode::Forbidden,
    );
    // A typo in a draft is an error, not a public vote.
    let typo = r#"{"title":"T","options":[],"parties":[],"seald":true}"#;
    assert!(serde_json::from_str::<DecisionDraft>(typo).is_err());
}

#[test]
fn room_for_sealed_findings_is_reserved() {
    let mut w = War::new();
    let who = ["will", "will-bot", "alex", "alex-bot", "sam", "sam-bot"];
    let mut last = String::new();
    // Far below the record limit, but each one could still need all of its room.
    loop {
        let open = w.investigation(&who);
        match w.act("will", open) {
            Ok(id) => last = id,
            Err(e) => {
                assert_eq!(e.code, ErrorCode::LimitExceeded);
                break;
            }
        }
    }
    let count = w.board().investigations.len();
    assert!((20..30).contains(&count), "{count}");
    let big = |c: &str| Action::SubmitFinding {
        investigation_id: last.clone(),
        finding: FindingDraft {
            conclusion: c.repeat(bounds::DETAIL),
            detail: c.repeat(bounds::FINDING_DETAIL),
            ..FindingDraft::default()
        },
    };
    w.fails("will", big("\""), ErrorCode::LimitExceeded);
    for who in who {
        w.ok(who, big("x"));
    }
    assert_eq!(w.board().investigations[&last].findings.len(), who.len());
}

#[test]
fn a_forged_or_circular_backup_is_refused() {
    let mut w = War::new();
    let (a, b) = (w.ok("will", create(None)), w.ok("will", create(None)));
    w.ok("will", depend(on(&a), on(&b)));
    let draft = w.decision(false, &["will", "alex"]);
    let d = w.ok("will", Action::ProposeDecision(draft));
    w.ok("will", vote(&d, Some(1), "ok"));
    let good = w.board().clone();
    validate_restored(&good).unwrap();

    let mut circular = good.clone();
    let back = Dependency {
        on: on(&a),
        optional: false,
    };
    circular.objectives.get_mut(&b).unwrap().depends_on = vec![back];
    assert!(validate_restored(&circular).is_err());

    let mut forged = good.clone();
    let decision = forged.decisions.get_mut(&d).unwrap();
    (decision.status, decision.outcome) = (DecisionStatus::Agreed, Some(1));
    assert!(validate_restored(&forged).is_err(), "Alex never agreed");

    w.ok("alex", vote(&d, Some(1), "ok"));
    validate_restored(w.board()).unwrap();
}
