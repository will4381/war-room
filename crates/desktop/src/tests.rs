//! Every screen in three sizes, and the ways through the app without a mouse. The text is real, Metal draws it, and no
//! window opens. `WAR_UI_SHOTS=<absolute directory>` keeps the pictures. See docs/desktop.md.

use std::{
    env,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, SystemTime},
};

use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, ClipboardItem, Context, Entity, HeadlessAppContext,
    KeyUpEvent, Keystroke, Modifiers, Pixels, TestAppContext, VisualTestContext, px, size,
};
use image::RgbaImage;
use serde_json::Value;
use tokio::runtime::{Builder, Runtime};
use war_client::new_id;
use war_core::{ActorKind, Command, Invitation, Priority, Role};
use war_identity::{
    PrivateIdentity, decode_identity, decode_invitation, encode_identity, encode_invitation,
};
use war_motion::MotionPreference;

use crate::{
    app::Root,
    demo::{self, Scene},
    input, keys, layout_probe,
    session::{Prefs, Session},
};

/// As the app opens, a small window, and the smallest.
const SIZES: [(f32, f32); 3] = [(1180., 760.), (960., 640.), (760., 480.)];

/// The whole app, somebody at the keyboard, and a screen reader.
struct Desk {
    /// Keys, which `HeadlessAppContext` does not offer.
    hands: VisualTestContext,
    session: Entity<Session>,
    window: AnyWindowHandle,
    app: HeadlessAppContext,
    _network: Runtime,
}

/// What somebody does.
type Deed = fn(&mut Desk);

/// What a screen reader knows about one element.
#[derive(Debug)]
struct Node {
    role: String,
    label: String,
    focused: bool,
    /// The rest, as GPUI writes it.
    aria: Value,
}

