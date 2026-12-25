//! Shareable references. A link identifies a location, never a credential or a server to contact.

use crate::Endpoint;
use std::fmt;
use war_core::{Id, is_valid_id, limits};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Project(Id),
    Task(i64),
    Revision(i64, u32),
    Entry(i64, Id),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub authority: String,
    pub workspace_id: Id,
    pub destination: Destination,
}

impl Location {
    pub fn new(server: &Endpoint, workspace_id: &str, destination: Destination) -> Self {
        Self {
            authority: server.authority().to_owned(),
            workspace_id: workspace_id.to_owned(),
            destination,
        }
    }

    pub fn matches(&self, server: &Endpoint, workspace_id: &str) -> bool {
        server.authority() == self.authority && workspace_id == self.workspace_id
    }

    /// Only the canonical grammar. In particular, no credentials, relative paths,
    /// query parameters, escapes or URL normalization before checking the target.
    pub fn parse(link: &str) -> Option<Self> {
        let (scheme, address) = link.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("warroom") || link.len() > 512 {
            return None;
        }
        let (authority, path) = address.split_once('/')?;
        let server = Endpoint::parse(&format!("wss://{authority}")).ok()?;
        if !server.authority().eq_ignore_ascii_case(authority) {
            return None;
        }
        let (workspace, path) = path.split_once('/')?;
        if !is_valid_id(workspace) {
            return None;
        }
        let number = |value: &str| {
            let n = value.parse::<i64>().ok()?;
            ((1..=limits::TASKS_MAX).contains(&n) && n.to_string() == value).then_some(n)
        };
        let destination = match path.split('/').collect::<Vec<_>>().as_slice() {
            ["project", id] if is_valid_id(id) => Destination::Project((*id).into()),
            ["task", n] => Destination::Task(number(n)?),
            ["task", n, "revision", v] => {
                let version = v.parse::<u32>().ok()?;
                if !(1..=limits::SUBMISSIONS_PER_TASK).contains(&version)
                    || version.to_string() != *v
                {
                    return None;
                }
                Destination::Revision(number(n)?, version)
            }
            ["task", n, "entry", id] if is_valid_id(id) => {
                Destination::Entry(number(n)?, (*id).into())
            }
            _ => return None,
        };
        Some(Self::new(&server, workspace, destination))
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "warroom://{}/{}/", self.authority, self.workspace_id)?;
        match &self.destination {
            Destination::Task(n) => write!(f, "task/{n}"),
            Destination::Revision(n, v) => write!(f, "task/{n}/revision/{v}"),
            Destination::Entry(n, id) => write!(f, "task/{n}/entry/{id}"),
            Destination::Project(id) => write!(f, "project/{id}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_scoped_to_the_exact_workspace_and_host() {
        let host = Endpoint::parse("wss://example.org:8443").unwrap();
        for target in [
            Destination::Project("lab".into()),
            Destination::Task(12),
            Destination::Revision(12, 2),
            Destination::Entry(12, "abc-0".into()),
        ] {
            let loc = Location::new(&host, "w", target);
            assert_eq!(Location::parse(&loc.to_string()), Some(loc.clone()));
            assert!(loc.matches(&host, "w"));
            assert!(!loc.matches(&host, "W"));
            assert!(!loc.matches(&Endpoint::parse("wss://example.org").unwrap(), "w"));
        }
        for bad in [
            "",
            "a@host/w/task/2",
            "host/w/task/02",
            "host/../task/1",
            "host/w/task/0",
            "host/w/task/1/revision/0",
            "host/w/task/1/entry/../../../b",
            "host/w/task/2?cmd=claim",
            "host/w/task/2#foo",
            "host/w%2F/task/2",
            "host//task/2",
            "host/w/join/abcdef",
            "host/w/project/",
        ] {
            assert!(
                Location::parse(&format!("warroom://{bad}")).is_none(),
                "{bad}"
            );
        }
    }
}
