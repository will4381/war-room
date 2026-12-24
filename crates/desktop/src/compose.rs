//! Everything the user writes: comments, questions, answers, revisions, reviews, notes, tasks and projects.
//!
//! The text is a draft until the server has confirmed it. Closing the composer keeps the draft.
//!
//! What stands on its own is written on a page of its own, like the one that it becomes. What is about the document on
//! screen is written below it.

use std::{io::Read as _, ops::RangeInclusive, path::PathBuf, sync::Arc};

use gpui::{
    App, Context, Div, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, MouseButton,
    Pixels, SharedString, Stateful, Task, Window, div, prelude::*, px,
};
use war_client::Error;
use war_core::{Command, Event, Id, Priority, State, Target, Verdict, limits};
use war_ui::{
    Button, Type, checkbox, color, field,
    orb::{Orb, OrbSize, orb},
    tab, tooltip,
};

use crate::{
    input::{self, Input, InputEvent},
    keys::{FocusFilter, NextControl, PreviousControl, SetVerdict},
    layout_probe::LayoutProbe,
    lists::priority_word,
    look::{QUIET_INSET, TAB_INSET, change, column, hint, margin},
    palette::{self, Item},
    portraits::{Face, SMALL},
    room::BAR,
    session::{Answers, Form, Scope, Session},
    verbs::Writing,
};

/// Below the buttons of a page.
const PAGE_END: Pixels = px(28.);
/// The buttons of a page and what is below them. The notices of the window stay above that.
pub const PAGE_FOOT: Pixels = px(56.);
/// A row of the text, on a page and below a document.
const ROW: Pixels = px(24.);
/// What a text below a document needs besides its rows, where the choices and the buttons can take three lines.
const BELOW_REST: Pixels = px(200.);
/// A choice on a button. Longer names end in an ellipsis.
const CHOICE_CHARS: usize = 44;

#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    On(Id, Writing),
    NewTask { project_id: Option<Id> },
    NewProject,
    EditProject(Id),
}

pub enum ComposeEvent {
    Close,
    /// Committed. The ID of a created record is the operation ID.
    Done(Arc<Event>),
    /// Asks the window to show a list of choices.
    Pick(&'static str, Vec<Item>),
}

pub struct Composer {
    session: Entity<Session>,
    /// Where this was written, and the only place where it is sent.
    scope: Scope,
    /// Contains the focus while a page is open.
    focus: FocusHandle,
    purpose: Purpose,
    title: Option<Entity<Input>>,
    body: Entity<Input>,
    /// What an edit started from, so that it changes only what the user changed.
    before: (String, String),
    project_id: Option<Id>,
    priority: Priority,
    /// Who gets the task, or the question.
    person: Option<Target>,
    /// `None` is anyone.
    reviewers: Vec<Option<Target>>,
    blocking: bool,
    /// Nobody can review a revision twice, so there is no default.
    verdict: Option<Verdict>,
    error: Option<SharedString>,
    sending: Option<Task<()>>,
}

impl EventEmitter<ComposeEvent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.title.as_ref().unwrap_or(&self.body).focus_handle(cx)
    }
}

impl Purpose {
    /// Takes the whole window below the top line, because it is not about the text on screen.
    pub fn is_form(&self) -> bool {
        !matches!(self, Self::On(_, writing) if *writing != Writing::Edit)
    }

    fn is_project(&self) -> bool {
        matches!(self, Self::NewProject | Self::EditProject(_))
    }

    /// The space above a page. A low window has less to give.
    fn page_top(window: Pixels) -> Pixels {
        window * 0.1
    }

    fn draft_key(&self, part: &str) -> String {
        format!("{self:?} {part}")
    }

    fn form(&self) -> Form {
        ["title", "body"].map(|part| self.draft_key(part))
    }

    /// The title and the text that an edit starts from.
    fn before(&self, state: &State) -> (String, String) {
        match self {
            Self::On(id, Writing::Edit) => state
                .tasks
                .get(id)
                .map(|t| (t.title.clone(), t.body.clone())),
            Self::EditProject(id) => state
                .projects
                .get(id)
                .map(|p| (p.name.clone(), p.description.clone())),
            _ => None,
        }
        .unwrap_or_default()
    }
}

