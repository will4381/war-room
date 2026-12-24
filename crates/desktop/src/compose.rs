//! Everything the user writes: comments, questions, answers, revisions, reviews, notes, tasks and projects.
//!
//! The text is a draft until the server has confirmed it. Closing the composer keeps the draft.

use std::{io::Read as _, path::PathBuf, sync::Arc};

use gpui::{
    Context, Div, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, FontWeight, SharedString, Task, Window,
    div, prelude::*, px,
};
use war_client::{Error, new_id};
use war_core::{Command, Event, Id, Priority, State, Target, Verdict, limits};
use war_ui::{Button, Icon, IconButton, Type, checkbox, color, field, icon, loader, separator, tab, tooltip};

use crate::{
    input::{Input, InputEvent},
    keys::SetVerdict,
    lists::priority_word,
    look::{GLYPH, ICON_INSET, QUIET_INSET, TAB_INSET, change, column, hint, margin, properties, property},
    palette::{self, Item},
    room::BAR,
    session::Session,
    verbs::Writing,
};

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
    /// Sent without an answer. Only the same operation again can tell whether it was committed.
    unsure: Option<(Id, Command)>,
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
    /// Takes the whole pane, because it is not about the text above it.
    pub fn is_form(&self) -> bool {
        !matches!(self, Self::On(_, writing) if *writing != Writing::Edit)
    }

    fn draft_key(&self, part: &str) -> String {
        format!("{self:?} {part}")
    }
}

impl Composer {
    pub fn new(purpose: Purpose, session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = session.read(cx).state();
        let form = purpose.is_form();
        let placeholder = match &purpose {
            Purpose::On(_, Writing::Submit) => "Write the revision in Markdown, or drop a file here",
            Purpose::On(_, Writing::Review(_)) => "What is good, and what has to change?",
            Purpose::On(_, Writing::RequestReview(_)) => "What should they look at? (optional)",
            Purpose::On(_, Writing::Ask) => "What do you need to know?",
            Purpose::On(_, Writing::Answer(_)) => "Your answer",
            Purpose::On(_, Writing::Comment) => "Your comment",
            Purpose::On(_, Writing::Complete { .. } | Writing::Cancel) => "A note for the others (optional)",
            Purpose::On(_, Writing::Edit) | Purpose::NewTask { .. } => "What has to be done, and when is it done?",
            Purpose::NewProject | Purpose::EditProject(_) => "What is it for?",
        };
        let rows = match &purpose {
            Purpose::On(_, Writing::Submit | Writing::Review(_)) => 9..=20,
            _ => 3..=12,
        };
        let body = cx.new(|cx| {
            let input = Input::new(placeholder, window, cx).multiline(rows).label("Text");
            if form { input.fill_height() } else { input }
        });
        let title = form.then(|| {
            let placeholder =
                if matches!(purpose, Purpose::NewProject | Purpose::EditProject(_)) { "Name" } else { "Title" };
            cx.new(|cx| Input::new(placeholder, window, cx))
        });

        let before = match &purpose {
            Purpose::On(id, Writing::Edit) => state.tasks.get(id).map(|t| (t.title.clone(), t.body.clone())),
            Purpose::EditProject(id) => state.projects.get(id).map(|p| (p.name.clone(), p.description.clone())),
            _ => None,
        }
        .unwrap_or_default();
        let draft = |part, before: &String| session.read(cx).draft(&purpose.draft_key(part)).unwrap_or(before).clone();
        let (title_text, body_text) = (draft("title", &before.0), draft("body", &before.1));
        body.update(cx, |input, cx| input.set_text(body_text, cx));
        if let Some(title) = &title {
            title.update(cx, |input, cx| input.set_text(title_text, cx));
            cx.subscribe_in(title, window, Self::on_title).detach();
        }
        cx.subscribe_in(&body, window, Self::on_body).detach();

        let mut this = Self {
            session,
            title,
            body,
            before,
            project_id: None,
            priority: Priority::Normal,
            person: None,
            reviewers: vec![],
            blocking: false,
            verdict: None,
            unsure: None,
            error: None,
            sending: None,
            purpose,
        };
        match &this.purpose {
            Purpose::NewTask { project_id } => this.project_id = project_id.clone(),
            // Whoever reviewed the last revision usually reviews the next one.
            Purpose::On(task_id, Writing::Submit) => {
                let latest = state.tasks.get(task_id).map_or(0, |t| t.latest_version);
                let reviews = state.reviews.values().filter(|r| &r.task_id == task_id && r.submission_version == latest);
                this.reviewers = reviews.map(|r| r.reviewer.clone()).collect();
                this.reviewers.dedup();
                this.reviewers.truncate(limits::REVIEWERS_PER_REQUEST);
            }
            _ => {}
        }
        this
    }

