//! The first run, and every further workspace: create one, or join one that somebody else runs.

use std::{process, sync::Arc, time::SystemTime};

use gpui::{
    ClipboardItem, Context, Div, Entity, FocusHandle, Focusable, SharedString, Stateful, Task,
    Window, div, prelude::*, px,
};
use war_client::{Endpoint, new_id};
use war_core::{Id, SignedInvitation, is_valid_id};
use war_identity::{
    InvitationLink, PrivateIdentity, decode_invitation, encode_identity, verify_invitation,
};
use war_ui::{
    Button, Type, checkbox, color, field, mark,
    orb::{Orb, OrbSize, orb},
    tab,
};

use crate::{
    app::drag_area,
    input::{Input, InputEvent},
    layout_probe::LayoutProbe,
    look::{hint, one_line},
    room::BAR,
    session::{Entry, Session, sentence},
    time,
};

/// How an invitation to one key starts.
const FOR_KEY: &str = "warinvite1.";

/// What somebody pasted to join with.
enum Code {
    /// With the key inside a link, or without for an invitation to this device's key.
    Invitation(Box<SignedInvitation>, Option<Arc<PrivateIdentity>>),
    /// Of a workspace that this key already belongs to.
    Workspace(Id),
}

pub struct Onboarding {
    session: Entity<Session>,
    joining: bool,
    name: Entity<Input>,
    device: Entity<Input>,
    workspace: Entity<Input>,
    server: Entity<Input>,
    code: Entity<Input>,
    /// The user agreed to connect to a server that this device does not normally use.
    trusted: bool,
    key: Option<(String, Arc<PrivateIdentity>)>,
    /// Why there is no key. Unlike `error` it outlives typing, until somebody asks for the key again.
    key_error: Option<SharedString>,
    copied: bool,
    edited: Option<Arc<()>>,
    /// What the last attempt was for, and its ID. The same attempt again must have the same ID, because the first
    /// one can have succeeded without an answer.
    attempt: Option<(String, Id)>,
    step: SharedString,
    error: Option<SharedString>,
    working: Option<Task<()>>,
}