impl Desk {
    fn open(scene: Scene, (width, height): (f32, f32)) -> Self {
        let mut app = HeadlessAppContext::with_platform(
            Arc::new(gpui_platform_apple::AppleTextSystem::new()),
            Arc::new(war_ui::Assets),
            gpui_platform::current_headless_renderer,
        );
        // The demo never uses the network.
        let network = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let session = app.new(|_| Session::new(network.handle().clone(), None));
        app.update(|cx| {
            war_ui::init(cx);
            war_motion::set_preference(MotionPreference::Reduced, cx);
            input::init(cx);
            keys::init(cx);
            Session::share(session.clone(), cx);
            demo::open(scene, &session, cx);
        });
        let shown = session.clone();
        let window = app.open_window(size(px(width), px(height)), |window, cx| {
            cx.new(|cx| Root::new(shown, window, cx))
        });
        let window = window.unwrap().into();
        app.run_until_parked();
        app.update_window(window, |_, window, cx| demo::stage(scene, window, cx))
            .unwrap();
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
            window,
            app,
            _network: network,
        }
    }

    fn resize(&mut self, (width, height): (f32, f32)) {
        self.hands.simulate_resize(size(px(width), px(height)));
        self.hands.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.hands.simulate_keystrokes(keys);
    }

    fn write(&mut self, text: &str) {
        self.hands.simulate_input(text);
    }

    fn clipboard(&mut self) -> String {
        self.app
            .update(|cx| cx.read_from_clipboard())
            .and_then(|item| item.text())
            .expect("a text was copied")
    }

    fn paste(&mut self, text: String) {
        self.app
            .update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
        self.keys("cmd-v");
    }

    fn send(&mut self) {
        self.hands.simulate_modifiers_change(Modifiers::command());
        self.keys("cmd-enter");
        self.hands.simulate_modifiers_change(Modifiers::none());
    }

    /// The name of the control that has the keys.
    fn focused(&mut self) -> String {
        self.nodes()
            .into_iter()
            .find(|node| node.focused)
            .map(|node| node.label)
            .unwrap_or_default()
    }

    /// Walks to a control with Tab.
    fn reach(&mut self, label: &str) {
        let mut met = vec![];
        for _ in 0..150 {
            self.keys("tab");
            met.push(self.focused());
            if met.last().unwrap() == label {
                return;
            }
        }
        panic!("Tab does not lead to {label:?}, only to {met:?}");
    }

    /// Walks to a button or a tab, and presses it with Return.
    fn press(&mut self, label: &str) {
        self.reach(label);
        self.keys("enter");
        // GPUI presses a button when the key goes up.
        self.hands.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
        });
    }

    /// Opens a list of choices, finds one by its name, and takes it.
    fn choose(&mut self, keys: &str, label: &str) {
        self.keys(keys);
        self.write(label);
        let best = self.chosen("ListItem");
        assert!(
            best.iter().any(|hit| hit.starts_with(label)),
            "{label:?} is not in {best:?}"
        );
        self.keys("enter");
    }

    fn nodes(&mut self) -> Vec<Node> {
        let tree = self
            .hands
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("the screen reader is on");
        let mut tree: Value = serde_json::from_str(&tree).unwrap();
        let focus = tree["gpui_focus"].take();
        let nodes = tree["nodes"]
            .as_object_mut()
            .unwrap()
            .iter_mut()
            .map(|(id, node)| {
                let aria = node["aria"].take();
                let text = |key: &str| aria[key].as_str().unwrap_or_default().to_owned();
                Node {
                    role: text("role"),
                    label: text("label"),
                    focused: focus == **id,
                    aria,
                }
            });
        nodes.collect()
    }

    /// The names of everything with this role.
    fn labels(&mut self, role: &str) -> Vec<String> {
        self.nodes()
            .into_iter()
            .filter(|node| node.role == role)
            .map(|node| node.label)
            .collect()
    }

    /// The rows of every list, the one on top last. The items of a list in a text have no names.
    fn rows(&mut self) -> Vec<String> {
        let mut rows = self.labels("ListItem");
        rows.retain(|name| !name.is_empty());
        rows
    }

    /// The names of everything with this role that is chosen.
    fn chosen(&mut self, role: &str) -> Vec<String> {
        let chosen = |node: &Node| node.role == role && node.aria["selected"] == true;
        self.nodes()
            .into_iter()
            .filter(chosen)
            .map(|node| node.label)
            .collect()
    }

    /// Whether a quiet line of text is on screen.
    fn says(&mut self, text: &str) -> bool {
        self.nodes().iter().any(|node| node.aria["value"] == text)
    }

    fn has(&mut self, role: &str, label: &str) -> bool {
        self.labels(role).iter().any(|name| name == label)
    }

    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        layout_probe::bounds(&mut self.hands, selector)
            .unwrap_or_else(|| panic!("{selector} is not on screen"))
    }

    /// Changes the session, as an answer from the server or a menu does.
    fn act<T>(&mut self, act: impl FnOnce(&mut Session, &mut Context<Session>) -> T) -> T {
        let result = self.app.update(|cx| self.session.update(cx, act));
        self.app.run_until_parked();
        result
    }

    /// Shows the next frames of a moving window.
    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.app.advance_clock(Duration::from_micros(16_667));
            self.app
                .update_window(self.window, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap();
            self.app.run_until_parked();
        }
    }

    fn picture(&mut self) -> RgbaImage {
        self.app
            .capture_screenshot(self.window)
            .expect("Metal draws without a window")
    }

    /// Takes a picture, and keeps it if somebody wants to look at it.
    fn keep(&mut self, name: &str) -> RgbaImage {
        let picture = self.picture();
        if let Some(directory) = env::var_os("WAR_UI_SHOTS") {
            picture
                .save(PathBuf::from(directory).join(format!("{name}.png")))
                .expect("the directory exists");
        }
        picture
    }
}

/// The scenes of the demo, and what is one step further: where it opens, and what somebody does there.
fn screens() -> Vec<(&'static str, Scene, Deed)> {
    let further: [(_, _, Deed); 13] = [
        ("activity-solo", Scene::Empty, |desk| desk.keys("4")),
        ("answer", Scene::Inbox, |desk| desk.keys("w")),
        ("new-project", Scene::Projects, |desk| desk.keys("shift-n")),
        ("filtered", Scene::Tasks, |desk| desk.choose("f", "Blocked")),
        ("nothing-found", Scene::Tasks, |desk| {
            desk.keys("cmd-f");
            desk.write("zzz");
        }),
        ("found", Scene::Inbox, |desk| {
            desk.keys("cmd-k");
            desk.write("sparse");
        }),
        ("assignee", Scene::Tasks, |desk| desk.keys("a")),
        ("members", Scene::Inbox, |desk| {
            desk.choose("cmd-k", "Members")
        }),
        ("invite", Scene::Inbox, |desk| {
            desk.choose("cmd-k", "Invite someone")
        }),
        ("agents", Scene::Inbox, |desk| {
            desk.choose("cmd-k", "Agents and devices")
        }),
        ("workspace", Scene::Inbox, |desk| {
            desk.choose("cmd-k", "Workspace")
        }),
        ("preferences", Scene::Inbox, |desk| {
            desk.choose("cmd-k", "Preferences")
        }),
        ("join", Scene::Onboarding, |desk| desk.press("Join")),
    ];
    let scenes = Scene::ALL.map(|(name, scene)| (name, scene, (|_| {}) as Deed));
    scenes.into_iter().chain(further).collect()
}

