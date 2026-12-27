//! The creation page for tasks. It keeps the draft until the server confirms the create.

use std::{cmp::Reverse, io::Read as _, path::PathBuf, sync::Arc};

use gpui::{
    App, Context, Div, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, MouseButton,
    Pixels, SharedString, Stateful, Task, Window, div, prelude::*, px,
};
use serde::{Deserialize, Serialize};
use war_client::Error;
use war_core::{
    Command, Event, Id, Priority, State, Target, Task as Work, TaskStatus, limits,
    strategy::{Action, Dependency, Node, Objective, ObjectiveStatus, TaskDraft},
};
use war_ui::{
    Button, Type, color,
    orb::{Orb, OrbSize, orb},
};

use crate::{
    input::{self, Input, InputEvent},
    keys::{FocusFilter, NextControl, PreviousControl},
    layout_probe::LayoutProbe,
    lists::priority_word,
    look::{change, column, hint, margin},
    palette::{self, Item},
    portraits::{Face, SMALL},
    room::BAR,
    session::{Answers, Form, Scope, Session, status_word},
};

/// Below the buttons of a page.
const PAGE_END: Pixels = px(28.);
/// The buttons of a page and what is below them. The notices of the window stay above that.
pub const PAGE_FOOT: Pixels = px(56.);
/// The part of a draft beside its texts.
const CHOICES: &str = "choices";
const HEADING: &str = "New task";
/// A line on a document page.
const ROW: Pixels = px(24.);

#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    NewTask {
        objective_id: Option<Id>,
        /// A task that must finish first. More can be added on the page.
        after: Option<Id>,
    },
    FromBriefing {
        project_id: Option<Id>,
        briefing_id: Id,
        reference: Option<war_core::intel::Reference>,
    },
}

/// What is chosen besides the text. It is part of the draft.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Choices {
    objective_id: Option<Id>,
    /// Tasks that must finish first.
    after: Vec<Id>,
    priority: Priority,
    work_type: Option<String>,
    person: Option<Target>,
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
    title: Entity<Input>,
    body: Entity<Input>,
    choices: Choices,
    error: Option<SharedString>,
    sending: Option<Task<()>>,
}

impl EventEmitter<ComposeEvent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.title.focus_handle(cx)
    }
}

impl Purpose {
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

    fn choices(&self) -> Choices {
        match self {
            Self::NewTask {
                objective_id,
                after,
            } => Choices {
                objective_id: objective_id.clone(),
                after: after.iter().cloned().collect(),
                ..Choices::default()
            },
            Self::FromBriefing { .. } => Choices::default(),
        }
    }
}

