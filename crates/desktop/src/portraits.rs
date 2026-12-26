//! Whose portrait to draw, and whether it is awake. It follows the member or the agent's key, so that a new name or
//! device never changes it.

use gpui::{Div, SharedString, Stateful, div, prelude::*, px};
use war_core::{Actor, ActorKind, Id, State, Target};
use war_ui::{Icon, color, icon, tooltip};

use crate::{
    look::{GLYPH, portrait},
    session::Session,
};

/// In a line of text.
pub const SMALL: f32 = 20.;
/// Where there is room around it.
pub const MEDIUM: f32 = 24.;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Face {
    /// Nobody in particular.
    Nobody,
    /// The same on all of their devices.
    Person(Id),
    /// Each agent has its own, whoever it works for.
    Agent(Id),
}

impl Face {
    pub fn actor(actor: &Actor) -> Self {
        let id = actor.principal_id().to_owned();
        if actor.kind == ActorKind::Agent {
            Self::Agent(id)
        } else {
            Self::Person(id)
        }
    }

    /// Goes by the same rule as `target_name`, so that a face and the name beside it are always the same one.
    pub fn target(state: &State, target: Option<&Target>) -> Self {
        let Some(target) = target else {
            return Self::Nobody;
        };
        let identity = target
            .identity_id
            .as_ref()
            .and_then(|id| state.identities.get(id));
        match identity.filter(|i| i.kind == ActorKind::Agent) {
            Some(agent) => Self::Agent(agent.public.id.clone()),
            None => Self::Person(target.member_id.clone()),
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Nobody => "",
            Self::Person(id) | Self::Agent(id) => id,
        }
    }

    /// Awake while they are connected, also beside something that they did long ago. The text beside it has to name them.
    pub fn draw(&self, session: &Session, size: f32) -> Div {
        match self {
            Self::Person(id) => portrait(id, false, Some(session.presence(id)), size),
            Self::Agent(id) => portrait(id, true, Some(session.presence(id)), size),
            // As wide as a portrait, so that names in a list line up.
            Self::Nobody => div()
                .size(px(size))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(icon(Icon::User, color::FAINT).size(GLYPH)),
        }
    }

    /// The same where somebody is introduced. It also says in words whether they are here.
    pub fn profile(&self, session: &Session, name: &str, size: f32) -> Stateful<Div> {
        let presence = session.presence(self.id()).label().to_lowercase();
        let words = SharedString::from(format!("{name}, {presence}"));
        div()
            .id(SharedString::from(format!("face-{}", self.id())))
            .flex_none()
            .role(gpui::Role::Image)
            .aria_label(words.clone())
            .tooltip(tooltip(words))
            .child(self.draw(session, size))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use war_core::{Algorithm, Identity, PublicIdentity};

    use super::*;

    #[test]
    fn a_face_belongs_to_a_person_or_to_one_agent() {
        let mut state = State::default();
        for (id, kind) in [
            ("studio", ActorKind::Human),
            ("laptop", ActorKind::Human),
            ("scout", ActorKind::Agent),
        ] {
            let identity = Identity {
                public: PublicIdentity {
                    id: id.into(),
                    algorithm: Algorithm::Ed25519,
                    public_key: String::new(),
                },
                member_id: "alex".into(),
                kind,
                label: id.into(),
                capabilities: BTreeSet::new(),
                authorized_by: "studio".into(),
                created_at: 0,
                expires_at: None,
                revoked_at: None,
            };
            state.identities.insert(id.into(), identity);
        }
        let alex = Face::Person("alex".into());
        let actor = |id: &str| Face::actor(&state.identities[id].actor());
        assert_eq!(
            [actor("studio"), actor("laptop")],
            [alex.clone(), alex.clone()]
        );
        assert_eq!(actor("scout"), Face::Agent("scout".into()));

        let target = |id: Option<&str>| {
            Face::target(
                &state,
                Some(&Target {
                    member_id: "alex".into(),
                    identity_id: id.map(Into::into),
                }),
            )
        };
        assert_eq!(
            [
                target(None),
                target(Some("laptop")),
                target(Some("unknown"))
            ],
            [(); 3].map(|()| alex.clone())
        );
        assert_eq!(target(Some("scout")), Face::Agent("scout".into()));
        assert_eq!(Face::target(&state, None), Face::Nobody);
    }
}

/// Connections come and go in the demo workspace: Will is at this Mac, Alex has an agent called scout, and Will has
/// one called atlas.
#[cfg(all(test, feature = "demo"))]
mod presence_tests {
    use std::sync::Arc;

