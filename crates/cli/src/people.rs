//! Names of members and agents: from what the caller typed to IDs, and from IDs to something readable.

use crate::output::{Code, Error, Result};
use serde_json::{Value, json};
use war_core::{Actor, ActorKind, Change, Identity, Invite, Member, Millis, Role, Target};

pub struct People {
    pub me: Actor,
    pub members: Vec<Member>,
    pub identities: Vec<Identity>,
}

impl People {
    /// A signed invitation can outlive its signer's admin privileges or device key.
    pub fn inviter_active(&self, invite: &Invite, now: Millis) -> bool {
        let inviter = &invite.signed.invitation.inviter.id;
        self.identities.iter().any(|key| {
            key.public.id == *inviter
                && key.kind == ActorKind::Human
                && key.is_active(now)
                && self.members.iter().any(|m| {
                    m.id == key.member_id && m.revoked_at.is_none() && m.role == Role::Admin
                })
        })
    }

    /// `Alex`, or `Alex/researcher` for an agent. Untrusted like every other name.
    pub fn name(&self, member_id: &str, identity_id: Option<&str>) -> String {
        let member = self.members.iter().find(|m| m.id == member_id);
        let member = member.map_or(member_id, |m| &m.name);
        let agent = identity_id
            .and_then(|id| self.identities.iter().find(|i| i.public.id == id))
            .filter(|i| i.kind == ActorKind::Agent);
        match agent {
            Some(agent) => format!("{member}/{}", agent.label),
            None => member.to_owned(),
        }
    }

    pub fn actor(&self, actor: &Actor) -> String {
        self.name(&actor.member_id, Some(&actor.identity_id))
    }

    pub fn target(&self, target: &Target) -> String {
        self.name(&target.member_id, target.identity_id.as_deref())
    }

    /// `me`, a member ID or name, or an agent's fingerprint, name or `Owner/name`.
    pub fn resolve(&self, who: &str) -> Result<Target> {
        if who == "me" {
            return Ok(self.me.as_target());
        }
        let members = self
            .active_members()
            .filter(|m| m.id == who || same(&m.name, who));
        let agents = self.active_agents().filter(|i| {
            i.public.id == who || same(&i.label, who) || same(&self.agent_name(i), who)
        });
        let targets = members
            .map(|m| Target::member(&m.id))
            .chain(agents.map(|i| Target {
                identity_id: Some(i.public.id.clone()),
                ..Target::member(&i.member_id)
            }))
            .collect();
        self.only(who, targets, |t| {
            t.identity_id.as_deref().unwrap_or(&t.member_id)
        })
    }

    /// `anyone` is an open review slot.
    pub fn reviewers(&self, names: &[String]) -> Result<Vec<Option<Target>>> {
        names
            .iter()
            .map(|w| {
                if w == "anyone" {
                    Ok(None)
                } else {
                    self.resolve(w).map(Some)
                }
            })
            .collect()
    }

    /// An active member. An agent is not accepted in place of its owner.
    pub fn member(&self, who: &str) -> Result<&Member> {
        let who = if who == "me" { &self.me.member_id } else { who };
        let found = self
            .active_members()
            .filter(|m| m.id == who || same(&m.name, who))
            .collect();
        self.only(who, found, |m| &m.id)
    }

    pub fn agent(&self, who: &str) -> Result<&Identity> {
        let matches = |i: &&Identity| {
            i.public.id == who || same(&i.label, who) || same(&self.agent_name(i), who)
        };
        self.only(who, self.active_agents().filter(matches).collect(), |i| {
            &i.public.id
        })
    }

    /// Keeps names current while watching.
    pub fn update(&mut self, change: &Change) {
        match change {
            Change::Member(m) => {
                self.members.retain(|old| old.id != m.id);
                self.members.push(m.clone());
            }
            Change::Identity(i) => {
                self.identities.retain(|old| old.public.id != i.public.id);
                self.identities.push(i.clone());
            }
            _ => {}
        }
    }

    fn agent_name(&self, agent: &Identity) -> String {
        self.name(&agent.member_id, Some(&agent.public.id))
    }

