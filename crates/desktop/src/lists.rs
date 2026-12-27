//! Task lists and history: what is in them, in which order, and how a row looks.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

use gpui::{Div, ElementId, FontWeight, Rgba, SharedString, Stateful, div, prelude::*, px};
use pulldown_cmark::{Event, Tag, TagEnd};
use war_core::{
    Activity, ActivityKind, Id, InboxItem, InboxKind, Millis, Priority, Review, State, Task,
    TaskFilter, TaskStatus, Verdict, text_matches,
};
use war_motion::sweep;
use war_ui::{Icon, Status, Type, color, icon, row, separator};

use crate::{
    input::is_unsafe,
    portraits::{Face, MEDIUM, SMALL},
    session::{Session, status_word},
    time,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Tasks,
    Inbox,
    Activity,
}

impl View {
    pub const ALL: [Self; 3] = [Self::Tasks, Self::Inbox, Self::Activity];

    pub fn label(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Tasks => "Tasks",
            Self::Activity => "Activity",
        }
    }

    /// The tree comes first. Both history views belong to the same inbox control.
    pub fn wave_index(self) -> usize {
        match self {
            Self::Tasks => 1,
            Self::Inbox | Self::Activity => 2,
        }
    }

    pub fn key(self) -> &'static str {
        ["2", "3", "4"][self as usize]
    }

    /// All rows of a list are equally high, so that thousands of them cost nothing.
    pub fn row_height(self) -> f32 {
        match self {
            Self::Inbox => 60.,
            Self::Tasks => 54.,
            Self::Activity => 36.,
        }
    }
}

/// What the user wants to see of a list. Every condition must hold.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub text: String,
    pub objective_id: Option<Id>,
    /// Restrict an old shared link to its original set of tasks.
    pub project_id: Option<Id>,
    /// Assigned to this member or their agents, or claimed by them.
    pub member_id: Option<Id>,
    pub status: Option<TaskStatus>,
    pub min_priority: Option<Priority>,
    pub blocked: bool,
    /// Also finished tasks.
    pub closed: bool,
}

impl Filter {
    fn wants_closed(&self) -> bool {
        self.closed
            || !self.text.trim().is_empty()
            || self.status.is_some_and(TaskStatus::is_closed)
    }

    fn matches(&self, task: &Task, now: Millis) -> bool {
        let text = self.text.trim();
        let filter = TaskFilter {
            project_id: self.project_id.clone(),
            statuses: self.status.into_iter().collect(),
            blocked: self.blocked.then_some(true),
            min_priority: self.min_priority,
            text: (!text.is_empty()).then(|| text.to_owned()),
            ..TaskFilter::default()
        };
        let concerns = |member: &Id| {
            task.assignee
                .as_ref()
                .is_some_and(|a| a.member_id == *member)
                || task
                    .active_claim(now)
                    .is_some_and(|c| c.holder.member_id == *member)
        };
        (self.wants_closed() || !task.status.is_closed())
            && self.member_id.as_ref().is_none_or(concerns)
            && filter.matches(task, now)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Heading(SharedString),
    /// Above the first event of a day.
    Date(Millis),
    Inbox(InboxItem),
    Task(Id),
    Event(Activity),
    /// Asks the server for more when it comes into view.
    Earlier,
}

impl Row {
    /// Identifies a row while others come and go. Rows without a key cannot be selected.
    pub fn key(&self) -> Option<String> {
        match self {
            Self::Heading(_) | Self::Date(_) | Self::Earlier => None,
            Self::Inbox(item) => Some(item.id.clone()),
            Self::Task(id) => Some(id.clone()),
            Self::Event(event) => has_document(event).then(|| event.seq.to_string()),
        }
    }
}

/// Only activity with a task has a document beside the list.
fn has_document(event: &Activity) -> bool {
    event.task_id.is_some()
}

/// An instruction on a task, shared by the list and the objective tree.
/// A task can have several requests. Always lead with its most urgent one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Request {
    Answer,
    Review,
    Check,
    Assigned,
}

impl Request {
    pub fn label(self) -> &'static str {
        match self {
            Self::Answer => "Answer a question",
            Self::Review => "Review the work",
            Self::Check => "Check the result",
            Self::Assigned => "Assigned to you",
        }
    }
}

pub type Requests = HashMap<Id, Request>;

