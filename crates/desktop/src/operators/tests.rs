//! The page over the real rules, with Metal and without a window. No test can reach launchd, the Keychain or a runner:
//! the machine is a folder that goes away. `WAR_UI_SHOTS=<absolute directory>` keeps the pictures.

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use gpui::{
    AnyWindowHandle, Bounds, Entity, HeadlessAppContext, KeyUpEvent, Keystroke, TestAppContext,
    VisualTestContext, size,
};
use serde_json::Value;
use tokio::runtime::{Builder, Runtime as Network};
use war_client::{
    ConfigStore, new_id,
    runtime::{Phase, Report, ServiceState, Store},
};
use war_core::{
    Op, Priority,
    ops::{Lease, Route},
};
use war_identity::PrivateIdentity;
use war_motion::MotionPreference;

use super::{
    local::{Ask, Key, Machine, TestMachine},
    *,
};
use crate::{demo, input, keys, layout_probe};

const SIZES: [(f32, f32); 3] = [(1180., 760.), (960., 640.), (760., 480.)];

/// Goes away with the test.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let dir = env::temp_dir().join(format!("war-operators-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// A Mac without launchd. Services are names in a list.
struct Bench {
    dir: Folder,
    keys: Vec<Key>,
    on: Mutex<BTreeSet<String>>,
    asked: Mutex<Vec<Ask>>,
    broken: Mutex<bool>,
}

impl Machine for Bench {
    fn store(&self) -> Store {
        Store::new(&ConfigStore::at(self.dir.0.join("config")))
    }
    fn keys(&self) -> Result<Vec<Key>, String> {
        Ok(self.keys.clone())
    }
    fn find(&self, program: &str) -> Option<PathBuf> {
        // Any program that is certainly there. Nothing ever starts it.
        (program == "codex").then(|| "/bin/sh".into())
    }
    fn state(&self, id: &str) -> Result<ServiceState, String> {
        let on = self.on.lock().unwrap().contains(id);
        Ok(ServiceState {
            installed: on,
            at_login: on,
            running: on,
            pid: on.then_some(4242),
        })
    }
    fn tell(&self, id: &str, ask: Ask) -> Result<(), String> {
        self.asked.lock().unwrap().push(ask);
        if *self.broken.lock().unwrap() {
            return Err("launchd said no".into());
        }
        let mut on = self.on.lock().unwrap();
        match ask {
            Ask::Enable | Ask::Restart => drop(on.insert(id.into())),
            Ask::Disable | Ask::Remove => drop(on.remove(id)),
        }
        Ok(())
    }
}

/// The room around the page.
struct Frame {
    page: Entity<Operators>,
    events: Vec<String>,
}

impl Render for Frame {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        war_ui::root()
            .size_full()
            .key_context("Room")
            .on_action(cx.listener(|_, _: &keys::NextControl, window, cx| window.focus_next(cx)))
            .child(self.page.clone())
    }
}

struct Desk {
    hands: VisualTestContext,
    session: Entity<Session>,
    page: Entity<Operators>,
    frame: Entity<Frame>,
    window: AnyWindowHandle,
    app: HeadlessAppContext,
    bench: Arc<Bench>,
    codex: Id,
    _network: Network,
}

