//! A folder stands for this Mac, and a script for the installed `war`. The real one and its signatures are tested in
//! `war-cli`. No test reads the real Downloads folder, or starts anything else.

use std::os::unix::fs::PermissionsExt as _;

use gpui::{Empty, TestAppContext, VisualTestContext};
use tokio::runtime::{Builder, Runtime};
use war_client::new_id;

use super::*;

/// Accepts what says `good`, replaces only its own version, and writes down every call.
const WAR: &str = r#"#!/bin/sh
here=$(dirname "$0")
if [ "$1" = --version ]; then
  echo "war $(cat "$here/version")"
  exit
fi
bundle=$(basename "$WAR_UPDATE_BUNDLE")
version=$(echo "$bundle" | sed 's/^war-room-//; s/-.*//')
echo "$* $bundle" >> "$here/log"
if [ "$(cat "$WAR_UPDATE_BUNDLE")" != good ]; then
  why="$WAR_UPDATE_BUNDLE is not signed by a War Room release key; nothing was changed (exit status: 255)"
  echo '{"ok":false,"error":{"message":"'"$why"'"}}' >&2
  exit 1
fi
if [ "$3" = --check ]; then
  echo '{"ok":true,"data":{"latest":"'"$version"'","update_available":true,"updated":false}}'
else
  echo "$version" > "$here/version"
  echo '{"ok":true,"data":{"latest":"'"$version"'","update_available":false,"updated":true}}'
fi
"#;

struct Mac(PathBuf);

