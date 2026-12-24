//! One task or project in full, and the reading view for its texts.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, FontWeight, ListAlignment, ListOffset, ListState, Pixels,
    Rgba, SharedString, Task, Window, div, list, prelude::*, px,
};
use war_core::{
    Actor, Command, Id, Millis, Project, QuestionStatus, Review, ReviewStatus, State, Submission, Task as Work,
    TaskStatus,
};
use war_motion::sweep;
use war_protocol::{Query, QueryResult};
use war_ui::{Button, Icon, IconButton, Presence, Status, Type, color, icon, presence, separator, status, tag, tooltip};

use crate::{
    keys::{CopyMarkdown, NextRevision, PreviousRevision, Read},
    lists::{Scene, group, priority_word, task_status, verdict_mark, verdict_phrase},
    look::{self, GLYPH, QUIET_INSET, change, column, margin, properties, property},
    reader::Reader,
    room::{BAR, dispatch},
    session::{Notice, Session, SessionEvent, status_word},
    time,
    verbs::{Do, Verb},
};

/// Texts start below the name of their author, not below the icon.
const INDENT: f32 = 26.;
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
    Project(Id),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Head,
    Brief,
    /// The server has older entries than the state.
    Earlier,
    Submission(Id),
    Review(Id),
    Question(Id),
    Comment(Id),
    Closing,
    /// Between what the task is and what happened to it.
    Line,
    Heading(SharedString),
    /// A task of the project.
    Work(Id),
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
    readers: HashMap<Id, Reader>,
    bodies: HashMap<Id, Body>,
    older: Option<String>,
    loading: Option<Task<()>>,
    shown_at: Option<Instant>,
    reading: Option<Reading>,
    live: HashSet<Id>,
}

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
        Self {
            session,
            subject: Subject::Nothing,
            about: None,
            entries: vec![],
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            readers: HashMap::new(),
            bodies: HashMap::new(),
            older: None,
            loading: None,
            shown_at: None,
            reading: None,
            live: HashSet::new(),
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

    pub fn show(&mut self, subject: Subject, about: Option<Id>, cx: &mut Context<Self>) {
        if self.subject == subject {
            if self.about != about {
                self.about = about;
                self.reveal(cx);
                cx.notify();
            }
            return;
        }
        (self.subject, self.about) = (subject, about);
        (self.reading, self.older) = (None, None);
        self.entries.clear();
        self.readers.clear();
        self.live.clear();
        self.list.reset(0);
        self.sync(cx);
        self.reveal(cx);
        self.load(cx);
    }

    /// Shows the question or revision that a text is about to answer.
    pub fn turn_to(&mut self, about: Id, cx: &mut Context<Self>) {
        self.about = Some(about);
        self.reveal(cx);
        cx.notify();
    }

    /// Scrolls to what the user came for. For a review that is still to be written, that is the revision.
    fn reveal(&self, cx: &App) {
        let state = self.session.read(cx).state();
        let asked = self.about.as_ref().and_then(|id| state.reviews.get(id)).filter(|r| r.outcome.is_none());
        let about = asked.map(|review| &review.submission_id).or(self.about.as_ref());
        let index = self.entries.iter().position(|entry| match entry {
            Entry::Submission(id) | Entry::Review(id) | Entry::Question(id) => Some(id) == about,
            _ => false,
        });
        if let Some(item_ix) = index {
            self.list.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
        }
    }

    // ------------------------------------------------------------ data

    fn sync(&mut self, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let entries = self.build(&state, self.session.read(cx).now());
        let (old, new) = (self.entries.len(), entries.len());
        let same = self.entries.iter().zip(&entries).take_while(|(a, b)| a == b).count();
        let tail = self.entries[same..].iter().rev().zip(entries[same..].iter().rev()).take_while(|(a, b)| a == b).count();
        self.list.splice(same..old - tail, new - same - tail);
        self.entries = entries;
        // The same record can have a new text.
        self.list.remeasure_items(0..new);
        if let Some(latest) = self.latest(&state) {
            self.fetch(latest, cx);
        }
        cx.notify();
    }

    fn build(&self, state: &State, now: Millis) -> Vec<Entry> {
        match &self.subject {
            Subject::Nothing => vec![],
            Subject::Task(id) => match state.tasks.get(id) {
                Some(task) => self.timeline(state, task),
                None => vec![],
            },
            Subject::Project(id) => {
                if !state.projects.contains_key(id) {
                    return vec![];
                }
                let mut tasks: Vec<_> = state.tasks.values().filter(|t| t.project_id.as_ref() == Some(id)).collect();
                tasks.sort_by_key(|t| (group(t.status_at(now)), Reverse(t.priority), Reverse(t.updated_at)));
                let mut entries = vec![Entry::Head];
                let mut last = None;
                for task in tasks {
                    let status = task.status_at(now);
                    if last.replace(status) != Some(status) {
                        entries.push(Entry::Heading(status_word(status).into()));
                    }
                    entries.push(Entry::Work(task.id.clone()));
                }
                entries
            }
        }
    }

    /// Everything that happened to a task, oldest first.
    fn timeline(&self, state: &State, task: &Work) -> Vec<Entry> {
        let submissions = state.submissions.values().filter(|s| s.task_id == task.id);
        let submissions = submissions.map(|s| (s.created_at, 0, Entry::Submission(s.id.clone())));
        let current = |r: &&Review| match r.status {
            ReviewStatus::Completed => true,
            ReviewStatus::Pending => r.submission_version == task.latest_version && !task.status.is_closed(),
            ReviewStatus::Withdrawn => false,
        };
        let reviews = state.reviews.values().filter(|r| r.task_id == task.id).filter(current);
        let reviews = reviews.map(|r| {
            (r.outcome.as_ref().map_or(r.created_at, |o| o.at), 1, Entry::Review(r.id.clone()))
        });
        let questions = state.questions.values().filter(|q| q.task_id == task.id);
        let questions = questions.map(|q| (q.created_at, 2, Entry::Question(q.id.clone())));
        let comments = state.comments.values().filter(|c| c.task_id == task.id);
        let comments = comments.map(|c| (c.created_at, 3, Entry::Comment(c.id.clone())));
        let mut history: Vec<_> = submissions.chain(reviews).chain(questions).chain(comments).collect();
        history.sort_by_key(|(at, rank, _)| (*at, *rank));

        let mut entries = vec![Entry::Head];
        if !task.body.trim().is_empty() {
            entries.push(Entry::Brief);
        }
        if self.older.is_some() {
            entries.push(Entry::Earlier);
        }
        let start = entries.len();
        entries.extend(history.into_iter().map(|(_, _, entry)| entry));
        if task.status.is_closed() {
            entries.push(Entry::Closing);
        }
        if entries.len() > start {
            entries.insert(start, Entry::Line);
        }
        entries
    }

    fn latest(&self, state: &State) -> Option<Id> {
        let mine = state.submissions.values().filter(|s| Some(s.task_id.as_str()) == self.task_id());
        mine.max_by_key(|s| s.version).map(|s| s.id.clone())
    }

    /// Asks for what the state does not hold: comments, and the text of the latest revision.
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.task_id().map(str::to_owned) else {
            self.loading = None;
            return;
        };
        let passing = self.shown_at.replace(Instant::now()).is_some_and(|at| at.elapsed() < SETTLE);
        self.loading = Some(cx.spawn(async move |this, cx| {
            if passing {
                cx.background_executor().timer(SETTLE).await;
            }
            let Ok(answer) = this.update(cx, |this, cx| this.session.read(cx).query(Query::Task { task }, cx)) else {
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
        let (Some(task_id), Some(before)) = (self.task_id().map(str::to_owned), self.older.clone()) else { return };
        let answer = self.session.read(cx).query(Query::TaskHistory { task_id, before }, cx);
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
        let answer = self.session.read(cx).query(Query::Submission { submission_id: submission_id.clone() }, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                let body = match answer {
                    Ok(QueryResult::Submission { markdown, .. }) => Body::Ready(Reader::parse(&markdown)),
                    Ok(_) => Body::Failed("The server sent something else.".into()),
                    Err(error) => Body::Failed(this.session.read(cx).explain(&error)),
                };
                this.bodies.insert(submission_id.clone(), body);
                let entry = Entry::Submission(submission_id.clone());
                if let Some(index) = this.entries.iter().position(|e| *e == entry) {
                    this.list.remeasure_items(index..index + 1);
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

    fn read(&mut self, id: Id, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        if state.submissions.contains_key(&id) {
            self.fetch(id.clone(), cx);
        }
        let blocks = self.text(&id, &state).map_or(0, |reader| reader.len());
        self.reading = Some(Reading { id, list: ListState::new(blocks, ListAlignment::Top, px(600.)) });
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
        let review = || state.reviews.get(id).and_then(|r| r.outcome.as_ref()).map(|o| &o.body);
        let question = || state.questions.get(id).map(|q| &q.body);
        let comment = || state.comments.get(id).map(|c| &c.body);
        let text = task.or_else(review).or_else(question).or_else(comment)?.clone();
        Some(self.reader(id, &text))
    }

    /// Reads the revision before or after the one on screen.
    pub fn turn(&mut self, by: i64, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let Some(id) = self.reading.as_ref().map(|r| r.id.clone()).or_else(|| self.latest(&state)) else { return };
        let Some(current) = state.submissions.get(&id) else { return };
        let wanted = i64::from(current.version) + by;
        let next = state.submissions.values().find(|s| s.task_id == current.task_id && i64::from(s.version) == wanted);
        if let Some(next) = next {
            self.read(next.id.clone(), cx);
        }
    }

    pub fn copy_markdown(&mut self, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let shown = self.reading.as_ref().map(|r| r.id.clone());
        let id = shown.or_else(|| self.latest(&state)).or_else(|| self.task_id().map(str::to_owned));
        let Some(reader) = id.and_then(|id| self.text(&id, &state)) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(reader.source().to_string()));
        self.session.update(cx, |session, cx| session.set_notice(Some(Notice::info("Copied as Markdown.")), cx));
    }

    pub fn scroll(&mut self, by: Pixels, cx: &mut Context<Self>) {
        self.scrolled_list().scroll_by(by);
        cx.notify();
    }

    pub fn scroll_page(&mut self, pages: f32, cx: &mut Context<Self>) {
        let height = self.scrolled_list().viewport_bounds().size.height;
        self.scroll(height * 0.9 * pages, cx);
    }

    pub fn scroll_to_end(&mut self, end: bool, cx: &mut Context<Self>) {
        let list = self.scrolled_list();
        if end { list.scroll_to_end() } else { list.scroll_to(ListOffset::default()) }
        cx.notify();
    }

    fn scrolled_list(&self) -> &ListState {
        self.reading.as_ref().map_or(&self.list, |reading| &reading.list)
    }

    // ------------------------------------------------------------ drawing

    fn render_entry(&mut self, index: usize, margin: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.clone();
        let session = session.read(cx);
        let (state, now) = (session.state(), session.now());
        let Some(entry) = self.entries.get(index).cloned() else { return div().into_any_element() };
        let last = index + 1 == self.entries.len();
        let content = match &entry {
            Entry::Head => match &self.subject {
                Subject::Project(id) => state.projects.get(id).map(|p| self.project_head(p)),
                _ => self.task_id().and_then(|id| state.tasks.get(id)).map(|t| self.task_head(t, &state, now, cx)),
            },
            Entry::Brief => self
                .task_id()
                .map(str::to_owned)
                .and_then(|id| Some((self.text(&id, &state)?, id)))
                .map(|(reader, id)| div().pb(px(24.)).child(self.preview(reader, id, 0., cx))),
            Entry::Line => Some(div().pb(px(12.)).child(separator())),
            Entry::Earlier => Some(
                div().pb(px(12.)).flex().ml(QUIET_INSET).child(
                    Button::new("earlier", "Show earlier entries")
                        .quiet()
                        .on_click(cx.listener(|this, _, _, cx| this.load_earlier(cx))),
                ),
            ),
            Entry::Submission(id) => state.submissions.get(id).map(|s| self.submission(s, &state, cx)),
            Entry::Review(id) => state.reviews.get(id).map(|r| self.review(r, &state, now, cx)),
            Entry::Question(id) => state.questions.contains_key(id).then(|| self.question(id, &state, cx)),
            Entry::Comment(id) => state.comments.get(id).map(|comment| {
                let reader = self.reader(id, &comment.body);
                record()
                    .child(self.line(Icon::Chat, color::FAINT, &comment.author, "", comment.created_at, &state, cx))
                    .child(self.preview(reader, id.clone(), INDENT, cx))
            }),
            Entry::Closing => self.task_id().and_then(|id| state.tasks.get(id)).map(|t| self.closing(t, &state, cx)),
            Entry::Heading(title) => Some(
                div()
                    .pt(px(20.))
                    .pb(px(6.))
                    .type_label()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color::FAINT)
                    .child(title.clone()),
            ),
            Entry::Work(id) => state.tasks.get(id).map(|task| {
                let id = id.clone();
                let scene = Scene { session: self.session.read(cx), state: &state, now, live: &self.live };
                let base = war_ui::row(("work", index), false).h(px(38.)).px(px(10.)).gap(px(10.)).mx(px(-10.)).w_auto();
                div().child(scene.task(base, task).on_click(cx.listener(move |this, _, _, cx| {
                    let id = id.clone();
                    this.session.update(cx, |_, cx| cx.emit(SessionEvent::Show(id)));
                })))
            }),
        };
        let subject = match &entry {
            Entry::Submission(id) | Entry::Review(id) | Entry::Question(id) | Entry::Comment(id) => Some(id),
            _ => None,
        };
        let fresh = subject.filter(|id| self.live.contains(*id));
        // Each Markdown document restarts its block indices at zero. Scope the GPUI
        // accessibility and focus IDs to this record even as entries are inserted.
        let key = match &entry {
            Entry::Submission(id) => format!("revision-{id}"),
            Entry::Review(id) => format!("review-{id}"),
            Entry::Question(id) => format!("question-{id}"),
            Entry::Comment(id) => format!("comment-{id}"),
            Entry::Work(id) => format!("work-{id}"),
            _ => format!("section-{index}"),
        };
        div()
            .id(SharedString::from(key))
            .relative()
            .w_full()
            .when(last, |el| el.pb(px(64.)))
            .children(fresh.map(|id| sweep(SharedString::from(format!("live-{id}")), color::WORKING)))
            .children(content.map(|el| column(margin).child(el)))
            .into_any_element()
    }

    /// The title, and below it everything about the task that has a name.
    fn task_head(&self, task: &Work, state: &State, now: Millis, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let mark = task_status(task, now);
        let more = match (task.status_at(now), task.active_claim(now)) {
            (TaskStatus::InProgress, Some(claim)) => {
                let (who, until) = (session.who(state, &claim.holder).replace("You", "you"), time::short(claim.expires_at));
                // A question holds the work up longer than a claim lasts.
                Some(if task.is_blocked() { format!("claimed by {who}") } else { format!("by {who} until {until}") })
            }
            (TaskStatus::InReview, _) => Some(format!("revision {}", task.latest_version)),
            (TaskStatus::Done | TaskStatus::Cancelled, _) => task.closed_at.map(time::short),
            _ => None,
        };
        let word = if mark == Status::Blocked { "Blocked" } else { status_word(task.status_at(now)) };
        let standing = div().flex().min_w_0().gap(px(6.)).child(div().flex_none().child(word)).children(
            more.map(|more| div().min_w_0().truncate().text_color(color::MUTED).child(more)),
        );
        let project = task.project_id.as_ref().and_then(|id| state.projects.get(id)).map(|p| p.name.clone().into());
        let assignee = task.assignee.as_ref().map(|target| session.whom(state, target));
        let priority = Some(priority_word(task.priority).into());
        let property = |glyph, name, left, verb: Verb, value, none| {
            let value = change(("property", verb as usize), name, value, none);
            let value = value.tooltip(tooltip(verb.hint())).on_click(dispatch(Do(verb)));
            property(icon(glyph, color::FAINT).size(GLYPH), name, left, value)
        };
        div()
            .pt(px(16.))
            .pb(px(24.))
            .child(div().type_display().child(task.title.clone()))
            .child(
                properties()
                    .mt(px(14.))
                    .child(look::property(status(("status", task.number as u64), mark), "Status", true, standing))
                    .child(property(Icon::User, "Assignee", false, Verb::Assign, assignee, "Nobody"))
                    .child(property(Icon::Folder, "Project", true, Verb::Move, project, "None"))
                    .child(property(Icon::ArrowUp, "Priority", false, Verb::Prioritize, priority, "")),
            )
    }

    fn project_head(&mut self, project: &Project) -> Div {
        let reader = self.reader(&project.id, &project.description);
        div()
            .pt(px(16.))
            .pb(px(8.))
            .child(div().type_display().child(project.name.clone()))
            .when(!reader.is_empty(), |el| el.child(div().mt(px(12.)).type_prose().child(reader.render())))
    }

    fn submission(&mut self, submission: &Submission, state: &State, cx: &mut Context<Self>) -> Div {
        let id = submission.id.clone();
        let latest = self.latest(state).as_ref() == Some(&id);
        let phrase = format!("submitted revision {}", submission.version);
        let at = submission.created_at;
        let head = self.line(Icon::FileText, color::TEXT, &submission.author, &phrase, at, state, cx);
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
                .child(Button::new("fetch", "Try again").on_click(cx.listener(move |this, _, _, cx| {
                    this.bodies.remove(&id);
                    this.fetch(id.clone(), cx);
                    cx.notify();
                }))),
            _ if latest => div().pl(px(INDENT)).text_color(color::FAINT).child("Loading"),
            // Earlier revisions are history. One line each is enough.
            _ => div().pl(px(INDENT)).flex().ml(QUIET_INSET).child(
                Button::new(SharedString::from(format!("read-{id}")), format!("Read revision {}", submission.version))
                    .quiet()
                    .on_click(cx.listener(move |this, _, _, cx| this.read(id.clone(), cx))),
            ),
        };
        record().child(head).child(text)
    }

    fn review(&mut self, review: &Review, state: &State, now: Millis, cx: &mut Context<Self>) -> Div {
        let revision = review.submission_version;
        if let Some(outcome) = &review.outcome {
            let (glyph, tint) = verdict_mark(review);
            let phrase = format!("{} revision {revision}", verdict_phrase(review));
            let head = self.line(glyph, tint, &outcome.reviewer, &phrase, outcome.at, state, cx);
            let reader = self.reader(&review.id, &outcome.body);
            let text = (!reader.is_empty()).then(|| self.preview(reader, review.id.clone(), INDENT, cx));
            return record().child(head).children(text);
        }
        let session = self.session.read(cx);
        let words = match (review.active_claim(now), &review.reviewer) {
            (Some(claim), _) => {
                let who = session.who(state, &claim.holder);
                format!("{who} {} reviewing revision {revision}", if who == "You" { "are" } else { "is" })
            }
            (None, Some(target)) => format!("Waiting for a review of revision {revision} by {}", session.whom(state, target)),
            (None, None) => format!("Waiting for a review of revision {revision} by anyone"),
        };
        let withdraw = Command::WithdrawReview { review_id: review.id.clone() };
        let text = (!review.instructions.trim().is_empty()).then(|| {
            div().pl(px(INDENT)).text_color(color::MUTED).child(review.instructions.clone())
        });
        let own = session.me().principal_id() == review.requested_by.principal_id();
        record()
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(28.))
                    .gap(px(10.))
                    .child(icon(Icon::Eye, color::REVIEW).size(GLYPH))
                    .child(div().flex_1().text_color(color::MUTED).child(words))
                    .children(self.withdraw(&review.id, own, withdraw, state, cx)),
            )
            .children(text)
    }

    fn question(&mut self, id: &str, state: &State, cx: &mut Context<Self>) -> Div {
        let question = &state.questions[id];
        let session = self.session.read(cx);
        let open = question.status == QuestionStatus::Open;
        let whom = match &question.target {
            Some(target) => session.whom(state, target).replace("You", "you"),
            None => "anyone".into(),
        };
        let own = session.me().principal_id() == question.asker.principal_id();
        let phrase = match question.status {
            QuestionStatus::Withdrawn => "withdrew a question".to_owned(),
            _ if own => format!("asked {whom}"),
            _ => format!("asks {whom}"),
        };
        let tint = if open && question.blocking { color::ACTION } else { color::MUTED };
        let withdraw = Command::WithdrawQuestion { question_id: id.to_owned() };
        let head = self
            .line(Icon::HelpCircle, tint, &question.asker, &phrase, question.created_at, state, cx)
            .when(open && question.blocking, |el| el.child(tag("blocks the work", color::ACTION)))
            .children(self.withdraw(id, own && open, withdraw, state, cx));
        let reader = self.reader(id, &question.body);
        let body = self.preview(reader, id.to_owned(), INDENT, cx);
        let answer = question.answer.as_ref().map(|answer| {
            let reader = self.reader(&format!("answer-{id}"), &answer.body);
            div()
                .id("answer")
                .pl(px(INDENT))
                .pt(px(12.))
                .child(self.line(Icon::Reply, color::MUTED, &answer.by, "answered", answer.at, state, cx))
                .child(div().pl(px(INDENT)).type_prose().child(reader.render()))
        });
        record().child(head).child(body).children(answer)
    }

    fn closing(&mut self, task: &Work, state: &State, cx: &mut Context<Self>) -> Div {
        let (glyph, tint, phrase) = match task.status {
            TaskStatus::Done => (Icon::Check, color::SUCCESS, "completed the task"),
            _ => (Icon::CrossCircle, color::MUTED, "cancelled the task"),
        };
        let by = task.closed_by.as_ref().unwrap_or(&task.creator);
        let head = self.line(glyph, tint, by, phrase, task.closed_at.unwrap_or(task.updated_at), state, cx);
        let note = task.resolution.as_ref().filter(|note| !note.trim().is_empty()).map(|note| {
            let reader = self.reader("closing", note);
            div().pl(px(INDENT)).type_prose().child(reader.render())
        });
        record().child(head).children(note)
    }

    /// The first line of an entry: who did what, and when.
    #[allow(clippy::too_many_arguments)]
    fn line(
        &self,
        glyph: Icon,
        tint: Rgba,
        actor: &Actor,
        phrase: &str,
        at: Millis,
        state: &State,
        cx: &App,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .min_h(px(28.))
            .gap(px(5.))
            .child(icon(glyph, tint).size(GLYPH).mr(px(5.)))
            .child(div().font_weight(FontWeight::MEDIUM).child(self.session.read(cx).who(state, actor)))
            .when(!phrase.is_empty(), |el| el.child(div().text_color(color::MUTED).child(phrase.to_owned())))
            .child(div().ml(px(5.)).type_label().text_color(color::FAINT).child(time::short(at)))
            .child(div().flex_1())
    }

    fn withdraw(
        &self,
        id: &str,
        own: bool,
        command: Command,
        state: &State,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let command = own.then(|| self.session.read(cx).check(state, command).ok()).flatten()?;
        let button = Button::new(SharedString::from(format!("withdraw-{id}")), "Withdraw").quiet();
        Some(button.on_click(cx.listener(move |this, _, _, cx| {
            let command = command.clone();
            this.session.update(cx, |session, cx| session.act(command, None, cx));
        })))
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
                    div().type_body().pt(px(8.)).ml(QUIET_INSET).flex().child(
                        Button::new(SharedString::from(format!("all-{id}")), "Read all")
                            .quiet()
                            .on_click(cx.listener(move |this, _, _, cx| this.read(id.clone(), cx))),
                    ),
                )
            })
    }

    /// The quiet line above the document: what it is, who else is on it, and how to read or copy it.
    fn bar(&self, margin: Pixels, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let state = session.state();
        let quiet = |text: String| div().truncate().type_label().text_color(color::FAINT).child(text);
        let bar = div().flex().flex_none().items_center().h(BAR).pl(margin).pr(px(10.)).gap(px(4.));
        let created = |at: Millis, by: &Actor| {
            format!("Created {} by {}", time::short(at), session.who(&state, by).replace("You", "you"))
        };
        if let Subject::Project(id) = &self.subject {
            return bar.children(state.projects.get(id).map(|project| {
                quiet(match project.archived_at {
                    Some(at) => format!("Archived {}", time::short(at)),
                    None => created(project.created_at, &project.created_by),
                })
            }));
        }
        let Some(task) = self.task_id().and_then(|id| state.tasks.get(id)) else { return bar };

        if let Some(reading) = &self.reading {
            let revision = state.submissions.get(&reading.id);
            let title = match revision {
                Some(s) => format!("Revision {} of {} by {}", s.version, task.latest_version, session.who(&state, &s.author)),
                None => "Brief".into(),
            };
            return bar
                .child(
                    div().flex_1().min_w_0().flex().items_center().gap(px(10.)).child(
                        div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(task.title.clone()),
                    )
                    .child(quiet(title).flex_none()),
                )
                .when_some(revision.filter(|_| task.latest_version > 1), |el, revision| {
                    el.child(
                        IconButton::new("previous", Icon::ChevronLeft, "Previous revision  [")
                            .disabled(revision.version == 1)
                            .on_click(dispatch(PreviousRevision)),
                    )
                    .child(
                        IconButton::new("next", Icon::ChevronRight, "Next revision  ]")
                            .disabled(revision.version == task.latest_version)
                            .on_click(dispatch(NextRevision)),
                    )
                })
                .child(copy_button())
                .child(IconButton::new("close", Icon::Cross, "Close  esc").on_click(dispatch(Read)));
        }

        let here: Vec<_> = session.people().into_iter().filter(|p| p.task_id.as_ref() == Some(&task.id)).collect();
        let readable = task.latest_version > 0 || !task.body.trim().is_empty();
        bar.child(quiet(format!("#{}", task.number)).flex_none().mr(px(8.)))
            .child(quiet(created(task.created_at, &task.creator)).flex_1().min_w_0())
            .children(here.into_iter().map(|person| {
                let name = session.who(&state, &person.actor);
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .mr(px(8.))
                    .type_label()
                    .text_color(color::MUTED)
                    .child(presence(Presence::Active))
                    .child(format!("{name} is on it"))
            }))
            .when(readable, |el| {
                el.child(IconButton::new("read", Icon::BookOpen, "Read  space").on_click(dispatch(Read)))
                    .child(copy_button())
            })
    }
}

fn copy_button() -> IconButton {
    IconButton::new("copy", Icon::Copy, "Copy as Markdown  ⇧⌘C").on_click(dispatch(CopyMarkdown))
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
            match self.text(&id, &state) {
                Some(reader) => list(blocks, move |ix, _, _| {
                    let last = ix + 1 == reader.len();
                    let block = column(margin).type_prose().child(reader.block(ix));
                    // A list lays out each item alone, so only something inside of it can be centered.
                    let item = div().w_full().child(block);
                    item.when(ix == 0, |el| el.pt(px(24.))).when(last, |el| el.pb(px(96.))).into_any_element()
                })
                .size_full()
                .into_any_element(),
                None => column(margin).pt(px(24.)).text_color(color::FAINT).child("Loading").into_any_element(),
            }
        } else {
            let entries = cx.processor(move |this: &mut Self, index: usize, _, cx| this.render_entry(index, margin, cx));
            list(self.list.clone(), entries).size_full().into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.bar(margin, cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}
