//! One task in full, and the reading view for its texts.

mod attachments;
mod intelligence;
mod next;
pub(crate) use next::next_line;
mod writer;

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, EventEmitter, FontWeight, ListAlignment,
    ListOffset, ListState, PathBuilder, Pixels, Rgba, Role, SharedString, Task, Window, canvas,
    div, list, point, prelude::*, px, relative,
};
use war_core::{
    Actor, Id, Millis, QuestionStatus, Review, ReviewStatus, State, Submission, Task as Work,
    TaskStatus,
};
use war_motion::sweep;
use war_protocol::{Query, QueryResult};
use war_ui::{Button, Icon, IconButton, RADIUS, Type, color};

use crate::{
    keys::{CopyMarkdown, DocumentActions, NextRevision, PreviousRevision, Read},
    layout_probe::LayoutProbe,
    lists::{date_line, verdict_phrase, verdict_tint},
    look::{column, hint, leading, margin, one_line},
    portraits::{Face, SMALL},
    reader::Reader,
    room::{BAR, dispatch},
    session::{Notice, Session, SessionEvent, status_word},
    time,
};

/// Texts start below the name of their author, not below the portrait.
const INDENT: f32 = SMALL + 10.;
/// Files that stay in sight while the history is closed.
const FILES: usize = 3;
/// Longer texts are cut here in the timeline, and open in the reading view.
const PREVIEW_BLOCKS: usize = 6;
/// Holding an arrow key passes many rows. Only the one where it stops is asked for.
const SETTLE: Duration = Duration::from_millis(140);
/// Texts of revisions never change, so they are kept, but not forever.
const KEPT_BODIES: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Subject {
    #[default]
    Nothing,
    Task(Id),
}

/// What the window has to do.
pub enum DetailEvent {
    /// Choose an agent for this task. Nothing is committed yet.
    Deploy(Id),
    /// The control that had the focus is gone.
    Refocus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Head,
    Brief,
    /// What has to happen now, followed by any dependent work.
    Next,
    Links,
    /// How many entries it has, and whether they show.
    History(usize, bool),
    PullRequest(war_core::intel::PrRef, Millis),
    /// The server has older entries than the state.
    Earlier,
    Submission(Id),
    Review(Id),
    Question(Id),
    Comment(Id),
    Closing,
    /// Above the first entry of a day. The first one also ends what the task is.
    Date(Millis),
}

enum Body {
    Loading,
    Ready(Reader),
    Failed(SharedString),
}

/// The ID of the record whose text fills the view.
struct Reading {
    id: Id,
    list: ListState,
}

pub struct Detail {
    session: Entity<Session>,
    subject: Subject,
    about: Option<Id>,
    entries: Vec<Entry>,
    list: ListState,
    /// The user has not scrolled yet, so what arrives late may still bring `about` into view.
    arriving: bool,
    readers: HashMap<Id, Reader>,
    bodies: HashMap<Id, Body>,
    older: Option<String>,
    loading: Option<Task<()>>,
    shown_at: Option<Instant>,
    reading: Option<Reading>,
    preview: Option<attachments::Preview>,
    expanded_reports: HashSet<war_core::intel::PrRef>,
    live: HashSet<Id>,
    next: Option<next::Next>,
    writer: Option<writer::Writer>,
    /// `None` until the user, or what they came for, opens or closes the history.
    unfolded: Option<bool>,
}

impl EventEmitter<DetailEvent> for Detail {}

