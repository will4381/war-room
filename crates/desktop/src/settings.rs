//! One scrolling Settings page. Palette shortcuts jump directly to a section.

mod setup;
use setup::Setup;

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, ElementId, Entity, FocusHandle, Focusable,
    FontWeight, Pixels, ScrollHandle, SharedString, Stateful, Task, Window, div, prelude::*, px,
};
use war_client::{AgentPrompt, Endpoint, new_id};
use war_core::{
    ActorKind, Capability, Command, Id, Identity, Invitation, Invite, Member, Millis, Role, State,
    Target, authorize,
};
use war_identity::{
    decode_identity, encode_identity, encode_invitation, recovery::MIN_PASSWORD_CHARS,
};
use war_ui::{
    Button, Icon, IconButton, Type, checkbox, color, field,
    orb::{Orb, OrbSize, orb},
};

use crate::{
    input::{Input, InputEvent},
    layout_probe::LayoutProbe,
    look::{column, one_line},
    portraits::{Face, MEDIUM},
    session::{Notice, Session, sentence},
    time, updates,
};

const INVITATION_DAYS: i64 = 7;
const DAY: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Section {
    Account,
    Preferences,
    Workspace,
    Members,
    Agents,
}

impl Section {
    pub const ALL: [(Self, &str); 5] = [
        (Self::Account, "Account"),
        (Self::Preferences, "Preferences"),
        (Self::Workspace, "Workspace"),
        (Self::Members, "Members"),
        (Self::Agents, "Agents"),
    ];
}

/// A form edits a single row in place.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Name,
    Recovery,
    Agent,
    Invite,
    WorkspaceName,
}

impl Kind {
    fn section(self) -> Section {
        match self {
            Self::Name | Self::Recovery => Section::Account,
            Self::WorkspaceName => Section::Workspace,
            Self::Agent => Section::Agents,
            Self::Invite => Section::Members,
        }
    }
}