    pub fn purpose(&self) -> &Purpose {
        &self.purpose
    }

    fn on_title(&mut self, _: &Entity<Input>, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Changed => self.changed(cx),
            InputEvent::Submit => window.focus(&self.body.focus_handle(cx), cx),
            InputEvent::Escape => cx.emit(ComposeEvent::Close),
        }
    }

    fn on_body(&mut self, _: &Entity<Input>, event: &InputEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Changed => self.changed(cx),
            InputEvent::Submit => self.send(cx),
            InputEvent::Escape => cx.emit(ComposeEvent::Close),
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        let (title, body) = self.texts(cx);
        let keep = |text: String, before: &String| if text == *before { String::new() } else { text };
        let (title, body) = (keep(title, &self.before.0), keep(body, &self.before.1));
        let (title_key, body_key) = (self.purpose.draft_key("title"), self.purpose.draft_key("body"));
        self.session.update(cx, |session, _| {
            session.set_draft(title_key, title);
            session.set_draft(body_key, body);
        });
        if self.error.take().is_some() {
            cx.notify();
        }
    }

    fn texts(&self, cx: &gpui::App) -> (String, String) {
        let title = self.title.as_ref().map(|t| t.read(cx).text().trim().to_owned()).unwrap_or_default();
        (title, self.body.read(cx).text().to_owned())
    }

    /// Whether closing now leaves a draft behind.
    pub fn has_draft(&self, cx: &gpui::App) -> bool {
        self.texts(cx) != self.before
    }

    // ------------------------------------------------------------ sending

    fn command(&self, cx: &gpui::App) -> Result<Command, SharedString> {
        let (title, body) = self.texts(cx);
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
            Purpose::NewProject => Command::CreateProject { name: title, description: body },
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
                    Writing::Answer(id) => Command::AnswerQuestion { question_id: id.clone(), body },
                    Writing::Submit => {
                        let session = self.session.read(cx);
                        let (state, now) = (session.state(), session.now());
                        let claim = state.tasks.get(&task_id).and_then(|t| t.active_claim(now));
                        let own = claim.filter(|c| c.holder.principal_id() == session.me().principal_id());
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
                        verdict: self.verdict.ok_or("Approve, request changes, or only comment?")?,
                        body,
                    },
                    Writing::RequestReview(id) => Command::RequestReviews {
                        submission_id: id.clone(),
                        reviewers: if self.reviewers.is_empty() { vec![None] } else { self.reviewers.clone() },
                        instructions: body,
                    },
                    Writing::Complete { force } => Command::CompleteTask { task_id, note: note(), force: *force },
                    Writing::Cancel => Command::CancelTask { task_id, note: note() },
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
        let next = self.unsure.take().map(Ok).unwrap_or_else(|| {
            let command = self.command(cx)?;
            let session = self.session.read(cx);
            Ok((new_id(), session.check(&session.state(), command)?))
        });
        let (op_id, command) = match next {
            Ok(next) => next,
            Err(why) => {
                self.error = Some(why);
                return cx.notify();
            }
        };
        self.error = None;
        let answer = self.session.update(cx, |session, cx| session.commit(op_id.clone(), command.clone(), cx));
        self.sending = Some(cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                this.sending = None;
                match result {
                    Ok(ack) => {
                        let keys = [this.purpose.draft_key("title"), this.purpose.draft_key("body")];
                        this.session.update(cx, |session, _| {
                            keys.into_iter().for_each(|key| session.set_draft(key, String::new()));
                        });
                        cx.emit(ComposeEvent::Done(ack.event));
                    }
                    Err(error) => {
                        this.error = Some(this.session.read(cx).explain(&error));
                        if matches!(error, Error::OutcomeUnknown { .. }) {
                            this.unsure = Some((op_id, command));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Adds the text of a dropped file to what is already there.
    fn drop_file(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let Some(path) = paths.paths().first().cloned() else { return };
        let text = cx.background_spawn(async move { read_text(path) });
        cx.spawn(async move |this, cx| {
            let text = text.await;
            this.update(cx, |this, cx| {
                match text {
                    Ok(text) => {
                        let before = this.body.read(cx).text().trim_end().to_owned();
                        let text = if before.is_empty() { text } else { format!("{before}\n\n{text}") };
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
        let many = matches!(self.purpose, Purpose::On(_, Writing::Submit | Writing::RequestReview(_)));
        let session = self.session.read(cx);
        let state = session.state();
        let nobody = match self.purpose {
            Purpose::NewTask { .. } => "Nobody yet",
            Purpose::On(_, Writing::Ask) => "The person responsible",
            _ => "Anyone",
        };
        let chosen = if many { self.reviewers.clone() } else { vec![self.person.clone()] };
        let this = cx.weak_entity();
        let items = palette::people(session, &state, Some(nobody), &chosen, move |target, _, cx| {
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
        });
        let question = if many { "Who reviews it?" } else { "Who?" };
        cx.emit(ComposeEvent::Pick(question, items));
    }

    fn pick_project(&mut self, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let this = cx.weak_entity();
        let items = palette::projects(&state, Some("No project"), self.project_id.as_ref(), move |id, _, cx| {
            this.update(cx, |this, cx| {
                this.project_id = id;
                cx.notify();
            })
            .ok();
        });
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
                let version = state.reviews.get(id).map_or(latest, |r| r.submission_version);
                format!("Review of revision {version}").into()
            }
            Writing::RequestReview(_) => format!("Request reviews of revision {latest}").into(),
            Writing::Complete { force: false } => "Complete".into(),
            Writing::Complete { force: true } => "Complete despite open reviews, questions or claims".into(),
            Writing::Cancel => "Cancel this task".into(),
            Writing::Edit => format!("Edit #{}", task.map_or(0, |t| t.number)).into(),
        }
    }

    fn send_label(&self) -> &'static str {
        match &self.purpose {
            _ if self.unsure.is_some() => "Retry",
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
    fn options(&self, state: &State, cx: &mut Context<Self>) -> Div {
        let session = self.session.read(cx);
        let person = |target: &Option<Target>, none: &str| match target {
            Some(target) => session.whom(state, target),
            None => none.to_owned().into(),
        };
        let row = div().flex().flex_wrap().items_center().gap(px(2.)).min_w_0().ml(QUIET_INSET);
        let people = |label: String, cx: &mut Context<Self>| {
            let button = Button::new("person", label).quiet();
            button.on_click(cx.listener(|this, _, _, cx| this.pick_people(cx)))
        };
        match &self.purpose {
            Purpose::NewTask { .. } => {
                let glyph = |name| icon(name, color::FAINT).size(GLYPH);
                let project = self.project_id.as_ref().and_then(|id| state.projects.get(id)).map(|p| p.name.clone().into());
                let project = change("project", "Project", project, "None");
                let project = project.on_click(cx.listener(|this, _, _, cx| this.pick_project(cx)));
                let person = self.person.as_ref().map(|target| session.whom(state, target));
                let person = change("person", "Assignee", person, "Nobody");
                let person = person.on_click(cx.listener(|this, _, _, cx| this.pick_people(cx)));
                let priority = change("priority", "Priority", Some(priority_word(self.priority).into()), "");
                let priority = priority.on_click(cx.listener(|this, _, _, cx| this.pick_priority(cx)));
                properties()
                    .child(property(glyph(Icon::Folder), "Project", true, project))
                    .child(property(glyph(Icon::User), "Assignee", false, person))
                    .child(property(glyph(Icon::ArrowUp), "Priority", true, priority))
            }
            Purpose::On(_, Writing::Ask) => {
                let who = person(&self.person, "the person responsible");
                row.child(people(format!("For {who}"), cx)).child(
                    checkbox("blocking", self.blocking, "Work waits for the answer").px(px(9.)).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.blocking = !this.blocking;
                            cx.notify();
                        },
                    )),
                )
            }
            Purpose::On(_, Writing::Submit | Writing::RequestReview(_)) => {
                let names: Vec<_> = self.reviewers.iter().map(|r| person(r, "anyone").to_string()).collect();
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
                row.ml(TAB_INSET).children(choices.map(|(verdict, label, key)| {
                    let selected = self.verdict == Some(verdict);
                    tab(label, label, selected)
                        .role(gpui::Role::RadioButton)
                        .tooltip(tooltip(format!("{label}  {key}")))
                        .on_click(cx.listener(move |this, _, window, cx| this.set_verdict(verdict, window, cx)))
                }))
            }
            _ => row,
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
        let margin = margin(self.session.read(cx), window);
        let sending = self.sending.is_some();
        let focused = self.body.focus_handle(cx).is_focused(window);
        let destructive = matches!(self.purpose, Purpose::On(_, Writing::Cancel | Writing::Complete { force: true }));

        let send = Button::new("send", self.send_label()).disabled(sending);
        let send = if destructive { send.danger() } else { send.primary() };
        let send = hint(
            format!("{}  ⌘↵", self.send_label()),
            send.on_click(cx.listener(|this, _, _, cx| this.send(cx))),
        );
        let loader = sending.then(|| loader(px(10.), color::MUTED));
        let error = self.error.clone().map(|why| {
            let error = div().id("error").role(gpui::Role::Alert).aria_label(why.clone()).flex_none();
            error.text_color(color::ACTION).child(why)
        });
        let heading = div().flex_1().type_label().font_weight(FontWeight::MEDIUM).text_color(color::FAINT);
        let heading = heading.child(self.heading(&state, cx));
        let close = IconButton::new("close", Icon::Cross, "Close, and keep the draft  esc")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposeEvent::Close)));
        let body = div().w_full().type_prose().child(self.body.clone());
        let options = self.options(&state, cx);
        let shell = div()
            .key_context("Compose")
            .w_full()
            .flex()
            .flex_col()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.drop_file(paths, cx)))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::HOVER))
            .on_action(cx.listener(|this, action: &SetVerdict, window, cx| this.set_verdict(action.0, window, cx)));
        if self.purpose.is_form() {
            // A page like the one that it becomes: a title, a line of properties, and a text.
            let head = div().flex().flex_none().items_center().h(BAR).pl(margin).pr(px(10.));
            let page = column(margin).flex_1().min_h_0().flex().flex_col().pt(px(16.)).pb(px(12.));
            let foot = column(margin).flex().flex_none().items_center().h(px(56.)).gap(px(12.));
            shell
                .size_full()
                .child(head.child(heading).child(close))
                .child(
                    page.children(self.title.clone().map(|title| div().flex_none().type_display().child(title)))
                        .child(options.flex_none().mt(px(14.)))
                        .child(body.mt(px(18.)).flex_1().min_h_0())
                        .children(error.map(|error| error.mt(px(12.)))),
                )
                .child(separator())
                .child(foot.child(send).children(loader))
        } else {
            let foot = div().flex().flex_none().items_center().gap(px(12.));
            let page = column(margin).flex().flex_col().gap(px(8.)).pt(px(8.)).pb(px(14.));
            shell.child(
                page.child(div().flex().flex_none().items_center().mr(ICON_INSET).child(heading).child(close))
                    .child(field(focused).py(px(9.)).px(px(12.)).child(body))
                    .children(error)
                    .child(foot.child(div().flex_1().child(options)).children(loader).child(send)),
            )
        }
    }
}

/// Reads a dropped file as text, up to the size of the largest revision.
fn read_text(path: PathBuf) -> Result<String, SharedString> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut bytes = Vec::new();
    let file = std::fs::File::open(&path);
    file.and_then(|file| file.take(limits::SUBMISSION_BODY_MAX as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| SharedString::from(format!("Could not read {name}: {error}.")))?;
    if bytes.len() > limits::SUBMISSION_BODY_MAX {
        return Err(format!("{name} is longer than {} KiB.", limits::SUBMISSION_BODY_MAX / 1024).into());
    }
    String::from_utf8(bytes).map_err(|_| format!("{name} is not a text file.").into())
}
