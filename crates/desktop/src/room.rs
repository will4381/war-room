//! Objectives, tasks and the personal queue share one workspace and keyboard focus.

mod briefing;
mod navigation;
mod operations;
mod planning;
use operations::{MAP, Surface};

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
    Button, Icon, IconButton, RADIUS, Type, color, field, icon, keycap, mark, mark_reveal,
    orb::{Orb, OrbSize, orb},
    tab, text_tab, tooltip,
};

use crate::{
    app::drag_area,
    compose::{ComposeEvent, Composer, PAGE_FOOT, Purpose},
    detail::{Detail, DetailEvent, Subject},
    input::{Input, InputEvent},
    keys::*,
    layout_probe::LayoutProbe,
    lists::{self, Filter, Row, Scene, View},
    look::{GLYPH, hint, leading, one_line},
    palette::{Item, Palette},
    portraits::{Face, SMALL},
    session::{Notice, Person, Session, SessionEvent, status_word},
    settings::{Section, Settings},
    time,
    verbs::{Case, Do, TABLE, Verb},
    wave::Wave,
};

const LIST_MIN: f32 = 300.;
const DETAIL_MIN: f32 = 400.;
/// The height of every line of tools: the filter of a list, the head of a document.
pub const BAR: Pixels = px(48.);
const PEOPLE_SHOWN: usize = 5;
/// Keep a little space at both ends of the divider.
const DIVIDER_INSET: Pixels = px(14.);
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
    panes: [Pane; View::ALL.len()],
    last_objective: Option<Id>,
    last_step: Option<Id>,
    from_tree: bool,
    /// Back from an invitation or the inbox should restore the tree, even
    /// though there's still a task list mounted underneath the workspace.
    return_to_tree: bool,
    /// Personal requests, including decisions, reviews and blocked agent runs.
    waiting: Vec<war_core::intel::Attention>,
    // The queue keeps its scroll position while a task is open.
    from_queue: Option<gpui::ScrollHandle>,
    requests: lists::Requests,
    catch_up: Option<briefing::Shortcut>,
    /// Nothing in the list on screen has a document to show beside it.
    solo: bool,
    detail: Entity<Detail>,
    /// Arrow keys scroll the detail instead of moving the selection.
    in_detail: bool,
    composer: Option<Entity<Composer>>,
    /// The list on top of everything, and what had the focus before.
    palette: Option<(Entity<Palette>, Option<FocusHandle>)>,
    settings: Option<Entity<Settings>>,
    surface: Option<Surface>,
    under_operators: Option<Surface>,
    live: HashSet<Id>,
    /// Activity from before the state, newest first.
    earlier: Vec<Activity>,
    more: bool,
    loading_earlier: Option<Task<()>>,
    navigation: Option<Task<()>>,
    /// Carries one view into the next.
    wave: Wave,
}

impl Focusable for Room {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match (&self.palette, &self.composer, &self.settings) {
            (Some((palette, _)), _, _) => palette.focus_handle(cx),
            (None, Some(composer), _) => composer.focus_handle(cx),
            (None, None, _) if self.surface.is_some() => self.surface_focus(cx),
            (None, None, Some(settings)) => settings.focus_handle(cx),
            (None, None, None) => self.focus.clone(),
        }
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

