//! Two desktops and two agents on one real local Worker. See docs/live-desktop.md.
//!
//! `tests/multiplayer.rs` proves what the server and the client do. This proves that the work of others reaches the
//! window of somebody who only looks at it: [`Client::updates`], the pump of [`Session`], `Root`, `Room`, its rows.
//!
//! This thread is the UI thread of both apps. Sockets and agents live on Tokio threads, as in `main`.

use std::{cell::RefCell, collections::BTreeSet, env, net::SocketAddr, thread, time::Instant};

use gpui::{
    AnyWindowHandle, HeadlessAppContext, Modifiers, TestAppContext, VisualTestContext, px, size,
};
use tokio::runtime::Runtime;
use war_core::{ActivityKind, Capability, Invitation, Priority, Role, Submission, Verdict};
use war_motion::MotionPreference;
use war_ui::Status as Mark;

use super::*;
use crate::{
    app::Root,
    input, keys,
    lists::{self, Filter, Row, View},
    verbs::{Case, Verb},
};

/// Long enough for a busy machine. Nothing takes this long unless it is about to fail.
const PATIENCE: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(5);
/// The name of every desktop's key, which exists only in memory.
const KEY: &str = "only-in-memory";
const TITLE: &str = "Find the slow sign-in";
const RESEARCH: &str =
    "# Findings\n\nCold cache: 1.8 s. Warm: *90 ms*.\n\n| n | p95 |\n|---|---|\n| 200 | 1.9 s |\n";

fn open_pair(place: &Place) -> (Desktop, Desktop) {
    let (wills_key, alexs_key) = (key(ActorKind::Human), key(ActorKind::Human));

    // Will founds a workspace and Alex joins it, both with the code behind the onboarding form.
    let found = Entry::Create {
        id: place.workspace.clone(),
        name: "Live desktop".into(),
    };
    let mut will = Desktop::enter(place, "Will", &wills_key, found);
    let now = will
        .session
        .read_with(&will.app, |session, _| session.now());
    let invitation = Invitation {
        id: new_id(),
        workspace_id: place.workspace.clone(),
        workspace_name: "Live desktop".into(),
        endpoint: place.endpoint.as_str().into(),
        inviter: wills_key.public().clone(),
        recipient_id: alexs_key.public().id.clone(),
        role: Role::Member,
        issued_at: now,
        expires_at: now + 60 * 60_000,
        link_from: None,
    };
    let invitation = wills_key
        .sign_invitation(invitation)
        .expect("the invitation is well-formed");
    let invite = Command::CreateInvite {
        invitation: invitation.clone(),
    };
    will.commits("invite Alex", &invitation.invitation.id, invite);
    let join = Entry::Join {
        op_id: new_id(),
        invitation: Box::new(invitation),
        link_key: None,
    };
    let alex = Desktop::enter(place, "Alex", &alexs_key, join);
    (will, alex)
}

