//! Two workspaces in one app: what is written, sent or answered in one never shows up in the other. No socket, no
//! Keychain, and a configuration of its own. The same on real servers: `live_test`.

use std::{env, fs, path::PathBuf};

use gpui::{Keystroke, Modifiers, TestAppContext, VisualTestContext};
use tokio::runtime::{Builder, Runtime};

use super::*;
use crate::{app::Root, demo::Server, input, keys};

/// A workspace with nothing in it, and how this Mac knows it.
struct Place {
    profile: Profile,
    key: Arc<PrivateIdentity>,
    server: Server,
}

impl Place {
    fn new(name: &str) -> Self {
        // Nobody listens there.
        let nowhere = Endpoint::parse("wss://127.0.0.1:9").ok();
        let key = load_key(name).unwrap();
        Self {
            profile: Profile::new(name, name, name, nowhere),
            server: Server::found(name, key.public(), name, "Will", "Mac").unwrap(),
            key,
        }
    }

    /// Opens it as the end of `Session::enter` does, with a server in memory.
    fn open(&self, session: &Entity<Session>, cx: &mut VisualTestContext) {
        session.update(cx, |session, cx| {
            session.close();
            session.profile = Some(self.profile.clone());
            session.endpoint = self.profile.endpoint.clone();
            session.identity = Some(self.key.clone());
            session.phase = Phase::Starting;
            session.attach(Link::Demo(self.server.clone()), cx);
        });
    }

    fn tasks(&self) -> Vec<String> {
        let state = self.server.state();
        state.tasks.values().map(|t| t.title.clone()).collect()
    }
}

/// A configuration that only this test knows.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(env::temp_dir().join(format!("war-desktop-test-{}", new_id())))
    }
    fn store(&self) -> ConfigStore {
        ConfigStore::at(&self.0)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// The app with its window. The runtime has to outlive it.
fn app(
    store: Option<ConfigStore>,
    cx: &mut TestAppContext,
) -> (Runtime, Entity<Session>, &mut VisualTestContext) {
    let network = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    app_with_runtime(store, cx, network)
}

fn app_with_runtime(
    store: Option<ConfigStore>,
    cx: &mut TestAppContext,
    network: Runtime,
) -> (Runtime, Entity<Session>, &mut VisualTestContext) {
    let session = cx.update(|cx| {
        war_ui::init(cx);
        input::init(cx);
        keys::init(cx);
        let session = cx.new(|_| Session::new(network.handle().clone(), store));
        Session::share(session.clone(), cx);
        session
    });
    let shown = session.clone();
    let (_, cx) = cx.add_window_view(|window, cx| Root::new(shown, window, cx));
    (network, session, cx)
}

fn write_task(text: &str, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.simulate_keystrokes("n");
    cx.run_until_parked();
    cx.simulate_input(text);
}

fn send(cx: &mut VisualTestContext) {
    cx.simulate_modifiers_change(Modifiers::command());
    cx.simulate_keystrokes("cmd-enter");
    cx.simulate_modifiers_change(Modifiers::none());
}

/// Presses keys in one go, so that nothing on its way gets anywhere meanwhile.
fn press(keys: &[&'static str], cx: &mut VisualTestContext) {
    cx.simulate_modifiers_change(Modifiers::command());
    for key in keys {
        let key = Keystroke::parse(key).unwrap();
        cx.update(|window, cx| window.dispatch_keystroke(key, cx));
    }
}

fn create(title: &str) -> Command {
    Command::CreateTask {
        title: title.into(),
        body: String::new(),
        project_id: None,
        priority: war_core::Priority::Normal,
        assignee: None,
    }
}

#[gpui::test]
fn communication_file_dialogs_stay_with_their_workspace(cx: &mut TestAppContext) {
    // GPUI's deterministic scheduler requires Tokio to wake it on this thread.
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let (runtime, session, cx) = app_with_runtime(None, cx, runtime);
    let (first, second) = (Place::new("First"), Place::new("Second"));
    let task = new_id();
    // Two workspaces restored from the same backup can share every task ID.
    for place in [&first, &second] {
        place.server.command(task.clone(), create("Proof")).unwrap();
    }
    let folder = Folder::new();
    fs::create_dir(&folder.0).unwrap();
    let path = folder.0.join("proof.bin");
    let saved = folder.0.join("saved.bin");
    let proof = b"\0Proof\xff";
    fs::write(&path, proof).unwrap();
    let pick = |cx: &mut VisualTestContext| {
        first.open(&session, cx);
        cx.run_until_parked();
        session.update(cx, |s, cx| s.choose_files(task.clone(), cx));
        assert!(cx.did_prompt_for_paths());
    };
    let settle = |cx: &mut VisualTestContext| {
        for _ in 0..20 {
            cx.run_until_parked();
            if !session.read_with(cx, |s, _| s.is_busy()) {
                return;
            }
            runtime.block_on(tokio::task::yield_now());
        }
        panic!("file transfer stalled");
    };

    pick(cx);
    second.open(&session, cx);
    cx.simulate_path_prompt_response(|_| Some(vec![path.clone()]));
    settle(cx);
    assert!(first.server.state().comments.is_empty());
    assert!(second.server.state().comments.is_empty());

    pick(cx);
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.multiple && !options.directories);
        Some(vec![path])
    });
    settle(cx);
    let state = first.server.state();
    let comment = state.comments.values().next().unwrap();
    let metadata = comment.attachment.as_ref().unwrap();
    assert_eq!(metadata.name, "proof.bin");
    let save = |cx: &mut VisualTestContext| {
        session.update(cx, |s, cx| {
            s.save_file(comment.id.clone(), metadata.clone(), cx)
        });
        assert!(cx.did_prompt_for_new_path());
    };
    save(cx);
    second.open(&session, cx);
    cx.simulate_new_path_selection(|_| Some(saved.clone()));
    settle(cx);
    assert!(!saved.exists());

    first.open(&session, cx);
    cx.run_until_parked();
    save(cx);
    cx.simulate_new_path_selection(|_| Some(saved.clone()));
    settle(cx);
    assert_eq!(fs::read(saved).unwrap(), proof);
}