    use gpui::{Entity, TestAppContext, VisualTestContext, size};
    use war_identity::PrivateIdentity;
    use war_protocol::{PresenceEntry, PresenceStatus, PresenceStatus::*};
    use war_ui::Presence::{self, Active, Away, Offline, Online as Here};

    use super::*;
    use crate::{
        app::Root,
        demo::Server,
        session::Entry,
        settings::{Section, Settings},
    };

    struct Lab {
        session: Entity<Session>,
        server: Server,
        /// The members Will and Alex, and the keys of scout and atlas.
        ids: [Id; 4],
    }

    impl Lab {
        fn open(cx: &mut TestAppContext) -> Self {
            let network = tokio::runtime::Runtime::new().unwrap();
            let session = cx.new(|_| Session::new(network.handle().clone(), None));
            network.shutdown_background();
            let key = Arc::new(PrivateIdentity::ephemeral(ActorKind::Human).unwrap());
            let server = Server::research(key.public());
            cx.update(|cx| {
                war_ui::init(cx);
                crate::input::init(cx);
                crate::keys::init(cx);
                Session::share(session.clone(), cx);
                session.update(cx, |session, cx| {
                    session.start_demo(key, server.clone(), cx)
                });
            });
            let state = server.state();
            let member = |name| state.members.values().find(|m| m.name == name).unwrap();
            let agent = |label| {
                let agent = state.identities.values().find(|i| i.label == label);
                agent.unwrap().public.id.clone()
            };
            let ids = [
                member("Will").id.clone(),
                member("Alex").id.clone(),
                agent("scout"),
                agent("atlas"),
            ];
            Self {
                session,
                server,
                ids,
            }
        }

        /// A device of a member.
        fn device(&self, session_id: &str, member_id: &Id, status: Option<PresenceStatus>) {
            let entry = status.map(|status| PresenceEntry {
                objective_id: None,
                session_id: session_id.into(),
                actor: Actor {
                    member_id: member_id.clone(),
                    identity_id: format!("key-of-{session_id}"),
                    kind: ActorKind::Human,
                },
                status,
                task_id: None,
                connected_at: 0,
            });
            self.server.meet(session_id, entry);
        }

        fn faces(&self, cx: &mut TestAppContext) -> [Presence; 4] {
            cx.run_until_parked();
            self.session.read_with(cx, |session, _| {
                self.ids.each_ref().map(|id| session.presence(id))
            })
        }
    }

    #[gpui::test]
    fn a_face_is_awake_while_one_device_or_the_agent_itself_is_connected(cx: &mut TestAppContext) {
        let lab = Lab::open(cx);
        let [will, alex, ..] = &lab.ids;
        assert_eq!(lab.faces(cx), [Here, Here, Active, Active]);

        // The busiest device of a person counts, whichever came last.
        lab.device("alex-laptop", alex, Some(Idle));
        assert_eq!(lab.faces(cx)[1], Here);
        lab.device("alex-laptop", alex, Some(Working));
        assert_eq!(lab.faces(cx)[1], Active);
        lab.device("alex-laptop", alex, Some(Idle));
        lab.server.meet("demo-alex", None);
        assert_eq!(lab.faces(cx)[1], Away);
        // An agent stays when its person leaves, and the other way round.
        lab.device("alex-laptop", alex, None);
        assert_eq!(lab.faces(cx), [Here, Offline, Active, Active]);
        lab.device("alex-laptop", alex, Some(Online));
        lab.server.meet("demo-scout", None);
        assert_eq!(lab.faces(cx), [Here, Here, Offline, Active]);

        // Another device of ours never puts this one to sleep, and is nobody else.
        lab.device("will-laptop", will, Some(Idle));
        assert_eq!(lab.faces(cx)[0], Here);
        let others = |session: &Session| -> Vec<Id> {
            let people = session.people().into_iter();
            people.map(|p| p.actor.principal_id().into()).collect()
        };
        let others = lab.session.read_with(cx, |session, _| others(session));
        assert_eq!(others, [lab.ids[3].clone(), alex.clone()]);
    }