#[test]
#[ignore = "needs a local Worker: see docs/live-desktop.md"]
fn an_objective_is_shared_live_but_a_sealed_vote_is_not() {
    use war_core::{
        Target,
        strategy::{Action, Choice, DecisionDraft, ObjectiveDraft},
    };
    let place = Place::from_env();
    let (mut will, mut alex) = open_pair(&place);
    let member = |d: &Desktop| d.session.read_with(&d.app, |s, _| s.me().member_id.clone());
    let (w, a) = (member(&will), member(&alex));
    let plan = |action| Command::Strategy(Box::new(action));
    let goal = new_id();
    will.commits(
        "set the objective",
        &goal,
        plan(Action::CreateObjective(ObjectiveDraft {
            title: "Prove offline access".into(),
            outcome: "Notes survive a lost connection".into(),
            criteria: vec!["Recover the last edit in airplane mode".into()],
            responsible: vec![Target::member(w.clone()), Target::member(a.clone())],
            ..Default::default()
        })),
    );
    until(&mut alex.app, "Alex sees Will's objective", |app| {
        alex.session
            .read_with(app, |s, _| {
                s.state().strategy.objectives.contains_key(&goal)
            })
            .then_some(())
            .ok_or_else(|| "the objective is missing".into())
    });

    // Focus is transient. A key press in one window should move a real portrait
    // in the other window without making a durable workspace event.
    let before = alex.session.read_with(&alex.app, |s, _| s.state().seq);
    for d in [&mut alex, &mut will] {
        d.session
            .update(&mut d.app, |s, cx| s.set_window_active(true, cx));
        d.hands().simulate_keystrokes("5");
        d.app.run_until_parked();
    }
    will.hands().simulate_keystrokes("down");
    will.app.run_until_parked();
    assert_eq!(
        will.session
            .read_with(&will.app, |s, _| s.focused_objective.clone()),
        Some(goal.clone())
    );
    let watch = |d: &mut Desktop, on: bool| {
        until(&mut d.app, "objective presence follows the Map", |app| {
            let seen = d.session.read_with(app, |s, _| s.objective_viewers());
            let found = seen
                .iter()
                .any(|(id, who)| *id == goal && who.member_id == w);
            (found == on)
                .then_some(())
                .ok_or_else(|| format!("presence was {seen:?}"))
        });
    };
    watch(&mut alex, true);
    let with_viewer = alex.picture("alex-map-will");
    will.hands().simulate_keystrokes("1");
    will.app.run_until_parked();
    watch(&mut alex, false);
    assert_ne!(with_viewer, alex.picture("alex-map-empty"));
    assert_eq!(
        before,
        alex.session.read_with(&alex.app, |s, _| s.state().seq)
    );

    let choice = |text: &str| Choice {
        title: text.into(),
        detail: String::new(),
        pros: vec![],
        cons: vec![],
        evidence: vec![],
    };
    let id = new_id();
    let title = "How should a conflict be resolved?";
    will.commits(
        "ask both people",
        &id,
        plan(Action::ProposeDecision(DecisionDraft {
            title: title.into(),
            context: "Two devices changed the same note offline.".into(),
            options: vec![choice("Keep both versions"), choice("Pick the most recent")],
            parties: vec![w, a],
            objective_ids: vec![goal],
            sealed: true,
            ..Default::default()
        })),
    );
    let vote = |reason: &str| {
        plan(Action::Vote {
            decision_id: id.clone(),
            option: Some(1),
            reason: reason.into(),
        })
    };
    let reason = "The first edit may have additional context";
    will.commits("vote", &new_id(), vote(reason));
    until(&mut alex.app, "one sealed response", |app| {
        let board = alex
            .session
            .read_with(app, |s, _| s.state().strategy.clone());
        let d = board.decisions.get(&id).ok_or("no decision")?;
        assert!(d.is_hidden() && d.votes.is_empty());
        (d.responded.len() == 1)
            .then_some(())
            .ok_or_else(|| "no response".into())
    });
    alex.hands().simulate_keystrokes("cmd-shift-b");
    alex.app.run_until_parked();
    let labels = alex
        .hands()
        .update(|w, _| w.debug_a11y_tree_json())
        .unwrap();
    assert!(
        labels.matches(&format!("{title} — ")).count() == 1
            && labels.contains("Will voted privately")
            && !labels.contains(reason),
        "Catch up should show that a vote was cast without revealing the choice or reason"
    );
    assert!(labels.contains("Prove offline access — Will · Objective started"));
    alex.picture("alex-shared-briefing");
    alex.commits(
        "agree independently",
        &new_id(),
        vote("Preserve authorship"),
    );
    for d in [&mut will, &mut alex] {
        until(&mut d.app, "both votes revealed after agreement", |app| {
            let decision = d
                .session
                .read_with(app, |s, _| s.state().strategy.decisions[&id].clone());
            (decision.outcome == Some(1)
                && decision.votes.len() == 2
                && decision.votes.iter().any(|v| v.reason.note == reason))
            .then_some(())
            .ok_or_else(|| format!("received {} votes", decision.votes.len()))
        });
        assert!(
            !d.heard.borrow().contains(&None),
            "a snapshot replaced live delivery"
        );
    }
}

