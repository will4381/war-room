//! Waking hosted agents, such as a Grok Bot routine, with an authenticated HTTP request.
//!
//! What has to be sent, how often and when is part of the runs in [`war_core::ops`], so it is stored by the
//! operation that caused it. An attempt is stored before it is made. If the object stops in between, that
//! attempt counts and a later one repeats the delivery ID: a wake-up can arrive twice, but never without end.
//!
//! Where a request may go, and its credential, are known only to the administrator of the server, in one
//! Worker secret: see [`Bindings`]. A workspace only names a destination by its alias. A request says that
//! there may be work, never what it is.
//!
//! Types with a credential do not implement `Debug`, so that none can end up in a log.

use serde::{Deserialize, Serialize};
use war_core::ops::{self, WakeJob};
use war_core::{
    Decision, DomainError, ErrorCode, Id, Millis, Op, Result, Store, authorize, is_fingerprint,
    is_valid_id,
};
use war_protocol::encode;

use crate::host::{Host, Sql};
use crate::server::Server;

/// Requests under way at once in one workspace.
pub const BATCH: usize = 4;
/// For one request, until its status arrives. An attempt counts as lost much later than this.
pub const TIMEOUT_MS: Millis = 10_000;
/// Before the alarm rings again when it achieved nothing.
pub const PAUSE_MS: Millis = 60_000;
/// The runtime allows a secret 5 KB.
const SECRET_MAX: usize = 5 * 1024;

/// One destination, for one key of one owner in one workspace.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    workspace: Id,
    /// The member who owns the agent.
    member: Id,
    /// The fingerprint of the agent's key. A replaced key needs a new binding.
    agent: Id,
    alias: String,
    /// Used exactly as it is written here.
    url: String,
    token: String,
}

/// Every destination that this server may ever contact: the value of `WAR_WEBHOOKS`.
#[derive(Default)]
pub struct Bindings(Vec<Binding>);

impl Bindings {
    /// `Err` if anything in it is wrong, and then none of it counts. The error never quotes the secret.
    /// `local`: also allow plain HTTP to 127.0.0.1, for a mock on this computer.
    pub fn parse(secret: &str, local: bool) -> std::result::Result<Self, &'static str> {
        if secret.trim().is_empty() {
            return Ok(Self::default());
        }
        if secret.len() > SECRET_MAX {
            return Err("WAR_WEBHOOKS is too long");
        }
        let all: Vec<Binding> = serde_json::from_str(secret)
            .map_err(|_| "WAR_WEBHOOKS is not a list of complete bindings")?;
        for (n, binding) in all.iter().enumerate() {
            if !is_valid_id(&binding.workspace)
                || !is_valid_id(&binding.member)
                || !is_fingerprint(&binding.agent)
                || !is_alias(&binding.alias)
            {
                return Err("WAR_WEBHOOKS has a binding with a malformed ID or alias");
            }
            if !is_public_https(&binding.url) && !(local && is_local_mock(&binding.url)) {
                return Err("WAR_WEBHOOKS has a URL that is not public HTTPS");
            }
            let token = binding.token.as_bytes();
            if !(16..=2048).contains(&token.len()) || !token.iter().all(u8::is_ascii_graphic) {
                return Err("WAR_WEBHOOKS has a malformed token");
            }
            let same = |other: &Binding| {
                (&other.workspace, &other.agent, &other.alias)
                    == (&binding.workspace, &binding.agent, &binding.alias)
            };
            if all[..n].iter().any(same) {
                return Err("WAR_WEBHOOKS binds an alias twice");
            }
        }
        Ok(Self(all))
    }

    /// `owner` is the member who owns the agent now.
    fn find(&self, workspace: &str, owner: &str, job: &WakeJob) -> Option<Destination> {
        let binding = self.0.iter().find(|binding| {
            binding.workspace == workspace
                && binding.member == owner
                && binding.agent == job.operator
                && binding.alias == job.alias
        })?;
        Some(Destination {
            url: binding.url.clone(),
            authorization: format!("Bearer {}", binding.token),
        })
    }
}

pub struct Destination {
    pub url: String,
    pub authorization: String,
}

/// One attempt, to be made at once: whether it may be made was checked just before.
pub struct Delivery {
    pub destination: Destination,
    /// The same in every attempt.
    pub body: String,
    job: WakeJob,
}

#[derive(Serialize)]
struct Body<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    version: u32,
    delivery_id: &'a str,
    workspace_id: &'a str,
    agent_id: &'a str,
    run_id: &'a str,
}

/// What the alarm found to do.
#[derive(Default)]
pub struct Rung {
    /// At most [`BATCH`].
    pub deliveries: Vec<Delivery>,
    /// Something is due that would be due again at once, so the next alarm has to wait for [`PAUSE_MS`].
    pub pause: bool,
}

impl<H: Host, S: Sql> Server<H, S> {
    /// The latest operation, or 0 without a workspace. While it stays the same, so does [`Self::next_alarm`].
    pub fn seq(&self) -> Result<i64> {
        match self.db.open(self.host().now())? {
            true => self.db.seq(),
            false => Ok(0),
        }
    }

    /// When the alarm has to ring next, if ever.
    pub fn next_alarm(&self) -> Result<Option<Millis>> {
        let now = self.host().now();
        match self.db.open(now)? {
            true => ops::next_tick(&self.db, now),
            false => Ok(None),
        }
    }

