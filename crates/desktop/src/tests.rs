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
use war_core::{ActorKind, Capability, Command, Invitation, Priority, Role};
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

mod operations;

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
        self.activate();
    }

    fn activate(&mut self) {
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

/// A new assignment, without a history that would scroll behind the writing area.
fn assignment(size: (f32, f32), brief: &str) -> Desk {
    let mut desk = Desk::open(Scene::Empty, size);
    desk.act(|session, cx| {
        session.act(
            Command::CreateTask {
                title: "First light".into(),
                body: brief.into(),
                project_id: None,
                priority: Priority::Urgent,
                assignee: Some(session.me().as_target()),
            },
            None,
            cx,
        );
    });
    desk.keys("3");
    desk
}

#[test]
fn communication_links_open_tasks_revisions_and_projects() {
    use war_client::{Destination, Location};
    let mut desk = assignment(
        SIZES[0],
        "See https://github.com/example/studio/pull/27 and #2.",
    );
    desk.act(|session, cx| {
        session.act(
            Command::CreateTask {
                title: "Second light".into(),
                body: "From the second task".into(),
                project_id: None,
                priority: Priority::Normal,
                assignee: None,
            },
            None,
            cx,
        )
    });
    assert!(desk.has("Link", "PR example/studio#27"));
    desk.keep("communication-links");
    desk.choose("cmd-k", "Copy task link");
    let url = desk.clipboard();
    let location = Location::parse(&url).unwrap();
    assert_eq!(location.destination, Destination::Task(1));
    desk.press("#2");
    assert!(desk.says("From the second task"));
    desk.keys("cmd-k");
    desk.paste(url);
    desk.keys("enter");
    assert!(desk.has("Link", "#2"));
    let foreign = Location {
        authority: "untrusted.invalid".into(),
        destination: Destination::Task(2),
        ..location
    };
    desk.act(|s, cx| s.open_location(foreign, cx));
    assert!(desk.act(|s, _| s.notice().is_some_and(|n| n.failed)));
    assert!(desk.has("Link", "#2"));

    let mut desk = Desk::open(Scene::Reading, SIZES[0]);
    desk.act(|session, cx| {
        let state = session.state();
        let revision = state.submissions.values().find(|s| s.version == 1).unwrap();
        let n = state.tasks[&revision.task_id].number;
        session.navigate(Destination::Revision(n, 1), cx);
    });
    desk.frames(2);
    assert!(desk.labels("Button").iter().any(|s| s.starts_with("Back")));
    desk.choose("cmd-k", "Copy revision link");
    assert!(matches!(
        Location::parse(&desk.clipboard()).unwrap().destination,
        Destination::Revision(_, 1)
    ));
    let project = desk.act(|s, _| s.state().projects.values().next().unwrap().id.clone());
    desk.act(|s, cx| s.navigate(Destination::Project(project.clone()), cx));
    desk.choose("cmd-k", "Copy project link");
    assert_eq!(
        Location::parse(&desk.clipboard()).unwrap().destination,
        Destination::Project(project)
    );
}

#[test]
fn communication_files_on_the_timeline() {
    use war_client::{Destination, files::File};
    let mut desk = assignment(
        SIZES[0],
        "Compare [the checklist](https://example.org/checklist) against the new proof.",
    );
    let id = desk.act(|s, _| s.state().find_task("1").unwrap().id.clone());
    let staged = desk.act(|s, _| s.demo().unwrap().clone());
    let doc = new_id();
    let image = new_id();
    let text = File::new(
        "Pairing notes.md".into(),
        b"Use the new flow from https://github.com/example/studio/pull/12.".to_vec(),
    )
    .unwrap();
    staged
        .upload(doc.clone(), id.clone(), Arc::new(text))
        .unwrap();
    let png = File::new(
        "Mark.png".into(),
        include_bytes!("../../../assets/MenuIcon.png").to_vec(),
    )
    .unwrap();
    staged.upload(image.clone(), id, Arc::new(png)).unwrap();
    desk.frames(2);
    for width in [1180, 760] {
        desk.resize((width as f32, 560.));
        desk.keep(&format!("communication-files-{width}"));
        assert!(desk.says("Pairing notes.md") && desk.says("Mark.png"));
        assert_eq!(
            desk.labels("Button")
                .iter()
                .filter(|s| *s == "Save…")
                .count(),
            2
        );
    }
    desk.resize(SIZES[0]);
    desk.press("Preview");
    for _ in 0..50 {
        desk.frames(1);
        if desk.has("Link", "PR example/studio#12") {
            break;
        }
        thread::yield_now();
    }
    assert!(desk.has("Link", "PR example/studio#12"));
    desk.keep("communication-preview");
    desk.press("Hide");
    desk.press("Preview");
    for _ in 0..50 {
        desk.frames(1);
        if desk.has("Image", "Mark.png") {
            break;
        }
        thread::yield_now();
    }
    assert!(desk.has("Image", "Mark.png"));
    desk.keep("communication-image");
    assert!(desk.bounds("preview-image").size.height <= px(24.));
    desk.act(|s, cx| s.navigate(Destination::Entry(1, image.clone()), cx));
    desk.choose("cmd-k", "Copy entry link");
    assert_eq!(
        war_client::Location::parse(&desk.clipboard())
            .unwrap()
            .destination,
        Destination::Entry(1, image)
    );
}

#[test]
fn only_the_current_view_is_filled_but_document_actions_stay_visible() {
    use gpui::MouseButton::Left;

    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    let views = desk.bounds("views");
    let image = desk.picture();
    let scale = image.width() as f32 / SIZES[0].0;
    // Avoid the labels, the focus rings and the rounded corners.
    let shade = |img: &RgbaImage, x: Pixels, y: Pixels| {
        let to_pixel = |p| (f32::from(p) * scale) as u32;
        img.get_pixel(to_pixel(x), to_pixel(y))[0]
    };
    let y = views.center().y;
    let background = shade(&image, px(8.), y);
    let inbox = views.left() + px(5.);
    let activity = desk.bounds("activity-tab").right() - px(5.);
    let map = desk.bounds("map-tab").right() - px(5.);
    assert!(shade(&image, inbox, y) > background);
    assert_eq!(shade(&image, activity, y), background);
    let workspace = desk.bounds("workspace");
    assert_eq!(
        shade(&image, workspace.left() + px(4.), workspace.center().y),
        background
    );
    assert!(!desk.has("Button", "Settings"));
    for id in ["detail-copy", "detail-more"] {
        let button = desk.bounds(id);
        let at = button.center();
        let fill = |img: &RgbaImage| shade(img, button.left() + px(4.), at.y);
        let keys = Modifiers::none();
        assert!(fill(&image) > background, "{id} at rest");
        desk.hands.simulate_mouse_move(at, None, keys);
        let hover = fill(&desk.picture());
        assert!(hover > fill(&image), "{id} hover");
        desk.hands.simulate_mouse_down(at, Left, keys);
        let pressed = fill(&desk.picture());
        assert!(pressed > background && pressed < hover, "{id} pressed");
        desk.hands.simulate_mouse_move(views.center(), Left, keys);
        desk.hands.simulate_mouse_up(views.center(), Left, keys);
    }
    desk.keys("4");
    let image = desk.picture();
    assert_eq!(shade(&image, inbox, y), background);
    assert!(shade(&image, activity, y) > background);
    assert_eq!(shade(&image, map, y), background);
    desk.keys("5");
    let image = desk.picture();
    assert_eq!(shade(&image, inbox, y), background);
    assert_eq!(shade(&image, activity, y), background);
    assert!(shade(&image, map, y) > background);
}

#[test]
fn documents_only_show_read_copy_and_more_with_claims_in_the_menu() {
    for (width, height) in SIZES {
        let mut desk = assignment((width, height), "A short test of the viewfinder.");
        let copy = desk.bounds("detail-copy");
        let more = desk.bounds("detail-more");
        for selector in ["detail-actions", "reply-field", "composer-field"] {
            assert!(layout_probe::bounds(&mut desk.hands, selector).is_none());
        }
        assert_eq!(copy.right() + px(6.), more.left());
        assert_eq!(copy.center().y, more.center().y);
        assert!(more.right() <= px(width) && more.bottom() < px(height));
        let buttons = desk.labels("Button");
        assert_eq!(
            buttons
                .iter()
                .filter(|b| b.starts_with("Task details and actions"))
                .count(),
            1
        );
        for label in ["Read", "Copy"] {
            assert!(buttons.iter().any(|b| b == label), "{label} at {width}");
        }
        for label in ["Comment", "Ask", "Answer", "Claim", "Submit work"] {
            assert!(!desk.has("Button", label));
        }
        assert_eq!(desk.labels("TextInput"), ["Filter tasks"]);
        assert!(desk.labels("MultilineTextInput").is_empty());
        desk.keep(&format!("actions-{width}"));

        desk.hands.simulate_click(copy.center(), Modifiers::none());
        assert!(desk.clipboard().contains("A short test of the viewfinder."));
        desk.hands.simulate_click(more.center(), Modifiers::none());
        assert!(desk.says("Status"));
        let menu = desk.bounds("document-menu");
        assert!((menu.right() - more.right()).abs() <= px(1.));
        assert!(menu.top() > more.bottom() && menu.top() - more.bottom() <= px(12.));
        desk.keys("x c 3 n");
        assert!(desk.has("Dialog", "Task details"));
        assert!(desk.chosen("ListItem").iter().any(|s| s == "Claim"));
        assert!(!desk.rows().contains(&"All task actions".to_owned()));
        desk.keys("escape");
        assert!(!desk.says("Status"));
        desk.press("Read");
        let more = desk.bounds("detail-more");
        assert_eq!(more.left(), desk.bounds("detail-copy").right() + px(6.));
        assert!(desk.has("Button", "Back"));
        assert_eq!(
            desk.bounds("detail-back").left(),
            desk.bounds("views").left()
        );
        assert!(desk.labels("TextInput").is_empty(), "reader at {width}");
        desk.keep(&format!("reading-actions-{width}"));
        desk.press("Back");
        desk.keys("c");
        assert!(!desk.has("Button", "Release claim"));
        let more = desk.bounds("detail-more");
        assert!(!desk.says("Status"));
        assert!(!desk.says("Assignee"));
        desk.hands.simulate_click(more.center(), Modifiers::none());
        assert!(desk.says("Urgent"));
        assert!(desk.says("Status"));
        assert!(desk.says("Assignee"));
        let items = desk.rows();
        assert!(items.iter().any(|s| s == "Release claim"), "{items:?}");
        assert!(items.iter().any(|s| s == "Renew claim"));
        assert!(!items.iter().any(|s| s == "Claim"));
        desk.keep(&format!("details-{width}"));
        desk.keys("down enter");
        assert!(desk.has("Status", "Released."));
        desk.keep(&format!("claimed-{width}"));
    }

    let mut empty = assignment(SIZES[2], "");
    assert!(!empty.has("Button", "Copy"));
    let more = empty.bounds("detail-more");
    empty.hands.simulate_click(more.center(), Modifiers::none());
    assert!(empty.says("Status"));
}

#[test]
fn a_blocking_question_keeps_its_outline_until_someone_answers() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    const BLOCKER: &str = "Blocking question: work waits for the answer";
    assert!(desk.has("Group", BLOCKER));
    assert!(!desk.says("blocks the work"));
    let outline = desk.bounds("blocking-question");
    assert!(outline.bottom() <= px(SIZES[0].1));
    // Count visible runs on the straight part of the outline. The default
    // 2-on, 1-off border would put over 200 short marks across this row.
    let picture = desk.picture();
    let scale = picture.width() as f32 / SIZES[0].0;
    let pixel = |p: Pixels| (f32::from(p) * scale).round() as u32;
    let width = outline.size.width - px(32.);
    let mut runs = 0;
    let mut was_orange = false;
    for x in pixel(outline.left() + px(16.))..pixel(outline.right() - px(16.)) {
        let orange = (pixel(outline.top())..pixel(outline.top() + px(2.))).any(|y| {
            let [r, g, b, _] = picture.get_pixel(x, y).0;
            r > 120 && r > g && g > b
        });
        runs += usize::from(orange && !was_orange);
        was_orange = orange;
    }
    assert!(
        (15.0..=19.0).contains(&(f32::from(width) / runs as f32)),
        "{runs} dashes"
    );
    desk.keep("blocking-question");
    // Simulate the answer arriving from the CLI. There is no inline composer.
    let question_id = desk.act(|session, _| {
        session
            .state()
            .questions
            .values()
            .find(|q| {
                q.blocking && q.answer.is_none() && q.status == war_core::QuestionStatus::Open
            })
            .unwrap()
            .id
            .clone()
    });
    desk.act(|session, cx| {
        session.act(
            Command::AnswerQuestion {
                question_id,
                body: "Check the documents first.".into(),
            },
            None,
            cx,
        )
    });
    assert!(!desk.has("Group", BLOCKER));
    assert!(desk.act(|s, _| s.state().questions.values().any(|q| {
        q.blocking
            && q.answer
                .as_ref()
                .is_some_and(|a| a.body == "Check the documents first.")
    })));
    desk.keep("answered-question");
}