struct Form {
    kind: Kind,
    fields: Vec<(&'static str, Entity<Input>)>,
    /// The invited person becomes an admin.
    admin: bool,
    edited: Option<std::sync::Arc<()>>,
    error: Option<SharedString>,
    sending: Option<Task<()>>,
}

pub struct Settings {
    operators: Option<Entity<crate::operators::Operators>>,
    show_sound: bool,
    session: Entity<Session>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    form: Option<Form>,
    /// The button that waits for a second click.
    asked: Option<SharedString>,
    /// At most one person, agent or invitation shows its management actions.
    managing: Option<SharedString>,
    choosing_runner: bool,
    setup: Option<Setup>,
}

impl Settings {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&session, window, |_, _, _, cx| cx.notify())
            .detach();
        let scroll = ScrollHandle::new();
        Self {
            operators: None,
            show_sound: false,
            session,
            focus: cx.focus_handle(),
            scroll,
            form: None,
            asked: None,
            managing: None,
            choosing_runner: false,
            setup: None,
        }
    }

    pub fn turn_to(&mut self, section: Section, cx: &mut Context<Self>) {
        // The title is child zero. Opening another section preserves an unfinished form.
        self.asked = None;
        self.managing = None;
        self.setup = None;
        self.scroll.scroll_to_top_of_item(1 + section as usize);
        cx.notify();
    }

    // GPUI moves focus even to a control clipped by a scrolling div. Ask its
    // row to reveal itself after Tab, without pulling the page back on a wheel scroll.
    fn tab(&self, step: fn(&mut Window, &mut App), window: &mut Window, cx: &mut Context<Self>) {
        step(window, cx);
        if self.focus.contains_focused(window, cx) {
            window.dispatch_action(Box::new(RevealRow(cx.entity())), cx);
        }
    }

    fn reveal(&self, center: Pixels, cx: &mut Context<Self>) {
        let viewport = self.scroll.bounds();
        let top = viewport.top() + px(24.);
        let mut bottom = viewport.bottom() - px(24.);
        if self.session.read(cx).notice().is_some() {
            bottom -= px(64.);
        }
        let distance = center.clamp(top, bottom.max(top)) - center;
        if distance != px(0.) {
            self.scroll_by(distance, cx);
        }
    }

    fn scroll_by(&self, distance: Pixels, cx: &mut Context<Self>) {
        let offset = self.scroll.offset().y + distance;
        self.scroll.set_offset(gpui::point(
            px(0.),
            offset.clamp(-self.scroll.max_offset().y, px(0.)),
        ));
        cx.notify();
    }

    /// Opens the form that invites somebody. For everyone but an admin, the page says who can.
    pub fn invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.turn_to(Section::Members, cx);
        let session = self.session.read(cx);
        if is_admin(session, &session.state()) {
            self.open(Kind::Invite, window, cx);
        } else {
            self.session.update(cx, |session, cx| {
                session.set_notice(Some(Notice::info("Only an admin can invite people.")), cx);
            });
        }
    }

    fn open(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        self.setup = None;
        if let Some(form) = &self.form {
            if form.sending.is_some() {
                return;
            }
            if form.kind == kind {
                window.focus(&form.fields[0].1.focus_handle(cx), cx);
                return;
            }
        }
        let session = self.session.read(cx);
        let state = session.state();
        let member = state.members.get(&session.me().member_id);
        let own_name = member.map(|m| m.name.clone()).unwrap_or_default();
        let workspace = state
            .workspace
            .as_ref()
            .map(|w| w.name.clone())
            .unwrap_or_default();
        let code = ("Public identity", "Paste public identity", String::new());
        let fields = match kind {
            Kind::Name => vec![("Your name", "Name", own_name)],
            Kind::WorkspaceName => vec![("Workspace name", "Name", workspace)],
            Kind::Agent => vec![code, ("Agent name", "Agent name", String::new())],
            Kind::Invite => vec![code],
            Kind::Recovery => vec![
                ("Password", "Password (12+ chars)", String::new()),
                ("Password again", "Repeat password", String::new()),
            ],
        };
        let fields: Vec<_> = fields
            .into_iter()
            .map(|(label, placeholder, text)| {
                let input = cx.new(|cx| {
                    let input = Input::new(placeholder, window, cx).label(label);
                    if kind == Kind::Recovery {
                        input.masked()
                    } else {
                        input
                    }
                });
                input.update(cx, |input, cx| input.set_text(text, cx));
                cx.subscribe_in(&input, window, Self::on_input).detach();
                (label, input)
            })
            .collect();
        window.focus(&fields[0].1.focus_handle(cx), cx);
        self.asked = None;
        self.managing = None;
        self.form = Some(Form {
            kind,
            fields,
            admin: false,
            edited: None,
            error: None,
            sending: None,
        });
        cx.notify();
        // The field, heading and validation message belong together. In a long list
        // the form comes first, so the heading remains in view here too.
        self.scroll
            .scroll_to_top_of_item(1 + kind.section() as usize);
    }

    fn on_input(
        &mut self,
        input: &Entity<Input>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &mut self.form else { return };
        match event {
            InputEvent::Changed => {
                form.edited
                    .get_or_insert_with(|| self.session.read(cx).protect_form());
                form.error = None;
            }
            InputEvent::Submit => {
                let next = form
                    .fields
                    .iter()
                    .skip_while(|(_, f)| f != input)
                    .nth(1)
                    .map(|(_, f)| f.focus_handle(cx));
                match next {
                    Some(next) => window.focus(&next, cx),
                    None => self.send(cx),
                }
            }
            InputEvent::Escape => {
                if form.sending.is_none() {
                    self.form = None;
                    window.focus(&self.focus, cx);
                }
            }
        }
        cx.notify();
    }

    // ------------------------------------------------------------ commands

    /// Turns the form into a command. `Err` says what is missing.
    fn command(
        &self,
        form: &Form,
        op_id: &Id,
        cx: &Context<Self>,
    ) -> Result<Command, SharedString> {
        let session = self.session.read(cx);
        let text = |index: usize| {
            let (label, input) = &form.fields[index];
            let text = input.read(cx).text().trim().to_owned();
            if text.is_empty() {
                // Without where to find it.
                let name = label.split(',').next().unwrap_or(label);
                Err(SharedString::from(format!("{name} is empty.")))
            } else {
                Ok(text)
            }
        };
        let identity = || decode_identity(&text(0)?).map_err(|why| sentence(&why.to_string()));
        let member_id = session.me().member_id.clone();
        Ok(match form.kind {
            Kind::Name => Command::RenameMember {
                member_id,
                name: text(0)?,
            },
            Kind::WorkspaceName => Command::RenameWorkspace { name: text(0)? },
            Kind::Agent => Command::AuthorizeAgent {
                identity: identity()?,
                label: text(1)?,
                capabilities: Capability::all(),
                expires_at: None,
            },
            Kind::Invite => {
                let recipient = identity()?;
                let state = session.state();
                let workspace = state
                    .workspace
                    .as_ref()
                    .ok_or("The workspace is not loaded yet.")?;
                let key = session.identity().ok_or("This device has no key.")?;
                let endpoint = server(session);
                let now = session.now();
                let signed = key.sign_invitation(Invitation {
                    id: op_id.clone(),
                    workspace_id: workspace.id.clone(),
                    workspace_name: workspace.name.clone(),
                    endpoint: endpoint
                        .ok_or("The workspace has no server yet.")?
                        .to_string(),
                    inviter: key.public().clone(),
                    recipient_id: recipient.id,
                    role: if form.admin {
                        Role::Admin
                    } else {
                        Role::Member
                    },
                    issued_at: now,
                    expires_at: now + INVITATION_DAYS * DAY,
                });
                Command::CreateInvite {
                    invitation: signed.map_err(|why| sentence(&why.to_string()))?,
                }
            }
            Kind::Recovery => return Err("Choose where to keep the file.".into()),
        })
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref().filter(|form| form.sending.is_none()) else {
            return;
        };
        if form.kind == Kind::Recovery {
            return self.export(cx);
        }
        let op_id = new_id();
        let session = self.session.read(cx);
        // The server also proves the signature of an invitation. The rules here decide everything else.
        let command = self
            .command(form, &op_id, cx)
            .and_then(|command| match command {
                Command::CreateInvite { .. } => Ok(command),
                command => session.check(&session.state(), command),
            });
        let command = match command {
            Ok(command) => command,
            Err(why) => return self.refuse(why, cx),
        };
        let answer = self
            .session
            .update(cx, |session, cx| session.commit(op_id, command, cx));
        let sending = cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    let why = this.session.read(cx).explain(&error);
                    return this.refuse(why, cx);
                }
                let kind = this.form.take().map(|form| form.kind);
                let said = match kind {
                    Some(Kind::Agent) => "Agent authorized. Ask it to check its connection.",
                    Some(Kind::Invite) => "Invitation ready to copy.",
                    _ => "Saved.",
                };
                this.session.update(cx, |session, cx| {
                    session.set_notice(Some(Notice::info(said)), cx)
                });
                cx.notify();
            })
            .ok();
        });
        if let Some(form) = &mut self.form {
            (form.error, form.sending) = (None, Some(sending));
        }
        cx.notify();
    }

    fn refuse(&mut self, why: SharedString, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form {
            self.scroll
                .scroll_to_top_of_item(1 + form.kind.section() as usize);
            (form.error, form.sending) = (Some(why), None);
        }
        cx.notify();
    }

    /// Asks where to keep the recovery code, and writes it there.
    fn export(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        let [password, again] = [0, 1].map(|index| form.fields[index].1.read(cx).text().to_owned());
        if password.chars().count() < MIN_PASSWORD_CHARS {
            return self.refuse(
                format!("Use at least {MIN_PASSWORD_CHARS} characters.").into(),
                cx,
            );
        }
        if password != again {
            return self.refuse("The two passwords differ.".into(), cx);
        }
        let home = std::env::home_dir().unwrap_or_default();
        let path = cx.prompt_for_new_path(&home, Some("war-room-recovery.txt"));
        let sending = cx.spawn(async move |this, cx| {
            let chosen = path.await;
            let Ok(Ok(Some(path))) = chosen else {
                this.update(cx, |this, cx| {
                    if let Some(form) = &mut this.form {
                        form.sending = None;
                    }
                    cx.notify();
                })
                .ok();
                return;
            };
            let writing = this.update(cx, |this, cx| {
                let session = this.session.read(cx);
                session.export_recovery(password, path.clone(), cx)
            });
            let Ok(writing) = writing else { return };
            let result = writing.await;
            this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.form = None;
                    let notice = Notice::info("Recovery code saved.").action(
                        "Show in Finder",
                        move |_, cx| {
                            cx.reveal_path(&path);
                        },
                    );
                    this.session
                        .update(cx, |session, cx| session.set_notice(Some(notice), cx));
                    cx.notify();
                }
                Err(why) => this.refuse(why, cx),
            })
            .ok();
        });
        if let Some(form) = &mut self.form {
            (form.error, form.sending) = (None, Some(sending));
        }
        cx.notify();
    }

    // ------------------------------------------------------------ parts

    /// A button that asks once more, because nobody can undo what it does.
    fn risky(
        &self,
        id: String,
        label: &'static str,
        sure: &'static str,
        run: impl Fn(&mut Session, &mut Context<Session>) + 'static,
        cx: &Context<Self>,
    ) -> Button {
        let id = SharedString::from(id);
        let asked = self.asked.as_ref() == Some(&id);
        let button = Button::new(
            ElementId::from(id.clone()),
            if asked { sure } else { label },
        );
        let button = if asked {
            button.danger()
        } else {
            button.quiet()
        };
        button.text().on_click(cx.listener(move |this, _, _, cx| {
            if asked {
                this.asked = None;
                this.managing = None;
                this.session.update(cx, |session, cx| run(session, cx));
            } else {
                this.asked = Some(id.clone());
            }
            cx.notify();
        }))
    }

    fn revoke(
        &self,
        command: Command,
        done: String,
        label: &'static str,
        cx: &Context<Self>,
    ) -> Button {
        let sure = if label == "Remove" {
            "Remove for good"
        } else {
            "Revoke for good"
        };
        let id = format!("{command:?}");
        let run = move |session: &mut Session, cx: &mut Context<Session>| {
            session.act(command.clone(), Some(Notice::info(done.clone())), cx);
        };
        self.risky(id, label, sure, run, cx)
    }

    fn copy(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        text: String,
        cx: &Context<Self>,
    ) -> Button {
        Button::new(id, label)
            .quiet()
            .text()
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                this.session.update(cx, |session, cx| {
                    session.set_notice(Some(Notice::info("Copied.")), cx)
                });
            }))
    }

    fn open_button(&self, kind: Kind, label: &'static str, cx: &Context<Self>) -> Button {
        Button::new(("open", kind as usize), label)
            .quiet()
            .text()
            .on_click(cx.listener(move |this, _, window, cx| this.open(kind, window, cx)))
    }

    fn copy_prompt(
        session: &Entity<Session>,
        existing: Option<&str>,
        runner: Option<&str>,
        cx: &mut App,
    ) {
        let result = {
            let session = session.read(cx);
            let state = session.state();
            match (&state.workspace, server(session)) {
                (Some(workspace), Some(endpoint)) if session.me().is_human() => match existing {
                    Some(id)
                        if state.identities.get(id).is_some_and(|key| {
                            key.kind == ActorKind::Agent
                                && key.member_id == session.me().member_id
                                && key.is_active(session.now())
                        }) =>
                    {
                        if let Some(runner) = runner {
                            AgentPrompt::wake_command(&workspace.id, &endpoint, id, runner)
                        } else {
                            AgentPrompt::reconnect(&workspace.id, &endpoint, id)
                        }
                    }
                    Some(_) => Err("This agent is no longer active.".to_owned()),
                    None => Self::one_time_prompt(session, &workspace.id, &endpoint),
                },
                _ => Err("Open a workspace as a person to set up an agent.".to_owned()),
            }
        };
        let notice = match result {
            Ok(prompt) => {
                cx.write_to_clipboard(ClipboardItem::new_string(prompt));
                if runner.is_some() {
                    Notice::info(
                        "Command copied. Run it in a trusted repo. Ctrl-C stops listening.",
                    )
                } else if existing.is_none() {
                    Notice::info("Private prompt copied. It works once, for 10 minutes.")
                } else {
                    Notice::info("Prompt copied. Paste it into your agent’s chat.")
                }
            }
            Err(why) => Notice::error(why),
        };
        session.update(cx, |session, cx| session.set_notice(Some(notice), cx));
    }

    fn editing(&self, kind: Kind) -> bool {
        self.form.as_ref().is_some_and(|f| f.kind == kind)
    }

    /// Place controls in the same space as the value. Keep help next to the
    /// fields without taking any of the width of the actions.
    fn form(&self, kind: Kind, cx: &Context<Self>) -> Option<Div> {
        let form = self.form.as_ref().filter(|form| form.kind == kind)?;
        let (title, label) = match kind {
            Kind::Name | Kind::WorkspaceName => (Some("Name"), "Save"),
            Kind::Recovery => (Some("Recovery"), "Save file"),
            Kind::Agent => (None, "Authorize"),
            Kind::Invite => (None, "Create invitation"),
        };
        let sending = form.sending.is_some();
        let row = title.map_or_else(setting_row, line);
        let controls = row
            .id("settings-form")
            .layout_probe("settings-form")
            .children(
                form.fields
                    .iter()
                    .map(|(_, input)| field().flex_1().child(input.clone())),
            )
            .when(kind == Kind::Invite, |el| {
                el.child(
                    checkbox("admin", form.admin, "Admin")
                        .tooltip(war_ui::tooltip("Admins can invite and remove people."))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(form) = &mut this.form {
                                form.admin = !form.admin;
                            }
                            cx.notify();
                        })),
                )
            })
            .when(sending, |el| {
                el.child(orb("saving", Orb::Working, OrbSize::Inline))
            })
            .child(
                Button::new("cancel", "Cancel")
                    .quiet()
                    .text()
                    .disabled(sending)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.form = None;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("send", label)
                    .text()
                    .disabled(sending)
                    .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
            );
        let help = Self::form_help(form);
        Some(if kind == Kind::Recovery {
            // Recovery sits below Name and Identity, away from the heading.
            div().child(controls).child(div().pl(px(LABEL)).child(help))
        } else {
            div().child(help).child(controls)
        })
    }

    fn editable(&self, kind: Kind, row: Div, cx: &Context<Self>) -> AnyElement {
        self.form(kind, cx)
            .map_or_else(|| row.into_any_element(), IntoElement::into_any_element)
    }

    fn form_help(form: &Form) -> AnyElement {
        if let Some(why) = &form.error {
            return warning("error", why.clone())
                .layout_probe("settings-error")
                .into_any_element();
        }
        let help = match form.kind {
            Kind::Name => "Your name in this workspace",
            Kind::WorkspaceName => "Changes the name for everyone",
            Kind::Recovery => "Keep the file and password separate. You can’t reset this password.",
            Kind::Invite => "Use the identity from Join. The invitation lasts seven days.",
            Kind::Agent => "Can create, work, review and discuss until you revoke access.",
        };
        detail()
            .text_color(color::MUTED)
            .child(help)
            .into_any_element()
    }

    /// The heading holds the shared actions once, outside the list.
    fn heading(
        &self,
        section: Section,
        title: &'static str,
        state: &State,
        cx: &Context<Self>,
    ) -> Div {
        let session = self.session.read(cx);
        let admin = is_admin(session, state);
        let form = self.form.as_ref().filter(|f| f.kind.section() == section);
        let head = focus_row()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .mb(px(8.))
            .child(
                div()
                    .layout_probe(title)
                    .id("heading")
                    .role(gpui::Role::Heading)
                    .aria_label(title)
                    .type_title()
                    .flex_none()
                    .child(title),
            )
            .child(div().flex_1());
        if form.is_some() {
            return head;
        }
        match section {
            Section::Members if admin => head.child(self.open_button(Kind::Invite, "Invite", cx)),
            Section::Agents if self.setup.is_some() => head.child(
                Button::new("setup-close", "Cancel")
                    .quiet()
                    .text()
                    .on_click(cx.listener(|this, _, window, cx| this.collapse(window, cx))),
            ),
            Section::Agents if session.me().is_human() => head
                .child(
                    Button::new("agent-prompt", "Copy agent prompt")
                        .quiet()
                        .text()
                        .on_click(
                            cx.listener(|this, _, window, cx| this.offer_agent_prompt(window, cx)),
                        ),
                )
                .child(
                    Button::new("add-agent", "Add agent")
                        .quiet()
                        .text()
                        .on_click(cx.listener(|this, _, window, cx| this.add_agent(window, cx))),
                ),
            _ => head,
        }
    }

    fn collapse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.managing = None;
        self.asked = None;
        self.setup = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Management replaces the secondary label in just the selected row.
    fn manage(&self, id: SharedString, name: &str, cx: &Context<Self>) -> AnyElement {
        if self.managing.as_ref() == Some(&id) {
            Button::new("cancel-action", "Cancel")
                .quiet()
                .text()
                .on_click(cx.listener(|this, _, window, cx| this.collapse(window, cx)))
                .into_any_element()
        } else {
            IconButton::new("manage", Icon::MoreHorizontal, format!("Manage {name}"))
                .plain()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choosing_runner = false;
                    this.managing = Some(id.clone());
                    this.asked = None;
                    // A previous success message can cover the last row on a short screen.
                    if this.session.read(cx).notice().is_some_and(|n| !n.failed) {
                        this.session.update(cx, |s, cx| s.set_notice(None, cx));
                    }
                    window.focus(&this.focus, cx);
                    cx.notify();
                }))
                .into_any_element()
        }
    }

    // ------------------------------------------------------------ sections

    fn account(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let me = session.me();
        let name = state
            .members
            .get(&me.member_id)
            .map(|m| m.name.clone())
            .unwrap_or_default();
        let identity = session.identity().map(|key| encode_identity(key.public()));
        div()
            .child(
                self.editable(
                    Kind::Name,
                    line("Name")
                        .child(Face::actor(me).profile(session, &name, MEDIUM).mr(px(4.)))
                        .child(value(name))
                        .child(self.open_button(Kind::Name, "Rename", cx)),
                    cx,
                ),
            )
            .child(
                line("Identity")
                    .child(identifier(&me.identity_id))
                    .children(
                        identity.map(|code| self.copy("copy-identity", "Copy identity", code, cx)),
                    ),
            )
            .child(
                self.editable(
                    Kind::Recovery,
                    line("Recovery")
                        .child(value("Encrypted backup").text_color(color::MUTED))
                        .child(self.open_button(Kind::Recovery, "Save recovery file", cx)),
                    cx,
                ),
            )
    }

    fn members(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let me = &session.me().member_id;
        let mut members: Vec<_> = state
            .members
            .values()
            .filter(|m| m.revoked_at.is_none())
            .collect();
        members.sort_by_cached_key(|m| (m.id != *me, m.name.to_lowercase(), &m.id));
        let admin = is_admin(session, state);
        let may_demote = members.iter().filter(|m| m.role == Role::Admin).count() > 1;
        let mut invites: Vec<_> = state
            .invites
            .values()
            .filter(|i| admin && i.is_pending(session.now()))
            .collect();
        invites.sort_by_key(|i| std::cmp::Reverse(i.created_at));
        div()
            .children(self.form(Kind::Invite, cx))
            .children(invites.into_iter().enumerate().map(|(index, invite)| {
                self.invite_row(state, invite, cx)
                    .when(index == 0, |row| row.layout_probe("pending-invitation"))
            }))
            .children(members.into_iter().map(|member| {
                let may_manage = admin && (member.id != *me || may_demote);
                self.member(state, member, may_manage, cx)
            }))
    }

    fn member(
        &self,
        state: &State,
        member: &Member,
        may_manage: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let session = self.session.read(cx);
        let mine = member.id == session.me().member_id;
        let (role, other, change) = match member.role {
            Role::Admin => ("Admin", Role::Member, "Make member"),
            Role::Member => ("Member", Role::Admin, "Make admin"),
        };
        let id: SharedString = format!("member-{}", member.id).into();
        let name = session.whom(state, &Target::member(&member.id));
        let row = person(session, Face::Person(member.id.clone()), &name)
            .id(id.clone())
            .when(mine, |el| el.layout_probe("my-member-row"));
        let managing = may_manage && self.managing.as_ref() == Some(&id);
        row.when(!managing, |el| el.child(secondary(role, may_manage)))
            .when(managing, |el| {
                let set_role = Command::SetMemberRole {
                    member_id: member.id.clone(),
                    role: other,
                };
                el.when(self.asked.is_none(), |el| {
                    el.child(Button::new("role", change).text().on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.collapse(window, cx);
                            this.session.update(cx, |session, cx| {
                                session.act(
                                    set_role.clone(),
                                    Some(Notice::info("Role changed.")),
                                    cx,
                                )
                            });
                        },
                    )))
                })
                .when(!mine, |el| {
                    let remove = Command::RevokeMember {
                        member_id: member.id.clone(),
                    };
                    el.child(self.revoke(
                        remove,
                        format!("{} no longer has access.", member.name),
                        "Remove",
                        cx,
                    ))
                })
            })
            .when(may_manage, |el| el.child(self.manage(id, &member.name, cx)))
    }

    fn agents(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let me = &session.me().member_id;
        let mut agents: Vec<_> = state
            .identities
            .values()
            .filter(|key| {
                key.kind == ActorKind::Agent
                    && key.revoked_at.is_none()
                    && state
                        .members
                        .get(&key.member_id)
                        .is_some_and(|m| m.revoked_at.is_none())
            })
            .collect();
        agents.sort_by_cached_key(|key| {
            (
                key.member_id != *me,
                key.label.to_lowercase(),
                &key.public.id,
            )
        });
        div()
            .children(self.setup_rows(state, cx))
            .children(self.form(Kind::Agent, cx))
            .when(
                agents.is_empty() && self.setup.is_none() && !self.editing(Kind::Agent),
                |el| {
                    el.child(
                        setting_row()
                            .text_color(color::MUTED)
                            .child("No agents yet"),
                    )
                },
            )
            .children(agents.into_iter().enumerate().map(|(index, key)| {
                self.agent(state, key, cx)
                    .when(index == 0, |row| row.layout_probe("first-agent-row"))
            }))
    }

    fn agent(&self, state: &State, key: &Identity, cx: &Context<Self>) -> Stateful<Div> {
        let session = self.session.read(cx);
        let id: SharedString = format!("agent-{}", key.public.id).into();
        let mine = key.member_id == session.me().member_id;
        let expired = key.expires_at.is_some_and(|at| at <= session.now());
        let may_manage = session.me().is_human() && (mine || is_admin(session, state));
        let managing = may_manage && self.managing.as_ref() == Some(&id);
        let owner = if mine {
            "You".to_owned()
        } else {
            state.members[&key.member_id].name.clone()
        };
        let owner_label = if expired {
            format!("Expired · {owner}")
        } else if mine {
            "For you".to_owned()
        } else {
            format!("For {owner}")
        };
        person(session, Face::Agent(key.public.id.clone()), &key.label)
            .id(id.clone())
            .when(!managing, |el| el.child(secondary(owner_label, may_manage)))
            .when(managing, |el| {
                let command = Command::RevokeIdentity {
                    identity_id: key.public.id.clone(),
                };
                if self.choosing_runner && mine && !expired {
                    return el.child(secondary("Copy wake command", true)).children(
                        [
                            ("codex", "Codex"),
                            ("claude", "Claude"),
                            ("gemini", "Gemini"),
                        ]
                        .into_iter()
                        .map(|(runner, label)| {
                            let fingerprint = key.public.id.clone();
                            Button::new(runner, label)
                                .quiet()
                                .text()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    Self::copy_prompt(
                                        &this.session,
                                        Some(&fingerprint),
                                        Some(runner),
                                        cx,
                                    );
                                    this.collapse(window, cx);
                                }))
                        }),
                    );
                }
                el.child(secondary(agent_access(key, expired), true).type_label())
                    .when(mine && !expired && self.asked.is_none(), |el| {
                        let fingerprint = key.public.id.clone();
                        el.child(
                            Button::new("reconnect", "Copy prompt")
                                .aria_label("Copy reconnect prompt")
                                .quiet()
                                .text()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    Self::copy_prompt(&this.session, Some(&fingerprint), None, cx);
                                })),
                        )
                        .child(
                            Button::new("wake", "Auto-wake…")
                                .quiet()
                                .text()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choosing_runner = true;
                                    window.focus(&this.focus, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(self.revoke(
                        command,
                        format!("{} no longer has access.", key.label),
                        "Revoke",
                        cx,
                    ))
            })
            .when(may_manage, |el| {
                el.child(self.manage(id, &format!("{} ({owner})", key.label), cx))
            })
    }

    fn invite_row(&self, state: &State, invite: &Invite, cx: &Context<Self>) -> Stateful<Div> {
        let session = self.session.read(cx);
        let invitation = &invite.signed.invitation;
        let short: String = invitation.recipient_id.chars().take(12).collect();
        let role = if invitation.role == Role::Admin {
            "Admin"
        } else {
            "Member"
        };
        let usable = signer_may_invite(state, invite, session.now());
        let id: SharedString = format!("invite-{}", invitation.id).into();
        let managing = self.managing.as_ref() == Some(&id);
        let (tint, fact) = if usable {
            (
                color::MUTED,
                format!(
                    "{role} invitation · Expires {}",
                    time::short(invitation.expires_at)
                ),
            )
        } else {
            (color::ACTION, "Invalid invitation · Invite again".into())
        };
        setting_row()
            .id(id.clone())
            .child(one_line("recipient", format!("{short}…")).flex_none())
            .child(one_line("expires", fact).flex_1().text_color(tint))
            .when(usable && !managing, |el| {
                el.child(self.copy(
                    "copy",
                    "Copy invitation",
                    encode_invitation(&invite.signed),
                    cx,
                ))
            })
            .when(managing, |el| {
                let command = Command::RevokeInvite {
                    invite_id: invitation.id.clone(),
                };
                el.child(self.revoke(command, "Invitation revoked.".into(), "Revoke", cx))
            })
            .child(self.manage(id, &format!("invitation for {short}"), cx))
    }

    fn workspace(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let Some(workspace) = &state.workspace else {
            return div();
        };
        let rename = Command::RenameWorkspace {
            name: workspace.name.clone(),
        };
        let may = session.check(state, rename).is_ok();
        let server = session.endpoint().map(|e| e.authority().to_owned());
        div()
            .child(
                self.editable(
                    Kind::WorkspaceName,
                    line("Name")
                        .child(value(workspace.name.clone()))
                        .when(may, |el| {
                            el.child(self.open_button(Kind::WorkspaceName, "Rename", cx))
                        }),
                    cx,
                ),
            )
            .child(line("ID").child(identifier(&workspace.id)).child(self.copy(
                "copy-id",
                "Copy ID",
                workspace.id.clone(),
                cx,
            )))
            .when_some(server, |el, server| {
                el.child(line("Server").child(value(server)))
            })
            .child(line("Connection").child(connection(session)))
    }

    // Only open the local service monitor when the owner asks for it. Keep the
    // disclosure a direct child of the scroll view so it stays in reach even
    // when a workspace has more agents than fit on one screen.
    fn toggle_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(operators) = &self.operators {
            // The panel owns the completion handler for an in-flight service change.
            if operators.read(cx).configuring() {
                return;
            }
            self.operators = None;
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        let session = self.session.clone();
        let operators = cx.new(|cx| crate::operators::Operators::new(session.clone(), window, cx));
        operators.update(cx, |operators, cx| operators.settings(cx));
        cx.observe(&operators, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&operators, |this, _, event, cx| {
            if let crate::operators::OperatorEvent::OpenTask(task) = event {
                this.session.update(cx, |_, cx| {
                    cx.emit(crate::session::SessionEvent::Show(task.clone()))
                });
            }
        })
        .detach();
        self.operators = Some(operators);
        self.scroll.scroll_to_top_of_item(1 + Section::ALL.len());
        cx.notify();
    }

    fn automation(&self, cx: &Context<Self>) -> Div {
        let label = if self.operators.is_some() {
            "Hide controls"
        } else {
            "Configure"
        };
        column(px(40.))
            .child(
                line("Automation")
                    .layout_probe("settings-automation")
                    .child(value("Background agents and routing"))
                    .child(
                        Button::new("automation", label)
                            .quiet()
                            .text()
                            .disabled(
                                self.operators
                                    .as_ref()
                                    .is_some_and(|o| o.read(cx).configuring()),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_automation(window, cx)
                            })),
                    ),
            )
            .children(self.operators.clone())
    }

    fn app(&self, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        div()
            .child(
                line("Menu bar").child(
                    checkbox(
                        "menu-bar",
                        session.prefs.menu_bar,
                        "Show what is waiting for you",
                    )
                    .ml(CHECKBOX_INSET)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.session.update(cx, |session, cx| {
                            session.edit_prefs(|prefs| prefs.menu_bar = !prefs.menu_bar, cx);
                        });
                    })),
                ),
            )
            .child(crate::audio::controls(
                &session.prefs.audio,
                self.show_sound,
                Button::new(
                    "sound-options",
                    if self.show_sound {
                        "Hide options"
                    } else {
                        "Customize"
                    },
                )
                .quiet()
                .text()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_sound = !this.show_sound;
                    if this.show_sound {
                        this.scroll
                            .scroll_to_top_of_item(1 + Section::Preferences as usize);
                    }
                    cx.notify();
                })),
                cx.listener(|this, settings: &crate::audio::AudioSettings, _, cx| {
                    this.show_sound &= !settings.muted;
                    this.session
                        .update(cx, |s, cx| s.edit_prefs(|p| p.audio = settings.clone(), cx));
                }),
            ))
            .child(
                line("Version")
                    .child(value(env!("CARGO_PKG_VERSION")).flex_none())
                    .children(updates::controls(cx)),
            )
    }
}

