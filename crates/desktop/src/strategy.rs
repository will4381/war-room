//! What the work is for: objectives and what unlocks what, what people and agents found out, and what the named people
//! decide. Everything here reads the live state and goes through `Command::Strategy`. Nothing starts by itself.

mod form;
mod graph;
mod inspector;
mod path;
#[cfg(all(test, feature = "demo"))]
mod tests;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};

use gpui::{
    AnyElement, App, ClickEvent, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Hsla, KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    Point, ScrollHandle, ScrollStrategy, SharedString, Stateful, UniformListScrollHandle, Window,
    actions, canvas, div, point, prelude::*, px, size, uniform_list,
};
use war_core::{
    Actor, Change, Command, Id, Role, State, TaskStatus,
    strategy::{
        self, Action, Board, Decision, DecisionStatus, Discovery, DiscoveryKind, Disposition, Gate,
        Investigation, InvestigationStatus, Level, Node, Objective, ObjectiveStatus, Progress,
        Record, WaitingKind,
    },
};
use war_motion::{AnimationExt, settle, sweep};
use war_ui::{
    Button, Icon, IconButton, RADIUS, Status, Type, color, icon, row, separator_vertical, status,
    text_tab, tooltip,
};

use crate::{
    keys::{Back, Down, End, Home, Open, PageDown, PageUp, Up},
    layout_probe::LayoutProbe,
    look::one_line,
    palette::{Item, Palette},
    portraits::Face,
    reader::Reader,
    room::BAR,
    session::{Notice, Session, SessionEvent},
    time,
};
use form::{Form, Kind as FormKind};
use graph::{NODE, Plan, Way};

actions!(strategy, [Previous, Next]);

/// Call it once, after `keys::init`. The deeper context wins over the keys of the room.
pub fn init(cx: &mut App) {
    const KEYS: Option<&str> = Some("Strategy && !Input");
    cx.bind_keys([
        KeyBinding::new("left", Previous, KEYS),
        KeyBinding::new("right", Next, KEYS),
    ]);
}

pub enum StrategyEvent {
    OpenTask(Id),
    Prerequisites(Id),
    Tasks(Id),
    NewTask {
        objective_id: Id,
        after: Option<Id>,
    },
    /// Asks for a runner for this task. Nothing is committed yet.
    Deploy(Id),
    /// The objective that this person looks at now.
    Focus(Option<Id>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Objectives,
    Intelligence,
    Decisions,
}

/// One record of the board.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum About {
    Objective(Id),
    Discovery(Id),
    Investigation(Id),
    Decision(Id),
}

impl About {
    fn tab(&self) -> Tab {
        match self {
            Self::Objective(_) => Tab::Objectives,
            Self::Discovery(_) | Self::Investigation(_) => Tab::Intelligence,
            Self::Decision(_) => Tab::Decisions,
        }
    }
    fn id(&self) -> &Id {
        match self {
            Self::Objective(id)
            | Self::Discovery(id)
            | Self::Investigation(id)
            | Self::Decision(id) => id,
        }
    }
    fn exists(&self, board: &Board) -> bool {
        match self {
            Self::Objective(id) => board.objectives.contains_key(id),
            Self::Discovery(id) => board.discoveries.contains_key(id),
            Self::Investigation(id) => board.investigations.contains_key(id),
            Self::Decision(id) => board.decisions.contains_key(id),
        }
    }
}

/// How an objective stands. It adds what holds it up to `ObjectiveStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Proposed,
    /// Waits for something in the plan.
    Locked,
    /// Somebody reported a blocker.
    Blocked,
    Active,
    /// Everything is proven. A person can complete it.
    Ready,
    Done,
    Abandoned,
}

impl Stage {
    fn mark(self) -> Status {
        match self {
            Self::Proposed | Self::Abandoned => Status::Idle,
            Self::Locked => Status::Queued,
            Self::Blocked => Status::Blocked,
            Self::Active => Status::Working,
            Self::Ready => Status::Review,
            Self::Done => Status::Done,
        }
    }
    fn word(self) -> &'static str {
        match self {
            Self::Proposed => "Proposed",
            Self::Locked => "Waiting",
            Self::Blocked => "Blocked",
            Self::Active => "Active",
            Self::Ready => "Ready to complete",
            Self::Done => "Completed",
            Self::Abandoned => "Abandoned",
        }
    }
}

struct Standing {
    stage: Stage,
    progress: Progress,
}