fn every_screen((width, height): (f32, f32)) {
    for (name, scene, go) in screens() {
        let mut desk = Desk::open(scene, (width, height));
        go(&mut desk);
        let picture = desk.keep(&format!("{name}-{width}"));
        let bright = picture
            .pixels()
            .filter(|pixel| pixel.0.iter().all(|value| *value > 100))
            .count();
        assert!(bright > 200, "{name} is blank");
        for node in desk.nodes() {
            let answers = |action: &str| {
                node.aria["on_action"]
                    .as_array()
                    .is_some_and(|all| all.contains(&action.into()))
            };
            let named = !node.label.trim().is_empty();
            assert!(
                named || !answers("Click") && !answers("SetValue"),
                "a control of {name} has no name: {node:?}"
            );
        }
    }
}

#[test]
fn every_screen_is_drawn_as_the_app_opens() {
    every_screen(SIZES[0]);
}

#[test]
fn every_screen_is_drawn_in_a_small_window() {
    every_screen(SIZES[1]);
}

#[test]
fn every_screen_is_drawn_in_the_smallest_window() {
    every_screen(SIZES[2]);
}

/// With motion, and without waiting for it to end.
#[test]
fn what_opens_right_after_a_change_of_view_comes_to_rest() {
    for (width, height) in SIZES {
        let mut desk = Desk::open(Scene::Inbox, (width, height));
        desk.app
            .update(|cx| war_motion::set_preference(MotionPreference::Full, cx));
        for (name, view, opens) in [
            ("projects", "2", ""),
            ("new-project", "2", "shift-n"),
            ("tasks", "3", ""),
            ("new-task", "3", "n"),
            ("activity", "4", ""),
            ("palette", "4", "cmd-k"),
        ] {
            desk.keys(view);
            desk.frames(6);
            if !opens.is_empty() {
                desk.keys(opens);
            }
            desk.frames(45);
            desk.keep(&format!("moved-{name}-{width}"));
            if name.starts_with("new") {
                assert_eq!(desk.bounds("sheet").center().x, px(width / 2.), "{name}");
            }
            desk.keys("escape 1");
            desk.frames(45);
        }
    }
}

/// At every width all words of the top line are in the window, clear of the window's own buttons, and some of the line
/// is left to move the window by.
#[test]
fn the_top_line_fits_every_window() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    // The inbox has three digits then.
    for n in 0..100 {
        desk.act(|session, cx| {
            let (title, assignee) = (format!("Task {n}"), Some(session.me().as_target()));
            let (body, project_id, priority) = (String::new(), None, Priority::Normal);
            session.act(
                Command::CreateTask {
                    title,
                    body,
                    project_id,
                    priority,
                    assignee,
                },
                None,
                cx,
            );
        });
    }
    for name in ["Relative Research", "Relative Research and Friends"] {
        desk.act(|session, _| session.demo().unwrap().reconnect());
        desk.act(|session, cx| {
            session.act(Command::RenameWorkspace { name: name.into() }, None, cx)
        });
        let (mut whole, mut word) = (None, None);
        for online in [true, false] {
            desk.act(|session, cx| {
                let server = session.demo().unwrap();
                if online {
                    server.reconnect()
                } else {
                    server.go_offline()
                }
                cx.notify();
            });
            // On both sides of every width where the line changes.
            for width in [1180., 1100., 1099., 960., 880., 879., 820., 819., 760.] {
                desk.resize((width, 480.));
                let [views, tools, last] =
                    ["views", "tools", "settings"].map(|part| desk.bounds(part));
                let place =
                    format!("{name}, online: {online}, {width}: {views:?} {tools:?} {last:?}");
                assert_eq!(views.left(), px(100.), "{place}");
                assert!(tools.left() - views.right() >= px(16.), "{place}");
                assert!(last.right() <= px(width - 12.), "{place}");

                for tab in ["Inbox, 109 waiting", "Projects", "Tasks", "Activity"] {
                    assert!(desk.has("Tab", tab), "{tab}, {place}");
                }
                let switch = format!("Switch workspace: {name}");
                for button in [&switch, "Search and commands", "Settings"] {
                    assert!(desk.has("Button", button), "{button}, {place}");
                }
                // No letter is missing, neither of a name like this one nor of the word for it.
                if name.len() < 20 || width < 820. {
                    let shown = desk.bounds("workspace").size.width;
                    let whole = if width < 820. { &mut word } else { &mut whole };
                    assert_eq!(shown, *whole.get_or_insert(shown), "{place}");
                }
            }
        }
    }
    desk.keys("ctrl-cmd-f");
    desk.resize(SIZES[0]);
    assert_eq!(
        desk.bounds("views").left(),
        px(16.),
        "the whole screen has no buttons there"
    );
}