#[gpui::test]
fn a_draft_waits_in_its_own_workspace(cx: &mut TestAppContext) {
    let (_network, session, cx) = app(None, cx);
    let (first, second) = (Place::new("First"), Place::new("Second"));
    first.open(&session, cx);
    write_task("Of the first", cx);
    cx.simulate_keystrokes("escape");

    second.open(&session, cx);
    write_task("Of the second", cx);
    send(cx);
    assert_eq!(second.tasks(), ["Of the second"]);

    // Nothing is typed here. The text is still there.
    first.open(&session, cx);
    write_task("", cx);
    send(cx);
    assert_eq!(first.tasks(), ["Of the first"]);
    assert_eq!(second.tasks(), ["Of the second"]);
}

#[gpui::test]
fn a_draft_belongs_to_a_profile_a_server_and_a_key(cx: &mut TestAppContext) {
    let (_network, session, cx) = app(None, cx);
    let place = Place::new("First");
    place.open(&session, cx);
    session.update(cx, |session, _| {
        session.set_draft("task".into(), "Mine".into());
        session.profile = Some(Profile::new("First", "First", "First", None));
        assert_eq!(session.draft("task"), None, "another profile");
        session.profile = Some(place.profile.clone());
        session.profile.as_mut().unwrap().workspace_id = "Other".into();
        assert_eq!(
            session.draft("task"),
            None,
            "a profile pointing at another workspace"
        );
        session.profile = Some(place.profile.clone());
        session.endpoint = Endpoint::parse("wss://127.0.0.1:10").ok();
        assert_eq!(session.draft("task"), None, "another server");
        session.endpoint = place.profile.endpoint.clone();
        session.identity = Some(load_key("Second").unwrap());
        assert_eq!(session.draft("task"), None, "another key");
        session.identity = Some(place.key.clone());
        assert_eq!(session.draft("task").unwrap(), "Mine");
    });
}

/// The answer to a form would clear the draft of the same form in the workspace that is open by then.
#[gpui::test]
fn a_form_that_is_still_sending_leaves_other_drafts_alone(cx: &mut TestAppContext) {
    let (_network, session, cx) = app(None, cx);
    let (first, second) = (Place::new("First"), Place::new("Second"));
    second.open(&session, cx);
    write_task("Of the second", cx);
    cx.simulate_keystrokes("escape");
    first.open(&session, cx);
    write_task("Of the first", cx);

    press(&["cmd-enter"], cx);
    session.read_with(cx, |session, _| {
        assert!(session.is_busy(), "the create is still in flight");
        assert_eq!(session.sent.len(), 1);
    });
    second.open(&session, cx);
    cx.simulate_modifiers_change(Modifiers::none());

    write_task("", cx);
    send(cx);
    assert_eq!(second.tasks(), ["Of the second"]);

    // The first has it, so its form is empty again, and cannot send it twice.
    assert_eq!(first.tasks(), ["Of the first"]);
    first.open(&session, cx);
    write_task("", cx);
    send(cx);
    assert_eq!(first.tasks(), ["Of the first"]);
}