fn server(session: &Session) -> Option<Endpoint> {
    // The demo runs offline. Its invitations and prompts must never lead to a real service.
    #[cfg(feature = "demo")]
    if session.demo().is_some() {
        return Endpoint::parse("wss://demo.invalid").ok();
    }
    session.endpoint().cloned()
}

fn is_admin(session: &Session, state: &State) -> bool {
    let me = session.me();
    me.is_human()
        && state
            .members
            .get(&me.member_id)
            .is_some_and(|member| member.role == Role::Admin && member.revoked_at.is_none())
}

/// A pending invitation dies with the key that signed it. See docs/contract.md.
fn signer_may_invite(state: &State, invite: &Invite, now: Millis) -> bool {
    authorize(state, &invite.signed.invitation.inviter.id, now)
        .is_ok_and(|access| access.is_admin())
}

/// The width of the left column.
pub(crate) const LABEL: f32 = 160.;
/// Puts the square of a checkbox in line with the text around it.
pub(crate) const CHECKBOX_INSET: Pixels = px(-5.);

#[derive(Debug, Clone, PartialEq, gpui::Action)]
#[action(namespace = settings, no_json)]
struct RevealRow(Entity<Settings>);

/// A row can live inside a section or an expanded editor, several levels
/// below the scroll handle. Use the actual on-screen position of its children.
pub(crate) fn focus_row() -> Div {
    let center = Rc::new(Cell::new(None));
    let measured = center.clone();
    div()
        .on_children_prepainted(move |bounds, _, _| {
            measured.set(bounds.first().map(|b| b.center().y));
        })
        .on_action(move |reveal: &RevealRow, _, cx| {
            if let Some(y) = center.get() {
                reveal.0.update(cx, |page, cx| page.reveal(y, cx));
            }
        })
}