impl Standing {
    fn of(board: &Board, o: &Objective, status: strategy::Status) -> Self {
        let progress = strategy::progress(board, o, status);
        let blocked = |g: &Gate| matches!(g, Gate::Blocked { .. });
        let stage = match o.status {
            ObjectiveStatus::Proposed => Stage::Proposed,
            ObjectiveStatus::Completed => Stage::Done,
            ObjectiveStatus::Abandoned => Stage::Abandoned,
            ObjectiveStatus::Active if progress.gates.iter().any(blocked) => Stage::Blocked,
            ObjectiveStatus::Active if !progress.gates.is_empty() => Stage::Locked,
            ObjectiveStatus::Active if progress.missing.is_empty() => Stage::Ready,
            ObjectiveStatus::Active => Stage::Active,
        };
        Self { stage, progress }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Row {
    Head(&'static str),
    Item(About),
}

impl Row {
    fn about(&self) -> Option<&About> {
        match self {
            Self::Head(_) => None,
            Self::Item(about) => Some(about),
        }
    }
}

/// Headings have the same height, so that the list only draws what is on screen.
const ROW: f32 = 52.;
/// The document beside a list needs this much. It is what the room keeps, too.
const DOCUMENT_MIN: f32 = 400.;
const LIST_MIN: f32 = 300.;
const STEP: Pixels = px(64.);

/// A press on the empty part of the graph, or on a node, that may become a drag.
struct Drag {
    from: Point<Pixels>,
    offset: Point<Pixels>,
}

pub struct Strategy {
    session: Entity<Session>,
    focus: FocusHandle,
    tab: Tab,
    selected: [Option<About>; 3],
    /// Shows the objectives as rows instead of the graph.
    listed: bool,
    /// The task in focus is independent of the outcome being explored.
    cursor: Option<Id>,
    hovered: Option<Id>,
    details: bool,
    /// Follow the next available step until the user chooses a specific one.
    follow: bool,
    requests: crate::lists::Requests,
    /// Action eligibility runs the core rules. Recompute on selection or state
    /// changes, never on a portrait or transition frame.
    step_summary: Option<(bool, String)>,

    standing: BTreeMap<Id, Standing>,
    plan: Plan,
    /// What `plan` was made from.
    planned: graph::Topology,
    rows: Vec<Row>,
    /// What needs this person, by tab.
    waiting: [usize; 3],
    /// Changed while this view was open.
    live: HashSet<Id>,
    /// Completed while this view was open.
    finished: HashSet<Id>,
    /// Others who have an objective open.
    watching: Vec<(Id, Actor)>,
    announced: Option<Id>,

    canvas: ScrollHandle,
    viewport: gpui::Size<Pixels>,
    /// Bring this objective into view with the next frame.
    reveal: bool,
    drag: Option<Drag>,
    list: UniformListScrollHandle,
    page: ScrollHandle,
    /// Arrow keys scroll the document.
    inside: bool,

    form: Option<Form>,
    /// The button that waits for a second click.
    asked: Option<SharedString>,
    palette: Option<(Entity<Palette>, Option<FocusHandle>)>,
    /// Parsed texts of the open document.
    texts: RefCell<HashMap<String, Reader>>,
}

impl EventEmitter<StrategyEvent> for Strategy {}

impl Focusable for Strategy {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Strategy {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&session, window, |this, _, _, cx| this.sync(cx))
            .detach();
        cx.subscribe(&session, |this, _, event, _| match event {
            SessionEvent::Live(event) => {
                for change in &event.changes {
                    if let Change::Strategy(record) = change {
                        this.live.insert(record_id(record).to_owned());
                    }
                }
            }
            SessionEvent::Reset => {
                this.live.clear();
                this.finished.clear();
                this.standing.clear();
            }
            SessionEvent::Show(_) => {}
        })
        .detach();
        let mut this = Self {
            session,
            focus: cx.focus_handle(),
            tab: Tab::Objectives,
            selected: [None, None, None],
            listed: false,
            cursor: None,
            hovered: None,
            details: false,
            follow: true,
            requests: HashMap::new(),
            step_summary: None,
            standing: BTreeMap::new(),
            plan: Plan::default(),
            planned: graph::Topology::default(),
            rows: vec![],
            waiting: [0; 3],
            live: HashSet::new(),
            finished: HashSet::new(),
            watching: vec![],
            announced: None,
            canvas: ScrollHandle::new(),
            viewport: Default::default(),
            reveal: false,
            drag: None,
            list: UniformListScrollHandle::new(),
            page: ScrollHandle::new(),
            inside: false,
            form: None,
            asked: None,
            palette: None,
            texts: RefCell::default(),
        };
        this.sync(cx);
        this
    }

    /// Restore presence when returning from the operator picker.
    pub fn focused_objective(&self) -> Option<Id> {
        self.announced.clone()
    }

    /// Opens any record of the board, in the tab that it belongs to.
    pub fn select_record(&mut self, id: Id, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let kinds = [
            About::Objective,
            About::Discovery,
            About::Investigation,
            About::Decision,
        ];
        let mut found = kinds.into_iter().map(|kind| kind(id.clone()));
        if let Some(about) = found.find(|about| about.exists(&state.strategy)) {
            self.go(about, cx);
        }
    }

    /// The objectives that others have open, without this connection.
    pub fn set_focus(&mut self, watching: Vec<(Id, Actor)>, cx: &mut Context<Self>) {
        if self.watching != watching {
            self.watching = watching;
            cx.notify();
        }
    }

    // ------------------------------------------------------------ state

    fn about(&self) -> Option<&About> {
        self.selected[self.tab as usize].as_ref()
    }

    fn shows_graph(&self) -> bool {
        self.tab == Tab::Objectives && !self.listed
    }

    /// Follows the workspace. The selection stays where it is for as long as it exists.
    // ponytail: every change recounts the whole board. Fine at its limits; keep counts per objective if it shows.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let (state, now) = (session.state(), session.now());
        let board = &state.strategy;
        let status = |id: &str| state.tasks.get(id).map(|t| t.status_at(now));
        let standing: BTreeMap<Id, Standing> = board
            .objectives
            .values()
            .map(|o| (o.id.clone(), Standing::of(board, o, &status)))
            .collect();
        let finished = standing.iter().filter(|(id, now)| {
            let before = self.standing.get(*id);
            now.stage == Stage::Done && before.is_some_and(|b| b.stage != Stage::Done)
        });
        self.finished.extend(finished.map(|(id, _)| id.clone()));
        self.standing = standing;

        self.waiting = [0; 3];
        let waiting = strategy::waiting(board, session.me());
        for w in &waiting {
            self.waiting[tab_of(w.kind) as usize] += 1;
        }
        for selected in &mut self.selected {
            if selected.as_ref().is_some_and(|about| !about.exists(board)) {
                *selected = None;
            }
        }
        let waiting: HashSet<Id> = waiting.into_iter().map(|w| w.id).collect();
        self.rows = self.list_rows(&state, session.me(), &waiting);
        if self.about().is_none() {
            let first = self.rows.iter().find_map(Row::about).cloned();
            // Enter an active tree at its root. A blocker on a branch shouldn't
            // make the rest of the objective disappear on first launch.
            self.selected[self.tab as usize] = if self.tab == Tab::Objectives {
                board
                    .objectives
                    .values()
                    .filter(|o| o.parent.is_none() && o.status == ObjectiveStatus::Active)
                    .max_by_key(|o| (o.updated_at, o.number))
                    .map(|o| About::Objective(o.id.clone()))
                    .or(first)
            } else {
                first
            };
        }

        let goal = self.goal(board);
        let topology = goal.map_or_else(graph::Topology::default, |o| {
            graph::Topology::path(&state, o)
        });
        if self.planned != topology {
            self.plan = topology.layout();
            self.hovered = None;
            self.planned = topology;
            self.reveal = true;
        }
        self.requests = crate::lists::personal_requests(
            session,
            &state,
            &war_core::inbox(&state, session.me(), session.now(), false),
        );
        if self.follow
            || self
                .cursor
                .as_deref()
                .is_none_or(|id| self.plan.at(id).is_none())
        {
            let next = self.next_step(session, &state);
            self.reveal |= self.cursor != next;
            self.cursor = next;
        }
        self.refresh_step_summary(session, &state);
        self.announce(cx);
        cx.notify();
    }

    fn list_rows(&self, state: &State, me: &Actor, waiting: &HashSet<Id>) -> Vec<Row> {
        let board = &state.strategy;
        let mut groups: BTreeMap<usize, Vec<(i64, About)>> = BTreeMap::new();
        let mut add = |group: usize, order: i64, about: About| {
            groups.entry(group).or_default().push((order, about));
        };
        let heads: &[&'static str] = match self.tab {
            Tab::Objectives => {
                for o in board.objectives.values() {
                    let group = match self.standing[&o.id].stage {
                        _ if waiting.contains(&o.id) => 0,
                        Stage::Blocked => 1,
                        Stage::Ready | Stage::Active => 2,
                        Stage::Locked => 3,
                        Stage::Proposed => 4,
                        Stage::Done => 5,
                        Stage::Abandoned => 6,
                    };
                    add(group, -o.updated_at, About::Objective(o.id.clone()));
                }
                &[
                    "Waiting for you",
                    "Blocked",
                    "Active",
                    "Locked",
                    "Proposed",
                    "Completed",
                    "Abandoned",
                ]
            }
            Tab::Intelligence => {
                for i in board.investigations.values() {
                    let group = match i.status {
                        _ if waiting.contains(&i.id) => 0,
                        InvestigationStatus::Open | InvestigationStatus::Comparing => 2,
                        _ => 4,
                    };
                    add(group, -i.updated_at, About::Investigation(i.id.clone()));
                }
                for d in board.discoveries.values() {
                    let (group, order) = match d.disposition {
                        // What matters most, then what is newest.
                        Disposition::New => (1, -d.created_at - d.impact as i64 * (1 << 50)),
                        Disposition::Investigating | Disposition::Discussing => (2, -d.updated_at),
                        Disposition::Saved => (3, -d.updated_at),
                        Disposition::Dismissed | Disposition::Converted => (4, -d.updated_at),
                    };
                    add(group, order, About::Discovery(d.id.clone()));
                }
                &["Waiting for you", "New", "In progress", "Saved", "Closed"]
            }
            Tab::Decisions => {
                for d in board.decisions.values() {
                    let group = match d.status {
                        _ if waiting.contains(&d.id) => 0,
                        DecisionStatus::Open => 1,
                        DecisionStatus::Agreed
                            if may_approve(state, d, me)
                                && (0..d.follow_ups.len()).any(|i| is_approvable(d, i)) =>
                        {
                            2
                        }
                        DecisionStatus::Agreed => 3,
                        DecisionStatus::Withdrawn | DecisionStatus::Superseded => 4,
                    };
                    add(group, -d.updated_at, About::Decision(d.id.clone()));
                }
                &[
                    "Waiting for you",
                    "Open",
                    "Follow-ups to approve",
                    "Agreed",
                    "Closed",
                ]
            }
        };
        let mut rows = vec![];
        for (group, mut items) in groups {
            items.sort_by_key(|(order, _)| *order);
            rows.push(Row::Head(heads[group]));
            rows.extend(items.into_iter().map(|(_, about)| Row::Item(about)));
        }
        rows
    }

    /// Tells the room which objective is open, once per change.
    fn announce(&mut self, cx: &mut Context<Self>) {
        let open = match self.about() {
            Some(About::Objective(id)) => Some(id.clone()),
            _ => None,
        };
        if self.announced != open {
            self.announced = open.clone();
            cx.emit(StrategyEvent::Focus(open));
        }
    }

    fn act(&mut self, action: Action, done: Option<&'static str>, cx: &mut Context<Self>) {
        self.asked = None;
        let command = Command::Strategy(Box::new(action));
        self.session.update(cx, |session, cx| {
            session.act(command, done.map(Notice::info), cx);
        });
        cx.notify();
    }

    // ------------------------------------------------------------ moving

    fn select(&mut self, about: Option<About>, cx: &mut Context<Self>) {
        if self.about() != about.as_ref() {
            if self.tab == Tab::Objectives {
                self.cursor = None;
                self.follow = true;
                self.details = false;
                self.canvas.set_offset(Point::default());
            }
            // What was written stays as a draft.
            self.form = None;
            self.asked = None;
            self.inside = false;
            self.texts.get_mut().clear();
            self.page.set_offset(Point::default());
        }
        let index = self.rows.iter().position(|r| r.about() == about.as_ref());
        if let Some(index) = index.filter(|_| about.is_some()) {
            let heading = index == 1;
            self.list
                .scroll_to_item(index - usize::from(heading), ScrollStrategy::Nearest);
        }
        self.reveal = about.is_some();
        self.selected[self.tab as usize] = about;
        self.sync(cx);
    }

    fn turn_to(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.details = false;
        self.form = None;
        self.asked = None;
        self.inside = false;
        self.texts.get_mut().clear();
        self.page.set_offset(Point::default());
        self.list.scroll_to_item(0, ScrollStrategy::Top);
        self.sync(cx);
        self.select(self.about().cloned(), cx);
    }

    /// Follows a link to another record.
    fn go(&mut self, about: About, cx: &mut Context<Self>) {
        self.turn_to(about.tab(), cx);
        if self.tab == Tab::Objectives {
            self.listed = false;
        }
        self.select(Some(about), cx);
        if self.shows_graph() {
            self.show_details(cx);
        }
    }

    fn step(&mut self, way: Way, cx: &mut Context<Self>) {
        if self.shows_graph() {
            if let Some(id) = self
                .cursor
                .as_deref()
                .and_then(|id| self.plan.beside(id, way))
                .cloned()
            {
                self.choose_step(id, cx);
            }
            return;
        }
        let items: Vec<&About> = self.rows.iter().filter_map(Row::about).collect();
        let at = items.iter().position(|a| Some(*a) == self.about());
        let next = match (at, way) {
            (Some(at), Way::Up) => at.saturating_sub(1),
            (Some(at), _) => at + 1,
            (None, _) => 0,
        };
        if let Some(about) = items.get(next).copied().cloned() {
            self.select(Some(about), cx);
        }
    }

    fn end(&mut self, last: bool, cx: &mut Context<Self>) {
        if self.inside {
            let y = if last {
                -self.page.max_offset().y
            } else {
                px(0.)
            };
            self.page.set_offset(point(px(0.), y));
            return cx.notify();
        }
        if self.shows_graph() {
            let nodes = &self.plan.nodes;
            if let Some((id, _)) = if last { nodes.last() } else { nodes.first() } {
                self.choose_step(id.clone(), cx);
            }
            return;
        }
        let about = {
            let mut items = self.rows.iter().filter_map(Row::about);
            let item = if last {
                items.next_back()
            } else {
                items.next()
            };
            item.cloned()
        };
        if about.is_some() {
            self.select(about, cx);
        }
    }

    fn scroll(&mut self, by: Pixels, cx: &mut Context<Self>) {
        let handle = if self.inside {
            &self.page
        } else {
            &self.canvas
        };
        let y = (handle.offset().y - by).clamp(-handle.max_offset().y, px(0.));
        handle.set_offset(point(handle.offset().x, y));
        cx.notify();
    }

    fn turn_page(&mut self, pages: f32, cx: &mut Context<Self>) {
        if self.inside {
            return self.scroll(self.page.bounds().size.height * 0.9 * pages, cx);
        }
        if self.shows_graph() {
            return self.scroll(self.canvas.bounds().size.height * 0.9 * pages, cx);
        }
        let way = if pages < 0. { Way::Up } else { Way::Down };
        for _ in 0..8 {
            self.step(way, cx);
        }
    }

    /// One step outwards. `false` if there is nothing left to close here.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.form.take().is_some() || self.asked.take().is_some() {
        } else if self.inside {
            self.inside = false;
        } else if self.details {
            self.dismiss_details(cx);
        } else if !self.shows_graph() {
            self.return_to_tree(cx);
        } else if !self.follow {
            self.follow = true;
            self.sync(cx);
        } else if self.parent(cx).is_some() {
            self.up_branch(cx);
        } else if !self.plan.nodes.is_empty() {
            self.reveal = true;
        } else {
            return false;
        }
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    // ------------------------------------------------------------ choices

