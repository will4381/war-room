//! One scrolling Settings page. Palette shortcuts jump directly to a section.

use gpui::{
    ClipboardItem, Context, Div, ElementId, Entity, FocusHandle, Focusable, FontWeight, Pixels,
    ScrollAnchor, ScrollHandle, SharedString, Stateful, Task, Window, div, prelude::*, px,
};
use war_client::{Endpoint, new_id};
use war_core::{
    ActorKind, Capability, Change, Command, Id, Identity, Invitation, Invite, Member, Millis, Role,
    State, Target, authorize,
};
use war_identity::{
    decode_identity, encode_identity, encode_invitation, recovery::MIN_PASSWORD_CHARS,
};
use war_ui::{
    Button, Icon, Type, checkbox, color, field, icon,
    orb::{Orb, OrbSize, orb},
    text_tab,
};

use crate::{
    input::{Input, InputEvent},
    layout_probe::LayoutProbe,
    look::{GLYPH, column, one_line},
    portraits::{Face, MEDIUM, SMALL},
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
    Keys,
}

impl Section {
    pub const ALL: [(Self, &str); 5] = [
        (Self::Account, "Account"),
        (Self::Preferences, "Preferences"),
        (Self::Workspace, "Workspace"),
        (Self::Members, "Members"),
        (Self::Keys, "Agents and devices"),
    ];
}

/// The one form that is open. Forms unfold below the line that they belong to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Name,
    Recovery,
    Device,
    Agent,
    Invite,
    WorkspaceName,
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
    session: Entity<Session>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    form_anchor: ScrollAnchor,
    form: Option<Form>,
    /// The button that waits for a second click.
    asked: Option<SharedString>,
    /// The latest invitation, to send to its recipient.
    invitation: Option<SharedString>,
}