/// Use the same hairline between settings and the entries below them.
pub(crate) fn setting_row() -> Div {
    focus_row()
        .w_full()
        .min_w_0()
        .h(px(44.))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .border_t_1()
        .border_color(color::FRAME)
}
/// One setting: its name, then its value and what can be done with it.
pub(crate) fn line(label: impl IntoElement) -> Div {
    setting_row().child(
        div()
            .w(px(LABEL - 6.))
            .flex_none()
            .text_color(color::MUTED)
            .child(label),
    )
}

fn value(text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    one_line(text.clone(), text).flex_1()
}

fn detail() -> Div {
    div().w_full().min_w_0().pb(px(10.)).type_label()
}

pub(crate) fn warning(id: &'static str, why: impl Into<SharedString>) -> Stateful<Div> {
    let why = why.into();
    detail()
        .id(id)
        .role(gpui::Role::Alert)
        .aria_label(why.clone())
        .text_color(color::ACTION)
        .child(why)
}

/// Identify the key or workspace at a glance. Hover and assistive
/// technology still expose the complete identifier, as do the copy actions.
fn identifier(id: &str) -> Stateful<Div> {
    if id.len() <= 22 || !id.is_ascii() {
        return value(id.to_owned());
    }
    summary(
        "identifier",
        format!("{}…{}", &id[..8], &id[id.len() - 8..]),
        id.to_owned(),
    )
}