    fn pick(
        &mut self,
        question: &'static str,
        items: Vec<Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let palette = cx.new(|cx| Palette::new(question, items, false, window, cx));
        cx.subscribe_in(&palette, window, |this, _, _: &DismissEvent, window, cx| {
            if let Some((_, before)) = this.palette.take() {
                window.focus(&before.unwrap_or(this.focus.clone()), cx);
            }
            cx.notify();
        })
        .detach();
        let before = window.focused(cx);
        window.focus(&palette.focus_handle(cx), cx);
        self.palette = Some((palette, before));
        cx.notify();
    }

    // ------------------------------------------------------------ the graph

    /// Beside the graph, a document takes a fixed part of the window and never less than it needs.
    fn panel_width(&self, window: &Window) -> Pixels {
        (window.viewport_size().width * 0.36).clamp(px(348.), px(460.))
    }

    fn is_panel_open(&self) -> bool {
        self.details && self.about().is_some()
    }

    /// Moves the graph only as far as the selected node needs.
    fn bring_into_view(&mut self, view: gpui::Size<Pixels>, spacing: graph::Spacing) {
        const AROUND: Pixels = px(24.);
        if !std::mem::take(&mut self.reveal) && view == self.viewport {
            return;
        }
        self.viewport = view;
        let Some(at) = self.cursor.as_deref().and_then(|id| self.plan.at(id)) else {
            return;
        };
        let offset = self.canvas.offset();
        let fit = |offset: Pixels, at: Pixels, length: Pixels, view: Pixels| {
            let least = AROUND - at;
            let most = view - length - AROUND - at;
            // If it does not fit, its start matters more.
            offset.min(most).max(least).min(px(0.))
        };
        self.canvas.set_offset(point(
            fit(offset.x, spacing.left(at.x), spacing.caption, view.width),
            fit(offset.y, at.y, NODE.height, view.height),
        ));
    }

