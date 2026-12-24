//! The open workspace: four lists, the detail beside them, and the keys that move between the two.

use std::collections::HashSet;

use gpui::{
    AnyElement, App, ClickEvent, Context, DismissEvent, Div, DragMoveEvent, Empty, Entity,
    FocusHandle, Focusable, Hsla, Pixels, ScrollStrategy, SharedString, Stateful, StyleRefinement,
    Task, UniformListScrollHandle, Window, div, point, prelude::*, px, uniform_list,
};
use war_client::Status;
use war_core::{Activity, Command, Event, Id, Priority, Role, TaskStatus};
use war_motion::{AnimationExt, settle};
use war_protocol::{PresenceStatus, Query, QueryResult};
use war_ui::{
    Button, Flow, Icon, IconButton, RADIUS, Type, color, field, icon, keycap, mark, mark_reveal,
    orb::{Orb, OrbSize, orb},
    separator, separator_vertical, tab, tooltip, transmission,
};

use crate::{
    app::drag_area,
    compose::{ComposeEvent, Composer, PAGE_FOOT, Purpose},
    detail::{Detail, Subject},
    input::{Input, InputEvent},
    keys::*,
    layout_probe::LayoutProbe,
    lists::{self, Filter, Row, Scene, View},
    look::{GLYPH, QUIET_INSET, column, hint, margin, nav, one_line},
    palette::{self, Item, Palette},
    portraits::{Face, SMALL},
    session::{Notice, Person, Session, SessionEvent, status_word},
    settings::{Page, Settings},
    time,
    verbs::{Case, Choice, Do, Offer, TABLE, Verb, Writing},
    wave::Wave,
};

const LIST_MIN: f32 = 300.;
const DETAIL_MIN: f32 = 400.;
/// The height of every line of tools: the filter of a list, the head of a document.
pub const BAR: Pixels = px(48.);
/// Room for the window's own buttons, which end at 76 px, and a clear space after them.
const TRAFFIC_LIGHTS: f32 = 100.;
const PEOPLE_SHOWN: usize = 5;

struct Pane {
    rows: Vec<Row>,
    filter: Filter,
    /// Types the text of the filter. Activity has none: the search for everything covers it.
    input: Option<Entity<Input>>,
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
        (start..self.rows.len())
            .find(selectable)
            .or_else(|| (0..start).rev().find(selectable))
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
    /// Nothing in the list on screen has a document to show beside it.
    solo: bool,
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
    /// Carries one view into the next.
    wave: Wave,
}

impl Focusable for Room {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Room {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&session, window, |this, _, _, cx| this.sync(cx))
            .detach();
        cx.subscribe_in(&session, window, |this, _, event, window, cx| match event {
            SessionEvent::Live(event) => {
                let activity = &event.activity;
                this.live
                    .extend([activity.subject_id.clone(), activity.seq.to_string()]);
                this.live.extend(activity.task_id.clone());
            }
            SessionEvent::Reset => (this.earlier, this.more) = (vec![], true),
            SessionEvent::Show(id) => this.show_task(id.clone(), window, cx),
        })
        .detach();

