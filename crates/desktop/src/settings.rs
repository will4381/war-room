//! Settings: who you are, who else is here, the workspace, and this app. One flat sheet of lines per page.

use gpui::{
    ClipboardItem, Context, Div, ElementId, Entity, Focusable, FontWeight, SharedString, Task, Window, div, prelude::*,
    px,
};
use war_client::{Endpoint, new_id};
use war_core::{
    ActorKind, Capability, Change, Command, Id, Identity, Invitation, Invite, Member, Millis, Role, State, Target,
    authorize,
};
use war_identity::{decode_identity, encode_identity, encode_invitation, recovery::MIN_PASSWORD_CHARS};
use war_protocol::PresenceStatus;
use war_ui::{Button, Icon, IconButton, Presence, Type, checkbox, color, field, icon, loader, separator, tab};

use crate::{
    input::{Input, InputEvent},
    keys::Back,
    look::{GLYPH, ICON_INSET, QUIET_INSET, TAB_INSET, avatar},
    room::dispatch,
    session::{Notice, Session, sentence},
    time,
};

const INVITATION_DAYS: i64 = 7;
const DAY: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Page {
    You,
    People,
    Workspace,
    App,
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
    error: Option<SharedString>,
    sending: Option<Task<()>>,
}

pub struct Settings {
    session: Entity<Session>,
    page: Page,
    form: Option<Form>,
    /// The button that waits for a second click.
    asked: Option<SharedString>,
    /// The latest invitation, to send to its recipient.
    invitation: Option<SharedString>,
}