    fn graph(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.clone();
        let session = session.read(cx);
        let state = session.state();
        let open = self.is_panel_open();
        let panel = self.panel_width(window);
        let covered = if open { panel } else { px(0.) };
        let painted = self.canvas.bounds().size;
        let whole = if painted.height > px(0.) {
            painted
        } else {
            window.viewport_size() - size(px(0.), BAR * 2.)
        };
        let view = size(window.viewport_size().width - covered, whole.height);
        let spacing = graph::Spacing::fit(self.plan.size.width, view.width);
        self.bring_into_view(view, spacing);

        let Some(goal) = self.goal(&state.strategy) else {
            return self.nothing(cx);
        };
        let selected = self.hovered.as_ref().or(self.cursor.as_ref());
        let links = self
            .plan
            .links
            .iter()
            .map(|link| {
                let near = selected.is_some_and(|id| link.from == *id || link.to == *id);
                let met = self.fulfilled(&link.from, &state);
                line(link, spacing, met, near)
            })
            .collect::<Vec<_>>();
        let nodes = self
            .plan
            .nodes
            .iter()
            .filter_map(|(id, at)| {
                let node = self.step_node(session, &state, goal, id, cx)?;
                Some(node.w(spacing.caption).left(spacing.left(at.x)).top(at.y))
            })
            .collect::<Vec<_>>();

        let field = div()
            .id("graph")
            .layout_probe("graph")
            .role(gpui::Role::List)
            .aria_label("Objectives, from what comes first to what it unlocks")
            .size_full()
            .overflow_scroll()
            .track_scroll(&self.canvas)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.drag = Some(Drag {
                        from: event.position,
                        offset: this.canvas.offset(),
                    });
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some(drag) = &this.drag else { return };
                if event.pressed_button != Some(MouseButton::Left) {
                    this.drag = None;
                    return;
                }
                let (to, most) = (
                    drag.offset + event.position - drag.from,
                    this.canvas.max_offset(),
                );
                this.canvas.set_offset(point(
                    to.x.clamp(-most.x, px(0.)),
                    to.y.clamp(-most.y, px(0.)),
                ));
                cx.notify();
            }))
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                this.drag = None;
                window.focus(&this.focus, cx);
                if !was_dragged(event) && this.form.is_none() {
                    this.dismiss_details(cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_none()
                    .size_full()
                    // Center a small network in the usable space. A larger one
                    // still pans from its own origin, including under the panel.
                    .min_w(spacing.width + covered)
                    .min_h(self.plan.size.height)
                    .pr(covered)
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .w(spacing.width)
                            .h(self.plan.size.height)
                            .children(links)
                            .children(nodes),
                    ),
            );
        let document = open.then(|| self.document(px(20.), cx));
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(field)
            .child(
                div()
                    .layout_probe("strategy-panel")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(panel)
                    .bg(color::BG)
                    .occlude()
                    .flex()
                    .child(separator_vertical())
                    .children(document)
                    .with_spring("panel", settle(open), move |el, shown| {
                        let shown = shown.0.clamp(0., 1.);
                        el.right(-panel * (1. - shown))
                            .when(shown == 0., |el| el.invisible())
                    }),
            )
            .into_any_element()
    }

    /// Everyone else at an objective: those who work on one of its tasks, and those who have it open.
    fn here(&self, session: &Session, state: &State) -> HashMap<Id, Vec<Actor>> {
        let mut here: HashMap<Id, Vec<Actor>> = HashMap::new();
        let working = session.people().into_iter().filter_map(|person| {
            let plan = state.strategy.plans.get(person.task_id.as_ref()?)?;
            Some((plan.objective_id.clone()?, person.actor.clone()))
        });
        for (id, actor) in working.chain(self.watching.iter().cloned()) {
            let there = here.entry(id).or_default();
            if there
                .iter()
                .all(|a| a.principal_id() != actor.principal_id())
            {
                there.push(actor);
            }
        }
        here
    }

    /// The second line of an objective, in the graph and in the list.
    fn state_line(&self, state: &State, o: &Objective) -> (Hsla, String) {
        let standing = &self.standing[&o.id];
        let progress = &standing.progress;
        let faint = Hsla::from(color::FAINT);
        match standing.stage {
            Stage::Active => {
                let line = match progress.ready.len() {
                    1 => "1 task ready".to_owned(),
                    n if n > 1 => format!("{n} tasks ready"),
                    _ if progress.tasks_done < progress.tasks => {
                        match progress.tasks - progress.tasks_done {
                            1 => "1 task left".into(),
                            n => format!("{n} tasks left"),
                        }
                    }
                    _ if progress.criteria_met < progress.criteria => "Needs evidence".into(),
                    _ => "Active".into(),
                };
                (faint, line)
            }
            Stage::Locked => {
                let line = match progress.gates.as_slice() {
                    [gate] => inspector::gate_words(state, gate),
                    gates => format!("Waiting on {} items", gates.len()),
                };
                (faint, line)
            }
            Stage::Blocked => (color::ACTION.into(), "Blocked".into()),
            Stage::Ready => (color::REVIEW.into(), "Ready to complete".into()),
            Stage::Done => {
                let at = o
                    .closed
                    .as_ref()
                    .map(|m| time::short(m.at))
                    .unwrap_or_default();
                (faint, format!("Completed {at}"))
            }
            Stage::Proposed | Stage::Abandoned => (faint, standing.stage.word().into()),
        }
    }

    // ------------------------------------------------------------ the lists

    fn list_and_document(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let width = f32::from(window.viewport_size().width);
        let session = self.session.read(cx);
        let most = (width - DOCUMENT_MIN).max(LIST_MIN);
        let list_width = px(session.prefs.list_width.clamp(LIST_MIN, most));
        let margin = crate::look::margin(session, window);
        let list = uniform_list(
            "records",
            self.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| this.draw_rows(range, cx)),
        )
        .track_scroll(&self.list)
        .size_full();
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .child(
                div()
                    .layout_probe("strategy-list")
                    .id("list")
                    .role(gpui::Role::List)
                    .w(list_width)
                    .h_full()
                    .flex_none()
                    .child(list),
            )
            .child(separator_vertical())
            .child(self.document(margin, cx))
            .into_any_element()
    }

    fn draw_rows(&self, range: Range<usize>, cx: &Context<Self>) -> Vec<AnyElement> {
        let session = self.session.read(cx);
        let state = session.state();
        let rows = range.filter_map(|index| self.rows.get(index));
        rows.map(|item| {
            let slot = div().w_full().h(px(ROW)).px(px(8.)).py(px(1.));
            let about = match item {
                Row::Head(label) => {
                    return slot
                        .flex()
                        .items_end()
                        .child(war_ui::section(*label))
                        .into_any_element();
                }
                Row::Item(about) => about.clone(),
            };
            let Some(entry) = self.entry(session, &state, &about) else {
                return slot.into_any_element();
            };
            let selected = self.about() == Some(&about);
            let label = format!("{} {}. {}", entry.name, entry.title, entry.second);
            slot.child(
                row(SharedString::from(about.id().clone()), selected)
                    .when(selected && self.inside, |el| el.bg(color::HOVER))
                    .h_full()
                    .overflow_hidden()
                    .gap(px(10.))
                    .aria_label(label)
                    .when(self.live.contains(about.id()), |el| {
                        let id = SharedString::from(format!("live-{}", about.id()));
                        el.child(sweep(id, color::TEXT))
                    })
                    .child(
                        div()
                            .w(px(16.))
                            .flex()
                            .justify_center()
                            .flex_none()
                            .child(entry.mark),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .when(!entry.closed, |el| el.font_weight(FontWeight::MEDIUM))
                                    .text_color(if entry.closed {
                                        color::MUTED
                                    } else {
                                        color::TEXT
                                    })
                                    .child(entry.title),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .type_label()
                                    .text_color(color::FAINT)
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(entry.tint)
                                            .child(entry.second),
                                    ),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.select(Some(about.clone()), cx);
                    })),
            )
            .into_any_element()
        })
        .collect()
    }

    fn entry(&self, session: &Session, state: &State, about: &About) -> Option<Entry> {
        let board = &state.strategy;
        let faint = Hsla::from(color::FAINT);
        Some(match about {
            About::Objective(id) => {
                let o = board.objectives.get(id)?;
                let stage = self.standing.get(id)?.stage;
                let (tint, second) = self.state_line(state, o);
                Entry {
                    mark: status(SharedString::from(id.clone()), stage.mark()).into_any_element(),
                    name: format!("Objective {}", o.number),
                    title: o.title.clone(),
                    second,
                    tint,
                    closed: o.status.is_closed(),
                }
            }
            About::Discovery(id) => {
                let d = board.discoveries.get(id)?;
                let closed = matches!(
                    d.disposition,
                    Disposition::Dismissed | Disposition::Converted
                );
                let strong = !closed && d.impact == Level::High;
                let tint = if strong { color::TEXT } else { color::MUTED };
                let who = session.who(state, &d.by);
                let standing = match d.disposition {
                    Disposition::New => format!("{} impact", level(d.impact)),
                    other => disposition_word(other).into(),
                };
                Entry {
                    mark: icon(kind_icon(d.kind), tint)
                        .size(px(16.))
                        .into_any_element(),
                    name: format!("Finding {}", d.number),
                    title: d.title.clone(),
                    second: format!("{} · {standing} · {who}", kind_word(d.kind)),
                    tint: faint,
                    closed,
                }
            }
            About::Investigation(id) => {
                let i = board.investigations.get(id)?;
                let mark = match i.status {
                    InvestigationStatus::Open => Status::Working,
                    InvestigationStatus::Comparing => Status::Review,
                    InvestigationStatus::Concluded => Status::Done,
                    InvestigationStatus::Cancelled => Status::Idle,
                };
                let (closed, second) = investigation_line(i);
                Entry {
                    mark: status(SharedString::from(id.clone()), mark).into_any_element(),
                    name: format!("Investigation {}", i.number),
                    title: i.title.clone(),
                    second,
                    tint: faint,
                    closed,
                }
            }
            About::Decision(id) => {
                let d = board.decisions.get(id)?;
                let mark = match d.status {
                    DecisionStatus::Open => Status::Review,
                    DecisionStatus::Agreed => Status::Done,
                    DecisionStatus::Withdrawn | DecisionStatus::Superseded => Status::Idle,
                };
                Entry {
                    mark: status(SharedString::from(id.clone()), mark).into_any_element(),
                    name: format!("Decision {}", d.number),
                    title: d.title.clone(),
                    second: decision_line(d),
                    tint: faint,
                    closed: d.status != DecisionStatus::Open && d.status != DecisionStatus::Agreed,
                }
            }
        })
    }

    // ------------------------------------------------------------ nothing yet

    fn nothing(&self, cx: &Context<Self>) -> AnyElement {
        let (title, text) = match self.tab {
            Tab::Objectives => (
                "What are you working toward?",
                "Set a goal, then add the tasks that get you there.",
            ),
            Tab::Intelligence => (
                "Nothing reported yet",
                "What agents and people find out while they work appears here.",
            ),
            Tab::Decisions => (
                "Nothing to decide",
                "Proposals that name you appear here with their options.",
            ),
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .pb(BAR * 2.)
            .child(div().type_heading().child(title))
            .child(
                one_line("about", text)
                    .mt(px(6.))
                    .max_w_full()
                    .px(px(24.))
                    .text_color(color::MUTED),
            )
            .when(self.tab == Tab::Objectives, |el| {
                el.child(
                    div().mt(px(22.)).child(
                        Button::new("create", "Create objective")
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.begin(FormKind::NewObjective, window, cx)
                            })),
                    ),
                )
            })
            .into_any_element()
    }
}