    /// Does what time alone has made due, and claims the wake-ups to send. Send them before anything else can
    /// run, and report each with [`Self::answered`].
    pub fn ring(&self, bindings: &Bindings) -> Rung {
        let mut rung = Rung::default();
        if let Err(error) = self.try_ring(bindings, &mut rung) {
            self.host().log(&error.message);
            rung.pause = true;
        }
        rung
    }

    fn try_ring(&self, bindings: &Bindings, rung: &mut Rung) -> Result<()> {
        let now = self.host().now();
        if !self.db.open(now)? {
            return Ok(());
        }
        let before = self.db.seq()?;
        self.system(now, |op| ops::tick(&self.db, op))?;
        let workspace = Store::workspace(&self.db)?
            .ok_or_else(|| DomainError::internal("the workspace is missing"))?
            .id;
        for job in ops::due_wakes(&self.db, now)?.into_iter().take(BATCH) {
            // One that fails must not hold up the others.
            match self.claim(bindings, &workspace, job, now) {
                Ok(delivery) => rung.deliveries.extend(delivery),
                Err(error) => {
                    self.host().log(&error.message);
                    rung.pause = true;
                }
            }
        }
        let idle = self.db.seq()? == before;
        rung.pause |= idle && ops::next_tick(&self.db, now)?.is_some_and(|at| at <= now);
        Ok(())
    }

    fn claim(
        &self,
        bindings: &Bindings,
        workspace: &str,
        job: WakeJob,
        now: Millis,
    ) -> Result<Option<Delivery>> {
        // The binding decides who may be woken where, whatever the workspace says.
        let destination = match authorize(&self.db, &job.operator, now) {
            Ok(access) if !access.actor.is_human() => {
                bindings.find(workspace, &access.actor.member_id, &job)
            }
            Ok(_) => None,
            Err(error) if matches!(error.code, ErrorCode::Revoked | ErrorCode::Unauthenticated) => {
                None
            }
            Err(error) => return Err(error),
        };
        let started = self.system(now, |op| ops::wake_started(&self.db, op, &job).map(Some));
        if !still_wanted(started)? {
            return Ok(None);
        }
        let Some(destination) = destination else {
            // Counts as an attempt. The administrator may add the binding before the next one.
            self.host()
                .log("webhooks: no binding for an agent that should be woken");
            self.settle(&job, false, now)?;
            return Ok(None);
        };
        let body = encode(&Body {
            kind: "war.activation",
            version: 1,
            delivery_id: &job.delivery_id,
            workspace_id: workspace,
            agent_id: &job.operator,
            run_id: &job.run_id,
        })?;
        Ok(Some(Delivery {
            destination,
            body,
            job,
        }))
    }

    /// `status`: what the destination answered, or `None` if it did not in time.
    ///
    /// Only 200 means that it took the request. Not that any work was done, or even begun.
    pub fn answered(&self, delivery: &Delivery, status: Option<u16>) {
        if status != Some(200) {
            let answer = status.map_or("nothing".to_owned(), |status| status.to_string());
            self.host()
                .log(&format!("webhooks: a destination answered {answer}"));
        }
        let now = self.host().now();
        if let Err(error) = self.settle(&delivery.job, status == Some(200), now) {
            self.host().log(&error.message);
        }
    }

    fn settle(&self, job: &WakeJob, delivered: bool, now: Millis) -> Result<()> {
        let settled = self.system(now, |op| {
            ops::wake_finished(&self.db, op, job, delivered).map(Some)
        });
        still_wanted(settled).map(drop)
    }

    /// Commits an operation of the server itself, if there is anything to commit, and tells everybody.
    fn system(
        &self,
        now: Millis,
        decide: impl FnOnce(&Op) -> Result<Option<Decision>>,
    ) -> Result<()> {
        let random = self.host().random()?;
        let op_id: Id = random[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if let Some(committed) = self.db.system(format!("system-{op_id}"), now, decide)? {
            self.publish("", &committed, now);
        }
        Ok(())
    }
}

/// `false`: the run went on in the meantime, or is gone, and no longer needs this.
fn still_wanted(done: Result<()>) -> Result<bool> {
    match done {
        Ok(()) => Ok(true),
        Err(error) if matches!(error.code, ErrorCode::Conflict | ErrorCode::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// A public name for a destination.
pub(crate) fn is_alias(alias: &str) -> bool {
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    (1..=32).contains(&alias.len()) && alias.bytes().all(allowed)
}

/// Stricter than any URL parser, so that no two of them can disagree about the host. Only the default port,
/// no user name, no fragment, and a name rather than an address.
fn is_public_https(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let labels: Vec<&str> = host.split('.').collect();
    let last = labels[labels.len() - 1];
    host.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(|text| label(text))
        // Every spelling of an IPv4 address ends in a number.
        && last.starts_with(|c: char| c.is_ascii_lowercase())
        && !matches!(last, "localhost" | "local" | "internal" | "lan" | "arpa" | "test" | "invalid" | "onion")
        && is_plain_path(path)
}

fn is_local_mock(url: &str) -> bool {
    let rest = url.strip_prefix("http://127.0.0.1:");
    rest.and_then(|rest| rest.split_once('/'))
        .is_some_and(|(port, path)| {
            port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|port| port != 0)
                && is_plain_path(path)
        })
}

fn is_plain_path(path: &str) -> bool {
    path.len() <= 1024
        && path
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"\\#@\"<>`{}|^".contains(&b))
}