impl Settings {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&session, window, |_, _, _, cx| cx.notify()).detach();
        Self { session, page: Page::You, form: None, asked: None, invitation: None }
    }

    /// Opens the form that invites somebody.
    pub fn invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::People;
        self.open(Kind::Invite, window, cx);
    }

    fn open(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let state = session.state();
        let member = state.members.get(&session.me().member_id);
        let own_name = member.map(|m| m.name.clone()).unwrap_or_default();
        let workspace = state.workspace.as_ref().map(|w| w.name.clone()).unwrap_or_default();
        let code = ("Identity, from “Send this” on their device", "warid1.ed25519.…", String::new());
        let fields = match kind {
            Kind::Name => vec![("Your name", "Name", own_name)],
            Kind::WorkspaceName => vec![("Name of the workspace", "Name", workspace)],
            Kind::Device => vec![code, ("Name of the device", "For example Studio Mac", String::new())],
            Kind::Agent => vec![
                ("Identity, from war identity init --agent", "warid1.ed25519.…", String::new()),
                ("Name of the agent", "For example scout", String::new()),
            ],
            Kind::Invite => vec![code],
            Kind::Recovery => vec![("Password", "At least 12 characters", String::new()), ("Again", "", String::new())],
        };
        let fields: Vec<_> = fields
            .into_iter()
            .map(|(label, placeholder, text)| {
                let input = cx.new(|cx| {
                    let input = Input::new(placeholder, window, cx).label(label);
                    if kind == Kind::Recovery { input.masked() } else { input }
                });
                input.update(cx, |input, cx| input.set_text(text, cx));
                cx.subscribe_in(&input, window, Self::on_input).detach();
                (label, input)
            })
            .collect();
        window.focus(&fields[0].1.focus_handle(cx), cx);
        self.asked = None;
        self.form = Some(Form { kind, fields, admin: false, error: None, sending: None });
        cx.notify();
    }

    fn on_input(&mut self, input: &Entity<Input>, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        match event {
            InputEvent::Changed => form.error = None,
            InputEvent::Submit => {
                let next = form.fields.iter().skip_while(|(_, f)| f != input).nth(1).map(|(_, f)| f.focus_handle(cx));
                match next {
                    Some(next) => window.focus(&next, cx),
                    None => self.send(cx),
                }
            }
            InputEvent::Escape => self.form = None,
        }
        cx.notify();
    }

    // ------------------------------------------------------------ commands

    /// Turns the form into a command. `Err` says what is missing.
    fn command(&self, form: &Form, op_id: &Id, cx: &Context<Self>) -> Result<Command, SharedString> {
        let session = self.session.read(cx);
        let text = |index: usize| {
            let (label, input) = &form.fields[index];
            let text = input.read(cx).text().trim().to_owned();
            if text.is_empty() { Err(SharedString::from(format!("{label} is empty."))) } else { Ok(text) }
        };
        let identity = || decode_identity(&text(0)?).map_err(|why| sentence(&why.to_string()));
        let member_id = session.me().member_id.clone();
        Ok(match form.kind {
            Kind::Name => Command::RenameMember { member_id, name: text(0)? },
            Kind::WorkspaceName => Command::RenameWorkspace { name: text(0)? },
            Kind::Device => Command::AuthorizeDevice { member_id, identity: identity()?, label: text(1)? },
            Kind::Agent => Command::AuthorizeAgent {
                identity: identity()?,
                label: text(1)?,
                capabilities: Capability::all(),
                expires_at: None,
            },
            Kind::Invite => {
                let recipient = identity()?;
                let state = session.state();
                let workspace = state.workspace.as_ref().ok_or("The workspace is not loaded yet.")?;
                let key = session.identity().ok_or("This device has no key.")?;
                let now = session.now();
                let signed = key.sign_invitation(Invitation {
                    id: op_id.clone(),
                    workspace_id: workspace.id.clone(),
                    workspace_name: workspace.name.clone(),
                    endpoint: session.endpoint().map(Endpoint::to_string).unwrap_or_default(),
                    inviter: key.public().clone(),
                    recipient_id: recipient.id,
                    role: if form.admin { Role::Admin } else { Role::Member },
                    issued_at: now,
                    expires_at: now + INVITATION_DAYS * DAY,
                });
                Command::CreateInvite { invitation: signed.map_err(|why| sentence(&why.to_string()))? }
            }
            Kind::Recovery => return Err("Choose where to keep the file.".into()),
        })
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref().filter(|form| form.sending.is_none()) else { return };
        if form.kind == Kind::Recovery {
            return self.export(cx);
        }
        let op_id = new_id();
        let session = self.session.read(cx);
        // The server also proves the signature of an invitation. The rules here decide everything else.
        let command = self.command(form, &op_id, cx).and_then(|command| match command {
            Command::CreateInvite { .. } => Ok(command),
            command => session.check(&session.state(), command),
        });
        let command = match command {
            Ok(command) => command,
            Err(why) => return self.refuse(why, cx),
        };
        let answer = self.session.update(cx, |session, cx| session.commit(op_id, command, cx));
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
                    Some(Kind::Device) => "Authorized. On that device choose Join and enter the workspace ID.",
                    Some(Kind::Agent) => "Authorized. It can work in this workspace now.",
                    Some(Kind::Invite) => "Invitation created. Copy it, and send it.",
                    _ => "Saved.",
                };
                this.invitation = invite.map(Into::into).or(this.invitation.take());
                this.session.update(cx, |session, cx| session.set_notice(Some(Notice::info(said)), cx));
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
            return self.refuse(format!("Use at least {MIN_PASSWORD_CHARS} characters.").into(), cx);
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
                    let notice = Notice::info("Recovery code saved.").action("Show in Finder", move |_, cx| {
                        cx.reveal_path(&path);
                    });
                    this.session.update(cx, |session, cx| session.set_notice(Some(notice), cx));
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
        let button = Button::new(ElementId::from(id.clone()), if asked { sure } else { label });
        let button = if asked { button.danger() } else { button.quiet() };
        button.on_click(cx.listener(move |this, _, _, cx| {
            if asked {
                this.asked = None;
                this.session.update(cx, |session, cx| run(session, cx));
            } else {
                this.asked = Some(id.clone());
            }
            cx.notify();
        }))
    }

    fn revoke(&self, command: Command, done: String, label: &'static str, cx: &Context<Self>) -> Button {
        let sure = if label == "Remove" { "Remove for good" } else { "Revoke for good" };
        let id = format!("{command:?}");
        let run = move |session: &mut Session, cx: &mut Context<Session>| {
            session.act(command.clone(), Some(Notice::info(done.clone())), cx);
        };
        self.risky(id, label, sure, run, cx)
    }

    fn copy(&self, id: impl Into<ElementId>, label: &'static str, text: String, cx: &Context<Self>) -> Button {
        Button::new(id, label).quiet().on_click(cx.listener(move |this, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            this.session.update(cx, |session, cx| session.set_notice(Some(Notice::info("Copied.")), cx));
        }))
    }

    fn open_button(&self, kind: Kind, label: &'static str, cx: &Context<Self>) -> Button {
        Button::new(("open", kind as usize), label)
            .quiet()
            .on_click(cx.listener(move |this, _, window, cx| this.open(kind, window, cx)))
    }

    /// The form of this kind, if it is open.
    fn form(&self, kind: Kind, explanation: &'static str, window: &Window, cx: &Context<Self>) -> Option<Div> {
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
                .child(field(input.focus_handle(cx).is_focused(window)).child(input.clone()))
        });
        Some(
            div()
                .pl(px(LABEL))
                .pt(px(4.))
                .pb(px(20.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(div().text_color(color::MUTED).child(explanation))
                .children(fields)
                .when(kind == Kind::Invite, |el| {
                    el.child(checkbox("admin", form.admin, "Admin: can invite and remove people").on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(form) = &mut this.form {
                                form.admin = !form.admin;
                            }
                            cx.notify();
                        },
                    )))
                })
                .children(form.error.clone().map(|why| {
                    div().id("error").role(gpui::Role::Alert).text_color(color::ACTION).child(why)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            Button::new("send", label)
                                .primary()
                                .disabled(sending)
                                .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                        )
                        .child(Button::new("cancel", "Cancel").quiet().on_click(cx.listener(|this, _, _, cx| {
                            this.form = None;
                            cx.notify();
                        })))
                        .when(sending, |el| el.child(loader(px(10.), color::MUTED))),
                ),
        )
    }

    // ------------------------------------------------------------ pages

    fn you(&self, state: &State, window: &Window, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let me = session.me();
        let name = state.members.get(&me.member_id).map(|m| m.name.clone()).unwrap_or_default();
        let identity = session.identity().map(|key| encode_identity(key.public()));
        let mut keys: Vec<_> =
            state.identities.values().filter(|i| i.member_id == me.member_id && i.revoked_at.is_none()).collect();
        keys.sort_by_key(|i| (i.kind == ActorKind::Agent, i.created_at));
        div()
            .child(line("Name").child(value(name)).child(self.open_button(Kind::Name, "Rename", cx)))
            .children(self.form(Kind::Name, "Everyone in this workspace sees it.", window, cx))
            .child(separator())
            .child(
                line("Fingerprint")
                    .child(value(me.identity_id.clone()))
                    .children(identity.map(|code| self.copy("copy-identity", "Copy identity", code, cx))),
            )
            .child(separator())
            .child(
                line("Recovery")
                    .child(value("Your key exists only in the Keychain of this Mac").text_color(color::MUTED))
                    .child(self.open_button(Kind::Recovery, "Save a copy", cx)),
            )
            .children(self.form(
                Kind::Recovery,
                "The file and its password together are your key. Keep them in different places. Nobody can reset the \
                 password.",
                window,
                cx,
            ))
            .child(separator())
            .child(
                line("Devices and agents")
                    .child(value("Each has a key of its own, so you can revoke one alone").text_color(color::MUTED))
                    .child(self.open_button(Kind::Device, "Add device", cx))
                    .child(self.open_button(Kind::Agent, "Add agent", cx)),
            )
            .children(self.form(
                Kind::Device,
                "On the other device, open War Room, choose Join, and copy its identity.",
                window,
                cx,
            ))
            .children(self.form(
                Kind::Agent,
                "An agent acts for you, with a key of its own. It can do everything with tasks, and nothing with people.",
                window,
                cx,
            ))
            .children(keys.into_iter().map(|key| self.key(state, key, cx)))
    }

    /// One device or agent.
    fn key(&self, state: &State, key: &Identity, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let agent = key.kind == ActorKind::Agent;
        let this_one = key.public.id == session.me().identity_id;
        let mut facts = vec![format!("{} since {}", if agent { "Agent" } else { "Device" }, time::short(key.created_at))];
        if let Some(at) = key.expires_at {
            let word = if at > session.now() { "until" } else { "expired" };
            facts.push(format!("{word} {}", time::short(at)));
        }
        if this_one {
            facts.push("this one".into());
        }
        let command = Command::RevokeIdentity { identity_id: key.public.id.clone() };
        let may = !this_one && session.check(state, command.clone()).is_ok();
        entry()
            .child(icon(if agent { Icon::Bot } else { Icon::Laptop }, color::MUTED).size(GLYPH))
            .child(div().min_w_0().truncate().child(key.label.clone()))
            .child(div().flex_1().type_label().text_color(color::FAINT).child(facts.join(", ")))
            .when(may, |el| el.child(self.revoke(command, format!("{} is revoked.", key.label), "Revoke", cx)))
    }

    fn people(&self, state: &State, window: &Window, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let me = &session.me().member_id;
        let mut members: Vec<_> = state.members.values().filter(|m| m.revoked_at.is_none()).collect();
        members.sort_by_cached_key(|m| (m.id != *me, m.name.to_lowercase()));
        let now = session.now();
        let mut invites: Vec<_> = state.invites.values().filter(|i| i.is_pending(now)).collect();
        let usable = invites.iter().filter(|i| signer_may_invite(state, i, now)).count();
        invites.sort_by_key(|i| std::cmp::Reverse(i.created_at));
        let admin = state.members.get(me).is_some_and(|m| m.role == Role::Admin);
        div()
            .children(members.into_iter().map(|member| self.member(state, member, cx)))
            .child(
                line("Invitations")
                    .child(
                        value(match (admin, usable) {
                            (false, _) => "Only an admin can invite people".to_owned(),
                            (true, 0) => "None is waiting".to_owned(),
                            (true, n) => format!("{n} not used yet"),
                        })
                        .text_color(color::MUTED),
                    )
                    .when(admin, |el| el.child(self.open_button(Kind::Invite, "Invite someone", cx))),
            )
            .children(self.form(
                Kind::Invite,
                "Ask them to open War Room, choose Join, and send you the identity that they see there. The invitation \
                 works once, only for that key, for seven days.",
                window,
                cx,
            ))
            .children(self.invitation.clone().map(|code| {
                entry()
                    .child(icon(Icon::Check, color::SUCCESS).size(GLYPH))
                    .child(div().flex_1().min_w_0().truncate().child(code.clone()))
                    .child(self.copy("copy-new", "Copy invitation", code.to_string(), cx))
            }))
            .children(invites.into_iter().map(|invite| self.invite_row(state, invite, cx)))
    }

    fn member(&self, state: &State, member: &Member, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let mine = member.id == session.me().member_id;
        let people = session.people();
        let here = people.iter().find(|p| p.actor.principal_id() == member.id).map(|p| p.status);
        let mark = match here {
            _ if mine => Presence::Online,
            Some(PresenceStatus::Working) => Presence::Active,
            Some(PresenceStatus::Online) => Presence::Online,
            Some(PresenceStatus::Idle) => Presence::Away,
            None => Presence::Offline,
        };
        let (role, other, change) = match member.role {
            Role::Admin => ("Admin", Role::Member, "Make member"),
            Role::Member => ("Member", Role::Admin, "Make admin"),
        };
        let set_role = Command::SetMemberRole { member_id: member.id.clone(), role: other };
        let remove = Command::RevokeMember { member_id: member.id.clone() };
        let may_set = session.check(state, set_role.clone()).is_ok();
        let may_remove = !mine && session.check(state, remove.clone()).is_ok();
        let keys = state.identities.values().filter(|i| i.member_id == member.id && i.revoked_at.is_none());
        let mut keys: Vec<_> = keys.filter(|_| !mine).collect();
        keys.sort_by_key(|i| (i.kind == ActorKind::Agent, i.created_at));
        let name = session.whom(state, &Target::member(&member.id));
        let head = div()
            .flex()
            .items_center()
            .min_h(px(52.))
            .mr(QUIET_INSET)
            .child(
                div()
                    .w(px(LABEL))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(avatar(&member.name, false, mark))
                    .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(name)),
            )
            .child(value(format!("{role} since {}", time::short(member.joined_at))).text_color(color::MUTED))
            .when(may_set, |el| {
                el.child(Button::new(SharedString::from(format!("role-{}", member.id)), change).quiet().on_click(
                    cx.listener(move |this, _, _, cx| {
                        let command = set_role.clone();
                        this.session.update(cx, |session, cx| session.act(command, Some(Notice::info("Saved.")), cx));
                    }),
                ))
            })
            .when(may_remove, |el| {
                let done = format!("{} no longer has access.", member.name);
                el.child(self.revoke(remove, done, "Remove", cx))
            });
        let keys: Vec<_> = keys.into_iter().map(|key| self.key(state, key, cx)).collect();
        let gap = !keys.is_empty();
        div().child(head).children(keys).when(gap, |el| el.pb(px(8.))).child(separator())
    }

    fn invite_row(&self, state: &State, invite: &Invite, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let invitation = &invite.signed.invitation;
        let command = Command::RevokeInvite { invite_id: invitation.id.clone() };
        let may = session.check(state, command.clone()).is_ok();
        let short: String = invitation.recipient_id.chars().take(12).collect();
        let role = if invitation.role == Role::Admin { "Admin" } else { "Member" };
        let usable = signer_may_invite(state, invite, session.now());
        let (tint, fact) = if usable {
            (color::MUTED, format!("{role}, until {}", time::short(invitation.expires_at)))
        } else {
            (color::ACTION, "No longer valid, because the key that signed it was replaced. Invite them again".into())
        };
        entry()
            .child(icon(if usable { Icon::Key } else { Icon::AlertCircle }, tint).size(GLYPH))
            .child(div().child(format!("{short}…")))
            .child(div().flex_1().type_label().text_color(if usable { color::FAINT } else { tint }).child(fact))
            .when(usable, |el| {
                let id = SharedString::from(format!("copy-{}", invitation.id));
                el.child(self.copy(id, "Copy", encode_invitation(&invite.signed), cx))
            })
            .when(may, |el| el.child(self.revoke(command, "The invitation is revoked.".into(), "Revoke", cx)))
    }

    fn workspace(&self, state: &State, window: &Window, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let Some(workspace) = &state.workspace else { return div() };
        let rename = Command::RenameWorkspace { name: workspace.name.clone() };
        let may = session.check(state, rename).is_ok();
        let tls = session.tls().map(|tls| {
            let verified = if tls.certificate_verified { "certificate verified" } else { "certificate not verified" };
            format!("{}, {}, {}, {verified}", tls.protocol, tls.key_exchange, tls.cipher_suite)
        });
        let server = session.endpoint().map(|e| e.authority().to_owned());
        let current = session.profile().map(|p| p.id.clone());
        let others = session.profiles().iter().map(|profile| {
            let on = Some(&profile.id) == current.as_ref();
            let (open, forget) = (profile.clone(), profile.id.clone());
            entry()
                .child(div().w(GLYPH).flex_none().when(on, |el| el.child(icon(Icon::Check, color::TEXT).size(GLYPH))))
                .child(div().flex_1().min_w_0().truncate().child(profile.name.clone()))
                .when(!on, |el| {
                    el.child(Button::new(SharedString::from(format!("open-{}", profile.id)), "Open").quiet().on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.session.update(cx, |session, cx| session.open(open.clone(), cx));
                        }),
                    ))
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
                    .when(may, |el| el.child(self.open_button(Kind::WorkspaceName, "Rename", cx))),
            )
            .children(self.form(Kind::WorkspaceName, "It changes for everyone.", window, cx))
            .child(separator())
            .child(
                line("ID")
                    .child(value(workspace.id.clone()))
                    .child(self.copy("copy-id", "Copy ID", workspace.id.clone(), cx)),
            )
            .child(separator())
            .child(line("Server").child(value(server.unwrap_or_else(|| "None: this is the demo".into()))))
            .child(separator())
            .child(line("Connection").child(value(tls.unwrap_or_else(|| "Not encrypted".into()))))
            .child(separator())
            .child(
                line("On this Mac")
                    .child(value("Forgetting a workspace keeps your membership").text_color(color::MUTED))
                    .child(Button::new("onboard", "Create or join").quiet().on_click(cx.listener(|this, _, _, cx| {
                        this.session.update(cx, |session, cx| session.onboard(cx));
                    }))),
            )
            .children(others)
    }

    fn app(&self, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let reduced = session.reduced_motion();
        let motion = |label: &'static str, choice: Option<bool>| {
            tab(label, label, reduced == choice).role(gpui::Role::RadioButton).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.session.update(cx, |session, cx| session.set_reduced_motion(choice, cx));
                },
            ))
        };
        div()
            .child(
                line("Motion")
                    .child(motion("As in macOS", None).ml(TAB_INSET))
                    .child(motion("Reduced", Some(true)))
                    .child(motion("Full", Some(false))),
            )
            .child(separator())
            .child(
                line("Menu bar").child(
                    checkbox("menu-bar", session.prefs.menu_bar, "Show what waits for you").ml(px(-5.)).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.session.update(cx, |session, cx| {
                                session.edit_prefs(|prefs| prefs.menu_bar = !prefs.menu_bar, cx);
                            });
                        }),
                    ),
                ),
            )
            .child(separator())
            .child(line("Version").child(value(env!("CARGO_PKG_VERSION"))))
    }
}