impl Mac {
    fn new() -> Self {
        let mac = Self(env::temp_dir().join(format!("war-updates-test-{}", new_id())));
        fs::create_dir_all(mac.downloads()).unwrap();
        fs::write(mac.war(), WAR).unwrap();
        fs::set_permissions(mac.war(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(mac.0.join("version"), CURRENT).unwrap();
        mac
    }
    fn war(&self) -> PathBuf {
        self.0.join("war")
    }
    fn downloads(&self) -> PathBuf {
        self.0.join("Downloads")
    }
    fn bundle(&self, version: &str, content: &str) -> PathBuf {
        let name = format!("war-room-{version}-{}.warroom", release::target());
        let path = self.downloads().join(name);
        fs::write(&path, content).unwrap();
        path
    }
    fn look(&self, floor: Version) -> Local {
        look(&self.war(), Some(&self.downloads()), floor)
    }
    /// Every call of `war update`, without the platform in the name of the bundle.
    fn log(&self) -> Vec<String> {
        let log = fs::read_to_string(self.0.join("log")).unwrap_or_default();
        let suffix = format!("-{}.warroom", release::target());
        log.lines().map(|line| line.replace(&suffix, "")).collect()
    }
    fn places(&self) -> Places {
        Places {
            war: Some(self.war()),
            named: None,
            downloads: Some(self.downloads()),
        }
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn the_app_and_war_have_the_same_version() {
    let version = |manifest: &str| {
        let line = manifest.lines().find(|line| line.starts_with("version"));
        line.unwrap().to_owned()
    };
    assert_eq!(
        version(include_str!("../../Cargo.toml")),
        version(include_str!("../../../cli/Cargo.toml")),
    );
    assert!(release::parse_version(CURRENT).is_some());
}

#[test]
fn the_newest_bundle_that_war_accepts_is_found() {
    let mac = Mac::new();
    mac.bundle("0.0.1", "good");
    mac.bundle("99.0.0", "good");
    mac.bundle("99.10.0", "good");
    mac.bundle("99.11.0", "forged");
    mac.bundle("99.12", "good");
    fs::write(
        mac.downloads().join("war-room-99.13.0-other.warroom"),
        "good",
    )
    .unwrap();
    fs::write(mac.downloads().join("notes.txt"), "good").unwrap();

    let local = mac.look(current());
    assert!(local.read && local.installed.is_none());
    assert_eq!(local.found.unwrap().version, [99, 10, 0]);
    assert_eq!(
        local.problem.as_deref(),
        Some("War Room 99.11.0 is not signed by a War Room release key.")
    );
    assert_eq!(
        mac.log(),
        [
            "--json update --check war-room-99.11.0",
            "--json update --check war-room-99.10.0"
        ]
    );
    // What is known already is not checked again.
    let later = mac.look([99, 11, 0]);
    assert!(later.found.is_none() && later.problem.is_none());
    assert_eq!(mac.log().len(), 2);
}

#[test]
fn a_folder_that_cannot_be_read_is_not_empty() {
    let mac = Mac::new();
    fs::remove_dir(mac.downloads()).unwrap();
    let local = mac.look(current());
    assert!(!local.read && local.found.is_none());
    assert_eq!(local.problem.as_deref(), Some("Could not read Downloads."));
}

#[test]
fn the_checked_file_is_the_one_that_is_installed() {
    let mac = Mac::new();
    let path = mac.bundle("99.0.0", "good");
    let candidate = mac.look(current()).found.unwrap();
    // Somebody replaces the file between the two steps.
    fs::write(&path, "forged").unwrap();
    assert!(install(&mac.war(), &candidate).is_err());
    assert_eq!(installed(&mac.war()), None);

    fs::write(&path, "good").unwrap();
    mac.bundle("99.1.0", "good");
    assert_eq!(install(&mac.war(), &candidate), Ok([99, 0, 0]));
    assert_eq!(mac.log().last().unwrap(), "--json update war-room-99.0.0");
    // The next look says what is in place, and does not start over.
    let local = mac.look(current());
    assert_eq!(local.installed, Some([99, 0, 0]));
    assert!(local.found.is_none());
}

#[test]
fn errors_become_one_plain_sentence() {
    assert_eq!(short("no route; nothing was changed; x"), "No route.");
    assert_eq!(short("a\u{1b}[2J\nb\u{202e}c"), "A [2J b c.");
    let long = short(&"é".repeat(500));
    assert_eq!(long.chars().count(), MAX_CHARS + 1);
}

// ---------------------------------------------------------------- the app

fn session(cx: &mut TestAppContext) -> (Runtime, Entity<Session>) {
    let network = Builder::new_multi_thread().worker_threads(1).build();
    let network = network.unwrap();
    let session = cx.new(|_| Session::new(network.handle().clone(), None));
    (network, session)
}

fn updates(places: Places, session: &Entity<Session>, cx: &mut TestAppContext) -> Entity<Updates> {
    let updates = cx.new(|cx| Updates::new(session.clone(), places, cx));
    cx.update(|cx| cx.set_global(Shared(updates.clone())));
    updates
}

/// What the bar and the settings say.
fn says(updates: &Entity<Updates>, cx: &mut TestAppContext) -> String {
    cx.run_until_parked();
    let line = updates.read_with(cx, |updates, _| updates.line());
    line.map(|line| line.text.to_string()).unwrap_or_default()
}

fn check(updates: &Entity<Updates>, asked: bool, cx: &mut TestAppContext) -> String {
    updates.update(cx, |updates, cx| updates.check(asked, cx));
    says(updates, cx)
}

#[gpui::test]
fn only_a_question_opens_downloads(cx: &mut TestAppContext) {
    let mac = Mac::new();
    mac.bundle("99.0.0", "good");
    let (_network, session) = session(cx);
    let updates = updates(mac.places(), &session, cx);

    assert!(check(&updates, false, cx).starts_with("Offline."));
    assert!(mac.log().is_empty());
    assert!(!updates.read_with(cx, |updates, _| updates.shown));

    // Being offline does not hide what is on this Mac.
    assert_eq!(check(&updates, true, cx), "War Room 99.0.0 is available");
    assert!(updates.read_with(cx, |updates, _| updates.shown));
    assert!(session.read_with(cx, |session, _| session.prefs.downloads));

    // From now on macOS does not ask. A return to the window is enough, but not at every moment.
    mac.bundle("99.1.0", "good");
    cx.update(came_back);
    assert_eq!(says(&updates, cx), "War Room 99.0.0 is available");
    cx.executor().advance_clock(PAUSE);
    cx.update(came_back);
    assert_eq!(says(&updates, cx), "War Room 99.1.0 is available");
}

#[gpui::test]
fn an_open_window_discovers_a_new_release_without_a_reconnect(cx: &mut TestAppContext) {
    let mac = Mac::new();
    let (_network, session) = session(cx);
    let updates = updates(mac.places(), &session, cx);
    check(&updates, true, cx);
    mac.bundle("99.0.0", "good");
    cx.executor().advance_clock(INTERVAL - PAUSE);
    assert!(mac.log().is_empty());
    cx.executor().advance_clock(PAUSE);
    assert_eq!(says(&updates, cx), "War Room 99.0.0 is available");
    assert!(updates.read_with(cx, |updates, _| updates.shown));
    assert_eq!(mac.log().len(), 1);
    cx.executor().advance_clock(INTERVAL);
    assert_eq!(says(&updates, cx), "War Room 99.0.0 is available");
    assert_eq!(mac.log().len(), 1);
}

#[gpui::test]
fn a_build_that_was_not_installed_never_looks_by_itself(cx: &mut TestAppContext) {
    let mac = Mac::new();
    let (_network, session) = session(cx);
    let places = Places {
        war: None,
        ..mac.places()
    };
    let updates = updates(places, &session, cx);
    session.update(cx, |session, cx| session.onboard(cx));
    cx.executor().advance_clock(PAUSE);
    cx.update(came_back);
    assert_eq!(says(&updates, cx), "");
    assert!(check(&updates, true, cx).starts_with("This build was not installed"));
}

#[gpui::test]
fn an_installed_update_waits_for_the_relaunch(cx: &mut TestAppContext) {
    let mac = Mac::new();
    mac.bundle("99.0.0", "good");
    let (_network, session) = session(cx);
    let updates = updates(mac.places(), &session, cx);
    check(&updates, true, cx);
    // Pressed twice.
    updates.update(cx, |updates, cx| {
        updates.install(cx);
        updates.install(cx);
    });
    assert_eq!(says(&updates, cx), "War Room 99.0.0 is installed");
    let installs = |mac: &Mac| {
        let log = mac.log();
        log.iter().filter(|call| !call.contains("--check")).count()
    };
    assert_eq!(installs(&mac), 1);

    // This app is the old one until then. Nothing makes it forget that.
    mac.bundle("99.1.0", "good");
    assert_eq!(check(&updates, true, cx), "War Room 99.0.0 is installed");
    session.update(cx, |session, cx| session.onboard(cx));
    assert_eq!(says(&updates, cx), "War Room 99.0.0 is installed");

    // A draft that would be lost, in whatever workspace it is, is worth a question.
    session.update(cx, |session, _| {
        session.set_draft("a".into(), "text".into())
    });
    let mut restart = cx.expect_restart();
    let (_, cx) = cx.add_window_view(|_, _| Empty);
    let relaunch = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| updates.update(cx, |this, cx| this.relaunch(window, cx)));
        cx.run_until_parked();
    };
    relaunch(cx);
    relaunch(cx);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(matches!(restart.try_recv(), Ok(None)));
    relaunch(cx);
    cx.simulate_prompt_answer("Discard and Relaunch");
    cx.run_until_parked();
    assert!(matches!(restart.try_recv(), Ok(Some(_))));
}

#[gpui::test]
fn an_update_from_a_terminal_only_needs_the_relaunch(cx: &mut TestAppContext) {
    let mac = Mac::new();
    fs::write(mac.0.join("version"), "99.0.0").unwrap();
    let (_network, session) = session(cx);
    let updates = updates(mac.places(), &session, cx);
    assert_eq!(check(&updates, false, cx), "War Room 99.0.0 is installed");
}

#[gpui::test]
fn a_failed_installation_can_be_tried_again(cx: &mut TestAppContext) {
    let mac = Mac::new();
    let path = mac.bundle("99.0.0", "good");
    let (_network, session) = session(cx);
    let updates = updates(mac.places(), &session, cx);
    let install = |cx: &mut TestAppContext| {
        updates.update(cx, |updates, cx| updates.install(cx));
        says(&updates, cx)
    };
    check(&updates, true, cx);
    fs::write(&path, "forged").unwrap();
    let refused = "War Room 99.0.0 is not signed by a War Room release key.";
    assert_eq!(install(cx), refused);
    fs::write(&path, "good").unwrap();
    assert_eq!(install(cx), "War Room 99.0.0 is installed");
}

/// With a workspace in memory, whose server has no releases.
#[cfg(feature = "demo")]
mod connected {
    use std::sync::Arc;

    use gpui::{Modifiers, point};
    use war_core::{ActorKind, Command as Change, Priority};
    use war_identity::PrivateIdentity;
    use war_motion::MotionPreference;

    use super::*;
    use crate::{
        app::Root,
        demo::{self, Scene, Server},
        input, keys,
        layout_probe::bounds,
    };

    fn join(session: &Entity<Session>, cx: &mut TestAppContext) -> Server {
        let key = Arc::new(PrivateIdentity::ephemeral(ActorKind::Human).unwrap());
        let server = Server::found(&new_id(), key.public(), "Lab", "Will", "Mac").unwrap();
        let shown = server.clone();
        session.update(cx, |session, cx| session.start_demo(key, shown, cx));
        server
    }

    #[gpui::test]
    fn every_new_connection_looks_again(cx: &mut TestAppContext) {
        let mac = Mac::new();
        let (_network, session) = session(cx);
        let places = Places {
            named: Some(mac.downloads()),
            ..mac.places()
        };
        let updates = updates(places, &session, cx);
        // Nothing disturbs the splash.
        assert_eq!(says(&updates, cx), "");

        mac.bundle("99.0.0", "good");
        let server = join(&session, cx);
        assert_eq!(says(&updates, cx), "War Room 99.0.0 is available");
        mac.bundle("99.1.0", "good");
        server.go_offline();
        assert_eq!(says(&updates, cx), "War Room 99.0.0 is available");
        server.reconnect();
        assert_eq!(says(&updates, cx), "War Room 99.1.0 is available");
        // A folder that was named says nothing about Downloads.
        check(&updates, true, cx);
        assert!(!session.read_with(cx, |session, _| session.prefs.downloads));
    }

    #[gpui::test]
    fn what_is_on_its_way_arrives_before_the_relaunch(cx: &mut TestAppContext) {
        let mac = Mac::new();
        fs::write(mac.0.join("version"), "99.0.0").unwrap();
        let (_network, session) = session(cx);
        let updates = updates(mac.places(), &session, cx);
        join(&session, cx);
        assert_eq!(says(&updates, cx), "War Room 99.0.0 is installed");

        let create = Change::CreateTask {
            title: "Sent at the last moment".into(),
            body: String::new(),
            project_id: None,
            priority: Priority::Normal,
            assignee: None,
        };
        let mut restart = cx.expect_restart();
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        cx.run_until_parked();
        let sent = session.update(cx, |session, cx| session.commit(new_id(), create, cx));
        // Another workspace is open before the answer is there.
        join(&session, cx);
        let relaunch = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| updates.update(cx, |this, cx| this.relaunch(window, cx)));
        };
        relaunch(cx);
        updates.read_with(cx, |updates, _| assert!(updates.hurry));
        assert!(matches!(restart.try_recv(), Ok(None)));
        cx.run_until_parked();
        assert!(sent.is_ready());
        relaunch(cx);
        assert!(matches!(restart.try_recv(), Ok(Some(_))));
        assert!(!cx.has_pending_prompt());
    }