/// One record in a list.
struct Entry {
    mark: AnyElement,
    /// `O3`
    name: String,
    title: String,
    second: String,
    tint: Hsla,
    closed: bool,
}

/// A line of the graph. When what it waits for is done, the light runs along it once.
fn line(
    link: &graph::Link,
    spacing: graph::Spacing,
    met: bool,
    near: bool,
) -> impl IntoElement + use<> {
    let id = SharedString::from(format!("{} {}", link.from, link.to));
    let (path, kind) = (spacing.wire(link), link.kind);
    let emphasis = SharedString::from(format!("hover-{} {}", link.from, link.to));
    div()
        .absolute()
        .inset_0()
        .with_spring(id, settle(met), move |el, lit| {
            let (path, lit) = (path.clone(), lit.0.clamp(0., 1.));
            el.child(div().absolute().inset_0().with_spring(
                emphasis.clone(),
                war_motion::snap(near),
                move |el, focus| {
                    let path = path.clone();
                    let focus = focus.0.clamp(0., 1.);
                    el.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let mut stroke = |part, color: Hsla| {
                                    if let Some(line) =
                                        graph::trace(&path, bounds.origin, kind, part)
                                    {
                                        window.paint_path(line, color);
                                    }
                                };
                                if lit < 1. {
                                    stroke(
                                        1.,
                                        Hsla::from(color::TEXT).opacity(0.21 + focus * 0.48),
                                    );
                                }
                                if lit > 0. {
                                    stroke(
                                        lit,
                                        Hsla::from(color::SUCCESS).opacity(0.43 + focus * 0.45),
                                    );
                                }
                            },
                        )
                        .size_full(),
                    )
                },
            ))
        })
}

