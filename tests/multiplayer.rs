//! End-to-end acceptance: several people and agents on one real local Worker. See docs/acceptance.md.
//!
//! Every test founds its own disposable workspace, so tests cannot affect each other.

mod cli;
mod harness;
mod releases;
mod v2;

use std::{
    env,
    time::{Duration, Instant},
};

use harness::*;
use tokio::{task::JoinSet, time::sleep};
use war_client::{Client, Start, new_id};
use war_core::{
    ActivityKind, AuthPurpose, Capability, Command, ErrorCode, InboxKind, Role, SearchKind, Target,
    TaskStatus, Verdict, limits,
};
use war_protocol::{
    ClientMessage, MAX_RESYNC_EVENTS, PresenceStatus, PresenceUpdate, Query, QueryResult, Sync,
    close,
};

/// The whole journey of one task between two people and their agents, as both people watch it live.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_task_goes_from_request_to_approved_result_across_two_teams() {
    const FIRST: &str = "# Findings\n\nThe slowest percentile waits for a *cold* cache.\n";
    const SECOND: &str =
        "# Findings\n\nCold cache: 1.8 s. Warm: 90 ms. Measured over 200 sign-ins.\n";
    let Team {
        room,
        will,
        wills_agent,
        alex,
        alexs_agent,
    } = &Team::assemble().await;

    // Who is who.
    let role = |peer: &Peer| peer.client.welcome().unwrap().member.role;
    assert_eq!((role(will), role(alex)), (Role::Admin, Role::Member));
    assert!(will.actor().is_human() && alex.actor().is_human());
    assert!(!wills_agent.actor().is_human() && !alexs_agent.actor().is_human());
    assert_eq!(
        wills_agent.member_id(),
        will.member_id(),
        "an agent belongs to its owner"
    );
    assert_eq!(
        alexs_agent.member_id(),
        alex.member_id(),
        "an agent belongs to its owner"
    );

    // Will's agent asks Alex for something, in Will's project.
    let project = will
        .does("create a project", create_project("Launch"))
        .await
        .op_id
        .clone();
    wills_agent
        .sees("the project", |s| s.projects.get(&project).map(drop))
        .await;
    let create = create_task_in(Some(&project), "Find out why sign-in is slow");
    let task = &wills_agent
        .does("create a task", create)
        .await
        .op_id
        .clone();
    let to_alex = Some(Target::member(alex.member_id()));
    let assign = Command::AssignTask {
        task_id: task.clone(),
        assignee: to_alex.clone(),
    };
    wills_agent.does("assign the task to Alex", assign).await;
    for person in [will, alex, alexs_agent] {
        let is = |t: &war_core::Task| t.assignee == to_alex && t.status == TaskStatus::Open;
        let seen = person.sees_task("the assigned task", task, is).await;
        assert_eq!((seen.number, seen.project_id.as_ref()), (1, Some(&project)));
        assert_eq!(seen.creator, wills_agent.actor());
    }
    assert_eq!(alex.inbox_item(InboxKind::Assigned).await.task_id, *task);
    assert_eq!(
        alexs_agent.inbox_item(InboxKind::Assigned).await.task_id,
        *task
    );
    wills_agent
        .cannot(
            "claim a task of someone else",
            claim(task),
            ErrorCode::Forbidden,
        )
        .await;

    // Alex's agent takes it, and both people see that.
    let claim_id = &alexs_agent
        .does("claim the task", claim(task))
        .await
        .op_id
        .clone();
    let working = PresenceUpdate {
        objective_id: None,
        status: PresenceStatus::Working,
        task_id: Some(task.clone()),
    };
    alexs_agent.client.set_presence(working).await.unwrap();
    for person in [will, alex] {
        let is = |t: &war_core::Task| t.status == TaskStatus::InProgress;
        let seen = person.sees_task("the claim", task, is).await;
        let seen = seen.claim.expect("a task in progress has a claim");
        assert_eq!((&seen.id, seen.holder), (claim_id, alexs_agent.actor()));
        let present = eventually(|| {
            let entries = person.client.presence();
            entries
                .into_iter()
                .find(|p| p.task_id.as_ref() == Some(task))
        });
        let present = present
            .await
            .expect("presence shows who is working on the task");
        assert_eq!(present.actor, alexs_agent.actor());
    }

    // It cannot continue without an answer from Will's side.
    let question = ask(task, true, "Do you mean the first sign-in of the day?");
    let question = alexs_agent
        .does("ask a blocking question", question)
        .await
        .op_id
        .clone();
    will.sees_task("the block", task, |t| t.is_blocked()).await;
    assert_eq!(
        will.inbox_item(InboxKind::QuestionAsked).await.subject_id,
        question
    );
    assert_eq!(
        wills_agent
            .inbox_item(InboxKind::QuestionAsked)
            .await
            .subject_id,
        question
    );
    alexs_agent
        .cannot(
            "complete a blocked task",
            complete(task, None),
            ErrorCode::Blocked,
        )
        .await;
    let answer = |body: &str| Command::AnswerQuestion {
        question_id: question.clone(),
        body: body.into(),
    };
    alex.cannot(
        "answer for Will's side",
        answer("Yes?"),
        ErrorCode::Forbidden,
    )
    .await;
    wills_agent
        .does("answer the question", answer("Yes, the first one."))
        .await;
    alexs_agent
        .sees_task("the task unblocked", task, |t| !t.is_blocked())
        .await;
    assert_eq!(
        alexs_agent
            .inbox_item(InboxKind::QuestionAnswered)
            .await
            .subject_id,
        question
    );
    assert_eq!(
        will.inbox_kinds().await,
        [].into(),
        "an answered question leaves the inbox"
    );

    // First revision: Will's agent reviews it independently and wants more.
    let work = submit(task, Some(claim_id), FIRST, Some(wills_agent));
    let first = alexs_agent.does("submit findings", work).await;
    let wire = serde_json::to_string(&*first).unwrap();
    assert!(
        !wire.contains("percentile"),
        "submission bodies must stay out of events: {wire}"
    );
    let first = first.op_id.clone();
    let review = &format!("{first}-0");
    will.sees_task("the submission", task, |t| t.status == TaskStatus::InReview)
        .await;
    assert_eq!(
        will.inbox_item(InboxKind::SubmissionReceived).await.task_id,
        *task
    );
    assert_eq!(
        will.inbox_item(InboxKind::ReviewRequested).await.subject_id,
        *review
    );
    let take = Command::ClaimReview {
        review_id: review.clone(),
        lease_ms: None,
    };
    alexs_agent
        .cannot("review its own work", take.clone(), ErrorCode::Forbidden)
        .await;
    alex.cannot(
        "take a review meant for Will's side",
        take.clone(),
        ErrorCode::Forbidden,
    )
    .await;
    alexs_agent
        .cannot(
            "complete before the review",
            complete(task, None),
            ErrorCode::ReviewsPending,
        )
        .await;
    wills_agent.does("claim the review", take).await;
    let verdict = |review: &str, verdict, body: &str| Command::SubmitReview {
        review_id: review.into(),
        claim_id: None,
        verdict,
        body: body.into(),
    };
    let approve = verdict(review, Verdict::Approved, "");
    will.cannot(
        "submit a review his agent holds",
        approve,
        ErrorCode::AlreadyClaimed,
    )
    .await;
    assert_eq!(read_submission(wills_agent, &first).await, FIRST);
    let changes = verdict(review, Verdict::ChangesRequested, "Please add numbers.");
    wills_agent.does("request changes", changes).await;
    alexs_agent
        .sees_task("the reopened task", task, |t| t.status == TaskStatus::Open)
        .await;
    assert_eq!(
        alexs_agent
            .inbox_item(InboxKind::ReviewCompleted)
            .await
            .subject_id,
        *review
    );

    // Second revision: approved. The first one stays as it was.
    let work = submit(task, None, SECOND, Some(wills_agent));
    let second = alexs_agent
        .does("submit a second revision", work)
        .await
        .op_id
        .clone();
    let version = |id: &str| alexs_agent.client.state().submissions[id].version;
    assert_eq!((version(&first), version(&second)), (1, 2));
    assert_eq!(read_submission(will, &first).await, FIRST);
    assert_eq!(read_submission(will, &second).await, SECOND);
    let approve = verdict(&format!("{second}-0"), Verdict::Approved, "Clear now.");
    wills_agent
        .does("approve the second revision", approve)
        .await;

    // Will closes it, and both people see the result.
    let note = "We will warm the cache.";
    let done = will
        .does("complete the task", complete(task, Some(note)))
        .await;
    for person in [will, alex] {
        let seen = person
            .sees_task("the result", task, |t| t.status == TaskStatus::Done)
            .await;
        assert_eq!(seen.closed_by, Some(will.actor()));
        assert_eq!(seen.resolution.as_deref(), Some(note));
        assert_eq!((seen.claim, seen.latest_version), (None, 2));
    }

    // Notifications stay until each principal acknowledges them.
    let news = alexs_agent.inbox(false).await;
    assert_eq!(news.len(), 3, "two reviews and one answer: {news:#?}");
    assert!(
        news.iter().all(|item| item.kind.is_notification()),
        "{news:#?}"
    );
    let ack = Command::AckInbox {
        item_ids: news.iter().map(|item| item.id.clone()).collect(),
    };
    let last = alexs_agent.does("acknowledge its inbox", ack).await;
    assert!(done.seq() < last.seq());
    assert_eq!(alexs_agent.inbox(false).await, []);
    let all = alexs_agent.inbox(true).await;
    assert!(
        all.len() == 3 && all.iter().all(|item| item.acked),
        "{all:#?}"
    );
    assert_eq!(
        alex.inbox(false).await.len(),
        3,
        "Alex did not acknowledge anything"
    );

    // The history of the task names every step and who did it.
    let history = Query::Activity {
        before_seq: None,
        task_id: Some(task.clone()),
        project_id: None,
        limit: None,
    };
    let QueryResult::Activity { mut activity, .. } = will.query("the history", history).await
    else {
        panic!("a history query was answered with something else")
    };
    activity.reverse();
    let steps: Vec<_> = activity.into_iter().map(|a| (a.kind, a.actor)).collect();
    use ActivityKind::*;
    let expected = [
        (TaskCreated, wills_agent),
        (TaskAssigned, wills_agent),
        (TaskClaimed, alexs_agent),
        (QuestionAsked, alexs_agent),
        (QuestionAnswered, wills_agent),
        (WorkSubmitted, alexs_agent),
        (ReviewClaimed, wills_agent),
        (ReviewSubmitted, wills_agent),
        (WorkSubmitted, alexs_agent),
        (ReviewSubmitted, wills_agent),
        (TaskCompleted, will),
    ];
    assert_eq!(steps, expected.map(|(kind, by)| (kind, by.actor())));

    // Search finds the task by title, and the submission by words that only its body has.
    for (text, kind) in [
        ("sign-in slow", SearchKind::Task),
        ("percentile", SearchKind::Submission),
    ] {
        let query = Query::Search {
            text: text.into(),
            limit: None,
        };
        let QueryResult::Search { hits } = alex.query("search results", query).await else {
            panic!("a search was answered with something else")
        };
        let found = hits
            .iter()
            .any(|h| h.kind == kind && h.task_id.as_ref() == Some(task));
        assert!(found, "{text:?} does not find the {kind:?}: {hits:#?}");
    }

    // Nobody missed or repeated an event, and all hold the same workspace, also a late arrival.
    let late = room.enter("Alex's phone", &alex.key).await.unwrap();
    for peer in [will, wills_agent, alex, alexs_agent] {
        peer.assert_unbroken_until(last.seq()).await;
        let (theirs, fresh) = (peer.client.state(), late.client.state());
        assert_same_workspace(
            &format!("{} and a new snapshot", peer.name),
            &theirs,
            &fresh,
            late.client.server_now(),
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn exactly_one_of_four_simultaneous_claims_wins() {
    let team = &Team::assemble().await;
    let peers = team.everyone();
    for round in 1..=10 {
        let title = format!("Race {round}");
        let task = &team
            .will
            .does("create a task", create_task(&title))
            .await
            .op_id
            .clone();
        for peer in peers {
            peer.sees_task("the task", task, |_| true).await;
        }
        let run = |peer: &Peer| {
            let client = peer.client.clone();
            async move { client.command(claim(task)).await }
        };
        let (a, b, c, d) = tokio::join!(run(peers[0]), run(peers[1]), run(peers[2]), run(peers[3]));
        let mut winners = vec![];
        for (peer, result) in peers.into_iter().zip([a, b, c, d]) {
            match result {
                Ok(ack) => winners.push((peer, ack.event.op_id.clone())),
                lost => refused(
                    &format!("{title}: {}", peer.name),
                    lost,
                    ErrorCode::AlreadyClaimed,
                ),
            }
        }
        let names: Vec<_> = winners.iter().map(|(peer, _)| &peer.name).collect();
        let [(winner, token)] = &winners[..] else {
            panic!("{title} was won by {names:?}")
        };
        for peer in peers {
            let seen = peer
                .sees_task("the winner", task, |t| t.claim.is_some())
                .await
                .claim
                .unwrap();
            assert_eq!(
                (&seen.holder, &seen.id),
                (&winner.actor(), token),
                "{title}: {}",
                peer.name
            );
        }

        // A released claim can be taken again, and then the old token is worthless.
        winner
            .does(
                "release",
                Command::ReleaseClaim {
                    task_id: task.clone(),
                },
            )
            .await;
        winner.does("claim again", claim(task)).await;
        let stale = submit(task, Some(token), "Late work", None);
        winner
            .cannot(
                "submit under a superseded claim",
                stale,
                ErrorCode::ClaimLost,
            )
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn an_operation_id_commits_once_however_often_it_is_sent() {
    let (room, laptop) = Room::found().await;
    let phone = room.enter("Will's phone", &laptop.key).await.unwrap();
    let alex = room.admit(&laptop, "Alex").await;
    let before = alex.client.state().seq;

    // The same operation from two devices at the same moment, and once more afterwards.
    let op = new_id();
    let send = |peer: &Peer| {
        let (client, op) = (peer.client.clone(), op.clone());
        async move {
            client
                .command_with_id(op, create_task("Only once"))
                .await
                .unwrap()
        }
    };
    let (one, two) = tokio::join!(send(&laptop), send(&phone));
    let three = send(&laptop).await;
    assert_ne!(
        one.duplicate, two.duplicate,
        "exactly one of the two is the original"
    );
    assert!(three.duplicate);
    assert_eq!(one.event, two.event);
    assert_eq!(one.event, three.event);
    assert_eq!(one.event.seq(), before + 1);

    // Another person cannot reuse it, and learns nothing about the original.
    let reused = alex.client.command_with_id(&*op, create_task("Mine")).await;
    refused(
        "Alex reuses Will's operation ID",
        reused,
        ErrorCode::OpConflict,
    );

    // A refused operation leaves its ID unused.
    let op = new_id();
    let missing = laptop
        .client
        .command_with_id(&*op, claim("no-such-task"))
        .await;
    refused(
        "claiming a task that does not exist",
        missing,
        ErrorCode::NotFound,
    );
    let retried = laptop
        .client
        .command_with_id(&*op, create_task("Second"))
        .await
        .unwrap();
    assert!(!retried.duplicate);
    assert_eq!(
        retried.event.seq(),
        before + 2,
        "a refused operation takes no sequence number"
    );

    for peer in [&laptop, &phone, &alex] {
        peer.assert_unbroken_until(before + 2).await;
        assert_eq!(peer.client.state().tasks.len(), 2, "{}", peer.name);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_broken_connection_resumes_without_gaps_or_repeats() {
    let (room, will) = Room::found().await;
    let (network, alex) = alex_on_his_own_network(&room, &will).await;

    // Offline: the last state stays readable, and a command waits.
    network.go_down(&alex).await;
    for n in 1..=30 {
        will.does("create a task", create_task(&format!("Task {n}")))
            .await;
    }
    assert_eq!(alex.client.state().tasks.len(), 0, "Alex is offline");
    let client = alex.client.clone();
    let written_offline =
        tokio::spawn(async move { client.command(create_task("Written offline")).await });
    network.come_back(&alex).await;
    let ack = written_offline
        .await
        .unwrap()
        .expect("a command survives a reconnection");
    assert!(!ack.duplicate);

    // The answer is lost after the Worker has committed. The client repeats the operation by itself.
    network.lose_answers();
    let client = alex.client.clone();
    let unanswered = tokio::spawn(async move { client.command(create_task("Unanswered")).await });
    let committed = |s: &war_core::State| s.tasks.values().any(|t| t.title == "Unanswered");
    will.sees("the unanswered task", |s| committed(s).then_some(()))
        .await;
    assert!(!committed(&alex.client.state()), "Alex cannot know yet");
    network.go_down(&alex).await;
    network.come_back(&alex).await;
    let ack = unanswered
        .await
        .unwrap()
        .expect("a lost answer is repeated");
    assert!(ack.duplicate, "the operation was sent again and recognized");

    let last = will
        .does("create a task", create_task("The end"))
        .await
        .seq();
    for peer in [&will, &alex] {
        peer.assert_unbroken_until(last).await;
    }
    let fresh = room.enter("Alex's phone", &alex.key).await.unwrap();
    let now = fresh.client.server_now();
    assert_same_workspace(
        "Will and Alex",
        &will.client.state(),
        &alex.client.state(),
        now,
    );
    assert_same_workspace(
        "Alex and a new snapshot",
        &alex.client.state(),
        &fresh.client.state(),
        now,
    );
    assert_eq!(fresh.client.state().tasks.len(), 33);
}

/// More events than the server replays one by one, and more records than fit on one snapshot page.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_long_absence_ends_with_a_complete_snapshot() {
    let (room, will) = Room::found().await;
    let (network, alex) = alex_on_his_own_network(&room, &will).await;
    let before = alex.client.state().seq;
    network.go_down(&alex).await;

    let count = MAX_RESYNC_EVENTS + 20;
    let mut done = 0;
    while done < count {
        let mut batch = JoinSet::new();
        for n in done..count.min(done + 50) {
            let client = will.client.clone();
            batch.spawn(async move { client.command(create_task(&format!("Task {n}"))).await });
        }
        while let Some(result) = batch.join_next().await {
            result
                .unwrap()
                .unwrap_or_else(|e| panic!("after {done} tasks: {e:?}"));
            done += 1;
        }
    }

    network.come_back(&alex).await;
    alex.catches_up(before + count as i64).await;
    assert_eq!(alex.snapshots(), 2, "the gap is too long for single events");
    let numbers: Vec<i64> = {
        let mut numbers: Vec<_> = alex
            .client
            .state()
            .tasks
            .values()
            .map(|t| t.number)
            .collect();
        numbers.sort();
        numbers
    };
    assert_eq!(numbers, (1..=count as i64).collect::<Vec<_>>());
    assert_same_workspace(
        "Will and Alex",
        &will.client.state(),
        &alex.client.state(),
        alex.client.server_now(),
    );
    will.assert_unbroken_until(before + count as i64).await;

    // Live updates continue from there.
    let next = will
        .does("create a task", create_task("After the snapshot"))
        .await;
    alex.sees_task("the next task", &next.op_id, |_| true).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn markdown_arrives_byte_for_byte_and_bounded() {
    let (room, will) = Room::found().await;
    let alex = room.admit(&will, "Alex").await;
    let hostile = "# Résumé 👩‍💻\r\n\r\n`a\tb`  \n<script>alert(1)</script>\n\
                   \u{202e}right to left\u{202c} \u{1b}[31mred\u{1b}[0m \\u0000 \"quoted\" 日本語\n\n\n";
    let largest = hostile.to_owned() + &"x".repeat(limits::SUBMISSION_BODY_MAX - hostile.len());

    for (what, body) in [("hostile", hostile), ("largest", &largest)] {
        let task = will
            .does("create a task", create_task(what))
            .await
            .op_id
            .clone();
        alex.sees_task("the task", &task, |_| true).await;
        let work = submit(&task, None, body, None);
        let submission = alex
            .does(&format!("submit the {what} body"), work)
            .await
            .op_id
            .clone();
        let received = read_submission(&will, &submission).await;
        assert!(
            received == body,
            "the {what} body changed; it is now {} bytes",
            received.len()
        );
    }

    let task = will
        .does("create a task", create_task("invalid Markdown"))
        .await
        .op_id
        .clone();
    let nul = submit(&task, None, "before\0after", None);
    will.cannot("submit embedded NUL", nul, ErrorCode::Invalid)
        .await;
    let work = submit(&task, None, &(largest + "x"), None);
    will.cannot("submit one byte too many", work, ErrorCode::LimitExceeded)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn agents_and_members_stay_within_their_authority() {
    let team = &Team::assemble().await;
    let Team {
        room,
        will,
        wills_agent,
        alex,
        ..
    } = team;
    let task = &will
        .does("create a task", create_task("Shared"))
        .await
        .op_id
        .clone();

    // A read-only agent sees everything live and changes nothing.
    let reader = room.delegate(will, "Reader", [], None).await;
    reader.sees_task("the task", task, |_| true).await;
    let new = will
        .does("create a task", create_task("Live"))
        .await
        .op_id
        .clone();
    reader.sees_task("a live update", &new, |_| true).await;
    let QueryResult::Task(detail) = reader
        .query("a task", Query::Task { task: "#1".into() })
        .await
    else {
        panic!("a task query was answered with something else")
    };
    assert_eq!(detail.task.id, *task);
    let changes = [
        ("create a task", create_task("No")),
        ("claim", claim(task)),
        ("submit", submit(task, None, "No", None)),
        ("complete", complete(task, None)),
        ("ask", ask(task, false, "May I?")),
        ("comment", comment(task, "No")),
    ];
    for (what, command) in changes {
        reader.cannot(what, command, ErrorCode::Forbidden).await;
    }

    // New capabilities apply to the open connection, and so does their removal.
    let grant = |capabilities: &[Capability]| Command::UpdateAgent {
        identity_id: reader.actor().identity_id,
        label: "Reader".into(),
        capabilities: capabilities.iter().copied().collect(),
        expires_at: None,
    };
    will.does("let the reader discuss", grant(&[Capability::Discuss]))
        .await;
    reader.does("comment", comment(task, "Now I may")).await;
    reader
        .cannot("claim", claim(task), ErrorCode::Forbidden)
        .await;
    will.does("make it read-only again", grant(&[])).await;
    reader
        .cannot("comment", comment(task, "No longer"), ErrorCode::Forbidden)
        .await;

    // An administrator's agent is not an administrator, even with every capability. Nor is a member.
    let stranger = human();
    for peer in [wills_agent, alex] {
        let signed = room.invitation(peer, stranger.public(), Role::Admin, HOUR);
        let invited = peer
            .client
            .command_with_id(&*signed.invitation.id, invite(&signed))
            .await;
        refused(
            &format!("{} invites", peer.name),
            invited,
            ErrorCode::Forbidden,
        );
        let (me, other) = (peer.member_id(), reader.actor().identity_id);
        let promote = Command::SetMemberRole {
            member_id: me,
            role: Role::Admin,
        };
        peer.cannot("promote", promote, ErrorCode::Forbidden).await;
        let revoke = Command::RevokeMember {
            member_id: if peer.actor().is_human() { will } else { alex }.member_id(),
        };
        peer.cannot("revoke a member", revoke, ErrorCode::Forbidden)
            .await;
        let revoke = Command::RevokeIdentity { identity_id: other };
        peer.cannot("revoke an agent of Will", revoke, ErrorCode::Forbidden)
            .await;
        let rename = Command::RenameWorkspace {
            name: "Mine".into(),
        };
        peer.cannot("rename the workspace", rename, ErrorCode::Forbidden)
            .await;
        refused(
            &format!("{} exports", peer.name),
            peer.client.export().await,
            ErrorCode::Forbidden,
        );
    }
    wills_agent
        .cannot(
            "create a project",
            create_project("No"),
            ErrorCode::Forbidden,
        )
        .await;
    let delegate = Command::AuthorizeAgent {
        identity: agent().public().clone(),
        label: "Helper".into(),
        capabilities: Capability::all(),
        expires_at: None,
    };
    wills_agent
        .cannot("delegate further", delegate, ErrorCode::Forbidden)
        .await;

    // The last administrator cannot lock everybody out.
    let step_down = Command::SetMemberRole {
        member_id: will.member_id(),
        role: Role::Member,
    };
    will.cannot(
        "step down as the only administrator",
        step_down,
        ErrorCode::Conflict,
    )
    .await;
    let leave = Command::RevokeMember {
        member_id: will.member_id(),
    };
    will.cannot(
        "leave as the only administrator",
        leave,
        ErrorCode::Conflict,
    )
    .await;

    // A key without membership gets nothing.
    refused(
        "a stranger enters",
        room.enter("Mallory", &stranger).await.map(drop),
        ErrorCode::Unauthenticated,
    );
    let taken = Peer::connect("Mallory", &stranger, room.founding(&stranger))
        .await
        .map(drop);
    refused(
        "a stranger founds an existing workspace",
        taken,
        ErrorCode::WorkspaceExists,
    );
    let nowhere = Room::vacant();
    assert!(
        nowhere.enter("Will", &will.key).await.is_err(),
        "a workspace appeared from nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn an_invitation_admits_only_its_recipient_and_only_once() {
    let (room, will) = &Room::found().await;
    let (alexs_key, mallory) = (human(), human());
    let invitation = room.invite(will, &alexs_key, HOUR).await;

    let stolen = room.join("Mallory", &mallory, &invitation).await.map(drop);
    refused(
        "Mallory uses Alex's invitation",
        stolen,
        ErrorCode::Forbidden,
    );
    let mut redirected = invitation.clone();
    redirected.invitation.recipient_id = mallory.public().id.clone();
    let redirected = room.join("Mallory", &mallory, &redirected).await.map(drop);
    refused(
        "Mallory rewrites the recipient",
        redirected,
        ErrorCode::Unauthenticated,
    );
    let mut promoted = invitation.clone();
    promoted.invitation.role = Role::Admin;
    let promoted = room.join("Alex", &alexs_key, &promoted).await.map(drop);
    refused(
        "Alex rewrites the role",
        promoted,
        ErrorCode::Unauthenticated,
    );
    let unregistered = room.invitation(will, mallory.public(), Role::Member, HOUR);
    let unregistered = room
        .join("Mallory", &mallory, &unregistered)
        .await
        .map(drop);
    refused(
        "an invitation the server never saw",
        unregistered,
        ErrorCode::InviteUnavailable,
    );

    // Alex accepts on two devices at once. One membership results, and the invitation is used up.
    let accept = || room.join("Alex", &alexs_key, &invitation);
    let (one, two) = tokio::join!(accept(), accept());
    let (alex, second) = match (one, two) {
        (Ok(alex), second) | (second, Ok(alex)) => (alex, second.map(drop)),
        (Err(one), Err(two)) => panic!("Alex could not join: {one:?}, {two:?}"),
    };
    refused("the second join", second, ErrorCode::AlreadyMember);
    refused(
        "a third join",
        accept().await.map(drop),
        ErrorCode::AlreadyMember,
    );
    let id = &invitation.invitation.id;
    let used = will
        .sees("the used invitation", |s| s.invites[id].consumed_by.clone())
        .await;
    assert_eq!(used, alex.member_id());
    assert_eq!(will.client.state().members.len(), 2);
    assert_eq!(alex.client.welcome().unwrap().member.role, Role::Member);
    let revoke = Command::RevokeMember {
        member_id: alex.member_id(),
    };
    will.does("revoke Alex", revoke).await;
    refused(
        "a return after revocation",
        accept().await.map(drop),
        ErrorCode::Revoked,
    );

    // Withdrawn and expired invitations are worthless.
    let sam = human();
    let withdrawn = room.invite(will, &sam, HOUR).await;
    let revoke = Command::RevokeInvite {
        invite_id: withdrawn.invitation.id.clone(),
    };
    will.does("withdraw the invitation", revoke).await;
    let late = room.join("Sam", &sam, &withdrawn).await.map(drop);
    refused("a withdrawn invitation", late, ErrorCode::InviteUnavailable);
    let brief = room.invite(will, &sam, 1_500).await;
    server_time_passes(will, brief.invitation.expires_at).await;
    let late = room.join("Sam", &sam, &brief).await.map(drop);
    refused("an expired invitation", late, ErrorCode::InviteExpired);

    // An invitation is only as good as its inviter.
    let dana = room.admit(will, "Dana").await;
    let role = |role| Command::SetMemberRole {
        member_id: dana.member_id(),
        role,
    };
    will.does("promote Dana", role(Role::Admin)).await;
    let from_dana = room.invite(&dana, &sam, HOUR).await;
    will.does("demote Dana", role(Role::Member)).await;
    let late = room.join("Sam", &sam, &from_dana).await.map(drop);
    refused(
        "an invitation of a former administrator",
        late,
        ErrorCode::InviteUnavailable,
    );
}

/// A workspace larger than a single protocol frame, opened simultaneously by ten readers.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh ten_readers"]
async fn ten_readers_load_large_snapshots_and_continue_live() {
    let (room, will) = Room::found().await;
    let mut keys = vec![];
    for n in 1..=10 {
        let key = agent();
        let command = Command::AuthorizeAgent {
            identity: key.public().clone(),
            label: format!("Reader {n}"),
            capabilities: Default::default(),
            expires_at: None,
        };
        will.does("authorize reader", command).await;
        keys.push(key);
    }
    // 3 MiB in body text alone. The client must assemble multiple pages at one sequence.
    let body = "x".repeat(limits::TEXT_MAX);
    for n in 0..192 {
        let mut command = create_task(&format!("Large task {n}"));
        if let Command::CreateTask { body: text, .. } = &mut command {
            text.clone_from(&body);
        }
        will.does("seed a full task body", command).await;
    }
    let readers =
        futures_util::future::try_join_all(keys.iter().map(|key| room.enter("Reader", key)))
            .await
            .expect("all ten readers can synchronize concurrently");
    let snapshot = will.client.state();
    for reader in &readers {
        assert_same_workspace(
            "complete reader snapshot",
            &snapshot,
            &reader.client.state(),
            will.client.server_now(),
        );
    }
    let last = will
        .does("create after snapshots", create_task("Live again"))
        .await;
    for reader in &readers {
        reader
            .sees_task("post-snapshot event", &last.op_id, |_| true)
            .await;
        reader.assert_unbroken_until(last.seq()).await;
    }
}

/// Leave both sockets alone long enough for workerd to evict the object. The runtime's
/// development-only constructor log distinguishes a real wake from a merely idle object.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh idle_sockets"]
async fn idle_sockets_keep_their_session_across_delivery_and_revocation() {
    const IDLE: Duration = Duration::from_secs(16);
    let (room, owner) = Room::found().await;
    let agent = room.delegate(&owner, "Reader", [], None).await;
    let sessions =
        || [&owner, &agent].map(|peer| peer.client.welcome().unwrap().session_id.clone());
    let before = sessions();
    sleep(IDLE).await;
    let task = owner
        .does("send after idle", create_task("Wake the workspace"))
        .await;
    agent
        .sees_task("the event on its original socket", &task.op_id, |_| true)
        .await;
    agent.assert_unbroken_until(task.seq()).await;
    assert_eq!(sessions(), before);

    sleep(IDLE).await;
    assert_eq!(sessions(), before);
    let revoke = Command::RevokeIdentity {
        identity_id: agent.actor().identity_id,
    };
    let event = owner.does("revoke after idle", revoke).await;
    let reason = agent.is_cut_off("revocation on wake").await;
    assert_eq!(reason.code(), Some(ErrorCode::Revoked), "{reason:?}");
    assert_eq!(owner.client.welcome().unwrap().session_id, before[0]);
    owner.assert_unbroken_until(event.seq()).await;
    assert_eq!(agent.client.state().seq, task.seq());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn revocation_closes_open_connections_and_releases_work() {
    let Team {
        room,
        will,
        wills_agent,
        alex,
        alexs_agent,
    } = &Team::assemble().await;
    let phone = &room.enter("Alex's phone", &alex.key).await.unwrap();
    let task = &will
        .does("create a task", create_task("Claimed"))
        .await
        .op_id
        .clone();
    alexs_agent.does("claim it", claim(task)).await;
    will.sees_task("the claim", task, |t| t.claim.is_some())
        .await;

    // One agent.
    let start = Instant::now();
    let identity_id = alexs_agent.actor().identity_id;
    will.does(
        "revoke Alex's agent",
        Command::RevokeIdentity { identity_id },
    )
    .await;
    let reason = alexs_agent.is_cut_off("its revocation").await;
    println!(
        "revocation closed the agent's connection after {:?}",
        start.elapsed()
    );
    assert_eq!(reason.code(), Some(ErrorCode::Revoked), "{reason:?}");
    let back = room.enter("Alex's agent", &alexs_agent.key).await.map(drop);
    refused("a revoked agent returns", back, ErrorCode::Revoked);
    alex.sees_task("the released task", task, |t| {
        t.claim.is_none() && t.status == TaskStatus::Open
    })
    .await;
    alex.does("carry on", claim(task)).await;

    // A person, with every device.
    let revoke = Command::RevokeMember {
        member_id: alex.member_id(),
    };
    let revoked = will.does("revoke Alex", revoke).await;
    for device in [alex, phone] {
        let reason = device.is_cut_off("the revocation of Alex").await;
        assert_eq!(
            reason.code(),
            Some(ErrorCode::Revoked),
            "{}: {reason:?}",
            device.name
        );
        assert!(
            device
                .client
                .command(comment(task, "Still here?"))
                .await
                .is_err()
        );
    }
    let back = room.enter("Alex", &alex.key).await.map(drop);
    refused("a revoked member returns", back, ErrorCode::Revoked);
    will.sees_task("the task released again", task, |t| t.claim.is_none())
        .await;
    let gone = eventually(|| {
        let online = will.client.presence();
        online
            .iter()
            .all(|p| p.actor.member_id != alex.member_id())
            .then_some(())
    });
    assert!(
        gone.await.is_some(),
        "Alex is still shown: {:#?}",
        will.client.presence()
    );

    // Life goes on for the others, and nothing more reaches Alex.
    let after = wills_agent.does("claim the free task", claim(task)).await;
    will.assert_unbroken_until(after.seq()).await;
    for device in [alex, phone, alexs_agent] {
        assert!(
            device.client.state().seq <= revoked.seq(),
            "{} still listens",
            device.name
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_replaced_key_keeps_the_person_and_their_work() {
    let (room, will) = &Room::found().await;
    let alex = room.admit(will, "Alex").await;
    let (phones_key, new_key) = (human(), human());
    let authorize = Command::AuthorizeDevice {
        member_id: alex.member_id(),
        identity: phones_key.public().clone(),
        label: "Alex's phone".into(),
    };
    alex.does("add a phone", authorize).await;
    let phone = room
        .enter("Alex's phone", &phones_key)
        .await
        .expect("a second device can enter");
    assert_eq!(phone.member_id(), alex.member_id());
    let task = &will
        .does("create a task", create_task("In progress"))
        .await
        .op_id
        .clone();
    let token = &alex
        .does("claim it on the laptop", claim(task))
        .await
        .op_id
        .clone();

    // The laptop is replaced from the phone.
    let old = alex.actor().identity_id;
    let replace = Command::ReplaceKey {
        identity_id: old,
        replacement: new_key.public().clone(),
    };
    phone.does("replace the laptop's key", replace).await;
    let reason = alex.is_cut_off("the replacement of its key").await;
    assert_eq!(reason.code(), Some(ErrorCode::Revoked), "{reason:?}");
    let back = room.enter("the old laptop", &alex.key).await.map(drop);
    refused("the old key returns", back, ErrorCode::Revoked);
    let laptop = room
        .enter("Alex's new laptop", &new_key)
        .await
        .expect("the new key can enter");
    assert_eq!(laptop.member_id(), phone.member_id());
    let work = submit(task, Some(token), "Finished on the new laptop", None);
    laptop.does("submit under the claim it had", work).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_delegation_ends_on_time() {
    let (room, will) = &Room::found().await;
    let task = &will
        .does("create a task", create_task("Brief help"))
        .await
        .op_id
        .clone();
    let expires_at = will.client.server_now() + 6_000;
    let listener = room
        .delegate(will, "Listener", Capability::all(), Some(expires_at))
        .await;
    let speaker = room
        .delegate(will, "Speaker", Capability::all(), Some(expires_at))
        .await;
    speaker.does("comment in time", comment(task, "Here")).await;
    server_time_passes(will, expires_at).await;

    speaker
        .cannot(
            "comment too late",
            comment(task, "Still here"),
            ErrorCode::Revoked,
        )
        .await;
    let secret = will
        .does("create a task", create_task("After the end"))
        .await;
    let reason = listener.is_cut_off("its expiry").await;
    assert_eq!(reason.code(), Some(ErrorCode::Revoked), "{reason:?}");
    assert!(
        listener.client.state().seq < secret.seq(),
        "an expired agent received an event"
    );
    let back = room.enter("Listener", &listener.key).await.map(drop);
    refused("an expired agent returns", back, ErrorCode::Revoked);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_signature_works_once_for_one_purpose_server_and_key() {
    let (room, will) = &Room::found().await;
    let authenticate = |proof| ClientMessage::Authenticate {
        proof,
        sync: Sync::None,
    };
    let prove_to = |server: &str, wire: &Wire, key: &Key, purpose| {
        key.prove(&wire.challenge, &room.id, purpose, server)
            .expect("the challenge is well-formed")
    };
    let prove =
        |wire: &Wire, key: &Key, purpose| prove_to(room.endpoint.authority(), wire, key, purpose);

    // The same bare connection works with an honest proof, so the refusals below mean something.
    let wire = Wire::open(room).await;
    let honest = prove(&wire, &will.key, AuthPurpose::Authenticate);
    assert_eq!(
        wire.send(&authenticate(honest.clone())).await,
        Answer::Welcomed
    );

    let refused = Answer::Closed(Some(close::UNAUTHENTICATED));
    let wire = Wire::open(room).await;
    assert_eq!(
        wire.send(&authenticate(honest)).await,
        refused,
        "replayed on another connection"
    );

    let wire = Wire::open(room).await;
    let other = prove(&wire, &will.key, AuthPurpose::JoinWorkspace);
    assert_eq!(
        wire.send(&authenticate(other)).await,
        refused,
        "signed for joining"
    );

    let wire = Wire::open(room).await;
    let relayed = prove_to(
        "war.example.com",
        &wire,
        &will.key,
        AuthPurpose::Authenticate,
    );
    assert_eq!(
        wire.send(&authenticate(relayed)).await,
        refused,
        "signed for another server"
    );

    let wire = Wire::open(room).await;
    let mut forged = prove(&wire, &human(), AuthPurpose::Authenticate);
    forged.identity = will.key.public().clone();
    assert_eq!(
        wire.send(&authenticate(forged)).await,
        refused,
        "signed with another key"
    );

    let wire = Wire::open(room).await;
    let early = ClientMessage::Command {
        op_id: new_id(),
        command: create_task("Unsigned"),
    };
    assert_ne!(
        wire.send(&early).await,
        Answer::Welcomed,
        "a command before signing in"
    );
    will.does("create a task", create_task("Signed")).await;
    assert_eq!(
        will.client.state().tasks.len(),
        1,
        "the unsigned command was committed"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_backup_restores_people_and_work_into_a_new_workspace() {
    let Team {
        will,
        alex,
        alexs_agent,
        ..
    } = &Team::assemble().await;
    let task = &will
        .does("create a task", create_task("Worth keeping"))
        .await
        .op_id
        .clone();
    let work = submit(task, None, "# Kept\n", Some(will));
    let submission = &alexs_agent.does("submit", work).await.op_id.clone();
    let last = will.does("comment", comment(task, "Kept too")).await.seq();
    will.catches_up(last).await;
    let export = will
        .client
        .export()
        .await
        .expect("an administrator can export");
    assert_eq!(export.seq, last);

    let new = Room::vacant();
    let mut options = new.founding(&will.key);
    let Start::CreateWorkspace { op_id, restore, .. } = &mut options.start else {
        unreachable!()
    };
    (*op_id, *restore) = (will.member_id(), true);
    let restorer = Peer::connect("Will", &will.key, options)
        .await
        .expect("Will can restore");
    restorer
        .cannot(
            "work during a restore",
            create_task("Early"),
            ErrorCode::Conflict,
        )
        .await;
    restorer
        .client
        .restore(export)
        .await
        .expect("the backup is complete");

    // Everybody enters with the key they had, and finds the work.
    let alex_again = new
        .enter("Alex", &alex.key)
        .await
        .expect("Alex is still a member");
    let agent_again = new
        .enter("Alex's agent", &alexs_agent.key)
        .await
        .expect("so is the agent");
    assert_eq!(alex_again.actor(), alex.actor());
    let (old, restored) = (will.client.state(), alex_again.client.state());
    assert_eq!(old.tasks, restored.tasks);
    assert_eq!(old.submissions, restored.submissions);
    assert_eq!(old.reviews, restored.reviews);
    assert_eq!(read_submission(&alex_again, submission).await, "# Kept\n");
    let comments = alex_again
        .query("the task", Query::Task { task: task.clone() })
        .await;
    let QueryResult::Task(detail) = comments else {
        panic!("not a task: {comments:?}")
    };
    assert_eq!(detail.comments.len(), 1);
    let next = agent_again
        .does("create a task", create_task("Next"))
        .await
        .op_id
        .clone();
    assert_eq!(
        agent_again.client.state().tasks[&next].number,
        2,
        "numbers continue"
    );
}

/// From the start of a command to its arrival in the memory of everybody else.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn changes_reach_everybody_quickly() {
    let limit = env::var("WAR_TEST_P95_MS").map_or(1_000, |ms| ms.parse().expect("milliseconds"));
    let team = &Team::assemble().await;
    let (mut acks, mut arrivals) = (vec![], vec![]);
    for round in 0..100 {
        let author = team.everyone()[round % 4];
        let start = Instant::now();
        let op = author
            .does("create a task", create_task(&format!("Ping {round}")))
            .await
            .op_id
            .clone();
        acks.push(start.elapsed());
        for peer in team
            .everyone()
            .into_iter()
            .filter(|p| p.name != author.name)
        {
            let at = eventually(|| peer.received_at(&op)).await;
            let at = at.unwrap_or_else(|| panic!("{} never received ping {round}", peer.name));
            arrivals.push(at - start);
        }
    }
    let p95 =
        report("acknowledged to the author", acks).max(report("applied by the others", arrivals));
    assert!(
        p95 <= Duration::from_millis(limit),
        "p95 is {p95:?}, above {limit} ms (WAR_TEST_P95_MS)"
    );
}

// ---------------------------------------------------------------- steps

async fn alex_on_his_own_network(room: &Room, will: &Peer) -> (Network, Peer) {
    let network = Network::to(&room.endpoint).await;
    let key = human();
    let invitation = room.invite(will, &key, HOUR).await;
    let mut options = room.joining(&key, "Alex", &invitation);
    options.endpoint = network.endpoint.clone();
    let alex = Peer::connect("Alex", &key, options)
        .await
        .expect("Alex can join");
    (network, alex)
}

async fn read_submission(peer: &Peer, id: &str) -> String {
    let query = Query::Submission {
        submission_id: id.into(),
    };
    match peer.query("a submission", query).await {
        QueryResult::Submission {
            submission,
            markdown,
        } => {
            assert_eq!(submission.id, id);
            assert_eq!(submission.body_bytes as usize, markdown.len());
            markdown
        }
        other => panic!("a submission query was answered with {other:?}"),
    }
}

async fn server_time_passes(peer: &Peer, at: i64) {
    const MARGIN: i64 = 250; // The client only estimates the server clock.
    let left = at + MARGIN - peer.client.server_now();
    sleep(Duration::from_millis(left.max(0) as u64)).await;
}

/// Prints the distribution and returns the 95th percentile.
fn report(what: &str, mut times: Vec<Duration>) -> Duration {
    times.sort();
    let at = |percent: usize| times[(times.len() - 1) * percent / 100];
    let (p50, p95, max) = (at(50), at(95), at(100));
    println!(
        "{what}: n={} p50={p50:.1?} p95={p95:.1?} max={max:.1?}",
        times.len()
    );
    p95
}

/// `Client` must stay usable from any thread, as the desktop app does.
#[allow(dead_code)]
fn client_is_shareable() {
    fn check<T: Clone + Send + std::marker::Sync>() {}
    check::<Client>();
}
