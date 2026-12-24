//! The open workspace: four lists, the detail beside them, and the keys that move between the two.

use std::collections::HashSet;

use gpui::{
    AnyElement, App, ClickEvent, Context, DismissEvent, Div, DragMoveEvent, Empty, Entity, FocusHandle, Focusable,
    Hsla, Pixels, ScrollStrategy, SharedString, StyleRefinement, Task, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use war_client::Status;
use war_core::{Activity, ActorKind, Command, Event, Id, Priority, Role, TaskStatus};
use war_motion::{AnimationExt, settle};
use war_protocol::{PresenceStatus, Query, QueryResult};
use war_ui::{
    Button, Flow, Icon, IconButton, Presence, RADIUS, Type, color, icon, loader, mark, mark_reveal, separator,
    separator_vertical, tab, tooltip, transmission,
};

use crate::{
    app::drag_area,
    compose::{ComposeEvent, Composer, Purpose},
    detail::{Detail, Subject},
    input::{Input, InputEvent},
    keys::*,
    lists::{self, Filter, Row, Scene, View},
    look::{GLYPH, QUIET_INSET, avatar, column, hint, margin},
    palette::{self, Item, Palette},
    session::{Notice, Person, Session, SessionEvent, status_word},
    settings::Settings,
    time,
    verbs::{Case, Choice, Do, Offer, TABLE, Verb, Writing},
};

const LIST_MIN: f32 = 300.;
const DETAIL_MIN: f32 = 400.;
/// The height of every line of tools: the filter of a list, the head of a document.
pub const BAR: Pixels = px(48.);
/// Room for the window's own buttons.
const TRAFFIC_LIGHTS: f32 = 80.;
const PEOPLE_SHOWN: usize = 5;

struct Pane {
    rows: Vec<Row>,
    filter: Filter,
    input: Entity<Input>,
    /// The key of the selected row, and where it was last seen.
    selected: Option<String>,
    index: usize,
    scroll: UniformListScrollHandle,
}

impl Pane {
    /// The selectable row at `index`, or the closest one below it, or else above it.
    fn closest(&self, index: usize) -> Option<usize> {
        let selectable = |ix: &usize| self.rows[*ix].key().is_some();
        let start = index.min(self.rows.len());
        (start..self.rows.len()).find(selectable).or_else(|| (0..start).rev().find(selectable))
    }
}

/// The value of the drag that moves the line between list and detail.
struct Divider;

pub struct Room {
    session: Entity<Session>,
    focus: FocusHandle,
    view: View,
    panes: [Pane; 4],
    /// Things in the inbox that nobody has set aside.
    waiting: usize,
    detail: Entity<Detail>,
    /// Arrow keys scroll the detail instead of moving the selection.
    in_detail: bool,
    composer: Option<Entity<Composer>>,
    /// The list on top of everything, and what had the focus before.
    palette: Option<(Entity<Palette>, Option<FocusHandle>)>,
    settings: Option<Entity<Settings>>,
    live: HashSet<Id>,
    /// Activity from before the state, newest first.
    earlier: Vec<Activity>,
    more: bool,
    loading_earlier: Option<Task<()>>,
}

impl Focusable for Room {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Room {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&session, window, |this, _, _, cx| this.sync(cx)).detach();
        cx.subscribe_in(&session, window, |this, _, event, window, cx| match event {
            SessionEvent::Live(event) => {
                let activity = &event.activity;
                this.live.extend([activity.subject_id.clone(), activity.seq.to_string()]);
                this.live.extend(activity.task_id.clone());
            }
            SessionEvent::Reset => (this.earlier, this.more) = (vec![], true),
            SessionEvent::Show(id) => this.show_task(id.clone(), window, cx),
        })
        .detach();

        let placeholders = ["Filter the inbox", "Filter projects", "Filter tasks", "Filter activity"];
        let panes = placeholders.map(|placeholder| {
            let input = cx.new(|cx| Input::new(placeholder, window, cx));
            cx.subscribe_in(&input, window, Self::on_filter).detach();
            Pane {
                rows: vec![],
                filter: Filter::default(),
                input,
                selected: None,
                index: 0,
                scroll: UniformListScrollHandle::new(),
            }
        });
        let detail = cx.new(|cx| Detail::new(session.clone(), window, cx));
        let mut this = Self {
            session,
            focus: cx.focus_handle(),
            view: View::Inbox,
            panes,
            waiting: 0,
            detail,
            in_detail: false,
            composer: None,
            palette: None,
            settings: None,
            live: HashSet::new(),
            earlier: vec![],
            more: true,
            loading_earlier: None,
        };
        this.sync(cx);
        window.focus(&this.focus, cx);
        this
    }

    fn pane(&mut self) -> &mut Pane {
        &mut self.panes[self.view as usize]
    }

    /// Where keys go when the control that had them is gone.
    pub fn refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match (&self.palette, &self.composer) {
            (Some((palette, _)), _) => palette.focus_handle(cx),
            (None, Some(composer)) => composer.focus_handle(cx),
            (None, None) => self.focus.clone(),
        };
        window.focus(&handle, cx);
    }

    // ------------------------------------------------------------ lists

    /// Rebuilds the list on screen after a change, and keeps the selection where it was.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let (state, view) = (session.state(), self.view);
        let pane = &self.panes[view as usize];
        let more = self.more && state.activity.front().is_some_and(|a| a.seq > 1);
        let rows = lists::rows(view, session, &state, &pane.filter, &self.earlier, more);
        let inbox = war_core::inbox(&state, session.me(), session.now(), false);
        self.waiting = inbox.iter().filter(|item| !item.acked).count();

        let pane = self.pane();
        pane.rows = rows;
        let kept = |row: &Row| row.key().is_some() && row.key() == pane.selected;
        let same = pane.rows.get(pane.index).is_some_and(kept);
        let found = if same { Some(pane.index) } else { pane.rows.iter().position(kept) };
        if let Some(index) = found.or_else(|| pane.closest(pane.index)) {
            pane.index = index;
            pane.selected = pane.rows[index].key();
        } else {
            (pane.index, pane.selected) = (0, None);
        }
        // Nothing that somebody else does takes a text away while the user reads or writes.
        if !self.is_pinned(cx) {
            self.show_selected(cx);
        }
        cx.notify();
    }

    fn is_pinned(&self, cx: &App) -> bool {
        self.in_detail || self.composer.is_some() || self.detail.read(cx).is_reading()
    }

    fn show_selected(&mut self, cx: &mut Context<Self>) {
        let pane = &self.panes[self.view as usize];
        let row = pane.rows.get(pane.index).filter(|_| pane.selected.is_some());
        let (subject, about) = match row {
            Some(Row::Inbox(item)) => (Subject::Task(item.task_id.clone()), Some(item.subject_id.clone())),
            Some(Row::Task(id)) => (Subject::Task(id.clone()), None),
            Some(Row::Project(id)) => (Subject::Project(id.clone()), None),
            Some(Row::Event(event)) => match (&event.task_id, &event.project_id) {
                (Some(task), _) => (Subject::Task(task.clone()), Some(event.subject_id.clone())),
                (None, _) if self.session.read(cx).state().projects.contains_key(&event.subject_id) => {
                    (Subject::Project(event.subject_id.clone()), None)
                }
                _ => (Subject::Nothing, None),
            },
            _ => (Subject::Nothing, None),
        };
        self.detail.update(cx, |detail, cx| detail.show(subject, about, cx));
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        let pane = self.pane();
        let Some(index) = pane.closest(index) else { return };
        pane.index = index;
        pane.selected = pane.rows[index].key();
        // The heading of a group belongs to its first row.
        if index > 0 && pane.rows[index - 1].key().is_none() {
            pane.scroll.scroll_to_item(index - 1, ScrollStrategy::Nearest);
        }
        pane.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        self.in_detail = false;
        self.close_composer(cx);
        self.detail.update(cx, |detail, cx| detail.stop_reading(cx));
        self.show_selected(cx);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let pane = self.pane();
        let mut rest = by.unsigned_abs();
        let mut index = pane.index;
        let mut next = index;
        // Headings do not count.
        while rest > 0 {
            let Some(moved) = next.checked_add_signed(by.signum()).filter(|ix| *ix < pane.rows.len()) else { break };
            next = moved;
            if pane.rows[next].key().is_some() {
                index = next;
                rest -= 1;
            }
        }
        self.select(index, cx);
    }

    fn page(&self, window: &Window) -> isize {
        let rows = f32::from(window.viewport_size().height - px(160.)) / self.view.row_height();
        (rows as isize - 1).max(1)
    }

    fn go(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = None;
        self.in_detail = false;
        self.close_composer(cx);
        self.detail.update(cx, |detail, cx| detail.stop_reading(cx));
        if self.view != view {
            self.view = view;
            self.live.clear();
        }
        self.sync(cx);
        window.focus(&self.focus, cx);
    }

    /// Selects a task in the list on screen, or else among all tasks.
    pub fn show_task(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let here = |pane: &Pane| {
            pane.rows.iter().position(|row| match row {
                Row::Inbox(item) => item.task_id == id,
                Row::Task(task) => *task == id,
                _ => false,
            })
        };
        let mut index = here(self.pane());
        self.go(self.view, window, cx);
        if index.is_none() {
            let state = self.session.read(cx).state();
            let Some(task) = state.tasks.get(&id) else { return };
            let keep = self.view == View::Projects;
            let filter = Filter {
                project_id: task.project_id.clone().filter(|_| keep),
                closed: task.status.is_closed(),
                ..Filter::default()
            };
            self.set_filter(filter, cx);
            self.go(View::Tasks, window, cx);
            index = here(self.pane());
        }
        if let Some(index) = index {
            self.select(index, cx);
        }
    }

    fn load_earlier(&mut self, cx: &mut Context<Self>) {
        if self.loading_earlier.is_some() {
            return;
        }
        let session = self.session.read(cx);
        let state = session.state();
        let before_seq = self.earlier.last().or(state.activity.front()).map(|a| a.seq);
        let query = Query::Activity { before_seq, task_id: None, project_id: None, limit: None };
        let answer = session.query(query, cx);
        self.loading_earlier = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                this.loading_earlier = None;
                match answer {
                    Ok(QueryResult::Activity { activity, next }) => {
                        this.earlier.extend(activity);
                        this.more = next.is_some();
                    }
                    // Asked again after the next reconnection.
                    _ => this.more = false,
                }
                this.sync(cx);
            })
            .ok();
        }));
    }

    // ------------------------------------------------------------ filters

    fn on_filter(&mut self, input: &Entity<Input>, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Changed => {
                let text = input.read(cx).text().to_owned();
                self.pane().filter.text = text;
                self.pane().index = 0;
                self.pane().selected = None;
                self.pane().scroll.scroll_to_item(0, ScrollStrategy::Top);
                self.sync(cx);
            }
            InputEvent::Submit => window.focus(&self.focus, cx),
            InputEvent::Escape => {
                if input.read(cx).text().is_empty() {
                    window.focus(&self.focus, cx);
                } else {
                    let filter = Filter { text: String::new(), ..self.pane().filter.clone() };
                    self.pane().filter = filter;
                    input.update(cx, |input, cx| input.set_text("", cx));
                    self.sync(cx);
                }
            }
        }
    }

    /// Filters the task list. The other lists only have text.
    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let pane = &mut self.panes[View::Tasks as usize];
        pane.input.update(cx, |input, cx| input.set_text(filter.text.clone(), cx));
        (pane.filter, pane.index, pane.selected) = (filter, 0, None);
        pane.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.sync(cx);
    }

    fn edit_filter(&mut self, edit: impl FnOnce(&mut Filter), window: &mut Window, cx: &mut Context<Self>) {
        let mut filter = self.panes[View::Tasks as usize].filter.clone();
        edit(&mut filter);
        self.go(View::Tasks, window, cx);
        self.set_filter(filter, cx);
    }

    fn pick_facet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        type Edit = Box<dyn Fn(&mut Filter)>;
        let session = self.session.read(cx);
        let (state, me) = (session.state(), session.me().member_id.clone());
        let filter = &self.panes[View::Tasks as usize].filter;
        let mine = filter.member_id.as_ref() == Some(&me);
        let mut facets: Vec<(SharedString, &str, bool, Edit)> = vec![
            ("Mine".into(), "", mine, {
                let me = me.clone();
                Box::new(move |f| f.member_id = (!mine).then(|| me.clone()))
            }),
            ("Blocked".into(), "", filter.blocked, Box::new(|f| f.blocked ^= true)),
            ("High priority or urgent".into(), "", filter.min_priority.is_some(), {
                Box::new(|f| f.min_priority = f.min_priority.is_none().then_some(Priority::High))
            }),
            ("Also finished tasks".into(), "", filter.closed, Box::new(|f| f.closed ^= true)),
        ];
        for status in [TaskStatus::Open, TaskStatus::InProgress, TaskStatus::InReview, TaskStatus::Done] {
            let on = filter.status == Some(status);
            let edit: Edit = Box::new(move |f| f.status = (!on).then_some(status));
            facets.push((status_word(status).into(), "Status", on, edit));
        }
        let mut projects: Vec<_> = state.projects.values().filter(|p| p.archived_at.is_none()).collect();
        projects.sort_by_cached_key(|p| p.name.to_lowercase());
        for project in projects {
            let (on, id) = (filter.project_id.as_ref() == Some(&project.id), project.id.clone());
            let edit: Edit = Box::new(move |f| f.project_id = (!on).then(|| id.clone()));
            facets.push((project.name.clone().into(), "Project", on, edit));
        }
        for member in state.members.values().filter(|m| m.revoked_at.is_none() && m.id != me) {
            let (on, id) = (filter.member_id.as_ref() == Some(&member.id), member.id.clone());
            let edit: Edit = Box::new(move |f| f.member_id = (!on).then(|| id.clone()));
            facets.push((member.name.clone().into(), "Person", on, edit));
        }
        let this = cx.weak_entity();
        let items = facets.into_iter().map(|(label, detail, on, edit)| {
            let this = this.clone();
            Item::new(label, move |window, cx| {
                this.update(cx, |this, cx| this.edit_filter(&edit, window, cx)).ok();
            })
            .detail(detail)
            .checked(on)
        });
        self.open_palette("Show only", items.collect(), false, window, cx);
    }

    // ------------------------------------------------------------ verbs

    /// Does something to the task on screen, or says why that is not possible.
    fn run(&mut self, verb: Verb, window: &mut Window, cx: &mut Context<Self>) {
        let busy = self.settings.is_some() || self.composer.as_ref().is_some_and(|c| c.read(cx).purpose().is_form());
        let detail = self.detail.read(cx);
        let session = self.session.read(cx);
        let state = session.state();
        let Some(task) = detail.task_id().and_then(|id| state.tasks.get(id)).filter(|_| !busy) else {
            // A project has no verbs of its own, but it can be edited.
            if let (Verb::Edit, Subject::Project(id), false) = (verb, detail.subject().clone(), busy) {
                self.compose(Purpose::EditProject(id), window, cx);
            }
            return;
        };
        let case = Case { session, state: &state, task, about: detail.about() };
        let label = case.label(verb);
        let task_id = task.id.clone();
        match case.offer(verb) {
            Err(why) => {
                let notice = Notice::error(format!("{label}: {why}"));
                self.session.update(cx, |session, cx| session.set_notice(Some(notice), cx));
            }
            Ok(Offer::Now(command)) => {
                let done = done(verb, &command, session.now()).map(|text| match verb {
                    Verb::Complete => Notice::info(text).action("Reopen", move |session, cx| {
                        session.act(Command::ReopenTask { task_id: task_id.clone() }, None, cx);
                    }),
                    _ => Notice::info(text),
                });
                self.session.update(cx, |session, cx| session.act(command, done, cx));
                window.focus(&self.focus, cx);
            }
            Ok(Offer::Write(writing)) => self.compose(Purpose::On(task_id, writing), window, cx),
            Ok(Offer::Pick(choice)) => {
                let (question, items) = self.choices(choice, &task_id, cx);
                self.open_palette(question, items, false, window, cx);
            }
        }
    }

    fn choices(&self, choice: Choice, task_id: &Id, cx: &App) -> (&'static str, Vec<Item>) {
        let session = self.session.read(cx);
        let state = session.state();
        let Some(task) = state.tasks.get(task_id) else { return ("", vec![]) };
        let act = |command: Command, cx: &mut App| {
            Session::global(cx).update(cx, |session, cx| session.act(command, None, cx));
        };
        let task_id = task_id.clone();
        match choice {
            Choice::Assignee => {
                let run = move |assignee, _: &mut Window, cx: &mut App| {
                    act(Command::AssignTask { task_id: task_id.clone(), assignee }, cx);
                };
                let chosen = [task.assignee.clone()];
                ("Who should do it?", palette::people(session, &state, Some("Nobody"), &chosen, run))
            }
            Choice::Project => {
                let run = move |project_id, _: &mut Window, cx: &mut App| {
                    act(Command::MoveTask { task_id: task_id.clone(), project_id }, cx);
                };
                ("Which project?", palette::projects(&state, Some("No project"), task.project_id.as_ref(), run))
            }
            Choice::Priority => {
                let run = move |priority, _: &mut Window, cx: &mut App| {
                    let (title, body, priority) = (None, None, Some(priority));
                    act(Command::UpdateTask { task_id: task_id.clone(), title, body, priority }, cx);
                };
                ("How urgent is it?", palette::priorities(Some(task.priority), run))
            }
        }
    }

    // ------------------------------------------------------------ writing

    fn compose(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = None;
        if let Some(open) = self.composer.as_ref().filter(|c| *c.read(cx).purpose() == purpose) {
            return window.focus(&open.focus_handle(cx), cx);
        }
        if let Purpose::On(_, Writing::Review(id) | Writing::Answer(id)) = &purpose {
            self.detail.update(cx, |detail, cx| detail.turn_to(id.clone(), cx));
        }
        let composer = cx.new(|cx| Composer::new(purpose, self.session.clone(), window, cx));
        cx.subscribe_in(&composer, window, |this, _, event, window, cx| match event {
            ComposeEvent::Close => {
                this.close_composer(cx);
                this.sync(cx);
                window.focus(&this.focus, cx);
            }
            ComposeEvent::Done(event) => this.composed(event, window, cx),
            ComposeEvent::Pick(question, items) => {
                this.open_palette(*question, items.clone(), false, window, cx);
            }
        })
        .detach();
        window.focus(&composer.focus_handle(cx), cx);
        self.composer = Some(composer);
        cx.notify();
    }

    fn close_composer(&mut self, cx: &mut Context<Self>) {
        if let Some(composer) = self.composer.take()
            && composer.read(cx).has_draft(cx)
        {
            self.session.update(cx, |session, cx| session.set_notice(Some(Notice::info("Draft kept.")), cx));
        }
    }

    fn composed(&mut self, event: &Event, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.take() else { return };
        let id = event.op_id.clone();
        let text = match composer.read(cx).purpose() {
            Purpose::NewTask { .. } => {
                self.show_task(id, window, cx);
                "Task created."
            }
            Purpose::NewProject => {
                self.go(View::Projects, window, cx);
                let created = self.pane().rows.iter().position(|row| matches!(row, Row::Project(p) if *p == id));
                if let Some(index) = created {
                    self.select(index, cx);
                }
                "Project created."
            }
            Purpose::EditProject(_) | Purpose::On(_, Writing::Edit) => "Saved.",
            Purpose::On(_, writing) => match writing {
                Writing::Ask => "Question asked.",
                Writing::Answer(_) => "Answer sent.",
                Writing::Submit => "Revision submitted.",
                Writing::Review(_) => "Review sent.",
                Writing::RequestReview(_) => "Review requested.",
                Writing::Complete { .. } => "Task completed.",
                Writing::Cancel => "Task cancelled.",
                Writing::Comment | Writing::Edit => "Comment added.",
            },
        };
        let mut notice = Notice::info(text);
        // Handled things leave the inbox, and the selection moves on. This leads back.
        if self.view == View::Inbox
            && let Some(task_id) = event.activity.task_id.clone()
        {
            notice = notice.action("Show", move |_, cx| cx.emit(SessionEvent::Show(task_id.clone())));
        }
        self.session.update(cx, |session, cx| session.set_notice(Some(notice), cx));
        self.sync(cx);
        window.focus(&self.focus, cx);
    }

    fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_id = match self.detail.read(cx).subject() {
            Subject::Project(id) => Some(id.clone()),
            _ if self.view == View::Tasks => self.pane().filter.project_id.clone(),
            _ => None,
        };
        self.compose(Purpose::NewTask { project_id }, window, cx);
    }

    // ------------------------------------------------------------ palette

    fn open_palette(
        &mut self,
        question: impl Into<String>,
        items: Vec<Item>,
        searches: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = match self.palette.take() {
            Some((_, before)) => before,
            None => window.focused(cx),
        };
        let palette = cx.new(|cx| Palette::new(question, items, searches, window, cx));
        cx.subscribe_in(&palette, window, |this, _, _: &DismissEvent, window, cx| {
            if let Some((_, before)) = this.palette.take() {
                window.focus(&before.unwrap_or_else(|| this.focus.clone()), cx);
            }
            cx.notify();
        })
        .detach();
        window.focus(&palette.focus_handle(cx), cx);
        self.palette = Some((palette, before));
        cx.notify();
    }

    fn show_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let state = session.state();
        let detail = self.detail.read(cx);
        let mut items = Vec::new();
        if let Some(task) = detail.task_id().and_then(|id| state.tasks.get(id)) {
            let case = Case { session, state: &state, task, about: detail.about() };
            items.extend(TABLE.iter().filter(|(verb, ..)| case.offer(*verb).is_ok()).map(|(verb, ..)| {
                let verb = *verb;
                action(case.label(verb), Do(verb)).key(verb.cap())
            }));
            items.push(action("Read", Read).key("space"));
            items.push(action("Copy as Markdown", CopyMarkdown).key("⇧⌘C"));
        }
        items.push(action("New task", NewTask).key("N"));
        items.push(action("New project", NewProject).key("⇧N"));
        items.extend(View::ALL.map(|view| action(view.label(), Go(view)).key(view.key())));
        items.push(action("Filter tasks", Facets).key("F"));
        items.push(action("Settings", ShowSettings).key("⌘,"));
        items.push(action("Switch workspace", Workspaces).key("⇧⌘O"));
        if !session.is_online() {
            items.push(action("Reconnect", Reconnect).key("⌘R"));
        }
        #[cfg(feature = "demo")]
        if session.demo().is_some() {
            use crate::demo::Server;
            let steps: [(&str, fn(&Server)); 3] =
                [("Demo: next event", Server::next_move), ("Demo: go offline", Server::go_offline), (
                    "Demo: reconnect",
                    Server::reconnect,
                )];
            items.extend(steps.map(|(label, step)| {
                Item::new(label, move |_, cx| {
                    if let Some(server) = Session::global(cx).read(cx).demo() {
                        step(server);
                    }
                })
            }));
        }
        let this = cx.weak_entity();
        let projects = palette::projects(&state, None, None, {
            let this = this.clone();
            move |project_id, window, cx| {
                this.update(cx, |this, cx| {
                    this.edit_filter(|f| *f = Filter { project_id, ..Filter::default() }, window, cx);
                })
                .ok();
            }
        });
        items.extend(projects.into_iter().map(|item| item.detail("Project")));
        let mut tasks: Vec<_> = state.tasks.values().collect();
        tasks.sort_by_key(|t| (t.status.is_closed(), std::cmp::Reverse(t.updated_at)));
        items.extend(tasks.into_iter().map(|task| {
            let (this, id) = (this.clone(), task.id.clone());
            Item::new(format!("{} #{}", task.title, task.number), move |window, cx| {
                this.update(cx, |this, cx| this.show_task(id.clone(), window, cx)).ok();
            })
            .detail(status_word(task.status_at(session.now())))
        }));
        self.open_palette("Find a command, a task or any text", items, true, window, cx);
    }

    fn show_workspaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let current = session.profile().map(|p| p.id.clone());
        let mut items: Vec<_> = session
            .profiles()
            .iter()
            .cloned()
            .map(|profile| {
                let on = Some(&profile.id) == current.as_ref();
                let host = profile.endpoint.as_ref().map(|e| e.host().to_owned()).unwrap_or_default();
                Item::new(profile.name.clone(), move |_, cx| {
                    if !on {
                        Session::global(cx).update(cx, |session, cx| session.open(profile.clone(), cx));
                    }
                })
                .detail(host)
                .checked(on)
            })
            .collect();
        items.push(Item::new("Create or join another workspace", |_, cx| {
            Session::global(cx).update(cx, |session, cx| session.onboard(cx));
        }));
        let this = cx.weak_entity();
        items.push(Item::new("Invite someone", move |window, cx| {
            this.update(cx, |this, cx| this.invite(window, cx)).ok();
        }));
        items.push(action("Settings", ShowSettings).key("⌘,"));
        self.open_palette("Switch workspace, or change this one", items, false, window, cx);
    }

    // ------------------------------------------------------------ steps in and out

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Return belongs to the control that has the focus.
        if !self.focus.is_focused(window) || self.settings.is_some() {
            return cx.propagate();
        }
        let pane = self.pane();
        if let Some(Row::Project(id)) = pane.rows.get(pane.index).cloned() {
            return self.edit_filter(|f| *f = Filter { project_id: Some(id), ..Filter::default() }, window, cx);
        }
        self.in_detail = pane.selected.is_some();
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reading = self.detail.read(cx).is_reading();
        if self.composer.is_some() {
            self.close_composer(cx);
        } else if self.settings.take().is_some() {
        } else if reading {
            self.detail.update(cx, |detail, cx| detail.stop_reading(cx));
        } else if self.in_detail {
            self.in_detail = false;
        } else if self.pane().filter != Filter::default() {
            let input = self.pane().input.clone();
            input.update(cx, |input, cx| input.set_text("", cx));
            self.pane().filter = Filter::default();
        }
        self.sync(cx);
        window.focus(&self.focus, cx);
    }

    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Space presses the control that has the focus.
        let pressed = !self.focus.is_focused(window) && self.focus.contains_focused(window, cx);
        if pressed && window.last_input_was_keyboard() || self.settings.is_some() {
            return cx.propagate();
        }
        self.detail.update(cx, |detail, cx| detail.toggle_reading(cx));
        if self.composer.is_none() {
            window.focus(&self.focus, cx);
        }
        self.sync(cx);
    }

    fn scrolls_detail(&self, cx: &App) -> bool {
        self.in_detail || self.detail.read(cx).is_reading()
    }

    /// Sets the selected inbox item aside. A notification is gone then, anything else stays until it is handled.
    fn clear(&mut self, cx: &mut Context<Self>) {
        let pane = self.pane();
        if let Some(Row::Inbox(item)) = pane.rows.get(pane.index)
            && !item.acked
        {
            let command = Command::AckInbox { item_ids: vec![item.id.clone()] };
            self.session.update(cx, |session, cx| session.act(command, None, cx));
        }
    }

    fn resize(&mut self, width: f32, window: &Window, cx: &mut Context<Self>) {
        let most = f32::from(window.viewport_size().width) - DETAIL_MIN;
        let width = width.min(most).max(LIST_MIN);
        self.session.update(cx, |session, cx| session.edit_prefs(|prefs| prefs.list_width = width, cx));
    }

    fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Settings> {
        self.close_composer(cx);
        let settings = cx.new(|cx| Settings::new(self.session.clone(), window, cx));
        self.settings = Some(settings.clone());
        window.focus(&self.focus, cx);
        cx.notify();
        settings
    }

    fn invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings(window, cx).update(cx, |settings, cx| settings.invite(window, cx));
    }

    // ------------------------------------------------------------ drawing

    /// The top line: the views, who is here, and what is always at hand. It also moves the window.
    fn strip(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let session = self.session.read(cx);
        let state = session.state();
        let left = if window.is_fullscreen() { 10. } else { TRAFFIC_LIGHTS };
        let wide = window.viewport_size().width > px(960.);

        let tabs = View::ALL.map(|view| {
            let on = self.settings.is_none() && self.view == view;
            let count = (view == View::Inbox && self.waiting > 0).then_some(self.waiting);
            tab(view.label(), view.label(), on)
                .px(px(10.))
                .when_some(count, |el, n| {
                    el.gap(px(6.))
                        .aria_label(format!("{}, {n} waiting", view.label()))
                        .child(div().type_label().text_color(color::FAINT).child(n.to_string()))
                })
                .tooltip(tooltip(format!("{}  {}", view.label(), view.key())))
                .on_click(cx.listener(move |this, _, window, cx| this.go(view, window, cx)))
        });

        let people = session.people();
        let hidden = people.len().saturating_sub(PEOPLE_SHOWN);
        let person = |person: &Person| {
            let name = session.who(&state, &person.actor);
            let (mark, doing) = match person.status {
                PresenceStatus::Working => (Presence::Active, "is working"),
                PresenceStatus::Online => (Presence::Online, "is here"),
                PresenceStatus::Idle => (Presence::Away, "is away"),
            };
            let task = person.task_id.as_ref().and_then(|id| state.tasks.get(id));
            let about = match task {
                Some(task) => format!("{name} {doing} on {}", war_core::snippet(&task.title, 60)),
                None => format!("{name} {doing}"),
            };
            let task_id = person.task_id.clone().filter(|_| task.is_some());
            div()
                .id(SharedString::from(format!("person-{}", person.actor.principal_id())))
                .role(gpui::Role::Image)
                .aria_label(about.clone())
                .tooltip(tooltip(about))
                .child(avatar(&name, person.actor.kind == ActorKind::Agent, mark))
                .when_some(task_id, |el, id| {
                    el.cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| this.show_task(id.clone(), window, cx)))
                })
        };
        let people = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .mr(px(10.))
            .children(people.iter().take(PEOPLE_SHOWN).map(person))
            .when(hidden > 0, |el| el.child(div().type_label().text_color(color::FAINT).child(format!("+{hidden}"))));

        let words = |tint| div().flex().flex_none().items_center().gap(px(7.)).mr(px(6.)).text_color(tint);
        let connection = match session.status() {
            Status::Ready => None,
            Status::Connecting { .. } => {
                Some(words(color::MUTED).child(loader(px(10.), color::MUTED)).child("Connecting"))
            }
            Status::Offline { .. } | Status::Closed { .. } => Some(
                words(color::ACTION).child(icon(Icon::WifiOff, color::ACTION).size(GLYPH)).child("Offline").child(hint(
                    "Try to connect again  ⌘R",
                    Button::new("reconnect", "Retry").quiet().on_click(dispatch(Reconnect)),
                )),
            ),
        };
        let new_task = if wide {
            let button = Button::new("new-task", "New task").key("N").on_click(dispatch(NewTask));
            hint("Write a new task  N", button).into_any_element()
        } else {
            IconButton::new("new-task", Icon::Plus, "New task  N").on_click(dispatch(NewTask)).into_any_element()
        };
        let name = state.workspace.as_ref().map(|w| war_core::snippet(&w.name, 40)).unwrap_or_default();

        div()
            .flex()
            .flex_none()
            .items_center()
            .h(BAR)
            .child(drag_area().w(px(left)))
            .child(div().id("views").role(gpui::Role::TabList).flex().flex_none().gap(px(2.)).children(tabs))
            .child(drag_area().flex_1())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .pr(px(10.))
                    .children(connection)
                    .child(people)
                    .child(
                        IconButton::new("commands", Icon::Search, "Search and commands  ⌘K").on_click(dispatch(Commands)),
                    )
                    .child(new_task)
                    .child(hint(
                        "Workspaces and settings  ⇧⌘O",
                        Button::new("workspace", name).quiet().on_click(dispatch(Workspaces)),
                    )),
            )
    }

    fn list(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = self.view;
        let me = self.session.read(cx).me().member_id.clone();
        let (count, filter) = (self.pane().rows.len(), self.pane().filter.clone());
        let input = self.pane().input.clone();
        let searching = input.focus_handle(cx).is_focused(window) || !filter.text.is_empty();
        let mine = filter.member_id.as_ref() == Some(&me);
        let glyph = if searching { color::TEXT } else { color::FAINT };
        let bar = div()
            .key_context("Filter")
            .flex()
            .flex_none()
            .items_center()
            .h(BAR)
            .pl(px(19.))
            .pr(px(10.))
            .gap(px(10.))
            .child(icon(Icon::Search, glyph).size(GLYPH))
            .child(div().flex_1().min_w_0().child(input))
            .when(view == View::Tasks, |el| {
                let toggle = |id: &'static str, on: bool| tab(id, id, on).role(gpui::Role::Button);
                el.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .child(toggle("Mine", mine).on_click(cx.listener(move |this, _, window, cx| {
                            let member_id = (!mine).then(|| me.clone());
                            this.edit_filter(|f| f.member_id = member_id, window, cx);
                        })))
                        .child(toggle("Finished", filter.closed).on_click(cx.listener(|this, _, window, cx| {
                            this.edit_filter(|f| f.closed ^= true, window, cx);
                        })))
                        .child(IconButton::new("facets", Icon::Filter, "Show only…  F").on_click(dispatch(Facets))),
                )
            });
        let chips = if view == View::Tasks { self.chips(&filter, mine, cx) } else { vec![] };
        let body = if count == 0 {
            let clear = Button::new("clear", "Clear the filter").on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.back(window, cx);
            }));
            div()
                .px(px(19.))
                .pt(px(8.))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(12.))
                .text_color(color::MUTED)
                .child("Nothing matches.")
                .child(hint("Show everything  esc", clear))
                .into_any_element()
        } else {
            let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| this.rows(range, cx));
            let rows = uniform_list(view.label(), count, rows).track_scroll(&self.pane().scroll).size_full();
            div().id("list").role(gpui::Role::List).aria_label(view.label()).size_full().child(rows).into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .when(!chips.is_empty(), |el| {
                el.child(div().flex().flex_none().flex_wrap().gap(px(4.)).pl(px(18.)).pr(px(12.)).pb(px(8.)).children(chips))
            })
            .child(div().flex_1().min_h_0().child(body))
    }

    /// The facets that hold now, each with a way to take it away.
    fn chips(&self, filter: &Filter, mine: bool, cx: &Context<Self>) -> Vec<AnyElement> {
        let state = self.session.read(cx).state();
        let mut chips: Vec<(String, fn(&mut Filter))> = vec![];
        if let Some(project) = filter.project_id.as_ref().and_then(|id| state.projects.get(id)) {
            chips.push((project.name.clone(), |f| f.project_id = None));
        }
        if let Some(member) = filter.member_id.as_ref().filter(|_| !mine).and_then(|id| state.members.get(id)) {
            chips.push((member.name.clone(), |f| f.member_id = None));
        }
        if let Some(status) = filter.status {
            chips.push((status_word(status).into(), |f| f.status = None));
        }
        if filter.blocked {
            chips.push(("Blocked".into(), |f| f.blocked = false));
        }
        if filter.min_priority.is_some() {
            chips.push(("High or urgent".into(), |f| f.min_priority = None));
        }
        let chip = |(index, (label, clear)): (usize, (String, fn(&mut Filter)))| {
            let remove = IconButton::new(("chip", index), Icon::Cross, format!("Remove the filter {label}"));
            div()
                .flex()
                .items_center()
                .h(px(28.))
                .pl(px(10.))
                .rounded(RADIUS)
                .bg(color::FRAME)
                .child(label)
                .child(remove.on_click(cx.listener(move |this, _, window, cx| this.edit_filter(clear, window, cx))))
                .into_any_element()
        };
        chips.into_iter().enumerate().map(chip).collect()
    }

    fn rows(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.pane().rows.get(range.clone()).is_some_and(|rows| rows.contains(&Row::Earlier)) {
            self.load_earlier(cx);
        }
        let active = !self.scrolls_detail(cx);
        let session = self.session.read(cx);
        let state = session.state();
        let scene = Scene { session, state: &state, now: session.now(), live: &self.live };
        let pane = &self.panes[self.view as usize];
        let rows = range.filter_map(|index| Some((index, pane.rows.get(index)?)));
        rows.map(|(index, item)| {
            let selected = pane.selected.is_some() && index == pane.index;
            let row = scene.row(index, item, selected);
            let slot = div().w_full().h(px(self.view.row_height())).px(px(8.)).py(px(1.));
            if item.key().is_none() {
                return slot.child(row).into_any_element();
            }
            // The selection fades while the keys belong to the document.
            slot.child(row.when(selected && !active, |el| el.bg(color::HOVER)).on_click(cx.listener(
                move |this, event: &ClickEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.select(index, cx);
                    if event.click_count() == 2 {
                        this.open(window, cx);
                    }
                },
            )))
            .into_any_element()
        })
        .collect()
    }

    /// Nothing to list, and no filter to blame for it.
    fn is_empty(&self) -> bool {
        let pane = &self.panes[self.view as usize];
        pane.rows.is_empty() && pane.filter == Filter::default()
    }

    /// The page of a view without rows: what belongs here, and how to begin.
    fn nothing(&self, cx: &Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let state = session.state();
        let fresh = state.tasks.is_empty();
        let admin = state.members.get(&session.me().member_id).is_some_and(|m| m.role == Role::Admin);
        let (title, text) = match self.view {
            View::Inbox | View::Tasks if fresh => (
                "Start with a task",
                "Write down what has to be done. People and agents claim it, submit their work, and review each other.",
            ),
            View::Inbox => ("Nothing needs you", "Assignments, reviews and questions for you appear here."),
            View::Tasks => ("Everything is done", "There is no open task. Finished ones are kept, with all their work."),
            View::Projects => ("No projects yet", "A project keeps the tasks for one goal together."),
            View::Activity => ("Nothing has happened yet", "Everything that people and agents do appears here."),
        };
        let button = |label: &'static str, main: bool| {
            let button = Button::new(label, label);
            if main { button.primary() } else { button }
        };
        let new_task = |main| {
            let button = button("Create task", main).key("N").on_click(dispatch(NewTask));
            hint("Write a new task  N", button).into_any_element()
        };
        let buttons = match self.view {
            View::Inbox if !fresh => vec![
                new_task(false),
                hint("Tasks  3", button("See all tasks", false).on_click(dispatch(Go(View::Tasks)))).into_any_element(),
            ],
            View::Tasks if !fresh => {
                let closed = cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.edit_filter(|f| f.closed = true, window, cx);
                });
                vec![new_task(true), button("Show finished tasks", false).on_click(closed).into_any_element()]
            }
            View::Projects => {
                let button = button("Create project", true).key("⇧N").on_click(dispatch(NewProject));
                vec![hint("Create project  ⇧N", button).into_any_element()]
            }
            _ => {
                let invite = cx.listener(|this, _: &ClickEvent, window, cx| this.invite(window, cx));
                let invite = button("Invite someone", false).on_click(invite);
                [new_task(true)].into_iter().chain(admin.then(|| invite.into_any_element())).collect()
            }
        };
        // An empty inbox is an achievement, so the mark is drawn. Anywhere else it is only there.
        let mark = if self.view == View::Inbox && !fresh {
            mark_reveal("clear", px(144.), color::TEXT).into_any_element()
        } else {
            mark(px(144.), color::TEXT).into_any_element()
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .pb(px(72.))
            .child(mark)
            .child(div().type_heading().child(title))
            .child(div().mt(px(6.)).max_w(px(380.)).text_center().text_color(color::MUTED).child(text))
            .child(div().mt(px(22.)).flex().gap(px(8.)).children(buttons))
            .into_any_element()
    }

    /// The latest notice, above everything in the corner below the list.
    fn toast(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let session = self.session.read(cx);
        let notice = session.notice()?;
        let (glyph, tint) =
            if notice.failed { (Icon::AlertCircle, color::ACTION) } else { (Icon::Check, color::MUTED) };
        let toast = div()
            .id("notice")
            .role(if notice.failed { gpui::Role::Alert } else { gpui::Role::Status })
            .aria_label(notice.text.clone())
            .occlude()
            .absolute()
            .left(px(16.))
            .max_w(px(460.))
            .flex()
            .items_center()
            .min_h(px(44.))
            .pl(px(14.))
            .pr(px(8.))
            .py(px(7.))
            .gap(px(10.))
            .rounded(RADIUS * 1.5)
            .bg(color::FRAME)
            .child(icon(glyph, tint).size(GLYPH))
            .child(div().flex_1().min_w_0().mr(px(6.)).child(notice.text.clone()))
            .children(notice.action.as_ref().map(|(label, _)| {
                Button::new("notice-action", label.clone()).on_click(cx.listener(|this, _, window, cx| {
                    this.session.update(cx, |session, cx| session.run_notice_action(cx));
                    window.focus(&this.focus, cx);
                }))
            }))
            .child(IconButton::new("dismiss", Icon::Cross, "Dismiss").on_click(cx.listener(|this, _, window, cx| {
                this.session.update(cx, |session, cx| session.set_notice(None, cx));
                window.focus(&this.focus, cx);
            })));
        Some(toast.with_spring("notice-in", settle(true).from(false), |el, shown| {
            let shown = shown.0.clamp(0., 1.);
            el.opacity(shown).bottom(px(8. + 8. * shown))
        }))
    }

    /// What can be done with the document on screen.
    fn actions(&self, window: &Window, cx: &Context<Self>) -> Option<Div> {
        let detail = self.detail.read(cx);
        let session = self.session.read(cx);
        let state = session.state();
        // The first button lines up with the text above: by its edge if it has one, else by its word.
        let row = |solid: bool, buttons: Vec<AnyElement>, sending: bool| {
            column(margin(session, window))
                .flex()
                .flex_none()
                .items_center()
                .h(px(56.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(4.))
                        .when(!solid, |el| el.ml(QUIET_INSET))
                        .children(buttons),
                )
                .when(sending, |el| el.child(transmission(px(48.), Flow::Out)))
        };
        if let Subject::Project(id) = detail.subject() {
            let change = |archived| Command::UpdateProject {
                project_id: id.clone(),
                name: None,
                description: None,
                archived,
            };
            let archived = state.projects.get(id).is_some_and(|p| p.archived_at.is_some());
            let task = Button::new("task", "Add task").on_click(dispatch(NewTask));
            let mut buttons = vec![hint("Write a task for this project  N", task).into_any_element()];
            if session.check(&state, change(None)).is_ok() {
                let edit = Button::new("edit", "Edit").quiet().on_click(dispatch(Do(Verb::Edit)));
                buttons.push(hint("Edit  E", edit).into_any_element());
                let archive = change(Some(!archived));
                let label = if archived { "Bring back" } else { "Archive" };
                let button = Button::new("archive", label).quiet().on_click(cx.listener(move |this, _, _, cx| {
                    let archive = archive.clone();
                    this.session.update(cx, |session, cx| session.act(archive, None, cx));
                }));
                buttons.push(button.into_any_element());
            }
            return Some(row(true, buttons, session.is_sending(id)));
        }
        let task = detail.task_id().and_then(|id| state.tasks.get(id))?;
        let case = Case { session, state: &state, task, about: detail.about() };
        let primary = case.primary();
        let button = |verb: Verb| {
            let button = Button::new(("verb", verb as usize), case.label(verb));
            let button = if Some(verb) == primary { button.primary() } else { button.quiet() };
            hint(verb.hint(), button.on_click(dispatch(Do(verb)))).into_any_element()
        };
        let mut buttons: Vec<_> = case.bar().into_iter().map(button).collect();
        buttons.push(
            IconButton::new("more", Icon::MoreHorizontal, "Everything you can do  ⌘K")
                .on_click(dispatch(Commands))
                .into_any_element(),
        );
        Some(row(primary.is_some(), buttons, session.is_sending(&task.id)))
    }

    /// The right side: what is selected, and below it the text being written or the actions.
    fn detail_pane(&self, window: &Window, cx: &Context<Self>) -> Div {
        let pane = div().flex_1().min_w_0().h_full().flex().flex_col();
        if let Some(composer) = self.composer.as_ref().filter(|c| c.read(cx).purpose().is_form()) {
            return pane.child(composer.clone());
        }
        if *self.detail.read(cx).subject() == Subject::Nothing {
            let faint = Hsla::from(color::TEXT).opacity(0.1);
            return pane.items_center().justify_center().child(mark(px(200.), faint));
        }
        pane.child(
            div().flex_1().min_h_0().w_full().child(self.detail.clone().cached(StyleRefinement::default().size_full())),
        )
        .child(separator())
        .map(|el| match &self.composer {
            Some(composer) => el.child(div().flex_none().max_h(gpui::relative(0.7)).child(composer.clone())),
            None => el.children(self.actions(window, cx)),
        })
    }

    fn body(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(settings) = &self.settings {
            return div().flex_1().min_h_0().child(settings.clone()).into_any_element();
        }
        let empty = self.is_empty();
        if empty && !self.is_pinned(cx) {
            return self.nothing(cx);
        }
        let alone = empty || self.detail.read(cx).is_reading();
        let most = (f32::from(window.viewport_size().width) - DETAIL_MIN).max(LIST_MIN);
        let width = px(self.session.read(cx).prefs.list_width.clamp(LIST_MIN, most));
        // The list keeps its width while it slides away, so that no line of text is cut again.
        let list = div()
            .h_full()
            .flex_none()
            .overflow_hidden()
            .flex()
            .justify_end()
            .child(div().w(width).h_full().flex_none().child(self.list(window, cx)))
            .with_spring("list", settle(!alone), move |el, open| el.w(width * open.0.clamp(0., 1.)));
        let handle = div()
            .id("divider")
            .relative()
            .h_full()
            .w(px(1.))
            .flex_none()
            .child(separator_vertical())
            .child(
                div()
                    .id("divider-handle")
                    .absolute()
                    .top_0()
                    .h_full()
                    .left(px(-4.))
                    .w(px(9.))
                    .group("divider")
                    .cursor_col_resize()
                    .occlude()
                    .child(
                        div()
                            .absolute()
                            .left(px(4.))
                            .h_full()
                            .w(px(1.))
                            .group_hover("divider", |s| s.bg(color::FAINT)),
                    )
                    .on_drag(Divider, |_, _, _, cx| cx.new(|_| Empty))
                    .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.resize(crate::session::Prefs::default().list_width, window, cx);
                        }
                    })),
            );
        div()
            .id("body")
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Divider>, window, cx| {
                this.resize(f32::from(event.event.position.x - event.bounds.left()), window, cx);
            }))
            .child(list)
            .when(!alone, |el| el.child(handle))
            .child(self.detail_pane(window, cx))
            .into_any_element()
    }
}

