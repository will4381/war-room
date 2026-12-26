//! The view on its own, with real text and Metal and without a window, over the rules of the server.
//! `WAR_UI_SHOTS=<absolute directory>` keeps the pictures.

use std::{cell::RefCell, env, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use gpui::{
    AnyWindowHandle, Bounds, HeadlessAppContext, KeyUpEvent, Keystroke, Modifiers, TestAppContext,
    VisualTestContext,
};
use serde_json::Value;
use tokio::runtime::{Builder, Runtime};
use war_client::new_id;
use war_core::{
    ActorKind, Target,
    strategy::{
        Choice, DecisionDraft, Dependency, DiscoveryDraft, Evidence, FindingDraft, FollowUpDraft,
        InvestigationDraft, ObjectiveDraft, Source, TaskDraft,
    },
};
use war_identity::PrivateIdentity;
use war_motion::MotionPreference;

use super::*;
use crate::{demo::Server, layout_probe};

const SIZES: [(f32, f32); 3] = [(1180., 760.), (960., 640.), (760., 480.)];

/// Stands in for the room: its keys, and the space of its top line.
struct Host(Entity<Strategy>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        war_ui::root().child(
            div()
                .key_context("Room")
                .size_full()
                .pt(BAR)
                .child(self.0.clone()),
        )
    }
}

#[derive(Debug, PartialEq)]
enum Heard {
    Task(Id),
    Deploy(Id),
    Focus(Option<Id>),
}

struct Desk {
    hands: VisualTestContext,
    app: HeadlessAppContext,
    window: AnyWindowHandle,
    server: Server,
    session: Entity<Session>,
    view: Entity<Strategy>,
    heard: Rc<RefCell<Vec<Heard>>>,
    _network: Runtime,
}

impl Desk {
    fn open((width, height): (f32, f32), story: impl FnOnce(&Server)) -> Self {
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
        let key = Arc::new(PrivateIdentity::ephemeral(ActorKind::Human).unwrap());
        let server = Server::research(key.public());
        story(&server);
        app.update(|cx| {
            war_ui::init(cx);
            war_motion::set_preference(MotionPreference::Reduced, cx);
            crate::input::init(cx);
            crate::keys::init(cx);
            Session::share(session.clone(), cx);
            session.update(cx, |s, cx| s.start_demo(key, server.clone(), cx));
        });
        app.run_until_parked();
        let heard = Rc::<RefCell<Vec<Heard>>>::default();
        let made = Rc::<RefCell<Option<Entity<Strategy>>>>::default();
        let (shown, log, out) = (session.clone(), Rc::clone(&heard), made.clone());
        let window = app.open_window(size(px(width), px(height)), move |window, cx| {
            let view = cx.new(|cx| Strategy::new(shown, window, cx));
            window.focus(&view.focus_handle(cx), cx);
            cx.subscribe(&view, move |_, event, _| {
                log.borrow_mut().push(match event {
                    StrategyEvent::OpenTask(id) => Heard::Task(id.clone()),
                    StrategyEvent::Deploy(id) => Heard::Deploy(id.clone()),
                    StrategyEvent::Focus(id) => Heard::Focus(id.clone()),
                });
            })
            .detach();
            out.replace(Some(view.clone()));
            cx.new(|_| Host(view))
        });
        let window: AnyWindowHandle = window.unwrap().into();
        app.run_until_parked();
        let mut hands = TestAppContext::single();
        hands.app = app.app.clone();
        hands.background_executor = app.background_executor.clone();
        hands.foreground_executor = app.foreground_executor.clone();
        let mut hands = VisualTestContext::from_window(window, &hands);
        hands.simulate_accessibility_activation();
        let view = made.take().unwrap();
        Self {
            hands,
            app,
            window,
            server,
            session,
            view,
            heard,
            _network: network,
        }
    }

    fn keys(&mut self, keys: &str) {
        self.hands.simulate_keystrokes(keys);
    }

    fn board(&self) -> Board {
        self.server.state().strategy.clone()
    }

