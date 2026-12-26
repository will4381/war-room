//! Local suggestions appear only after the owner asks to add an agent. A remote
//! prompt, unlike a reconnect command, is itself an approval and needs a clear action.
use super::*;
use crate::session::Scope;
use war_client::agent_label;
use war_core::{AgentPass, PublicIdentity};
use war_identity::{IdentityStore, StoreError};

#[derive(Clone)]
pub(super) struct Local {
    label: String,
    public: PublicIdentity,
}

pub(super) enum Setup {
    Confirm(Scope),
    Loading { _job: Task<()> },
    Local(Result<Vec<Local>, String>),
}

fn local_keys(owner: Option<&str>) -> Result<Vec<Local>, StoreError> {
    let store = IdentityStore::open()?;
    let mut local = Vec::new();
    for profile in store.list()? {
        if profile.as_str() == "default" || Some(profile.as_str()) == owner {
            continue;
        }
        let key = store.load(&profile)?;
        if key.kind() == ActorKind::Agent {
            local.push(Local {
                label: agent_label(profile.as_str()),
                public: key.public().clone(),
            });
        }
    }
    Ok(local)
}

impl Settings {
    pub fn offer_agent_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() {
            return;
        }
        self.turn_to(Section::Agents, cx);
        self.setup = Some(Setup::Confirm(self.session.read(cx).scope()));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn one_time_prompt(
        session: &Session,
        workspace: &str,
        endpoint: &Endpoint,
    ) -> Result<String, String> {
        let owner = session
            .identity()
            .filter(|key| {
                key.public().id == session.me().identity_id
                    && session.me().is_human()
                    && matches!(session.status(), war_client::Status::Ready)
            })
            .ok_or("Connect to the workspace before inviting an agent.")?;
        let signed = owner
            .sign_agent_pass(AgentPass {
                id: new_id(),
                workspace_id: workspace.to_owned(),
                authority: endpoint.authority().to_owned(),
                owner: owner.public().clone(),
                member_id: session.me().member_id.clone(),
                issued_at: session.now(),
                capabilities: Capability::all(),
                agent_expires_at: None,
            })
            .map_err(|e| e.to_string())?;
        AgentPrompt::one_time(&signed, endpoint, None).map(|p| p.text)
    }

    pub fn add_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() {
            return;
        }
        self.turn_to(Section::Agents, cx);
        window.focus(&self.focus, cx);
        let session = self.session.read(cx);
        if session.is_in_memory() || cfg!(test) {
            // Tests and the demo must never open the user's credential store.
            #[cfg(all(test, feature = "demo"))]
            let local = cx
                .try_global::<crate::tests::LocalAgents>()
                .map(|keys| {
                    keys.0
                        .iter()
                        .map(|(name, public)| Local {
                            label: agent_label(name),
                            public: public.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            #[cfg(not(all(test, feature = "demo")))]
            let local = Vec::new();
            self.setup = Some(Setup::Local(Ok(local)));
        } else {
            let owner = session.profile().map(|p| p.identity.clone());
            let load = cx.background_spawn(async move { local_keys(owner.as_deref()) });
            let job = cx.spawn(async move |this, cx| {
                let result = load.await.map_err(|e| e.to_string());
                this.update(cx, |this, cx| {
                    this.setup = Some(Setup::Local(result));
                    cx.notify();
                })
                .ok();
            });
            self.setup = Some(Setup::Loading { _job: job });
        }
        cx.notify();
    }

    fn add_local(&mut self, keys: &[Local], window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let state = session.state();
        if !session.me().is_human() || !matches!(session.status(), war_client::Status::Ready) {
            self.session.update(cx, |s, cx| {
                s.set_notice(Some(Notice::error("Reconnect before adding agents.")), cx)
            });
            return;
        }
        let commands: Vec<_> = keys
            .iter()
            .filter(|key| eligible(key, &state, session))
            .map(|agent| Command::AuthorizeAgent {
                identity: agent.public.clone(),
                label: agent.label.clone(),
                capabilities: Capability::all(),
                expires_at: None,
            })
            .collect();
        for command in commands {
            self.session.update(cx, |s, cx| s.act(command, None, cx));
        }
        self.collapse(window, cx);
    }

    pub(super) fn setup_rows(&self, state: &State, cx: &Context<Self>) -> Option<Div> {
        let session = self.session.read(cx);
        let row = match self.setup.as_ref()? {
            Setup::Confirm(scope) => {
                let scope = scope.clone();
                return Some(
                    div()
                        .child(setting_row().child(one_line(
                            "pass-help",
                            "One agent can join in the next 10 minutes with this private prompt.",
                        )))
                        .child(
                            setting_row()
                                .child(one_line("permissions", "Full agent access until revoked."))
                                .child(div().flex_1())
                                .child(
                                    Button::new("approve-prompt", "Copy one-time prompt")
                                        .text()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if this.session.read(cx).scope() == scope {
                                                Self::copy_prompt(&this.session, None, None, cx);
                                            }
                                            this.collapse(window, cx);
                                        })),
                                ),
                        ),
                );
            }
            Setup::Loading { .. } => return Some(setting_row().child("Checking local profiles…")),
            Setup::Local(keys) => {
                let available: Vec<Local> = keys
                    .as_ref()
                    .into_iter()
                    .flatten()
                    .filter(|key| eligible(key, state, session))
                    .cloned()
                    .collect();
                let head = match keys {
                    Err(why) => warning("local-keys-error", why.clone()).into_any_element(),
                    Ok(_) => {
                        let hint = if available.is_empty() {
                            "No other agent keys on this Mac."
                        } else {
                            "On this Mac · Full agent access until revoked."
                        };
                        setting_row()
                            .child(one_line("local-keys", hint).flex_1())
                            .when(available.len() > 1, |row| {
                                let all = available.clone();
                                row.child(Button::new("local-all", "Add all").text().on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.add_local(&all, window, cx)
                                    }),
                                ))
                            })
                            .into_any_element()
                    }
                };
                div()
                    .child(head)
                    .children(available.into_iter().enumerate().map(|(i, key)| {
                        let label = key.label.clone();
                        setting_row()
                            .id(("local", i))
                            .when(i == 0, |row| row.layout_probe("local-profile"))
                            .child(one_line("local-name", label.clone()).flex_1())
                            .child(
                                Button::new("add", "Add")
                                    .aria_label(format!("Add {label}"))
                                    .text()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.add_local(std::slice::from_ref(&key), window, cx)
                                    })),
                            )
                    }))
            }
        };
        Some(
            row.child(setting_row().child(div().flex_1()).child(self.open_button(
                Kind::Agent,
                "Use public key",
                cx,
            ))),
        )
    }
}

fn eligible(key: &Local, state: &State, session: &Session) -> bool {
    !state.identities.contains_key(&key.public.id)
        && !state.identities.values().any(|i| {
            i.kind == ActorKind::Agent
                && i.member_id == session.me().member_id
                && i.is_active(session.now())
                && i.label.eq_ignore_ascii_case(&key.label)
        })
}