fn was_dragged(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(click) => {
            let moved = click.up.position - click.down.position;
            moved.x.abs() + moved.y.abs() > px(4.)
        }
        _ => false,
    }
}

fn record_id(record: &Record) -> &str {
    match record {
        Record::Objective(r) => &r.id,
        Record::Plan(r) => &r.task_id,
        Record::Discovery(r) => &r.id,
        Record::Decision(r) => &r.id,
        Record::Investigation(r) => &r.id,
    }
}

fn tab_of(kind: WaitingKind) -> Tab {
    match kind {
        WaitingKind::Vote | WaitingKind::Disagreement | WaitingKind::FollowUp => Tab::Decisions,
        WaitingKind::Finding | WaitingKind::Comparison => Tab::Intelligence,
        WaitingKind::Proposal => Tab::Objectives,
    }
}

fn is_admin(state: &State, me: &Actor) -> bool {
    let member = state.members.get(&me.member_id);
    me.is_human() && member.is_some_and(|m| m.role == Role::Admin && m.revoked_at.is_none())
}

/// Who answers for an objective. The server decides; this only leaves out buttons that it would refuse.
fn is_steward(state: &State, o: &Objective, me: &Actor) -> bool {
    is_admin(state, me)
        || o.created_by.as_target().includes(me)
        || o.responsible.iter().any(|t| t.includes(me))
}