/// For `on_click`: does what the key for it does.
pub fn dispatch(action: impl gpui::Action + Clone) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| window.dispatch_action(Box::new(action.clone()), cx)
}

/// The same for the palette.
fn action(label: impl Into<SharedString>, action: impl gpui::Action + Clone) -> Item {
    Item::new(label, move |window, cx| window.dispatch_action(Box::new(action.clone()), cx))
}

/// What a command without a form reports back. Only what the screen does not show anyway.
fn done(verb: Verb, command: &Command, now: i64) -> Option<String> {
    let until = |lease: &Option<i64>| time::short(now + lease.unwrap_or(war_core::limits::LEASE_DEFAULT_MS));
    Some(match command {
        Command::ClaimTask { lease_ms, .. } => format!("Yours until {}.", until(lease_ms)),
        Command::ClaimReview { lease_ms, .. } => format!("You review it. Others wait until {}.", until(lease_ms)),
        Command::RenewClaim { lease_ms, .. } => format!("Yours until {}.", until(lease_ms)),
        _ => match verb {
            Verb::Complete => "Completed.".into(),
            Verb::Reopen => "Open again.".into(),
            Verb::Release => "Released. Anyone can take it.".into(),
            _ => return None,
        },
    })
}

impl Render for Room {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.body(window, cx);
        let palette = self.palette.as_ref().map(|(palette, _)| palette.clone());
        div()
            .key_context("Room")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, action: &Go, window, cx| this.go(action.0, window, cx)))
            .on_action(cx.listener(|this, action: &Do, window, cx| this.run(action.0, window, cx)))
            .on_action(cx.listener(|this, action: &Choose, window, cx| this.run(action.0, window, cx)))
            .on_action(cx.listener(|this, _: &Up, _, cx| match this.scrolls_detail(cx) {
                true => this.detail.update(cx, |detail, cx| detail.scroll(px(-64.), cx)),
                false => this.step(-1, cx),
            }))
            .on_action(cx.listener(|this, _: &Down, _, cx| match this.scrolls_detail(cx) {
                true => this.detail.update(cx, |detail, cx| detail.scroll(px(64.), cx)),
                false => this.step(1, cx),
            }))
            .on_action(cx.listener(|this, _: &PageUp, window, cx| match this.scrolls_detail(cx) {
                true => this.detail.update(cx, |detail, cx| detail.scroll_page(-1., cx)),
                false => this.step(-this.page(window), cx),
            }))
            .on_action(cx.listener(|this, _: &PageDown, window, cx| match this.scrolls_detail(cx) {
                true => this.detail.update(cx, |detail, cx| detail.scroll_page(1., cx)),
                false => this.step(this.page(window), cx),
            }))
            .on_action(cx.listener(|this, _: &Home, _, cx| match this.scrolls_detail(cx) {
                true => this.detail.update(cx, |detail, cx| detail.scroll_to_end(false, cx)),
                false => this.select(0, cx),
            }))
            .on_action(cx.listener(|this, _: &End, _, cx| match this.scrolls_detail(cx) {
                true => this.detail.update(cx, |detail, cx| detail.scroll_to_end(true, cx)),
                false => this.select(usize::MAX, cx),
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| this.open(window, cx)))
            .on_action(cx.listener(|this, _: &Back, window, cx| this.back(window, cx)))
            .on_action(cx.listener(|this, _: &Read, window, cx| this.read(window, cx)))
            .on_action(cx.listener(|this, _: &NextRevision, _, cx| {
                this.detail.update(cx, |detail, cx| detail.turn(1, cx));
            }))
            .on_action(cx.listener(|this, _: &PreviousRevision, _, cx| {
                this.detail.update(cx, |detail, cx| detail.turn(-1, cx));
            }))
            .on_action(cx.listener(|this, _: &CopyMarkdown, _, cx| {
                this.detail.update(cx, |detail, cx| detail.copy_markdown(cx));
            }))
            .on_action(cx.listener(|this, _: &Clear, _, cx| this.clear(cx)))
            .on_action(cx.listener(|this, _: &Commands, window, cx| this.show_commands(window, cx)))
            .on_action(cx.listener(|this, _: &Workspaces, window, cx| this.show_workspaces(window, cx)))
            .on_action(cx.listener(|this, _: &Facets, window, cx| this.pick_facet(window, cx)))
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                if this.settings.take().is_some() || this.detail.read(cx).is_reading() {
                    this.go(this.view, window, cx);
                }
                let handle = this.pane().input.focus_handle(cx);
                window.focus(&handle, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NewTask, window, cx| this.new_task(window, cx)))
            .on_action(cx.listener(|this, _: &NewProject, window, cx| this.compose(Purpose::NewProject, window, cx)))
            .on_action(cx.listener(|this, _: &ShowSettings, window, cx| drop(this.show_settings(window, cx))))
            .on_action(cx.listener(|this, _: &Narrower, window, cx| {
                let width = this.session.read(cx).prefs.list_width;
                this.resize(width - 40., window, cx);
            }))
            .on_action(cx.listener(|this, _: &Wider, window, cx| {
                let width = this.session.read(cx).prefs.list_width;
                this.resize(width + 40., window, cx);
            }))
            .child(self.strip(window, cx))
            .child(separator())
            .child(body)
            .children(self.toast(cx))
            .children(palette)
    }
}