#[test]
fn old_writing_shortcuts_cannot_open_an_editor_or_change_the_task() {
    let mut desk = assignment((1512., 948.), "An exposure bracket.");
    let before = desk.act(|session, _| session.state().activity.len());
    for key in [
        "w", "q", "m", "r", "shift-r", "s", "a", "d", "shift-d", "p", "shift-p", "e", "o",
    ] {
        desk.keys(key);
        assert_eq!(desk.labels("TextInput"), ["Filter tasks"], "{key}");
        assert!(desk.labels("MultilineTextInput").is_empty());
        assert!(desk.labels("Dialog").is_empty());
    }
    assert_eq!(
        desk.act(|session, _| session.state().activity.len()),
        before
    );
    desk.keep("wide-viewer");
}

#[test]
fn the_inset_rule_can_still_be_dragged_at_its_ends() {
    use gpui::{MouseButton::Left, point};

    let mut desk = assignment(SIZES[0], "One exposure.");
    let handle = desk.bounds("splitter");
    assert!(crate::layout_probe::bounds(&mut desk.hands, "detail-actions").is_none());
    let picture = desk.picture();
    let scale = picture.width() as f32 / SIZES[0].0;
    let pixel = |at: Pixels| (f32::from(at) * scale) as u32;
    let edge = pixel(handle.center().x);
    let top = pixel(handle.top() + px(2.));
    let bottom = pixel(handle.bottom() - px(2.));
    let background = picture.get_pixel(edge, bottom);
    assert_eq!(picture.get_pixel(edge, top), background);
    assert_ne!(
        picture.get_pixel(edge, pixel(handle.center().y)),
        background
    );
    // The old footer separator would cross this clear gutter.
    let gutter = pixel(handle.right() + px(3.));
    for y in pixel(handle.bottom() - px(64.))..bottom {
        assert_eq!(picture.get_pixel(gutter, y), background);
    }
    let start = point(handle.center().x, handle.top() + px(2.));
    let end = start + point(px(40.), px(0.));
    let keys = Modifiers::none();
    desk.hands.simulate_mouse_down(start, Left, keys);
    desk.hands
        .simulate_mouse_move(start + point(px(8.), px(0.)), Left, keys);
    desk.hands.simulate_mouse_move(end, Left, keys);
    desk.hands.simulate_mouse_up(end, Left, keys);
    assert!(desk.bounds("splitter").left() > handle.left() + px(30.));
}