pub fn personal_requests(session: &Session, state: &State, inbox: &[InboxItem]) -> Requests {
    let mut requests = Requests::new();
    let reports = state.intel.latest_briefings();
    for item in inbox {
        if item.acked && !item.blocking {
            continue;
        }
        let action = match item.kind {
            InboxKind::QuestionAsked => Request::Answer,
            InboxKind::ReviewRequested => Request::Review,
            InboxKind::Assigned if item.from.principal_id() != session.me().principal_id() => {
                Request::Assigned
            }
            InboxKind::SubmissionReceived
                if !state.tasks.get(&item.task_id).is_some_and(|t| {
                    reports
                        .iter()
                        .any(|b| b.task_id == t.id && t.latest_version == b.version)
                }) =>
            {
                Request::Check
            }
            _ => continue,
        };
        requests
            .entry(item.task_id.clone())
            .and_modify(|r| *r = (*r).min(action))
            .or_insert(action);
    }
    requests
}

/// Everything in one list, in order. `earlier` is activity from before the state, newest first, if there is more
/// than the state holds.
pub fn rows(
    view: View,
    session: &Session,
    state: &State,
    filter: &Filter,
    earlier: &[Activity],
    more: bool,
    requests: &Requests,
) -> Vec<Row> {
    let now = session.now();
    let text = filter.text.trim();
    let found = |fields: &[&str]| text.is_empty() || text_matches(text, fields);
    match view {
        View::Inbox => war_core::inbox(state, session.me(), now, false)
            .into_iter()
            .filter(|item| {
                found(&[
                    &item.title,
                    &session.who(state, &item.from),
                    &format!("#{}", item.task_number),
                ])
            })
            .map(Row::Inbox)
            .collect(),
        View::Tasks => {
            let mut tasks: Vec<_> = state
                .tasks
                .values()
                .filter(|t| filter.matches(t, now))
                .filter(|t| {
                    filter.objective_id.as_ref().is_none_or(|goal| {
                        state
                            .strategy
                            .plans
                            .get(&t.id)
                            .and_then(|p| p.objective_id.as_ref())
                            == Some(goal)
                    })
                })
                .collect();
            tasks.sort_by_key(|t| {
                (
                    requests.get(&t.id).map_or(4, |r| *r as u8),
                    group(t.status_at(now)),
                    Reverse(t.priority),
                    Reverse(t.updated_at),
                )
            });
            let mut rows = Vec::with_capacity(tasks.len() + 5);
            let mut last = None;
            for task in tasks {
                let label = if requests.contains_key(&task.id) {
                    "Needs you"
                } else {
                    status_word(task.status_at(now))
                };
                if last.replace(label) != Some(label) {
                    rows.push(Row::Heading(label.into()));
                }
                rows.push(Row::Task(task.id.clone()));
            }
            rows
        }
        View::Activity => {
            let mut rows = Vec::new();
            let mut last = None;
            for event in state.activity.iter().rev().chain(earlier) {
                if event.kind.is_noise() {
                    continue;
                }
                if last
                    .replace(event.at)
                    .is_none_or(|at| !time::same_day(at, event.at))
                {
                    rows.push(Row::Date(event.at));
                }
                rows.push(Row::Event(event.clone()));
            }
            if more {
                rows.push(Row::Earlier);
            }
            rows
        }
    }
}

/// What waits for a person comes first.
pub fn group(status: TaskStatus) -> u8 {
    match status {
        TaskStatus::InReview => 0,
        TaskStatus::InProgress => 1,
        TaskStatus::Open => 2,
        TaskStatus::Done => 3,
        TaskStatus::Cancelled => 4,
    }
}

// ---------------------------------------------------------------- drawing

pub fn task_status(task: &Task, now: Millis) -> Status {
    match task.status_at(now) {
        status if task.is_blocked() && !status.is_closed() => Status::Blocked,
        TaskStatus::Open => Status::Idle,
        TaskStatus::InProgress => Status::Working,
        TaskStatus::InReview => Status::Review,
        TaskStatus::Done => Status::Done,
        TaskStatus::Cancelled => Status::Queued,
    }
}