fn may_approve(state: &State, d: &Decision, me: &Actor) -> bool {
    me.is_human()
        && (is_admin(state, me)
            || d.parties.contains(&me.member_id)
            || d.created_by.as_target().includes(me))
}

/// Agreed, for this outcome, and not a task yet.
fn is_approvable(d: &Decision, index: usize) -> bool {
    let follow_up = &d.follow_ups[index];
    d.status == DecisionStatus::Agreed
        && follow_up.approved.is_none()
        && (follow_up.option.is_none() || follow_up.option == d.outcome)
}

fn investigation_line(i: &Investigation) -> (bool, String) {
    let (sent, all) = (i.submitted.len(), i.participants.len());
    match i.status {
        InvestigationStatus::Open if i.concealed => (
            false,
            format!("Private investigation · {sent} of {all} submitted"),
        ),
        InvestigationStatus::Open => (false, format!("Investigation · {sent} of {all} submitted")),
        InvestigationStatus::Comparing => (false, "Investigation · Ready to compare".into()),
        InvestigationStatus::Concluded => (true, "Investigation · Concluded".into()),
        InvestigationStatus::Cancelled => (true, "Investigation · Cancelled".into()),
    }
}

fn decision_line(d: &Decision) -> String {
    let (answered, all) = (d.responded.len(), d.parties.len());
    match d.status {
        DecisionStatus::Open if d.is_hidden() => {
            format!("{answered} of {all} voted · Votes hidden")
        }
        DecisionStatus::Open if answered == all => "No agreement yet".into(),
        DecisionStatus::Open => format!("{answered} of {all} voted"),
        DecisionStatus::Agreed => match d.outcome.and_then(|n| d.options.get(n as usize - 1)) {
            Some(option) => format!("Agreed: {}", option.title),
            None => "Agreed".into(),
        },
        DecisionStatus::Withdrawn => "Withdrawn".into(),
        DecisionStatus::Superseded => "Replaced".into(),
    }
}