impl Settings {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&session, window, |_, _, _, cx| cx.notify())
            .detach();
        let scroll = ScrollHandle::new();
        let form_anchor = ScrollAnchor::for_handle(scroll.clone());
        Self {
            session,
            focus: cx.focus_handle(),
            scroll,
            form_anchor,
            form: None,
            asked: None,
            invitation: None,
        }
    }

    pub fn turn_to(&mut self, section: Section, cx: &mut Context<Self>) {
        // The title is child zero. Opening another section preserves an unfinished form.
        self.asked = None;
        self.scroll.scroll_to_top_of_item(1 + section as usize);
        cx.notify();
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
        if session
            .state()
            .members
            .get(&session.me().member_id)
            .is_some_and(|m| m.role == Role::Admin)
        {
            self.open(Kind::Invite, window, cx);
        }
    }

    pub fn add_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.turn_to(Section::Keys, cx);
        self.open(Kind::Agent, window, cx);
    }

    fn open(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let state = session.state();
        let member = state.members.get(&session.me().member_id);
        let own_name = member.map(|m| m.name.clone()).unwrap_or_default();
        let workspace = state
            .workspace
            .as_ref()
            .map(|w| w.name.clone())
            .unwrap_or_default();
        let code = |label| (label, "warid1.ed25519.…", String::new());
        let fields = match kind {
            Kind::Name => vec![("Your name", "Name", own_name)],
            Kind::WorkspaceName => vec![("Workspace name", "Name", workspace)],
            Kind::Device => vec![
                code("Identity, from “Send this” on that device"),
                ("Device name", "For example Studio Mac", String::new()),
            ],
            Kind::Agent => vec![
                code("Identity, from war identity init --agent"),
                ("Agent name", "For example scout", String::new()),
            ],
            Kind::Invite => vec![code("Identity, from “Send this” on their device")],
            Kind::Recovery => vec![
                ("Password", "At least 12 characters", String::new()),
                ("Password again", "", String::new()),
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
        self.form = Some(Form {
            kind,
            fields,
            admin: false,
            edited: None,
            error: None,
            sending: None,
        });
        cx.notify();
        self.form_anchor.scroll_to(window, cx);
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
                self.form = None;
                window.focus(&self.focus, cx);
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
            Kind::Device => Command::AuthorizeDevice {
                member_id,
                identity: identity()?,
                label: text(1)?,
            },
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
                let endpoint = session.endpoint().map(Endpoint::to_string);
                // The demo has no server, so its invitations lead nowhere.
                #[cfg(feature = "demo")]
                let endpoint =
                    endpoint.or_else(|| session.demo().map(|_| "wss://demo.invalid".into()));
                let now = session.now();
                let signed = key.sign_invitation(Invitation {
                    id: op_id.clone(),
                    workspace_id: workspace.id.clone(),
                    workspace_name: workspace.name.clone(),
                    endpoint: endpoint.ok_or("The workspace has no server yet.")?,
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
                let ack = match result {
                    Ok(ack) => ack,
                    Err(error) => {
                        let why = this.session.read(cx).explain(&error);
                        return this.refuse(why, cx);
                    }
                };
                // Only what the server registered is worth sending to anyone.
                let invite = ack.event.changes.iter().find_map(|change| match change {
                    Change::Invite(invite) => Some(encode_invitation(&invite.signed)),
                    _ => None,
                });
                let kind = this.form.take().map(|form| form.kind);
                let said = match kind {
                    Some(Kind::Device) => "Authorized. On that device, join with the workspace ID.",
                    Some(Kind::Agent) => "Authorized. It can work in this workspace now.",
                    Some(Kind::Invite) => "Invitation created. Copy it, and send it.",
                    _ => "Saved.",
                };
                this.invitation = invite.map(Into::into).or(this.invitation.take());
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

    /// The form of this kind, if it is open.
    fn form(
        &self,
        kind: Kind,
        explanation: &'static str,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let form = self.form.as_ref().filter(|form| form.kind == kind)?;
        let label = match kind {
            Kind::Name | Kind::WorkspaceName => "Save",
            Kind::Recovery => "Save to a file",
            Kind::Device | Kind::Agent => "Authorize",
            Kind::Invite => "Create invitation",
        };
        let sending = form.sending.is_some();
        let fields = form.fields.iter().map(|(label, input)| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(div().type_label().text_color(color::MUTED).child(*label))
                .child(field().child(input.clone()))
        });
        Some(
            div()
                .id("settings-form")
                .anchor_scroll(Some(self.form_anchor.clone()))
                .pl(px(LABEL))
                .pt(px(4.))
                .pb(px(16.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(one_line("explanation", explanation).text_color(color::MUTED))
                .children(fields)
                .when(kind == Kind::Invite, |el| {
                    el.child(
                        checkbox("admin", form.admin, "Admin: can invite and remove people")
                            .ml(CHECKBOX_INSET)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.form {
                                    form.admin = !form.admin;
                                }
                                cx.notify();
                            })),
                    )
                })
                .children(form.error.clone().map(|why| {
                    div()
                        .id("error")
                        .role(gpui::Role::Alert)
                        .aria_label(why.clone())
                        .text_color(color::ACTION)
                        .child(why)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            Button::new("send", label)
                                .text()
                                .disabled(sending)
                                .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                        )
                        .child(Button::new("cancel", "Cancel").quiet().text().on_click(
                            cx.listener(|this, _, window, cx| {
                                this.form = None;
                                window.focus(&this.focus, cx);
                                cx.notify();
                            }),
                        ))
                        .when(sending, |el| {
                            el.child(orb("saving", Orb::Working, OrbSize::Inline))
                        }),
                ),
        )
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
                line("Name")
                    .child(Face::actor(me).profile(session, &name, MEDIUM).mr(px(4.)))
                    .child(value(name))
                    .child(self.open_button(Kind::Name, "Rename", cx)),
            )
            .children(self.form(Kind::Name, "Everyone in this workspace sees it.", cx))
            .child(
                line("Identity")
                    .child(value(me.identity_id.clone()))
                    .children(
                        identity.map(|code| self.copy("copy-identity", "Copy identity", code, cx)),
                    ),
            )
            .child(
                line("Recovery")
                    .child(
                        value("Your key exists only in the Keychain of this Mac")
                            .text_color(color::MUTED),
                    )
                    .child(self.open_button(Kind::Recovery, "Save recovery file", cx)),
            )
            .children(self.form(
                Kind::Recovery,
                "Keep the file and the password apart. Nobody can reset the password.",
                cx,
            ))
    }

    fn keys(&self, state: &State, cx: &Context<Self>) -> Div {
        let me = &self.session.read(cx).me().member_id;
        let mut keys: Vec<_> = state
            .identities
            .values()
            .filter(|i| i.member_id == *me && i.revoked_at.is_none())
            .collect();
        keys.sort_by_key(|i| i.created_at);
        let (agents, devices): (Vec<_>, Vec<_>) =
            keys.into_iter().partition(|i| i.kind == ActorKind::Agent);
        div()
            .child(
                line("Agents")
                    .child(
                        value("They act for you, each with its own key").text_color(color::MUTED),
                    )
                    .child(self.open_button(Kind::Agent, "Add an agent", cx)),
            )
            .children(self.form(
                Kind::Agent,
                "It can create, do and review tasks for you, but not manage people.",
                cx,
            ))
            .children(agents.into_iter().map(|key| self.key(state, key, cx)))
            .child(
                line("Devices")
                    .child(
                        value("Your Macs and terminals, each with its own key")
                            .text_color(color::MUTED),
                    )
                    .child(self.open_button(Kind::Device, "Add a device", cx)),
            )
            .children(self.form(
                Kind::Device,
                "On the other device, open War Room, choose Join, and copy its identity.",
                cx,
            ))
            .children(devices.into_iter().map(|key| self.key(state, key, cx)))
    }

    /// One device or agent.
    fn key(&self, state: &State, key: &Identity, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let agent = key.kind == ActorKind::Agent;
        let this_one = key.public.id == session.me().identity_id;
        let what = match agent {
            _ if this_one => "This Mac",
            true => "Agent",
            false => "Device",
        };
        let mut facts = vec![format!("{what} since {}", time::short(key.created_at))];
        if let Some(at) = key.expires_at {
            let word = if at > session.now() {
                "until"
            } else {
                "expired"
            };
            facts.push(format!("{word} {}", time::short(at)));
        }
        let command = Command::RevokeIdentity {
            identity_id: key.public.id.clone(),
        };
        let may = !this_one && session.check(state, command.clone()).is_ok();
        // A device is only a key of its person, so it has no face.
        let mark = if agent {
            Face::actor(&key.actor())
                .profile(session, &key.label, SMALL)
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_none()
                .justify_center()
                .w(px(SMALL))
                .child(icon(Icon::Laptop, color::MUTED).size(GLYPH))
                .into_any_element()
        };
        entry()
            .child(mark)
            .child(one_line(
                SharedString::from(format!("label-{}", key.public.id)),
                key.label.clone(),
            ))
            // Never cut: a long label gives way.
            .child(
                div()
                    .flex_grow(1.)
                    .flex_shrink_0()
                    .type_label()
                    .text_color(color::FAINT)
                    .child(facts.join(", ")),
            )
            .when(may, |el| {
                el.child(self.revoke(command, format!("{} is revoked.", key.label), "Revoke", cx))
            })
    }

    fn members(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let me = &session.me().member_id;
        let mut members: Vec<_> = state
            .members
            .values()
            .filter(|m| m.revoked_at.is_none())
            .collect();
        members.sort_by_cached_key(|m| (m.id != *me, m.name.to_lowercase()));
        let now = session.now();
        let mut invites: Vec<_> = state
            .invites
            .values()
            .filter(|i| i.is_pending(now))
            .collect();
        let usable = invites
            .iter()
            .filter(|i| signer_may_invite(state, i, now))
            .count();
        invites.sort_by_key(|i| std::cmp::Reverse(i.created_at));
        let admin = state.members.get(me).is_some_and(|m| m.role == Role::Admin);
        div()
            .child(
                line("Invitations")
                    .child(
                        value(match (admin, usable) {
                            (false, _) => "Only an admin can invite people".to_owned(),
                            (true, 0) => "None pending".to_owned(),
                            (true, n) => format!("{n} pending"),
                        })
                        .text_color(color::MUTED),
                    )
                    .when(admin, |el| {
                        el.child(self.open_button(Kind::Invite, "Invite someone", cx))
                    }),
            )
            .children(self.form(
                Kind::Invite,
                "They find their identity under Join. An invitation works once, for seven days.",
                cx,
            ))
            .children(self.invitation.clone().map(|code| {
                entry()
                    .child(value("New invitation, ready to send"))
                    .child(self.copy("copy-new", "Copy invitation", code.to_string(), cx))
            }))
            .children(
                invites
                    .into_iter()
                    .map(|invite| self.invite_row(state, invite, cx)),
            )
            .children(
                members
                    .into_iter()
                    .map(|member| self.member(state, member, cx)),
            )
    }

    fn member(&self, state: &State, member: &Member, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let mine = member.id == session.me().member_id;
        let (role, other, change) = match member.role {
            Role::Admin => ("Admin", Role::Member, "Make member"),
            Role::Member => ("Member", Role::Admin, "Make admin"),
        };
        let set_role = Command::SetMemberRole {
            member_id: member.id.clone(),
            role: other,
        };
        let remove = Command::RevokeMember {
            member_id: member.id.clone(),
        };
        let may_set = session.check(state, set_role.clone()).is_ok();
        let may_remove = !mine && session.check(state, remove.clone()).is_ok();
        let keys = state
            .identities
            .values()
            .filter(|i| i.member_id == member.id && i.revoked_at.is_none());
        let mut keys: Vec<_> = keys.filter(|_| !mine).collect();
        keys.sort_by_key(|i| (i.kind == ActorKind::Agent, i.created_at));
        let name = session.whom(state, &Target::member(&member.id));
        let who = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(Face::Person(member.id.clone()).profile(session, &name, MEDIUM))
            .child(
                one_line("name", name)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color::TEXT),
            );
        let head = line(who)
            .id(SharedString::from(member.id.clone()))
            .child(
                value(format!("{role} since {}", time::short(member.joined_at)))
                    .text_color(color::MUTED),
            )
            .when(may_set, |el| {
                el.child(
                    Button::new(SharedString::from(format!("role-{}", member.id)), change)
                        .quiet()
                        .text()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let command = set_role.clone();
                            this.session.update(cx, |session, cx| {
                                session.act(command, Some(Notice::info("Saved.")), cx)
                            });
                        })),
                )
            })
            .when(may_remove, |el| {
                let done = format!("{} no longer has access.", member.name);
                el.child(self.revoke(remove, done, "Remove", cx))
            });
        div()
            .child(head)
            .children(keys.into_iter().map(|key| self.key(state, key, cx)))
    }

    fn invite_row(&self, state: &State, invite: &Invite, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let invitation = &invite.signed.invitation;
        let command = Command::RevokeInvite {
            invite_id: invitation.id.clone(),
        };
        let may = session.check(state, command.clone()).is_ok();
        let short: String = invitation.recipient_id.chars().take(12).collect();
        let role = if invitation.role == Role::Admin {
            "Admin"
        } else {
            "Member"
        };
        let usable = signer_may_invite(state, invite, session.now());
        let (tint, fact) = if usable {
            (
                color::MUTED,
                format!("{role}, until {}", time::short(invitation.expires_at)),
            )
        } else {
            (color::ACTION, "No longer valid. Invite them again".into())
        };
        entry()
            .child(div().child(format!("{short}…")))
            .child(
                one_line(SharedString::from(format!("fact-{}", invitation.id)), fact)
                    .flex_1()
                    .type_label()
                    .text_color(if usable { color::FAINT } else { tint }),
            )
            .when(usable, |el| {
                let id = SharedString::from(format!("copy-{}", invitation.id));
                el.child(self.copy(id, "Copy", encode_invitation(&invite.signed), cx))
            })
            .when(may, |el| {
                el.child(self.revoke(command, "The invitation is revoked.".into(), "Revoke", cx))
            })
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
        let tls = session.tls().map(|tls| {
            // First, because the end of the line can be cut.
            let verified = if tls.certificate_verified {
                "Certificate verified"
            } else {
                "Certificate not verified"
            };
            format!(
                "{verified}, {}, {}, {}",
                tls.protocol, tls.key_exchange, tls.cipher_suite
            )
        });
        let server = session.endpoint().map(|e| e.authority().to_owned());
        let current = session.profile().map(|p| p.id.clone());
        let others = session.profiles().iter().map(|profile| {
            let on = Some(&profile.id) == current.as_ref();
            let (open, forget) = (profile.clone(), profile.id.clone());
            entry()
                .child(one_line(
                    SharedString::from(format!("name-{}", profile.id)),
                    profile.name.clone(),
                ))
                .child(
                    div()
                        .flex_grow(1.)
                        .flex_shrink_0()
                        .type_label()
                        .text_color(color::FAINT)
                        .when(on, |el| el.child("Open now")),
                )
                .when(!on, |el| {
                    el.child(
                        Button::new(SharedString::from(format!("open-{}", profile.id)), "Open")
                            .quiet()
                            .text()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.session
                                    .update(cx, |session, cx| session.open(open.clone(), cx));
                            })),
                    )
                })
                .child(self.risky(
                    format!("forget-{}", profile.id),
                    "Forget",
                    "Forget on this Mac",
                    move |session, cx| session.forget(&forget, cx),
                    cx,
                ))
        });
        div()
            .child(
                line("Name")
                    .child(value(workspace.name.clone()))
                    .when(may, |el| {
                        el.child(self.open_button(Kind::WorkspaceName, "Rename", cx))
                    }),
            )
            .children(self.form(Kind::WorkspaceName, "It changes for everyone.", cx))
            .child(
                line("ID")
                    .child(value(workspace.id.clone()))
                    .child(self.copy("copy-id", "Copy ID", workspace.id.clone(), cx)),
            )
            .child(line("Server").child(value(
                server.unwrap_or_else(|| "None, this is a demo".into()),
            )))
            .child(line("Connection").child(value(tls.unwrap_or_else(|| {
                // Nothing is known about it before the first one.
                let why = if session.is_online() {
                    "Not encrypted"
                } else {
                    "Not connected"
                };
                why.into()
            }))))
            .child(
                line("On this Mac")
                    .child(
                        value("Forgetting a workspace keeps your membership")
                            .text_color(color::MUTED),
                    )
                    .child(
                        Button::new("onboard", "Create or join")
                            .quiet()
                            .text()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.session.update(cx, |session, cx| session.onboard(cx));
                            })),
                    ),
            )
            .children(others)
    }

    fn app(&self, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let reduced = session.reduced_motion();
        let motion = |label: &'static str, choice: Option<bool>| {
            text_tab(label, label, reduced == choice)
                .role(gpui::Role::RadioButton)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.session
                        .update(cx, |session, cx| session.set_reduced_motion(choice, cx));
                }))
        };
        div()
            .child(
                line("Motion")
                    .child(motion("Same as macOS", None))
                    .child(motion("Reduced", Some(true)))
                    .child(motion("Full", Some(false))),
            )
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
            .child(
                line("Version")
                    .child(value(env!("CARGO_PKG_VERSION")).flex_none())
                    .children(updates::controls(cx)),
            )
    }
}