#[test]
#[ignore = "needs a local Worker: see docs/live-desktop.md"]
fn both_desktops_show_the_work_of_both_agents_as_it_happens() {
    let place = Place::from_env();
    let (mut will, mut alex) = open_pair(&place);
    let critic = Agent::of(&mut will, &place, "critic");
    let scout = Agent::of(&mut alex, &place, "scout");

    // From one desktop to the other.
    let blank = alex.picture("alex-before");
    let task = &new_id();
    let alexs_member = alex
        .session
        .read_with(&alex.app, |session, _| session.me().as_target());
    let create = Command::CreateTask {
        title: TITLE.into(),
        body: String::new(),
        project_id: None,
        priority: Priority::Normal,
        assignee: Some(alexs_member),
    };
    will.commits("create a task", task, create);
    will.sees("its own task", Mark::Idle, None, &[]);
    alex.sees(
        "the task",
        Mark::Idle,
        Some("Claim"),
        &["Will assigned this to you"],
    );
    assert!(
        alex.picture("alex-after") != blank,
        "Metal draws the same window as before the task"
    );

    // From here on, both people only watch.
    let claim = scout.does(
        "claim the task",
        Command::ClaimTask {
            task_id: task.clone(),
            lease_ms: None,
        },
    );
    let working = PresenceUpdate {
        objective_id: None,
        status: PresenceStatus::Working,
        task_id: Some(task.clone()),
    };
    place
        .runtime
        .block_on(scout.client.set_presence(working))
        .expect("the scout is connected");
    will.sees("the claim", Mark::Working, None, &[]);
    alex.sees(
        "the claim",
        Mark::Working,
        None,
        &["Will assigned this to you"],
    );
    will.meets_everyone(&scout.actor, task);
    alex.meets_everyone(&scout.actor, task);

    let submit = Command::SubmitWork {
        task_id: task.clone(),
        claim_id: Some(claim),
        title: String::new(),
        body: RESEARCH.into(),
        reviewers: vec![Some(
            will.session
                .read_with(&will.app, |session, _| session.me().as_target()),
        )],
    };
    let submission = &scout.does("submit its research and ask for a review", submit);
    let submitted = "Alex/scout submitted revision 1";
    will.sees(
        "the review request",
        Mark::Review,
        Some("Claim review"),
        &["Alex/scout asks you to review revision 1", submitted],
    );
    alex.sees(
        "that others have to review",
        Mark::Review,
        Some("Claim"),
        &[],
    );
    let research = will.reads(submission);
    assert_eq!(
        (research.0.version, &research.0.author, &*research.1),
        (1, &scout.actor, RESEARCH)
    );
    assert_eq!(alex.reads(submission), research);

    // The review is independent: not the author's, and Will is no longer asked once his critic has it.
    let review = &format!("{submission}-0");
    let take = Command::ClaimReview {
        review_id: review.clone(),
        lease_ms: None,
    };
    let own = place.runtime.block_on(scout.client.command(take.clone()));
    assert_eq!(
        own.expect_err("the author reviews its own work").code(),
        Some(ErrorCode::Forbidden)
    );
    let review_claim = critic.does("claim the review", take);
    will.sees("that the critic reviews", Mark::Review, None, &[submitted]);
    alex.sees("that the critic reviews", Mark::Review, Some("Claim"), &[]);

    let ask = Command::AskQuestion {
        task_id: task.clone(),
        submission_id: Some(submission.clone()),
        target: Some(scout.actor.as_target()),
        blocking: true,
        body: "Which sign-in?".into(),
    };
    let question_id = critic.does("ask the scout", ask);
    will.sees("the block", Mark::Blocked, None, &[submitted]);
    alex.sees(
        "the question",
        Mark::Blocked,
        Some("Claim"),
        &["Will/critic asks: Which sign-in?"],
    );

    let answered = "Alex/scout answered: The first of the day.";
    scout.does(
        "answer",
        Command::AnswerQuestion {
            question_id,
            body: "The first of the day.".into(),
        },
    );
    will.sees("the answer", Mark::Review, None, &[answered, submitted]);
    alex.sees("that its scout answered", Mark::Review, Some("Claim"), &[]);

    let approve = Command::SubmitReview {
        review_id: review.clone(),
        claim_id: Some(review_claim),
        verdict: Verdict::Approved,
        body: "The numbers hold.".into(),
    };
    critic.does("approve", approve);
    let approved = "Will/critic approved revision 1";
    will.sees("the verdict", Mark::Review, None, &[answered, submitted]);
    alex.sees("the verdict", Mark::Review, Some("Claim"), &[approved]);

    scout.does(
        "complete the task",
        Command::CompleteTask {
            task_id: task.clone(),
            note: None,
            force: false,
        },
    );
    will.sees("the end", Mark::Done, None, &[answered]);
    alex.sees("the end", Mark::Done, None, &[approved]);

    // Each clears their own inbox with the key for it, through the server.
    for desktop in [&mut will, &mut alex] {
        desktop.hands().simulate_keystrokes("x");
        desktop.sees("an empty inbox", Mark::Done, None, &[]);
    }

    // Both tell the same story, and nobody's research changed on the way.
    use ActivityKind::*;
    let story = [
        (TaskCreated, "Will"),
        (TaskClaimed, "Alex/scout"),
        (WorkSubmitted, "Alex/scout"),
        (ReviewClaimed, "Will/critic"),
        (QuestionAsked, "Will/critic"),
        (QuestionAnswered, "Alex/scout"),
        (ReviewSubmitted, "Will/critic"),
        (TaskCompleted, "Alex/scout"),
    ];
    for desktop in [&mut will, &mut alex] {
        assert_eq!(
            desktop.story(),
            story.map(|(kind, who)| (kind, who.into())),
            "{}",
            desktop.name
        );
        assert!(
            desktop.rows(View::Tasks, false).is_empty(),
            "{}: finished work is still in the way",
            desktop.name
        );
        let finished = [Row::Heading("Done".into()), Row::Task(task.clone())];
        assert_eq!(
            desktop.rows(View::Tasks, true),
            finished,
            "{}",
            desktop.name
        );
        assert_eq!(desktop.reads(submission), research, "{}", desktop.name);
        desktop.missed_nothing();
    }

    // A file travels over the same two authenticated desktop connections. Land
    // on its exact row even though the task is closed and hidden from the list.
    let path = env::temp_dir().join(format!("war-notes-{}.md", new_id()));
    std::fs::write(&path, RESEARCH).unwrap();
    will.session.update(&mut will.app, |session, cx| {
        session.upload(task.clone(), vec![path.clone()], cx);
    });
    let (file_id, link) = until(&mut will.app, "publishing the file", |app| {
        will.session.read_with(app, |s, _| {
            let state = s.state();
            let comment = state
                .comments
                .values()
                .find(|c| c.task_id == *task && c.attachment.is_some())
                .ok_or_else(|| s.notice().map(|n| n.text.to_string()).unwrap_or_default())?;
            let entry =
                war_client::Destination::Entry(state.tasks[task].number, comment.id.clone());
            Ok((comment.id.clone(), s.location(entry).unwrap()))
        })
    });
    std::fs::remove_file(&path).unwrap();
    until(&mut alex.app, "receiving the file metadata", |app| {
        alex.session.read_with(app, |s, _| {
            s.state()
                .comments
                .contains_key(&file_id)
                .then_some(())
                .ok_or_else(|| "waiting for the comment".into())
        })
    });
    let link = war_client::Location::parse(&link.to_string()).unwrap();
    alex.session
        .update(&mut alex.app, |s, cx| s.open_location(link, cx));
    let name = path.file_name().unwrap().to_str().unwrap();
    alex.sees_attachment(name);
    let download = alex
        .session
        .read_with(&alex.app, |s, cx| s.get_file(file_id, cx));
    let file = finish(&mut alex.app, "downloading the file", download).unwrap();
    assert_eq!(file.metadata().name, name);
    assert_eq!(file.data(), RESEARCH.as_bytes());
    alex.picture("alex-attachment");
}