impl Composer {
    pub fn new(
        purpose: Purpose,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = cx.new(|cx| Input::new(HEADING, window, cx).label("Task title"));
        let body = cx.new(|cx| {
            Input::new(
                "Describe the work, and when it is done (optional)",
                window,
                cx,
            )
            .fill_height()
            .label("Description")
        });
        for (part, input) in [("title", &title), ("body", &body)] {
            if let Some(text) = session.read(cx).draft(&purpose.draft_key(part)).cloned() {
                input.update(cx, |input, cx| input.set_text(text, cx));
            }
        }
        cx.subscribe_in(&title, window, Self::on_title).detach();
        cx.subscribe_in(&body, window, Self::on_body).detach();

        let mut this = Self {
            scope: session.read(cx).scope(),
            session,
            focus: cx.focus_handle(),
            title,
            body,
            choices: purpose.choices(),
            error: None,
            sending: None,
            purpose,
        };
        // Without a text there is no draft, only what a sent one may have left behind.
        if this.has_draft(cx)
            && let Some(kept) = this
                .session
                .read(cx)
                .draft(&this.purpose.draft_key(CHOICES))
            && let Ok(kept) = serde_json::from_str(kept)
        {
            this.choices = kept;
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
        let [title_key, body_key] = self.purpose.form();
        let key = self.purpose.draft_key(CHOICES);
        let choices = serde_json::to_string(&self.choices).unwrap_or_default();
        self.session.update(cx, |session, _| {
            session.set_draft(key, choices);
            session.set_draft(title_key, title);
            session.set_draft(body_key, body);
        });
        if self.error.take().is_some() {
            cx.notify();
        }
    }

    fn texts(&self, cx: &gpui::App) -> (String, String) {
        let title = self.title.read(cx).text().trim().to_owned();
        (title, self.body.read(cx).text().to_owned())
    }

    /// Whether closing now leaves a draft behind.
    pub fn has_draft(&self, cx: &gpui::App) -> bool {
        !self.title.read(cx).text().trim().is_empty() || !self.body.read(cx).text().is_empty()
    }

    // ------------------------------------------------------------ sending

    fn command(&self, cx: &gpui::App) -> Result<Command, SharedString> {
        let (title, body) = self.texts(cx);
        if title.is_empty() {
            return Err("A task needs a title.".into());
        }
        let state = self.session.read(cx).state();
        let Choices {
            objective_id,
            after,
            priority,
            work_type,
            person: assignee,
        } = self.choices.clone();
        if let Purpose::FromBriefing {
            briefing_id,
            reference,
            project_id,
        } = &self.purpose
        {
            // Nobody can see or change this one here, so an archived one must not be in the way.
            let usable = |id: &Id| {
                let project = state.projects.get(id);
                project.is_some_and(|p| p.archived_at.is_none())
            };
            return Ok(Command::Intel(Box::new(war_core::intel::Action::Convert(
                war_core::intel::Convert {
                    briefing_id: briefing_id.clone(),
                    reference: reference.clone(),
                    title,
                    body,
                    project_id: project_id.clone().filter(usable),
                    priority,
                    assignee,
                },
            ))));
        }
        if work_type
            .as_ref()
            .is_some_and(|kind| !self.work_types(&state).contains(kind))
        {
            return Err("Routing changed. Choose the work type again.".into());
        }
        if objective_id.is_some() || !after.is_empty() {
            // It would wait forever.
            let mut tasks = after.iter().filter_map(|id| state.tasks.get(id));
            if let Some(task) = tasks.find(|t| t.status == TaskStatus::Cancelled) {
                return Err(format!(
                    "#{} was cancelled. Remove it from what this task waits for.",
                    task.number
                )
                .into());
            }
            let depends_on = after.into_iter().map(|id| Dependency {
                on: Node::Task(id),
                optional: false,
            });
            return Ok(Command::Strategy(Box::new(Action::add_task(
                TaskDraft {
                    title,
                    body,
                    priority,
                    assignee,
                    objective_id,
                    depends_on: depends_on.collect(),
                    ..TaskDraft::default()
                },
                work_type,
            ))));
        }
        Ok(match work_type {
            Some(kind) => Command::Ops(Box::new(war_core::ops::Action::CreateTask {
                title,
                body,
                project_id: None,
                priority,
                assignee,
                work_type: Some(kind),
            })),
            None => Command::CreateTask {
                title,
                body,
                project_id: None,
                priority,
                assignee,
            },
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
        let text = cx.background_spawn(async move { read_text(path, limits::TEXT_MAX) });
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

    /// What was sent stays as it was until there is an answer.
    fn is_locked(&self, cx: &App) -> bool {
        let session = self.session.read(cx);
        self.sending.is_some() || session.unsure(&self.purpose.form()).is_some()
    }

    fn pick(&self, question: &'static str, items: Vec<Item>, cx: &mut Context<Self>) {
        if !self.is_locked(cx) {
            cx.emit(ComposeEvent::Pick(question, items));
        }
    }

    fn choose(&mut self, edit: impl FnOnce(&mut Choices), cx: &mut Context<Self>) {
        edit(&mut self.choices);
        self.changed(cx);
        cx.notify();
    }

    fn pick_people(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let state = session.state();
        let this = cx.weak_entity();
        let items = palette::people(
            session,
            &state,
            Some("Nobody yet"),
            std::slice::from_ref(&self.choices.person),
            move |target, _, cx| {
                this.update(cx, |this, cx| this.choose(|c| c.person = target, cx))
                    .ok();
            },
        );
        self.pick("Assignee", items, cx);
    }

    /// Open objectives that this person answers for. The server refuses new tasks in the others.
    fn objectives<'a>(&self, state: &'a State, cx: &App) -> Vec<&'a Objective> {
        let session = self.session.read(cx);
        let me = session.me();
        let admin = war_core::authorize(state, &me.identity_id, session.now())
            .is_ok_and(|access| access.is_admin());
        let mut open: Vec<_> = state
            .strategy
            .objectives
            .values()
            .filter(|o| !o.status.is_closed())
            .filter(|o| {
                admin
                    || o.created_by.as_target().includes(me)
                    || o.responsible.iter().any(|t| t.includes(me))
            })
            .collect();
        open.sort_by_cached_key(|o| {
            (
                o.status == ObjectiveStatus::Proposed,
                o.title.to_lowercase(),
            )
        });
        open
    }

    fn pick_objective(&mut self, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let item = |label: SharedString, id: Option<Id>| {
            let this = cx.weak_entity();
            let checked = id == self.choices.objective_id;
            Item::new(label, move |_, cx| {
                let id = id.clone();
                // A prerequisite still matters after moving the task.
                let edit = |c: &mut Choices| c.objective_id = id;
                this.update(cx, |this, cx| this.choose(edit, cx)).ok();
            })
            .checked(checked)
        };
        let mut items = vec![item("No objective".into(), None)];
        items.extend(self.objectives(&state, cx).into_iter().map(|o| {
            let proposed = o.status == ObjectiveStatus::Proposed;
            item(o.title.clone().into(), Some(o.id.clone())).detail(if proposed {
                "Proposed"
            } else {
                ""
            })
        }));
        self.pick("Which objective?", items, cx);
    }

    /// Each choice adds or removes one task. Those of the same objective come first.
    fn pick_after(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let (state, now) = (session.state(), session.now());
        let after = &self.choices.after;
        let around = |task: &Work| {
            let plan = state.strategy.plans.get(&task.id);
            plan.and_then(|plan| plan.objective_id.as_ref())
        };
        let inside = |task: &Work| around(task) == self.choices.objective_id.as_ref();
        let mut tasks: Vec<_> = state
            .tasks
            .values()
            .filter(|t| !t.status.is_closed() || after.contains(&t.id))
            .collect();
        tasks.sort_by_key(|t| (!inside(t), Reverse(t.number)));
        let this = cx.weak_entity();
        let clear = Item::new("Nothing", move |_, cx| {
            this.update(cx, |this, cx| this.choose(|c| c.after.clear(), cx))
                .ok();
        })
        .checked(after.is_empty());
        let tasks = tasks.into_iter().map(|task| {
            let (this, id) = (cx.weak_entity(), task.id.clone());
            let detail: SharedString = if inside(task) {
                status_word(task.status_at(now)).into()
            } else {
                let objective = around(task).and_then(|id| state.strategy.objectives.get(id));
                objective.map_or("No objective".into(), |o| o.title.clone().into())
            };
            Item::new(format!("#{} {}", task.number, task.title), move |_, cx| {
                let edit = |c: &mut Choices| match c.after.iter().position(|known| *known == id) {
                    Some(at) => drop(c.after.remove(at)),
                    None => c.after.push(id.clone()),
                };
                this.update(cx, |this, cx| this.choose(edit, cx)).ok();
            })
            .detail(detail)
            .checked(after.contains(&task.id))
        });
        let items = std::iter::once(clear).chain(tasks).collect();
        self.pick("Which tasks must finish first?", items, cx);
    }

    // Offer configured labels only. A mistyped or silently reset label could
    // fall through to a different routing policy.
    fn work_types(&self, state: &State) -> std::collections::BTreeSet<String> {
        state
            .ops
            .policies
            .values()
            .filter(|p| {
                self.choices
                    .person
                    .as_ref()
                    .is_none_or(|t| p.member_id == t.member_id)
            })
            .flat_map(|p| &p.rules)
            .filter(|r| {
                r.project_id.is_none()
                    || self
                        .choices
                        .objective_id
                        .as_ref()
                        .and_then(|id| state.strategy.objectives.get(id))
                        .is_some_and(|goal| goal.project_id == r.project_id)
            })
            .filter_map(|r| r.work_type.clone())
            .collect()
    }

    fn pick_work_type(&self, cx: &mut Context<Self>) {
        let types = self.work_types(&self.session.read(cx).state());
        let items = std::iter::once(None)
            .chain(types.into_iter().map(Some))
            .map(|kind| {
                let this = cx.weak_entity();
                let label = kind.clone().unwrap_or_else(|| "No work type".into());
                let checked = kind == self.choices.work_type;
                Item::new(label, move |_, cx| {
                    let kind = kind.clone();
                    this.update(cx, |this, cx| this.choose(|c| c.work_type = kind, cx))
                        .ok();
                })
                .checked(checked)
            })
            .collect();
        self.pick("Work type", items, cx);
    }

    fn pick_priority(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let items = palette::priorities(Some(self.choices.priority), move |priority, _, cx| {
            this.update(cx, |this, cx| this.choose(|c| c.priority = priority, cx))
                .ok();
        });
        self.pick("How urgent is it?", items, cx);
    }

    // ------------------------------------------------------------ drawing

    fn send_label(&self, cx: &App) -> &'static str {
        match self.session.read(cx).unsure(&self.purpose.form()) {
            Some(_) => "Retry",
            None => "Create task",
        }
    }

    /// What the text needs besides words.
    fn options(&self, state: &State, cx: &mut Context<Self>) -> Div {
        let session = self.session.read(cx);
        let Choices {
            objective_id,
            after,
            priority,
            work_type,
            person,
        } = &self.choices;
        let new = matches!(self.purpose, Purpose::NewTask { .. });
        let named = |name, face: Option<Face>, value: Stateful<Div>| {
            div()
                .flex()
                .items_center()
                .min_w_0()
                .gap(px(8.))
                .child(div().flex_none().text_color(color::FAINT).child(name))
                // The face goes before the name, and inside the focus ring.
                .child(
                    value
                        .flex_row_reverse()
                        .gap(px(6.))
                        .children(face.map(|face| face.draw(session, SMALL))),
                )
        };

        let objective: Option<SharedString> = objective_id.as_ref().map(|id| {
            let objective = state.strategy.objectives.get(id);
            objective.map_or("Unknown objective".into(), |o| o.title.clone().into())
        });
        let offered = new && (objective.is_some() || !self.objectives(state, cx).is_empty());
        let objective = offered.then(|| {
            change("objective", "Objective", objective, "None")
                .on_click(cx.listener(|this, _, _, cx| this.pick_objective(cx)))
        });
        // Nothing that was chosen is ever out of sight.
        let waits = (objective_id.is_some() || !after.is_empty()).then(|| {
            let names = after.iter().map(|id| match state.tasks.get(id) {
                Some(task) if after.len() == 1 => format!("#{} {}", task.number, task.title),
                Some(task) => format!("#{}", task.number),
                None => "Unknown task".into(),
            });
            let names = names.collect::<Vec<_>>().join(", ");
            let names = (!names.is_empty()).then(|| names.into());
            change("after", "Waits for", names, "Nothing")
                .on_click(cx.listener(|this, _, _, cx| this.pick_after(cx)))
        });
        let face = person
            .as_ref()
            .map(|target| Face::target(state, Some(target)));
        let person = person.as_ref().map(|target| session.whom(state, target));
        let person = change("person", "Assignee", person, "Nobody")
            .on_click(cx.listener(|this, _, _, cx| this.pick_people(cx)));
        let priority = change(
            "priority",
            "Priority",
            Some(priority_word(*priority).into()),
            "",
        )
        .on_click(cx.listener(|this, _, _, cx| this.pick_priority(cx)));
        let typed = new && (work_type.is_some() || !self.work_types(state).is_empty());
        let kind = typed.then(|| {
            change(
                "kind",
                "Work type",
                work_type.clone().map(Into::into),
                "Work type",
            )
            .max_w(px(120.))
            .flex_none()
            .on_click(cx.listener(|this, _, _, cx| this.pick_work_type(cx)))
        });
        // The title of the objective is what gives way.
        let line = div()
            .flex()
            .gap(px(if typed { 12. } else { 20. }))
            .children(objective.map(|value| named("Objective", None, value)))
            .child(
                named(
                    "Assignee",
                    face,
                    person.max_w(px(if typed { 120. } else { 200. })),
                )
                .flex_none(),
            )
            .child(named("Priority", None, priority).flex_none())
            .children(kind);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(self.is_locked(cx), |el| el.opacity(0.5))
            .child(line)
            .children(waits.map(|value| div().flex().child(named("Waits for", None, value))))
    }

    /// The way out and the way on, side by side.
    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let sending = self.sending.is_some();
        let leave = Button::new("cancel", "Cancel").quiet().key("esc");
        let leave = leave.on_click(cx.listener(|_, _, _, cx| cx.emit(ComposeEvent::Close)));
        let send = Button::new("send", self.send_label(cx))
            .key("⌘↵")
            .disabled(sending);
        let send = send.primary();
        let orb = sending.then(|| orb("composing", Orb::Composing, OrbSize::Inline));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .child(hint("Close, and keep the draft  esc", leave))
            .child(send.on_click(cx.listener(|this, _, _, cx| this.send(cx))))
            .children(orb)
    }
}