    fn nodes(&mut self) -> Vec<(String, String, bool, bool)> {
        let tree = self
            .hands
            .update(|window, _| window.debug_a11y_tree_json())
            .unwrap();
        let mut tree: Value = serde_json::from_str(&tree).unwrap();
        let focus = tree["gpui_focus"].take();
        let nodes = tree["nodes"].as_object().unwrap().iter();
        nodes
            .map(|(id, node)| {
                let text = |key: &str| node["aria"][key].as_str().unwrap_or_default().to_owned();
                let selected = node["aria"]["selected"] == true;
                (text("role"), text("label"), selected, focus == **id)
            })
            .collect()
    }

    fn has(&mut self, role: &str, label: &str) -> bool {
        self.nodes()
            .iter()
            .any(|(r, l, ..)| r == role && l == label)
    }

    fn selected(&mut self) -> Vec<String> {
        let nodes = self.nodes().into_iter();
        nodes
            .filter(|n| n.0 == "ListItem" && n.2)
            .map(|n| n.1)
            .collect()
    }

    /// Walks to a control with Tab, as somebody without a mouse does, and presses it.
    fn press(&mut self, label: &str) {
        let mut met = vec![];
        for _ in 0..120 {
            self.hands.update(|window, cx| window.focus_next(cx));
            self.hands.run_until_parked();
            let focused = self.nodes().into_iter().find(|n| n.3).map(|n| n.1);
            if focused.as_deref() == Some(label) {
                self.keys("enter");
                // GPUI presses a button when the key goes up.
                self.hands.simulate_event(KeyUpEvent {
                    keystroke: Keystroke::parse("enter").unwrap(),
                });
                self.hands.run_until_parked();
                return;
            }
            met.extend(focused);
        }
        panic!("Tab does not lead to {label:?}, only to {met:?}");
    }

    fn write(&mut self, text: &str) {
        self.hands.simulate_input(text);
    }

    fn send(&mut self) {
        self.hands.simulate_modifiers_change(Modifiers::command());
        self.keys("cmd-enter");
        self.hands.simulate_modifiers_change(Modifiers::none());
        self.hands.run_until_parked();
    }

    fn show(&mut self, id: &Id) {
        let (view, id) = (self.view.clone(), id.clone());
        self.app
            .update(|cx| view.update(cx, |view, cx| view.select_record(id, cx)));
        self.app.run_until_parked();
    }

    fn bounds(&mut self, name: &'static str) -> Bounds<Pixels> {
        layout_probe::bounds(&mut self.hands, name).unwrap_or_else(|| panic!("{name} is missing"))
    }