impl Detail {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&session, |this, _, cx| this.sync(cx)).detach();
        cx.subscribe_in(&session, window, |this, _, event, _, cx| match event {
            SessionEvent::Live(event) if event.activity.task_id.as_deref() == this.task_id() => {
                this.live.insert(event.activity.subject_id.clone());
            }
            SessionEvent::Reset => this.load(cx),
            _ => {}
        })
        .detach();
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        let this = cx.weak_entity();
        list.set_scroll_handler(move |_, _, cx| {
            this.update(cx, |this, _| this.arriving = false).ok();
        });
        Self {
            session,
            subject: Subject::Nothing,
            about: None,
            entries: vec![],
            list,
            arriving: true,
            readers: HashMap::new(),
            bodies: HashMap::new(),
            older: None,
            loading: None,
            shown_at: None,
            reading: None,
            preview: None,
            expanded_reports: HashSet::new(),
            live: HashSet::new(),
            next: None,
            writer: None,
            unfolded: None,
        }
    }

    pub fn task_id(&self) -> Option<&str> {
        match &self.subject {
            Subject::Task(id) => Some(id),
            _ => None,
        }
    }

    pub fn subject(&self) -> &Subject {
        &self.subject
    }

    /// The question or review that the user came for.
    pub fn about(&self) -> Option<&str> {
        self.about.as_deref()
    }

    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// Nothing that somebody else does should replace the page now.
    pub fn is_writing(&self) -> bool {
        self.writer.is_some()
    }

    pub fn show(&mut self, subject: Subject, about: Option<Id>, cx: &mut Context<Self>) {
        if self.subject == subject {
            if self.about != about {
                self.about = about;
                (self.writer, self.unfolded) = (None, None);
                self.arrive(cx);
            }
            return;
        }
        (self.subject, self.about, self.arriving) = (subject, about, true);
        (self.reading, self.older) = (None, None);
        self.preview = None;
        (self.next, self.writer, self.unfolded) = (None, None, None);
        self.expanded_reports.clear();
        self.entries.clear();
        self.readers.clear();
        self.live.clear();
        self.list.reset(0);
        self.sync(cx);
        self.load(cx);
    }

    pub fn reveal_link(&mut self, cx: &mut Context<Self>) {
        self.list.scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        self.unfolded = None;
        self.arrive(cx);
    }

    fn arrive(&mut self, cx: &mut Context<Self>) {
        self.arriving = true;
        self.sync(cx);
    }

    /// Opens the history if what the user came for is only there.
    fn unfold(&mut self, state: &State) {
        let Some(about) = self.about.as_ref().filter(|_| self.unfolded.is_none()) else {
            return;
        };
        let known = state.submissions.contains_key(about)
            || state.reviews.contains_key(about)
            || state.questions.contains_key(about)
            || state.comments.contains_key(about);
        if known {
            let shown = self.next.as_ref().and_then(|next| next.subject.as_ref());
            self.unfolded = Some(shown != Some(about));
        }
    }

    fn toggle_history(&mut self, cx: &mut Context<Self>) {
        self.arriving = false;
        self.unfolded = Some(!self.unfolded.unwrap_or(false));
        self.sync(cx);
    }

    /// Scrolls to what the user came for. For a review that is still to be written, that is the revision.
    fn reveal(&self, cx: &App) {
        if !self.arriving {
            return;
        }
        let state = self.session.read(cx).state();
        let asked = self
            .about
            .as_ref()
            .and_then(|id| state.reviews.get(id))
            .filter(|r| r.outcome.is_none());
        let about = asked
            .map(|review| &review.submission_id)
            .or(self.about.as_ref());
        let index = self.entries.iter().position(|entry| match entry {
            Entry::Submission(id)
            | Entry::Review(id)
            | Entry::Question(id)
            | Entry::Comment(id) => Some(id) == about,
            _ => false,
        });
        if let Some(index) = index {
            // A date belongs to the first entry below it.
            let dated = index > 0 && matches!(self.entries[index - 1], Entry::Date(_));
            let item_ix = index - usize::from(dated);
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
        }
    }

    // ------------------------------------------------------------ data

    fn sync(&mut self, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        // What the user is writing about stays, even if somebody else is faster.
        if self.writer.is_none() || self.next.is_none() {
            self.next = self.plan_next(&state, cx);
        }
        self.unfold(&state);
        let entries = self.build(&state);
        let (old, new) = (self.entries.len(), entries.len());
        let same = self
            .entries
            .iter()
            .zip(&entries)
            .take_while(|(a, b)| a == b)
            .count();
        let tail = self.entries[same..]
            .iter()
            .rev()
            .zip(entries[same..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        self.list.splice(same..old - tail, new - same - tail);
        self.entries = entries;
        // The same record can have a new text.
        self.list.remeasure_items(0..new);
        self.reveal(cx);
        if let Some(latest) = self.latest(&state) {
            self.fetch(latest, cx);
        }
        cx.notify();
    }

    fn build(&self, state: &State) -> Vec<Entry> {
        match &self.subject {
            Subject::Nothing => vec![],
            Subject::Task(id) => match state.tasks.get(id) {
                Some(task) => self.timeline(state, task),
                None => vec![],
            },
        }
    }

    /// What a task is, what it needs now, and then everything that happened to it, oldest first.
    fn timeline(&self, state: &State, task: &Work) -> Vec<Entry> {
        let submissions = state.submissions.values().filter(|s| s.task_id == task.id);
        let submissions = submissions.map(|s| (s.created_at, 0, Entry::Submission(s.id.clone())));
        let current = |r: &&Review| match r.status {
            ReviewStatus::Completed => true,
            ReviewStatus::Pending => {
                r.submission_version == task.latest_version && !task.status.is_closed()
            }
            ReviewStatus::Withdrawn => false,
        };
        let reviews = state
            .reviews
            .values()
            .filter(|r| r.task_id == task.id)
            .filter(current);
        let reviews = reviews.map(|r| {
            (
                r.outcome.as_ref().map_or(r.created_at, |o| o.at),
                1,
                Entry::Review(r.id.clone()),
            )
        });
        let questions = state.questions.values().filter(|q| q.task_id == task.id);
        let questions = questions.map(|q| (q.created_at, 2, Entry::Question(q.id.clone())));
        let comments = state.comments.values().filter(|c| c.task_id == task.id);
        let comments = comments.map(|c| (c.created_at, 3, Entry::Comment(c.id.clone())));
        // People may still comment on a closed task.
        let closing = task
            .status
            .is_closed()
            .then(|| (task.closed_at.unwrap_or(task.updated_at), 4, Entry::Closing));
        let history: Vec<_> = submissions
            .chain(reviews)
            .chain(questions)
            .chain(comments)
            .chain(closing)
            .collect();

        let role = state.strategy.plans.get(&task.id).map(|plan| &plan.role);
        let mut entries = vec![Entry::Head];
        let has_brief =
            !task.body.trim().is_empty() || role.is_some_and(|role| !role.trim().is_empty());
        // Put a direct request above the description, especially when following
        // a link to a question. Otherwise lead with what the task is about.
        let first = self.next.as_ref().is_some_and(|n| n.mine || n.blocking);
        if has_brief && !first {
            entries.push(Entry::Brief);
        }
        entries.push(Entry::Next);
        if has_brief && first {
            entries.push(Entry::Brief);
        }
        entries.push(Entry::Links);
        entries.extend(
            state
                .intel
                .pull_requests_for(&task.id)
                .map(|report| Entry::PullRequest(report.pr.clone(), report.reported_at)),
        );
        if history.is_empty() && self.older.is_none() {
            return entries;
        }
        let open = self.unfolded.unwrap_or(false);
        if !open {
            // Files are material for the work, not only a record of it.
            let mut files: Vec<_> = state
                .comments
                .values()
                .filter(|c| c.task_id == task.id && c.attachment.is_some())
                .collect();
            files.sort_by_key(|c| Reverse(c.created_at));
            let files = files.into_iter().take(FILES);
            entries.extend(files.map(|c| Entry::Comment(c.id.clone())));
        }
        entries.push(Entry::History(history.len(), open));
        if open {
            if self.older.is_some() {
                entries.push(Entry::Earlier);
            }
            entries.extend(dated(history));
        }
        entries
    }

    fn latest(&self, state: &State) -> Option<Id> {
        let mine = state
            .submissions
            .values()
            .filter(|s| Some(s.task_id.as_str()) == self.task_id());
        mine.max_by_key(|s| s.version).map(|s| s.id.clone())
    }

    /// Asks for what the state does not hold: comments, and the text of the latest revision.
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.task_id().map(str::to_owned) else {
            self.loading = None;
            return;
        };
        let passing = self
            .shown_at
            .replace(Instant::now())
            .is_some_and(|at| at.elapsed() < SETTLE);
        self.loading = Some(cx.spawn(async move |this, cx| {
            if passing {
                cx.background_executor().timer(SETTLE).await;
            }
            let Ok(answer) = this.update(cx, |this, cx| {
                this.session.read(cx).query(Query::Task { task }, cx)
            }) else {
                return;
            };
            // Offline, the state still has everything but the comments.
            if let Ok(QueryResult::Task(detail)) = answer.await {
                this.update(cx, |this, cx| {
                    this.older = detail.older;
                    this.sync(cx);
                })
                .ok();
            }
        }));
    }

    fn load_earlier(&mut self, cx: &mut Context<Self>) {
        let (Some(task_id), Some(before)) = (self.task_id().map(str::to_owned), self.older.clone())
        else {
            return;
        };
        let answer = self
            .session
            .read(cx)
            .query(Query::TaskHistory { task_id, before }, cx);
        self.loading = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| match answer {
                Ok(QueryResult::Task(detail)) => {
                    this.older = detail.older;
                    this.sync(cx);
                }
                Ok(_) => {}
                Err(error) => this.session.update(cx, |session, cx| {
                    let why = session.explain(&error);
                    session.set_notice(Some(Notice::error(why)), cx);
                }),
            })
            .ok();
        }));
    }

    /// Loads the text of a revision once.
    fn fetch(&mut self, submission_id: Id, cx: &mut Context<Self>) {
        if self.bodies.contains_key(&submission_id) {
            return;
        }
        if self.bodies.len() >= KEPT_BODIES {
            self.bodies.clear();
        }
        self.bodies.insert(submission_id.clone(), Body::Loading);
        let answer = self.session.read(cx).query(
            Query::Submission {
                submission_id: submission_id.clone(),
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                let body = match answer {
                    Ok(QueryResult::Submission { markdown, .. }) => {
                        Body::Ready(Reader::parse(&markdown))
                    }
                    Ok(_) => Body::Failed("The server sent something else.".into()),
                    Err(error) => Body::Failed(this.session.read(cx).explain(&error)),
                };
                this.bodies.insert(submission_id.clone(), body);
                let entry = Entry::Submission(submission_id.clone());
                if let Some(index) = this.entries.iter().position(|e| *e == entry) {
                    this.list.remeasure_items(index..index + 1);
                    this.reveal(cx);
                }
                if this.reading.as_ref().is_some_and(|r| r.id == submission_id) {
                    this.read(submission_id, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Parses a text once, and again when it changes.
    fn reader(&mut self, id: &str, text: &str) -> Reader {
        match self.readers.get(id) {
            Some(reader) if reader.source() == text => reader.clone(),
            _ => {
                let reader = Reader::parse(text);
                self.readers.insert(id.to_owned(), reader.clone());
                reader
            }
        }
    }

    // ------------------------------------------------------------ reading

    /// Opens the latest revision, or else the brief. Again to return.
    pub fn toggle_reading(&mut self, cx: &mut Context<Self>) {
        if self.reading.take().is_none() {
            let state = self.session.read(cx).state();
            let brief = || {
                let task = state.tasks.get(self.task_id()?)?;
                (!task.body.trim().is_empty()).then(|| task.id.clone())
            };
            if let Some(id) = self.latest(&state).or_else(brief) {
                self.read(id, cx);
            }
        }
        cx.notify();
    }

    pub fn stop_reading(&mut self, cx: &mut Context<Self>) {
        self.reading = None;
        cx.notify();
    }

    pub fn reading_id(&self) -> Option<&str> {
        self.reading.as_ref().map(|r| r.id.as_str())
    }

    pub fn read(&mut self, id: Id, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        if state.submissions.contains_key(&id) {
            self.fetch(id.clone(), cx);
        }
        let blocks = self.text(&id, &state).map_or(0, |reader| reader.len());
        self.reading = Some(Reading {
            id,
            list: ListState::new(blocks, ListAlignment::Top, px(600.)),
        });
        cx.notify();
    }

    fn text(&mut self, id: &str, state: &State) -> Option<Reader> {
        if state.submissions.contains_key(id) {
            return match self.bodies.get(id) {
                Some(Body::Ready(reader)) => Some(reader.clone()),
                _ => None,
            };
        }
        let task = state.tasks.get(id).map(|t| &t.body);
        let review = || {
            state
                .reviews
                .get(id)
                .and_then(|r| r.outcome.as_ref())
                .map(|o| &o.body)
        };
        let question = || state.questions.get(id).map(|q| &q.body);
        let comment = || state.comments.get(id).map(|c| &c.body);
        let text = task
            .or_else(review)
            .or_else(question)
            .or_else(comment)?
            .clone();
        Some(self.reader(id, &text))
    }

    /// Reads the revision before or after the one on screen.
    pub fn turn(&mut self, by: i64, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let Some(id) = self
            .reading
            .as_ref()
            .map(|r| r.id.clone())
            .or_else(|| self.latest(&state))
        else {
            return;
        };
        let Some(current) = state.submissions.get(&id) else {
            return;
        };
        let wanted = i64::from(current.version) + by;
        let next = state
            .submissions
            .values()
            .find(|s| s.task_id == current.task_id && i64::from(s.version) == wanted);
        if let Some(next) = next {
            self.read(next.id.clone(), cx);
        }
    }

    pub fn copy_markdown(&mut self, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let shown = self.reading.as_ref().map(|r| r.id.clone());
        let id = shown
            .or_else(|| self.latest(&state))
            .or_else(|| self.task_id().map(str::to_owned));
        let Some(reader) = id.and_then(|id| self.text(&id, &state)) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(reader.source().to_string()));
        self.session.update(cx, |session, cx| {
            session.set_notice(Some(Notice::info("Copied as Markdown.")), cx)
        });
    }

    pub fn scroll(&mut self, by: Pixels, cx: &mut Context<Self>) {
        self.arriving = false;
        self.scrolled_list().scroll_by(by);
        cx.notify();
    }

    pub fn scroll_page(&mut self, pages: f32, cx: &mut Context<Self>) {
        let height = self.scrolled_list().viewport_bounds().size.height;
        self.scroll(height * 0.9 * pages, cx);
    }

    pub fn scroll_to_end(&mut self, end: bool, cx: &mut Context<Self>) {
        self.arriving = false;
        let list = self.scrolled_list();
        if end {
            list.scroll_to_end()
        } else {
            list.scroll_to(ListOffset::default())
        }
        cx.notify();
    }

    fn scrolled_list(&self) -> &ListState {
        self.reading
            .as_ref()
            .map_or(&self.list, |reading| &reading.list)
    }

    // ------------------------------------------------------------ drawing

    fn render_entry(&mut self, index: usize, margin: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.clone();
        let session = session.read(cx);
        let (state, now) = (session.state(), session.now());
        let Some(entry) = self.entries.get(index).cloned() else {
            return div().into_any_element();
        };
        let last = index + 1 == self.entries.len();
        let content = match &entry {
            Entry::Head => self
                .task_id()
                .and_then(|id| state.tasks.get(id))
                .map(|task| {
                    div().pt(px(16.)).pb(px(12.)).child(
                        div()
                            .id("task-title")
                            .role(Role::Heading)
                            .aria_label(task.title.clone())
                            .type_display()
                            .child(task.title.clone()),
                    )
                }),
            Entry::PullRequest(pr, _) => state
                .intel
                .pull_request(pr)
                .map(|report| self.report(index, report, &state, session, cx)),
            Entry::Brief => self.purpose(&state, cx),
            Entry::Next => self.next_step(&state, cx),
            Entry::Links => self
                .task_id()
                .and_then(|id| state.tasks.get(id))
                .map(|task| self.unlocked(&state, task, cx)),
            Entry::History(count, open) => Some(self.history(*count, *open, cx)),
            Entry::Date(at) => Some(div().py(px(4.)).child(date_line("date", *at))),
            Entry::Earlier => Some(
                div().pb(px(12.)).flex().child(
                    Button::new("earlier", "Show earlier entries")
                        .quiet()
                        .on_click(cx.listener(|this, _, _, cx| this.load_earlier(cx))),
                ),
            ),
            Entry::Submission(id) => state
                .submissions
                .get(id)
                .map(|s| self.submission(s, &state, cx)),
            Entry::Review(id) => state
                .reviews
                .get(id)
                .map(|r| self.review(r, &state, now, cx)),
            Entry::Question(id) => state
                .questions
                .contains_key(id)
                .then(|| self.question(id, &state, cx)),
            Entry::Comment(id) => state.comments.get(id).map(|comment| {
                if let Some(file) = &comment.attachment {
                    let head = self
                        .line(color::MUTED, &comment.author, "attached a file", &state, cx)
                        .child(self.link_time(time::clock(comment.created_at), id, &state, cx));
                    return record().child(head).child(self.attachment(id, file, cx));
                }
                let reader = self.reader(id, &comment.body);
                record()
                    .child(
                        self.line(color::MUTED, &comment.author, "", &state, cx)
                            .child(self.link_time(time::clock(comment.created_at), id, &state, cx)),
                    )
                    .child(self.preview(reader, id.clone(), INDENT, cx))
            }),
            Entry::Closing => self
                .task_id()
                .and_then(|id| state.tasks.get(id))
                .map(|t| self.closing(t, &state, cx)),
        };
        let subject = match &entry {
            Entry::Submission(id)
            | Entry::Review(id)
            | Entry::Question(id)
            | Entry::Comment(id) => Some(id),
            _ => None,
        };
        let fresh = match &entry {
            // Something new is behind it. The count replays the sweep.
            Entry::History(count, false) if !self.live.is_empty() => {
                Some(format!("history-{count}"))
            }
            _ => subject.filter(|id| self.live.contains(*id)).cloned(),
        };
        // Each Markdown document restarts its block indices at zero. Scope the GPUI
        // accessibility and focus IDs to this record even as entries are inserted.
        let key = match &entry {
            Entry::Submission(id) => format!("revision-{id}"),
            Entry::Review(id) => format!("review-{id}"),
            Entry::Question(id) => format!("question-{id}"),
            Entry::Comment(id) => format!("comment-{id}"),
            // The field for an answer keeps its place while other entries come and go.
            Entry::Next => "next-step".into(),
            _ => format!("section-{index}"),
        };
        div()
            .id(SharedString::from(key))
            .relative()
            .w_full()
            .when(last, |el| el.pb(px(64.)))
            .children(
                fresh.map(|id| sweep(SharedString::from(format!("live-{id}")), color::WORKING)),
            )
            .children(content.map(|el| column(margin).child(el)))
            .into_any_element()
    }

    fn history(&self, count: usize, open: bool, cx: &Context<Self>) -> Div {
        let more = if self.older.is_some() { "+" } else { "" };
        let arrow = if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        div()
            .py(px(12.))
            .child(
                div()
                    .id("history")
                    .role(Role::Button)
                    .aria_label(format!("History, {count}{more}"))
                    .aria_expanded(open)
                    .tab_index(0)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .h(px(30.))
                    .mx(px(-7.))
                    .px(px(7.))
                    .rounded(RADIUS)
                    .text_color(color::MUTED)
                    .hover(|s| s.bg(color::HOVER).text_color(color::TEXT))
                    .focus_visible(|s| s.bg(color::CONTROL).text_color(color::TEXT))
                    .child("History")
                    .child(
                        div()
                            .type_label()
                            .text_color(color::FAINT)
                            .child(format!("{count}{more}")),
                    )
                    .child(div().flex_1())
                    .child(war_ui::icon(arrow, color::MUTED))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_history(cx))),
            )
            .when(open, |el| {
                let session = self.session.read(cx);
                let state = session.state();
                let task = self.task_id().and_then(|id| state.tasks.get(id));
                el.when_some(task, |el, task| {
                    el.child(
                        div()
                            .pt(px(8.))
                            .type_label()
                            .text_color(color::MUTED)
                            .child(format!(
                                "Created {} by {}",
                                time::short(task.created_at),
                                within(session.who(&state, &task.creator))
                            )),
                    )
                })
            })
    }

    fn submission(
        &mut self,
        submission: &Submission,
        state: &State,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = submission.id.clone();
        let latest = self.latest(state).as_ref() == Some(&id);
        let phrase = format!("submitted revision {}", submission.version);
        let head = self.line(color::MUTED, &submission.author, &phrase, state, cx);
        let head = head.child(self.link_time(time::clock(submission.created_at), &id, state, cx));
        let text = match self.bodies.get(&id) {
            Some(Body::Ready(reader)) if latest => {
                let reader = reader.clone();
                self.preview(reader, id, INDENT, cx)
            }
            Some(Body::Failed(why)) if latest => div()
                .pl(px(INDENT))
                .flex()
                .items_center()
                .gap(px(8.))
                .text_color(color::ACTION)
                .child(why.clone())
                .child(Button::new("fetch", "Try again").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.bodies.remove(&id);
                        this.fetch(id.clone(), cx);
                        cx.notify();
                    },
                ))),
            _ if latest => div()
                .pl(px(INDENT))
                .text_color(color::FAINT)
                .child("Loading"),
            // Earlier revisions are history. One line each is enough.
            _ => div().pl(px(INDENT)).flex().child(
                Button::new(
                    SharedString::from(format!("read-{id}")),
                    format!("Read revision {}", submission.version),
                )
                .quiet()
                .on_click(cx.listener(move |this, _, _, cx| this.read(id.clone(), cx))),
            ),
        };
        record()
            .child(head)
            .child(text)
            .when_some(state.intel.briefing(&submission.id), |el, b| {
                el.child(intelligence::links(b, state).pl(px(INDENT)))
            })
    }

    fn review(
        &mut self,
        review: &Review,
        state: &State,
        now: Millis,
        cx: &mut Context<Self>,
    ) -> Div {
        let revision = review.submission_version;
        if let Some(outcome) = &review.outcome {
            let phrase = format!("{} revision {revision}", verdict_phrase(review));
            let head = self.line(verdict_tint(review), &outcome.reviewer, &phrase, state, cx);
            let head = head.child(self.link_time(time::clock(outcome.at), &review.id, state, cx));
            let reader = self.reader(&review.id, &outcome.body);
            let text =
                (!reader.is_empty()).then(|| self.preview(reader, review.id.clone(), INDENT, cx));
            return record().child(head).children(text);
        }
        let session = self.session.read(cx);
        let claim = review.active_claim(now);
        let face = claim.map_or_else(
            || Face::target(state, review.reviewer.as_ref()),
            |c| Face::actor(&c.holder),
        );
        let words = match (claim, &review.reviewer) {
            (Some(claim), _) => {
                let who = session.who(state, &claim.holder);
                format!(
                    "{who} {} reviewing revision {revision}",
                    if who == "You" { "are" } else { "is" }
                )
            }
            (None, Some(target)) => format!(
                "Waiting for a review of revision {revision} by {}",
                within(session.whom(state, target))
            ),
            (None, None) => format!("Waiting for a review of revision {revision} by anyone"),
        };
        let text = (!review.instructions.trim().is_empty()).then(|| {
            div()
                .pl(px(INDENT))
                .text_color(color::MUTED)
                .child(Reader::parse(&review.instructions).render())
        });
        record()
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(28.))
                    .gap(px(10.))
                    .child(face.draw(session, SMALL))
                    .child(one_line("words", words).flex_1().text_color(color::MUTED))
                    .child(self.link_time(time::clock(review.created_at), &review.id, state, cx)),
            )
            .children(text)
    }

    fn question(&mut self, id: &str, state: &State, cx: &mut Context<Self>) -> Div {
        let question = &state.questions[id];
        let session = self.session.read(cx);
        let open = question.status == QuestionStatus::Open;
        let whom = match &question.target {
            Some(target) => within(session.whom(state, target)),
            None => "anyone".into(),
        };
        let own = session.me().principal_id() == question.asker.principal_id();
        let phrase = match question.status {
            QuestionStatus::Withdrawn => "withdrew a question".to_owned(),
            _ if own => format!("asked {whom}"),
            _ => format!("asks {whom}"),
        };
        let head = self
            .line(color::MUTED, &question.asker, &phrase, state, cx)
            .child(self.link_time(time::clock(question.created_at), id, state, cx));
        let reader = self.reader(id, &question.body);
        let body = self.preview(reader, id.to_owned(), INDENT, cx);
        let answer = question.answer.as_ref().map(|answer| {
            let reader = self.reader(&format!("answer-{id}"), &answer.body);
            // The answer stands below the date of its question.
            let at = match time::same_day(question.created_at, answer.at) {
                true => time::clock(answer.at),
                false => format!("{} {}", time::day(answer.at), time::clock(answer.at)),
            };
            div()
                .id("answer")
                .pl(px(INDENT))
                .pt(px(12.))
                .child(
                    self.line(color::MUTED, &answer.by, "answered", state, cx)
                        .child(self.link_time(at, id, state, cx)),
                )
                .child(div().pl(px(INDENT)).type_prose().child(reader.render()))
        });
        // Closing a task leaves its questions open, but nothing waits for them any more.
        let task = state.tasks.get(&question.task_id);
        let blocks = open && question.blocking && task.is_some_and(|t| !t.status.is_closed());
        let whole = div()
            .id("question")
            .child(head)
            .child(body)
            .children(answer)
            .when(blocks, |el| {
                // The stroke stands outside of the column, so the text stays in line with the other entries.
                el.role(Role::Group)
                    .aria_label("Blocking question: work waits for the answer")
                    .relative()
                    .mx(px(-12.))
                    .px(px(12.))
                    .py(px(8.))
                    .child(blocking_outline())
                    .layout_probe("blocking-question")
            });
        record().child(whole)
    }

    fn closing(&mut self, task: &Work, state: &State, cx: &mut Context<Self>) -> Div {
        let (tint, phrase) = match task.status {
            TaskStatus::Done => (color::SUCCESS, "completed the task"),
            _ => (color::MUTED, "cancelled the task"),
        };
        let by = task.closed_by.as_ref().unwrap_or(&task.creator);
        let head = self.line(tint, by, phrase, state, cx);
        let head = head.child(stamp(time::clock(
            task.closed_at.unwrap_or(task.updated_at),
        )));
        let note = task
            .resolution
            .as_ref()
            .filter(|note| !note.trim().is_empty())
            .map(|note| {
                let reader = self.reader("closing", note);
                div().pl(px(INDENT)).type_prose().child(reader.render())
            });
        record().child(head).children(note)
    }

    /// A timestamp doubles as the permalink for this part of the conversation.
    fn link_time(&self, time: String, id: &str, state: &State, cx: &App) -> AnyElement {
        use war_client::Destination;
        let Some(task) = self.task_id().and_then(|t| state.tasks.get(t)) else {
            return stamp(time).into_any_element();
        };
        let (destination, action) = if let Some(revision) = state.submissions.get(id) {
            (
                Destination::Revision(task.number, revision.version),
                "Copy revision link",
            )
        } else {
            (
                Destination::Entry(task.number, id.into()),
                "Copy entry link",
            )
        };
        let Some(link) = self.session.read(cx).location(destination) else {
            return stamp(time).into_any_element();
        };
        stamp(time.clone())
            .id("copy-time")
            .role(Role::Button)
            .aria_label(format!("{action} · {time}"))
            .tab_index(0)
            .cursor_pointer()
            .hover(|s| s.text_color(color::LINK).underline())
            .focus_visible(|s| s.text_color(color::LINK).underline())
            .tooltip(war_ui::tooltip(action))
            .on_click(move |_, _, cx| copy_link(&link, cx))
            .into_any_element()
    }

    /// The first line of an entry: who did what, in `tint`. A `stamp` goes at its end.
    fn line(&self, tint: Rgba, actor: &Actor, phrase: &str, state: &State, cx: &App) -> Div {
        let session = self.session.read(cx);
        div()
            .flex()
            .items_center()
            .min_h(px(28.))
            .gap(px(5.))
            .child(Face::actor(actor).draw(session, SMALL).mr(px(5.)))
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.5))
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(session.who(state, actor)),
            )
            .when(!phrase.is_empty(), |el| {
                el.child(one_line("phrase", phrase.to_owned()).text_color(tint))
            })
            .child(div().flex_1())
    }

    /// The start of a text, and a way to the rest of it.
    fn preview(&self, reader: Reader, id: Id, indent: f32, cx: &Context<Self>) -> Div {
        let (shown, total) = (reader.len().min(PREVIEW_BLOCKS), reader.len());
        div()
            .pl(px(indent))
            .type_prose()
            .children((0..shown).map(|ix| reader.block(ix)))
            .when(total > shown, |el| {
                el.child(
                    div().type_body().pt(px(8.)).flex().child(
                        Button::new(SharedString::from(format!("all-{id}")), "Read all")
                            .quiet()
                            .on_click(cx.listener(move |this, _, _, cx| this.read(id.clone(), cx))),
                    ),
                )
            })
    }

    /// The quiet line above the document: what it is, who else is on it, and how to read or copy it.
    fn bar(&self, margin: Pixels, window: &Window, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let state = session.state();
        let quiet = |text: String| {
            div()
                .truncate()
                .type_label()
                .text_color(color::FAINT)
                .child(text)
        };
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .h(BAR)
            .pl(margin)
            // Ends below the last button of the top line.
            .pr(px(12.))
            .gap(px(6.));
        let face = |actor: &Actor| Face::actor(actor).draw(session, SMALL);
        let Some(task) = self.task_id().and_then(|id| state.tasks.get(id)) else {
            return bar;
        };

        if let Some(reading) = &self.reading {
            let revision = state.submissions.get(&reading.id);
            let title = match revision {
                Some(s) => format!(
                    "Revision {} of {} by {}",
                    s.version,
                    task.latest_version,
                    within(session.who(&state, &s.author))
                ),
                None => "Brief".into(),
            };
            let back = Button::new("back", "Back")
                .key("esc")
                .on_click(dispatch(Read));
            // The reading view has the whole window, so its way back stands below the first tab.
            return bar
                .pl(leading(window))
                .child(
                    hint("Back to the task  esc", back)
                        .mr(px(8.))
                        .layout_probe("detail-back"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(task.title.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .max_w(gpui::relative(0.5))
                                .items_center()
                                .gap(px(6.))
                                .children(revision.map(|s| face(&s.author)))
                                .child(quiet(title).min_w_0()),
                        ),
                )
                .when_some(
                    revision.filter(|_| task.latest_version > 1),
                    |el, revision| {
                        let older = Button::new("previous", "Older")
                            .quiet()
                            .disabled(revision.version == 1);
                        let newer = Button::new("next", "Newer")
                            .quiet()
                            .disabled(revision.version == task.latest_version);
                        el.child(hint(
                            "Previous revision  [",
                            older.on_click(dispatch(PreviousRevision)),
                        ))
                        .child(hint(
                            "Next revision  ]",
                            newer.on_click(dispatch(NextRevision)),
                        ))
                    },
                )
                .child(copy_button())
                .child(more_button("Task details and actions"));
        }

        let readable = task.latest_version > 0 || !task.body.trim().is_empty();
        let mark = crate::lists::task_status(task, session.now());
        let status = if mark == war_ui::Status::Blocked {
            "Blocked"
        } else {
            status_word(task.status_at(session.now()))
        };
        let objective = state
            .strategy
            .plans
            .get(&task.id)
            .and_then(|p| p.objective_id.as_ref())
            .and_then(|key| state.strategy.objectives.get(key));
        bar.child(
            quiet(format!("#{}", task.number))
                .flex_none()
                .mr(px(5.))
                .layout_probe("task-number"),
        )
        .child(crate::lists::task_mark(mark))
        .child(
            div()
                .flex_none()
                .type_label()
                .text_color(color::MUTED)
                .child(status),
        )
        .when_some(objective, |el, goal| {
            el.child(quiet("·".to_owned()).flex_none()).child(
                one_line("task-objective", goal.title.clone())
                    .role(Role::Link)
                    .aria_label(format!("Open objective {}", goal.title))
                    .tab_index(0)
                    .cursor_pointer()
                    .text_color(color::MUTED)
                    .type_label()
                    .hover(|s| s.text_color(color::TEXT).underline())
                    .focus_visible(|s| s.text_color(color::TEXT).underline())
                    .on_click(dispatch(crate::keys::InspectRecord(goal.id.clone()))),
            )
        })
        .child(div().flex_1())
        .when(readable, |el| {
            let read = Button::new("read", "Read").on_click(dispatch(Read));
            el.child(read).child(copy_button())
        })
        .child(more_button("Task details and actions"))
    }
}