impl Composer {
    pub fn new(
        purpose: Purpose,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = session.read(cx).state();
        let form = purpose.is_form();
        let placeholder = match &purpose {
            Purpose::On(_, Writing::Submit) => {
                "Write the revision in Markdown, or drop a file here"
            }
            Purpose::On(_, Writing::Review(_)) => "What is good, and what has to change?",
            Purpose::On(_, Writing::RequestReview(_)) => "What should they look at? (optional)",
            Purpose::On(_, Writing::Ask) => "What do you need to know?",
            Purpose::On(_, Writing::Answer(_)) => "Your answer",
            Purpose::On(_, Writing::Comment) => "Your comment",
            Purpose::On(_, Writing::Complete { .. } | Writing::Cancel) => {
                "A note for the others (optional)"
            }
            Purpose::On(_, Writing::Edit) | Purpose::NewTask { .. } => {
                "Describe the work, and when it is done (optional)"
            }
            Purpose::NewProject | Purpose::EditProject(_) => "What is it for? (optional)",
        };
        let body = cx.new(|cx| {
            let input = Input::new(placeholder, window, cx);
            if form {
                return input.fill_height().label("Description");
            }
            let room = below(window.viewport_size().height) / ROW;
            let range = match &purpose {
                Purpose::On(_, Writing::Submit | Writing::Review(_)) => rows(9, 20, room),
                _ => rows(3, 12, room),
            };
            input.multiline(range).label("Text")
        });
        let title = form.then(|| {
            let label = if purpose.is_project() {
                "Project name"
            } else {
                "Task title"
            };
            // The title of a new page says what it becomes. There is no other heading.
            let placeholder = match &purpose {
                Purpose::NewProject => "New project",
                Purpose::NewTask { .. } => "New task",
                _ => label,
            };
            cx.new(|cx| Input::new(placeholder, window, cx).label(label))
        });

        let before = purpose.before(&state);
        let draft = |part, before: &String| {
            session
                .read(cx)
                .draft(&purpose.draft_key(part))
                .unwrap_or(before)
                .clone()
        };
        let (title_text, body_text) = (draft("title", &before.0), draft("body", &before.1));
        body.update(cx, |input, cx| input.set_text(body_text, cx));
        if let Some(title) = &title {
            title.update(cx, |input, cx| input.set_text(title_text, cx));
            cx.subscribe_in(title, window, Self::on_title).detach();
        }
        cx.subscribe_in(&body, window, Self::on_body).detach();

        let mut this = Self {
            scope: session.read(cx).scope(),
            session,
            focus: cx.focus_handle(),
            title,
            body,
            before,
            project_id: None,
            priority: Priority::Normal,
            person: None,
            reviewers: vec![],
            blocking: false,
            verdict: None,
            error: None,
            sending: None,
            purpose,
        };
        match &this.purpose {
            Purpose::NewTask { project_id } => this.project_id = project_id.clone(),
            // Whoever reviewed the last revision usually reviews the next one.
            Purpose::On(task_id, Writing::Submit) => {
                let latest = state.tasks.get(task_id).map_or(0, |t| t.latest_version);
                let reviews = state
                    .reviews
                    .values()
                    .filter(|r| &r.task_id == task_id && r.submission_version == latest);
                this.reviewers = reviews.map(|r| r.reviewer.clone()).collect();
                this.reviewers.dedup();
                this.reviewers.truncate(limits::REVIEWERS_PER_REQUEST);
            }
            _ => {}
        }
        // It may have been sent before it was closed, or before another workspace was open.
        let session = this.session.read(cx);
        let form = this.purpose.form();
        if let Some(answers) = session.answer(&form) {
            this.wait(answers, cx);
        } else if session.unsure(&form).is_some() {
            let op_id = Id::new();
            this.error = Some(session.explain(&Error::OutcomeUnknown { op_id }));
        }
        this
    }

    pub fn purpose(&self) -> &Purpose {
        &self.purpose
    }

