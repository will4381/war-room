//! The four lists: what is in them, in which order, and how a row looks.

use std::{cmp::Reverse, collections::HashSet};

use gpui::{Div, FontWeight, Rgba, SharedString, Stateful, div, prelude::*, px};
use war_core::{
    Activity, ActivityKind, Id, InboxItem, InboxKind, Millis, Priority, Review, State, Task, TaskFilter, TaskStatus,
    Verdict, text_matches,
};
use war_motion::sweep;
use war_ui::{Icon, Status, Type, color, icon, row, status, tag};

use crate::{
    look::GLYPH,
    session::{Session, status_word},
    time,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Inbox,
    Projects,
    Tasks,
    Activity,
}

impl View {
    pub const ALL: [Self; 4] = [Self::Inbox, Self::Projects, Self::Tasks, Self::Activity];

    pub fn label(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Projects => "Projects",
            Self::Tasks => "Tasks",
            Self::Activity => "Activity",
        }
    }

    pub fn key(self) -> &'static str {
        ["1", "2", "3", "4"][self as usize]
    }

    /// All rows of a list are equally high, so that thousands of them cost nothing.
    pub fn row_height(self) -> f32 {
        match self {
            Self::Inbox | Self::Projects => 60.,
            Self::Tasks => 40.,
            Self::Activity => 36.,
        }
    }
}

/// What the user wants to see of a list. Every condition must hold.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub text: String,
    pub project_id: Option<Id>,
    /// Assigned to this member or their agents, or claimed by them.
    pub member_id: Option<Id>,
    pub status: Option<TaskStatus>,
    pub min_priority: Option<Priority>,
    pub blocked: bool,
    /// Also finished tasks and archived projects.
    pub closed: bool,
}

impl Filter {
    fn wants_closed(&self) -> bool {
        self.closed || !self.text.trim().is_empty() || self.status.is_some_and(TaskStatus::is_closed)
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
            task.assignee.as_ref().is_some_and(|a| a.member_id == *member)
                || task.active_claim(now).is_some_and(|c| c.holder.member_id == *member)
        };
        (self.wants_closed() || !task.status.is_closed())
            && self.member_id.as_ref().is_none_or(concerns)
            && filter.matches(task, now)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Heading(SharedString),
    Inbox(InboxItem),
    Project(Id),
    Task(Id),
    Event(Activity),
    /// Asks the server for more when it comes into view.
    Earlier,
}