/// `Session::open`, the picker and a file that the CLI shares: from one workspace to another and back, with keys only.
#[test]
#[ignore = "needs a local Worker: see docs/live-desktop.md"]
fn the_keyboard_switches_between_two_workspaces() {
    // It would replace the server of every profile, and this one is not to leave the loopback.
    assert!(env::var_os("WAR_ENDPOINT").is_none(), "unset WAR_ENDPOINT");
    let place = Place::from_env();
    let folder = env::temp_dir().join(format!("war-live-{}", new_id()));
    let store = ConfigStore::at(&folder);
    let key = load_key(KEY).expect("a key in memory");
    let (first, second) = (&place.workspace, &format!("test-{}", new_id()));
    let found = Entry::Create {
        id: first.clone(),
        name: "First".into(),
    };
    let mut will = Desktop::enter_with(Some(store.clone()), &place, "Will", &key, found);
    will.hands().simulate_keystrokes("n");
    will.hands().simulate_input("Of the first");
    will.hands().simulate_keystrokes("escape");

    // Meanwhile, what `war workspace create` does: a connection of its own, and then the same file.
    let mut options = ConnectOptions::new(place.endpoint.clone(), &**second, key.clone());
    options.start = Start::CreateWorkspace {
        op_id: second.clone(),
        workspace_name: "Second".into(),
        member_name: "Will".into(),
        device_label: "The CLI".into(),
        restore: false,
    };
    let cli = place.runtime.block_on(Client::connect(options));
    let cli = cli.expect("the CLI creates a workspace");
    let added = Profile::new("Second", second, KEY, Some(place.endpoint.clone()));
    store
        .update(|config| config.insert(added.clone()))
        .expect("the CLI writes the file");

    will.switches_to("Second", second);
    assert!(will.titles().is_empty(), "the work of the first");
    will.hands().simulate_keystrokes("n");
    will.hands().simulate_input("Of the second");
    will.sends();
    will.has_titles(&["Of the second"]);

    // The answer may come before or after the switch. It belongs to the second either way.
    let late = Command::CreateTask {
        title: "Late".into(),
        body: String::new(),
        project_id: None,
        priority: Priority::Normal,
        assignee: None,
    };
    will.session.update(&mut will.app, |session, cx| {
        session.act(late, Some(Notice::info("Late")), cx)
    });
    will.switches_to("First", first);
    will.session.read_with(&will.app, |session, _| {
        assert!(session.notice().is_none(), "told in the wrong workspace")
    });
    assert!(will.titles().is_empty(), "the work of the second");
    // Nothing is typed here. The text is still there.
    will.hands().simulate_keystrokes("n");
    will.sends();
    will.has_titles(&["Of the first"]);

    until(&mut will.app, "the file is written", |_| {
        let config = store.load().map_err(|e| e.to_string())?;
        let active = config.profile(None).map_err(|e| e.to_string())?;
        if active.workspace_id == *first && config.profiles.len() == 2 {
            Ok(())
        } else {
            Err(format!("{config:?}"))
        }
    });
    let file = std::fs::read_to_string(store.path()).expect("the file is there");
    assert!(!file.contains("Of the"), "a draft was saved");

    // The server of the second has what was sent there, and nothing of the first.
    until(&mut will.app, "the second has its own work", |_| {
        let titles = titles(&cli.state());
        if titles
            .iter()
            .map(String::as_str)
            .eq(["Late", "Of the second"])
        {
            Ok(())
        } else {
            Err(format!("{titles:?}"))
        }
    });
    // Comment bodies are absent from a snapshot. This entry must be fetched
    // after reconnect, and only after the switch has been approved.
    let target = cli
        .state()
        .tasks
        .values()
        .find(|t| t.number == 1)
        .unwrap()
        .id
        .clone();
    let file =
        war_client::files::File::new("Second.md".into(), b"Second workspace".to_vec()).unwrap();
    let id = new_id();
    place
        .runtime
        .block_on(cli.attach_with_id(&id, &target, &file))
        .unwrap();
    let link = war_client::Location::new(
        &place.endpoint,
        second,
        war_client::Destination::Entry(1, id),
    );
    will.session.update(&mut will.app, |session, cx| {
        session.open_location(link, cx);
        assert_eq!(session.profile().unwrap().workspace_id, *first);
        assert!(
            session
                .notice()
                .is_some_and(|n| n.text.contains("Second") && n.action.is_some())
        );
        session.run_notice_action(cx);
    });
    will.has_titles(&["Late", "Of the second"]);
    will.sees_attachment("Second.md");
    will.session
        .update(&mut will.app, |session, _| session.flush());
    assert_eq!(
        store.load().unwrap().profile(None).unwrap().workspace_id,
        *second
    );
    std::fs::remove_dir_all(&folder).ok();
}