        let placeholders = [
            Some("Filter the inbox"),
            Some("Filter projects"),
            Some("Filter tasks"),
            None,
        ];
        let panes = placeholders.map(|placeholder| {
            let input = placeholder.map(|placeholder| {
                let input = cx.new(|cx| Input::new(placeholder, window, cx));
                cx.subscribe_in(&input, window, Self::on_filter).detach();
                input
            });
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
            solo: false,
            detail,
            in_detail: false,
            composer: None,
            palette: None,
            settings: None,
            live: HashSet::new(),
            earlier: vec![],
            more: true,
            loading_earlier: None,
            wave: Wave::default(),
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
        self.solo = view == View::Activity && rows.iter().all(|row| row.key().is_none());

        let pane = self.pane();
        pane.rows = rows;
        let kept = |row: &Row| row.key().is_some() && row.key() == pane.selected;
        let same = pane.rows.get(pane.index).is_some_and(kept);
        let found = if same {
            Some(pane.index)
        } else {
            pane.rows.iter().position(kept)
        };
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
        let row = pane
            .rows
            .get(pane.index)
            .filter(|_| pane.selected.is_some());
        let (subject, about) = match row {
            Some(Row::Inbox(item)) => (
                Subject::Task(item.task_id.clone()),
                Some(item.subject_id.clone()),
            ),
            Some(Row::Task(id)) => (Subject::Task(id.clone()), None),
            Some(Row::Project(id)) => (Subject::Project(id.clone()), None),
            Some(Row::Event(event)) => match (&event.task_id, &event.project_id) {
                (Some(task), _) => (Subject::Task(task.clone()), Some(event.subject_id.clone())),
                (None, _)
                    if self
                        .session
                        .read(cx)
                        .state()
                        .projects
                        .contains_key(&event.subject_id) =>
                {
                    (Subject::Project(event.subject_id.clone()), None)
                }
                _ => (Subject::Nothing, None),
            },
            _ => (Subject::Nothing, None),
        };
        self.detail
            .update(cx, |detail, cx| detail.show(subject, about, cx));
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        let pane = self.pane();
        let Some(index) = pane.closest(index) else {
            let end = index.min(pane.rows.len().saturating_sub(1));
            pane.scroll.scroll_to_item(end, ScrollStrategy::Nearest);
            return cx.notify();
        };
        // The heading of a group belongs to its first row.
        let heading = index < pane.index && index > 0 && pane.rows[index - 1].key().is_none();
        pane.scroll
            .scroll_to_item(index - usize::from(heading), ScrollStrategy::Nearest);
        pane.index = index;
        pane.selected = pane.rows[index].key();
        self.in_detail = false;
        self.close_composer(cx);
        self.detail.update(cx, |detail, cx| detail.stop_reading(cx));
        self.show_selected(cx);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let row = self.view.row_height();
        let pane = self.pane();
        let mut rest = by.unsigned_abs();
        let mut index = pane.index;
        let mut next = index;
        // Headings do not count.
        while rest > 0 {
            let Some(moved) = next
                .checked_add_signed(by.signum())
                .filter(|ix| *ix < pane.rows.len())
            else {
                break;
            };
            next = moved;
            if pane.rows[next].key().is_some() {
                index = next;
                rest -= 1;
            }
        }
        // Rows that cannot be selected still scroll into view.
        if index == pane.index {
            let scroll = pane.scroll.0.borrow().base_handle.clone();
            let y = scroll.offset().y - px(row * by as f32);
            scroll.set_offset(point(px(0.), y.max(-scroll.max_offset().y).min(px(0.))));
            return cx.notify();
        }
        self.select(index, cx);
    }

    fn page(&self, window: &Window) -> isize {
        let rows = f32::from(window.viewport_size().height - px(160.)) / self.view.row_height();
        (rows as isize - 1).max(1)
    }

    fn go(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_none() && self.view != view {
            self.wave
                .start(self.view as usize, view as usize, window, cx);
        }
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
            let Some(task) = state.tasks.get(&id) else {
                return;
            };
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
        let before_seq = self
            .earlier
            .last()
            .or(state.activity.front())
            .map(|a| a.seq);
        let query = Query::Activity {
            before_seq,
            task_id: None,
            project_id: None,
            limit: None,
        };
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

    fn on_filter(
        &mut self,
        input: &Entity<Input>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                    self.clear_search(cx);
                }
            }
        }
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.pane().filter.text.clear();
        if let Some(input) = self.pane().input.clone() {
            input.update(cx, |input, cx| input.set_text("", cx));
        }
        self.refresh_filtered_rows(cx);
    }

    // Clearing a search can put thousands of rows above the current document. Reveal it
    // only in response to a filter change, so live events never pull the list around.
    fn refresh_filtered_rows(&mut self, cx: &mut Context<Self>) {
        self.sync(cx);
        let pane = self.pane();
        if pane.selected.is_some() {
            pane.scroll
                .scroll_to_item(pane.index, ScrollStrategy::Nearest);
        }
    }

    /// Shows everything in this list again.
    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pane().filter = Filter::default();
        self.clear_search(cx);
        window.focus(&self.focus, cx);
    }

    /// Filters the task list. The other lists only have text.
    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        let pane = &mut self.panes[View::Tasks as usize];
        if let Some(input) = &pane.input {
            input.update(cx, |input, cx| input.set_text(filter.text.clone(), cx));
        }
        (pane.filter, pane.index, pane.selected) = (filter, 0, None);
        pane.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.sync(cx);
    }

    fn edit_filter(
        &mut self,
        edit: impl FnOnce(&mut Filter),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let mut facets: Vec<(SharedString, &str, bool, Edit, Option<Face>)> = vec![
            (
                "My tasks".into(),
                "",
                mine,
                {
                    let me = me.clone();
                    Box::new(move |f| f.member_id = (!mine).then(|| me.clone()))
                },
                None,
            ),
            (
                "Blocked".into(),
                "",
                filter.blocked,
                Box::new(|f| f.blocked ^= true),
                None,
            ),
            (
                "High priority or urgent".into(),
                "",
                filter.min_priority.is_some(),
                {
                    Box::new(|f| {
                        f.min_priority = f.min_priority.is_none().then_some(Priority::High)
                    })
                },
                None,
            ),
            (
                "Show finished".into(),
                "",
                filter.closed,
                Box::new(|f| f.closed ^= true),
                None,
            ),
        ];
        for status in [
            TaskStatus::Open,
            TaskStatus::InProgress,
            TaskStatus::InReview,
            TaskStatus::Done,
        ] {
            let on = filter.status == Some(status);
            let edit: Edit = Box::new(move |f| f.status = (!on).then_some(status));
            facets.push((status_word(status).into(), "Status", on, edit, None));
        }
        let mut projects: Vec<_> = state
            .projects
            .values()
            .filter(|p| p.archived_at.is_none())
            .collect();
        projects.sort_by_cached_key(|p| p.name.to_lowercase());
        for project in projects {
            let (on, id) = (
                filter.project_id.as_ref() == Some(&project.id),
                project.id.clone(),
            );
            let edit: Edit = Box::new(move |f| f.project_id = (!on).then(|| id.clone()));
            facets.push((project.name.clone().into(), "Project", on, edit, None));
        }
        for member in state
            .members
            .values()
            .filter(|m| m.revoked_at.is_none() && m.id != me)
        {
            let (on, id) = (
                filter.member_id.as_ref() == Some(&member.id),
                member.id.clone(),
            );
            let edit: Edit = Box::new(move |f| f.member_id = (!on).then(|| id.clone()));
            facets.push((
                member.name.clone().into(),
                "Person",
                on,
                edit,
                Some(Face::Person(member.id.clone())),
            ));
        }
        let this = cx.weak_entity();
        let items = facets.into_iter().map(|(label, detail, on, edit, face)| {
            let this = this.clone();
            let item = Item::new(label, move |window, cx| {
                this.update(cx, |this, cx| this.edit_filter(&edit, window, cx))
                    .ok();
            });
            Item {
                face,
                ..item.detail(detail).checked(on)
            }
        });
        self.open_palette("Show only", items.collect(), false, window, cx);
    }

    // ------------------------------------------------------------ verbs

    /// Does something to the task on screen, or says why that is not possible.
    fn run(&mut self, verb: Verb, window: &mut Window, cx: &mut Context<Self>) {
        let busy = self.settings.is_some()
            || self
                .composer
                .as_ref()
                .is_some_and(|c| c.read(cx).purpose().is_form());
        let detail = self.detail.read(cx);
        let session = self.session.read(cx);
        let state = session.state();
        let Some(task) = detail
            .task_id()
            .and_then(|id| state.tasks.get(id))
            .filter(|_| !busy)
        else {
            // A project has no verbs of its own, but it can be edited.
            if let (Verb::Edit, Subject::Project(id), false) =
                (verb, detail.subject().clone(), busy)
            {
                self.compose(Purpose::EditProject(id), window, cx);
            }
            return;
        };
        let case = Case {
            session,
            state: &state,
            task,
            about: detail.about(),
        };
        let label = case.label(verb);
        let task_id = task.id.clone();
        match case.offer(verb) {
            Err(why) => {
                let notice = Notice::error(format!("{label}: {why}"));
                self.session
                    .update(cx, |session, cx| session.set_notice(Some(notice), cx));
            }
            Ok(Offer::Now(command)) => {
                let done = done(verb, &command, session.now()).map(|text| match verb {
                    Verb::Complete => Notice::info(text).action("Reopen", move |session, cx| {
                        session.act(
                            Command::ReopenTask {
                                task_id: task_id.clone(),
                            },
                            None,
                            cx,
                        );
                    }),
                    _ => Notice::info(text),
                });
                self.session
                    .update(cx, |session, cx| session.act(command, done, cx));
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
        let Some(task) = state.tasks.get(task_id) else {
            return ("", vec![]);
        };
        let act = |command: Command, cx: &mut App| {
            Session::global(cx).update(cx, |session, cx| session.act(command, None, cx));
        };
        let task_id = task_id.clone();
        match choice {
            Choice::Assignee => {
                let run = move |assignee, _: &mut Window, cx: &mut App| {
                    act(
                        Command::AssignTask {
                            task_id: task_id.clone(),
                            assignee,
                        },
                        cx,
                    );
                };
                let chosen = [task.assignee.clone()];
                (
                    "Who should do it?",
                    palette::people(session, &state, Some("Nobody"), &chosen, run),
                )
            }
            Choice::Project => {
                let run = move |project_id, _: &mut Window, cx: &mut App| {
                    act(
                        Command::MoveTask {
                            task_id: task_id.clone(),
                            project_id,
                        },
                        cx,
                    );
                };
                (
                    "Which project?",
                    palette::projects(&state, Some("No project"), task.project_id.as_ref(), run),
                )
            }
            Choice::Priority => {
                let run = move |priority, _: &mut Window, cx: &mut App| {
                    let (title, body, priority) = (None, None, Some(priority));
                    act(
                        Command::UpdateTask {
                            task_id: task_id.clone(),
                            title,
                            body,
                            priority,
                        },
                        cx,
                    );
                };
                (
                    "How urgent is it?",
                    palette::priorities(Some(task.priority), run),
                )
            }
        }
    }

    // ------------------------------------------------------------ writing

    fn compose(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self
            .composer
            .as_ref()
            .filter(|c| *c.read(cx).purpose() == purpose)
        {
            return window.focus(&open.focus_handle(cx), cx);
        }
        if let Purpose::On(_, Writing::Review(id) | Writing::Answer(id)) = &purpose {
            self.detail
                .update(cx, |detail, cx| detail.turn_to(id.clone(), cx));
        }
        let composer = cx.new(|cx| Composer::new(purpose, self.session.clone(), window, cx));
        cx.subscribe_in(
            &composer,
            window,
            |this, _, event, window, cx| match event {
                ComposeEvent::Close => {
                    this.close_composer(cx);
                    this.sync(cx);
                    window.focus(&this.focus, cx);
                }
                ComposeEvent::Done(event) => this.composed(event, window, cx),
                ComposeEvent::Pick(question, items) => {
                    this.open_palette(*question, items.clone(), false, window, cx);
                }
            },
        )
        .detach();
        window.focus(&composer.focus_handle(cx), cx);
        self.composer = Some(composer);
        cx.notify();
    }

    fn close_composer(&mut self, cx: &mut Context<Self>) {
        if let Some(composer) = self.composer.take()
            && composer.read(cx).has_draft(cx)
        {
            self.session.update(cx, |session, cx| {
                session.set_notice(Some(Notice::info("Draft kept.")), cx)
            });
        }
    }

    fn composed(&mut self, event: &Event, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.take() else {
            return;
        };
        let id = event.op_id.clone();
        let text = match composer.read(cx).purpose() {
            Purpose::NewTask { .. } => {
                self.show_task(id, window, cx);
                "Task created."
            }
            Purpose::NewProject => {
                self.go(View::Projects, window, cx);
                let created = self
                    .pane()
                    .rows
                    .iter()
                    .position(|row| matches!(row, Row::Project(p) if *p == id));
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
            notice = notice.action("Show", move |_, cx| {
                cx.emit(SessionEvent::Show(task_id.clone()))
            });
        }
        self.session
            .update(cx, |session, cx| session.set_notice(Some(notice), cx));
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
            let case = Case {
                session,
                state: &state,
                task,
                about: detail.about(),
            };
            items.extend(
                TABLE
                    .iter()
                    .filter(|(verb, ..)| case.offer(*verb).is_ok())
                    .map(|(verb, ..)| {
                        let verb = *verb;
                        action(case.label(verb), Do(verb)).key(verb.cap())
                    }),
            );
            items.push(action("Read", Read).key("space"));
            items.push(action("Copy as Markdown", CopyMarkdown).key("⇧⌘C"));
        }
        let pane = &self.panes[self.view as usize];
        if let Some(Row::Inbox(item)) = pane.rows.get(pane.index)
            && !item.acked
        {
            items.push(action("Mark as read", Clear).key("X"));
        }
        items.push(action("New task", NewTask).key("N"));
        items.push(action("New project", NewProject).key("⇧N"));
        items.extend(View::ALL.map(|view| action(view.label(), Go(view)).key(view.key())));
        items.push(action("Filter tasks", Facets).key("F"));
        items.push(action("Invite someone", Invite));
        items.push(action("Add an agent", AddAgent));
        items.push(action("Settings", ShowSettings).key("⌘,"));
        let this = cx.weak_entity();
        items.extend(Page::ALL.map(|(page, label)| {
            let this = this.clone();
            let turn = move |window: &mut Window, cx: &mut App| {
                let turn = |this: &mut Self, cx: &mut Context<Self>| {
                    this.show_settings(window, cx)
                        .update(cx, |settings, cx| settings.turn_to(page, cx));
                };
                this.update(cx, turn).ok();
            };
            Item::new(label, turn).detail("Settings")
        }));
        items.push(action("Switch workspace", Workspaces).key("⇧⌘O"));
        if !session.is_online() {
            items.push(action("Reconnect", Reconnect).key("⌘R"));
        }
        #[cfg(feature = "demo")]
        if session.demo().is_some() {
            use crate::demo::Server;
            type DemoStep = (&'static str, fn(&Server));
            let steps: [DemoStep; 3] = [
                ("Demo: next event", Server::next_move),
                ("Demo: go offline", Server::go_offline),
                ("Demo: reconnect", Server::reconnect),
            ];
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
                    this.edit_filter(
                        |f| {
                            *f = Filter {
                                project_id,
                                ..Filter::default()
                            }
                        },
                        window,
                        cx,
                    );
                })
                .ok();
            }
        });
        items.extend(projects.into_iter().map(|item| item.detail("Project")));
        let mut tasks: Vec<_> = state.tasks.values().collect();
        tasks.sort_by_key(|t| (t.status.is_closed(), std::cmp::Reverse(t.updated_at)));
        items.extend(tasks.into_iter().map(|task| {
            let (this, id) = (this.clone(), task.id.clone());
            Item::new(
                format!("{} #{}", task.title, task.number),
                move |window, cx| {
                    this.update(cx, |this, cx| this.show_task(id.clone(), window, cx))
                        .ok();
                },
            )
            .detail(status_word(task.status_at(session.now())))
        }));
        self.open_palette(
            "Find a command, a task or any text",
            items,
            true,
            window,
            cx,
        );
    }

    fn show_workspaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session
            .update(cx, |session, cx| session.refresh_profiles(cx));
        let session = self.session.read(cx);
        let current = session.profile().map(|p| p.id.clone());
        let mut items: Vec<_> = session
            .profiles()
            .iter()
            .cloned()
            .map(|profile| {
                let on = Some(&profile.id) == current.as_ref();
                let host = profile
                    .endpoint
                    .as_ref()
                    .map(|e| e.host().to_owned())
                    .unwrap_or_default();
                Item::new(profile.name.clone(), move |_, cx| {
                    if !on {
                        Session::global(cx)
                            .update(cx, |session, cx| session.open(profile.clone(), cx));
                    }
                })
                .detail(host)
                .checked(on)
            })
            .collect();
        items.push(Item::new("Create or join another workspace", |_, cx| {
            Session::global(cx).update(cx, |session, cx| session.onboard(cx));
        }));
        items.push(action("Invite someone", Invite));
        items.push(action("Settings", ShowSettings).key("⌘,"));
        self.open_palette(
            "Switch workspace, or change this one",
            items,
            false,
            window,
            cx,
        );
    }

    // ------------------------------------------------------------ steps in and out

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Return belongs to the control that has the focus.
        if !self.focus.is_focused(window) || self.settings.is_some() {
            return cx.propagate();
        }
        let pane = self.pane();
        if let Some(Row::Project(id)) = pane.rows.get(pane.index).cloned() {
            return self.edit_filter(
                |f| {
                    *f = Filter {
                        project_id: Some(id),
                        ..Filter::default()
                    }
                },
                window,
                cx,
            );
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
            return self.clear_filter(window, cx);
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
        self.detail
            .update(cx, |detail, cx| detail.toggle_reading(cx));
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
            let command = Command::AckInbox {
                item_ids: vec![item.id.clone()],
            };
            self.session
                .update(cx, |session, cx| session.act(command, None, cx));
        }
    }

    fn resize(&mut self, width: f32, window: &Window, cx: &mut Context<Self>) {
        let most = f32::from(window.viewport_size().width) - DETAIL_MIN;
        let width = width.min(most).max(LIST_MIN);
        self.session.update(cx, |session, cx| {
            session.edit_prefs(|prefs| prefs.list_width = width, cx)
        });
    }

    fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Settings> {
        self.close_composer(cx);
        // Open already, it keeps its page and what is typed there.
        let settings = self.settings.clone();
        let settings = settings
            .unwrap_or_else(|| cx.new(|cx| Settings::new(self.session.clone(), window, cx)));
        self.settings = Some(settings.clone());
        window.focus(&self.focus, cx);
        cx.notify();
        settings
    }

    fn invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings(window, cx)
            .update(cx, |settings, cx| settings.invite(window, cx));
    }

    // ------------------------------------------------------------ drawing

    /// The top line: where to go on the left, and what is always at hand on the right. It also moves the window. What
    /// makes something new stands in the list that it goes to.
    fn strip(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let session = self.session.read(cx);
        let state = session.state();
        let left = if window.is_fullscreen() {
            16.
        } else {
            TRAFFIC_LIGHTS
        };
        // In a narrower window people give way first, then the length of the search field, then the name of the workspace.
        // The words that lead somewhere stay.
        let width = f32::from(window.viewport_size().width);
        let (roomy, narrow) = (width >= 1100., width < 820.);
        let shown = match width {
            ..880. => 0,
            ..1100. => 3,
            _ => PEOPLE_SHOWN,
        };
        let tight = |el: Stateful<Div>| if roomy { el } else { el.px(px(8.)) };

        let tabs = View::ALL.map(|view| {
            let on = self.settings.is_none() && self.view == view;
            let count = (view == View::Inbox && self.waiting > 0).then_some(self.waiting);
            tight(nav(view.label(), view.label(), on))
                .when_some(count, |el, n| {
                    el.gap(px(6.))
                        .aria_label(format!("{}, {n} waiting", view.label()))
                        .child(
                            div()
                                .type_label()
                                .text_color(color::FAINT)
                                .child(n.to_string()),
                        )
                })
                .child(self.wave.source(view as usize))
                .tooltip(tooltip(format!("{}  {}", view.label(), view.key())))
                // Every click on a tab arrives here, also on the open one, and nothing else does.
                .on_click(cx.listener(move |this, _, window, cx| this.go(view, window, cx)))
        });

        let people = if shown == 0 { vec![] } else { session.people() };
        let hidden = people.len().saturating_sub(shown);
        let person = |person: &&Person| {
            let name = session.who(&state, &person.actor);
            let doing = match person.status {
                PresenceStatus::Working => "is working",
                PresenceStatus::Online => "is here",
                PresenceStatus::Idle => "is away",
            };
            let task = person.task_id.as_ref().and_then(|id| state.tasks.get(id));
            let about = match task {
                Some(task) => format!("{name} {doing} on {}", war_core::snippet(&task.title, 60)),
                None => format!("{name} {doing}"),
            };
            let task_id = person.task_id.clone().filter(|_| task.is_some());
            div()
                .id(SharedString::from(format!(
                    "person-{}",
                    person.actor.principal_id()
                )))
                .role(gpui::Role::Image)
                .aria_label(about.clone())
                .tooltip(tooltip(about))
                // Always there, so that the focus moves nothing. It has the shape of the portrait.
                .border_1()
                .border_color(gpui::transparent_black())
                .rounded_full()
                .child(Face::actor(&person.actor).draw(session, 24.))
                .when_some(task_id, |el, id| {
                    el.role(gpui::Role::Button)
                        .tab_stop(true)
                        .focusable()
                        .focus_visible(|s| s.border_color(color::ACTION))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_task(id.clone(), window, cx)
                        }))
                })
        };
        let people = (!people.is_empty()).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .mr(px(8.))
                .children(people.iter().take(shown).map(person))
                .when(hidden > 0, |el| {
                    el.child(
                        div()
                            .type_label()
                            .text_color(color::FAINT)
                            .child(format!("+{hidden}")),
                    )
                })
        });

        let connection = match session.status() {
            Status::Ready => None,
            Status::Connecting { .. } => Some(
                div()
                    .id("connecting")
                    .role(gpui::Role::Status)
                    .aria_label("Connecting")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(7.))
                    .mr(px(6.))
                    .text_color(color::MUTED)
                    .child(orb("connecting", Orb::Connecting, OrbSize::Inline))
                    .when(!narrow, |el| el.child("Connecting"))
                    .into_any_element(),
            ),
            Status::Offline { .. } | Status::Closed { .. } => {
                let label = if roomy {
                    "Offline. Reconnect"
                } else {
                    "Offline"
                };
                let button = Button::new("reconnect", label)
                    .danger()
                    .on_click(dispatch(Reconnect));
                Some(hint("Try to connect again  ⌘R", button).into_any_element())
            }
        };

        // Also for a single workspace, because the next one is created or joined from here.
        let name = state.workspace.as_ref().map_or("", |w| &w.name).to_owned();
        let workspace = tab("workspace", "", false)
            .layout_probe("workspace")
            .role(gpui::Role::Button)
            .aria_label(format!("Switch workspace: {name}"))
            .flex_shrink(1.)
            .min_w(px(60.))
            .max_w(px(200.))
            .tooltip(tooltip(format!("{name}. Switch workspace  ⇧⌘O")))
            .on_click(dispatch(Workspaces))
            // Text directly in a flex row is cut without an ellipsis.
            .child(div().min_w_0().truncate().child(if narrow {
                "Workspace".to_owned()
            } else {
                name
            }));
        // It looks like the field that it opens.
        let search = tab("search", "Search", false)
            .role(gpui::Role::Button)
            .aria_label("Search and commands")
            .justify_between()
            .gap(px(10.))
            .pl(px(10.))
            .bg(color::HOVER)
            .border_color(color::FRAME)
            // Shorter by all that it can be before the name of the workspace loses a letter.
            .when(!narrow, |el| {
                el.w(px(220.)).flex_shrink(9999.).child(keycap("⌘K"))
            })
            .tooltip(tooltip("Find a task, a text or a command  ⌘K"))
            .on_click(dispatch(Commands));
        let settings = tight(nav("settings", "Settings", self.settings.is_some()))
            .layout_probe("settings")
            .role(gpui::Role::Button)
            .tooltip(tooltip("You, members, agents and this workspace  ⌘,"))
            .on_click(dispatch(ShowSettings));

        div()
            .flex()
            .flex_none()
            .items_center()
            .h(BAR)
            .child(drag_area().w(px(left)))
            .child(
                div()
                    .id("views")
                    .layout_probe("views")
                    .role(gpui::Role::TabList)
                    .aria_label("Views")
                    .flex()
                    .flex_none()
                    .gap(px(if roomy { 4. } else { 2. }))
                    .children(tabs),
            )
            .child(drag_area().flex_1().min_w(px(16.)))
            .child(
                div()
                    .layout_probe("tools")
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(if narrow { 2. } else { 8. }))
                    .pr(px(12.))
                    .children(connection)
                    .children(people)
                    .child(workspace)
                    .child(search)
                    .child(settings),
            )
    }

    /// A list, and above it what makes it shorter or adds to it.
    fn list(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = self.view;
        let session = self.session.read(cx);
        let me = session.me().member_id.clone();
        let archived = session
            .state()
            .projects
            .values()
            .any(|p| p.archived_at.is_some());
        let roomy = session.prefs.list_width >= 380.;
        let (count, filter) = (self.pane().rows.len(), self.pane().filter.clone());
        let search = self.pane().input.clone().map(|input| {
            let handle = input.focus_handle(cx);
            let focused = handle.is_focused(window);
            let typed = !filter.text.is_empty();
            field(focused)
                .id("filter")
                .flex_1()
                .when(!focused, |el| el.tooltip(tooltip("Filter this list  ⌘F")))
                .on_click(move |_, window, cx| window.focus(&handle, cx))
                .child(
                    icon(
                        Icon::Search,
                        if focused || typed {
                            color::TEXT
                        } else {
                            color::FAINT
                        },
                    )
                    .size(GLYPH),
                )
                .child(div().flex_1().min_w_0().child(input.clone()))
                .when(typed, |el| {
                    let clear = tab("clear-text", "Clear", false)
                        .role(gpui::Role::Button)
                        .h(px(20.))
                        .px(px(6.))
                        .mr(px(-6.));
                    el.child(clear.on_click(cx.listener(move |this, _, window, cx| {
                        this.clear_search(cx);
                        window.focus(&input.focus_handle(cx), cx);
                    })))
                })
        });
        let add = |button: Button, about: &'static str, key: &'static str| {
            hint(about, if roomy { button.key(key) } else { button })
        };
        let new = match view {
            View::Projects => {
                let button = Button::new("new-project", "New project");
                let button = button.on_click(dispatch(NewProject));
                Some(add(button, "Create a project  ⇧N", "⇧N"))
            }
            View::Tasks => {
                let button = Button::new("new-task", "New task").on_click(dispatch(NewTask));
                Some(add(button, "Write a new task  N", "N"))
            }
            View::Inbox | View::Activity => None,
        };

        let clear = |label| {
            let button = Button::new("clear", label)
                .on_click(cx.listener(|this, _, window, cx| this.clear_filter(window, cx)));
            hint("Show everything in this list", button)
        };
        let mut tools: Vec<AnyElement> = vec![];
        if view == View::Projects && archived {
            let toggle =
                switch("Show archived", filter.closed).on_click(cx.listener(|this, _, _, cx| {
                    this.pane().filter.closed ^= true;
                    this.refresh_filtered_rows(cx);
                }));
            tools.push(toggle.into_any_element());
        }
        if view == View::Tasks {
            let mine = filter.member_id.as_ref() == Some(&me);
            let my_tasks =
                switch("My tasks", mine).on_click(cx.listener(move |this, _, window, cx| {
                    let member_id = (!mine).then(|| me.clone());
                    this.edit_filter(|f| f.member_id = member_id, window, cx);
                }));
            let finished = switch("Show finished", filter.closed).on_click(cx.listener(
                |this, _, window, cx| {
                    this.edit_filter(|f| f.closed ^= true, window, cx);
                },
            ));
            let add = Button::new("facets", "Add filter")
                .quiet()
                .on_click(dispatch(Facets));
            let add = hint("By status, priority, project or person  F", add);
            tools.extend([
                my_tasks.into_any_element(),
                finished.into_any_element(),
                add.into_any_element(),
            ]);
            tools.extend(self.chips(&filter, mine, cx));
            // With nothing to list, the button is below, beside the reason.
            if count > 0
                && filter
                    != (Filter {
                        text: filter.text.clone(),
                        ..Filter::default()
                    })
            {
                tools.push(clear("Clear filters").into_any_element());
            }
        }

        let body = if count == 0 {
            let project = Filter {
                project_id: filter.project_id.clone(),
                ..Filter::default()
            };
            let (why, label) = match view {
                View::Projects => ("No project matches.", "Clear filter"),
                View::Tasks if filter == project => {
                    ("This project has no open tasks.", "Show all tasks")
                }
                View::Tasks => ("No task matches these filters.", "Clear filters"),
                // Without a filter, Activity never gets here.
                View::Inbox | View::Activity => ("Nothing in your inbox matches.", "Clear filter"),
            };
            div()
                .px(px(19.))
                .pt(px(8.))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(12.))
                .text_color(color::MUTED)
                .child(why)
                .child(clear(label))
                .into_any_element()
        } else {
            let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                this.rows(range, cx)
            });
            let rows = uniform_list(view.label(), count, rows)
                .track_scroll(&self.pane().scroll)
                .size_full();
            div()
                .id("list")
                .role(gpui::Role::List)
                .aria_label(view.label())
                .size_full()
                .child(rows)
                .into_any_element()
        };
        // The field is as wide as the highlight of a row, so that its text starts where theirs does.
        let line = || div().flex().flex_none().items_center().px(px(8.));
        div()
            .layout_probe("list")
            .size_full()
            .flex()
            .flex_col()
            .map(|el| match search {
                Some(search) => el.child(
                    line()
                        .key_context("Filter")
                        .h(BAR)
                        .gap(px(8.))
                        .child(search)
                        .children(new),
                ),
                // The first line stands level with the head of the document.
                None => el.pt((BAR - px(view.row_height())) / 2.),
            })
            .when(!tools.is_empty(), |el| {
                el.child(line().flex_wrap().gap(px(6.)).pb(px(8.)).children(tools))
            })
            .child(div().layout_probe("rows").flex_1().min_h_0().child(body))
    }

    /// The facets that hold now, each with a way to take it away.
    fn chips(&self, filter: &Filter, mine: bool, cx: &Context<Self>) -> Vec<AnyElement> {
        let session = self.session.read(cx);
        let state = session.state();
        type Chip = (String, Option<Face>, fn(&mut Filter));
        let mut chips: Vec<Chip> = vec![];
        if let Some(project) = filter
            .project_id
            .as_ref()
            .and_then(|id| state.projects.get(id))
        {
            chips.push((project.name.clone(), None, |f| f.project_id = None));
        }
        if let Some(member) = filter
            .member_id
            .as_ref()
            .filter(|_| !mine)
            .and_then(|id| state.members.get(id))
        {
            chips.push((
                member.name.clone(),
                Some(Face::Person(member.id.clone())),
                |f| f.member_id = None,
            ));
        }
        if let Some(status) = filter.status {
            chips.push((status_word(status).into(), None, |f| f.status = None));
        }
        if filter.blocked {
            chips.push(("Blocked".into(), None, |f| f.blocked = false));
        }
        if filter.min_priority.is_some() {
            chips.push(("High or urgent".into(), None, |f| f.min_priority = None));
        }
        let chip = |(index, (label, face, clear)): (usize, Chip)| {
            let remove = IconButton::new(
                ("chip", index),
                Icon::Cross,
                format!("Remove the filter {label}"),
            );
            div()
                .id(("filter", index))
                .max_w_full()
                .flex()
                .items_center()
                .h(px(28.))
                .pl(px(10.))
                .rounded(RADIUS)
                .bg(color::FRAME)
                .children(face.map(|face| face.draw(session, SMALL).mr(px(6.))))
                .child(one_line("label", label))
                .child(remove.on_click(
                    cx.listener(move |this, _, window, cx| this.edit_filter(clear, window, cx)),
                ))
                .into_any_element()
        };
        chips.into_iter().enumerate().map(chip).collect()
    }

    fn rows(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self
            .pane()
            .rows
            .get(range.clone())
            .is_some_and(|rows| rows.contains(&Row::Earlier))
        {
            self.load_earlier(cx);
        }
        let active = !self.scrolls_detail(cx);
        let session = self.session.read(cx);
        let state = session.state();
        let scene = Scene {
            session,
            state: &state,
            now: session.now(),
            live: &self.live,
        };
        let pane = &self.panes[self.view as usize];
        let rows = range.filter_map(|index| Some((index, pane.rows.get(index)?)));
        rows.map(|(index, item)| {
            let selected = pane.selected.is_some() && index == pane.index;
            let row = scene.row(index, item, selected);
            let slot = div()
                .w_full()
                .h(px(self.view.row_height()))
                .px(px(8.))
                .py(px(1.));
            if item.key().is_none() {
                return slot.child(row).into_any_element();
            }
            // The selection fades while the keys belong to the document.
            slot.child(
                row.when(selected && !active, |el| el.bg(color::HOVER))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        window.focus(&this.focus, cx);
                        this.select(index, cx);
                        if event.click_count() == 2 {
                            this.open(window, cx);
                        }
                    })),
            )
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
        let admin = state
            .members
            .get(&session.me().member_id)
            .is_some_and(|m| m.role == Role::Admin);
        let (title, text) = match self.view {
            View::Inbox | View::Tasks if fresh => (
                "Start with a task",
                "People and agents claim it, submit work, and review each other.",
            ),
            View::Inbox => (
                "Nothing needs you",
                "Assignments, reviews and questions for you appear here.",
            ),
            View::Tasks => (
                "Everything is done",
                "Finished tasks are kept, with all their work.",
            ),
            View::Projects => (
                "No projects yet",
                "A project keeps the tasks for one goal together.",
            ),
            View::Activity => (
                "Nothing has happened yet",
                "Everything that people and agents do appears here.",
            ),
        };
        let button = |label: &'static str, main: bool| {
            let button = Button::new(label, label);
            if main { button.primary() } else { button }
        };
        let new_task = |main| {
            let button = button("Create task", main)
                .key("N")
                .on_click(dispatch(NewTask));
            hint("Write a new task  N", button).into_any_element()
        };
        let buttons = match self.view {
            View::Inbox if !fresh => vec![
                new_task(false),
                hint(
                    "Tasks  3",
                    button("See all tasks", false).on_click(dispatch(Go(View::Tasks))),
                )
                .into_any_element(),
            ],
            View::Tasks if !fresh => {
                let closed = cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.edit_filter(|f| f.closed = true, window, cx);
                });
                vec![
                    new_task(true),
                    button("Show finished tasks", false)
                        .on_click(closed)
                        .into_any_element(),
                ]
            }
            View::Projects => {
                let button = button("Create project", true)
                    .key("⇧N")
                    .on_click(dispatch(NewProject));
                vec![hint("Create project  ⇧N", button).into_any_element()]
            }
            _ => {
                let invite =
                    cx.listener(|this, _: &ClickEvent, window, cx| this.invite(window, cx));
                let invite = button("Invite someone", false).on_click(invite);
                [new_task(true)]
                    .into_iter()
                    .chain(admin.then(|| invite.into_any_element()))
                    .collect()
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
            .child(
                one_line("about", text)
                    .mt(px(6.))
                    .max_w_full()
                    .px(px(24.))
                    .text_color(color::MUTED),
            )
            .child(div().mt(px(22.)).flex().gap(px(8.)).children(buttons))
            .into_any_element()
    }

    /// The latest notice, above everything in the corner below the list.
    fn toast(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let session = self.session.read(cx);
        let notice = session.notice()?;
        let (glyph, tint) = if notice.failed {
            (Icon::AlertCircle, color::ACTION)
        } else {
            (Icon::Check, color::MUTED)
        };
        // An error is never cut.
        let text = match notice.failed {
            true => div().id("text").min_w_0().child(notice.text.clone()),
            false => one_line("text", notice.text.clone()),
        };
        let toast = div()
            .id("notice")
            .role(if notice.failed {
                gpui::Role::Alert
            } else {
                gpui::Role::Status
            })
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
            .child(text.flex_1().mr(px(6.)))
            .children(notice.action.as_ref().map(|(label, _)| {
                Button::new("notice-action", label.clone()).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.session
                            .update(cx, |session, cx| session.run_notice_action(cx));
                        window.focus(&this.focus, cx);
                    },
                ))
            }))
            .child(
                IconButton::new("dismiss", Icon::Cross, "Dismiss").on_click(cx.listener(
                    |this, _, window, cx| {
                        this.session
                            .update(cx, |session, cx| session.set_notice(None, cx));
                        window.focus(&this.focus, cx);
                    },
                )),
            );
        // The buttons of a page stay free.
        let page = self
            .composer
            .as_ref()
            .is_some_and(|c| c.read(cx).purpose().is_form());
        let foot = if page { PAGE_FOOT } else { px(0.) };
        Some(
            toast.with_spring("notice-in", settle(true).from(false), move |el, shown| {
                let shown = shown.0.clamp(0., 1.);
                el.opacity(shown).bottom(foot + px(8. + 8. * shown))
            }),
        )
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
            let archived = state
                .projects
                .get(id)
                .is_some_and(|p| p.archived_at.is_some());
            let task = Button::new("task", "Add task").on_click(dispatch(NewTask));
            let mut buttons =
                vec![hint("Write a task for this project  N", task).into_any_element()];
            if session.check(&state, change(None)).is_ok() {
                let edit = Button::new("edit", "Edit")
                    .quiet()
                    .on_click(dispatch(Do(Verb::Edit)));
                buttons.push(hint("Edit  E", edit).into_any_element());
                let archive = change(Some(!archived));
                let label = if archived { "Bring back" } else { "Archive" };
                let button = Button::new("archive", label).quiet().on_click(cx.listener(
                    move |this, _, _, cx| {
                        let archive = archive.clone();
                        this.session
                            .update(cx, |session, cx| session.act(archive, None, cx));
                    },
                ));
                buttons.push(button.into_any_element());
            }
            return Some(row(true, buttons, session.is_sending(id)));
        }
        let task = detail.task_id().and_then(|id| state.tasks.get(id))?;
        let case = Case {
            session,
            state: &state,
            task,
            about: detail.about(),
        };
        let primary = case.primary();
        let button = |verb: Verb| {
            let button = Button::new(("verb", verb as usize), case.label(verb));
            let button = if Some(verb) == primary {
                button.primary()
            } else {
                button.quiet()
            };
            hint(verb.hint(), button.on_click(dispatch(Do(verb)))).into_any_element()
        };
        let mut buttons: Vec<_> = case.bar().into_iter().map(button).collect();
        buttons.push(
            IconButton::new("more", Icon::MoreHorizontal, "Everything you can do  ⌘K")
                .on_click(dispatch(Commands))
                .into_any_element(),
        );
        Some(row(
            primary.is_some(),
            buttons,
            session.is_sending(&task.id),
        ))
    }

    /// The right side: what is selected, and below it the text being written or the actions.
    fn detail_pane(&self, window: &Window, cx: &Context<Self>) -> Div {
        let pane = div().flex_1().min_w_0().h_full().flex().flex_col();
        if *self.detail.read(cx).subject() == Subject::Nothing {
            let faint = Hsla::from(color::TEXT).opacity(0.1);
            return pane
                .items_center()
                .justify_center()
                .child(mark(px(200.), faint));
        }
        pane.child(
            div().flex_1().min_h_0().w_full().child(
                self.detail
                    .clone()
                    .cached(StyleRefinement::default().size_full()),
            ),
        )
        .child(separator())
        .map(|el| {
            match self
                .composer
                .as_ref()
                .filter(|c| !c.read(cx).purpose().is_form())
            {
                Some(composer) => el.child(
                    div()
                        .flex_none()
                        .max_h(gpui::relative(0.7))
                        .child(composer.clone()),
                ),
                None => el.children(self.actions(window, cx)),
            }
        })
    }

    fn body(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(settings) = &self.settings {
            return div()
                .flex_1()
                .min_h_0()
                .child(settings.clone())
                .into_any_element();
        }
        let empty = self.is_empty();
        // A document stays while somebody works on it.
        if empty && (!self.is_pinned(cx) || *self.detail.read(cx).subject() == Subject::Nothing) {
            // Behind a sheet, the page of an empty view would offer the same thing once more.
            return if self.composer.is_some() {
                div().flex_1().into_any_element()
            } else {
                self.nothing(cx)
            };
        }
        if self.solo {
            let list = div()
                .size_full()
                .max_w(px(850.))
                .mx_auto()
                .child(self.list(window, cx));
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(px(16.))
                .child(list)
                .into_any_element();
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
            .child(
                div()
                    .w(width)
                    .h_full()
                    .flex_none()
                    .child(self.list(window, cx)),
            )
            .with_spring("list", settle(!alone), move |el, open| {
                el.w(width * open.0.clamp(0., 1.))
            });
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
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<Divider>, window, cx| {
                    this.resize(
                        f32::from(event.event.position.x - event.bounds.left()),
                        window,
                        cx,
                    );
                }),
            )
            .child(list)
            .when(!alone, |el| el.child(handle))
            .child(self.detail_pane(window, cx))
            .into_any_element()
    }
}