#[gpui::test]
fn a_form_that_is_closed_while_it_is_sent_is_not_sent_twice(cx: &mut TestAppContext) {
    let (_network, session, cx) = app(None, cx);
    let place = Place::new("First");
    place.open(&session, cx);
    write_task("Once", cx);
    press(&["cmd-enter", "escape"], cx);
    cx.simulate_modifiers_change(Modifiers::none());
    session.read_with(cx, |session, _| {
        assert!(session.sent.is_empty() && !session.is_busy())
    });
    write_task("", cx);
    send(cx);
    assert_eq!(place.tasks(), ["Once"]);
}

#[gpui::test]
fn a_lost_answer_is_asked_for_again_where_it_was_lost(cx: &mut TestAppContext) {
    let (_network, session, cx) = app(None, cx);
    let (first, second) = (Place::new("First"), Place::new("Second"));
    let unsure = |cx: &mut VisualTestContext| {
        session.read_with(cx, |session, _| {
            let sent: Vec<_> = session.sent.values().collect();
            assert!(matches!(sent[..], [sent] if sent.unsure && sent.answer.is_none()));
            sent[0].op_id.clone()
        })
    };
    first.open(&session, cx);
    write_task("Of the first", cx);
    first.server.go_offline();
    press(&["cmd-enter"], cx);
    let op_id = session.update(cx, |session, cx| {
        let (key, sent) = session.sent.iter().next().unwrap();
        let (key, op_id) = (key.clone(), sent.op_id.clone());
        let lost = Error::OutcomeUnknown {
            op_id: op_id.clone(),
        };
        session.answered(key, &op_id, Err(lost), cx);
        op_id
    });
    cx.simulate_modifiers_change(Modifiers::none());
    // A retry that does not get through leaves it open what became of the first attempt.
    send(cx);
    assert_eq!(unsure(cx), op_id);
    cx.simulate_input(", and more");

    second.open(&session, cx);
    write_task("Of the second", cx);
    send(cx);
    assert_eq!(second.tasks(), ["Of the second"]);
    assert!(!second.server.state().tasks.contains_key(&op_id));
    assert_eq!(unsure(cx), op_id);

    first.server.reconnect();
    first.open(&session, cx);
    write_task("", cx);
    send(cx);
    assert_eq!(first.tasks(), ["Of the first"], "as it was sent");
    assert!(first.server.state().tasks.contains_key(&op_id));
    // What was written after that is still in the form, and another task.
    session.read_with(cx, |session, _| assert!(session.sent.is_empty()));
    send(cx);
    let mut tasks = first.tasks();
    tasks.sort();
    assert_eq!(tasks, ["Of the first", "Of the first, and more"]);
    assert_eq!(second.tasks(), ["Of the second"]);
}

#[test]
fn only_an_answer_to_the_operation_settles_it() {
    let server = |code| Error::Server(DomainError::new(code, "no"));
    assert!(is_verdict(&server(ErrorCode::Conflict)));
    assert!(is_verdict(&server(ErrorCode::NotFound)));
    let others = [
        Error::Closed,
        Error::Unreachable("no".into()),
        server(ErrorCode::RateLimited),
        server(ErrorCode::Internal),
        server(ErrorCode::Revoked),
        server(ErrorCode::Unauthenticated),
    ];
    assert!(!others.iter().any(is_verdict));
}

#[gpui::test]
fn an_earlier_send_cannot_settle_a_new_form_in_the_same_profile(cx: &mut TestAppContext) {
    let (_network, session, cx) = app(None, cx);
    let place = Place::new("First");
    place.open(&session, cx);
    let answers = session.update(cx, |session, cx| {
        let key = (session.scope(), ["title", "body"].map(String::from));
        let answers = session.submit(&key.0, key.1.clone(), create("Current"), cx);
        session.answered(key, "previous-operation", Err(Error::Closed), cx);
        assert!(answers.borrow().is_none());
        answers
    });
    cx.run_until_parked();
    assert!(matches!(*answers.borrow(), Some(Ok(_))));
    assert_eq!(place.tasks(), ["Current"]);
}