/// Of all tasks, sorted.
fn titles(state: &State) -> BTreeSet<String> {
    state.tasks.values().map(|t| t.title.clone()).collect()
}

// ---------------------------------------------------------------- the server

/// A new workspace on the local Worker, and the threads that talk to it. Declared first, so it goes last.
struct Place {
    runtime: Runtime,
    endpoint: Endpoint,
    workspace: Id,
}

impl Place {
    /// Takes nothing but `ws://` and a literal loopback address, so not even a name has to be looked up.
    fn from_env() -> Self {
        let url = env::var("WAR_TEST_ENDPOINT").expect("set WAR_TEST_ENDPOINT to a local Worker");
        let address = url
            .strip_prefix("ws://")
            .and_then(|rest| rest.parse::<SocketAddr>().ok());
        let local = address.is_some_and(|address| address.ip().is_loopback());
        assert!(local, "WAR_TEST_ENDPOINT must be like ws://127.0.0.1:18787");
        Self {
            runtime: Runtime::new().expect("Tokio starts"),
            endpoint: Endpoint::parse(&url).expect("a loopback origin"),
            workspace: format!("test-{}", new_id()),
        }
    }
}

/// It exists only in memory.
fn key(kind: ActorKind) -> Arc<PrivateIdentity> {
    Arc::new(PrivateIdentity::ephemeral(kind).expect("the OS random generator works"))
}

/// An agent with its own key and connection, as `war` makes one. It has no part in any app.
struct Agent<'a> {
    label: &'static str,
    actor: Actor,
    client: Client,
    runtime: &'a Runtime,
}