/// The scenes of the demo, and what is one step further: where it opens, and what somebody does there.
fn screens() -> Vec<(&'static str, Scene, Deed)> {
    let further: [(_, _, Deed); 13] = [
        ("activity-solo", Scene::Empty, |desk| desk.keys("4")),
        ("details", Scene::Inbox, |desk| {
            desk.press("Task details and actions")
        }),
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
        ("add-agent", Scene::Tasks, |desk| {
            desk.choose("cmd-k", "Add agent")
        }),
        ("members", Scene::Inbox, |desk| {
            desk.choose("cmd-k", "Members")
        }),
        ("invite", Scene::Inbox, |desk| {
            desk.choose("cmd-k", "Invite someone")
        }),
        ("agents", Scene::Inbox, |desk| {
            desk.choose("cmd-k", "Agents")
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
                    ["views", "tools", "workspace"].map(|part| desk.bounds(part));
                // Release probes measure inside the tab's 1 pt focus ring.
                // Search has no such border. Compare their outer edges in both builds.
                #[cfg(not(debug_assertions))]
                let last = last.dilate(px(1.));
                let place =
                    format!("{name}, online: {online}, {width}: {views:?} {tools:?} {last:?}");
                assert_eq!(views.left(), px(100.), "{place}");
                assert!(tools.left() - views.right() >= px(16.), "{place}");
                assert!(last.right() <= px(width - 12.), "{place}");

                for tab in ["Inbox, 109 waiting", "Projects", "Tasks", "Activity"] {
                    assert!(desk.has("Tab", tab), "{tab}, {place}");
                }
                let switch = format!("Switch workspace: {name}");
                let search = desk.bounds("global-search");
                assert_eq!(search.right() + px(6.), last.left(), "{place}");
                assert!(search.size.width >= px(68.), "{place} {search:?}");
                assert!(!desk.has("Button", "Settings"));
                for button in [&switch, "Search and commands"] {
                    assert!(desk.has("Button", button), "{button}, {place}");
                }
                // No letter is missing, neither of a name like this one nor of the word for it.
                if name.len() < 20 || width < 820. {
                    let shown = last.size.width;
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
    assert!(desk.act(|session, _| session.has_unsent()));
    desk.press("Create workspace");
    assert!(desk.has("Button", "Switch workspace: Second"));
    assert!(!desk.act(|session, _| session.has_unsent()));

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
    let pages = ["Members", "Agents", "Workspace", "Preferences", "Account"];
    for page in pages {
        desk.choose("cmd-k", page);
        assert!(desk.has("Heading", page));
        let heading = desk.bounds(page);
        assert!(
            heading.top() >= crate::room::BAR && heading.bottom() <= px(SIZES[2].1),
            "{page} is outside the viewport at {heading:?}"
        );
        assert!(desk.chosen("Tab").is_empty());
        desk.keys("escape");
        assert_eq!(desk.chosen("Tab"), ["Activity"], "Escape leads back");
    }
    // The way out with the pointer is any view.
    for (open, back) in [
        (
            (|desk| desk.choose("cmd-shift-o", "Settings")) as Deed,
            "Activity",
        ),
        (|desk| desk.keys("cmd-,"), "Projects"),
    ] {
        open(&mut desk);
        for page in pages {
            assert!(
                desk.has("Heading", page),
                "one scrolling page includes {page}"
            );
            assert!(!desk.has("Tab", page));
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
fn the_keyboard_can_claim_renew_and_release() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    desk.choose("cmd-k", "Write the abstract");
    desk.keys("c");
    assert!(
        desk.labels("Status")
            .iter()
            .any(|text| text.starts_with("Yours until "))
    );
    desk.choose("cmd-k", "Renew claim");
    desk.keys("shift-c");
    assert!(desk.has("Status", "Released."));
}

#[test]
fn project_actions_browse_the_work_without_editing_it() {
    let mut desk = Desk::open(Scene::Projects, SIZES[2]);
    let search = desk.bounds("list-search");
    let plus = desk.bounds("new-project");
    assert_eq!(search.top(), plus.top());
    assert_eq!(search.size.height, plus.size.height);
    for button in ["Edit", "Archive", "Add task"] {
        assert!(!desk.has("Button", button));
    }
    assert!(crate::layout_probe::bounds(&mut desk.hands, "detail-actions").is_none());
    desk.keep("project-quiet");
    desk.press("Project actions");
    let items = desk.rows();
    assert!(
        items.ends_with(&["View tasks", "Add task", "Copy project link"].map(String::from)),
        "{items:?}"
    );
    desk.keep("project-options");
    desk.keys("enter");
    assert_eq!(desk.chosen("Tab"), ["Tasks"]);
    assert!(desk.has("Button", "Clear filters"));
}

#[test]
fn the_command_palette_does_not_offer_writing_or_management() {
    let mut desk = assignment(SIZES[2], "Which lens?");
    for command in [
        "Comment",
        "Ask",
        "Answer",
        "Submit work",
        "Edit",
        "Complete",
        "Request review",
        "Withdraw question",
        "Set priority",
        "Assign",
        "Cancel task",
    ] {
        desk.keys("cmd-k");
        desk.write(command);
        let hits = desk.rows();
        assert!(!hits.iter().any(|v| v == command), "{command}: {hits:?}");
        desk.keys("escape");
    }
}

#[test]
fn review_details_are_read_only_and_can_be_claimed() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    desk.choose("cmd-k", "Compare sparse attention variants at 1M tokens");
    desk.press("Task details and actions");
    assert!(desk.says("Priority"));
    assert!(desk.rows().iter().any(|s| s == "Claim review"));
    assert!(!desk.rows().iter().any(|s| s == "Review"));
    desk.keep("review-options");
    desk.keys("enter");
    assert!(
        desk.labels("Status")
            .iter()
            .any(|s| s.starts_with("You review it."))
    );
    desk.press("Task details and actions");
    assert!(desk.rows().iter().any(|s| s == "Release review"));
    assert!(desk.rows().iter().any(|s| s == "Renew review claim"));
    desk.keys("escape shift-c");
    assert!(desk.has("Status", "Released."));
}

#[test]
fn a_withdrawn_review_cannot_turn_into_a_task_claim() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    let title = "Compare sparse attention variants at 1M tokens";
    desk.choose("cmd-k", title);
    desk.press("Task details and actions");
    assert!(
        desk.chosen("ListItem")
            .iter()
            .any(|item| item == "Claim review")
    );
    let task_id = desk.act(|session, cx| {
        let state = session.state();
        let task = state
            .tasks
            .values()
            .find(|task| task.title == title)
            .unwrap();
        let review = state
            .reviews
            .values()
            .find(|r| r.task_id == task.id && r.status == war_core::ReviewStatus::Pending)
            .unwrap();
        session.act(
            Command::WithdrawReview {
                review_id: review.id.clone(),
            },
            None,
            cx,
        );
        task.id.clone()
    });
    let before = desk.act(|session, _| session.state().seq);
    desk.keys("enter");
    assert!(desk.has(
        "Status",
        "This work changed. Check the available claims again."
    ));
    desk.act(|session, _| {
        let state = session.state();
        assert_eq!(state.seq, before);
        assert!(state.tasks[&task_id].claim.is_none());
    });
}

#[test]
fn settings_scroll_and_shortcuts_leave_hidden_work_alone() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    let before = desk.act(|session, _| session.state().seq);
    desk.press("Task details and actions");
    assert!(!desk.rows().iter().any(|row| row == "Release claim"));
    desk.keys("escape shift-c");
    desk.keys("cmd-,");
    let account = desk.bounds("Account");
    desk.keys("cmd-down");
    assert!(desk.bounds("Agents").bottom() < px(SIZES[2].1));
    desk.keys("cmd-up");
    assert_eq!(desk.bounds("Account"), account);
    desk.keys("x c shift-c cmd-k");
    for label in [
        "Mark as read",
        "Read",
        "Copy as Markdown",
        "Claim",
        "Release claim",
    ] {
        assert!(!desk.rows().iter().any(|row| row == label));
    }
    desk.keys("escape escape");
    assert_eq!(desk.act(|session, _| session.state().seq), before);
}

#[test]
fn the_task_list_starts_with_just_search_and_add() {
    for (width, height) in SIZES {
        let mut desk = Desk::open(Scene::Tasks, (width, height));
        let search = desk.bounds("list-search");
        let plus = desk.bounds("new-task");
        assert_eq!(search.top(), plus.top());
        assert_eq!(search.size.height, px(28.));
        assert_eq!(search.size.height, plus.size.height);
        assert_eq!(search.right() + px(6.), plus.left());
        for name in ["My tasks", "Show finished", "Add filter"] {
            assert!(!desk.nodes().iter().any(|node| node.label == name));
        }
        assert!(desk.has("Button", "New task"));
        // The field keeps its surface up to the edge, even when it has focus.
        let check_fills = |desk: &mut Desk, names: &[&'static str]| {
            let image = desk.picture();
            let scale = image.width() as f32 / width;
            let pixel = |p: Pixels| (f32::from(p) * scale).round() as u32;
            for name in names {
                let bounds = desk.bounds(name);
                let at = pixel(bounds.center().y);
                for x in pixel(bounds.left())..pixel(bounds.left() + px(5.)) {
                    let [red, green, blue, _] = image.get_pixel(x, at).0;
                    assert_eq!([red, green, blue], [27; 3], "{name} at {x}, {at}");
                }
            }
        };
        check_fills(&mut desk, &["list-search", "global-search", "new-task"]);
        desk.keys("cmd-f");
        assert_eq!(desk.focused(), "Filter tasks");
        check_fills(&mut desk, &["list-search"]);
        desk.hands.simulate_click(plus.center(), Modifiers::none());
        assert_eq!(desk.focused(), "Task title");
        check_fills(&mut desk, &["compose-buttons"]);
        desk.keys("escape n");
        assert_eq!(desk.focused(), "Task title");
    }
}

#[test]
fn creation_text_sits_directly_on_the_page() {
    for (width, height) in SIZES {
        for (scene, key, title) in [
            (Scene::Projects, "shift-n", "Project name"),
            (Scene::Tasks, "n", "Task title"),
            (Scene::Empty, "5", "Objective title"),
        ] {
            let mut desk = Desk::open(scene, (width, height));
            desk.keys(key);
            let mut fields = vec![("compose-title", title), ("compose-body", "Description")];
            if title == "Objective title" {
                desk.press("Create objective");
                assert!(!desk.has("Heading", "New objective"));
                fields[1].1 = "Success criteria";
                fields.insert(1, ("objective-outcome", "Outcome"));
            }
            let page = desk.bounds("sheet");
            let buttons = desk.bounds("compose-buttons");
            assert_eq!(buttons.bottom(), px(height - 28.));
            assert_eq!(buttons.left(), page.left());
            for &(_, focus) in &fields {
                assert_eq!(desk.focused(), focus);
                let image = if focus == "Objective title" {
                    desk.keep(&format!("new-objective-{width}"))
                } else {
                    desk.picture()
                };
                let scale = image.width() as f32 / width;
                let pixel = |p: Pixels| (f32::from(p) * scale).round() as u32;
                let canvas = image.get_pixel(pixel(page.left() - px(8.)), pixel(page.top()));
                for &(name, _) in &fields {
                    let bounds = desk.bounds(name);
                    assert_eq!(bounds.left(), page.left());
                    // The clear strip beside the text must stay flush with the canvas, even in focus.
                    let x = pixel(bounds.right() - px(24.));
                    for y in pixel(bounds.top())..pixel(bounds.bottom()) {
                        assert_eq!(image.get_pixel(x, y), canvas, "{name} at {x}, {y}");
                    }
                    // Check the actual text origin too. A padded field would indent it.
                    assert!(
                        (pixel(bounds.left())..pixel(bounds.left() + px(6.))).any(|x| {
                            (pixel(bounds.top())..pixel(bounds.top() + px(24.)))
                                .any(|y| image.get_pixel(x, y) != canvas)
                        }),
                        "{name} is indented"
                    );
                }
                if focus == title {
                    desk.write("First light");
                    desk.keys("enter");
                    desk.write("Test the camera at dawn.");
                } else if focus == "Outcome" {
                    desk.keys("tab");
                    desk.write("Capture a clear image.");
                }
            }
            if title == "Objective title" {
                desk.keep(&format!("objective-draft-{width}"));
                desk.keys("tab");
                assert_eq!(desk.focused(), "Cancel");
                desk.keys("escape");
                assert!(desk.has("Button", "Create objective"));
                desk.press("Create objective");
                desk.send();
                let state = desk.act(|s, _| s.state());
                let objective = state.strategy.objectives.values().next().unwrap();
                assert_eq!(objective.title, "First light");
                assert_eq!(objective.outcome, "Test the camera at dawn.");
                assert_eq!(objective.criteria.len(), 1);
            }
        }
    }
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
        (
            |desk| desk.choose("f", "My tasks"),
            "Remove the filter My tasks",
        ),
        (
            |desk| desk.choose("cmd-k", "Show finished"),
            "Remove the filter Show finished",
        ),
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
            // Clearing the previous search leaves the cursor in a text field.
            desk.choose("cmd-k", "Show finished");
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

/// One 44 pt row per member, invitation or agent. The optimized probe excludes the 1 pt rule.
fn one_setting_row(bounds: Bounds<Pixels>) {
    assert!(
        (px(43.)..=px(44.)).contains(&bounds.size.height),
        "{bounds:?}"
    );
}

#[test]
fn tab_keeps_settings_controls_in_view() {
    let mut desk = Desk::open(Scene::Settings, SIZES[2]);
    let visible = |desk: &mut Desk, selector| {
        let row = desk.bounds(selector);
        assert!(
            row.top() >= crate::room::BAR && row.bottom() <= px(SIZES[2].1),
            "{selector} has focus outside the visible page: {row:?}"
        );
    };
    desk.reach("Configure");
    visible(&mut desk, "settings-automation");
    for _ in 0..32 {
        desk.keys("shift-tab");
        if desk.focused() == "Customize" {
            break;
        }
    }
    assert_eq!(desk.focused(), "Customize");
    visible(&mut desk, "settings-sound");
}

#[test]
fn settings_show_sound_and_automation_details_on_request() {
    let mut desk = Desk::open(Scene::Settings, SIZES[0]);
    assert!(desk.has("CheckBox", "Play sounds"));
    assert!(desk.labels("RadioButton").is_empty());
    assert!(!desk.has("Heading", "Your routing"));
    desk.keep("settings-main-1180");
    desk.resize(SIZES[2]);
    desk.choose("cmd-k", "Preferences");
    one_setting_row(desk.bounds("settings-sound"));
    desk.press("Customize");
    let volumes = desk.labels("RadioButton");
    assert_eq!(volumes.len(), 8);
    for channel in ["Interface", "Notifications"] {
        for level in ["Off", "Low", "Medium", "High"] {
            assert!(volumes.contains(&format!("{channel} sounds: {level}")));
        }
    }
    desk.keep("settings-sound-760");
    desk.press("Notifications sounds: Off");
    assert!(!desk.has("CheckBox", "Questions"));
    desk.press("Notifications sounds: Low");
    assert!(desk.has("CheckBox", "Questions"));
    desk.press("Questions");
    assert!(desk.act(|s, _| {
        s.prefs
            .audio
            .silenced
            .contains(&crate::audio::Cue::Question)
    }));
    desk.press("Hide options");
    assert!(desk.labels("RadioButton").is_empty());
    desk.press("Play sounds");
    assert!(!desk.has("Button", "Customize"));
    desk.press("Play sounds");
    assert!(desk.has("Button", "Customize"));
    desk.choose("cmd-k", "Agents");
    desk.press("Configure");
    assert!(desk.has("Heading", "Your routing"));
    let controls = desk.bounds("settings-automation");
    assert!(controls.top() >= crate::room::BAR && controls.bottom() < px(SIZES[2].1));
    desk.keep("settings-automation-760");
    desk.press("Add rule");
    desk.reach("atlas");
    desk.keep("settings-rule-760");
    desk.reach("Cancel");
    assert!(desk.bounds("rule-actions").bottom() <= px(SIZES[2].1));
    desk.keys("escape");
    desk.press("Hide controls");
    assert!(!desk.has("Heading", "Your routing"));
    desk.keys("escape");
    assert!(!desk.has("Heading", "Settings"));
}

#[test]
fn settings_keep_management_in_the_same_row_and_hide_device_details() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    desk.choose("cmd-k", "Members");
    let row = desk.bounds("my-member-row");
    let agent = desk.bounds("first-agent-row");
    one_setting_row(row);
    one_setting_row(agent);
    assert_eq!(row.left(), agent.left());
    assert_eq!(row.right(), agent.right());
    assert!(row.bottom() < desk.bounds("Agents").top());
    assert!(agent.top() > desk.bounds("Agents").bottom());
    let buttons = desk.labels("Button");
    for unwanted in [
        "Remove",
        "Revoke",
        "Make member",
        "Make admin",
        "Add a device",
    ] {
        assert!(!buttons.iter().any(|b| b == unwanted), "{buttons:?}");
    }
    assert!(desk.says("scout") && desk.says("atlas"));
    for label in [
        "On this Mac",
        "Motion",
        "Devices",
        "Alex’s Studio",
        "Will’s MacBook Pro",
    ] {
        assert!(!desk.says(label));
    }
    assert!(desk.labels("RadioButton").is_empty());
    assert!(!desk.has("Heading", "Your routing"));
    desk.keep("settings-people-760");
    // Tab may move the page to reach Alex. Activation itself must not move a row.
    desk.reach("Manage Alex");
    let row = desk.bounds("my-member-row");
    let agent = desk.bounds("first-agent-row");
    desk.activate();
    assert!(desk.has("Button", "Make member"));
    assert!(desk.has("Button", "Remove"));
    assert_eq!(row, desk.bounds("my-member-row"));
    assert_eq!(agent, desk.bounds("first-agent-row"));
    desk.keep("manage-member-760");
    desk.press("Remove");
    assert!(desk.has("Button", "Remove for good"));
    desk.keys("escape");
    assert!(!desk.has("Button", "Remove for good"));
    assert!(desk.has("Button", "Manage Alex"));

    desk.choose("cmd-k", "Account");
    desk.press("Save recovery file");
    one_setting_row(desk.bounds("settings-form"));
    desk.keep("recovery-760");
    desk.keys("escape");
    assert!(desk.has("Button", "Save recovery file"));
    desk.press("Rename");
    one_setting_row(desk.bounds("settings-form"));
    desk.keys("escape");
    assert!(desk.has("Heading", "Settings"));
}

pub(super) struct LocalAgents(pub Vec<(String, war_core::PublicIdentity)>);
impl gpui::Global for LocalAgents {}

/// A profile name is untrusted text. It must never size the action itself.
#[test]
fn long_agent_names_leave_the_right_edge_clickable() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    let agent = PrivateIdentity::ephemeral(ActorKind::Agent).unwrap();
    let label = format!("a-{}", "w".repeat(60));
    let profiles = LocalAgents(vec![(label.clone(), agent.public().clone())]);
    desk.app.update(|cx| cx.set_global(profiles));
    desk.choose("cmd-k", "Add agent");
    let click = |desk: &mut Desk, selector, inset: f32| {
        let row = desk.bounds(selector);
        one_setting_row(row);
        assert!(row.top() >= crate::room::BAR && row.bottom() <= px(SIZES[2].1));
        desk.hands.simulate_click(
            gpui::point(row.right() - px(inset), row.center().y),
            Modifiers::none(),
        );
        desk.hands.run_until_parked();
    };
    assert!(desk.has("Button", &format!("Add {label}")));
    desk.keep("add-long-profile");
    click(&mut desk, "local-profile", 22.);
    assert!(desk.has("Button", &format!("Manage {label} (You)")));
    click(&mut desk, "first-agent-row", 14.);
    assert!(desk.has("Button", "Copy reconnect prompt"));
    desk.keep("manage-long-agent");
    click(&mut desk, "first-agent-row", 28.);
    assert!(!desk.has("Button", "Revoke"));
    assert!(desk.act(|s, _| {
        s.state().identities[&agent.public().id]
            .revoked_at
            .is_none()
    }));
}

#[test]
fn add_local_agents_together_and_hide_keys_already_connected() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    let before = desk.act(|session, _| session.state().seq);
    let keys: Vec<_> = ["claude", "gemini", "codex"]
        .into_iter()
        .map(|name| {
            let key = PrivateIdentity::ephemeral(ActorKind::Agent).unwrap();
            (name.to_owned(), key.public().clone())
        })
        .collect();
    desk.app
        .update(|cx| cx.set_global(LocalAgents(keys.clone())));
    desk.choose("cmd-k", "Add agent");
    assert!(desk.has("Button", "Add Claude"));
    desk.press("Add all");
    desk.act(|session, _| {
        let state = session.state();
        assert_eq!(state.seq, before + keys.len() as i64);
        for (profile, key) in &keys {
            let saved = &state.identities[&key.id];
            assert_eq!(saved.label, war_client::agent_label(profile));
            assert_eq!(saved.member_id, session.me().member_id);
            assert_eq!(saved.kind, ActorKind::Agent);
            assert_eq!(saved.capabilities, Capability::all());
        }
    });
    desk.press("Add agent");
    assert!(!desk.has("Button", "Add all"));
    assert!(!desk.has("Button", "Add Claude"));
    assert!(desk.says("No other agent keys on this Mac."));
}

#[test]
fn copy_prompt_and_authorize_the_agents_public_identity() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    let before = desk.act(|session, _| session.state().seq);
    desk.choose("cmd-k", "Copy agent prompt");
    assert!(desk.has("Button", "Copy one-time prompt"));
    desk.press("Copy one-time prompt");
    let first = desk.clipboard();
    assert!(first.contains("--workspace=demo-workspace-research"));
    assert!(!first.contains("warid1.ed25519."));
    desk.choose("cmd-k", "Agents");
    desk.press("Copy agent prompt");
    assert_eq!(desk.clipboard(), first);
    desk.press("Copy one-time prompt");
    let again = desk.clipboard();
    assert_ne!(first, again);
    assert!(again.contains("--endpoint='wss://demo.invalid'"));
    assert!(again.contains("agent connect <<'WAR_ROOM_SETUP'"));
    let pass = war_identity::decode_agent_pass(
        again.lines().find(|s| s.starts_with("waragent1.")).unwrap(),
    )
    .unwrap();
    war_identity::verify_agent_pass(
        &pass,
        "demo-workspace-research",
        "demo.invalid",
        pass.grant.issued_at,
    )
    .unwrap();
    assert_eq!(pass.grant.capabilities, Capability::all());
    assert!(!again.contains("init --agent"));
    assert_eq!(before, desk.act(|session, _| session.state().seq));

    desk.press("Add agent");
    desk.press("Use public key");
    assert_eq!(desk.focused(), "Public identity");
    one_setting_row(desk.bounds("settings-form"));
    let agent = PrivateIdentity::ephemeral(ActorKind::Agent).unwrap();
    desk.paste(encode_identity(agent.public()));
    desk.keys("enter");
    assert_eq!(desk.focused(), "Agent name");
    desk.write("Relay");
    desk.keys("enter");
    desk.act(|session, _| {
        let state = session.state();
        let key = &state.identities[&agent.public().id];
        assert_eq!(key.label, "Relay");
        assert_eq!(key.member_id, session.me().member_id);
        assert_eq!(key.kind, ActorKind::Agent);
        assert_eq!(state.seq, before + 1);
    });
    desk.press("Manage Relay (You)");
    assert!(desk.has("Button", "Revoke"));
    assert!(desk.says("All agent permissions"));
    assert!(!desk.says("Agent authorized. Ask it to check its connection."));
    desk.keep("manage-agent-760");
    desk.press("Copy reconnect prompt");
    let reconnect = desk.clipboard();
    assert!(reconnect.contains("--workspace=demo-workspace-research"));
    assert!(reconnect.contains("--endpoint='wss://demo.invalid'"));
    assert!(reconnect.contains(&format!("agent resume --id={}", agent.public().id)));
    assert!(!reconnect.contains("init --agent"));
    assert!(!reconnect.contains("Relay"));
    desk.press("Copy reconnect prompt");
    assert_eq!(desk.clipboard(), reconnect);
    desk.press("Auto-wake…");
    desk.keep("wake-command-760");
    desk.press("Codex");
    assert_eq!(
        desk.clipboard(),
        format!(
            "war --workspace=demo-workspace-research --endpoint='wss://demo.invalid' agent wake --id={} codex",
            agent.public().id
        )
    );
    desk.press("Manage Relay (You)");
    assert_eq!(desk.act(|s, _| s.state().seq), before + 1);
    desk.press("Revoke");
    assert!(!desk.has("Button", "Copy reconnect prompt"));
    assert!(!desk.has("Button", "Auto-wake…"));
    desk.keep("confirm-revoke-760");
    desk.press("Revoke for good");
    desk.act(|session, _| {
        assert!(
            session.state().identities[&agent.public().id]
                .revoked_at
                .is_some()
        );
    });
    assert!(!desk.says("Relay"));
}