    fn active_members(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|m| m.revoked_at.is_none())
    }

    pub fn active_agents(&self) -> impl Iterator<Item = &Identity> {
        self.identities
            .iter()
            .filter(|i| i.kind == ActorKind::Agent && i.revoked_at.is_none())
    }

    /// Two members can have the same name, and acting on the wrong one can leak work. Never guess.
    fn only<T>(&self, who: &str, mut found: Vec<T>, id: impl Fn(&T) -> &str) -> Result<T> {
        match found.len() {
            0 => Err(Error::new(
                Code::NotFound,
                format!("nobody here is called {who:?}; see `war member list`"),
            )),
            1 => Ok(found.remove(0)),
            _ => {
                let ids: Vec<&str> = found.iter().map(id).collect();
                Err(Error::usage(format!(
                    "{who:?} is ambiguous; use one of these IDs: {}",
                    ids.join(", ")
                )))
            }
        }
    }

    /// Adds `name` beside every member and agent reference, so that a reader needs no second lookup.
    pub fn annotate(&self, value: &mut Value) {
        match value {
            Value::Object(map) => {
                if let (Some(Value::String(member)), Some(identity)) =
                    (map.get("member_id"), map.get("identity_id"))
                {
                    let name = self.name(member, identity.as_str());
                    map.insert("name".into(), json!(name));
                }
                map.values_mut().for_each(|v| self.annotate(v));
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.annotate(v)),
            _ => {}
        }
    }
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use war_core::{Algorithm, PublicIdentity, Role};

    fn people() -> People {
        let member = |id: &str, name: &str, revoked| Member {
            id: id.into(),
            name: name.into(),
            role: Role::Member,
            joined_at: 0,
            revoked_at: revoked,
        };
        let agent = |id: &str, member: &str, label: &str| Identity {
            public: PublicIdentity {
                id: id.into(),
                algorithm: Algorithm::Ed25519,
                public_key: String::new(),
            },
            member_id: member.into(),
            kind: ActorKind::Agent,
            label: label.into(),
            capabilities: Default::default(),
            authorized_by: member.into(),
            created_at: 0,
            expires_at: None,
            revoked_at: None,
        };
        People {
            me: Actor {
                member_id: "m1".into(),
                identity_id: "a1".into(),
                kind: ActorKind::Agent,
            },
            members: vec![
                member("m1", "Will", None),
                member("m2", "Alex", None),
                member("m3", "Alex", Some(1)),
                member("m4", "Sam", None),
                member("m5", "sam", None),
            ],
            identities: vec![
                agent("a1", "m1", "bot"),
                agent("a2", "m2", "bot"),
                agent("a3", "m2", "scout"),
            ],
        }
    }

    #[test]
    fn names_resolve_exactly_or_not_at_all() {
        let p = people();
        let id = |who| {
            p.resolve(who)
                .map(|t| t.identity_id.unwrap_or(t.member_id))
                .map_err(|e| e.code)
        };
        assert_eq!(id("me"), Ok("a1".into()));
        assert_eq!(
            id("alex"),
            Ok("m2".into()),
            "a revoked namesake does not count"
        );
        assert_eq!(id("scout"), Ok("a3".into()));
        assert_eq!(id("bot"), Err(Code::Usage));
        assert_eq!(id("Alex/bot"), Ok("a2".into()));
        assert_eq!(id("sam"), Err(Code::Usage));
        assert_eq!(id("m5"), Ok("m5".into()));
        assert_eq!(id("nobody"), Err(Code::NotFound));
        assert!(p.member("scout").is_err());
    }

    #[test]
    fn json_references_get_names() {
        let p = people();
        let mut v = json!({"items": [{"from": {"member_id": "m2", "identity_id": "a3", "kind": "agent"}}],
            "assignee": {"member_id": "m2", "identity_id": null}});
        p.annotate(&mut v);
        assert_eq!(v["items"][0]["from"]["name"], "Alex/scout");
        assert_eq!(v["assignee"]["name"], "Alex");
    }
}