impl Onboarding {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |placeholder: &str, label: &str, cx: &mut Context<Self>| {
            let input = cx.new(|cx| Input::new(placeholder, window, cx).label(label.to_owned()));
            cx.subscribe_in(&input, window, Self::on_input).detach();
            input
        };
        let name = input("As your team knows you", "Your name", cx);
        let device = input("For example Studio Mac", "This device", cx);
        let workspace = input("For example Research", "Name of the workspace", cx);
        let server = input("war.example.com", "Server", cx);
        let code = input("Paste invite link", "Invite link", cx);
        if let Ok(endpoint) = session.read(cx).default_endpoint() {
            // The scheme is noise, except where it says that nothing is encrypted.
            let secure = endpoint.as_str().strip_prefix("wss://").map(str::to_owned);
            server.update(cx, |input, cx| {
                input.set_text(secure.unwrap_or(endpoint.to_string()), cx)
            });
        }
        window.focus(&name.focus_handle(cx), cx);
        Self::suggest(&session, &name, &device, cx);
        Self {
            session,
            joining: false,
            name,
            device,
            workspace,
            server,
            code,
            trusted: false,
            key: None,
            key_error: None,
            copied: false,
            edited: None,
            attempt: None,
            step: "".into(),
            error: None,
            working: None,
        }
    }

    /// Fills in the names that this Mac already has. The user sees them before anyone else does.
    fn suggest(
        session: &Entity<Session>,
        name: &Entity<Input>,
        device: &Entity<Input>,
        cx: &mut Context<Self>,
    ) {
        if session.read(cx).is_in_memory() {
            return;
        }
        let run = |program: &'static str, args: &'static [&'static str]| {
            cx.background_spawn(async move {
                let output = process::Command::new(program).args(args).output().ok()?;
                Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
            })
        };
        let names = [
            (name, run("/usr/bin/id", &["-F"])),
            (device, run("/usr/sbin/scutil", &["--get", "ComputerName"])),
        ];
        for (input, answer) in names {
            let input = input.downgrade();
            cx.spawn(async move |_, cx| {
                let Some(text) = answer.await else { return };
                input
                    .update(cx, |input, cx| {
                        if input.text().is_empty() {
                            input.set_text(text, cx);
                        }
                    })
                    .ok();
            })
            .detach();
        }
    }

    fn on_input(
        &mut self,
        input: &Entity<Input>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => {
                self.edited
                    .get_or_insert_with(|| self.session.read(cx).protect_form());
                self.error = None;
                if *input == self.code {
                    self.trusted = false;
                    self.need_key(cx);
                    if matches!(self.code(cx), Ok(Code::Invitation(_, Some(_)))) {
                        window.focus(&self.name.focus_handle(cx), cx);
                    }
                }
                cx.notify();
            }
            InputEvent::Submit => {
                // Return goes through the fields, and sends from the last one.
                let next = self
                    .fields(cx)
                    .into_iter()
                    .skip_while(|f| f != input)
                    .nth(1);
                // A suggested name is no answer yet to who invites.
                let read = *input == self.code && matches!(self.code(cx), Ok(Code::Invitation(..)));
                match next.filter(|next| read || next.read(cx).text().is_empty()) {
                    Some(next) => window.focus(&next.focus_handle(cx), cx),
                    None => self.submit(cx),
                }
            }
            InputEvent::Escape => self.leave(cx),
        }
    }

    fn leave(&mut self, cx: &mut Context<Self>) {
        if self.working.is_none() {
            self.session
                .update(cx, |session, cx| session.leave_onboarding(cx));
        }
    }

    /// The fields on screen, from top to bottom.
    fn fields(&self, cx: &Context<Self>) -> Vec<Entity<Input>> {
        let [name, device, workspace, server, code] = [
            &self.name,
            &self.device,
            &self.workspace,
            &self.server,
            &self.code,
        ]
        .map(Clone::clone);
        match (self.joining, self.code(cx)) {
            (false, _) => vec![name, device, workspace, server],
            (true, Ok(Code::Workspace(_))) => vec![code, server],
            (true, Ok(Code::Invitation(_, Some(_)))) => vec![name],
            (true, _) => vec![code, name, device],
        }
    }

    /// A link does not ask for it, so there is always one.
    fn device_name(&self, cx: &gpui::App) -> String {
        let name = self.text(&self.device, cx);
        if name.is_empty() { "Mac".into() } else { name }
    }

    fn text(&self, input: &Entity<Input>, cx: &gpui::App) -> String {
        input.read(cx).text().trim().to_owned()
    }

    fn code(&self, cx: &gpui::App) -> Result<Code, SharedString> {
        let text = self.text(&self.code, cx);
        if text.is_empty() {
            return Err("Paste invite link.".into());
        }
        if text.starts_with("warid1.") {
            return Err("Ask an admin for an invite link.".into());
        }
        let said = |why: war_identity::IdentityError| sentence(&why.to_string());
        if !text.starts_with(FOR_KEY) && is_valid_id(&text) {
            return Ok(Code::Workspace(text));
        }
        let (signed, link_key) = if InvitationLink::is_link(&text) {
            let (invitation, key) = InvitationLink::decode(&text).map_err(said)?;
            (invitation, Some(key))
        } else {
            (decode_invitation(&text).map_err(said)?, None)
        };
        let recipient = match (&link_key, &self.key) {
            (Some(key), _) | (None, Some((_, key))) => &key.public().id,
            (None, None) => return Err("Your key is not ready yet.".into()),
        };
        let now = SystemTime::UNIX_EPOCH
            .elapsed()
            .map_or(0, |d| d.as_millis() as i64);
        verify_invitation(&signed, &signed.invitation.workspace_id, recipient, now)
            .map_err(said)?;
        Ok(Code::Invitation(Box::new(signed), link_key))
    }

    // ------------------------------------------------------------ steps

    fn choose(&mut self, joining: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.working.is_some() || self.joining == joining {
            return;
        }
        (self.joining, self.error) = (joining, None);
        window.focus(&self.focus_handle(cx), cx);
        self.need_key(cx);
        cx.notify();
    }

    /// Fills in an invitation link that was opened from elsewhere.
    pub fn accept(&mut self, link: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.working.is_some() {
            return;
        }
        (self.joining, self.trusted, self.error) = (true, false, None);
        self.code.update(cx, |input, cx| input.set_text(link, cx));
        self.need_key(cx);
        let ready = matches!(self.code(cx), Ok(Code::Invitation(..)));
        let next = if ready { &self.name } else { &self.code };
        window.focus(&next.focus_handle(cx), cx);
        cx.notify();
    }

    /// Only an invitation to this device's key needs the key before joining. A link does not.
    fn by_key(&self, cx: &gpui::App) -> bool {
        self.joining && self.text(&self.code, cx).starts_with(FOR_KEY)
    }

    /// After a failure only Retry asks for the key again.
    fn need_key(&mut self, cx: &mut Context<Self>) {
        if self.by_key(cx)
            && self.key.is_none()
            && self.key_error.is_none()
            && self.working.is_none()
        {
            self.make_key(cx);
        }
    }

    fn make_key(&mut self, cx: &mut Context<Self>) {
        let key = self.session.read(cx).make_key(cx);
        (self.key_error, self.step) = (None, "Creating your key".into());
        self.working = Some(cx.spawn(async move |this, cx| {
            let key = key.await;
            this.update(cx, |this, cx| {
                this.working = None;
                match key {
                    Ok(key) => this.key = Some(key),
                    Err(why) => this.key_error = Some(why),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Nothing can be joined, because the key could not be read or made.
    fn lacks_key(&self, cx: &gpui::App) -> bool {
        self.by_key(cx) && self.key.is_none() && self.key_error.is_some()
    }

    /// What to do, as one text that is equal for the same attempt, and what is still missing.
    fn plan(&self, cx: &gpui::App) -> Result<(String, Option<Code>, Endpoint), SharedString> {
        let need = |input: &Entity<Input>, what: &str| {
            let text = self.text(input, cx);
            if text.is_empty() {
                Err(SharedString::from(format!("Enter {what}.")))
            } else {
                Ok(text)
            }
        };
        let endpoint = |text: &str| {
            let url = if text.contains("://") {
                text.to_owned()
            } else {
                format!("https://{text}")
            };
            Endpoint::parse(&url).map_err(|why| sentence(&why.to_string()))
        };
        if !self.joining {
            let (name, device) = (
                need(&self.name, "your name")?,
                need(&self.device, "a name for this device")?,
            );
            let workspace = need(&self.workspace, "a name for the workspace")?;
            let server = need(&self.server, "a server")?;
            return Ok((
                format!("{name}\n{device}\n{workspace}\n{server}"),
                None,
                endpoint(&server)?,
            ));
        }
        let code = self.code(cx)?;
        let server = match &code {
            Code::Workspace(_) => endpoint(&need(&self.server, "a server")?)?,
            Code::Invitation(signed, link_key) => {
                let server = endpoint(&signed.invitation.endpoint)?;
                if !self.trusted && !self.is_usual(&server, cx) {
                    return Err(format!("Confirm that you trust {} first.", server.host()).into());
                }
                need(&self.name, "your name")?;
                if link_key.is_none() {
                    need(&self.device, "a name for this device")?;
                }
                server
            }
        };
        let texts = [&self.name, &self.device, &self.code].map(|input| self.text(input, cx));
        Ok((texts.join("\n"), Some(code), server))
    }

    fn is_usual(&self, server: &Endpoint, cx: &gpui::App) -> bool {
        self.session
            .read(cx)
            .default_endpoint()
            .is_ok_and(|usual| usual == *server)
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.working.is_some() || self.lacks_key(cx) {
            return;
        }
        let (what, code, endpoint) = match self.plan(cx) {
            Ok(plan) => plan,
            Err(why) => {
                self.error = Some(why);
                return cx.notify();
            }
        };
        let id = match &self.attempt {
            Some((same, id)) if *same == what => id.clone(),
            _ => new_id(),
        };
        self.attempt = Some((what, id.clone()));
        let (name, device) = (self.text(&self.name, cx), self.device_name(cx));
        let entry = match code {
            None => Entry::Create {
                id,
                name: self.text(&self.workspace, cx),
            },
            Some(Code::Invitation(invitation, link_key)) => Entry::Join {
                op_id: id,
                invitation,
                link_key,
            },
            Some(Code::Workspace(id)) => Entry::Open { id },
        };
        let key = match &self.key {
            Some(key) => Task::ready(Ok(key.clone())),
            None => self.session.read(cx).make_key(cx),
        };
        (self.error, self.key_error) = (None, None);
        self.step = "Creating your key".into();
        self.working = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let key = key.await.inspect_err(|why| {
                    this.update(cx, |this, _| this.key_error = Some(why.clone()))
                        .ok();
                })?;
                let entering = this.update(cx, |this, cx| {
                    this.key = Some(key.clone());
                    this.step = format!("Connecting to {}", endpoint.host()).into();
                    cx.notify();
                    this.session.update(cx, |session, cx| {
                        session.enter(entry, endpoint, key, name, device, cx)
                    })
                });
                // Without this view nobody waits for the answer.
                entering.map_err(|_| SharedString::default())?.await
            };
            let result = result.await;
            this.update(cx, |this, cx| {
                (this.working, this.error) = (None, result.err());
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    // ------------------------------------------------------------ drawing

    fn field(&self, label: &'static str, input: &Entity<Input>) -> Div {
        labelled(label).child(field().child(input.clone()))
    }

    /// What this device sends to the person who invites it.
    fn identity(&self, cx: &Context<Self>) -> Div {
        let line = labelled("Your public identity");
        let row = div().min_h(px(28.)).flex().items_center().gap(px(8.));
        let Some((_, key)) = &self.key else {
            return line.child(match &self.key_error {
                None => row.text_color(color::FAINT).child("…"),
                Some(why) => row
                    .child(
                        div()
                            .id("key-error")
                            .role(gpui::Role::Alert)
                            .aria_label(why.clone())
                            .flex_1()
                            .min_w_0()
                            .text_color(color::ACTION)
                            .child(why.clone()),
                    )
                    .child(Button::new("retry-key", "Retry").on_click(cx.listener(
                        |this, _, window, cx| {
                            // The button goes away, and must not take the focus with it.
                            window.focus(&this.code.focus_handle(cx), cx);
                            this.make_key(cx);
                            cx.notify();
                        },
                    ))),
            });
        };
        let code = encode_identity(key.public());
        let label = if self.copied { "Copied" } else { "Copy" };
        line.child(
            row.child(div().flex_1().min_w_0().truncate().child(code.clone()))
                .child(
                    Button::new("copy", label).on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                        this.copied = true;
                        cx.notify();
                    })),
                ),
        )
    }

    /// Whom and what the invitation names. Anyone can write one, so the user compares before connecting.
    fn invitation(&self, signed: &SignedInvitation, cx: &Context<Self>) -> Div {
        let link_from = signed.invitation.link_from.clone();
        let invitation = &signed.invitation;
        let fact = |label: &'static str, value: Stateful<Div>| {
            div()
                .flex()
                .gap(px(8.))
                .py(px(3.))
                .child(
                    div()
                        .w(px(80.))
                        .flex_none()
                        .text_color(color::FAINT)
                        .child(label),
                )
                .child(value.flex_1())
        };
        let inviter = invitation.inviter.id.clone();
        let role = if invitation.role == war_core::Role::Admin {
            "Admin"
        } else {
            "Member"
        };
        let server = Endpoint::parse(&invitation.endpoint);
        let host = server
            .as_ref()
            .map(|server| server.authority().to_owned())
            .unwrap_or_default();
        let unusual = server.is_ok_and(|server| !self.is_usual(&server, cx));
        div()
            .flex()
            .flex_col()
            .child(fact(
                "Workspace",
                one_line("workspace", invitation.workspace_name.clone()),
            ))
            .children(
                link_from
                    .clone()
                    .map(|name| fact("Invited by", one_line("inviter", name))),
            )
            .when(link_from.is_none(), |el| {
                el.child(fact("You will be", one_line("role", role)))
            })
            // The end of a host says whose it is, so a long one is cut at its start.
            .child(fact("Server", one_line("host", host).text_ellipsis_start()))
            .when(link_from.is_none(), |el| {
                // Small, so that all of the fingerprint fits.
                el.child(fact(
                    "Invited by",
                    one_line("inviter", inviter)
                        .type_label()
                        .line_height(px(20.)),
                ))
                .child(fact(
                    "Valid until",
                    one_line("expiry", time::long(invitation.expires_at)),
                ))
            })
            .when(unusual, |el| {
                let label = "I trust this server. This Mac normally uses another one";
                el.child(
                    checkbox("trust", self.trusted, label)
                        .mt(px(6.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.trusted = !this.trusted;
                            this.error = None;
                            cx.notify();
                        })),
                )
            })
    }
}

fn labelled(label: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(div().type_label().text_color(color::MUTED).child(label))
}

impl Focusable for Onboarding {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        if self.joining && !matches!(self.code(cx), Ok(Code::Invitation(_, Some(_)))) {
            self.code.focus_handle(cx)
        } else {
            self.name.focus_handle(cx)
        }
    }
}

impl Render for Onboarding {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let further = session.can_leave_onboarding();
        let working = self.working.is_some();
        let mode = |label: &'static str, joining: bool| {
            tab(label, label, self.joining == joining)
                .px(px(10.))
                .on_click(cx.listener(move |this, _, window, cx| this.choose(joining, window, cx)))
        };
        let code = self.code(cx);
        let pasted = !self.text(&self.code, cx).is_empty();
        let fields = match (self.joining, &code) {
            (false, _) => div()
                .child(self.field("Your name", &self.name))
                .child(self.field("This device", &self.device))
                .child(self.field("Name of the workspace", &self.workspace))
                .child(self.field("Server", &self.server)),
            (true, Ok(Code::Invitation(signed, Some(_)))) => div()
                .child(self.invitation(signed, cx))
                .child(self.field("Your name", &self.name)),
            (true, code) => {
                let wrong = code
                    .as_ref()
                    .err()
                    .filter(|_| pasted && (self.key.is_some() || !self.by_key(cx)))
                    .cloned();
                let by_key = self.by_key(cx);
                let fields = div().when(by_key, |el| el.child(self.identity(cx))).child(
                    self.field(
                        if by_key { "Invitation" } else { "Invite link" },
                        &self.code,
                    )
                    .children(wrong.map(|why| {
                        div()
                            .id("wrong")
                            .role(gpui::Role::Alert)
                            .aria_label(why.clone())
                            .text_color(color::ACTION)
                            .child(why)
                    })),
                );
                match code {
                    Ok(Code::Invitation(signed, link_key)) => fields
                        .child(self.invitation(signed, cx))
                        .child(self.field("Your name", &self.name))
                        .when(link_key.is_none(), |el| {
                            el.child(self.field("This device", &self.device))
                        }),
                    Ok(Code::Workspace(_)) => fields.child(self.field("Server", &self.server)),
                    Err(_) => fields,
                }
            }
        };
        let label = match (self.joining, &code) {
            (false, _) => "Create workspace",
            (true, Ok(Code::Workspace(_))) => "Open workspace",
            (true, _) => "Join workspace",
        };
        let foot = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .when(!self.lacks_key(cx), |el| {
                el.child(
                    Button::new("go", label)
                        .primary()
                        .disabled(working || self.joining && code.is_err())
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                )
            })
            .when(
                self.joining && matches!(&code, Ok(Code::Invitation(_, Some(_)))) && !working,
                |el| {
                    el.child(
                        Button::new("replace-link", "Use another link")
                            .text()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.code.update(cx, |input, cx| input.set_text("", cx));
                                this.trusted = false;
                                this.error = None;
                                window.focus(&this.code.focus_handle(cx), cx);
                                cx.notify();
                            })),
                    )
                },
            )
            .when(further && !working, |el| {
                let back = Button::new("back", "Back")
                    .quiet()
                    .on_click(cx.listener(|this, _, _, cx| this.leave(cx)));
                el.child(hint("Back to the open workspace  esc", back))
            })
            .when(working, |el| {
                el.child(orb("enrolling", Orb::Connecting, OrbSize::Inline))
                    .child(one_line("step", self.step.clone()).text_color(color::MUTED))
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(drag_area().w_full().h(BAR))
            .child(
                div()
                    .id("onboarding")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(560.))
                            .mx_auto()
                            .px(px(24.))
                            .pb(px(40.))
                            .flex()
                            .flex_col()
                            // The drawing fills the middle of its frame, so the frame is pulled to the left edge of the text.
                            .child(mark(px(88.), color::TEXT).ml(px(-26.)).flex_none())
                            .child(div().type_display().child(if further {
                                "Add a workspace"
                            } else {
                                "Set up War Room"
                            }))
                            .child(
                                div()
                                    .layout_probe("onboarding-modes")
                                    .id("modes")
                                    .role(gpui::Role::TabList)
                                    .mt(px(20.))
                                    .flex()
                                    .gap(px(6.))
                                    .child(mode("Create", false))
                                    .child(mode("Join", true)),
                            )
                            .child(fields.mt(px(18.)).flex().flex_col().gap(px(16.)))
                            .children(self.error.clone().filter(|why| !why.is_empty()).map(|why| {
                                div()
                                    .id("error")
                                    .role(gpui::Role::Alert)
                                    .aria_label(why.clone())
                                    .mt(px(16.))
                                    .text_color(color::ACTION)
                                    .child(why)
                            }))
                            .child(foot.mt(px(24.))),
                    ),
            )
    }
}