/// A fixed footprint keeps titles aligned across states. The compositor
/// scales the bars in place and holds their first pose with reduced motion.
pub fn task_mark(mark: Status) -> Div {
    use gpui::{Easing, TimedTransformation, Transformation, size, svg};
    use std::time::Duration;
    const BAR: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 3 15"><rect width="3" height="15" rx="1.5" fill="white"/></svg>"#;

    let slot = div()
        .flex_none()
        .size(px(18.))
        .flex()
        .items_center()
        .justify_center();
    match mark {
        Status::Idle => slot.child(
            div()
                .size(px(13.))
                .rounded(px(3.5))
                .border(px(1.5))
                .border_color(color::MUTED),
        ),
        Status::Working => slot.gap(px(2.)).children(
            [(0.44, 0.83, 560), (1., 0.52, 710), (0.62, 0.96, 460)]
                .into_iter()
                .map(|(from, to, ms)| {
                    svg()
                        .data(BAR)
                        .w(px(3.))
                        .h(px(15.))
                        .text_color(color::WORKING)
                        .with_timed_transformation(
                            TimedTransformation::new(Duration::from_millis(ms))
                                .from(Transformation::scale(size(1., from)))
                                .to(Transformation::scale(size(1., to)))
                                .with_easing(Easing::EaseInOut)
                                .alternate()
                                .with_max_fps(20.),
                        )
                }),
        ),
        Status::Review => slot.child(icon(Icon::Eye, color::REVIEW).size(px(18.))),
        Status::Done => slot.child(icon(Icon::Check, color::SUCCESS).size(px(17.))),
        Status::Queued => slot.child(icon(Icon::Cross, color::FAINT).size(px(16.))),
        Status::Blocked | Status::Failed => {
            slot.child(icon(Icon::AlertTriangle, color::ACTION).size(px(16.)))
        }
    }
}

pub fn priority_word(priority: Priority) -> &'static str {
    match priority {
        Priority::Low => "Low",
        Priority::Normal => "Normal",
        Priority::High => "High",
        Priority::Urgent => "Urgent",
    }
}

pub fn verdict_phrase(review: &Review) -> &'static str {
    match review.outcome.as_ref().map(|o| o.verdict) {
        Some(Verdict::Approved) => "approved",
        Some(Verdict::ChangesRequested) => "requested changes on",
        Some(Verdict::Commented) => "commented on",
        None => "is asked to review",
    }
}

/// The color of `verdict_phrase`.
pub fn verdict_tint(review: &Review) -> Rgba {
    match review.outcome.as_ref().map(|o| o.verdict) {
        Some(Verdict::Approved) => color::SUCCESS,
        Some(Verdict::ChangesRequested) => color::ACTION,
        Some(Verdict::Commented) | None => color::MUTED,
    }
}

/// Preserve the title as it was at the time. The event's IDs, never this
/// display text, determine where a click takes you.
pub(crate) fn strategy_change(event: &Activity) -> Option<(&str, &str)> {
    if event.kind != ActivityKind::Strategy {
        return None;
    }
    let (action, subject) = event.detail.split_once(": ")?;
    let (code, title) = subject.split_once(' ')?;
    let digits = code.strip_prefix(['O', 'F', 'I', 'D', '#'])?;
    digits.parse::<u32>().ok()?;
    let label = match action {
        "Sealed vote received" => "Voted privately",
        "Discovery" => "New finding",
        "Remark" => "Comment added",
        other => other,
    };
    Some((label, title))
}

/// What the rows need to know beyond themselves.
pub struct Scene<'a> {
    pub session: &'a Session,
    pub state: &'a State,
    pub now: Millis,
    /// Records that somebody changed while the user was looking.
    pub live: &'a HashSet<Id>,
}