impl Row {
    /// Identifies a row while others come and go. Rows without a key cannot be selected.
    pub fn key(&self) -> Option<String> {
        match self {
            Self::Heading(_) | Self::Earlier => None,
            Self::Inbox(item) => Some(item.id.clone()),
            Self::Project(id) | Self::Task(id) => Some(id.clone()),
            Self::Event(event) => Some(event.seq.to_string()),
        }
    }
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
) -> Vec<Row> {
    let now = session.now();
    let text = filter.text.trim();
    let found = |fields: &[&str]| text.is_empty() || text_matches(text, fields);
    match view {
        View::Inbox => war_core::inbox(state, session.me(), now, false)
            .into_iter()
            .filter(|item| found(&[&item.title, &session.who(state, &item.from), &format!("#{}", item.task_number)]))
            .map(Row::Inbox)
            .collect(),
        View::Projects => {
            let mut projects: Vec<_> = state
                .projects
                .values()
                .filter(|p| (filter.wants_closed() || p.archived_at.is_none()) && found(&[&p.name, &p.description]))
                .collect();
            projects.sort_by_cached_key(|p| (p.archived_at.is_some(), p.name.to_lowercase()));
            projects.into_iter().map(|p| Row::Project(p.id.clone())).collect()
        }
        View::Tasks => {
            let mut tasks: Vec<_> = state.tasks.values().filter(|t| filter.matches(t, now)).collect();
            tasks.sort_by_key(|t| (group(t.status_at(now)), Reverse(t.priority), Reverse(t.updated_at)));
            let mut rows = Vec::with_capacity(tasks.len() + 5);
            let mut last = None;
            for task in tasks {
                let status = task.status_at(now);
                if last.replace(status) != Some(status) {
                    rows.push(Row::Heading(status_word(status).into()));
                }
                rows.push(Row::Task(task.id.clone()));
            }
            rows
        }
        View::Activity => {
            let mut rows = Vec::new();
            let mut last = None;
            for event in state.activity.iter().rev().chain(earlier) {
                if event.kind.is_noise() || !found(&[&event.detail, &session.who(state, &event.actor)]) {
                    continue;
                }
                if !last.is_some_and(|at| time::same_day(at, event.at)) {
                    rows.push(Row::Heading(time::day(event.at).into()));
                }
                last = Some(event.at);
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

/// A verdict as an icon and its color.
pub fn verdict_mark(review: &Review) -> (Icon, Rgba) {
    match review.outcome.as_ref().map(|o| o.verdict) {
        Some(Verdict::Approved) => (Icon::Check, color::SUCCESS),
        Some(Verdict::ChangesRequested) => (Icon::Undo, color::ACTION),
        Some(Verdict::Commented) | None => (Icon::Eye, color::MUTED),
    }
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
    pub fn row(&self, index: usize, item: &Row, selected: bool) -> Stateful<Div> {
        let base = row(("row", index), selected).h_full().px(px(10.)).gap(px(10.));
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
            Row::Inbox(item) => self.inbox(base, item),
            Row::Project(id) => self.project(base, id),
            Row::Task(id) => match self.state.tasks.get(id) {
                Some(task) => self.task(base, task),
                None => base,
            },
            Row::Event(event) => self.event(base, event),
            Row::Earlier => base.text_color(color::FAINT).child("Loading earlier activity"),
        }
    }

    fn inbox(&self, base: Stateful<Div>, item: &InboxItem) -> Stateful<Div> {
        let (glyph, tint, reason) = self.reason(item);
        let (tint, title) = if item.acked { (color::FAINT, color::MUTED) } else { (tint, color::TEXT) };
        base.aria_label(format!("{}. {reason}", item.title))
            .child(two_lines(glyph, tint, title, item.title.clone(), time::short(item.at), reason))
            .children(self.live(&item.subject_id, tint))
    }

    /// Why something is in the inbox: an icon, its color, and a sentence.
    pub fn reason(&self, item: &InboxItem) -> (Icon, Rgba, SharedString) {
        let who = self.session.who(self.state, &item.from);
        let review = self.state.reviews.get(&item.subject_id);
        let question = self.state.questions.get(&item.subject_id);
        let revision = |review: &Review| format!("revision {}", review.submission_version);
        match item.kind {
            InboxKind::Assigned if item.from.principal_id() == self.session.me().principal_id() => {
                (Icon::User, color::MUTED, "You took this on".into())
            }
            InboxKind::Assigned => (Icon::User, color::TEXT, format!("{who} assigned this to you").into()),
            InboxKind::SubmissionReceived => {
                let version = self.state.tasks.get(&item.task_id).map_or(0, |t| t.latest_version);
                (Icon::FileText, color::MUTED, format!("{who} submitted revision {version}").into())
            }
            InboxKind::ReviewRequested => {
                let revision = review.map(revision).unwrap_or_default();
                (Icon::Eye, color::TEXT, format!("{who} asks you to review {revision}").into())
            }
            InboxKind::ReviewCompleted => {
                let Some(review) = review else { return (Icon::Eye, color::MUTED, "Reviewed".into()) };
                let (glyph, tint) = verdict_mark(review);
                (glyph, tint, format!("{who} {} {}", verdict_phrase(review), revision(review)).into())
            }
            InboxKind::QuestionAsked => {
                let body = question.map(|q| war_core::snippet(&q.body, 160)).unwrap_or_default();
                let tint = if question.is_some_and(|q| q.blocking) { color::ACTION } else { color::TEXT };
                (Icon::HelpCircle, tint, format!("{who} asks: {body}").into())
            }
            InboxKind::QuestionAnswered => {
                let answer = question.and_then(|q| q.answer.as_ref());
                let body = answer.map(|a| war_core::snippet(&a.body, 160)).unwrap_or_default();
                (Icon::Reply, color::TEXT, format!("{who} answered: {body}").into())
            }
        }
    }

    fn project(&self, base: Stateful<Div>, id: &Id) -> Stateful<Div> {
        let Some(project) = self.state.projects.get(id) else { return base };
        let tasks = self.state.tasks.values().filter(|t| t.project_id.as_ref() == Some(id) && !t.status.is_closed());
        let (mut counts, mut blocked) = ([0; 3], 0);
        for task in tasks {
            counts[usize::from(group(task.status_at(self.now)))] += 1;
            blocked += usize::from(task.is_blocked());
        }
        let parts = [(counts[0], "in review"), (counts[1], "in progress"), (counts[2], "open")];
        let parts: Vec<_> = parts.into_iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
        let summary = match (project.archived_at, parts.is_empty()) {
            (Some(at), _) => format!("Archived {}", time::short(at)),
            (None, true) => "Nothing open".into(),
            (None, false) => parts.join(", "),
        };
        let title = if project.archived_at.is_some() { color::MUTED } else { color::TEXT };
        base.aria_label(format!("{}. {summary}", project.name))
            .child(two_lines(Icon::Folder, color::MUTED, title, project.name.clone(), String::new(), summary))
            .when(blocked > 0, |el| el.child(tag(format!("{blocked} blocked"), color::ACTION)))
            .children(self.live(id, color::WORKING))
    }

    pub fn task(&self, base: Stateful<Div>, task: &Task) -> Stateful<Div> {
        let mark = task_status(task, self.now);
        let closed = task.status.is_closed();
        let person = match task.active_claim(self.now) {
            Some(claim) => Some(self.session.who(self.state, &claim.holder)),
            None => task.assignee.as_ref().map(|target| self.session.whom(self.state, target)),
        };
        let urgent = match task.priority {
            _ if closed => None,
            Priority::Urgent => Some(color::ACTION),
            Priority::High => Some(color::MUTED),
            Priority::Normal | Priority::Low => None,
        };
        let important = if urgent.is_some() { format!(", {}", priority_word(task.priority)) } else { String::new() };
        base.aria_label(format!("#{} {}, {}{important}", task.number, task.title, mark.label()))
            .child(div().flex().flex_none().justify_center().w(GLYPH).child(status(("task", task.number as u64), mark)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(!closed, |el| el.font_weight(FontWeight::MEDIUM))
                    .text_color(if closed { color::MUTED } else { color::TEXT })
                    .child(task.title.clone()),
            )
            .children(
                person.map(|name| {
                    div().flex_none().max_w(px(120.)).truncate().type_label().text_color(color::FAINT).child(name)
                }),
            )
            // Always there, so that the names above and below line up.
            .child(div().flex_none().w(px(14.)).children(urgent.map(|tint| icon(Icon::ArrowUp, tint))))
            .children(self.live(&task.id, mark.color()))
    }

    fn event(&self, base: Stateful<Div>, event: &Activity) -> Stateful<Div> {
        let who = self.session.who(self.state, &event.actor);
        let what = self.phrase(event);
        let (glyph, tint) = self.glyph(event);
        base.aria_label(format!("{who} {what} {}", event.detail))
            .gap(px(5.))
            .child(icon(glyph, tint).size(GLYPH).mr(px(5.)))
            .child(div().flex_none().max_w(px(140.)).truncate().font_weight(FontWeight::MEDIUM).child(who))
            .child(div().flex_none().text_color(color::FAINT).child(what))
            .child(div().flex_1().min_w_0().truncate().text_color(color::MUTED).child(event.detail.clone()))
            .child(div().flex_none().type_label().text_color(color::FAINT).child(time::clock(event.at)))
            .children(self.live(&event.seq.to_string(), color::TEXT))
    }

    /// What it was about. Only a verdict and the end of a task have a color.
    fn glyph(&self, event: &Activity) -> (Icon, Rgba) {
        use ActivityKind as K;
        let glyph = match event.kind {
            K::ReviewSubmitted => {
                return self.state.reviews.get(&event.subject_id).map_or((Icon::Eye, color::MUTED), verdict_mark);
            }
            K::TaskCompleted => return (Icon::Check, color::SUCCESS),
            K::WorkspaceCreated | K::WorkspaceRenamed | K::WorkspaceRestored => Icon::Globe,
            K::MemberJoined | K::MemberUpdated | K::MemberRevoked | K::TaskAssigned => Icon::User,
            K::IdentityAuthorized | K::IdentityUpdated | K::IdentityRevoked => Icon::Key,
            K::InviteCreated | K::InviteRevoked => Icon::UserPlus,
            K::ProjectCreated | K::ProjectUpdated => Icon::Folder,
            K::TaskCreated => Icon::Plus,
            K::TaskUpdated => Icon::Pencil,
            K::TaskClaimed | K::ClaimRenewed | K::ClaimReleased => Icon::Bookmark,
            K::TaskCancelled => Icon::CrossCircle,
            K::TaskReopened => Icon::Refresh,
            K::WorkSubmitted => Icon::FileText,
            K::ReviewRequested | K::ReviewClaimed | K::ReviewRenewed | K::ReviewReleased | K::ReviewWithdrawn => Icon::Eye,
            K::QuestionAsked | K::QuestionWithdrawn => Icon::HelpCircle,
            K::QuestionAnswered => Icon::Reply,
            K::CommentAdded => Icon::Chat,
            K::InboxAcked => Icon::Inbox,
        };
        (glyph, color::FAINT)
    }

    /// Continues the name of whoever did it, and is continued by `event.detail`.
    fn phrase(&self, event: &Activity) -> &'static str {
        use ActivityKind as K;
        match event.kind {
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
            K::ReviewRequested => "asks to review",
            K::ReviewClaimed => "is reviewing",
            K::ReviewRenewed => "is still reviewing",
            K::ReviewReleased => "stopped reviewing",
            K::ReviewSubmitted => self.state.reviews.get(&event.subject_id).map_or("reviewed", verdict_phrase),
            K::ReviewWithdrawn => "withdrew a review of",
            K::QuestionAsked => "asked about",
            K::QuestionAnswered => "answered about",
            K::QuestionWithdrawn => "withdrew a question about",
            K::CommentAdded => "commented on",
            K::InboxAcked => "cleared the inbox",
        }
    }

    fn live(&self, id: &str, tint: Rgba) -> Option<impl IntoElement + use<>> {
        self.live.contains(id).then(|| sweep(SharedString::from(format!("live-{id}")), tint))
    }
}

/// An icon, a title with a time at its end, and a quieter line below.
fn two_lines(
    glyph: Icon,
    tint: Rgba,
    title_tint: Rgba,
    title: String,
    time: String,
    second: impl Into<SharedString>,
) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .gap(px(10.))
        .child(icon(glyph, tint).size(GLYPH).mt(px(2.)))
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
                        .child(div().flex_none().type_label().text_color(color::FAINT).child(time)),
                )
                .child(div().mt(px(2.)).truncate().type_label().text_color(color::FAINT).child(second.into())),
        )
}