/// Shared canvas for creating documents from the lists, the map or a discovery.
/// The owning view keeps the draft and supplies the fields between title and body.
pub(crate) struct Page<'a> {
    pub heading: &'static str,
    pub title: &'a Entity<Input>,
    pub options: Option<Div>,
    pub body: &'a Entity<Input>,
    pub body_label: Option<&'static str>,
    pub error: Option<SharedString>,
    pub buttons: Div,
}

impl Page<'_> {
    pub fn draw(self, session: &Session, focus: &FocusHandle, window: &Window) -> Stateful<Div> {
        let error = self.error.map(|why| {
            div()
                .id("error")
                .role(gpui::Role::Alert)
                .aria_label(why.clone())
                .flex_none()
                .text_color(color::ACTION)
                .child(why)
        });
        let title = self.title.clone();
        let body = self.body.clone();
        let fields = div()
            .id("fields")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .child(
                div()
                    .layout_probe("compose-title")
                    .flex_none()
                    .type_display()
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        if !window.default_prevented() {
                            window.focus(&title.focus_handle(cx), cx);
                            window.prevent_default();
                        }
                    })
                    .child(self.title.clone()),
            )
            .children(self.options.map(|options| options.flex_none().mt(px(16.))))
            .children(self.body_label.map(|label| {
                div()
                    .flex_none()
                    .mt(px(24.))
                    .type_label()
                    .text_color(color::MUTED)
                    .child(label)
            }))
            .child(
                div()
                    .layout_probe("compose-body")
                    .flex_1()
                    .min_h(ROW * 2.)
                    .mt(px(if self.body_label.is_some() { 6. } else { 20. }))
                    .type_prose()
                    .child(self.body.clone()),
            );
        let sheet = div()
            .id("sheet")
            .layout_probe("sheet")
            .role(gpui::Role::Dialog)
            .aria_label(self.heading)
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(fields)
            .children(error.map(|error| error.mt(px(12.))))
            .child(
                self.buttons
                    .layout_probe("compose-buttons")
                    .self_start()
                    .mt(px(20.)),
            );

        // The controls in the window header remain clickable, but Tab cycles
        // within this page. Its title is always in the focus order.
        let cycle = |step: fn(&mut Window, &mut App)| {
            let focus = focus.clone();
            move |window: &mut Window, cx: &mut App| {
                step(window, cx);
                while !focus.contains_focused(window, cx) {
                    step(window, cx);
                }
            }
        };
        let next = cycle(Window::focus_next);
        let previous = cycle(Window::focus_prev);
        div()
            .id("creation-page")
            .key_context("Compose Input")
            .track_focus(focus)
            .flex()
            .flex_col()
            .bg(color::BG)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if !window.default_prevented() {
                    window.focus(&body.focus_handle(cx), cx);
                    window.prevent_default();
                }
            })
            .on_action(move |_: &NextControl, window, cx| next(window, cx))
            .on_action(move |_: &PreviousControl, window, cx| previous(window, cx))
            .on_action(|_: &FocusFilter, _, _| {})
            .child(
                column(margin(session, window))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .pt(Purpose::page_top(window.viewport_size().height))
                    .pb(PAGE_END)
                    .child(sheet),
            )
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.session.read(cx).state();
        let page = Page {
            heading: HEADING,
            title: &self.title,
            options: Some(self.options(&state, cx)),
            body: &self.body,
            body_label: None,
            error: self.error.clone(),
            buttons: self.buttons(cx),
        };
        page.draw(self.session.read(cx), &self.focus, window)
            .absolute()
            .top(BAR)
            .bottom_0()
            .left_0()
            .right_0()
            .occlude()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.drop_file(paths, cx)))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::FRAME))
            .on_action(cx.listener(|_, _: &input::Escape, _, cx| cx.emit(ComposeEvent::Close)))
            .on_action(cx.listener(|this, _: &input::Submit, window, cx| {
                if window.modifiers().platform {
                    this.send(cx)
                } else {
                    cx.propagate()
                }
            }))
    }
}