/// A name in the middle of a sentence. `You` is not one.
fn within(name: SharedString) -> SharedString {
    if name == "You" { "you".into() } else { name }
}

/// Fit whole dashes around the perimeter. GPUI's built-in dashed border uses
/// a very tight 2:1 pattern at this line weight.
fn blocking_outline() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, _, window, _| {
            let rect = bounds.inset(px(0.5));
            let r = (RADIUS * 2.)
                .min(rect.size.width / 2.)
                .min(rect.size.height / 2.);
            if r <= px(0.) {
                return;
            }
            let perimeter =
                (rect.size.width + rect.size.height - r * 4.) * 2. + r * std::f32::consts::TAU;
            let step = perimeter / (perimeter / px(17.)).round().max(1.);
            let mut path = PathBuilder::stroke(px(1.)).dash_array(&[step * 0.6, step * 0.4]);
            let (x, y, right, bottom) = (rect.left(), rect.top(), rect.right(), rect.bottom());
            let radius = point(r, r);
            path.move_to(point(x + r, y));
            for (end, corner) in [
                (point(right - r, y), point(right, y + r)),
                (point(right, bottom - r), point(right - r, bottom)),
                (point(x + r, bottom), point(x, bottom - r)),
                (point(x, y + r), point(x + r, y)),
            ] {
                path.line_to(end);
                path.arc_to(radius, px(0.), false, true, corner);
            }
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, color::ACTION);
            }
        },
    )
    .absolute()
    .left_0()
    .top_0()
    .size_full()
}