impl<'a> Agent<'a> {
    fn of(owner: &mut Desktop, place: &'a Place, label: &'static str) -> Self {
        let key = key(ActorKind::Agent);
        // Use the same handoff as an installed desktop. Only the agent ever holds its key.
        let mut hands = owner.hands();
        hands.simulate_keystrokes("cmd-k");
        hands.simulate_input("Copy agent prompt");
        hands.simulate_keystrokes("enter");
        let mut clicked = false;
        for _ in 0..120 {
            hands.simulate_keystrokes("tab");
            let tree = hands.update(|w, _| w.debug_a11y_tree_json()).unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            if tree["gpui_focus"].as_str().is_some_and(|focused| {
                tree["nodes"][focused]["aria"]["label"] == "Copy one-time prompt"
            }) {
                hands.simulate_keystrokes("enter");
                hands.simulate_event(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse("enter").unwrap(),
                });
                clicked = true;
                break;
            }
        }
        assert!(clicked, "the owner can approve one agent");
        let prompt = owner
            .app
            .update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .unwrap();
        assert!(prompt.contains(&format!(
            "--workspace={} --endpoint='{}'",
            place.workspace, place.endpoint
        )));
        assert!(!prompt.contains(KEY));
        let pass = war_identity::decode_agent_pass(
            prompt
                .lines()
                .find(|s| s.starts_with("waragent1."))
                .expect("one-time setup code"),
        )
        .unwrap();
        let mut options =
            ConnectOptions::new(place.endpoint.clone(), &*place.workspace, key.clone());
        options.start = Start::EnrollAgent {
            pass: Box::new(pass),
            label: label.to_owned(),
        };
        let client = place
            .runtime
            .block_on(Client::connect(options))
            .unwrap_or_else(|e| panic!("{label} could not enroll: {e:?}"));
        until(&mut owner.app, "the desktop authorizes the agent", |app| {
            owner.session.read_with(app, |session, _| {
                let state = session.state();
                let added = state.identities.get(&key.public().id);
                if added.is_some_and(|a| {
                    a.kind == ActorKind::Agent
                        && a.label == label
                        && a.member_id == session.me().member_id
                        && a.capabilities == Capability::all()
                }) && !session.has_unsent()
                {
                    Ok(())
                } else {
                    Err(format!("waiting for {label}"))
                }
            })
        });
        owner.hands().simulate_keystrokes("escape");
        let actor = client
            .welcome()
            .expect("a connected client has a welcome")
            .identity
            .actor();
        Self {
            label,
            actor,
            client,
            runtime: &place.runtime,
        }
    }

    /// Commits something and returns its ID, which is also the ID of what it made.
    fn does(&self, what: &str, command: Command) -> Id {
        let ack = self.runtime.block_on(self.client.command(command));
        ack.unwrap_or_else(|e| panic!("{} could not {what}: {e:?}", self.label))
            .event
            .op_id
            .clone()
    }
}

// ---------------------------------------------------------------- the desktop

/// One person's whole app. Without a configuration file, nothing about it is saved.
struct Desktop {
    name: &'static str,
    session: Entity<Session>,
    window: AnyWindowHandle,
    /// The sequence of every live event from others. `None` is a new snapshot, which could hide a gap.
    heard: Rc<RefCell<Vec<Option<i64>>>>,
    since: i64,
    app: HeadlessAppContext,
}

impl Desktop {
    fn enter(place: &Place, name: &'static str, key: &Arc<PrivateIdentity>, entry: Entry) -> Self {
        Self::enter_with(None, place, name, key, entry)
    }

    fn enter_with(
        store: Option<ConfigStore>,
        place: &Place,
        name: &'static str,
        key: &Arc<PrivateIdentity>,
        entry: Entry,
    ) -> Self {
        // Create the text backend directly. Constructing the whole macOS platform needs the main thread.
        #[cfg(target_os = "macos")]
        let text = gpui_platform_apple::AppleTextSystem::new();
        #[cfg(not(target_os = "macos"))]
        let text = gpui::NoopTextSystem::new();
        let mut app = HeadlessAppContext::with_platform(
            Arc::new(text),
            Arc::new(war_ui::Assets),
            gpui_platform::current_headless_renderer,
        );
        app.allow_parking(); // The network threads may wake this one.
        let session = app.new(|_| Session::new(place.runtime.handle().clone(), store));
        let heard = Rc::<RefCell<Vec<_>>>::default();
        app.update(|cx| {
            war_ui::init(cx);
            war_motion::set_preference(MotionPreference::Reduced, cx);
            input::init(cx);
            keys::init(cx);
            crate::strategy::init(cx);
            Session::share(session.clone(), cx);
            let heard = heard.clone();
            cx.subscribe(&session, move |_, event, _| match event {
                SessionEvent::Live(event) => heard.borrow_mut().push(Some(event.seq())),
                SessionEvent::Reset => heard.borrow_mut().push(None),
                SessionEvent::Show(_) => {}
            })
            .detach();
        });
        let shown = session.clone();
        let window = app.open_window(size(px(1180.), px(760.)), |window, cx| {
            cx.new(|cx| Root::new(shown, window, cx))
        });
        let window = window.expect("a headless window opens").into();

        let entering = session.update(&mut app, |session, cx| {
            let key = (KEY.to_owned(), key.clone());
            session.enter(
                entry,
                place.endpoint.clone(),
                key,
                name.into(),
                format!("{name}'s laptop"),
                cx,
            )
        });
        finish(&mut app, &format!("{name} enters"), entering)
            .unwrap_or_else(|e| panic!("{name} could not enter: {e}"));
        let since = session.read_with(&app, |session, _| {
            assert!(
                matches!(session.link, Some(Link::Live(_))),
                "build this without the `demo` feature"
            );
            assert_eq!(
                (&session.phase, &session.status),
                (&Phase::Ready, &Status::Ready),
                "{name}"
            );
            session.state().seq
        });
        heard.borrow_mut().clear();
        let this = Self {
            name,
            session,
            window,
            heard,
            since,
            app,
        };
        this.hands().simulate_accessibility_activation();
        this
    }