/// A pending invitation dies with the key that signed it. See docs/contract.md.
fn signer_may_invite(state: &State, invite: &Invite, now: Millis) -> bool {
    authorize(state, &invite.signed.invitation.inviter.id, now).is_ok_and(|access| access.is_admin())
}

/// The width of the left column.
const LABEL: f32 = 180.;

/// One setting: its name, then its value and what can be done with it.
fn line(label: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .min_h(px(52.))
        .mr(QUIET_INSET)
        .gap(px(2.))
        .child(div().w(px(LABEL - 2.)).flex_none().text_color(color::MUTED).child(label))
}

fn value(text: impl Into<SharedString>) -> Div {
    div().flex_1().min_w_0().truncate().child(text.into())
}

/// One of several things below a setting: a device, an invitation, a workspace.
fn entry() -> Div {
    div().flex().items_center().min_h(px(36.)).pl(px(LABEL)).mr(QUIET_INSET).gap(px(10.))
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.session.read(cx).state();
        let pages =
            [(Page::You, "You"), (Page::People, "People"), (Page::Workspace, "Workspace"), (Page::App, "App")];
        let tabs = pages.map(|(page, label)| {
            tab(label, label, self.page == page).px(px(10.)).on_click(cx.listener(move |this, _, _, cx| {
                (this.page, this.form, this.asked) = (page, None, None);
                cx.notify();
            }))
        });
        let page = match self.page {
            Page::You => self.you(&state, window, cx),
            Page::People => self.people(&state, window, cx),
            Page::Workspace => self.workspace(&state, window, cx),
            Page::App => self.app(cx),
        };
        let close = IconButton::new("close", Icon::Cross, "Close  esc").on_click(dispatch(Back));
        div()
            .id(("page", self.page as usize))
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .max_w(px(840.))
                    .mx_auto()
                    .px(px(40.))
                    .pt(px(32.))
                    .pb(px(72.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .mr(ICON_INSET)
                            .child(div().flex_1().type_display().child("Settings"))
                            .child(close),
                    )
                    .child(
                        div()
                            .id("pages")
                            .role(gpui::Role::TabList)
                            .flex()
                            .mt(px(14.))
                            .mb(px(10.))
                            .ml(QUIET_INSET)
                            .gap(px(2.))
                            .children(tabs),
                    )
                    .child(page),
            )
    }
}