#[gpui::test]
fn a_form_is_never_sent_to_another_workspace(cx: &mut TestAppContext) {
    let (_network, session, cx) = app(None, cx);
    let (first, second) = (Place::new("First"), Place::new("Second"));
    first.open(&session, cx);
    let scope = session.read_with(cx, |session, _| session.scope());
    second.open(&session, cx);
    let answers = session.update(cx, |session, cx| {
        let form = ["title", "body"].map(String::from);
        session.submit(&scope, form, create("Of the first"), cx)
    });
    cx.run_until_parked();
    assert_eq!(*answers.borrow(), Some(Err(Error::Closed)));
    assert!(first.tasks().is_empty() && second.tasks().is_empty());
}

#[gpui::test]
fn a_late_answer_is_not_told_in_another_workspace(cx: &mut TestAppContext) {
    let (_network, session, cx) = app(None, cx);
    let (first, second) = (Place::new("First"), Place::new("Second"));
    let act = |cx: &mut VisualTestContext| {
        let done = Some(Notice::info("Done"));
        session.update(cx, |session, cx| session.act(create("Late"), done, cx));
    };
    let notice = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        session.read_with(cx, |session, _| session.notice().cloned())
    };
    first.open(&session, cx);
    act(cx);
    second.open(&session, cx);
    assert!(notice(cx).is_none(), "a success of the first");
    assert_eq!((first.tasks().len(), second.tasks().len()), (1, 0));

    first.server.go_offline();
    first.open(&session, cx);
    // Whoever stays gets the failure, and a way to try again.
    session.update(cx, |session, _| session.phase = Phase::Ready);
    act(cx);
    assert!(notice(cx).is_some_and(|n| n.failed && n.action.is_some()));
    act(cx);
    second.open(&session, cx);
    assert!(notice(cx).is_none(), "a failure of the first");
    session.update(cx, |session, cx| session.run_notice_action(cx));
    cx.run_until_parked();
    assert_eq!(second.tasks().len(), 0);
}

/// The CLI writes the same file while the app runs.
#[gpui::test]
fn the_picker_finds_what_the_cli_has_added(cx: &mut TestAppContext) {
    let folder = Folder::new();
    cx.executor().allow_parking(); // At the end the network threads may wake this one.
    let (_network, session, cx) = app(Some(folder.store()), cx);
    let (first, second) = (Place::new("First"), Place::new("Second"));
    // The first is open, and not in the file, as after a write that failed.
    first.open(&session, cx);
    let add = |config: &mut Config| config.insert(second.profile.clone());
    folder.store().update(add).unwrap();
    let known = |cx: &mut VisualTestContext| -> Vec<String> {
        cx.run_until_parked();
        session.read_with(cx, |session, _| {
            assert!(session.demo().is_some() && session.is_online());
            assert_eq!(session.profile(), Some(&first.profile));
            session.profiles().iter().map(|p| p.name.clone()).collect()
        })
    };
    assert!(known(cx).is_empty(), "nobody has looked yet");
    cx.simulate_keystrokes("cmd-shift-o escape");
    assert_eq!(known(cx), ["Second", "First"]);

    // A damaged file is reported and kept, and so is what the app knows.
    let good = fs::read(folder.store().path()).unwrap();
    fs::write(folder.store().path(), "{oops").unwrap();
    cx.simulate_keystrokes("cmd-shift-o escape");
    assert_eq!(known(cx), ["Second", "First"]);
    session.read_with(cx, |session, _| assert!(session.notice().unwrap().failed));
    assert_eq!(fs::read(folder.store().path()).unwrap(), b"{oops");

    fs::write(folder.store().path(), good).unwrap();
    cx.simulate_keystrokes("cmd-shift-o");
    cx.simulate_input("Second");
    cx.simulate_keystrokes("enter");
    session.read_with(cx, |session, _| {
        assert_eq!(session.profile(), Some(&second.profile));
        assert!(session.demo().is_none(), "the first is closed");
    });
    let active = folder.store().load().unwrap().active;
    assert_eq!(active, Some(second.profile.id.clone()));
    // The keys go to it as soon as it is there.
    second.open(&session, cx);
    write_task("Of the second", cx);
    send(cx);
    assert_eq!(second.tasks(), ["Of the second"]);
}