/// Something that a list shows or leaves out: outlined, and filled while it is on.
fn switch(label: &'static str, on: bool) -> Stateful<Div> {
    let button = nav(label, label, on)
        .h(px(28.))
        .px(px(9.))
        .role(gpui::Role::Button);
    let button = button.aria_toggled(if on {
        gpui::Toggled::True
    } else {
        gpui::Toggled::False
    });
    button.when(!on, |el| el.border_color(color::FRAME))
}

/// For `on_click`: does what the key for it does.
pub fn dispatch(
    action: impl gpui::Action + Clone,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| window.dispatch_action(Box::new(action.clone()), cx)
}

/// The same for the palette.
fn action(label: impl Into<SharedString>, action: impl gpui::Action + Clone) -> Item {
    Item::new(label, move |window, cx| {
        window.dispatch_action(Box::new(action.clone()), cx)
    })
}

/// What a command without a form reports back. Only what the screen does not show anyway.
fn done(verb: Verb, command: &Command, now: i64) -> Option<String> {
    let until = |lease: &Option<i64>| {
        time::short(now + lease.unwrap_or(war_core::limits::LEASE_DEFAULT_MS))
    };
    Some(match command {
        Command::ClaimTask { lease_ms, .. } => format!("Yours until {}.", until(lease_ms)),
        Command::ClaimReview { lease_ms, .. } => {
            format!("You review it. Others wait until {}.", until(lease_ms))
        }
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
        // Forms and settings can show secrets, such as invitations. The wave must not remember those.
        let form = self
            .composer
            .as_ref()
            .is_some_and(|c| c.read(cx).purpose().is_form());
        let private = palette.is_some() || form || self.settings.is_some();
        div()
            .key_context("Room")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, action: &Go, window, cx| this.go(action.0, window, cx)))
            .on_action(cx.listener(|this, action: &Do, window, cx| this.run(action.0, window, cx)))
            .on_action(
                cx.listener(|this, action: &Choose, window, cx| this.run(action.0, window, cx)),
            )
            .on_action(cx.listener(|this, _: &Up, _, cx| {
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll(px(-64.), cx)),
                    false => this.step(-1, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &Down, _, cx| {
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll(px(64.), cx)),
                    false => this.step(1, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &PageUp, window, cx| {
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll_page(-1., cx)),
                    false => this.step(-this.page(window), cx),
                }
            }))
            .on_action(cx.listener(|this, _: &PageDown, window, cx| {
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll_page(1., cx)),
                    false => this.step(this.page(window), cx),
                }
            }))
            .on_action(cx.listener(|this, _: &Home, _, cx| {
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll_to_end(false, cx)),
                    false => this.select(0, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &End, _, cx| {
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll_to_end(true, cx)),
                    false => this.select(usize::MAX, cx),
                }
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
                this.detail
                    .update(cx, |detail, cx| detail.copy_markdown(cx));
            }))
            .on_action(cx.listener(|this, _: &Clear, _, cx| this.clear(cx)))
            .on_action(cx.listener(|this, _: &Commands, window, cx| this.show_commands(window, cx)))
            .on_action(
                cx.listener(|this, _: &Workspaces, window, cx| this.show_workspaces(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Facets, window, cx| this.pick_facet(window, cx)))
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                let Some(input) = this.pane().input.clone() else {
                    return this.show_commands(window, cx);
                };
                if this.settings.take().is_some() || this.detail.read(cx).is_reading() {
                    this.go(this.view, window, cx);
                }
                window.focus(&input.focus_handle(cx), cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NewTask, window, cx| this.new_task(window, cx)))
            .on_action(cx.listener(|this, _: &NewProject, window, cx| {
                this.compose(Purpose::NewProject, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowSettings, window, cx| {
                drop(this.show_settings(window, cx))
            }))
            .on_action(cx.listener(|this, _: &Invite, window, cx| this.invite(window, cx)))
            .on_action(cx.listener(|this, _: &AddAgent, window, cx| {
                this.show_settings(window, cx)
                    .update(cx, |settings, cx| settings.add_agent(window, cx));
            }))
            .on_action(cx.listener(|this, _: &Narrower, window, cx| {
                let width = this.session.read(cx).prefs.list_width;
                this.resize(width - 40., window, cx);
            }))
            .on_action(cx.listener(|this, _: &Wider, window, cx| {
                let width = this.session.read(cx).prefs.list_width;
                this.resize(width + 40., window, cx);
            }))
            .child(self.strip(window, cx))
            .child(body)
            .child(
                div()
                    .absolute()
                    .top(BAR)
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .child(self.wave.area(private)),
            )
            .children(
                self.composer
                    .clone()
                    .filter(|c| c.read(cx).purpose().is_form()),
            )
            .children(self.toast(cx))
            .children(palette)
    }
}