impl Desk {
    /// Will's demo workspace, in which he has just added Codex and Claude.
    fn open((width, height): (f32, f32)) -> Self {
        let mut app = HeadlessAppContext::with_platform(
            Arc::new(gpui_platform_apple::AppleTextSystem::new()),
            Arc::new(war_ui::Assets),
            gpui_platform::current_headless_renderer,
        );
        let network = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let session = app.new(|_| Session::new(network.handle().clone(), None));
        let agents = ["codex", "claude"].map(|name| {
            let key = PrivateIdentity::ephemeral(ActorKind::Agent).unwrap();
            (name, key.public().clone())
        });
        let bench = Arc::new(Bench {
            dir: Folder::new(),
            keys: agents
                .iter()
                .map(|(name, public)| Key {
                    profile: (*name).into(),
                    id: public.id.clone(),
                })
                .collect(),
            on: Mutex::default(),
            asked: Mutex::default(),
            broken: Mutex::default(),
        });
        let machine: Arc<dyn Machine> = bench.clone();
        app.update(|cx| {
            war_ui::init(cx);
            war_motion::set_preference(MotionPreference::Reduced, cx);
            input::init(cx);
            keys::init(cx);
            cx.set_global(TestMachine(machine));
            demo::open(demo::Scene::Inbox, &session, cx);
        });
        app.run_until_parked();
        for (name, public) in &agents {
            let command = Command::AuthorizeAgent {
                identity: public.clone(),
                label: war_client::agent_label(name),
                capabilities: Capability::all(),
                expires_at: None,
            };
            app.update(|cx| session.update(cx, |s, cx| s.act(command, None, cx)));
        }
        app.run_until_parked();
        let shown = session.clone();
        let window = app.open_window(size(px(width), px(height)), |window, cx| {
            let page = cx.new(|cx| Operators::new(shown, window, cx));
            cx.new(|cx| {
                cx.subscribe(&page, |this: &mut Frame, _, event, _| {
                    this.events.push(match event {
                        OperatorEvent::OpenTask(id) => id.clone(),
                        OperatorEvent::Close => "close".into(),
                    })
                })
                .detach();
                let events = vec![];
                window.focus(&page.focus_handle(cx), cx);
                Frame { page, events }
            })
        });
        let window = window.unwrap();
        let frame = app.update(|cx| window.entity(cx).unwrap());
        let page = app.update(|cx| frame.read(cx).page.clone());
        let window: AnyWindowHandle = window.into();
        app.run_until_parked();
        let mut hands = TestAppContext::single();
        hands.app = app.app.clone();
        hands.background_executor = app.background_executor.clone();
        hands.foreground_executor = app.foreground_executor.clone();
        let mut hands = VisualTestContext::from_window(window, &hands);
        hands.simulate_accessibility_activation();
        Self {
            hands,
            session,
            page,
            frame,
            window,
            app,
            bench,
            codex: agents[0].1.id.clone(),
            _network: network,
        }
    }

    fn turn<T>(
        &mut self,
        f: impl FnOnce(&mut Operators, &mut Window, &mut Context<Operators>) -> T,
    ) -> T {
        let page = self.page.clone();
        let result = self
            .app
            .update_window(self.window, |_, window, cx| {
                page.update(cx, |page, cx| f(page, window, cx))
            })
            .unwrap();
        self.app.run_until_parked();
        result
    }

    fn nodes(&mut self) -> Vec<(String, String, Value)> {
        let tree = self
            .hands
            .update(|window, _| window.debug_a11y_tree_json())
            .unwrap();
        let tree: Value = serde_json::from_str(&tree).unwrap();
        let text =
            |node: &Value, key: &str| node["aria"][key].as_str().unwrap_or_default().to_owned();
        let nodes = tree["nodes"].as_object().unwrap().values();
        nodes
            .map(|n| (text(n, "role"), text(n, "label"), n["aria"].clone()))
            .collect()
    }