/// A change of view asks nobody, so nothing says that the app is at work.
#[test]
fn a_change_of_view_shows_no_progress() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    desk.app
        .update(|cx| war_motion::set_preference(MotionPreference::Full, cx));
    for view in ["3", "4", "2", "1"] {
        desk.keys(view);
        for _ in 0..40 {
            desk.frames(1);
            assert!(desk.labels("Status").is_empty());
            assert!(
                desk.labels("Image")
                    .iter()
                    .all(|image| !image.ends_with('…')),
                "an orb"
            );
        }
    }
}

/// From the top line to a new workspace, and between those that this Mac knows.
#[test]
fn another_workspace_is_two_steps_away() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    // The first step is there for a single workspace, too.
    desk.press("Switch workspace: Relative Research");
    let ways = [
        "Create or join another workspace",
        "Invite someone",
        "Settings",
    ]
    .map(String::from);
    assert!(desk.rows().ends_with(&ways), "{:?}", desk.rows());
    desk.keys("enter");
    for (field, text) in [
        ("Your name", "Will"),
        ("This device", "Studio"),
        ("Name of the workspace", "Second"),
    ] {
        desk.reach(field);
        desk.keys("cmd-a");
        desk.write(text);
    }
    desk.press("Create workspace");
    assert!(desk.has("Button", "Switch workspace: Second"));

    desk.act(|session, _| ["Alpha", "Beta"].map(|name| session.add_profile(name)));
    desk.choose("cmd-shift-o", "Beta");
    let open = |desk: &mut Desk| desk.act(|session, _| session.profile().unwrap().name.clone());
    assert_eq!(open(&mut desk), "Beta");
    assert!(
        desk.labels("Tab").is_empty(),
        "nothing of the last workspace is left"
    );
    // Its server does not answer. The way to the other one is still there.
    for _ in 0..1000 {
        if desk.has("Button", "Open Alpha") {
            break;
        }
        thread::sleep(Duration::from_millis(10));
        desk.app.run_until_parked();
    }
    desk.press("Open Alpha");
    assert_eq!(open(&mut desk), "Alpha");
}

/// White on black, and nothing to read, however long it takes.
#[test]
fn the_splash_is_a_mark_and_a_loader() {
    let mut desk = Desk::open(Scene::Splash, SIZES[1]);
    // The mark is 160 px high, and the 120 px below it belong to the loader.
    let end_of_mark = 48. + (SIZES[1].1 - 48. - 280.) / 2. + 160.;
    for _ in 0..2 {
        let picture = desk.picture();
        assert!(
            picture.pixels().all(|p| p[0] == p[1] && p[1] == p[2]),
            "it has a color"
        );
        assert_eq!(picture.pixels().map(|p| p[0]).max(), Some(255));
        assert_eq!(picture.get_pixel(0, 0).0, [0, 0, 0, 255]);
        let lit = picture
            .enumerate_pixels()
            .filter(|(_, y, p)| *y as f32 >= end_of_mark * 2. && p[0] > 0);
        let lit: Vec<_> = lit.map(|(x, y, _)| (x, y)).collect();
        let across =
            lit.iter().map(|(x, _)| x).max().unwrap() - lit.iter().map(|(x, _)| x).min().unwrap();
        let down =
            lit.iter().map(|(_, y)| y).max().unwrap() - lit.iter().map(|(_, y)| y).min().unwrap();
        assert!(
            across < 2 * 24 && down < 2 * 24,
            "{across} x {down} is more than a loader"
        );
        assert!(desk.labels("Button").is_empty());
        desk.app.advance_clock(Duration::from_secs(60));
        desk.app.run_until_parked();
    }
}