/// A pending invitation dies with the key that signed it. See docs/contract.md.
fn signer_may_invite(state: &State, invite: &Invite, now: Millis) -> bool {
    authorize(state, &invite.signed.invitation.inviter.id, now)
        .is_ok_and(|access| access.is_admin())
}

/// The width of the left column.
const LABEL: f32 = 160.;
/// Puts the square of a checkbox in line with the text around it.
const CHECKBOX_INSET: Pixels = px(-5.);

/// Use the same hairline between settings and the entries below them.
fn setting_row() -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .border_t_1()
        .border_color(color::FRAME)
}
/// One setting: its name, then its value and what can be done with it.
fn line(label: impl IntoElement) -> Div {
    setting_row().min_h(px(44.)).child(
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

/// One of several things below a setting: a device, an invitation, a workspace.
fn entry() -> Div {
    setting_row().min_h(px(38.)).pl(px(LABEL))
}

impl Focusable for Settings {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::keys::{Down, End, Home, PageDown, PageUp, Up};
        let state = self.session.read(cx).state();
        let sections = Section::ALL.map(|(section, title)| {
            let rows = match section {
                Section::Account => self.account(&state, cx),
                Section::Members => self.members(&state, cx),
                Section::Keys => self.keys(&state, cx),
                Section::Workspace => self.workspace(&state, cx),
                Section::Preferences => self.app(cx),
            };
            column(px(40.))
                .id(("section", section as usize))
                .pt(px(28.))
                .child(
                    div()
                        .layout_probe(title)
                        .id("heading")
                        .role(gpui::Role::Heading)
                        .aria_label(title)
                        .type_title()
                        .mb(px(10.))
                        .child(title),
                )
                .child(rows)
        });
        div()
            .id("settings")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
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
            .child(div().h(px(64.)))
    }
}