    #[gpui::test]
    fn without_a_connection_every_face_sleeps(cx: &mut TestAppContext) {
        let lab = Lab::open(cx);
        lab.server.go_offline();
        assert_eq!(lab.faces(cx), [Offline; 4]);
        lab.session
            .read_with(cx, |session, _| assert!(session.people().is_empty()));
        // Whoever left in the meantime is not awake again.
        lab.server.meet("demo-alex", None);
        assert_eq!(lab.faces(cx), [Offline; 4]);
        lab.server.reconnect();
        assert_eq!(lab.faces(cx), [Here, Offline, Active, Active]);
    }

    #[gpui::test]
    fn another_workspace_starts_with_nobody_from_the_last_one(cx: &mut TestAppContext) {
        let lab = Lab::open(cx);
        let entered = lab.session.update(cx, |session, cx| {
            let entry = Entry::Create {
                id: "demo-workspace-next".into(),
                name: "Next".into(),
            };
            let key = PrivateIdentity::ephemeral(ActorKind::Human).unwrap();
            let endpoint = session.default_endpoint().unwrap();
            let key = ("demo".into(), Arc::new(key));
            session.enter(entry, endpoint, key, "Will".into(), "Mac".into(), cx)
        });
        cx.foreground_executor().block_test(entered).unwrap();
        // The demo gives every founder the same ID, so Will is the first of the four in both.
        assert_eq!(lab.faces(cx), [Here, Offline, Offline, Offline]);
        // The first workspace is closed, so nothing that happens there counts.
        lab.device("alex-laptop", &lab.ids[1], Some(Working));
        assert_eq!(lab.faces(cx), [Here, Offline, Offline, Offline]);
        lab.session.read_with(cx, |session, _| {
            assert_eq!(session.presence(session.me().principal_id()), Here);
            assert!(session.people().is_empty());
        });
    }

    fn says(cx: &mut VisualTestContext, words: &str) -> bool {
        cx.run_until_parked();
        let tree = cx.update(|window, _| window.debug_a11y_tree_json());
        tree.unwrap().contains(&format!("\"{words}\""))
    }

    #[gpui::test]
    fn views_that_are_open_follow_who_comes_and_goes(cx: &mut TestAppContext) {
        let lab = Lab::open(cx);
        let alex = &lab.ids[1];

        let session = lab.session.clone();
        let (_, room) = cx.add_window_view(|window, cx| Root::new(session, window, cx));
        room.simulate_resize(size(px(1180.), px(760.)));
        room.simulate_accessibility_activation();
        assert!(says(room, "Alex is here"));
        lab.server.meet("demo-alex", None);
        assert!(!says(room, "Alex is here"));
        lab.device("alex-laptop", alex, Some(Idle));
        assert!(says(room, "Alex is away"));

        let session = lab.session.clone();
        let (settings, page) = cx.add_window_view(|window, cx| Settings::new(session, window, cx));
        page.simulate_accessibility_activation();
        assert!(says(page, "Will, online"));
        settings.update(page, |settings, cx| settings.turn_to(Section::Members, cx));
        for words in ["You, online", "Alex, away", "scout, active"] {
            assert!(says(page, words), "{words}");
        }
        lab.device("alex-laptop", alex, None);
        lab.server.meet("demo-scout", None);
        assert!(says(page, "Alex, offline") && says(page, "scout, offline"));
        lab.device("alex-laptop", alex, Some(Online));
        assert!(says(page, "Alex, online"));
        lab.server.go_offline();
        assert!(says(page, "You, offline") && says(page, "Alex, offline"));
    }
}