    /// The same app and window again, for keys and a screen reader, which `HeadlessAppContext` does not offer.
    fn hands(&self) -> VisualTestContext {
        let mut cx = TestAppContext::single();
        cx.app = self.app.app.clone();
        cx.background_executor = self.app.background_executor.clone();
        cx.foreground_executor = self.app.foreground_executor.clone();
        VisualTestContext::from_window(self.window, &cx)
    }

    /// Takes a workspace from the picker, and waits until its server has answered.
    fn switches_to(&mut self, name: &str, workspace: &str) {
        self.hands().simulate_keystrokes("cmd-shift-o");
        self.hands().simulate_input(name);
        self.hands().simulate_keystrokes("enter");
        until(&mut self.app, &format!("{name} opens"), |app| {
            self.session.read_with(app, |session, _| {
                let open = session.link.as_ref().and_then(Link::welcome);
                let open = open.map(|w| w.workspace.id.clone());
                if session.phase == Phase::Ready
                    && session.is_online()
                    && open.as_deref() == Some(workspace)
                {
                    Ok(())
                } else {
                    Err(format!(
                        "{open:?}, {:?}, {:?}",
                        session.phase, session.status
                    ))
                }
            })
        });
    }

    /// Sends the open form with the keys for it.
    fn sends(&mut self) {
        let mut hands = self.hands();
        hands.simulate_modifiers_change(Modifiers::command());
        hands.simulate_keystrokes("cmd-enter");
        hands.simulate_modifiers_change(Modifiers::none());
    }

    fn titles(&self) -> BTreeSet<String> {
        self.session
            .read_with(&self.app, |session, _| titles(&session.state()))
    }

    fn has_titles(&mut self, expected: &[&str]) {
        until(&mut self.app, &format!("the tasks {expected:?}"), |app| {
            let titles = self
                .session
                .read_with(app, |session, _| titles(&session.state()));
            if titles.iter().eq(expected) {
                Ok(())
            } else {
                Err(format!("{titles:?}"))
            }
        });
    }

    /// Commits through the session, as every view does.
    fn commits(&mut self, what: &str, op_id: &str, command: Command) {
        let answer = self.session.update(&mut self.app, |session, cx| {
            session.commit(op_id.into(), command, cx)
        });
        let what = format!("{} could not {what}", self.name);
        finish(&mut self.app, &what, answer).unwrap_or_else(|e| panic!("{what}: {e:?}"));
    }

    /// Wait for the visible mark, the available claim (if any) and the exact inbox reasons.
    fn sees(&mut self, what: &str, mark: Mark, claim: Option<&str>, inbox: &[&str]) {
        let inbox = inbox
            .iter()
            .map(|reason| format!("{TITLE}. {reason}"))
            .collect();
        let expected = (Some((mark, claim)), inbox);
        until(
            &mut self.app,
            &format!("{} sees {what}: {expected:#?}", self.name),
            |app| {
                let task = self.session.read_with(app, |session, _| {
                    let state = session.state();
                    let task = state.tasks.values().next()?;
                    let case = Case {
                        session,
                        state: &state,
                        task,
                        about: None,
                    };
                    let claim = case
                        .offer(Verb::Claim)
                        .ok()
                        .map(|command| Verb::Claim.label_for(&command));
                    Some((lists::task_status(task, session.now()), claim))
                });
                let seen = (task, rows_on_screen(app, self.window));
                if seen == expected {
                    Ok(())
                } else {
                    Err(format!("{seen:#?}"))
                }
            },
        );
    }

    /// The other person and both agents are here, and the busy one comes first.
    fn meets_everyone(&mut self, busy: &Actor, task: &str) {
        until(
            &mut self.app,
            &format!("{} sees who is here", self.name),
            |app| {
                let people: Vec<_> = self.session.read_with(app, |session, _| {
                    session.people().into_iter().cloned().collect()
                });
                let first = people.first().is_some_and(|person| {
                    person.actor == *busy
                        && person.status == PresenceStatus::Working
                        && person.task_id.as_deref() == Some(task)
                });
                if first && people.len() == 3 {
                    Ok(())
                } else {
                    Err(format!("{people:#?}"))
                }
            },
        );
    }

    /// Asks the server for a revision, as the detail does.
    fn reads(&mut self, submission_id: &str) -> (Submission, String) {
        let query = Query::Submission {
            submission_id: submission_id.into(),
        };
        let answer = self
            .session
            .update(&mut self.app, |session, cx| session.query(query, cx));
        match finish(
            &mut self.app,
            &format!("{} reads a revision", self.name),
            answer,
        ) {
            Ok(QueryResult::Submission {
                submission,
                markdown,
            }) => (submission, markdown),
            other => panic!("{} asked for a revision and got {other:?}", self.name),
        }
    }