#[test]
fn invalid_settings_show_the_error_and_field_together_after_scrolling() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[2]);
    desk.choose("cmd-k", "Invite someone");
    desk.reach("Create invitation");
    desk.keys("cmd-up");
    assert!(desk.bounds("settings-form").top() > px(SIZES[2].1));
    desk.activate();
    let error = desk.bounds("settings-error");
    let form = desk.bounds("settings-form");
    assert!(error.top() >= crate::room::BAR && error.bottom() <= form.top());
    assert!(form.bottom() <= px(SIZES[2].1));
}

/// The invitation is for one key. Everyone else reads who can make one.
#[test]
fn an_admin_invites_and_a_member_learns_who_can() {
    let mut desk = Desk::open(Scene::Inbox, SIZES[0]);
    let guest = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
    desk.choose("cmd-k", "Invite someone");
    assert!(!desk.act(|session, _| session.has_unsent()));
    desk.write("Alex");
    assert!(desk.act(|session, _| session.has_unsent()));
    desk.keys("enter");
    assert_eq!(desk.labels("Alert").len(), 1);
    assert!(desk.bounds("settings-error").bottom() <= desk.bounds("settings-form").top());
    desk.keep("invite-error");
    assert_ne!(
        desk.labels("Alert"),
        [""],
        "a screen reader says what is wrong"
    );
    desk.keys("cmd-a");
    desk.paste(encode_identity(guest.public()));
    desk.keys("enter");
    assert!(desk.has("Status", "Invitation ready to copy."));
    assert!(!desk.act(|session, _| session.has_unsent()));
    one_setting_row(desk.bounds("pending-invitation"));
    assert_eq!(
        desk.labels("Button")
            .iter()
            .filter(|label| label.as_str() == "Copy invitation")
            .count(),
        1
    );
    desk.keep("pending-invitation-1180");
    desk.press("Copy invitation");
    let invitation = decode_invitation(&desk.clipboard()).unwrap().invitation;
    assert_eq!(
        (invitation.recipient_id, invitation.role),
        (guest.public().id.clone(), Role::Member)
    );

    // Alex stays an admin, so Will does not have to.
    desk.press("Manage Will");
    desk.press("Make member");
    assert!(!desk.has("Button", "Invite"));
    desk.keys("escape");
    desk.choose("cmd-k", "Invite someone");
    assert!(desk.has("Heading", "Members"));
    assert!(desk.has("Status", "Only an admin can invite people."));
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
        link_from: None,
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