/// A new workspace has a history before it has work. There is nothing to show beside it.
#[test]
fn activity_without_work_is_one_column() {
    let mut desk = Desk::open(Scene::Empty, SIZES[0]);
    desk.keys("4");
    for (width, height) in SIZES {
        desk.resize((width, height));
        let list = desk.bounds("list");
        assert_eq!(list.size.width, px((width - 32.).min(850.)));
        assert_eq!(list.center().x, px(width / 2.));
    }
    // Nothing can be opened, so nothing looks like it, whatever key somebody tries.
    desk.keys("down enter");
    let rows: Vec<_> = desk
        .nodes()
        .into_iter()
        .filter(|node| node.role == "ListItem")
        .collect();
    assert!(!rows.is_empty());
    for row in rows {
        assert!(
            row.aria["selected"].is_null() && row.aria["on_action"].is_null(),
            "{row:?}"
        );
    }

    desk.resize(SIZES[0]);
    desk.keys("n");
    desk.write("Write the report");
    desk.send();
    assert_eq!(desk.chosen("Tab"), ["Tasks"]);
    desk.keys("4");
    assert_eq!(
        desk.bounds("list").size.width,
        px(Prefs::default().list_width)
    );
    assert_eq!(desk.chosen("ListItem").len(), 1);
}

/// Every view and every page has a word on screen that Tab reaches, and a key or a command.
#[test]
fn every_place_has_a_word_and_a_key() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    for view in ["Projects", "Tasks", "Activity"] {
        desk.press(view);
        assert_eq!(desk.chosen("Tab"), [view]);
    }
    for (key, view) in [("2", "Projects"), ("cmd-3", "Tasks"), ("4", "Activity")] {
        desk.keys(key);
        assert_eq!(desk.chosen("Tab"), [view]);
    }
    let pages = [
        "Members",
        "Agents and devices",
        "Workspace",
        "Preferences",
        "Account",
    ];
    for page in pages {
        desk.choose("cmd-k", page);
        assert_eq!(desk.chosen("Tab"), [page]);
        desk.keys("escape");
        assert_eq!(desk.chosen("Tab"), ["Activity"], "Escape leads back");
    }
    // The way out with the pointer is any view.
    for (open, back) in [
        ((|desk| desk.press("Settings")) as Deed, "Activity"),
        (|desk| desk.keys("cmd-,"), "Projects"),
    ] {
        open(&mut desk);
        for page in pages {
            desk.press(page);
            assert_eq!(desk.chosen("Tab"), [page]);
        }
        desk.press(back);
        assert_eq!(desk.chosen("Tab"), [back]);
    }
    // What makes something new stands once, in the list that it goes to.
    let new = ["New project", "New task"];
    for (view, button, send) in [
        ("2", new[0], "Create project"),
        ("3", new[1], "Create task"),
    ] {
        desk.keys(view);
        assert_eq!(
            new.map(|label| desk.has("Button", label)),
            new.map(|label| label == button)
        );
        desk.press(button);
        assert!(desk.has("Button", send));
        desk.keys("escape");
        assert!(!desk.has("Button", send));
    }
    for elsewhere in ["1", "4", "cmd-,"] {
        desk.keys(elsewhere);
        assert!(
            !new.iter().any(|label| desk.has("Button", label)),
            "{elsewhere}"
        );
        // The keys work everywhere.
        for (key, send) in [("cmd-n", "Create task"), ("cmd-shift-n", "Create project")] {
            desk.keys(key);
            assert!(desk.has("Button", send), "{key} after {elsewhere}");
            desk.keys("escape");
        }
    }
    desk.press("Search and commands");
    assert_eq!(desk.focused(), "Find a command, a task or any text");
    desk.keys("escape");
    // The face of somebody who works leads to the task.
    desk.resize(SIZES[1]);
    desk.press("Alex/scout is working on Ablation: window sizes 2k, 4k and 8k");
    assert!(desk.chosen("ListItem")[0].contains("Ablation: window sizes 2k, 4k and 8k"));
}