    fn rows(&self, view: View, closed: bool) -> Vec<Row> {
        self.session.read_with(&self.app, |session, _| {
            lists::rows(
                view,
                session,
                &session.state(),
                &Filter {
                    closed,
                    ..Filter::default()
                },
                &[],
                false,
                &lists::personal_requests(
                    session,
                    &session.state(),
                    &war_core::inbox(&session.state(), session.me(), session.now(), false),
                ),
            )
        })
    }

    /// What the activity list says about the task, oldest first.
    fn story(&self) -> Vec<(ActivityKind, String)> {
        let state = self
            .session
            .read_with(&self.app, |session, _| session.state());
        let events = self
            .rows(View::Activity, false)
            .into_iter()
            .rev()
            .filter_map(|row| match row {
                Row::Event(event) if event.task_id.is_some() => Some(event),
                _ => None,
            });
        events
            .map(|event| (event.kind, actor_name(&state, &event.actor).to_string()))
            .collect()
    }

    /// Receipts are replicated but silent. Every visible change by another
    /// participant must have been announced exactly once and in order.
    fn missed_nothing(&mut self) {
        until(
            &mut self.app,
            &format!(
                "{} replicated both receipts and heard the visible changes",
                self.name
            ),
            |app| {
                let expected = self.session.read_with(app, |session, _| {
                    let state = session.state();
                    let recent = || state.activity.iter().filter(|a| a.seq > self.since);
                    let readers: BTreeSet<_> = recent()
                        .filter(|a| a.kind == ActivityKind::InboxAcked)
                        .map(|a| &a.actor.identity_id)
                        .collect();
                    if readers.len() != 2 {
                        return Err(format!(
                            "{} of two readers acknowledged their inbox",
                            readers.len()
                        ));
                    }
                    Ok(recent()
                        .filter(|a| {
                            !a.kind.is_noise() && a.actor.identity_id != session.me.identity_id
                        })
                        .map(|a| Some(a.seq))
                        .collect::<Vec<_>>())
                })?;
                let mut heard = self.heard.borrow().clone();
                heard.retain(|seq| seq.is_none_or(|seq| seq > self.since));
                if heard == expected {
                    Ok(())
                } else {
                    Err(format!("heard {heard:?} of {expected:?}"))
                }
            },
        );
    }

    fn sees_attachment(&mut self, name: &str) {
        until(&mut self.app, "opening the linked attachment", |app| {
            let tree = app
                .update_window(self.window, |_, window, _| window.debug_a11y_tree_json())
                .unwrap()
                .unwrap();
            tree.contains(&format!("Attachment · {name}"))
                .then_some(())
                .ok_or_else(|| "the attachment is not visible".into())
        });
    }

    /// The window as Metal draws it now. `WAR_UI_SHOTS` names a directory to keep it in, as for `war-ui`.
    fn picture(&mut self, name: &str) -> Vec<u8> {
        self.app.run_until_parked();
        let image = self
            .app
            .capture_screenshot(self.window)
            .expect("Metal draws without a window");
        if let Some(directory) = env::var_os("WAR_UI_SHOTS") {
            image
                .save(std::path::Path::new(&directory).join(format!("{name}.png")))
                .expect("the picture is saved");
        }
        image.into_raw()
    }
}

/// The labels of all rows in the last frame, as a screen reader gets them. The inbox is the list on screen.
fn rows_on_screen(app: &mut HeadlessAppContext, window: AnyWindowHandle) -> BTreeSet<String> {
    let tree = app.update_window(window, |_, window, _| window.debug_a11y_tree_json());
    let tree = tree
        .expect("the window is open")
        .expect("the screen reader is on");
    let tree: serde_json::Value = serde_json::from_str(&tree).expect("GPUI writes JSON");
    let nodes = tree["nodes"]
        .as_object()
        .expect("the tree has nodes")
        .values();
    let rows = nodes
        .map(|node| &node["aria"])
        .filter(|aria| aria["role"] == "ListItem");
    rows.map(|aria| aria["label"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Runs one app until `look` finds something. `Err` is what it found instead, for the failure message.
fn until<T>(
    app: &mut HeadlessAppContext,
    what: &str,
    mut look: impl FnMut(&mut HeadlessAppContext) -> Result<T, String>,
) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        app.run_until_parked();
        let instead = match look(app) {
            Ok(found) => return found,
            Err(instead) => instead,
        };
        assert!(
            Instant::now() < deadline,
            "This never happened: {what}\nInstead: {instead}"
        );
        thread::sleep(TICK);
        app.advance_clock(TICK); // The app has a clock of its own.
    }
}

fn finish<T: 'static + Unpin>(app: &mut HeadlessAppContext, what: &str, mut task: Task<T>) -> T {
    until(app, what, |_| {
        ready(&mut task).ok_or_else(|| "no answer yet".into())
    })
}