fn copy_button() -> impl IntoElement {
    hint(
        "Copy as Markdown  ⇧⌘C",
        Button::new("copy", "Copy")
            .quiet()
            .on_click(dispatch(CopyMarkdown)),
    )
    .layout_probe("detail-copy")
}

fn more_button(label: &'static str) -> impl IntoElement {
    let more = IconButton::new("more", Icon::MoreHorizontal, label);
    div()
        .flex_none()
        .layout_probe("detail-more")
        .child(more.on_click(dispatch(DocumentActions)))
}

/// Sorts a history, oldest first, and puts a date above the first entry of each day. The rank settles ties.
fn dated(mut history: Vec<(Millis, u8, Entry)>) -> Vec<Entry> {
    history.sort_by_key(|(at, rank, _)| (*at, *rank));
    let mut entries = Vec::with_capacity(history.len() + 1);
    let mut last = None;
    for (at, _, entry) in history {
        if last
            .replace(at)
            .is_none_or(|last| !time::same_day(last, at))
        {
            entries.push(Entry::Date(at));
        }
        entries.push(entry);
    }
    entries
}

pub(crate) fn copy_link(link: &war_client::Location, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(link.to_string()));
    Session::global(cx).update(cx, |s, cx| {
        s.set_notice(Some(Notice::info("Link copied.")), cx)
    });
}