    fn on_title(
        &mut self,
        _: &Entity<Input>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => self.changed(cx),
            // Return goes on to the text. With Command it sends, as everywhere.
            InputEvent::Submit if window.modifiers().platform => self.send(cx),
            InputEvent::Submit => window.focus(&self.body.focus_handle(cx), cx),
            InputEvent::Escape => cx.emit(ComposeEvent::Close),
        }
    }

    fn on_body(
        &mut self,
        _: &Entity<Input>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => self.changed(cx),
            InputEvent::Submit => self.send(cx),
            InputEvent::Escape => cx.emit(ComposeEvent::Close),
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        let (title, body) = self.texts(cx);
        let keep =
            |text: String, before: &String| if text == *before { String::new() } else { text };
        let (title, body) = (keep(title, &self.before.0), keep(body, &self.before.1));
        let [title_key, body_key] = self.purpose.form();
        self.session.update(cx, |session, _| {
            session.set_draft(title_key, title);
            session.set_draft(body_key, body);
        });
        if self.error.take().is_some() {
            cx.notify();
        }
    }

    fn texts(&self, cx: &gpui::App) -> (String, String) {
        let title = self
            .title
            .as_ref()
            .map(|t| t.read(cx).text().trim().to_owned())
            .unwrap_or_default();
        (title, self.body.read(cx).text().to_owned())
    }

    /// Whether closing now leaves a draft behind.
    pub fn has_draft(&self, cx: &gpui::App) -> bool {
        self.texts(cx) != self.before
    }

    // ------------------------------------------------------------ sending

    fn command(&self, cx: &gpui::App) -> Result<Command, SharedString> {
        let (title, body) = self.texts(cx);
        if self.title.is_some() && title.is_empty() {
            return Err(if self.purpose.is_project() {
                "A project needs a name."
            } else {
                "A task needs a title."
            }
            .into());
        }
        let note = || Some(body.trim().to_owned()).filter(|note| !note.is_empty());
        let edited = |text: &String, before: &String| (text != before).then(|| text.clone());
        Ok(match &self.purpose {
            Purpose::NewTask { .. } => Command::CreateTask {
                title,
                body,
                project_id: self.project_id.clone(),
                priority: self.priority,
                assignee: self.person.clone(),
            },
            Purpose::NewProject => Command::CreateProject {
                name: title,
                description: body,
            },
            Purpose::EditProject(id) => Command::UpdateProject {
                project_id: id.clone(),
                name: edited(&title, &self.before.0),
                description: edited(&body, &self.before.1),
                archived: None,
            },
            Purpose::On(id, writing) => {
                let task_id = id.clone();
                match writing {
                    Writing::Comment => Command::AddComment { task_id, body },
                    Writing::Ask => Command::AskQuestion {
                        task_id,
                        submission_id: None,
                        target: self.person.clone(),
                        blocking: self.blocking,
                        body,
                    },
                    Writing::Answer(id) => Command::AnswerQuestion {
                        question_id: id.clone(),
                        body,
                    },
                    Writing::Submit => {
                        let session = self.session.read(cx);
                        let (state, now) = (session.state(), session.now());
                        let claim = state.tasks.get(&task_id).and_then(|t| t.active_claim(now));
                        let own = claim
                            .filter(|c| c.holder.principal_id() == session.me().principal_id());
                        Command::SubmitWork {
                            task_id,
                            claim_id: own.map(|c| c.id.clone()),
                            title: String::new(),
                            body,
                            reviewers: self.reviewers.clone(),
                        }
                    }
                    Writing::Review(id) => Command::SubmitReview {
                        review_id: id.clone(),
                        claim_id: None,
                        verdict: self
                            .verdict
                            .ok_or("Approve, request changes, or only comment?")?,
                        body,
                    },
                    Writing::RequestReview(id) => Command::RequestReviews {
                        submission_id: id.clone(),
                        reviewers: if self.reviewers.is_empty() {
                            vec![None]
                        } else {
                            self.reviewers.clone()
                        },
                        instructions: body,
                    },
                    Writing::Complete { force } => Command::CompleteTask {
                        task_id,
                        note: note(),
                        force: *force,
                    },
                    Writing::Cancel => Command::CancelTask {
                        task_id,
                        note: note(),
                    },
                    Writing::Edit => Command::UpdateTask {
                        task_id,
                        title: edited(&title, &self.before.0),
                        body: edited(&body, &self.before.1),
                        priority: None,
                    },
                }
            }
        })
    }

    pub fn send(&mut self, cx: &mut Context<Self>) {
        if self.sending.is_some() {
            return;
        }
        let (session, form) = (self.session.read(cx), self.purpose.form());
        let command = match session.unsure(&form).cloned() {
            Some(command) => Ok(command),
            None => self
                .command(cx)
                .and_then(|command| session.check(&session.state(), command)),
        };
        let command = match command {
            Ok(command) => command,
            Err(why) => {
                self.error = Some(why);
                return cx.notify();
            }
        };
        self.error = None;
        let answers = self.session.update(cx, |session, cx| {
            session.submit(&self.scope, form, command, cx)
        });
        self.wait(answers, cx);
        cx.notify();
    }

    /// The session keeps the form and its drafts in order. This only shows what became of it.
    fn wait(&mut self, mut answers: Answers, cx: &mut Context<Self>) {
        self.sending = Some(cx.spawn(async move |this, cx| {
            let answer = answers.wait_for(Option::is_some).await;
            let answer = answer.ok().and_then(|answer| answer.clone());
            this.update(cx, |this, cx| {
                this.sending = None;
                match answer {
                    Some(Ok((event, false))) => cx.emit(ComposeEvent::Done(event)),
                    Some(Ok((_, true))) => {
                        // An edit goes on from what is there now.
                        this.before = this.purpose.before(&this.session.read(cx).state());
                        this.changed(cx);
                        this.error =
                            Some("Sent, without your later changes. They are still here.".into());
                    }
                    Some(Err(error)) => {
                        this.error = Some(this.session.read(cx).explain(&error));
                    }
                    // Another workspace is open.
                    None => {}
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Adds the text of a dropped file to what is already there.
    fn drop_file(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let Some(path) = paths.paths().first().cloned() else {
            return;
        };
        let text = cx.background_spawn(async move { read_text(path) });
        cx.spawn(async move |this, cx| {
            let text = text.await;
            this.update(cx, |this, cx| {
                match text {
                    Ok(text) => {
                        let before = this.body.read(cx).text().trim_end().to_owned();
                        let text = if before.is_empty() {
                            text
                        } else {
                            format!("{before}\n\n{text}")
                        };
                        this.body.update(cx, |input, cx| input.set_text(text, cx));
                        this.changed(cx);
                    }
                    Err(why) => this.error = Some(why),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------ choices

    fn pick_people(&mut self, cx: &mut Context<Self>) {
        let many = matches!(
            self.purpose,
            Purpose::On(_, Writing::Submit | Writing::RequestReview(_))
        );
        let session = self.session.read(cx);
        let state = session.state();
        let nobody = match self.purpose {
            Purpose::NewTask { .. } => "Nobody yet",
            Purpose::On(_, Writing::Ask) => "The person responsible",
            _ => "Anyone",
        };
        let chosen = if many {
            self.reviewers.clone()
        } else {
            vec![self.person.clone()]
        };
        let this = cx.weak_entity();
        let items = palette::people(
            session,
            &state,
            Some(nobody),
            &chosen,
            move |target, _, cx| {
                this.update(cx, |this, cx| {
                    if !many {
                        this.person = target;
                    } else if let Some(index) = this.reviewers.iter().position(|r| *r == target) {
                        this.reviewers.remove(index);
                    } else if this.reviewers.len() < limits::REVIEWERS_PER_REQUEST {
                        this.reviewers.push(target);
                    }
                    this.error = None;
                    cx.notify();
                })
                .ok();
            },
        );
        let question = if many { "Who reviews it?" } else { "Who?" };
        cx.emit(ComposeEvent::Pick(question, items));
    }

    fn pick_project(&mut self, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let this = cx.weak_entity();
        let items = palette::projects(
            &state,
            Some("No project"),
            self.project_id.as_ref(),
            move |id, _, cx| {
                this.update(cx, |this, cx| {
                    this.project_id = id;
                    cx.notify();
                })
                .ok();
            },
        );
        cx.emit(ComposeEvent::Pick("Which project?", items));
    }

    fn pick_priority(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let items = palette::priorities(Some(self.priority), move |priority, _, cx| {
            this.update(cx, |this, cx| {
                this.priority = priority;
                cx.notify();
            })
            .ok();
        });
        cx.emit(ComposeEvent::Pick("How urgent is it?", items));
    }

    // ------------------------------------------------------------ drawing

    fn heading(&self, state: &State, cx: &gpui::App) -> SharedString {
        let session = self.session.read(cx);
        let Purpose::On(task_id, writing) = &self.purpose else {
            return match self.purpose {
                Purpose::NewTask { .. } => "New task",
                Purpose::NewProject => "New project",
                _ => "Edit project",
            }
            .into();
        };
        let task = state.tasks.get(task_id);
        let latest = task.map_or(0, |t| t.latest_version);
        match writing {
            Writing::Comment => "Comment".into(),
            Writing::Ask => "Question".into(),
            Writing::Answer(id) => match state.questions.get(id) {
                Some(question) => format!("Answer {}", session.who(state, &question.asker)).into(),
                None => "Answer".into(),
            },
            Writing::Submit => format!("Revision {}", latest + 1).into(),
            Writing::Review(id) => {
                let version = state
                    .reviews
                    .get(id)
                    .map_or(latest, |r| r.submission_version);
                format!("Review of revision {version}").into()
            }
            Writing::RequestReview(_) => format!("Request reviews of revision {latest}").into(),
            Writing::Complete { force: false } => "Complete".into(),
            Writing::Complete { force: true } => {
                "Complete despite open reviews, questions or claims".into()
            }
            Writing::Cancel => "Cancel this task".into(),
            Writing::Edit => format!("Edit task #{}", task.map_or(0, |t| t.number)).into(),
        }
    }

    fn send_label(&self, cx: &App) -> &'static str {
        let session = self.session.read(cx);
        match &self.purpose {
            purpose if session.unsure(&purpose.form()).is_some() => "Retry",
            Purpose::NewTask { .. } => "Create task",
            Purpose::NewProject => "Create project",
            Purpose::EditProject(_) | Purpose::On(_, Writing::Edit) => "Save",
            Purpose::On(_, writing) => match writing {
                Writing::Ask => "Ask",
                Writing::Answer(_) => "Answer",
                Writing::Submit => "Submit",
                Writing::Review(_) => match self.verdict {
                    Some(Verdict::Approved) => "Approve",
                    Some(Verdict::ChangesRequested) => "Request changes",
                    _ => "Send review",
                },
                Writing::RequestReview(_) => "Request",
                Writing::Complete { .. } => "Complete",
                Writing::Cancel => "Cancel task",
                _ => "Comment",
            },
        }
    }

    /// What the text needs besides words.
    fn options(&self, state: &State, cx: &mut Context<Self>) -> Option<Div> {
        let session = self.session.read(cx);
        let person = |target: &Option<Target>, none: &str| match target {
            Some(target) => session.whom(state, target),
            None => none.to_owned().into(),
        };
        let row = div()
            .flex()
            .flex_auto()
            .flex_wrap()
            .items_center()
            .gap(px(2.))
            .min_w_0()
            .ml(QUIET_INSET);
        let people = |label: String, cx: &mut Context<Self>| {
            let button = Button::new("person", war_core::snippet(&label, CHOICE_CHARS)).quiet();
            button.on_click(cx.listener(|this, _, _, cx| this.pick_people(cx)))
        };
        Some(match &self.purpose {
            Purpose::NewTask { .. } => {
                let project = self
                    .project_id
                    .as_ref()
                    .and_then(|id| state.projects.get(id))
                    .map(|p| p.name.clone().into());
                let project = change("project", "Project", project, "None")
                    .on_click(cx.listener(|this, _, _, cx| this.pick_project(cx)));
                let person = self
                    .person
                    .as_ref()
                    .map(|target| session.whom(state, target));
                let face = self
                    .person
                    .as_ref()
                    .map(|target| Face::target(state, Some(target)));
                let person = change("person", "Assignee", person, "Nobody")
                    .max_w(px(200.))
                    .on_click(cx.listener(|this, _, _, cx| this.pick_people(cx)));
                let priority = change(
                    "priority",
                    "Priority",
                    Some(priority_word(self.priority).into()),
                    "",
                )
                .on_click(cx.listener(|this, _, _, cx| this.pick_priority(cx)));
                let named = |name, face: Option<Face>, value: Stateful<Div>| {
                    div()
                        .flex()
                        .items_center()
                        .min_w_0()
                        .gap(px(12.))
                        .child(div().flex_none().text_color(color::FAINT).child(name))
                        // The face goes before the name, and inside the focus ring.
                        .child(
                            value
                                .flex_row_reverse()
                                .gap(px(6.))
                                .children(face.map(|face| face.draw(session, SMALL))),
                        )
                };
                // One line. The name of a project is what gives way.
                div()
                    .flex()
                    .gap(px(20.))
                    .child(named("Project", None, project))
                    .child(named("Assignee", face, person).flex_none())
                    .child(named("Priority", None, priority).flex_none())
            }
            Purpose::On(_, Writing::Ask) => {
                let who = person(&self.person, "the person responsible");
                row.child(people(format!("For {who}"), cx)).child(
                    checkbox("blocking", self.blocking, "Work waits for the answer")
                        .px(px(9.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.blocking = !this.blocking;
                            cx.notify();
                        })),
                )
            }
            Purpose::On(_, Writing::Submit | Writing::RequestReview(_)) => {
                let names: Vec<_> = self
                    .reviewers
                    .iter()
                    .map(|r| person(r, "anyone").to_string())
                    .collect();
                let label = match (names.is_empty(), &self.purpose) {
                    (false, _) => format!("Review by {}", names.join(", ")),
                    (true, Purpose::On(_, Writing::Submit)) => "No review".into(),
                    _ => "Review by anyone".into(),
                };
                row.child(people(label, cx))
            }
            Purpose::On(_, Writing::Review(_)) => {
                let choices = [
                    (Verdict::Approved, "Approve", "⇧⌘A"),
                    (Verdict::ChangesRequested, "Request changes", "⇧⌘R"),
                    (Verdict::Commented, "Only comment", "⇧⌘M"),
                ];
                row.ml(TAB_INSET)
                    .children(choices.map(|(verdict, label, key)| {
                        let selected = self.verdict == Some(verdict);
                        tab(label, label, selected)
                            .role(gpui::Role::RadioButton)
                            .tooltip(tooltip(format!("{label}  {key}")))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_verdict(verdict, window, cx)
                            }))
                    }))
            }
            _ => return None,
        })
    }

    /// The way out and the way on, side by side.
    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let sending = self.sending.is_some();
        let destructive = matches!(
            self.purpose,
            Purpose::On(_, Writing::Cancel | Writing::Complete { force: true })
        );
        // Beside "Cancel task", another "Cancel" would be a riddle.
        let leave = if matches!(self.purpose, Purpose::On(_, Writing::Cancel)) {
            "Keep task"
        } else {
            "Cancel"
        };
        let leave = Button::new("cancel", leave).quiet().key("esc");
        let leave = leave.on_click(cx.listener(|_, _, _, cx| cx.emit(ComposeEvent::Close)));
        let send = Button::new("send", self.send_label(cx))
            .key("⌘↵")
            .disabled(sending);
        let send = if destructive {
            send.danger()
        } else {
            send.primary()
        };
        let orb = sending.then(|| orb("composing", Orb::Composing, OrbSize::Inline));
        // On the side where it moves no button.
        let (left, right) = if self.purpose.is_form() {
            (None, orb)
        } else {
            (orb, None)
        };
        div()
            .layout_probe("compose-buttons")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .children(left)
            .child(hint("Close, and keep the draft  esc", leave))
            .child(send.on_click(cx.listener(|this, _, _, cx| this.send(cx))))
            .children(right)
    }

    /// Moves the focus within the page. What lies behind it is still in the tab order.
    fn cycle(&self, step: fn(&mut Window, &mut App), window: &mut Window, cx: &mut App) {
        step(window, cx);
        // This ends, because the order is a circle and the page always has a title in it.
        while !self.focus.contains_focused(window, cx) {
            step(window, cx);
        }
    }

    fn set_verdict(&mut self, verdict: Verdict, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.purpose, Purpose::On(_, Writing::Review(_))) {
            self.verdict = Some(verdict);
            self.error = None;
            window.focus(&self.body.focus_handle(cx), cx);
            cx.notify();
        }
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.session.read(cx).state();
        let heading = self.heading(&state, cx);
        let focused = self.body.focus_handle(cx).is_focused(window);
        let error = self.error.clone().map(|why| {
            let error = div()
                .id("error")
                .role(gpui::Role::Alert)
                .aria_label(why.clone())
                .flex_none();
            error.text_color(color::ACTION).child(why)
        });
        let options = self.options(&state, cx);
        let buttons = self.buttons(cx);
        let shell = div()
            // A place to write, so a letter is never a command here, not even while a button has the focus.
            .key_context("Compose Input")
            .flex()
            .flex_col()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.drop_file(paths, cx)))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::FRAME))
            .on_action(cx.listener(|this, action: &SetVerdict, window, cx| {
                this.set_verdict(action.0, window, cx)
            }))
            // These two arrive here from the buttons. The inputs answer them on their own.
            .on_action(cx.listener(|_, _: &input::Escape, _, cx| cx.emit(ComposeEvent::Close)))
            .on_action(cx.listener(|this, _: &input::Submit, window, cx| {
                // Without Command, Return presses the button.
                if window.modifiers().platform {
                    this.send(cx)
                } else {
                    cx.propagate()
                }
            }));

        if !self.purpose.is_form() {
            let foot = div()
                .flex()
                .flex_wrap()
                .flex_none()
                .items_center()
                .justify_end()
                .gap(px(8.));
            let page = column(margin(self.session.read(cx), window))
                .flex()
                .flex_col()
                .gap(px(6.));
            return shell
                .w_full()
                .child(
                    page.pt(px(12.))
                        .pb(px(14.))
                        .child(label(heading))
                        .child(
                            field(focused)
                                .py(px(9.))
                                .px(px(12.))
                                .type_prose()
                                .child(self.body.clone()),
                        )
                        .children(error)
                        .child(foot.pt(px(2.)).children(options).child(buttons)),
                )
                .into_any_element();
        }

        let fields = div()
            .id("fields")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .children(
                self.title
                    .clone()
                    .map(|title| div().flex_none().type_display().child(title)),
            )
            .children(options.map(|options| options.flex_none().mt(px(14.))))
            .child(
                div()
                    .layout_probe("compose-body")
                    .flex_1()
                    .min_h(ROW * 2.)
                    .mt(px(16.))
                    .type_prose()
                    .child(self.body.clone()),
            );
        let sheet = div()
            .id("sheet")
            .layout_probe("sheet")
            .role(gpui::Role::Dialog)
            .aria_label(heading)
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(fields)
            .children(error.map(|error| error.mt(px(12.))))
            .child(buttons.self_start().mt(px(20.)).ml(QUIET_INSET));
        shell
            .absolute()
            .top(BAR)
            .bottom_0()
            .left_0()
            .right_0()
            .occlude()
            .bg(color::BG)
            .track_focus(&self.focus)
            // The rest of the page belongs to the text, as on paper.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        window.focus(&this.body.focus_handle(cx), cx);
                        window.prevent_default();
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &NextControl, window, cx| {
                this.cycle(Window::focus_next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PreviousControl, window, cx| {
                this.cycle(Window::focus_prev, window, cx)
            }))
            // The filter lies behind the page.
            .on_action(|_: &FocusFilter, _, _| {})
            .child(
                column(margin(self.session.read(cx), window))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .pt(Purpose::page_top(window.viewport_size().height))
                    .pb(PAGE_END)
                    .child(sheet),
            )
            .into_any_element()
    }
}

/// The height for a text below a document, which takes at most 70% of the pane.
fn below(height: Pixels) -> Pixels {
    (height - BAR) * 0.7 - BELOW_REST
}

/// How far a text grows: from `least` to `most` rows, or to what there is room for.
fn rows(least: usize, most: usize, room: f32) -> RangeInclusive<usize> {
    let most = most.min(room as usize).max(2);
    least.min(most)..=most
}

/// The small line that names a field.
fn label(text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .truncate()
        .type_label()
        .text_color(color::MUTED)
        .child(text.into())
}

/// Reads a dropped file as text, up to the size of the largest revision.
fn read_text(path: PathBuf) -> Result<String, SharedString> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut bytes = Vec::new();
    let file = std::fs::File::open(&path);
    file.and_then(|file| {
        file.take(limits::SUBMISSION_BODY_MAX as u64 + 1)
            .read_to_end(&mut bytes)
    })
    .map_err(|error| SharedString::from(format!("Could not read {name}: {error}.")))?;
    if bytes.len() > limits::SUBMISSION_BODY_MAX {
        return Err(format!(
            "{name} is longer than {} KiB.",
            limits::SUBMISSION_BODY_MAX / 1024
        )
        .into());
    }
    String::from_utf8(bytes).map_err(|_| format!("{name} is not a text file.").into())
}