    #[gpui::test]
    fn the_bar_covers_nothing_and_leaves_the_keys(cx: &mut TestAppContext) {
        let mac = Mac::new();
        mac.bundle("99.0.0", "good");
        let (_network, session) = session(cx);
        cx.update(|cx| {
            war_ui::init(cx);
            war_motion::set_preference(MotionPreference::Reduced, cx);
            input::init(cx);
            keys::init(cx);
            Session::share(session.clone(), cx);
            demo::open(Scene::Inbox, &session, cx);
        });
        let updates = updates(mac.places(), &session, cx);
        let shown = session.clone();
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(shown, window, cx));
        cx.run_until_parked();
        assert_eq!(bounds(cx, "update-bar"), None);
        let before = bounds(cx, "detail-pane").unwrap();

        check(&updates, true, cx);
        let bar = bounds(cx, "update-bar").unwrap();
        let pane = bounds(cx, "detail-pane").unwrap();
        assert_eq!(pane.top(), before.top());
        assert_eq!(pane.bottom(), bar.top());
        assert_eq!(bar.bottom() + px(8.), before.bottom());

        let focus = cx.update(|window, cx| window.focused(cx));
        assert!(focus.is_some());
        // The button at its end.
        let dismiss = point(bar.right() - px(22.), bar.center().y);
        cx.simulate_click(dismiss, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(bounds(cx, "update-bar"), None);
        assert_eq!(bounds(cx, "detail-pane"), Some(before));
        assert!(cx.update(|window, cx| window.focused(cx)) == focus);
        // It is still there for the settings.
        assert_eq!(says(&updates, cx), "War Room 99.0.0 is available");
    }
}