fn connection(session: &Session) -> Stateful<Div> {
    #[cfg(feature = "demo")]
    if session.demo().is_some() {
        return value("Demo workspace");
    }
    // A disconnected client may still have a report for its last connection.
    if !session.is_online() {
        return value("Not connected");
    }
    let Some(tls) = session.tls() else {
        return value("Not encrypted");
    };
    let verified = if tls.certificate_verified {
        "Certificate verified"
    } else {
        "Certificate not verified"
    };
    let shown = format!("{verified} · {}", tls.protocol);
    let full = format!("{shown} · {} · {}", tls.key_exchange, tls.cipher_suite);
    summary("transport", shown, full)
}

fn summary(id: &'static str, shown: String, full: String) -> Stateful<Div> {
    div()
        .id(id)
        .role(gpui::Role::Label)
        .aria_value(full.clone())
        .flex_1()
        .min_w_0()
        .truncate()
        .child(shown)
        .tooltip(war_ui::tooltip(full))
}

fn person(session: &Session, face: Face, name: &str) -> Div {
    setting_row()
        .child(face.profile(session, name, MEDIUM).mr(px(4.)))
        .child(
            one_line("name", name.to_owned())
                .flex_1()
                .min_w(px(68.))
                .font_weight(FontWeight::MEDIUM),
        )
}