    fn focused(&mut self) -> String {
        let tree = self
            .hands
            .update(|window, _| window.debug_a11y_tree_json())
            .unwrap();
        let tree: Value = serde_json::from_str(&tree).unwrap();
        let id = tree["gpui_focus"].as_str().unwrap_or_default().to_owned();
        tree["nodes"][&id]["aria"]["label"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    fn has(&mut self, label: &str) -> bool {
        self.nodes().iter().any(|n| n.1 == label)
    }

    fn says(&mut self, part: &str) -> bool {
        self.nodes()
            .iter()
            .any(|n| n.1.contains(part) || n.2["value"].as_str().is_some_and(|v| v.contains(part)))
    }

    /// Only with the keyboard: Tab to it, then Return.
    fn press(&mut self, label: &str) {
        let mut met = vec![];
        for _ in 0..200 {
            self.hands.simulate_keystrokes("tab");
            met.push(self.focused());
            if met.last().unwrap() == label {
                self.hands.simulate_keystrokes("enter");
                self.hands.simulate_event(KeyUpEvent {
                    keystroke: Keystroke::parse("enter").unwrap(),
                });
                self.app.run_until_parked();
                return;
            }
        }
        met.sort();
        met.dedup();
        panic!("Tab does not lead to {label:?}, only to {met:?}");
    }

    fn state(&mut self) -> Arc<State> {
        self.app.update(|cx| self.page.read(cx).state(cx))
    }

    fn notice(&mut self) -> String {
        let text = |s: &Session| s.notice().map(|n| n.text.to_string()).unwrap_or_default();
        self.app.update(|cx| text(self.session.read(cx)))
    }

    /// What somebody else commits. The demo speaks only for Will, so this goes on in a copy.
    fn commit(&mut self, identity: &str, at: Millis, action: Action) -> Id {
        let mut state = (*self.state()).clone();
        let op = Op {
            op_id: new_id(),
            identity_id: identity.into(),
            seq: state.seq + 1,
            now: at,
        };
        let decision = war_core::decide(&state, &op, Command::Ops(Box::new(action))).unwrap();
        state.commit(&decision);
        self.turn(|page, _, cx| {
            page.staged = Some(Arc::new(state));
            page.learn(cx);
            cx.notify();
        });
        op.op_id
    }

    fn now(&mut self) -> Millis {
        self.app.update(|cx| self.session.read(cx).now())
    }

    /// A new task without anybody on it.
    fn task(&mut self) -> Id {
        let action = Action::CreateTask {
            title: "Measure the cold start on every supported machine, with a spread".into(),
            body: String::new(),
            project_id: None,
            priority: Priority::High,
            assignee: None,
            work_type: Some("benchmark".into()),
        };
        let command = Command::Ops(Box::new(action));
        self.app
            .update(|cx| self.session.update(cx, |s, cx| s.act(command, None, cx)));
        self.app.run_until_parked();
        let state = self.state();
        state
            .tasks
            .values()
            .max_by_key(|t| t.number)
            .unwrap()
            .id
            .clone()
    }

    fn allow(&mut self) {
        let codex = self.codex.clone();
        assert!(self.turn(|page, _, cx| page.configure(&codex, |s| s.enabled = true, cx)));
    }

    fn bounds(&mut self, name: &'static str) -> Bounds<Pixels> {
        layout_probe::bounds(&mut self.hands, name).unwrap_or_else(|| panic!("no {name}"))
    }

    fn keep(&mut self, name: &str) {
        if let Some(dir) = env::var_os("WAR_UI_SHOTS") {
            let picture = self.app.capture_screenshot(self.window).unwrap();
            picture
                .save(PathBuf::from(dir).join(format!("operators-{name}.png")))
                .unwrap();
        }
    }

    fn keep_all(&mut self, name: &str) {
        for (width, height) in SIZES {
            self.hands.simulate_resize(size(px(width), px(height)));
            self.hands.run_until_parked();
            self.keep(&format!("{name}-{width}"));
        }
    }
}

#[test]
fn an_agent_runs_only_after_its_owner_allows_it_twice() {
    let mut desk = Desk::open(SIZES[2]);
    let codex = desk.codex.clone();
    assert!(desk.has("Codex: Automatic runs off"));
    desk.press("Manage Codex (Will)");
    assert!(desk.says("None has registered"));
    desk.press("Allow…");
    assert!(
        desk.state().ops.operators.is_empty(),
        "asking changes nothing"
    );
    assert!(desk.says("without asking each time"));
    desk.hands.simulate_keystrokes("escape");
    assert!(!desk.says("without asking each time"));
    desk.press("Allow…");
    desk.keep("consent-760");
    desk.press("Allow");
    assert!(desk.state().ops.operators[&codex].settings.enabled);
    // It has no host. A connection would not change that.
    assert!(desk.has("Codex: No computer online"));

    desk.press("Reviews");
    desk.press("Raise runs at once");
    desk.press("Lower time for each run");
    let settings = desk.state().ops.operators[&codex].settings.clone();
    assert_eq!(
        settings.categories,
        [Category::Work, Category::Review].into()
    );
    assert_eq!(
        (settings.max_concurrent, settings.max_run_ms),
        (2, 45 * MINUTE)
    );

    desk.press("Pause");
    assert!(desk.state().ops.operators[&codex].paused.is_none());
    desk.press("Pause and stop runs");
    assert!(desk.has("Codex: Paused"));
    desk.press("Resume");
    assert!(desk.has("Codex: No computer online"));
    desk.keep_all("details");

    // Escape goes out one step at a time, and says so at the end.
    desk.turn(|page, window, cx| window.focus(&page.focus, cx));
    desk.hands.simulate_keystrokes("escape");
    assert!(desk.has("Manage Codex (Will)"));
    desk.hands.simulate_keystrokes("escape");
    let events = desk.app.update(|cx| desk.frame.read(cx).events.clone());
    assert_eq!(events, ["close"]);
}

#[test]
fn a_task_is_deployed_after_approval_and_every_state_of_its_run_is_honest() {
    let mut desk = Desk::open(SIZES[0]);
    let task = desk.task();
    let shown = task.clone();
    desk.turn(|page, _, cx| page.deploy(shown, cx));
    assert!(desk.says("has not allowed automatic runs"));
    assert!(!desk.has("Assign to Will/Codex"));
    desk.allow();
    desk.press("Assign to Will/Codex");
    assert!(
        desk.state().tasks[&task].assignee.is_none(),
        "not before the approval"
    );
    desk.keep_all("deploy");
    desk.press("Approve");
    let codex = desk.codex.clone();
    let state = desk.state();
    let assignee = state.tasks[&task].assignee.clone().unwrap();
    assert_eq!(assignee.identity_id.as_ref(), Some(&codex));
    let run = state
        .ops
        .runs
        .values()
        .find(|r| r.task_id == task)
        .unwrap()
        .id
        .clone();
    assert!(desk.says("The agent is offline."));

    let now = desk.now();
    desk.commit(
        &codex,
        now,
        Action::RegisterHost {
            model: None,
            on_demand: false,
            host_id: "studio-mac-1".into(),
            label: "Studio Mac".into(),
            platform: "macos".into(),
            adapter: "codex".into(),
            capacity: 1,
            categories: war_core::ops::Category::all(),
            repos: BTreeSet::new(),
        },
    );
    assert!(desk.says("Waiting to start"));
    let reservation = desk.commit(
        &codex,
        now,
        Action::Reserve {
            host_id: "studio-mac-1".into(),
            run_id: None,
        },
    );
    assert!(desk.says("Taken by Studio Mac, not started"));
    assert!(!desk.says("Running"));
    let lease = Lease {
        run_id: run.clone(),
        reservation_id: reservation.clone(),
    };
    desk.commit(
        &codex,
        now,
        Action::Start {
            run_id: run.clone(),
            reservation_id: reservation.clone(),
        },
    );
    assert!(desk.says("· Studio Mac"));
    assert!(desk.says("Already has this task."));
    assert!(desk.says("type benchmark"));
    desk.keep_all("running");

    // The words of a run whose lease has passed never claim that it runs.
    let state = desk.state();
    let (mark, words) = run_words(
        &state,
        &state.ops.runs[&run],
        None,
        now + ops::RESERVATION_MS,
    );
    assert_eq!(
        (mark, words.as_ref()),
        (Status::Failed, "No report from Studio Mac")
    );

    let me = desk
        .app
        .update(|cx| desk.session.read(cx).me().identity_id.clone());
    let reason = String::new();
    let run_id = run.clone();
    desk.commit(&me, now, Action::CancelRun { run_id, reason });
    assert!(desk.says("not confirmed"));
    assert!(!desk.says("Stopped "));
    desk.turn(|page, _, cx| page.turn(Mode::Board, cx));
    assert!(desk.has("Codex: Stopping, not confirmed"));
    desk.keep_all("stopping");
    desk.commit(
        &codex,
        now,
        Action::Finish {
            run_id: lease.run_id,
            reservation_id: lease.reservation_id,
            outcome: Outcome::Stopped,
            exit_code: None,
            note: String::new(),
        },
    );
    assert!(desk.says("Stopped "));
    assert!(desk.has("Codex: Ready"));
}

#[test]
fn the_emergency_pause_asks_twice_and_stays_in_sight() {
    let mut desk = Desk::open(SIZES[2]);
    desk.allow();
    desk.press("Pause all");
    assert!(desk.state().ops.control.paused.is_none());
    desk.press("Pause all agents and stop runs");
    assert!(desk.state().ops.control.paused.is_some());
    assert!(desk.has("Codex: All agents paused"));
    assert!(desk.bounds("emergency-row").top() > px(0.));
    desk.keep_all("emergency");
    desk.press("Resume all");
    desk.press("Let agents run again");
    assert!(desk.state().ops.control.paused.is_none());
}

#[test]
fn an_agent_is_set_up_paused_checked_and_stopped_on_this_mac() {
    let mut desk = Desk::open(SIZES[2]);
    let codex = desk.codex.clone();
    desk.turn(|page, _, cx| page.settings(cx));
    assert!(desk.says("No agent runs here on its own."));
    assert!(
        !desk.has("Set up Codex"),
        "the Keychain is not opened unasked"
    );
    desk.press("Set up an agent");
    assert!(desk.has("Set up Claude"));
    desk.press("Set up Codex");
    assert!(desk.says("/bin/sh"));
    let store = desk.bench.store();
    let folder = desk.bench.dir.0.clone();
    desk.turn(|page, _, cx| {
        page.turn_on(cx);
        page.local.setup.as_mut().unwrap().folder = Some(folder);
        cx.notify();
    });
    assert!(
        store.list().unwrap().is_empty(),
        "nothing starts without a folder"
    );
    desk.press("Read only");
    desk.press("Raise runs at once");
    assert!(!desk.has("Show in workspace"));
    let model = desk.turn(|page, _, _| page.local.setup.as_ref().unwrap().model.clone());
    let change_model = |desk: &mut Desk, name: &str| {
        desk.app.update(|cx| {
            model.update(cx, |input, cx| {
                input.set_text(name, cx);
                cx.emit(crate::input::InputEvent::Changed);
            })
        });
        desk.app.run_until_parked();
    };
    change_model(&mut desk, "model-a");
    desk.press("Show in workspace");
    change_model(&mut desk, "model-b");
    desk.keep_all("setup");

    // A refusal of launchd is said, and the workspace is not told that the agent may run.
    *desk.bench.broken.lock().unwrap() = true;
    desk.press("Turn on");
    assert_eq!(desk.notice(), "Launchd said no.");
    assert!(desk.state().ops.operators.is_empty());
    *desk.bench.broken.lock().unwrap() = false;
    desk.press("Turn on");
    let (id, saved) = store.list().unwrap().remove(0);
    let saved = saved.unwrap();
    assert_eq!(
        (saved.identity_id.as_str(), saved.max_concurrent),
        (codex.as_str(), 2)
    );
    assert_eq!(saved.access, war_client::runtime::Access::ReadOnly);
    assert_eq!(saved.model.as_deref(), Some("model-b"));
    assert!(!saved.share_model, "the owner only agreed to share model-a");
    let settings = desk.state().ops.operators[&codex].settings.clone();
    assert!(settings.enabled);
    assert_eq!(
        (settings.max_concurrent, settings.max_run_ms),
        (2, 30 * MINUTE)
    );
    assert!(desk.has("Codex on this Mac: Started, no report yet"));

    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as Millis;
    let mut report = Report {
        version: "0.2.0".into(),
        pid: 4242,
        phase: Phase::Listening,
        updated_at: at,
        active: vec![
            serde_json::from_value(serde_json::json!({
                "run_id": new_id(),
                "reservation_id": new_id(),
                "task_id": new_id(),
                "task_number": 1,
                "started_at": at,
            }))
            .unwrap(),
        ],
        recent: vec![],
        error: None,
    };
    store.save_report(&id, &report).unwrap();
    // The page looks again by itself.
    desk.app.advance_clock(PULSE);
    desk.app.run_until_parked();
    assert!(desk.has("Codex on this Mac: Running 1"));
    desk.press("Manage Codex on this Mac");
    desk.press("Pause new work");
    assert!(store.load(&id).unwrap().paused);
    assert!(desk.has("Codex on this Mac: Paused, 1 still running"));
    desk.press("Check");
    for name in ["Files", "Key", "Process", "Report"] {
        assert!(desk.turn(|p, _, _| {
            p.local
                .checks
                .as_ref()
                .unwrap()
                .1
                .iter()
                .any(|c| c.name == name)
        }));
    }
    assert!(desk.says("The key is in the Keychain."));
    desk.keep_all("this-mac");
    desk.press("Resume");
    assert!(!store.load(&id).unwrap().paused);

    // Another workspace and a damaged file must stop, too.
    let mut other = store.load(&id).unwrap();
    other.workspace_id = "another-workspace".into();
    let other = store.save(&other).unwrap();
    desk.bench.on.lock().unwrap().insert(other.clone());
    report.phase = Phase::Stopped;
    store.save_report(&id, &report).unwrap();
    desk.app.advance_clock(PULSE);
    desk.app.run_until_parked();
    assert!(desk.says("1 more in another workspace"));
    desk.press("Stop all here");
    assert_eq!(desk.bench.on.lock().unwrap().len(), 2);
    desk.press("Stop all agents on this Mac");
    assert!(desk.bench.on.lock().unwrap().is_empty());
    assert!(store.load(&id).unwrap().paused && store.load(&other).unwrap().paused);
    assert_eq!(desk.notice(), "Every agent on this Mac is stopped.");

    desk.press("Remove");
    desk.press("Remove from this Mac");
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn a_stop_that_did_not_work_is_never_called_done() {
    let mut desk = Desk::open(SIZES[2]);
    let store = desk.bench.store();
    let folder: &Path = &desk.bench.dir.0.clone();
    let settings = war_client::runtime::Settings::new(
        "demo-workspace-research",
        war_client::Endpoint::parse("wss://demo.invalid").unwrap(),
        "codex",
        &desk.codex,
        war_client::runtime::Adapter::Codex,
        "/bin/sh".into(),
        folder.into(),
    );
    let id = store.save(&settings).unwrap();
    // Somebody changed this one by hand.
    let damaged = folder
        .join("config/runtime")
        .join(format!("{}.json", "0".repeat(32)));
    fs::write(damaged, "{}").unwrap();
    desk.bench.on.lock().unwrap().insert(id);
    desk.app.advance_clock(PULSE);
    desk.app.run_until_parked();
    assert!(desk.says("Damaged settings"));
    *desk.bench.broken.lock().unwrap() = true;
    desk.press("Stop all here");
    desk.press("Stop all agents on this Mac");
    assert!(desk.notice().contains("still running"), "{}", desk.notice());
    let asked = desk.bench.asked.lock().unwrap().clone();
    assert_eq!(
        asked,
        [Ask::Disable, Ask::Disable],
        "one failure does not end the rest"
    );
}

#[test]
fn work_is_routed_by_category_and_project() {
    let mut desk = Desk::open(SIZES[2]);
    desk.turn(|page, _, cx| page.settings(cx));
    desk.press("Change");
    desk.press("In order");
    desk.press("Codex");
    desk.press("Claude");
    assert!(desk.has("1. Codex") && desk.has("2. Claude"));
    desk.keep_all("routing");
    desk.press("Save");
    let me = desk
        .app
        .update(|cx| desk.session.read(cx).me().member_id.clone());
    let policy = desk.state().ops.policies[&me].clone();
    assert_eq!(policy.rules.len(), 1);
    assert_eq!(policy.rules[0].category, Some(Category::Work));
    let Route::Fallback { operators } = &policy.rules[0].route else {
        panic!("{policy:?}")
    };
    assert_eq!(operators[0], desk.codex);
    assert!(desk.says("Codex, then Claude"));

    desk.press("Add rule");
    desk.press("Claude");
    let project = desk.state().projects.values().next().unwrap().clone();
    desk.press(&project.name);
    desk.press("Save");
    desk.press("Raise runs a day");
    let policy = desk.state().ops.policies[&me].clone();
    assert_eq!((policy.rules.len(), policy.budget.daily_runs), (2, 100));
    assert!(
        policy
            .rules
            .iter()
            .any(|r| r.project_id.as_ref() == Some(&project.id))
    );
    desk.press("Remove");
    desk.press("Remove rule");
    assert_eq!(desk.state().ops.policies[&me].rules.len(), 1);

    // A rule for one work type is not the rule for all work, and survives its change.
    desk.press("Add rule");
    desk.press("Claude");
    let input = desk.turn(|page, _, _| page.rule.as_ref().unwrap().type_input());
    desk.app
        .update(|cx| input.update(cx, |input, cx| input.set_text("Commercial", cx)));
    desk.app.run_until_parked();
    desk.keep_all("work-type");
    desk.press("Save");
    assert!(desk.has("type commercial, Work"));
    desk.keep_all("work-type-saved");
    desk.press("Change");
    desk.press("By hand");
    desk.press("Save");
    let rules = desk.state().ops.policies[&me].rules.clone();
    let typed = |r: &&ops::Rule| r.work_type.as_deref() == Some("commercial");
    assert_eq!((rules.len(), rules.iter().filter(typed).count()), (2, 1));
}

#[test]
fn a_pool_can_be_made_and_gets_a_task() {
    let mut desk = Desk::open(SIZES[1]);
    desk.allow();
    let task = desk.task();
    desk.press("New pool");
    // The name has the keys first.
    desk.turn(|page, window, cx| {
        let name = page.group.as_ref().unwrap();
        name.name
            .clone()
            .update(cx, |input, cx| input.set_text("Builders", cx));
        window.focus(&page.focus, cx);
    });
    desk.press("Codex");
    desk.press("Claude");
    desk.press("Save");
    assert!(desk.says("Builders"));
    let shown = task.clone();
    desk.turn(|page, _, cx| page.deploy(shown, cx));
    desk.press("Assign to Builders");
    desk.press("Approve");
    let assignee = desk.state().tasks[&task].assignee.clone().unwrap();
    // Claude is in the pool, and its owner never allowed it to run.
    assert_eq!(assignee.identity_id, Some(desk.codex.clone()));
}

#[test]
fn every_row_keeps_its_height_and_its_actions_in_every_window() {
    for width in SIZES {
        let mut desk = Desk::open(width);
        desk.allow();
        let task = desk.task();
        let to = Deployment::Operator(desk.codex.clone());
        let sent = desk.turn(|page, _, cx| {
            let task_id = task.clone();
            page.act(Action::Deploy { task_id, to }, None, cx)
        });
        assert!(sent);
        for name in ["operator-row", "run-row"] {
            let bounds = desk.bounds(name);
            assert_eq!(bounds.size.height, ACTIVITY_HEIGHT, "{name}: {bounds:?}");
            assert_eq!(bounds.left(), crate::look::QUEUE_INSET);
            assert_eq!(bounds.right(), px(width.0) - crate::look::QUEUE_INSET);
        }
        desk.keep(&format!("board-{}", width.0));
        desk.turn(|page, _, cx| page.settings(cx));
        let bounds = desk.bounds("budget-row");
        assert!((px(43.)..=px(45.)).contains(&bounds.size.height));
        assert!(bounds.right() <= px(width.0) && bounds.left() >= px(0.));
        desk.turn(|page, _, cx| page.deploy(task.clone(), cx));
        let bounds = desk.bounds("offer-row");
        assert!((px(43.)..=px(45.)).contains(&bounds.size.height));
    }
}

#[test]
fn words_and_steps() {
    assert_eq!(around(&CONCURRENT, 1), [None, Some(2)]);
    assert_eq!(around(&CONCURRENT, 5), [Some(4), Some(6)]);
    assert_eq!(around(&CONCURRENT, 99), [Some(16), None]);
    assert_eq!(
        [45, 60, 90, 125].map(|m| span(m * MINUTE)),
        ["45 min", "1 h", "1.5 h", "2 h 5 min"]
    );
}