/// Activity is a history without a filter. Its keys lead to the search for everything, and Escape leads back.
#[test]
fn activity_is_searched_from_the_top_line() {
    for scene in [Scene::Activity, Scene::Empty] {
        let mut desk = Desk::open(scene, SIZES[1]);
        if scene == Scene::Activity {
            for (view, field) in [
                ("1", "Filter the inbox"),
                ("2", "Filter projects"),
                ("3", "Filter tasks"),
            ] {
                desk.keys(view);
                desk.keys("/");
                desk.write("paper");
                assert_eq!(desk.focused(), field);
                desk.keys("cmd-4");
            }
        }
        desk.keys("4");
        let rows = desk.rows();
        assert!(!rows.is_empty());
        assert!(
            desk.bounds("rows").top() - desk.bounds("list").top() <= px(8.),
            "a gap where the field was"
        );
        for key in ["/", "cmd-f"] {
            assert!(desk.labels("TextInput").is_empty());
            desk.keys(key);
            assert_eq!(
                desk.labels("TextInput"),
                ["Find a command, a task or any text"]
            );
            desk.write("paper");
            desk.keys("escape");
            assert_eq!(desk.rows(), rows);
        }
        // The keys belong to the list again.
        desk.keys("1");
        assert_ne!(desk.chosen("Tab"), ["Activity"]);
    }
}

/// A question, a review and a claim, and what the app says about each.
#[test]
fn the_keyboard_is_enough_to_work() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    // The first thing in the inbox is a question.
    desk.keys("w");
    desk.write("Check the documents first.");
    desk.send();
    assert!(desk.has("Status", "Answer sent."));

    desk.choose("cmd-k", "Compare sparse attention variants at 1M tokens");
    desk.keys("r");
    desk.write("Both seeds agree.");
    desk.send();
    assert!(desk.has("Alert", "Approve, request changes, or only comment?"));
    desk.keys("cmd-shift-a");
    desk.send();
    assert!(desk.has("Status", "Review sent."));

    desk.choose("cmd-k", "Write the abstract");
    desk.keys("c");
    assert!(
        desk.labels("Status")
            .iter()
            .any(|text| text.starts_with("Yours until "))
    );
}

/// Whatever makes a list shorter shows that it does, and one press takes it away.
#[test]
fn a_filter_is_easy_to_see_and_to_clear() {
    // High enough for every row.
    let mut desk = Desk::open(Scene::Tasks, (960., 1600.));
    let all = desk.rows();
    let filters: [(Deed, &str); 8] = [
        (
            |desk| desk.choose("f", "Blocked"),
            "Remove the filter Blocked",
        ),
        (|desk| desk.choose("f", "Alex"), "Remove the filter Alex"),
        (
            |desk| desk.choose("f", "In review"),
            "Remove the filter In review",
        ),
        (|desk| desk.choose("f", "High priority"), "Clear filters"),
        (|desk| desk.press("My tasks"), "My tasks"),
        (|desk| desk.press("Show finished"), "Show finished"),
        (|desk| (desk.keys("cmd-f"), desk.write("paper")).1, "Clear"),
        (
            |desk| (desk.keys("/"), desk.write("nothing like it")).1,
            "Clear filters",
        ),
    ];
    for (filter, clear) in filters {
        filter(&mut desk);
        assert_ne!(desk.rows(), all, "before {clear}");
        desk.press(clear);
        assert_eq!(desk.rows(), all, "after {clear}");
        desk.keys("escape");
    }
    desk.choose("f", "Blocked");
    desk.keys("escape");
    assert_eq!(desk.rows(), all, "after Escape");
}

#[test]
fn clearing_a_search_keeps_the_selected_task_in_view() {
    let mut desk = Desk::open(Scene::ManyTasks, (760., 480.));
    for clear in ["escape", "Clear", "Clear filters"] {
        if clear == "Clear filters" {
            desk.press("Show finished");
        }
        desk.keys("cmd-f");
        desk.write("run 5554");
        let chosen = desk.chosen("ListItem");
        assert!(matches!(chosen.as_slice(), [row] if row.contains("run 5554")));
        if clear == "escape" {
            desk.keys(clear);
        } else {
            desk.press(clear);
        }
        assert_eq!(desk.chosen("ListItem"), chosen, "after {clear}");
    }
}