    fn frames(&mut self, count: usize) {
        for _ in 0..count {
            self.app.advance_clock(Duration::from_millis(16));
            self.app
                .update_window(self.window, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap();
            self.app.run_until_parked();
        }
    }

    fn keep(&mut self, name: &str) {
        let picture = self
            .app
            .capture_screenshot(self.window)
            .expect("Metal draws");
        // More than the background.
        let first = *picture.get_pixel(0, 0);
        assert!(picture.pixels().any(|p| *p != first), "{name} is empty");
        if let Some(directory) = env::var_os("WAR_UI_SHOTS") {
            picture
                .save(PathBuf::from(directory).join(format!("strategy-{name}.png")))
                .unwrap();
        }
    }
}

fn act(server: &Server, action: Action) -> Id {
    let id = new_id();
    let what = format!("{action:?}");
    let done = server.command(id.clone(), Command::Strategy(Box::new(action)));
    done.unwrap_or_else(|e| panic!("{what}: {e}"));
    id
}

fn text<const N: usize>(texts: [&str; N]) -> Vec<String> {
    texts.map(Into::into).into()
}

fn after(ids: &[&Id]) -> Vec<Dependency> {
    let on = |id: &&Id| Dependency {
        on: Node::Objective((*id).clone()),
        optional: false,
    };
    ids.iter().map(on).collect()
}

fn from_web(summary: &str) -> Evidence {
    Evidence {
        summary: summary.into(),
        source: Some(Source::Url("https://example.com/report".into())),
    }
}

fn prove(server: &Server, objective_id: &Id, criterion: u32) {
    act(
        server,
        Action::ProveCriterion {
            objective_id: objective_id.clone(),
            criterion,
            evidence: vec![from_web("Measured on five samples, all within 4%.")],
            note: String::new(),
        },
    );
}

fn member(state: &State, name: &str) -> Id {
    state
        .members
        .values()
        .find(|m| m.name == name)
        .unwrap()
        .id
        .clone()
}

fn by_title(server: &Server, title: &str) -> Id {
    let board = server.state().strategy.clone();
    let objective = board.objectives.values().find(|o| o.title == title);
    let discovery = board.discoveries.values().find(|d| d.title == title);
    let decision = board.decisions.values().find(|d| d.title == title);
    let investigation = board.investigations.values().find(|i| i.title == title);
    objective
        .map(|o| &o.id)
        .or(discovery.map(|d| &d.id))
        .or(decision.map(|d| &d.id))
        .or(investigation.map(|i| &i.id))
        .unwrap_or_else(|| panic!("{title:?} is not on the board"))
        .clone()
}

const DONE: &str = "Know the force people expect";
const WORK: &str = "A hinge that survives daily use";
const BLOCKED: &str = "A supplier who can deliver in March";
const LOCKED: &str = "Fifty units with pilot customers";
const PROPOSED: &str = "Packaging without plastic";
const PART: &str = "A rig that opens it ten thousand times";
const FOUND: &str = "The softer spring fails below freezing";
const SEALED: &str = "Which spring goes into the pilot?";
const AGREED: &str = "Test at -10 °C before ordering";
const ASKED: &str = "Is the cold failure real?";

/// Everything that an objective, a finding and a decision can be, told through the same commands as anywhere else.
fn story(server: &Server) {
    let state = server.state();
    let (will, alex) = (member(&state, "Will"), member(&state, "Alex"));
    let objective = |title: &str, outcome: &str, criteria: Vec<String>, depends_on, propose| {
        act(
            server,
            Action::CreateObjective(ObjectiveDraft {
                title: title.into(),
                outcome: outcome.into(),
                criteria,
                depends_on,
                propose,
                ..ObjectiveDraft::default()
            }),
        )
    };
    let force = objective(
        DONE,
        "We know how hard people press, and what they call *too stiff*.",
        text(["Twenty people tried three springs"]),
        vec![],
        false,
    );
    prove(server, &force, 1);
    act(
        server,
        Action::CompleteObjective {
            objective_id: force.clone(),
            note: "1.4 N, give or take.".into(),
        },
    );
    let hinge = objective(
        WORK,
        "The hinge opens and closes for two years without play, noise or a broken spring.",
        text([
            "No measurable play after 10,000 cycles",
            "Quieter than 35 dB at arm's length",
            "Works from -10 to 45 °C",
        ]),
        after(&[&force]),
        false,
    );
    prove(server, &hinge, 1);
    let supplier = objective(
        BLOCKED,
        "One supplier has confirmed price, quantity and date in writing.",
        text(["A signed offer for 200 springs"]),
        vec![],
        false,
    );
    act(
        server,
        Action::ReportBlocker {
            objective_id: supplier.clone(),
            task_id: None,
            note: "Both suppliers wait for our tolerance. See #1.".into(),
        },
    );
    let pilot = objective(
        LOCKED,
        "Fifty units are in use, and we hear about every failure within a day.",
        text([
            "Fifty units delivered",
            "A weekly report from every customer",
        ]),
        after(&[&hinge, &supplier]),
        false,
    );
    act(
        server,
        Action::AddDependency {
            of: Node::Objective(pilot.clone()),
            on: Node::Objective(force.clone()),
            optional: true,
        },
    );
    objective(
        PROPOSED,
        "The box has no plastic and survives a drop from one meter.",
        text(["Ten boxes dropped, none broken"]),
        after(&[&supplier]),
        true,
    );
    act(
        server,
        Action::CreateObjective(ObjectiveDraft {
            title: PART.into(),
            outcome: "The rig runs overnight without anybody near it.".into(),
            criteria: text([
                "Runs for eight hours",
                "Stops by itself when something breaks",
            ]),
            parent: Some(hinge.clone()),
            ..ObjectiveDraft::default()
        }),
    );
    let task = |title: &str, role: &str, depends_on, assignee| {
        act(
            server,
            Action::AddTask {
                task: TaskDraft {
                    title: title.into(),
                    objective_id: Some(hinge.clone()),
                    role: role.into(),
                    depends_on,
                    assignee,
                    ..TaskDraft::default()
                },
            },
        )
    };
    let cold = task(
        "Run 200 cycles at -10 °C",
        "Owns the cold test",
        vec![],
        None,
    );
    let wait = Dependency {
        on: Node::Task(cold),
        optional: false,
    };
    task(
        "Write up what breaks first",
        "",
        vec![wait],
        Some(Target::member(&alex)),
    );
    task("Measure the noise", "", vec![], Some(Target::member(&will)));
    // Somebody works on it right now, in the demo workspace.
    if let Some(task_id) = server.presence().into_iter().find_map(|p| p.task_id) {
        server
            .command(
                new_id(),
                Command::Strategy(Box::new(Action::LinkTask {
                    task_id,
                    objective_id: Some(hinge.clone()),
                    optional: true,
                    role: String::new(),
                })),
            )
            .ok();
    }

    let discovery = act(
        server,
        Action::RecordDiscovery(DiscoveryDraft {
            kind: DiscoveryKind::Threat,
            title: FOUND.into(),
            detail: "Two of five softer springs cracked within 40 cycles at -12 °C.".into(),
            evidence: vec![from_web("Photos of both cracks")],
            confidence: Level::Medium,
            uncertainty: "Both came from the same batch.".into(),
            impact: Level::High,
            impact_detail: "Pilot customers in the north would notice in January.".into(),
            next_action: "Repeat the test with a second batch".into(),
            project_id: None,
            objective_id: Some(hinge.clone()),
        }),
    );
    for (kind, title, impact) in [
        (
            DiscoveryKind::Opportunity,
            "The rig could test door closers, too",
            Level::Low,
        ),
        (
            DiscoveryKind::Unknown,
            "Nobody knows how loud the old hinge was",
            Level::Medium,
        ),
    ] {
        act(
            server,
            Action::RecordDiscovery(DiscoveryDraft {
                kind,
                title: title.into(),
                detail: String::new(),
                evidence: vec![],
                confidence: Level::Low,
                uncertainty: String::new(),
                impact,
                impact_detail: String::new(),
                next_action: String::new(),
                project_id: None,
                objective_id: None,
            }),
        );
    }
    act(
        server,
        Action::OpenInvestigation(InvestigationDraft {
            title: ASKED.into(),
            question: "Did the cold crack the springs, or was the batch bad?".into(),
            participants: vec![Target::member(&will), Target::member(&alex)],
            concealed: true,
            objective_id: Some(hinge.clone()),
            discovery_id: Some(discovery),
            ..InvestigationDraft::default()
        }),
    );
    let choice = |title: &str, detail: &str, pro: &str, con: &str| Choice {
        title: title.into(),
        detail: detail.into(),
        pros: text([pro]),
        cons: text([con]),
        evidence: vec![],
    };
    act(
        server,
        Action::ProposeDecision(DecisionDraft {
            title: SEALED.into(),
            context: "Tooling needs an answer by Friday.".into(),
            options: vec![
                choice(
                    "1.2 N",
                    "The softer one.",
                    "Feels light",
                    "Cracks in the cold",
                ),
                choice(
                    "1.6 N",
                    "The one that clicks.",
                    "Survived every test",
                    "Some call it stiff",
                ),
            ],
            objective_ids: vec![hinge.clone()],
            parties: vec![will.clone(), alex],
            sealed: true,
            ..DecisionDraft::default()
        }),
    );
    let agreed = act(
        server,
        Action::ProposeDecision(DecisionDraft {
            title: AGREED.into(),
            options: vec![choice(
                "Yes",
                "",
                "We learn it before we pay",
                "Costs a week",
            )],
            objective_ids: vec![hinge],
            parties: vec![will],
            follow_ups: vec![FollowUpDraft {
                task: TaskDraft {
                    title: "Book the cold chamber".into(),
                    ..TaskDraft::default()
                },
                option: Some(1),
            }],
            ..DecisionDraft::default()
        }),
    );
    act(
        server,
        Action::Vote {
            decision_id: agreed,
            option: Some(1),
            reason: "A week is cheaper than a recall.".into(),
        },
    );
}

#[test]
fn every_record_is_drawn_in_three_sizes() {
    for (width, height) in SIZES {
        let mut desk = Desk::open((width, height), story);
        let name = |what: &str| format!("{what}-{width}");
        desk.keep(&name("graph"));
        for (title, what) in [
            (WORK, "objective"),
            (LOCKED, "locked"),
            (BLOCKED, "blocked"),
            (FOUND, "discovery"),
            (ASKED, "investigation"),
            (SEALED, "decision"),
            (AGREED, "agreed"),
        ] {
            let id = by_title(&desk.server, title);
            desk.show(&id);
            assert!(desk.has("Heading", title), "{title}");
            assert_eq!(desk.selected().len(), 1, "{title}");
            desk.keep(&name(what));
        }
        for (role, label, ..) in desk.nodes() {
            let control = ["Button", "Tab", "TextInput", "Link"].contains(&role.as_str());
            assert!(!control || !label.is_empty(), "a {role} has no name");
        }
    }
}

#[test]
fn the_panel_never_covers_the_selected_objective() {
    for wide in SIZES {
        let mut desk = Desk::open(wide, story);
        for id in desk.board().objectives.into_keys() {
            desk.show(&id);
            desk.frames(2);
            let panel = desk.bounds("strategy-panel");
            assert_eq!(panel.right(), px(wide.0));
            assert!(panel.size.width >= px(348.));
            let (at, offset, field) = desk.view.read_with(&desk.app, |view, _| {
                (
                    view.plan.at(&id).unwrap(),
                    view.canvas.offset(),
                    view.canvas.bounds(),
                )
            });
            let node = Bounds::new(field.origin + offset + at, NODE);
            assert!(
                node.left() >= field.left() && node.right() <= panel.left(),
                "{node:?}"
            );
            assert!(
                node.top() >= field.top() && node.bottom() <= field.bottom(),
                "{node:?}"
            );
        }
        desk.keys("escape");
        assert!(desk.selected().is_empty());
    }
}

#[test]
fn keys_walk_the_graph_and_tell_who_looks_at_what() {
    let mut desk = Desk::open(SIZES[0], story);
    let [done, work, locked] = [DONE, WORK, LOCKED].map(|t| by_title(&desk.server, t));
    desk.show(&done);
    desk.keys("right");
    let focus = |id: &Id| Heard::Focus(Some(id.clone()));
    assert_eq!(*desk.heard.borrow().last().unwrap(), focus(&work));
    desk.keys("right right");
    let now = desk
        .heard
        .borrow()
        .last()
        .map(|h| format!("{h:?}"))
        .unwrap();
    assert!(now.contains("Some"), "{now}");
    desk.show(&locked);
    desk.keys("left");
    assert_ne!(*desk.heard.borrow().last().unwrap(), focus(&locked));
    // Into the document, out of it, and out of the selection.
    desk.keys("enter down escape");
    assert_eq!(desk.selected().len(), 1);
    desk.keys("escape");
    assert_eq!(*desk.heard.borrow().last().unwrap(), Heard::Focus(None));

    // Another tab is another place.
    desk.show(&work);
    desk.press("Decisions, 1 for you");
    assert_eq!(*desk.heard.borrow().last().unwrap(), Heard::Focus(None));
    desk.keys("down");
    assert!(desk.selected()[0].contains(AGREED), "{:?}", desk.selected());
}

#[test]
fn work_is_opened_and_deployed_only_by_the_room() {
    let mut desk = Desk::open(SIZES[0], story);
    let work = by_title(&desk.server, WORK);
    desk.show(&work);
    let state = desk.server.state();
    let cold = state
        .tasks
        .values()
        .find(|t| t.title.starts_with("Run 200"))
        .unwrap()
        .clone();
    let seq = state.seq;
    desk.press("Assign agent…");
    let heard = desk.heard.borrow_mut().pop().unwrap();
    assert!(matches!(heard, Heard::Deploy(_)));
    desk.press(&format!("#{} {}. Ready", cold.number, cold.title));
    assert_eq!(desk.heard.borrow_mut().pop(), Some(Heard::Task(cold.id)));
    assert_eq!(desk.server.state().seq, seq, "neither changes anything");
}

#[test]
fn a_criterion_needs_a_source_and_the_last_one_lets_a_person_complete() {
    let mut desk = Desk::open(SIZES[0], |server| {
        let first = act(
            server,
            Action::CreateObjective(ObjectiveDraft {
                title: "First".into(),
                outcome: "It is there.".into(),
                criteria: text(["Seen by two people"]),
                ..ObjectiveDraft::default()
            }),
        );
        act(
            server,
            Action::CreateObjective(ObjectiveDraft {
                title: "Second".into(),
                outcome: "It follows.".into(),
                criteria: text(["Seen"]),
                depends_on: after(&[&first]),
                ..ObjectiveDraft::default()
            }),
        );
    });
    let [first, second] = ["First", "Second"].map(|t| by_title(&desk.server, t));
    desk.show(&first);
    assert!(!desk.has("Button", "Complete"));
    desk.press("Add evidence");
    desk.write("Alex and Will saw it");
    desk.send();
    assert!(desk.has("Alert", "Say where others can check it."));
    // What is written survives a look somewhere else.
    desk.show(&second);
    desk.show(&first);
    desk.press("Add evidence");
    desk.keys("tab");
    desk.hands.update(|window, cx| window.focus_next(cx));
    desk.write("https://example.com/log");
    desk.send();
    let met = desk.board().objectives[&first].criteria[0].clone();
    assert_eq!(met.evidence[0].summary, "Alex and Will saw it");

    let stage = |desk: &Desk, id: &Id| {
        let id = id.clone();
        desk.view
            .read_with(&desk.app, move |view, _| view.standing[&id].stage)
    };
    assert_eq!(
        (stage(&desk, &first), stage(&desk, &second)),
        (Stage::Ready, Stage::Locked)
    );
    desk.press("Complete");
    assert_eq!(
        (stage(&desk, &first), stage(&desk, &second)),
        (Stage::Done, Stage::Active)
    );
    // It was completed before these eyes, so it lights up. What was done before does not.
    assert!(
        desk.view
            .read_with(&desk.app, |view, _| view.finished.contains(&first))
    );
}

#[test]
fn only_the_pressed_line_asks_again() {
    let mut desk = Desk::open(SIZES[0], |server| {
        story(server);
        prove(server, &by_title(server, WORK), 2);
    });
    let work = by_title(&desk.server, WORK);
    desk.show(&work);
    desk.press("Take back");
    let count = |desk: &mut Desk, label: &str| {
        desk.nodes()
            .iter()
            .filter(|n| n.0 == "Button" && n.1 == label)
            .count()
    };
    assert_eq!(count(&mut desk, "Take back evidence"), 1);
    assert_eq!(count(&mut desk, "Take back"), 1);
    desk.press("Take back evidence");
    let met = desk.board().objectives[&work]
        .criteria
        .iter()
        .filter(|c| c.met.is_some())
        .count();
    assert_eq!(met, 1);
}

#[test]
fn a_finding_becomes_work_only_when_a_person_says_so() {
    let mut desk = Desk::open(SIZES[1], story);
    let found = by_title(&desk.server, FOUND);
    desk.show(&found);
    desk.press("Discuss");
    assert_eq!(
        desk.board().discoveries[&found].disposition,
        Disposition::Discussing
    );
    let tasks = desk.server.state().tasks.len();
    desk.press("Create task");
    assert_eq!(
        desk.server.state().tasks.len(),
        tasks,
        "the form comes first"
    );
    desk.keep("to-task");
    desk.send();
    let state = desk.server.state();
    let Some(Node::Task(task)) = &state.strategy.discoveries[&found].became else {
        panic!("it became a task");
    };
    assert_eq!(
        state.tasks[task].title,
        "Repeat the test with a second batch"
    );
    assert_eq!(state.tasks[task].assignee, None);
    assert!(!desk.has("Button", "Create task"));
}

#[test]
fn a_finding_can_become_an_objective_on_the_same_writing_page() {
    let mut desk = Desk::open(SIZES[2], story);
    let found = by_title(&desk.server, FOUND);
    desk.show(&found);
    desk.press("Create objective");
    let sheet = desk.bounds("sheet");
    for field in ["compose-title", "objective-outcome", "compose-body"] {
        let bounds = desk.bounds(field);
        assert_eq!(bounds.left(), sheet.left());
        assert_eq!(bounds.right(), sheet.right());
    }
    desk.keys("enter");
    desk.write("The shutter works in the cold.");
    desk.hands.update(|window, cx| window.focus_next(cx));
    desk.write("Pass all ten cold starts");
    desk.keep("finding-objective");
    desk.send();
    let board = desk.board();
    let Some(Node::Objective(id)) = &board.discoveries[&found].became else {
        panic!("the new objective is linked to the finding");
    };
    let objective = &board.objectives[id];
    assert_eq!(objective.title, FOUND);
    assert_eq!(objective.outcome, "The shutter works in the cold.");
    assert_eq!(objective.criteria.len(), 1);
}

#[test]
fn a_named_person_votes_and_sealed_answers_stay_sealed() {
    let mut desk = Desk::open(SIZES[1], story);
    let sealed = by_title(&desk.server, SEALED);
    desk.show(&sealed);
    desk.press("Choose");
    desk.keep("vote");
    desk.send();
    assert!(desk.has("Alert", "Reason is empty."));
    desk.write("The secret reason");
    desk.send();
    let d = desk.board().decisions[&sealed].clone();
    assert!(d.is_hidden() && d.responded.len() == 1);
    assert!(desk.has("ListItem", "You: Voted privately"));
    assert!(desk.has("ListItem", "Alex: Waiting"));
    assert!(
        !desk.has("Button", "Comment"),
        "a remark could give it away"
    );
    let told = format!("{:?}", desk.nodes());
    assert!(!told.contains("secret reason"), "{told}");
    // Nor does the next form remember it once it was sent.
    desk.press("Choose");
    let form = desk.view.read_with(&desk.app, |view, cx| {
        view.form.as_ref().unwrap().text(0, cx)
    });
    assert_eq!(form, "");
    desk.keys("escape");

    // The follow-up of another decision takes two clicks, and the second one says what it does.
    let agreed = by_title(&desk.server, AGREED);
    desk.show(&agreed);
    let tasks = desk.server.state().tasks.len();
    desk.press("Approve…");
    assert_eq!(desk.server.state().tasks.len(), tasks);
    desk.press("Create task as Will");
    assert_eq!(desk.server.state().tasks.len(), tasks + 1);
    let d = desk.board().decisions[&agreed].clone();
    assert!(d.follow_ups[0].approved.as_ref().unwrap().by.is_human());
    assert!(!desk.has("Button", "Approve…"));
}

#[test]
fn concealed_findings_only_show_who_is_done() {
    let mut desk = Desk::open(SIZES[1], story);
    let asked = by_title(&desk.server, ASKED);
    desk.show(&asked);
    desk.press("Submit finding");
    desk.write("Bad batch, I think");
    desk.keep("finding");
    desk.send();
    assert_eq!(desk.board().investigations[&asked].submitted.len(), 1);
    assert!(desk.has("ListItem", "You: Submitted privately"));
    assert!(desk.has("Button", "Replace finding"));

    // If a server ever sent one too early, it would still not be drawn.
    let state = desk.server.state();
    let mut leaked = state.strategy.investigations[&asked].clone();
    let by = desk.session.read_with(&desk.app, |s, _| s.me().clone());
    leaked.findings = vec![strategy::Finding {
        by,
        at: 0,
        content: FindingDraft {
            conclusion: "Leaked".into(),
            ..FindingDraft::default()
        },
    }];
    let view = desk.view.clone();
    desk.app.update(|cx| {
        view.update(cx, |view, cx| {
            let session = view.session.read(cx);
            view.texts.borrow_mut().clear();
            let _ = view.investigation(session, &state, &leaked, cx);
            assert!(!view.texts.borrow().contains_key("Leaked"));
        })
    });
}

#[test]
fn the_first_objective_is_written_and_shown() {
    let mut desk = Desk::open(SIZES[2], |_| ());
    desk.keep("empty");
    desk.press("Create objective");
    desk.write("Ship it");
    desk.keys("enter");
    desk.write("People use it.");
    desk.send();
    assert!(desk.has("Alert", "Add at least one criterion."));
    desk.hands.update(|window, cx| window.focus_next(cx));
    desk.write("Ten people used it twice");
    desk.keep("new-objective");
    desk.send();
    let board = desk.board();
    let made = board.objectives.values().next().expect("it was created");
    assert_eq!((made.title.as_str(), made.criteria.len()), ("Ship it", 1));
    assert_eq!(
        *desk.heard.borrow().last().unwrap(),
        Heard::Focus(Some(made.id.clone()))
    );

    // The next one can follow it.
    desk.press("New objective");
    desk.write("Ship it again");
    desk.keys("enter");
    desk.write("More people use it.");
    desk.hands.update(|window, cx| window.focus_next(cx));
    desk.write("A hundred");
    desk.press("After O1");
    desk.keep("related-objective");
    desk.press("Create objective");
    let next = by_title(&desk.server, "Ship it again");
    let next = &desk.board().objectives[&next];
    assert_eq!(next.depends_on, after(&[&made.id]));
    desk.press("Show as a list");
    desk.keep("list");
    assert_eq!(desk.selected().len(), 1);
}

#[test]
fn motion_ends_and_an_idle_view_asks_for_no_frames() {
    let mut desk = Desk::open(SIZES[1], story);
    desk.app
        .update(|cx| war_motion::set_preference(MotionPreference::Full, cx));
    desk.app.run_until_parked();
    let work = by_title(&desk.server, WORK);
    let idle = |desk: &mut Desk| {
        (0..200).position(|_| {
            desk.app.advance_clock(Duration::from_millis(16));
            let asked = desk
                .app
                .update_window(desk.window, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap();
            desk.app.run_until_parked();
            asked == 0
        })
    };
    assert!(idle(&mut desk).is_some());
    desk.show(&work);
    let took = idle(&mut desk).expect("the panel comes to rest");
    assert!(took > 3 && took < 90, "{took} frames");
}

#[test]
fn deploying_an_investigator_requires_confirmation_and_links_the_task() {
    use war_core::ops;
    let mut desk = Desk::open(SIZES[2], |server| {
        let state = server.state();
        let atlas = state
            .identities
            .values()
            .find(|k| k.label == "atlas")
            .unwrap();
        let operator = atlas.public.id.clone();
        server
            .command(
                new_id(),
                Command::Ops(Box::new(ops::Action::ConfigureOperator {
                    operator: operator.clone(),
                    settings: ops::Settings {
                        enabled: true,
                        ..Default::default()
                    },
                })),
            )
            .unwrap();
        act(
            server,
            Action::OpenInvestigation(InvestigationDraft {
                title: ASKED.into(),
                question: "What failed in the first batch?".into(),
                participants: vec![
                    Target {
                        member_id: atlas.member_id.clone(),
                        identity_id: Some(operator),
                    },
                    Target::member(member(&state, "Alex")),
                ],
                concealed: true,
                ..Default::default()
            }),
        );
    });
    let id = by_title(&desk.server, ASKED);
    desk.show(&id);
    let tasks = desk.server.state().tasks.len();
    assert!(desk.bounds("investigator-offer").size.height <= px(48.));
    desk.press("Assign agent…");
    assert!(desk.bounds("investigator-offer").size.height <= px(48.));
    desk.keep("investigation-confirm");
    assert_eq!(desk.server.state().tasks.len(), tasks);
    desk.press("Queue task");
    let after = desk.server.state();
    assert_eq!(after.tasks.len(), tasks + 1);
    let run = after.ops.runs.values().next().unwrap();
    let task = &after.tasks[&run.task_id];
    assert_eq!(run.status, ops::RunStatus::Queued);
    assert!(!desk.has("Button", "Assign agent…"));
    desk.keep("investigation-assigned");
    desk.press(&format!("#{}", task.number));
    assert!(desk.heard.borrow().contains(&Heard::Task(task.id.clone())));
}