        let placeholders = [Some("Search tasks"), Some("Search inbox"), None];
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
        cx.subscribe_in(&detail, window, |this, _, event, window, cx| match event {
            DetailEvent::Deploy(id) => this.go_operators(Some(id.clone()), window, cx),
            DetailEvent::Refocus => this.refocus(window, cx),
        })
        .detach();
        let mut this = Self {
            session,
            focus: cx.focus_handle(),
            view: View::Tasks,
            last_objective: None,
            last_step: None,
            from_tree: false,
            return_to_tree: false,
            panes,
            waiting: Vec::new(),
            from_queue: None,
            requests: lists::Requests::new(),
            catch_up: None,
            solo: false,
            detail,
            in_detail: false,
            composer: None,
            palette: None,
            settings: None,
            surface: None,
            under_operators: None,
            live: HashSet::new(),
            earlier: vec![],
            more: true,
            loading_earlier: None,
            navigation: None,
            wave: Wave::default(),
        };
        this.open_objectives(None, false, window, cx);
        this.sync(cx);
        this
    }

    fn pane(&mut self) -> &mut Pane {
        &mut self.panes[self.view as usize]
    }

    /// Where keys go when the control that had them is gone.
    pub fn refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle(cx), cx);
    }

    /// Rebuilds the list on screen after a change, and keeps the selection where it was.
    fn sync(&mut self, cx: &mut Context<Self>) {
        self.refresh_viewers(cx);
        let session = self.session.read(cx);
        let (state, view) = (session.state(), self.view);
        for surface in [&mut self.surface, &mut self.under_operators] {
            if let Some(Surface::Briefing { recap, .. }) = surface {
                *recap = briefing::recap(session, &state);
            }
        }
        let pane = &self.panes[view as usize];
        let more = self.more && state.activity.front().is_some_and(|a| a.seq > 1);
        let inbox = war_core::inbox(&state, session.me(), session.now(), false);
        self.requests = lists::personal_requests(session, &state, &inbox);
        let rows = lists::rows(
            view,
            session,
            &state,
            &pane.filter,
            &self.earlier,
            more,
            &self.requests,
        );
        let requests = war_core::intel::requests(&state, inbox, session.me(), session.now());
        self.waiting = briefing::requests(session, &state, &requests)
            .into_iter()
            .cloned()
            .collect();
        if view == View::Inbox {
            self.catch_up = briefing::shortcut(session, &state);
        }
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
        // Opening an objective shouldn't fetch a submission from the hidden task list.
        if self.surface.is_none() && self.settings.is_none() && !self.is_pinned(cx) {
            self.show_selected(cx);
        }
        cx.notify();
    }

    fn is_pinned(&self, cx: &App) -> bool {
        self.in_detail
            || self.palette.is_some()
            || self.composer.is_some()
            || self.detail.read(cx).is_writing()
            || self.detail.read(cx).is_reading()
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
            Some(Row::Event(event)) if let Some(id) = &event.task_id => {
                (Subject::Task(id.clone()), Some(event.subject_id.clone()))
            }
            _ => (Subject::Nothing, None),
        };
        self.detail
            .update(cx, |detail, cx| detail.show(subject, about, cx));
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.navigation = None;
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
        let moved = pane.index != index;
        pane.index = index;
        pane.selected = pane.rows[index].key();
        if moved {
            crate::audio::play(crate::audio::Cue::Select, cx);
        }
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
        self.from_tree = false;
        self.from_queue = None;
        self.return_to_tree = false;
        self.navigation = None;
        self.palette = None;
        if self.view != view || self.settings.is_some() || self.surface.is_some() {
            crate::audio::play(crate::audio::Cue::Navigate, cx);
        }
        self.transition_to(view.wave_index(), window, cx);
        self.leave_surface(cx);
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
        let from_tree = matches!(self.surface, Some(Surface::Map(_)));
        let queue = match &self.surface {
            Some(Surface::Briefing {
                scroll,
                updates: false,
                ..
            }) => Some(scroll.clone()),
            _ => None,
        };
        let view = if from_tree || queue.is_some() {
            View::Tasks
        } else {
            self.view
        };
        self.go(view, window, cx);
        let mut index = here(self.pane());
        if index.is_none() {
            let state = self.session.read(cx).state();
            let Some(task) = state.tasks.get(&id) else {
                return;
            };
            let filter = Filter {
                closed: task.status.is_closed(),
                ..Filter::default()
            };
            self.set_filter(filter, cx);
            self.go(View::Tasks, window, cx);
            index = here(self.pane());
        }
        if let Some(index) = index {
            self.select(index, cx);
            self.in_detail = self.view == View::Inbox;
            self.from_tree = from_tree;
            self.from_queue = queue;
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
        let mut goals: Vec<_> = state.strategy.objectives.values().collect();
        goals.sort_by_cached_key(|goal| goal.title.to_lowercase());
        for goal in goals {
            let on = filter.objective_id.as_ref() == Some(&goal.id);
            let id = goal.id.clone();
            let edit: Edit = Box::new(move |f| {
                f.project_id = None;
                f.objective_id = (!on).then(|| id.clone());
            });
            facets.push((goal.title.clone().into(), "Objective", on, edit, None));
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
    fn run(
        &mut self,
        verb: Verb,
        shown: Option<&Command>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let busy = self.settings.is_some()
            || self.surface.is_some()
            || self.composer.is_some()
            || self.palette.is_some();
        let detail = self.detail.read(cx);
        let session = self.session.read(cx);
        let state = session.state();
        let Some(task) = detail
            .task_id()
            .and_then(|id| state.tasks.get(id))
            .filter(|_| !busy)
        else {
            return;
        };
        let case = Case {
            session,
            state: &state,
            task,
            about: detail.about(),
        };
        let label = shown.map_or_else(|| verb.label(), |command| verb.label_for(command));
        match case.offer(verb) {
            Err(why) => {
                let notice = Notice::error(format!("{label}: {why}"));
                self.session
                    .update(cx, |session, cx| session.set_notice(Some(notice), cx));
            }
            // A review can disappear while the menu is open. Never claim the task in its place.
            Ok(command) if shown.is_some_and(|prior| *prior != command) => {
                self.session.update(cx, |session, cx| {
                    session.set_notice(
                        Some(Notice::info(
                            "This work changed. Check the available claims again.",
                        )),
                        cx,
                    )
                });
            }
            Ok(command) => {
                let notice = done(&command, session.now()).map(Notice::info);
                self.session
                    .update(cx, |session, cx| session.act(command, notice, cx));
                window.focus(&self.focus, cx);
            }
        }
    }

    // ------------------------------------------------------------ writing

    fn compose(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        if let Some(open) = self
            .composer
            .as_ref()
            .filter(|c| *c.read(cx).purpose() == purpose)
        {
            return window.focus(&open.focus_handle(cx), cx);
        }
        let composer = cx.new(|cx| Composer::new(purpose, self.session.clone(), window, cx));
        cx.subscribe_in(
            &composer,
            window,
            |this, _, event, window, cx| match event {
                ComposeEvent::Close => {
                    this.close_composer(cx);
                    this.sync(cx);
                    this.refocus(window, cx);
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
        if self.composer.take().is_none() {
            return;
        }
        let id = event
            .activity
            .task_id
            .clone()
            .unwrap_or_else(|| event.op_id.clone());
        let state = self.session.read(cx).state();
        if let Some(Surface::Map(tree)) = &self.surface
            && let Some(goal) = state
                .strategy
                .plans
                .get(&id)
                .and_then(|p| p.objective_id.clone())
        {
            tree.update(cx, |tree, cx| tree.show_step(goal, Some(id), cx));
            self.refocus(window, cx);
        } else {
            self.show_task(id, window, cx);
        }
        self.sync(cx);
    }

    fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let objective_id = match &self.surface {
            Some(Surface::Map(tree)) => tree.read(cx).editable_objective(cx),
            None if self.view == View::Tasks => self.pane().filter.objective_id.clone(),
            _ => None,
        };
        self.compose(
            Purpose::NewTask {
                objective_id,
                after: None,
            },
            window,
            cx,
        );
    }

    fn new_objective(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_composer(cx);
        self.go_map(None, window, cx);
        if let Some(Surface::Map(tree)) = &self.surface {
            tree.update(cx, |tree, cx| tree.create(window, cx));
        }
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
        let palette = cx.new(|cx| Palette::new(question, items, searches, window, cx));
        self.present_palette(palette, window, cx);
    }

    fn present_palette(
        &mut self,
        palette: Entity<Palette>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self
            .palette
            .take()
            .map_or_else(|| window.focused(cx), |(_, before)| before);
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

    /// A short menu of facts and claims. No text entry is needed to inspect a document.
    fn document_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() || self.surface.is_some() {
            return;
        }
        let session = self.session.read(cx);
        let state = session.state();
        let detail = self.detail.read(cx);
        match detail.subject() {
            Subject::Nothing => {}
            Subject::Task(id) => {
                let Some(task) = state.tasks.get(id) else {
                    return;
                };
                let case = Case {
                    session,
                    state: &state,
                    task,
                    about: detail.about(),
                };
                let mut items = Self::task_commands(&case, cx);
                if session.me().is_human() && !task.status.is_closed() {
                    items.push(self.deploy_item(&task.id, cx));
                }
                items.push(Self::attach_item(task.id.clone()));
                items.extend(self.link_commands(cx));
                let menu = cx.new(|cx| Palette::document(Some(task.id.clone()), items, cx));
                self.present_palette(menu, window, cx);
            }
        }
    }

    fn attach_item(id: Id) -> Item {
        Item::new("Attach files…", move |_, cx| {
            Session::global(cx).update(cx, |session, cx| session.choose_files(id.clone(), cx));
        })
    }

    fn task_commands(case: &Case<'_>, cx: &Context<Self>) -> Vec<Item> {
        TABLE
            .iter()
            .filter_map(|&(verb, ..)| {
                let command = case.offer(verb).ok()?;
                let this = cx.weak_entity();
                Some(
                    Item::new(verb.label_for(&command), move |window, cx| {
                        this.update(cx, |this, cx| this.run(verb, Some(&command), window, cx))
                            .ok();
                    })
                    .key(verb.cap()),
                )
            })
            .chain(Self::planning_items(case, cx))
            .collect()
    }

    fn show_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let state = session.state();
        let detail = self.detail.read(cx);
        let mut items = Vec::new();
        let viewing = self.settings.is_none() && self.surface.is_none() && self.composer.is_none();
        if viewing && let Some(task) = detail.task_id().and_then(|id| state.tasks.get(id)) {
            let case = Case {
                session,
                state: &state,
                task,
                about: detail.about(),
            };
            items.push(action("Read", Read).key("space"));
            items.push(action("Copy as Markdown", CopyMarkdown).key("⇧⌘C"));
            items.extend(Self::task_commands(&case, cx));
            if session.me().is_human() && !task.status.is_closed() {
                items.push(self.deploy_item(&task.id, cx));
            }
            items.push(Self::attach_item(task.id.clone()));
        }
        if viewing {
            items.extend(self.link_commands(cx));
        }
        let pane = &self.panes[self.view as usize];
        if viewing
            && let Some(Row::Inbox(item)) = pane.rows.get(pane.index)
            && !item.acked
        {
            items.push(action("Mark as read", Clear).key("X"));
        }
        items.push(action("New task", NewTask).key("N"));
        items.push(action("New objective", NewObjective).key("⇧N"));
        items.extend(
            [View::Tasks, View::Activity]
                .map(|view| action(view.label(), Go(view)).key(view.key())),
        );
        items.push(action("All messages", Go(View::Inbox)));
        items.push(action("Objectives", ShowMap).key("1"));
        items.push(action("Needs you", ShowBriefing).key("3"));
        items.push(action("Updates", ShowUpdates));
        items.push(action("Agent activity", ShowOperators));
        items.push(action("Filter tasks", Facets).key("F"));
        type Edit = Box<dyn Fn(&mut Filter)>;
        let filter = &self.panes[View::Tasks as usize].filter;
        let me = &session.me().member_id;
        let mine = filter.member_id.as_ref() == Some(me);
        let member_id = (!mine).then(|| me.clone());
        let toggles: [(&'static str, bool, Edit); 2] = [
            (
                "My tasks",
                mine,
                Box::new(move |f| f.member_id = member_id.clone()),
            ),
            (
                "Show finished",
                filter.closed,
                Box::new(|f| f.closed ^= true),
            ),
        ];
        let this = cx.weak_entity();
        items.extend(toggles.map(|(label, on, edit)| {
            let this = this.clone();
            let item = Item::new(label, move |window, cx| {
                this.update(cx, |this, cx| this.edit_filter(&edit, window, cx))
                    .ok();
            });
            // Not `checked`: the palette would open on it instead of on its first command.
            item.detail(if on { "Filter, on" } else { "Filter" })
        }));
        if crate::settings::is_admin(session, &session.state()) {
            items.push(action("Copy invite link", Invite));
        }
        items.push(action("Copy agent prompt", CopyAgentPrompt));
        items.push(action("Add agent", AddAgent));
        items.push(action("Settings", ShowSettings).key("⌘,"));
        items.extend(Section::ALL.map(|(page, label)| {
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
        let board = &state.strategy;
        let records = board
            .objectives
            .values()
            .map(|o| (&o.id, &o.title, "Objective"))
            .chain(
                board
                    .decisions
                    .values()
                    .map(|d| (&d.id, &d.title, "Decision")),
            )
            .chain(
                board
                    .discoveries
                    .values()
                    .map(|d| (&d.id, &d.title, "Finding")),
            )
            .chain(
                board
                    .investigations
                    .values()
                    .map(|i| (&i.id, &i.title, "Investigation")),
            );
        items.extend(records.map(|(id, title, kind)| {
            action(title.clone(), InspectRecord(id.clone())).detail(kind)
        }));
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
        if crate::settings::is_admin(session, &session.state()) {
            items.push(action("Copy invite link", Invite));
        }
        items.push(action("Settings", ShowSettings).key("⌘,"));
        if let Some(id) = current {
            items.push(Item::new("Forget this workspace…", move |window, cx| {
                let session = Session::global(cx);
                let id = id.clone();
                let answer = window.prompt(
                    gpui::PromptLevel::Warning,
                    "Forget this workspace?",
                    Some("This removes the local shortcut and discards drafts for this workspace. Your key and membership stay intact."),
                    &["Cancel", "Forget workspace"],
                    cx,
                );
                cx.spawn(async move |cx| {
                    if answer.await == Ok(1) {
                        session.update(cx, |session, cx| {
                            if session.profile().is_some_and(|p| p.id == id) {
                                session.forget(&id, cx);
                            }
                        });
                    }
                }).detach();
            }));
        }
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
        if !self.focus.is_focused(window) || self.settings.is_some() || self.surface.is_some() {
            return cx.propagate();
        }
        let opening_message = self.messages_page(cx);
        self.in_detail = self.pane().selected.is_some();
        if self.in_detail && opening_message {
            self.detail.update(cx, |detail, cx| detail.reveal_link(cx));
        }
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reading = self.detail.read(cx).is_reading();
        if self.composer.is_some() {
            self.close_composer(cx);
        } else if self.surface.is_some() {
            return self.close_surface(window, cx);
        } else if self.settings.take().is_some() {
            if self.return_to_tree {
                return self.go_map(None, window, cx);
            }
        } else if reading {
            self.detail.update(cx, |detail, cx| detail.stop_reading(cx));
        } else if self.from_queue.is_some() {
            return self.go_briefing(window, cx);
        } else if self.in_detail {
            self.in_detail = false;
        } else if self.from_tree {
            return self.go_map(None, window, cx);
        } else if self.pane().filter != Filter::default() {
            return self.clear_filter(window, cx);
        }
        self.sync(cx);
        self.refocus(window, cx);
    }

    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() || self.surface.is_some() {
            return cx.propagate();
        }
        self.detail
            .update(cx, |detail, cx| detail.toggle_reading(cx));
        self.refocus(window, cx);
        self.sync(cx);
    }

    fn scrolls_detail(&self, cx: &App) -> bool {
        self.in_detail || self.detail.read(cx).is_reading()
    }

    /// Sets the selected inbox item aside. A notification is gone then, anything else stays until it is handled.
    fn clear(&mut self, cx: &mut Context<Self>) {
        if self.settings.is_some() || self.surface.is_some() || self.composer.is_some() {
            return;
        }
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
        self.remember_tree();
        self.leave_surface(cx);
        self.palette = None;
        self.close_composer(cx);
        // Keep the current scroll position and any open form.
        let settings = self.settings.clone();
        let settings = settings
            .unwrap_or_else(|| cx.new(|cx| Settings::new(self.session.clone(), window, cx)));
        self.settings = Some(settings.clone());
        window.focus(&settings.focus_handle(cx), cx);
        cx.notify();
        settings
    }

    fn invite(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, Session::copy_invite_link);
    }

    // ------------------------------------------------------------ drawing

    /// The top line: where to go on the left, and what is always at hand on the right. It also moves the window. What
    /// makes something new stands in the list that it goes to.
    fn strip(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement + use<> {
        let session = self.session.read(cx);
        let state = session.state();
        // In a narrower window people give way first, then the length of the search field, then the name of the workspace.
        // The words that lead somewhere stay.
        let width = f32::from(window.viewport_size().width);
        let (roomy, narrow) = (width >= 1100., width < 820.);
        let shown = match width {
            ..945. => 0,
            ..1100. => 3,
            _ => PEOPLE_SHOWN,
        };
        let sized = |el: Stateful<Div>| el.h(px(30.)).px(px(if roomy { 11. } else { 8. }));

        let on_tasks =
            self.surface.is_none() && self.settings.is_none() && self.view == View::Tasks;
        let on_inbox = matches!(self.surface, Some(Surface::Briefing { .. }))
            || self.surface.is_none() && self.settings.is_none() && self.view != View::Tasks;
        let objectives = sized(text_tab(
            "map",
            "Objectives",
            matches!(self.surface, Some(Surface::Map(_))),
        ))
        .layout_probe("map-tab")
        .child(self.wave.source(MAP))
        .on_click(dispatch(ShowMap));
        let tasks = sized(text_tab("Tasks", "Tasks", on_tasks))
            .child(self.wave.source(View::Tasks.wave_index()))
            .on_click(dispatch(Go(View::Tasks)));
        let inbox = sized(text_tab("attention", "Needs you", on_inbox))
            .child(self.wave.source(View::Inbox.wave_index()))
            .when(!self.waiting.is_empty(), |el| {
                el.gap(px(6.))
                    .aria_label(format!("Needs you, {} requests", self.waiting.len()))
                    .child(
                        div()
                            .type_label()
                            .text_color(color::ACTION)
                            .child(self.waiting.len().to_string()),
                    )
            })
            .on_click(dispatch(ShowBriefing));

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
        let workspace = text_tab("workspace", "", false)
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
        let search = field()
            .id("search")
            .layout_probe("global-search")
            .role(gpui::Role::Button)
            .aria_label("Search and commands")
            .tab_stop(true)
            .focusable()
            .cursor_pointer()
            .flex_none()
            .w_auto()
            .min_h(px(28.))
            .py(px(4.))
            .justify_between()
            .gap(px(10.))
            .text_color(color::MUTED)
            .font_weight(gpui::FontWeight::MEDIUM)
            .hover(|s| s.bg(color::CONTROL_HOVER).text_color(color::TEXT))
            .focus_visible(|s| s.bg(color::CONTROL_HOVER).text_color(color::TEXT))
            .child("Search")
            // Shorter by all that it can be before the name of the workspace loses a letter.
            .when(!narrow, |el| {
                el.w(px(220.)).flex_shrink(9999.).child(keycap("⌘K"))
            })
            .on_click(dispatch(Commands));

        div()
            .flex()
            .flex_none()
            .items_center()
            .h(BAR)
            .child(drag_area().w(leading(window)))
            .child(
                div()
                    .id("views")
                    .layout_probe("views")
                    .role(gpui::Role::TabList)
                    .aria_label("Views")
                    .flex()
                    .flex_none()
                    .gap(px(if width < 900. { 2. } else { 6. }))
                    .child(objectives)
                    .child(tasks)
                    .child(inbox),
            )
            .child(drag_area().flex_1().min_w(px(16.)))
            .child(
                div()
                    .layout_probe("tools")
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .pr(px(12.))
                    .children(connection)
                    .children(people)
                    .child(search)
                    .child(workspace),
            )
    }

    /// Browse messages across the window. Reveal the document beside its
    /// list only once someone opens one, keeping search and selection intact.
    fn messages_page(&self, cx: &App) -> bool {
        self.view == View::Inbox && !self.scrolls_detail(cx) && !self.detail.read(cx).is_writing()
    }

    /// A list, and above it what makes it shorter or adds to it.
    fn list(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = self.view;
        let session = self.session.read(cx);
        let me = session.me().member_id.clone();
        let messages = self.messages_page(cx);
        let (count, filter) = (self.pane().rows.len(), self.pane().filter.clone());
        let search = self.pane().input.clone().map(|input| {
            let handle = input.focus_handle(cx);
            let focused = handle.is_focused(window);
            let typed = !filter.text.is_empty();
            field()
                .id("filter")
                // A 20-point line and four points on either side match the +.
                .min_h(px(28.))
                .py(px(4.))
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
                        .px(px(6.));
                    // As far from the side of the field as from its top.
                    el.pr(px(4.))
                        .child(clear.on_click(cx.listener(move |this, _, window, cx| {
                            this.clear_search(cx);
                            window.focus(&input.focus_handle(cx), cx);
                        })))
                })
        });
        let add = |id, label| IconButton::new(id, Icon::Plus, label);
        let new = match view {
            View::Tasks => Some((
                "new-task",
                add("new-task", "New task").on_click(dispatch(NewTask)),
            )),
            View::Inbox | View::Activity => None,
        }
        .map(|(id, button)| div().flex_none().layout_probe(id).child(button));

        let clear = |label| {
            let button = Button::new("clear", label)
                .on_click(cx.listener(|this, _, window, cx| this.clear_filter(window, cx)));
            hint("Show everything in this list", button)
        };
        let mut tools: Vec<AnyElement> = vec![];
        if view == View::Tasks {
            let mine = filter.member_id.as_ref() == Some(&me);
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
            let (why, label) = match view {
                View::Tasks if filter.objective_id.is_some() && filter.text.is_empty() => {
                    ("No matching tasks in this objective.", "Show all tasks")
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
                        .gap(px(6.))
                        .when(messages, |el| {
                            el.h(px(68.)).px(px(12.)).child(
                                div()
                                    .id("messages-title")
                                    .role(gpui::Role::Heading)
                                    .aria_label("All messages")
                                    .type_display()
                                    .flex_1()
                                    .child("All messages"),
                            )
                        })
                        .when(view == View::Inbox && !messages, |el| {
                            el.child(
                                IconButton::new(
                                    "back-to-messages",
                                    Icon::ArrowLeft,
                                    "Back to all messages",
                                )
                                .on_click(dispatch(Go(View::Inbox))),
                            )
                        })
                        .when(view == View::Tasks && self.from_queue.is_some(), |el| {
                            el.child(
                                IconButton::new(
                                    "back-to-queue",
                                    Icon::ArrowLeft,
                                    "Back to Needs you",
                                )
                                .on_click(dispatch(ShowBriefing)),
                            )
                        })
                        .when(view == View::Tasks && self.from_tree, |el| {
                            el.child(
                                IconButton::new(
                                    "back-to-tree",
                                    Icon::ArrowLeft,
                                    "Back to objective",
                                )
                                .on_click(dispatch(ShowMap)),
                            )
                        })
                        .child(
                            div()
                                .layout_probe("list-search")
                                .flex_1()
                                .min_w_0()
                                .when(messages, |el| el.max_w(px(260.)))
                                .child(search),
                        )
                        .children(new)
                        .when(messages, |el| {
                            el.child(
                                Button::new("requests", "Needs you")
                                    .on_click(dispatch(ShowBriefing)),
                            )
                            .child(
                                Button::new("updates", "Updates").on_click(dispatch(ShowUpdates)),
                            )
                        }),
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
        if mine {
            chips.push(("My tasks".into(), None, |f| f.member_id = None));
        }
        if let Some(goal) = filter
            .objective_id
            .as_ref()
            .and_then(|id| state.strategy.objectives.get(id))
        {
            chips.push((goal.title.clone(), None, |f| f.objective_id = None));
        }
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
        if filter.closed {
            chips.push(("Show finished".into(), None, |f| f.closed = false));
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
        let messages = self.messages_page(cx);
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
            let row = match item {
                Row::Inbox(i) if messages => briefing::message(&scene, i, index, selected),
                _ => scene.row(index, item, selected, &self.requests),
            };
            let slot = div()
                .w_full()
                .h(px(self.view.row_height()))
                .px(px(if messages { 0. } else { 8. }))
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
                        if this.view == View::Inbox || event.click_count() == 2 {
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
            View::Inbox if let Some(briefing::Shortcut::Request(reason)) = self.catch_up => {
                ("Waiting for you", reason)
            }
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
                    "Tasks  2",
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
            _ => {
                let invite =
                    cx.listener(|this, _: &ClickEvent, window, cx| this.invite(window, cx));
                let invite = button("Copy invite link", false).on_click(invite);
                [new_task(true)]
                    .into_iter()
                    .chain(admin.then(|| invite.into_any_element()))
                    .collect()
            }
        };
        // An empty inbox is an achievement, so the mark is drawn. Anywhere else it is only there.
        let mark = if self.view == View::Inbox
            && !fresh
            && !matches!(self.catch_up, Some(briefing::Shortcut::Request(_)))
        {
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
            .child(
                div()
                    .mt(px(22.))
                    .flex()
                    .gap(px(6.))
                    .when(self.view == View::Inbox, |el| {
                        el.children(self.catch_up.map(briefing::Shortcut::button))
                    })
                    .children(buttons),
            )
            .into_any_element()
    }

    /// With no list, the notice belongs to the reader.
    fn reader_notice(&self, cx: &App) -> bool {
        self.detail.read(cx).is_reading()
            && self.settings.is_none()
            && self.surface.is_none()
            && self.composer.is_none()
    }

    fn list_width(&self, window: &Window, cx: &App) -> Pixels {
        let most = (f32::from(window.viewport_size().width) - DETAIL_MIN).max(LIST_MIN);
        px(self.session.read(cx).prefs.list_width.clamp(LIST_MIN, most))
    }

    fn toast(&self, window: &Window, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let session = self.session.read(cx);
        let notice = session.notice()?;
        let page = self.composer.is_some()
            || matches!(&self.surface, Some(Surface::Map(map)) if map.read(cx).creating());
        let split = !page
            && !self.reader_notice(cx)
            && self.settings.is_none()
            && !self.solo
            && !self.is_empty();
        let width = if split {
            (self.list_width(window, cx) - px(32.)).min(px(460.))
        } else {
            px(460.)
        };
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
            .layout_probe("notice")
            .role(if notice.failed {
                gpui::Role::Alert
            } else {
                gpui::Role::Status
            })
            .aria_label(notice.text.clone())
            .occlude()
            .absolute()
            .left(px(16.))
            .max_w(width)
            .flex()
            .items_center()
            .min_h(px(44.))
            .pl(px(14.))
            .pr(px(8.))
            .py(px(7.))
            .gap(px(6.))
            .rounded(RADIUS * 1.5)
            .bg(color::FRAME)
            .child(icon(glyph, tint).size(GLYPH).mr(px(4.)))
            .child(text.flex_1().mr(px(10.)))
            .children(notice.action.as_ref().map(|(label, _)| {
                Button::new("notice-action", label.clone()).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.session
                            .update(cx, |session, cx| session.run_notice_action(cx));
                        this.refocus(window, cx);
                    },
                ))
            }))
            .child(
                IconButton::new("dismiss", Icon::Cross, "Dismiss").on_click(cx.listener(
                    |this, _, window, cx| {
                        this.session
                            .update(cx, |session, cx| session.set_notice(None, cx));
                        this.refocus(window, cx);
                    },
                )),
            );
        // The buttons of a page stay free.
        let foot = if page { PAGE_FOOT } else { px(0.) };
        Some(
            toast.with_spring("notice-in", settle(true).from(false), move |el, shown| {
                let shown = shown.0.clamp(0., 1.);
                el.opacity(shown).bottom(foot + px(8. + 8. * shown))
            }),
        )
    }

    /// The document occupies the whole pane below its toolbar.
    fn detail_pane(&self, window: &Window, cx: &Context<Self>) -> Div {
        let pane = div()
            .layout_probe("detail-pane")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col();
        if *self.detail.read(cx).subject() == Subject::Nothing {
            let faint = Hsla::from(color::TEXT).opacity(0.1);
            return pane
                .items_center()
                .justify_center()
                .child(mark(px(200.), faint));
        }
        pane.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    self.detail
                        .clone()
                        .cached(StyleRefinement::default().size_full()),
                )
                .when(self.reader_notice(cx), |el| {
                    el.children(self.toast(window, cx))
                }),
        )
    }

    fn body(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(surface) = &self.surface {
            let body = match surface {
                Surface::Map(map) => map.clone().into_any_element(),
                Surface::Briefing {
                    scroll,
                    recap,
                    expanded,
                    updates,
                } => self
                    .briefing(scroll, recap, expanded, *updates, cx)
                    .into_any_element(),
                Surface::Operators(operators) => operators.clone().into_any_element(),
            };
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(body)
                .into_any_element();
        }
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
        if self.messages_page(cx) {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(crate::look::QUEUE_INSET)
                .child(self.list(window, cx))
                .into_any_element();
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
        let width = self.list_width(window, cx);
        // The list keeps its width while it slides away, so that no line of text is cut again.
        let sidebar = div()
            .w(width)
            .h_full()
            .flex_none()
            .child(self.list(window, cx));
        let list = div()
            .h_full()
            .flex_none()
            .overflow_hidden()
            .flex()
            .justify_end()
            .with_spring("list", settle(!alone), move |el, open| {
                // Keep the animation, but take the collapsed search field out of the
                // tab order and the accessibility tree once the reader is open.
                el.w(width * open.0.clamp(0., 1.))
                    .when(open.0 > 0., |el| el.child(sidebar))
            });
        let handle = div()
            .id("divider")
            .relative()
            .h_full()
            .w(px(1.))
            .flex_none()
            .child(
                div()
                    .id("divider-handle")
                    .layout_probe("splitter")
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
                            .top(DIVIDER_INSET)
                            .bottom(DIVIDER_INSET)
                            .w(px(1.))
                            .bg(color::FRAME)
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

/// For `on_click`: does what the key for it does.
pub fn dispatch(
    action: impl gpui::Action + Clone,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| window.dispatch_action(Box::new(action.clone()), cx)
}

fn action(label: impl Into<SharedString>, action: impl gpui::Action + Clone) -> Item {
    Item::new(label, move |window, cx| {
        window.dispatch_action(Box::new(action.clone()), cx)
    })
}

/// What a command without a form reports back. Only what the screen does not show anyway.
fn done(command: &Command, now: i64) -> Option<String> {
    let until = |lease: &Option<i64>| {
        time::short(now + lease.unwrap_or(war_core::limits::LEASE_DEFAULT_MS))
    };
    Some(match command {
        Command::ClaimTask { lease_ms, .. } => format!("Yours until {}.", until(lease_ms)),
        Command::ClaimReview { lease_ms, .. } => {
            format!("You review it. Others wait until {}.", until(lease_ms))
        }
        Command::RenewClaim { lease_ms, .. } | Command::RenewReview { lease_ms, .. } => {
            format!("Yours until {}.", until(lease_ms))
        }
        Command::ReleaseClaim { .. } | Command::ReleaseReview { .. } => "Released.".into(),
        _ => return None,
    })
}

impl Render for Room {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.body(window, cx);
        let palette = self.palette.as_ref().map(|(palette, _)| palette.clone());
        // Forms and settings can show secrets, such as invitations. The wave must not remember those.
        let private = palette.is_some()
            || self.composer.is_some()
            || matches!(&self.surface, Some(Surface::Map(map)) if map.read(cx).creating())
            || self.settings.is_some()
            || matches!(self.surface, Some(Surface::Operators(_)));
        div()
            .key_context("Room")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, action: &Go, window, cx| this.go(action.0, window, cx)))
            .on_action(
                cx.listener(|this, action: &Do, window, cx| this.run(action.0, None, window, cx)),
            )
            .on_action(
                cx.listener(|this, action: &Choose, window, cx| {
                    this.run(action.0, None, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &Up, _, cx| {
                if this.surface_scroll(44., cx) {
                    return;
                }
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll(px(-64.), cx)),
                    false => this.step(-1, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &Down, _, cx| {
                if this.surface_scroll(-44., cx) {
                    return;
                }
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll(px(64.), cx)),
                    false => this.step(1, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &PageUp, window, cx| {
                if this.surface_scroll(f32::from(window.viewport_size().height) * 0.8, cx) {
                    return;
                }
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll_page(-1., cx)),
                    false => this.step(-this.page(window), cx),
                }
            }))
            .on_action(cx.listener(|this, _: &PageDown, window, cx| {
                if this.surface_scroll(-f32::from(window.viewport_size().height) * 0.8, cx) {
                    return;
                }
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll_page(1., cx)),
                    false => this.step(this.page(window), cx),
                }
            }))
            .on_action(cx.listener(|this, _: &Home, _, cx| {
                if this.surface_scroll(f32::MAX, cx) {
                    return;
                }
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll_to_end(false, cx)),
                    false => this.select(0, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &End, _, cx| {
                if this.surface_scroll(-f32::MAX, cx) {
                    return;
                }
                match this.scrolls_detail(cx) {
                    true => this
                        .detail
                        .update(cx, |detail, cx| detail.scroll_to_end(true, cx)),
                    false => this.select(usize::MAX, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| this.open(window, cx)))
            .on_action(cx.listener(|this, _: &Back, window, cx| this.back(window, cx)))
            .on_action(cx.listener(|this, _: &ReadSelection, window, cx| {
                if this.focus.is_focused(window) {
                    this.read(window, cx)
                } else {
                    cx.propagate()
                }
            }))
            .on_action(cx.listener(|this, _: &Read, window, cx| this.read(window, cx)))
            .on_action(cx.listener(|this, _: &NextRevision, _, cx| {
                if this.surface.is_some() || this.settings.is_some() {
                    return;
                }
                this.detail.update(cx, |detail, cx| detail.turn(1, cx));
            }))
            .on_action(cx.listener(|this, _: &PreviousRevision, _, cx| {
                if this.surface.is_some() || this.settings.is_some() {
                    return;
                }
                this.detail.update(cx, |detail, cx| detail.turn(-1, cx));
            }))
            .on_action(cx.listener(|this, _: &CopyMarkdown, _, cx| {
                if this.settings.is_some() || this.surface.is_some() || this.composer.is_some() {
                    return;
                }
                this.detail
                    .update(cx, |detail, cx| detail.copy_markdown(cx));
            }))
            .on_action(cx.listener(|this, _: &Clear, _, cx| this.clear(cx)))
            .on_action(cx.listener(|this, _: &ShowMap, window, cx| this.go_map(None, window, cx)))
            .on_action(
                cx.listener(|this, _: &ShowBriefing, window, cx| this.go_briefing(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowUpdates, window, cx| this.show_updates(window, cx)),
            )
            .on_action(cx.listener(|this, a: &InspectRecord, window, cx| {
                this.go_map(Some(a.0.clone()), window, cx)
            }))
            .on_action(cx.listener(|this, a: &FromBriefing, window, cx| {
                let state = this.session.read(cx).state();
                let Some(brief) = state.intel.briefing(&a.0) else {
                    return;
                };
                let project_id = state
                    .tasks
                    .get(&brief.task_id)
                    .and_then(|t| t.project_id.clone());
                this.compose(
                    Purpose::FromBriefing {
                        project_id,
                        briefing_id: a.0.clone(),
                        reference: a.1.clone(),
                    },
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &ShowOperators, window, cx| {
                this.go_operators(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Commands, window, cx| this.show_commands(window, cx)))
            .on_action(cx.listener(|this, _: &DocumentActions, window, cx| {
                this.document_actions(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Workspaces, window, cx| this.show_workspaces(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Facets, window, cx| this.pick_facet(window, cx)))
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                if this.surface.is_some() {
                    return this.show_commands(window, cx);
                }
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
            .on_action(
                cx.listener(|this, _: &NewObjective, window, cx| this.new_objective(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowSettings, window, cx| {
                drop(this.show_settings(window, cx))
            }))
            .on_action(cx.listener(|this, _: &Invite, window, cx| this.invite(window, cx)))
            .on_action(cx.listener(|this, _: &CopyAgentPrompt, window, cx| {
                this.show_settings(window, cx)
                    .update(cx, |settings, cx| settings.offer_agent_prompt(window, cx));
            }))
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
            .children(self.composer.clone())
            .when(!self.reader_notice(cx), |el| {
                el.children(self.toast(window, cx))
            })
            .children(palette)
    }
}