/// The time at the end of a line.
fn stamp(time: String) -> Div {
    div()
        .flex_none()
        .ml(px(5.))
        .type_label()
        .text_color(color::FAINT)
        .child(time)
}

/// One entry of the history. Space sets it apart from the next.
fn record() -> Div {
    div().pt(px(12.)).pb(px(12.))
}

impl Render for Detail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let margin = margin(self.session.read(cx), window);
        let content = if let Some(reading) = &self.reading {
            let (id, state) = (reading.id.clone(), self.session.read(cx).state());
            let blocks = reading.list.clone();
            let briefing = state.intel.briefing(&id).cloned();
            match self.text(&id, &state) {
                Some(reader) => list(blocks, move |ix, _, _| {
                    let last = ix + 1 == reader.len();
                    let block = column(margin).type_prose().child(reader.block(ix));
                    // A list lays out each item alone, so only something inside of it can be centered.
                    let item = div().w_full().child(block).when(last, |el| {
                        el.when_some(briefing.as_ref(), |el, b| {
                            el.child(column(margin).child(intelligence::links(b, &state)))
                        })
                    });
                    item.when(ix == 0, |el| el.pt(px(24.)))
                        .when(last, |el| el.pb(px(96.)))
                        .into_any_element()
                })
                .size_full()
                .into_any_element(),
                None => column(margin)
                    .pt(px(24.))
                    .text_color(color::FAINT)
                    .child("Loading")
                    .into_any_element(),
            }
        } else {
            let entries = cx.processor(move |this: &mut Self, index: usize, _, cx| {
                this.render_entry(index, margin, cx)
            });
            list(self.list.clone(), entries)
                .size_full()
                .into_any_element()
        };
        div()
            .id("file-target")
            .size_full()
            .flex()
            .flex_col()
            .when_some(self.task_id().map(str::to_owned), |el, task| {
                el.drag_over::<gpui::ExternalPaths>(|s, _, _, _| s.bg(color::FRAME))
                    .on_drop(
                        cx.listener(move |this, paths: &gpui::ExternalPaths, window, cx| {
                            this.session.update(cx, |session, cx| {
                                session.dropped_files(task.clone(), paths, window, cx)
                            });
                        }),
                    )
            })
            .child(self.bar(margin, window, cx))
            .child({
                use war_motion::AnimationExt;
                let key =
                    SharedString::from(format!("page-{}", self.task_id().unwrap_or_default()));
                div().flex_1().min_h_0().child(content).with_spring(
                    key,
                    war_motion::snap(true).from(false),
                    |page, phase| {
                        let shown = phase.0.clamp(0., 1.);
                        page.opacity(0.72 + 0.28 * shown).top(px(4. * (1. - shown)))
                    },
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_changes_no_name() {
        assert_eq!(within("You".into()), "you");
        assert_eq!(within("Youssef".into()), "Youssef");
    }

    #[test]
    fn a_history_has_one_date_above_each_day() {
        assert_eq!(dated(vec![]), []);

        // Whole days apart, so the time zone does not matter.
        let day = |n: i64| 1_796_000_000_000 + n * 3 * 86_400_000;
        let comment = |id: &str| Entry::Comment(id.into());
        // The task was closed before the last comment.
        let history = vec![
            (day(2), 3, comment("late")),
            (day(0), 3, comment("reply")),
            (day(1), 4, Entry::Closing),
            (day(0), 0, Entry::Submission("first".into())),
        ];
        let expected = [
            Entry::Date(day(0)),
            Entry::Submission("first".into()),
            comment("reply"),
            Entry::Date(day(1)),
            Entry::Closing,
            Entry::Date(day(2)),
            comment("late"),
        ];
        assert_eq!(dated(history), expected);
    }
}