fn level(level: Level) -> &'static str {
    match level {
        Level::Low => "Low",
        Level::Medium => "Medium",
        Level::High => "High",
    }
}

fn kind_word(kind: DiscoveryKind) -> &'static str {
    match kind {
        DiscoveryKind::Opportunity => "Opportunity",
        DiscoveryKind::Threat => "Threat",
        DiscoveryKind::Unknown => "Unknown",
        DiscoveryKind::Blocker => "Blocker",
        DiscoveryKind::Insight => "Insight",
        DiscoveryKind::Capability => "Capability",
    }
}

fn kind_icon(kind: DiscoveryKind) -> Icon {
    match kind {
        DiscoveryKind::Opportunity => Icon::ArrowUpRight,
        DiscoveryKind::Threat => Icon::AlertTriangle,
        DiscoveryKind::Unknown => Icon::HelpCircle,
        DiscoveryKind::Blocker => Icon::Stop,
        DiscoveryKind::Insight => Icon::Eye,
        DiscoveryKind::Capability => Icon::Cpu,
    }
}

fn disposition_word(disposition: Disposition) -> &'static str {
    match disposition {
        Disposition::New => "New",
        Disposition::Investigating => "Being investigated",
        Disposition::Saved => "Saved",
        Disposition::Discussing => "In discussion",
        Disposition::Dismissed => "Dismissed",
        Disposition::Converted => "Became work",
    }
}

fn task_order(status: Option<TaskStatus>, ready: bool) -> u8 {
    match status {
        _ if ready => 0,
        Some(TaskStatus::InReview) => 1,
        Some(TaskStatus::InProgress) => 2,
        Some(TaskStatus::Open) | None => 3,
        Some(TaskStatus::Done) => 4,
        Some(TaskStatus::Cancelled) => 5,
    }
}

impl Render for Strategy {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(page) = self.creation_page(window, cx) {
            return page;
        }
        let state = self.session.read(cx).state();
        let empty = match self.tab {
            Tab::Objectives => state.strategy.objectives.is_empty(),
            Tab::Intelligence | Tab::Decisions => self.rows.is_empty(),
        };
        let body = if empty {
            self.nothing(cx)
        } else if self.shows_graph() {
            let graph = self.graph(window, cx);
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(graph)
                .when(!self.is_panel_open(), |el| {
                    el.children(self.step_bar(&state, cx))
                })
                .into_any_element()
        } else {
            self.list_and_document(window, cx)
        };
        div()
            .id("strategy")
            .key_context("Strategy")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &Up, _, cx| match this.inside {
                true => this.scroll(-STEP, cx),
                false => this.step(Way::Up, cx),
            }))
            .on_action(cx.listener(|this, _: &Down, _, cx| match this.inside {
                true => this.scroll(STEP, cx),
                false => this.step(Way::Down, cx),
            }))
            .on_action(cx.listener(|this, _: &Previous, _, cx| {
                if this.inside {
                    this.inside = false;
                    cx.notify();
                } else if this.shows_graph() {
                    this.step(Way::Left, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Next, _, cx| {
                if this.shows_graph() && !this.inside {
                    this.step(Way::Right, cx);
                } else {
                    this.inside = this.about().is_some();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.turn_page(-1., cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.turn_page(1., cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.end(false, cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| this.end(true, cx)))
            .on_action(cx.listener(|this, _: &Open, window, cx| {
                // Return belongs to the control that has the focus.
                if !this.focus.is_focused(window) {
                    return cx.propagate();
                }
                if this.shows_graph() && !this.is_panel_open() {
                    this.open_step(cx);
                } else {
                    this.inside = this.about().is_some();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                if !this.back(window, cx) {
                    cx.propagate();
                }
            }))
            .child(self.bar(&state, cx))
            .child(body)
            .children(self.palette.as_ref().map(|(palette, _)| palette.clone()))
    }
}
