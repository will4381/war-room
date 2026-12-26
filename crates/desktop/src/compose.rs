//! Creation pages for new tasks and projects. They keep drafts until the server confirms the create.

use std::{io::Read as _, path::PathBuf, sync::Arc};

use gpui::{
    App, Context, Div, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, MouseButton,
    Pixels, SharedString, Stateful, Task, Window, div, prelude::*, px,
};
use war_client::Error;
use war_core::{Command, Event, Id, Priority, State, Target, limits};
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
    session::{Answers, Form, Scope, Session},
};

/// Below the buttons of a page.
const PAGE_END: Pixels = px(28.);
/// The buttons of a page and what is below them. The notices of the window stay above that.
pub const PAGE_FOOT: Pixels = px(56.);
/// A line on a document page.
const ROW: Pixels = px(24.);

#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    NewTask {
        project_id: Option<Id>,
    },
    FromBriefing {
        project_id: Option<Id>,
        briefing_id: Id,
        reference: Option<war_core::intel::Reference>,
    },
    NewProject,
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
    project_id: Option<Id>,
    priority: Priority,
    work_type: Option<String>,
    person: Option<Target>,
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
    fn is_project(&self) -> bool {
        matches!(self, Self::NewProject)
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

    fn heading(&self) -> &'static str {
        match self {
            Self::NewTask { .. } | Self::FromBriefing { .. } => "New task",
            Self::NewProject => "New project",
        }
    }
    fn body_limit(&self) -> usize {
        if self.is_project() {
            limits::DESCRIPTION_MAX
        } else {
            limits::TEXT_MAX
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
        let (label, description, project_id) = match &purpose {
            Purpose::NewProject => ("Project name", "What is it for? (optional)", None),
            Purpose::NewTask { project_id } | Purpose::FromBriefing { project_id, .. } => (
                "Task title",
                "Describe the work, and when it is done (optional)",
                project_id.clone(),
            ),
        };
        let title = cx.new(|cx| Input::new(purpose.heading(), window, cx).label(label));
        let body = cx.new(|cx| {
            Input::new(description, window, cx)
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
            project_id,
            priority: Priority::Normal,
            work_type: None,
            person: None,
            error: None,
            sending: None,
            purpose,
        };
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
        self.session.update(cx, |session, _| {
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
            return Err(if self.purpose.is_project() {
                "A project needs a name."
            } else {
                "A task needs a title."
            }
            .into());
        }
        Ok(match &self.purpose {
            Purpose::NewTask { .. } if self.work_type.is_some() => {
                let state = self.session.read(cx).state();
                if !self
                    .work_types(&state)
                    .contains(self.work_type.as_ref().unwrap())
                {
                    return Err("Routing changed. Choose the work type again.".into());
                }
                Command::Ops(Box::new(war_core::ops::Action::CreateTask {
                    title,
                    body,
                    project_id: self.project_id.clone(),
                    priority: self.priority,
                    assignee: self.person.clone(),
                    work_type: self.work_type.clone(),
                }))
            }
            Purpose::NewTask { .. } => Command::CreateTask {
                title,
                body,
                project_id: self.project_id.clone(),
                priority: self.priority,
                assignee: self.person.clone(),
            },
            Purpose::FromBriefing {
                briefing_id,
                reference,
                ..
            } => Command::Intel(Box::new(war_core::intel::Action::Convert(
                war_core::intel::Convert {
                    briefing_id: briefing_id.clone(),
                    reference: reference.clone(),
                    title,
                    body,
                    project_id: self.project_id.clone(),
                    priority: self.priority,
                    assignee: self.person.clone(),
                },
            ))),
            Purpose::NewProject => Command::CreateProject {
                name: title,
                description: body,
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
        let limit = self.purpose.body_limit();
        let text = cx.background_spawn(async move { read_text(path, limit) });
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
        let session = self.session.read(cx);
        let state = session.state();
        let this = cx.weak_entity();
        let items = palette::people(
            session,
            &state,
            Some("Nobody yet"),
            std::slice::from_ref(&self.person),
            move |target, _, cx| {
                this.update(cx, |this, cx| {
                    this.person = target;
                    this.error = None;
                    cx.notify();
                })
                .ok();
            },
        );
        cx.emit(ComposeEvent::Pick("Assignee", items));
    }

    // Offer configured labels only. A mistyped or silently reset label could
    // fall through to a different routing policy.
    fn work_types(&self, state: &State) -> std::collections::BTreeSet<String> {
        state
            .ops
            .policies
            .values()
            .filter(|p| {
                self.person
                    .as_ref()
                    .is_none_or(|t| p.member_id == t.member_id)
            })
            .flat_map(|p| &p.rules)
            .filter(|r| r.project_id.is_none() || r.project_id == self.project_id)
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
                let checked = kind == self.work_type;
                Item::new(label, move |_, cx| {
                    this.update(cx, |form, cx| {
                        form.work_type = kind.clone();
                        form.error = None;
                        cx.notify();
                    })
                    .ok();
                })
                .checked(checked)
            })
            .collect();
        cx.emit(ComposeEvent::Pick("Work type", items));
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

    fn send_label(&self, cx: &App) -> &'static str {
        let session = self.session.read(cx);
        match &self.purpose {
            purpose if session.unsure(&purpose.form()).is_some() => "Retry",
            Purpose::NewTask { .. } | Purpose::FromBriefing { .. } => "Create task",
            Purpose::NewProject => "Create project",
        }
    }

    /// What the text needs besides words.
    fn options(&self, state: &State, cx: &mut Context<Self>) -> Option<Div> {
        let session = self.session.read(cx);
        if self.purpose.is_project() {
            return None;
        }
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
        let typed = matches!(self.purpose, Purpose::NewTask { .. })
            && (self.work_type.is_some() || !self.work_types(state).is_empty());
        // One line. The name of a project is what gives way.
        Some(
            div()
                .flex()
                .gap(px(if typed { 12. } else { 20. }))
                .child(named("Project", None, project))
                .child(
                    named(
                        "Assignee",
                        face,
                        person.max_w(px(if typed { 120. } else { 200. })),
                    )
                    .flex_none(),
                )
                .child(named("Priority", None, priority).flex_none())
                .when(typed, |el| {
                    el.child(
                        change(
                            "kind",
                            "Work type",
                            self.work_type.clone().map(Into::into),
                            "Work type",
                        )
                        .max_w(px(120.))
                        .flex_none()
                        .on_click(cx.listener(|this, _, _, cx| this.pick_work_type(cx))),
                    )
                }),
        )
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
            heading: self.purpose.heading(),
            title: &self.title,
            options: self.options(&state, cx),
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
            // The first button begins where the text begins, and the row stays at the end of the window.
            assert_eq!(buttons.left(), page.left(), "{place}");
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
}