/// The invitation is for one key. Everyone else reads who can make one.
#[test]
fn an_admin_invites_and_a_member_learns_who_can() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    let guest = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    desk.choose("cmd-k", "Invite someone");
    desk.write("Alex");
    desk.keys("enter");
    assert_eq!(desk.labels("Alert").len(), 1);
    assert_ne!(
        desk.labels("Alert"),
        [""],
        "a screen reader says what is wrong"
    );
    desk.keys("cmd-a");
    desk.paste(encode_identity(guest.public()));
    desk.keys("enter");
    assert!(desk.has("Status", "Invitation created. Copy it, and send it."));
    desk.press("Copy invitation");
    let invitation = decode_invitation(&desk.clipboard()).unwrap().invitation;
    assert_eq!(
        (invitation.recipient_id, invitation.role),
        (guest.public().id.clone(), Role::Member)
    );

    // Alex stays an admin, so Will does not have to.
    desk.press("Make member");
    assert!(!desk.has("Button", "Invite someone"));
    desk.keys("escape");
    desk.choose("cmd-k", "Invite someone");
    assert_eq!(desk.chosen("Tab"), ["Members"]);
    assert!(desk.says("Only an admin can invite people"));
    assert!(!desk.has("Button", "Create invitation"));
}

#[test]
fn setup_tabs_stay_put_and_keychain_can_be_retried_in_place() {
    let mut desk = Desk::open(Scene::Onboarding, (960., 640.));
    let tabs = desk.bounds("onboarding-modes");
    desk.act(|session, _| session.keychain_unavailable = true);
    desk.press("Join");
    assert_eq!(desk.bounds("onboarding-modes"), tabs);
    assert_eq!(desk.labels("Alert"), ["Can’t access your login keychain."]);
    assert!(!desk.has("Button", "Copy"));
    desk.keep("join-unavailable");
    desk.act(|session, _| session.keychain_unavailable = false);
    desk.press("Retry");
    assert!(desk.labels("Alert").is_empty());
    assert!(desk.has("Button", "Copy"));
    assert_eq!(desk.bounds("onboarding-modes"), tabs);
    desk.press("Create");
    assert_eq!(desk.bounds("onboarding-modes"), tabs);
}

/// Joining proves to a server who somebody is. An invitation alone must not decide which server that is.
#[test]
fn a_strange_server_needs_consent() {
    let mut desk = Desk::open(Scene::Onboarding, SIZES[0]);
    desk.press("Join");
    desk.press("Copy");
    let me = decode_identity(&desk.clipboard()).unwrap();
    let inviter = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
    let invitation = Invitation {
        id: new_id(),
        workspace_id: new_id(),
        workspace_name: "Elsewhere".into(),
        endpoint: "https://war.elsewhere.example".into(),
        inviter: inviter.public().clone(),
        recipient_id: me.id,
        role: Role::Member,
        issued_at: now,
        expires_at: now + 3_600_000,
    };
    desk.reach("Invitation or workspace ID");
    desk.paste(encode_invitation(
        &inviter.sign_invitation(invitation).unwrap(),
    ));
    for (field, text) in [("Your name", "Will"), ("This device", "Studio")] {
        desk.reach(field);
        desk.write(text);
    }
    desk.press("Join workspace");
    assert_eq!(
        desk.labels("Alert"),
        ["Confirm that you trust war.elsewhere.example first."]
    );
    desk.press("I trust this server. This Mac normally uses another one");
    desk.press("Join workspace");
    // The demo is asked now, and refuses.
    assert_eq!(desk.labels("Alert"), ["The demo has nobody to invite you."]);
}

/// What others do shows at once, and never takes away what somebody is looking at.
#[test]
fn nothing_that_others_do_moves_the_selection() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    desk.keys("down down");
    let (chosen, tabs) = (desk.chosen("ListItem"), desk.labels("Tab"));
    for _ in 0..4 {
        desk.act(|session, _| session.demo().unwrap().next_move());
    }
    assert_ne!(desk.labels("Tab"), tabs, "more is waiting");
    assert_eq!(desk.chosen("ListItem"), chosen);
}

/// 256 KiB of Markdown, of which only the part on screen exists.
#[test]
fn a_long_text_is_drawn_in_parts() {
    let mut desk = Desk::open(Scene::LongReading, SIZES[0]);
    let first = desk.picture();
    assert!(desk.nodes().len() < 400);
    desk.keys("end");
    assert!(desk.picture() != first);
    assert!(desk.nodes().len() < 400);
    desk.keys("home");
    assert!(desk.picture() == first);
}