#[gpui::test]
fn a_forgotten_workspace_takes_its_drafts_along(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (_network, session, cx) = app(Some(folder.store()), cx);
    let places = [Place::new("First"), Place::new("Second")];
    for place in &places {
        let add = |config: &mut Config| config.insert(place.profile.clone());
        folder.store().update(add).unwrap();
        place.open(&session, cx);
        write_task("Only in memory", cx);
        cx.simulate_keystrokes("escape");
    }
    let [first, second] = places;
    session.update(cx, |session, cx| {
        session.refresh_profiles(cx);
        assert_eq!((session.profiles().len(), session.drafts.len()), (2, 2));
        session.forget(&first.profile.id, cx);
        // The file still has it at this moment.
        session.refresh_profiles(cx);
        assert_eq!(session.profiles(), std::slice::from_ref(&second.profile));
        assert!(session.drafts.keys().eq([&session.scope()]));
    });
    cx.run_until_parked();
    session.update(cx, |session, cx| {
        assert_eq!(session.writing, 0);
        session.refresh_profiles(cx);
        assert_eq!(session.profiles(), std::slice::from_ref(&second.profile));
    });
    let file = fs::read_to_string(folder.store().path()).unwrap();
    assert!(file.contains("Second") && !file.contains("Only in memory"));
}

/// A session with a file, without a window. Its network threads do not exist, so it never connects.
fn filed(folder: &Folder, names: &[&str], cx: &mut TestAppContext) -> (Runtime, Entity<Session>) {
    let network = Builder::new_current_thread().build().unwrap();
    let add = |config: &mut Config| {
        let mut places = names.iter().map(|name| Place::new(name).profile);
        places.try_for_each(|profile| config.insert(profile))
    };
    folder.store().update(add).unwrap();
    let session = cx.new(|_| Session::new(network.handle().clone(), Some(folder.store())));
    session.update(cx, |session, _| session.load());
    (network, session)
}

/// Threads may take up the writes in any order. Every seed is another one.
#[gpui::test(iterations = 20)]
fn the_file_has_the_last_of_several_quick_switches(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (_network, session) = filed(&folder, &["First", "Second", "Third"], cx);
    let last = session.update(cx, |session, cx| {
        let profiles = session.profiles().to_vec();
        for profile in profiles.iter().chain(&profiles) {
            session.open(profile.clone(), cx);
        }
        profiles[2].id.clone()
    });
    // The CLI writes before the app gets to it.
    let added = Place::new("Added").profile;
    let add = |config: &mut Config| config.insert(added.clone());
    folder.store().update(add).unwrap();
    cx.run_until_parked();
    let config = folder.store().load().unwrap();
    assert_eq!(config.active, Some(last));
    assert_eq!(config.profiles.last(), Some(&added));
    session.read_with(cx, |session, _| assert_eq!(session.writing, 0));
}

#[gpui::test]
fn a_switch_right_before_the_end_is_written(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (_network, session) = filed(&folder, &["First", "Second"], cx);
    let second = session.update(cx, |session, cx| {
        let profiles = session.profiles().to_vec();
        for profile in &profiles {
            session.open(profile.clone(), cx);
        }
        session.edit_prefs(|prefs| prefs.menu_bar = false, cx);
        session.flush();
        profiles[1].id.clone()
    });
    let written = folder.store().load().unwrap();
    assert_eq!(written.active, Some(second));
    assert_eq!(written.preferences.extra[PREFS_KEY]["menu_bar"], false);
    cx.run_until_parked();
    assert_eq!(folder.store().load().unwrap(), written);
}

#[gpui::test]
fn a_workspace_that_the_cli_has_removed_is_not_selected(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let (_network, session) = filed(&folder, &["First", "Second"], cx);
    let [first, second] = session.read_with(cx, |session, _| {
        [0, 1].map(|index| session.profiles()[index].clone())
    });
    session.update(cx, |session, cx| session.open(first.clone(), cx));
    let remove = |config: &mut Config| Ok(config.remove(&second.id));
    folder.store().update(remove).unwrap().unwrap();
    session.update(cx, |session, cx| session.open(second.clone(), cx));
    cx.run_until_parked();
    let config = folder.store().load().unwrap();
    assert_eq!(config.profile(None).unwrap(), &first);
    assert_eq!(config.profiles.len(), 1);
}