impl Scene<'_> {
    /// Fills the height that the list gives it.
    pub fn row(
        &self,
        index: usize,
        item: &Row,
        selected: bool,
        requests: &Requests,
    ) -> Stateful<Div> {
        let base = match item.key() {
            Some(_) => row(("row", index), selected),
            // Nothing happens on a click, so nothing promises that.
            None => div()
                .id(("row", index))
                .role(gpui::Role::ListItem)
                .relative()
                .flex()
                .items_center()
                .w_full()
                .min_w_0(),
        };
        let base = base.h_full().px(px(10.)).gap(px(10.));
        match item {
            Row::Heading(title) => div()
                .id(("row", index))
                .size_full()
                .flex()
                .items_end()
                .px(px(10.))
                .pb(px(6.))
                .type_label()
                .font_weight(FontWeight::MEDIUM)
                .text_color(color::FAINT)
                .child(title.clone()),
            Row::Date(at) => date_line(("row", index), *at).size_full().px(px(10.)),
            Row::Inbox(item) => self.inbox(base, item),
            Row::Task(id) => match self.state.tasks.get(id) {
                Some(task) => self.task(base, task, requests.get(id).copied()),
                None => base,
            },
            Row::Event(event) => self.event(base, event),
            Row::Earlier => base
                .text_color(color::FAINT)
                .child("Loading earlier activity"),
        }
    }

    fn inbox(&self, base: Stateful<Div>, item: &InboxItem) -> Stateful<Div> {
        let (tint, reason) = self.reason(item);
        let (tint, title) = if item.acked {
            (color::FAINT, color::MUTED)
        } else {
            (tint, color::TEXT)
        };
        // A verdict, and a question that holds the work up, show in the color of the words.
        let second = if [color::ACTION, color::SUCCESS].contains(&tint) {
            tint
        } else {
            color::FAINT
        };
        let face = Face::actor(&item.from)
            .draw(self.session, MEDIUM)
            .when(item.acked, |el| el.opacity(0.5));
        base.aria_label(format!("{}. {reason}", item.title))
            .child(two_lines(
                face,
                title,
                item.title.clone(),
                time::short(item.at),
                second,
                reason,
            ))
            .children(self.live(&item.subject_id, tint))
    }

    /// Why something is in the inbox: its color, and a sentence.
    pub fn reason(&self, item: &InboxItem) -> (Rgba, SharedString) {
        let who = self.session.who(self.state, &item.from);
        let review = self.state.reviews.get(&item.subject_id);
        let question = self.state.questions.get(&item.subject_id);
        let revision = |review: &Review| format!("revision {}", review.submission_version);
        match item.kind {
            InboxKind::Assigned if item.from.principal_id() == self.session.me().principal_id() => {
                (color::MUTED, "You took this on".into())
            }
            InboxKind::Assigned => (color::TEXT, format!("{who} assigned this to you").into()),
            InboxKind::SubmissionReceived => {
                let version = self
                    .state
                    .tasks
                    .get(&item.task_id)
                    .map_or(0, |t| t.latest_version);
                (
                    color::MUTED,
                    format!("{who} submitted revision {version}").into(),
                )
            }
            InboxKind::ReviewRequested => {
                let revision = review.map(revision).unwrap_or_default();
                (
                    color::TEXT,
                    format!("{who} asks you to review {revision}").into(),
                )
            }
            InboxKind::ReviewCompleted => {
                let Some(review) = review else {
                    return (color::MUTED, "Reviewed".into());
                };
                (
                    verdict_tint(review),
                    format!("{who} {} {}", verdict_phrase(review), revision(review)).into(),
                )
            }
            InboxKind::QuestionAsked => {
                let body = question.map(|q| excerpt(&q.body, 160)).unwrap_or_default();
                let tint = if item.blocking {
                    color::ACTION
                } else {
                    color::TEXT
                };
                (tint, format!("{who} asks: {body}").into())
            }
            InboxKind::QuestionAnswered => {
                let answer = question.and_then(|q| q.answer.as_ref());
                let body = answer.map(|a| excerpt(&a.body, 160)).unwrap_or_default();
                (color::TEXT, format!("{who} answered: {body}").into())
            }
        }
    }

    fn task(&self, base: Stateful<Div>, task: &Task, request: Option<Request>) -> Stateful<Div> {
        let mark = task_status(task, self.now);
        let closed = task.status.is_closed();
        let priority = (!closed && matches!(task.priority, Priority::High | Priority::Urgent))
            .then(|| priority_word(task.priority));
        let board = &self.state.strategy;
        let objective = board
            .plans
            .get(&task.id)
            .and_then(|p| p.objective_id.as_ref())
            .and_then(|key| board.objectives.get(key));
        let waiting = || {
            use war_core::strategy::{Gate, Node, gates};
            let gate = gates(board, &Node::Task(task.id.clone()), &|id| {
                self.state.tasks.get(id).map(|t| t.status_at(self.now))
            })
            .into_iter()
            .next()?;
            Some(match gate {
                Gate::WaitsFor(Node::Task(id)) => {
                    format!("Waits for #{}", self.state.tasks.get(&id)?.number)
                }
                Gate::WaitsFor(Node::Objective(id)) => {
                    format!("Waits for {}", board.objectives.get(&id)?.title)
                }
                Gate::Blocked { .. } => "Blocked".to_string(),
                _ => "Waiting".to_string(),
            })
        };
        let note = match request {
            Some(r @ (Request::Answer | Request::Review | Request::Check)) => {
                Some(r.label().to_owned())
            }
            _ if !closed && task.is_blocked() => Some("Blocked".to_owned()),
            _ if task.status_at(self.now) == TaskStatus::Open
                && let Some(reason) = waiting() =>
            {
                Some(reason)
            }
            Some(r) => Some(r.label().to_owned()),
            None => None,
        };
        let context = note
            .as_deref()
            .or_else(|| objective.map(|o| o.title.as_str()));
        let state = status_word(task.status_at(self.now));
        let hint = match (priority, context) {
            (Some(p), Some(item)) => format!("{p} · {item}"),
            (Some(p), None) => format!("{p} priority"),
            (None, Some(item)) => item.to_owned(),
            (None, None) => format!("Task #{}", task.number),
        };
        let attention = request.is_some() || !closed && task.is_blocked();
        let number = if context.is_some() || priority.is_some() {
            format!("#{}", task.number)
        } else {
            String::new()
        };
        base.aria_label(format!("#{} {}, {state}, {hint}", task.number, task.title))
            .child(two_lines(
                task_mark(mark).mt(px(1.)),
                if closed { color::MUTED } else { color::TEXT },
                task.title.clone(),
                number,
                if attention || priority.is_some() && task.priority == Priority::Urgent {
                    color::ACTION
                } else {
                    color::MUTED
                },
                hint,
            ))
            .children(self.live(&task.id, mark.color()))
    }

    fn event(&self, base: Stateful<Div>, event: &Activity) -> Stateful<Div> {
        let who = self.session.who(self.state, &event.actor);
        let what = self.phrase(event);
        let detail = match &event.attachment_name {
            Some(name) => format!("{name} to {}", event.detail),
            None if let Some((action, title)) = strategy_change(event) => {
                format!("{action} · {title}")
            }
            None => event.detail.clone(),
        };
        // A workspace event with its own destination opens there directly.
        // It does not need a fake document in the split pane.
        let base = if !has_document(event)
            && matches!(event.kind, ActivityKind::Strategy | ActivityKind::Operator)
        {
            let action = base
                .role(gpui::Role::Button)
                .cursor_pointer()
                .rounded(war_ui::RADIUS)
                .hover(|s| s.bg(color::HOVER))
                .focusable()
                .focus_visible(|s| s.bg(color::FRAME));
            if event.kind == ActivityKind::Strategy {
                action.on_click(crate::room::dispatch(crate::keys::InspectRecord(
                    event.subject_id.clone(),
                )))
            } else {
                action.on_click(crate::room::dispatch(crate::keys::ShowOperators))
            }
        } else {
            base
        };
        base.aria_label(format!("{who} {what} {detail}"))
            .gap(px(5.))
            .child(
                Face::actor(&event.actor)
                    .draw(self.session, SMALL)
                    .mr(px(5.)),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(px(140.))
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(who),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(self.tint(event))
                    .child(what),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color::MUTED)
                    .child(detail),
            )
            .child(
                div()
                    .flex_none()
                    .type_label()
                    .text_color(color::FAINT)
                    .child(time::clock(event.at)),
            )
            .children(self.live(&event.seq.to_string(), color::TEXT))
    }

    /// The color of `phrase`. Only a verdict and the end of a task have one.
    fn tint(&self, event: &Activity) -> Rgba {
        match event.kind {
            ActivityKind::ReviewSubmitted => self
                .state
                .reviews
                .get(&event.subject_id)
                .map_or(color::FAINT, verdict_tint),
            ActivityKind::TaskCompleted => color::SUCCESS,
            _ => color::FAINT,
        }
    }

    /// Continues the name of whoever did it, and is continued by `event.detail`.
    pub(crate) fn phrase(&self, event: &Activity) -> &'static str {
        use ActivityKind as K;
        match event.kind {
            K::Operator | K::Strategy => "·",
            K::RuntimeTick => "updated a runtime",
            K::Intelligence => "reported on",
            K::WorkspaceCreated => "created",
            K::WorkspaceRenamed => "renamed the workspace to",
            K::WorkspaceRestored => "restored the workspace",
            K::MemberJoined => "joined",
            K::MemberUpdated => "changed",
            K::MemberRevoked => "removed",
            K::IdentityAuthorized => "authorized",
            K::IdentityUpdated => "changed",
            K::IdentityRevoked => "revoked",
            K::InviteCreated => "invited someone",
            K::InviteRevoked => "withdrew an invitation",
            K::ProjectCreated => "created project",
            K::ProjectUpdated => "changed project",
            K::TaskCreated => "created",
            K::TaskUpdated => "edited",
            K::TaskAssigned => "assigned",
            K::TaskClaimed => "claimed",
            K::ClaimRenewed => "renewed the claim on",
            K::ClaimReleased => "released",
            K::TaskCompleted => "completed",
            K::TaskCancelled => "cancelled",
            K::TaskReopened => "reopened",
            K::WorkSubmitted => "submitted",
            K::ReviewRequested => "asked for a review of",
            K::ReviewClaimed => "started to review",
            K::ReviewRenewed => "went on to review",
            K::ReviewReleased => "stopped reviewing",
            K::ReviewSubmitted => self
                .state
                .reviews
                .get(&event.subject_id)
                .map_or("reviewed", verdict_phrase),
            K::ReviewWithdrawn => "withdrew a review of",
            K::QuestionAsked => "asked about",
            K::QuestionAnswered => "answered about",
            K::QuestionWithdrawn => "withdrew a question about",
            K::CommentAdded if event.attachment_name.is_some() => "attached",
            K::CommentAdded => "commented on",
            K::InboxAcked => "cleared the inbox",
        }
    }

    fn live(&self, id: &str, tint: Rgba) -> Option<impl IntoElement + use<>> {
        self.live
            .contains(id)
            .then(|| sweep(SharedString::from(format!("live-{id}")), tint))
    }
}