#[cfg(all(test, feature = "demo"))]
mod tests {
    use gpui::{
        Bounds, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, point, size,
    };

    use super::*;
    use crate::{
        demo::{self, Scene},
        keys::{self, NewProject, NewTask},
        room::Room,
    };

    /// The room of the demo workspace, with the keys of the app.
    fn open(
        scene: Scene,
        width: f32,
        height: f32,
        cx: &mut TestAppContext,
    ) -> (Entity<Session>, &mut VisualTestContext) {
        let session = cx.update(|cx| {
            war_ui::init(cx);
            input::init(cx);
            keys::init(cx);
            // The demo never uses the network, so the runtime only has to exist.
            let network = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .build()
                .unwrap();
            let session = cx.new(|_| Session::new(network.handle().clone(), None));
            network.shutdown_background();
            Session::share(session.clone(), cx);
            demo::open(scene, &session, cx);
            session
        });
        let shared = session.clone();
        let (_, cx) =
            cx.add_window_view(|window, cx| Frame(cx.new(|cx| Room::new(shared, window, cx))));
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        (session, cx)
    }

    /// What `app::Root` does for a room: the font size, and Tab.
    struct Frame(Entity<Room>);

    impl Render for Frame {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            war_ui::root()
                .on_action(|_: &NextControl, window, cx| window.focus_next(cx))
                .on_action(|_: &PreviousControl, window, cx| window.focus_prev(cx))
                .child(self.0.clone())
        }
    }

    /// The page, and its row of buttons.
    fn sheet(cx: &mut VisualTestContext) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        crate::layout_probe::bounds(cx, "sheet")
            .zip(crate::layout_probe::bounds(cx, "compose-buttons"))
    }

    /// GPUI presses a button on key up, which `simulate_keystrokes` does not send.
    fn press(key: &'static str, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes(key);
        let keystroke = Keystroke::parse(key).unwrap();
        cx.simulate_event(KeyUpEvent { keystroke });
    }

    fn send(cx: &mut VisualTestContext) {
        cx.simulate_modifiers_change(Modifiers::command());
        cx.simulate_keystrokes("cmd-enter");
        cx.simulate_modifiers_change(Modifiers::none());
    }

    fn projects(session: &Entity<Session>, cx: &mut VisualTestContext) -> Vec<String> {
        session.read_with(cx, |session, _| {
            session
                .state()
                .projects
                .values()
                .map(|p| p.name.clone())
                .collect()
        })
    }

    #[gpui::test]
    fn a_page_is_a_column_with_its_buttons_at_the_bottom(cx: &mut TestAppContext) {
        let (_, cx) = open(Scene::Tasks, 1180., 760., cx);
        let check = |width: f32, height: f32, when: &str, cx: &mut VisualTestContext| {
            let (page, buttons) = sheet(cx).expect("the page is open");
            let place = format!("{when}, {width} x {height}: {page:?} {buttons:?}");
            assert_eq!(page.size.width, px(680.), "{place}");
            assert_eq!(page.center().x, px(width / 2.), "{place}");
            assert_eq!(page.top(), BAR + Purpose::page_top(px(height)), "{place}");
            // The buttons begin where the text begins, and stay at the end of the window.
            assert_eq!(buttons.left(), page.left() + QUIET_INSET, "{place}");
            assert!(buttons.right() < page.center().x, "{place}");
            assert_eq!(buttons.top(), px(height) - PAGE_FOOT, "{place}");
            assert_eq!(buttons.bottom(), px(height) - PAGE_END, "{place}");
        };
        for (width, height) in [(1180., 760.), (760., 480.)] {
            cx.simulate_resize(size(px(width), px(height)));
            for project in [true, false] {
                if project {
                    cx.dispatch_action(NewProject)
                } else {
                    cx.dispatch_action(NewTask)
                }
                cx.run_until_parked();
                check(width, height, "empty", cx);
                send(cx);
                check(width, height, "with an error", cx);
                cx.simulate_keystrokes("enter");
                cx.simulate_input(&"line\n".repeat(80));
                check(width, height, "with a long text", cx);
                // A draft would still be there in the next window.
                cx.simulate_keystrokes("cmd-a backspace escape");
                assert!(sheet(cx).is_none());
            }
        }

        cx.simulate_resize(size(px(1180.), px(760.)));
        cx.dispatch_action(NewTask);
        cx.simulate_resize(size(px(760.), px(480.)));
        check(760., 480., "in a window that became lower", cx);
        cx.simulate_keystrokes("enter");
        cx.simulate_input(&"a long draft\n".repeat(80));
        let short = crate::layout_probe::bounds(cx, "compose-body").unwrap();
        cx.simulate_resize(size(px(1180.), px(760.)));
        check(1180., 760., "after enlarging a draft", cx);
        let tall = crate::layout_probe::bounds(cx, "compose-body").unwrap();
        assert!(tall.size.height - short.size.height > px(230.));
        assert_eq!(tall.bottom() + px(20.), sheet(cx).unwrap().1.top());
    }

    #[gpui::test]
    fn a_click_on_the_page_goes_to_the_text(cx: &mut TestAppContext) {
        let (session, cx) = open(Scene::Tasks, 1180., 760., cx);
        cx.dispatch_action(NewProject);
        cx.run_until_parked();
        let (page, buttons) = sheet(cx).unwrap();
        for (at, text) in [
            (point(page.center().x, buttons.top() - px(60.)), "text"),
            (page.origin + point(px(40.), px(16.)), "title"),
            (point(page.right() + px(60.), page.top()), ", and more"),
        ] {
            cx.simulate_click(at, Modifiers::none());
            cx.simulate_input(text);
        }
        let draft = |part| {
            let key = Purpose::NewProject.draft_key(part);
            session.read_with(cx, |session, _| session.draft(&key).cloned())
        };
        assert_eq!(draft("title").as_deref(), Some("title"));
        assert_eq!(draft("body").as_deref(), Some("text, and more"));
    }

    #[gpui::test]
    fn a_page_keeps_the_keys_to_itself(cx: &mut TestAppContext) {
        let (session, cx) = open(Scene::Tasks, 1180., 760., cx);
        cx.dispatch_action(NewTask);
        cx.simulate_input("Draft");
        // Title, three choices, text, two buttons, and around again.
        for _ in 0..7 {
            cx.simulate_keystrokes("tab");
        }
        cx.simulate_input("ed");
        let draft = |session: &Entity<Session>, cx: &mut VisualTestContext| {
            let key = Purpose::NewTask { project_id: None }.draft_key("title");
            session.read_with(cx, |session, _| session.draft(&key).cloned())
        };
        assert_eq!(draft(&session, cx).as_deref(), Some("Drafted"));
        cx.simulate_keystrokes("shift-tab");
        // On a button, letters do nothing, and neither does the filter behind the page.
        cx.simulate_keystrokes("j 2 n x cmd-f");
        assert!(sheet(cx).is_some());
        cx.simulate_keystrokes("shift-tab");
        press("enter", cx);
        assert!(sheet(cx).is_none(), "Return pressed Cancel");
        cx.dispatch_action(NewTask);
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-a");
        cx.simulate_input("Drafted again");
        cx.simulate_keystrokes("tab tab escape");
        assert!(sheet(cx).is_none(), "Escape works on a button, too");
        assert_eq!(draft(&session, cx).as_deref(), Some("Drafted again"));
    }

    #[gpui::test]
    fn command_return_sends_from_every_field(cx: &mut TestAppContext) {
        let (session, cx) = open(Scene::Empty, 1180., 760., cx);
        for (name, tabs) in [
            ("From the name", 0),
            ("From the text", 1),
            ("From a button", 2),
        ] {
            cx.dispatch_action(NewProject);
            cx.run_until_parked();
            send(cx);
            assert!(sheet(cx).is_some(), "a project needs a name");
            cx.simulate_input(name);
            (0..tabs).for_each(|_| cx.simulate_keystrokes("tab"));
            send(cx);
            assert!(sheet(cx).is_none());
            assert!(
                projects(&session, cx).iter().any(|project| project == name),
                "{name}"
            );
        }
    }

    #[test]
    fn a_text_gets_the_rows_that_there_is_room_for() {
        assert_eq!(rows(3, 12, 30.), 3..=12);
        assert_eq!(rows(9, 20, 5.9), 5..=5);
        assert_eq!(rows(3, 12, -4.), 2..=2);
    }
}