fn secondary(label: impl Into<SharedString>, has_actions: bool) -> Stateful<Div> {
    one_line("secondary", label)
        .max_w(gpui::relative(0.42))
        .text_color(color::MUTED)
        .when(!has_actions, |el| el.mr(px(34.)))
}

// Keep the normal row focused on who owns the agent. Show the grant when inspecting it.
fn agent_access(key: &Identity, expired: bool) -> String {
    if expired {
        return "Expired".into();
    }
    let mut access = if key.capabilities == Capability::all() {
        "All agent permissions".to_owned()
    } else if key.capabilities.is_empty() {
        "Read only".to_owned()
    } else {
        key.capabilities
            .iter()
            .map(|c| match c {
                Capability::Create => "Create",
                Capability::Work => "Work",
                Capability::Review => "Review",
                Capability::Discuss => "Discuss",
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(at) = key.expires_at {
        access.push_str(&format!(" · until {}", time::short(at)));
    }
    access
}

impl Focusable for Settings {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::keys::{Down, End, Home, NextControl, PageDown, PageUp, PreviousControl, Up};
        let state = self.session.read(cx).state();
        let sections = Section::ALL.map(|(section, title)| {
            let rows = match section {
                Section::Account => self.account(&state, cx),
                Section::Members => self.members(&state, cx),
                Section::Agents => self.agents(&state, cx),
                Section::Workspace => self.workspace(&state, cx),
                Section::Preferences => self.app(cx),
            };
            column(px(40.))
                .id(("section", section as usize))
                .pt(px(28.))
                .child(self.heading(section, title, &state, cx))
                .child(rows)
        });
        div()
            .id("settings")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_action(cx.listener(|this, _: &NextControl, window, cx| {
                this.tab(Window::focus_next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &PreviousControl, window, cx| {
                this.tab(Window::focus_prev, window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::keys::Back, window, cx| {
                if this.managing.is_some() || this.setup.is_some() {
                    this.collapse(window, cx);
                } else if let Some(form) = &this.form {
                    if form.sending.is_none() {
                        this.form = None;
                        this.collapse(window, cx);
                    }
                } else if this.operators.is_some() {
                    this.toggle_automation(window, cx);
                } else if this.show_sound {
                    this.show_sound = false;
                    window.focus(&this.focus, cx);
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.scroll_by(px(44.), cx)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.scroll_by(px(-44.), cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                this.scroll_by(this.scroll.bounds().size.height * 0.9, cx)
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                this.scroll_by(this.scroll.bounds().size.height * -0.9, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Home, _, cx| this.scroll_by(this.scroll.max_offset().y, cx)),
            )
            .on_action(
                cx.listener(|this, _: &End, _, cx| this.scroll_by(-this.scroll.max_offset().y, cx)),
            )
            .child(
                column(px(40.)).pt(px(26.)).child(
                    div()
                        .id("title")
                        .role(gpui::Role::Heading)
                        .aria_label("Settings")
                        .type_display()
                        .child("Settings"),
                ),
            )
            .children(sections)
            .child(self.automation(cx))
            .child(div().h(px(88.)))
    }
}