/// The start of a Markdown document as one line of plain text of at most `max` bytes. What the reader would draw as a
/// style, a list or a link loses its marks, and everything else stays as written.
pub fn excerpt(markdown: &str, max: usize) -> String {
    /// Rows are drawn often, so the rest of a long document is not even parsed.
    const SOURCE_MAX: usize = 2048;
    let loose = |c: char| c == '*' || c.is_whitespace();

    let mut source = markdown[..markdown.floor_char_boundary(SOURCE_MAX)].to_owned();
    let cut = source.len() < markdown.len();
    if cut {
        // Close a link or a bold text that goes on, or its address or its asterisks would show.
        source.truncate(source.trim_end_matches(loose).len());
        if source.rfind("](") > source.rfind(')') {
            source.push(')');
        }
        source.push_str("**");
    }
    let mut line = String::with_capacity(source.len());
    for event in crate::reader::events(&source) {
        match event {
            Event::Html(html) | Event::InlineHtml(html)
                if matches!(html.trim(), "<br>" | "<br/>" | "<br />") =>
            {
                line.push(' ')
            }
            // Other tags stay, since `Vec<Id>` has one too.
            Event::Text(text) | Event::Code(text) | Event::Html(text) | Event::InlineHtml(text) => {
                line.push_str(&text)
            }
            Event::Start(
                Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Link { .. }
                | Tag::Image { .. },
            )
            | Event::End(
                TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Link
                | TagEnd::Image,
            )
            | Event::FootnoteReference(_) => {}
            // The edge of a block, or a line break.
            _ => line.push(' '),
        }
    }
    if cut {
        line.truncate(line.trim_end_matches(loose).len());
        line.push('…');
    }
    // `&#x202e;` is harmless until it is decoded.
    war_core::snippet(&line, max).replace(is_unsafe, "")
}