/// Limit dropped text to the same size as the corresponding create command.
fn read_text(path: PathBuf, limit: usize) -> Result<String, SharedString> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut bytes = Vec::new();
    let file = std::fs::File::open(&path);
    file.and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| SharedString::from(format!("Could not read {name}: {error}.")))?;
    if bytes.len() > limit {
        return Err(format!("{name} is longer than {} KiB.", limit / 1024).into());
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
        keys::{self, NewTask},
        room::Room,
    };

    const NEW_TASK: Purpose = Purpose::NewTask {
        objective_id: None,
        after: None,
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

    fn tasks(session: &Entity<Session>, cx: &mut VisualTestContext) -> Vec<String> {
        session.read_with(cx, |session, _| {
            session
                .state()
                .tasks
                .values()
                .map(|t| t.title.clone())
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
            // The first button begins where the text begins, and the row stays at the end of the window.
            assert_eq!(buttons.left(), page.left(), "{place}");
            assert!(buttons.right() < page.center().x, "{place}");
            assert_eq!(buttons.top(), px(height) - PAGE_FOOT, "{place}");
            assert_eq!(buttons.bottom(), px(height) - PAGE_END, "{place}");
        };
        for (width, height) in [(1180., 760.), (760., 480.)] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.dispatch_action(NewTask);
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
        cx.dispatch_action(NewTask);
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
            let key = NEW_TASK.draft_key(part);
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
        // Title, two choices, text, two buttons, and around again. There is no objective here.
        for _ in 0..6 {
            cx.simulate_keystrokes("tab");
        }
        cx.simulate_input("ed");
        let draft = |session: &Entity<Session>, cx: &mut VisualTestContext| {
            let key = NEW_TASK.draft_key("title");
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
            ("From the title", 0),
            ("From a choice", 1),
            ("From the text", 3),
            ("From a button", 4),
        ] {
            cx.dispatch_action(NewTask);
            cx.run_until_parked();
            send(cx);
            assert!(sheet(cx).is_some(), "a task needs a title");
            cx.simulate_input(name);
            (0..tabs).for_each(|_| cx.simulate_keystrokes("tab"));
            send(cx);
            assert!(sheet(cx).is_none());
            assert!(
                tasks(&session, cx).iter().any(|task| task == name),
                "{name}"
            );
        }
    }
}