/// A thin line with the name of a day in its middle.
pub fn date_line(id: impl Into<ElementId>, at: Millis) -> Stateful<Div> {
    let day = SharedString::from(time::day(at));
    let line = || {
        separator()
            .flex_1()
            .min_w_0()
            .bg(gpui::Hsla::from(color::TEXT).opacity(0.14))
    };
    div()
        .id(id)
        .role(gpui::Role::Heading)
        .aria_label(day.clone())
        .flex()
        .items_center()
        .gap(px(12.))
        .child(line())
        .child(
            div()
                .flex_none()
                .type_label()
                .font_weight(FontWeight::MEDIUM)
                .text_color(color::MUTED)
                .child(day),
        )
        .child(line())
}

/// A portrait or an icon, a title with a time at its end, and a quieter line below.
fn two_lines(
    mark: impl IntoElement,
    title_tint: Rgba,
    title: String,
    time: String,
    second_tint: Rgba,
    second: impl Into<SharedString>,
) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .gap(px(10.))
        .child(mark)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(title_tint)
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_none()
                                .type_label()
                                .text_color(color::FAINT)
                                .child(time),
                        ),
                )
                .child(
                    div()
                        .mt(px(2.))
                        .truncate()
                        .type_label()
                        .text_color(second_tint)
                        .child(second.into()),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_is_plain_text_on_one_line() {
        let cases = [
            (
                "Which spring do we send to tooling?\n\n- **1.2 N** is softer\n- **1.6 N** clicks",
                "Which spring do we send to tooling? 1.2 N is softer 1.6 N clicks",
            ),
            (
                "See [the *plan*](https://example.com/a) and ![a sketch](b.png)",
                "See the plan and a sketch",
            ),
            ("<https://example.com>", "https://example.com"),
            (
                "Workstream · Latency (t3-thread://v2/abc/mcp:launch:123)",
                "Workstream · Latency",
            ),
            (
                "[Latency](t3-thread://v2/abc) · <t3-thread://v2/def>",
                "Latency · T3 thread",
            ),
            ("`t3-thread://v2/abc`", "t3-thread://v2/abc"),
            ("```\nt3-thread://v2/abc\n```", "t3-thread://v2/abc"),
            (
                "# Goal\nShip __it__\n\n> [!NOTE]\n> Soon",
                "Goal Ship it Soon",
            ),
            (
                "1. One\n2. Two\n   - [x] Three\n\n---\n\n| A | B |\n|---|---|\n| c | d |",
                "One Two Three A B c d",
            ),
            ("```rust\nlet a = 1;\n```\nThen", "let a = 1; Then"),
            ("~~No~~ `a * b`\\\nnext<br>line", "No a * b next line"),
            ("a&#x202e;b", "ab"),
            ("Not \\*bold\\*", "Not *bold*"),
            // Not Markdown, so nothing changes.
            (
                "2 * 3 * 4, snake_case_name, Vec<Id> & #12",
                "2 * 3 * 4, snake_case_name, Vec<Id> & #12",
            ),
            ("Theo Aster", "Theo Aster"),
            ("", ""),
        ];
        for (markdown, plain) in cases {
            assert_eq!(excerpt(markdown, 160), plain, "{markdown:?}");
        }
    }

    #[test]
    fn a_cut_excerpt_leaves_no_marks_open() {
        assert_eq!(excerpt("**Pick one** of these", 12), "Pick one…");
        assert_eq!(excerpt("Pick **one of these**", 12), "Pick one…");

        let bold = excerpt(&format!("**{}end**", "word ".repeat(1000)), 160);
        assert!(bold.starts_with("word word") && bold.ends_with('…'));
        assert!(!bold.contains('*') && bold.len() <= 160, "{bold}");

        let link = format!("[Log](https://example.com/{}) is long", "a".repeat(4000));
        assert_eq!(excerpt(&link, 160), "Log…");
    }

    #[test]
    fn each_day_of_activity_has_one_date_that_cannot_be_selected() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let session = Session::new(runtime.handle().clone(), None);
        // Whole days apart, so the time zone and the time of day do not matter.
        let days_ago = |days: i64| session.now() / 1000 * 1000 - days * 86_400_000;
        let (today, before) = (days_ago(0), days_ago(3));
        let event = |seq, at, kind| Activity {
            seq,
            at,
            actor: session.me().clone(),
            kind,
            subject_id: String::new(),
            project_id: None,
            task_id: Some("task".into()),
            detail: "Draft".into(),
            attachment_name: None,
        };
        let created = |seq, at| event(seq, at, ActivityKind::TaskCreated);
        let mut state = State::default();
        // Noise is not shown, so its day is not named either.
        state.activity.extend([
            event(3, days_ago(2), ActivityKind::ClaimRenewed),
            created(4, today),
            created(5, today),
        ]);
        let earlier = [created(2, before), created(1, before)];

        let rows = rows(
            View::Activity,
            &session,
            &state,
            &Filter::default(),
            &earlier,
            true,
        );
        let expected = [
            Row::Date(today),
            Row::Event(created(5, today)),
            Row::Event(created(4, today)),
            Row::Date(before),
            Row::Event(created(2, before)),
            Row::Event(created(1, before)),
            Row::Earlier,
        ];
        assert_eq!(rows, expected);
        assert!(
            rows.iter()
                .all(|row| row.key().is_some() == matches!(row, Row::Event(_)))
        );
    }
}
