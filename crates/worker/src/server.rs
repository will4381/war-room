//! Connections: the challenge, membership, commands, live updates and presence.
//!
//! Nothing here survives between two calls except the budgets and the count of downloads below. What a
//! session is comes from its socket's attachment, and what it may do comes from the database, every time.
//! So the runtime can drop this object from memory between any two messages.

mod legacy;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use war_core::{
    Access, Actor, AuthPurpose, Challenge, Change, Command, DomainError, ErrorCode, Id, Millis,
    Result, Store, authorize, create_workspace, decide, is_fingerprint, is_valid_id,
    join_workspace, limits, snippet,
};
use war_identity::{check_identity, new_challenge, verify_invitation, verify_proof};
use war_protocol::{
    ClientMessage, MAX_MESSAGE_BYTES, PROTOCOL_VERSION, PresenceEntry, PresenceUpdate, Query,
    QueryResult, ServerMessage, Sync, Welcome, close, decode, encode,
};

use crate::db::{Committed, Db};
use crate::host::{Host, Socket, Sql};
use crate::release::Asset;

/// Sockets that have not answered their challenge. Beyond this the oldest is dropped, so that strangers
/// cannot collect them.
pub const STRANGERS_MAX: usize = 64;
/// Longest answer to a challenge. A join with its invitation is about 2 KiB.
pub const FIRST_MESSAGE_MAX: usize = 16 * 1024;
/// Connections of one key. Beyond this the oldest is dropped: usually a device that vanished without
/// saying so.
pub const SESSIONS_PER_KEY: usize = 32;
/// Release files being read at once, which bounds the memory they take: about 1 MiB each.
pub const DOWNLOADS_MAX: usize = 8;
/// Requests that one key can send at once, and how many it gets back every second.
const BURST: f64 = 1000.0;
const PER_SECOND: f64 = 50.0;
/// What a request costs that may read much of the workspace, or a part of a release. The largest release
/// has 86 parts, so it fits in one burst.
const EXPENSIVE: f64 = 10.0;

/// This server's failure rather than the peer's, so clients come back.
pub const CLOSE_INTERNAL: u16 = 1011;
pub const CLOSE_TRY_LATER: u16 = 1013;

/// The value of `WAR_WORKSPACE_CREATORS` in local runs. See [`may_found`].
pub const LOCAL_DEVELOPMENT: &str = "local-development";

/// The attachment of a socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    id: Id,
    phase: Phase,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Phase {
    /// Has one attempt to answer. `authority` is the host that the client connected to.
    Challenged {
        challenge: Challenge,
        authority: String,
    },
    Active(Active),
    /// Refused, revoked or gone. Whatever else arrives is ignored.
    Closed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Active {
    /// An old attachment can survive deployment and hibernation.
    #[serde(default)]
    extensions: bool,
    actor: Actor,
    connected_at: Millis,
    /// Receives events and presence.
    live: bool,
    /// Shown to the others if set.
    presence: Option<PresenceUpdate>,
}

pub struct Server<H, S> {
    host: H,
    pub(crate) db: Db<S>,
    /// Who may found workspaces. See [`may_found`].
    founders: String,
    /// Requests left for a key, and when that was. Being forgotten only refills them.
    budgets: RefCell<BTreeMap<Id, (f64, Millis)>>,
    /// Every [`Download`] holds a clone until it is answered or dropped.
    downloads: Rc<()>,
}

/// A query that waits for a file. The runtime reads `asset`, then calls [`Server::downloaded`].
pub struct Download {
    pub asset: Asset,
    request_id: Id,
    _slot: Rc<()>,
}

impl<H: Host, S: Sql> Server<H, S> {
    /// `founders`: the value of `WAR_WORKSPACE_CREATORS`, or empty if it is not set.
    pub fn new(host: H, sql: S, founders: String) -> Self {
        Self {
            host,
            db: Db::new(sql),
            founders,
            budgets: RefCell::default(),
            downloads: Rc::default(),
        }
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    // ------------------------------------------------------------ from the runtime

    /// A socket that was just accepted. Reads and writes no storage, so connecting to a workspace that
    /// does not exist leaves nothing behind.
    ///
    /// `authority` must come from the URL of the upgrade request, never from a header or a message.
    pub fn opened(&self, socket: &H::Socket, workspace_id: &str, authority: &str) -> Result<()> {
        let now = self.host.now();
        self.drop_strangers(now);
        let random = self.host.random()?;
        let id: Id = random[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let nonce = self.host.random()?;
        let challenge = new_challenge(id.clone(), workspace_id.to_owned(), &nonce, now);
        let phase = Phase::Challenged {
            challenge: challenge.clone(),
            authority: authority.to_owned(),
        };
        self.attach(socket, id, phase)?;
        let challenge = ServerMessage::Challenge {
            protocol: PROTOCOL_VERSION,
            challenge,
            server_time: now,
        };
        self.send(socket, &challenge)
    }

    /// Longest frame that this socket may send. Check it before copying the frame.
    pub fn frame_limit(&self, socket: &H::Socket) -> usize {
        match self.session(socket).map(|session| session.phase) {
            Some(Phase::Active(_)) => MAX_MESSAGE_BYTES,
            _ => FIRST_MESSAGE_MAX,
        }
    }

    /// `text` is `None` for a binary frame, or one above the limit.
    ///
    /// Everything is done on return, except for a query that needs a file, which is returned.
    pub fn received(&self, socket: &H::Socket, text: Option<String>) -> Option<Download> {
        let now = self.host.now();
        let limit = self.frame_limit(socket);
        let Some(Session { id, phase }) = self.session(socket) else {
            socket.close(CLOSE_INTERNAL, "session lost");
            return None;
        };
        if let Phase::Closed = phase {
            return None;
        }
        let Some(text) = text.filter(|text| text.len() <= limit) else {
            let why = "expected a shorter text message";
            self.end(socket, &id, close::BAD_MESSAGE, why, now);
            return None;
        };
        match phase {
            Phase::Closed => {}
            Phase::Active(active) => return self.request(socket, &id, active, &text, now),
            Phase::Challenged {
                challenge,
                authority,
            } => {
                // Used up before it is checked, so that a wrong answer cannot be followed by another.
                let entered = self
                    .attach(socket, id.clone(), Phase::Closed)
                    .and_then(|()| self.enter(socket, &id, &challenge, &authority, &text, now));
                if let Err(error) = entered {
                    self.refuse(socket, &id, None, error, now);
                }
            }
        }
        None
    }

    /// Answers a query whose file was read in the meantime. `text` is `None` if there is no such file.
    pub fn downloaded(&self, socket: &H::Socket, download: Download, text: Result<Option<String>>) {
        // The session may have ended since, or its key may have lost access.
        let Some(Session { id, phase }) = self.session(socket) else {
            return;
        };
        let Phase::Active(active) = phase else {
            return;
        };
        let Download {
            asset, request_id, ..
        } = download;
        let (reply_to, now) = (Some(request_id.clone()), self.host.now());
        if self.access(socket, &id, &active, &reply_to, now).is_none() {
            return;
        }
        let answered = text
            .and_then(|text| asset.answer(text))
            .and_then(|result| self.reply(socket, request_id, result));
        if let Err(error) = answered {
            self.error(socket, reply_to, error);
        }
    }

    /// The peer closed the socket, or the connection broke.
    pub fn closed(&self, socket: &H::Socket) {
        if let Some(Session { id, .. }) = self.session(socket)
            && self.forget(socket, &id)
        {
            self.announce(&id, None, self.host.now());
        }
    }

    // ------------------------------------------------------------ entering

    fn enter(
        &self,
        socket: &H::Socket,
        id: &Id,
        challenge: &Challenge,
        authority: &str,
        text: &str,
        now: Millis,
    ) -> Result<()> {
        let message = decode(text)?;
        let (proof, purpose) = match &message {
            ClientMessage::Authenticate { proof, .. } => (proof, AuthPurpose::Authenticate),
            ClientMessage::CreateWorkspace { proof, .. } => (proof, AuthPurpose::CreateWorkspace),
            ClientMessage::JoinWorkspace { proof, .. } => (proof, AuthPurpose::JoinWorkspace),
            ClientMessage::EnrollAgent { proof, .. } => (proof, AuthPurpose::EnrollAgent),
            _ => {
                let why = "answer the challenge first";
                return Err(DomainError::new(ErrorCode::Unauthenticated, why));
            }
        };
        verify_proof(proof, challenge, purpose, now, authority)?;

        // The key is proven from here on. Until here nothing was read or written.
        let extensions = proof.extensions;
        let key = proof.identity.clone();
        let workspace_id = &challenge.workspace_id;
        let (committed, sync) = match message {
            ClientMessage::CreateWorkspace {
                op_id,
                workspace_name,
                member_name,
                device_label,
                restore,
                sync,
                ..
            } => {
                if !may_found(&self.founders, &key.id, authority) {
                    let why = "this server does not let this key create workspaces";
                    return Err(DomainError::forbidden(why));
                }
                // The ID is the only thing a stranger would need to guess.
                if workspace_id.len() < limits::OP_ID_MIN {
                    let why = "choose a random workspace ID of at least 16 characters";
                    return Err(DomainError::invalid(why));
                }
                let committed = self.db.found(op_id, &key.id, now, |op| {
                    create_workspace(
                        &self.db,
                        op,
                        workspace_id,
                        &key,
                        &workspace_name,
                        &member_name,
                        &device_label,
                        restore,
                    )
                })?;
                (Some(committed), sync)
            }
            ClientMessage::JoinWorkspace {
                op_id,
                invitation,
                link_proof,
                member_name,
                device_label,
                sync,
                ..
            } => {
                // A link admits whoever proves its key, and any other invitation only its recipient.
                let recipient = match (&link_proof, invitation.invitation.is_link()) {
                    (None, false) => &key.id,
                    (Some(link), true) => {
                        verify_proof(link, challenge, purpose, now, authority)?;
                        &link.identity.id
                    }
                    _ => return Err(DomainError::forbidden("the invitation link is incomplete")),
                };
                verify_invitation(&invitation, workspace_id, recipient, now)?;
                if !self.db.open(now)? {
                    // What core says in a workspace that exists, so that this does not tell them apart.
                    let why = "invitation is not registered";
                    return Err(DomainError::new(ErrorCode::InviteUnavailable, why));
                }
                let committed = self.db.join(op_id, &key.id, now, |op| {
                    join_workspace(
                        &self.db,
                        op,
                        workspace_id,
                        &key,
                        &invitation,
                        &member_name,
                        &device_label,
                    )
                })?;
                (Some(committed), sync)
            }
            ClientMessage::EnrollAgent {
                pass, label, sync, ..
            } => {
                war_identity::verify_agent_pass(&pass, workspace_id, authority, now)?;
                let unavailable = || {
                    DomainError::new(
                        ErrorCode::InviteUnavailable,
                        "this agent setup code is no longer available",
                    )
                };
                if !self.db.open(now)? {
                    return Err(unavailable());
                }
                let grant = pass.grant;
                // The signed command's actor is the person, never the joining key.
                // Check their membership on every attempt, including a retry after a lost welcome.
                let owner = authorize(&self.db, &grant.owner.id, now).map_err(|_| unavailable())?;
                if !owner.actor.is_human() || owner.actor.member_id != grant.member_id {
                    return Err(unavailable());
                }
                let committed = self.db.command(grant.id, &grant.owner.id, now, |op| {
                    decide(
                        &self.db,
                        op,
                        Command::AuthorizeAgent {
                            identity: key.clone(),
                            label,
                            capabilities: grant.capabilities,
                            expires_at: grant.agent_expires_at,
                        },
                    )
                })?;
                // Reusing the same operation ID is safe only for the first agent key.
                // This check also works after the event's changes have been compacted.
                let event = &committed.event.activity;
                if event.kind != war_core::ActivityKind::IdentityAuthorized
                    || event.subject_id != key.id
                    || event.actor.member_id != grant.member_id
                    || !self.db.identity(&key.id)?.is_some_and(|identity| {
                        identity.kind == war_core::ActorKind::Agent
                            && identity.member_id == grant.member_id
                    })
                {
                    return Err(unavailable());
                }
                // A lost welcome can lead to another proof for the same pass.
                // Existing live sessions already observed its authorization.
                ((!committed.duplicate).then_some(committed), sync)
            }
            ClientMessage::Authenticate { sync, .. } => (None, sync),
            _ => (None, Sync::None),
        };

        let welcomed = self.welcome(socket, id, &key.id, sync, now, extensions);
        // Committed, so the others learn of it even if the new session is already gone.
        if let Some(committed) = &committed {
            self.publish(id, committed, now);
        }
        if let Some(entry) = entry(id, &welcomed?) {
            self.announce(id, Some(entry), now);
        }
        Ok(())
    }

    fn welcome(
        &self,
        socket: &H::Socket,
        id: &Id,
        key: &str,
        sync: Sync,
        now: Millis,
        extensions: bool,
    ) -> Result<Active> {
        // One answer for both, so that strangers cannot find out which workspaces exist.
        let stranger = || DomainError::new(ErrorCode::Unauthenticated, "unknown workspace or key");
        if !self.db.open(now)? {
            return Err(stranger());
        }
        let access = authorize(&self.db, key, now).map_err(|error| match error.code {
            ErrorCode::Unauthenticated => stranger(),
            _ => error,
        })?;
        let lost = || DomainError::internal("a record of this session is missing");
        let member = self.db.member(&access.actor.member_id)?.ok_or_else(lost)?;
        let identity = self.db.identity(key)?.ok_or_else(lost)?;
        let workspace = self.db.workspace()?.ok_or_else(lost)?;

        self.drop_surplus(key, now);
        let live = sync != Sync::None;
        let active = Active {
            extensions,
            actor: access.actor,
            connected_at: now,
            live,
            presence: live.then(PresenceUpdate::default),
        };
        self.attach(socket, id.clone(), Phase::Active(active.clone()))?;
        let welcome = Welcome {
            session_id: id.clone(),
            workspace,
            member,
            identity,
            seq: self.db.seq()?,
            server_time: now,
            presence: if live { self.present(id) } else { vec![] },
        };
        self.send(socket, &ServerMessage::Welcome(Box::new(welcome)))?;
        self.catch_up(socket, &active, sync, now)?;
        Ok(active)
    }

    /// Makes room for another socket that has not proven anything.
    fn drop_strangers(&self, now: Millis) {
        let mut waiting = vec![];
        for socket in self.host.sockets() {
            if let Some(Session { id, phase }) = self.session(&socket)
                && let Phase::Challenged { challenge, .. } = phase
            {
                waiting.push((challenge.expires_at, id, socket));
            }
        }
        waiting.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let surplus = (waiting.len() + 1).saturating_sub(STRANGERS_MAX);
        for (n, (expires_at, id, socket)) in waiting.iter().enumerate() {
            if n < surplus || *expires_at <= now {
                self.cut(
                    socket,
                    id,
                    close::UNAUTHENTICATED,
                    "the challenge was not answered",
                );
            }
        }
    }

    /// Makes room for another connection of this key.
    fn drop_surplus(&self, key: &str, now: Millis) {
        let mut own = self.active();
        own.retain(|(_, _, active)| active.actor.identity_id == key);
        own.sort_by(|(_, a, x), (_, b, y)| (x.connected_at, a).cmp(&(y.connected_at, b)));
        let surplus = (own.len() + 1).saturating_sub(SESSIONS_PER_KEY);
        for (socket, id, _) in &own[..surplus] {
            self.end(
                socket,
                id,
                CLOSE_TRY_LATER,
                "too many connections with this key",
                now,
            );
        }
    }

    // ------------------------------------------------------------ requests

    fn request(
        &self,
        socket: &H::Socket,
        id: &Id,
        active: Active,
        text: &str,
        now: Millis,
    ) -> Option<Download> {
        let message: ClientMessage = match decode(text) {
            Ok(message) => message,
            // From a newer client, perhaps. It should at least learn which request failed.
            Err(error) => {
                match request_id(text) {
                    Some(request_id) => self.error(socket, Some(request_id), error),
                    None => self.end(socket, id, close::BAD_MESSAGE, &error.message, now),
                }
                return None;
            }
        };
        let (reply_to, cost) = match &message {
            ClientMessage::Command { op_id, .. } => (Some(op_id.clone()), 1.0),
            ClientMessage::StageFile { request_id, .. } => (Some(request_id.clone()), EXPENSIVE),
            ClientMessage::Query { request_id, query } => {
                let cost = match query {
                    Query::Inbox { .. }
                    | Query::Ops
                    | Query::Strategy
                    | Query::Intel
                    | Query::Status
                    | Query::Tasks(_)
                    | Query::Search { .. }
                    | Query::FilePart { .. }
                    | Query::Release { .. }
                    | Query::ReleasePart { .. } => EXPENSIVE,
                    _ => 1.0,
                };
                (Some(request_id.clone()), cost)
            }
            ClientMessage::Resync { .. } => (None, EXPENSIVE),
            _ => (None, 1.0),
        };
        if reply_to.as_ref().is_some_and(|id| !is_valid_id(id)) {
            self.end(socket, id, close::BAD_MESSAGE, "malformed request ID", now);
            return None;
        }
        let access = self.access(socket, id, &active, &reply_to, now)?;
        if !self.spend(&active.actor.identity_id, cost, now) {
            let why = "too many requests; wait a moment";
            self.error(
                socket,
                reply_to,
                DomainError::new(ErrorCode::RateLimited, why),
            );
            return None;
        }

        let done = match message {
            ClientMessage::StageFile {
                request_id,
                file_id,
                index,
                data,
            } => self
                .db
                .stage_file(&access, &file_id, index, data, now)
                .and_then(|_| self.reply(socket, request_id, QueryResult::Staged)),
            ClientMessage::Command { op_id, command } => {
                self.command(socket, id, &active, op_id, command, now)
            }
            ClientMessage::Query {
                request_id,
                query: query @ (Query::Release { .. } | Query::ReleasePart { .. }),
            } => match self.download(&access, request_id, &query) {
                Ok(download) => return Some(download),
                Err(error) => Err(error),
            },
            ClientMessage::Query {
                request_id,
                query: Query::Ops,
            } => self
                .db
                .send_ops(|part| self.reply(socket, request_id.clone(), part)),
            ClientMessage::Query { request_id, query } => {
                self.db.query(&access, query, now).and_then(|mut result| {
                    if !active.extensions {
                        legacy::query(&mut result)?;
                    }
                    self.reply(socket, request_id, result)
                })
            }
            ClientMessage::Resync { sync } => match self.resync(socket, id, active, sync, now) {
                Ok(()) => Ok(()),
                Err(error) => {
                    // Part of it may be missing, so the client has to start over.
                    self.error(socket, None, error);
                    self.end(socket, id, CLOSE_INTERNAL, "could not catch up", now);
                    return None;
                }
            },
            ClientMessage::Presence(mut update) => {
                update.task_id = update.task_id.filter(|id| is_valid_id(id));
                update.objective_id = update.objective_id.filter(|id| is_valid_id(id));
                self.show(socket, id, active, Some(update), now)
            }
            ClientMessage::Authenticate { .. }
            | ClientMessage::CreateWorkspace { .. }
            | ClientMessage::JoinWorkspace { .. }
            | ClientMessage::EnrollAgent { .. } => {
                self.end(socket, id, close::BAD_MESSAGE, "already authenticated", now);
                return None;
            }
        };
        if let Err(error) = done {
            self.error(socket, reply_to, error);
        }
        None
    }

    /// What this session may do now. If that is nothing, it has been told.
    fn access(
        &self,
        socket: &H::Socket,
        id: &Id,
        active: &Active,
        reply_to: &Option<Id>,
        now: Millis,
    ) -> Option<Access> {
        let key = &active.actor.identity_id;
        let access = self
            .db
            .open(now)
            .and_then(|_| authorize(&self.db, key, now));
        match access {
            Ok(access) => return Some(access),
            // The answer comes before the close, so that the sender knows it did not happen.
            Err(error) if lost_access(&error) => {
                self.refuse(socket, id, reply_to.clone(), error, now);
            }
            Err(error) => self.error(socket, reply_to.clone(), error),
        }
        None
    }

    fn download(&self, access: &Access, request_id: Id, query: &Query) -> Result<Download> {
        if !access.actor.is_human() {
            return Err(DomainError::forbidden("people only"));
        }
        let asset = Asset::of(query)?;
        // One is the server's own.
        if Rc::strong_count(&self.downloads) > DOWNLOADS_MAX {
            let why = "too many downloads; wait a moment";
            return Err(DomainError::new(ErrorCode::RateLimited, why));
        }
        Ok(Download {
            asset,
            request_id,
            _slot: self.downloads.clone(),
        })
    }

    fn reply(&self, socket: &H::Socket, request_id: Id, result: QueryResult) -> Result<()> {
        let result = Box::new(result);
        self.send(socket, &ServerMessage::Reply { request_id, result })
    }

    fn command(
        &self,
        socket: &H::Socket,
        id: &Id,
        active: &Active,
        op_id: Id,
        command: Command,
        now: Millis,
    ) -> Result<()> {
        let committed = self
            .db
            .command(op_id, &active.actor.identity_id, now, |op| {
                self.check_signatures(&command, now)?;
                decide(&self.db, op, command)
            })?;

        // Committed. A socket that fails from here on misses its answer, and asks again when it is back.
        let mut event = committed.event.clone();
        if !active.extensions {
            legacy::event(&mut event);
        }
        let ack = ServerMessage::Ack {
            event,
            duplicate: committed.duplicate,
        };
        self.delivered(self.send(socket, &ack));
        if committed.duplicate {
            return Ok(());
        }
        if !committed.whole && active.live {
            self.delivered(self.catch_up(socket, active, Sync::Snapshot, now));
        }
        self.publish(id, &committed, now);
        Ok(())
    }

    /// The cryptography that core leaves to its caller.
    fn check_signatures(&self, command: &Command, now: Millis) -> Result<()> {
        match command {
            Command::CreateInvite { invitation } => {
                let workspace = self.db.workspace()?;
                let workspace = workspace.ok_or_else(|| DomainError::not_found("workspace"))?;
                let recipient_id = &invitation.invitation.recipient_id;
                verify_invitation(invitation, &workspace.id, recipient_id, now)?;
            }
            Command::AuthorizeDevice { identity, .. }
            | Command::AuthorizeAgent { identity, .. } => {
                check_identity(identity)?;
            }
            Command::ReplaceKey { replacement, .. } => check_identity(replacement)?,
            Command::Restore { changes, .. } => {
                // Core refuses longer ones.
                for change in changes.iter().take(limits::RESTORE_RECORDS) {
                    if let Change::Identity(identity) = change {
                        check_identity(&identity.public)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn resync(
        &self,
        socket: &H::Socket,
        id: &Id,
        mut active: Active,
        sync: Sync,
        now: Millis,
    ) -> Result<()> {
        let was_live = std::mem::replace(&mut active.live, sync != Sync::None);
        let live = active.live;
        let presence = live.then(|| active.presence.clone().unwrap_or_default());
        self.show(socket, id, active.clone(), presence, now)?;
        if live && !was_live {
            // Its welcome did not list them.
            for entry in self.present(id) {
                let session_id = entry.session_id.clone();
                let entry = Some(entry);
                self.send(socket, &ServerMessage::Presence { session_id, entry })?;
            }
        }
        self.catch_up(socket, &active, sync, now)
    }

    fn catch_up(&self, socket: &H::Socket, active: &Active, sync: Sync, now: Millis) -> Result<()> {
        match sync {
            Sync::None => Ok(()),
            Sync::Since(seq) if self.db.can_replay(seq)? => {
                self.db.replay(seq, &mut |mut events| {
                    if !active.extensions {
                        events.iter_mut().for_each(legacy::event);
                    }
                    self.send(socket, &ServerMessage::Events { events })
                })
            }
            Sync::Since(_) | Sync::Snapshot => {
                self.db.snapshot(&active.actor, now, &mut |mut page| {
                    if !active.extensions {
                        legacy::snapshot(&mut page);
                    }
                    self.send(socket, &ServerMessage::Snapshot(page))
                })
            }
        }
    }

    /// Takes `cost` from the budget of this key, if there is enough.
    fn spend(&self, key: &str, cost: f64, now: Millis) -> bool {
        let mut budgets = self.budgets.borrow_mut();
        let (left, at) = budgets.entry(key.to_owned()).or_insert((BURST, now));
        let earned = now.saturating_sub(*at).max(0) as f64 / 1000.0 * PER_SECOND;
        (*left, *at) = ((*left + earned).min(BURST), now);
        let enough = *left >= cost;
        if enough {
            *left -= cost;
        }
        enough
    }

    // ------------------------------------------------------------ live updates

    /// Tells every live session but the one that caused it.
    pub(crate) fn publish(&self, issuer: &str, committed: &Committed, now: Millis) {
        let text = encode(&ServerMessage::Events {
            events: vec![committed.event.clone()],
        });
        // Only pay for a second encoding if there is a connected old client.
        let old = std::cell::OnceCell::new();
        self.broadcast(issuer, now, |socket, active| {
            let frame = if active.extensions {
                &text
            } else {
                old.get_or_init(|| {
                    let mut event = committed.event.clone();
                    legacy::event(&mut event);
                    encode(&ServerMessage::Events {
                        events: vec![event],
                    })
                })
            };
            match frame {
                Ok(text) if committed.whole => socket.send(text),
                _ => self.catch_up(socket, active, Sync::Snapshot, now),
            }
        });
    }

    /// Tells the others how this session is shown now. `None`: it left.
    fn announce(&self, id: &Id, entry: Option<PresenceEntry>, now: Millis) {
        let session_id = id.clone();
        match encode(&ServerMessage::Presence { session_id, entry }) {
            Ok(text) => self.broadcast(id, now, |socket, _| socket.send(&text)),
            Err(error) => self.host.log(&error.message),
        }
    }

    /// Calls `deliver` for every live session but `except`. First checks every session, that one
    /// included: whoever has lost access is cut off and receives nothing more, and the others then learn
    /// who left.
    ///
    /// Cutting somebody off never broadcasts by itself, so this runs once however many have to go.
    fn broadcast(
        &self,
        except: &str,
        now: Millis,
        deliver: impl Fn(&H::Socket, &Active) -> Result<()>,
    ) {
        let mut access: BTreeMap<Id, Result<()>> = BTreeMap::new();
        let (mut live, mut left) = (vec![], vec![]);
        for (socket, id, active) in self.active() {
            let key = active.actor.identity_id.clone();
            let check = |key: &Id| authorize(&self.db, key, now).map(drop);
            match access.entry(key).or_insert_with_key(check) {
                Ok(()) if active.live => live.push((socket, id, active)),
                Ok(()) => {}
                Err(error) if lost_access(error) => {
                    if self.cut(&socket, &id, close::REVOKED, &error.message) {
                        let (session_id, entry) = (id, None);
                        left.extend(encode(&ServerMessage::Presence { session_id, entry }));
                    }
                }
                // Not knowing is no reason to end a session, nor to tell it anything.
                Err(error) => self.host.log(&error.message),
            }
        }
        for (socket, id, active) in &live {
            // Whoever misses this notices the gap at the next event, or reconnects.
            if id != except {
                self.delivered(deliver(socket, active));
            }
            self.delivered(left.iter().try_for_each(|text| socket.send(text)));
        }
    }

    /// Everybody who is shown, except this session.
    fn present(&self, except: &str) -> Vec<PresenceEntry> {
        let mut entries = vec![];
        for (_, id, active) in self.active() {
            if id != except {
                entries.extend(entry(&id, &active));
            }
        }
        entries
    }

    /// Stores the session with this presence, and tells the others if that is new.
    fn show(
        &self,
        socket: &H::Socket,
        id: &Id,
        mut active: Active,
        presence: Option<PresenceUpdate>,
        now: Millis,
    ) -> Result<()> {
        let changed = active.presence != presence;
        active.presence = presence;
        let entry = entry(id, &active);
        self.attach(socket, id.clone(), Phase::Active(active))?;
        if changed {
            self.announce(id, entry, now);
        }
        Ok(())
    }

    // ------------------------------------------------------------ endings

    /// Says why, and closes.
    fn refuse(
        &self,
        socket: &H::Socket,
        id: &Id,
        reply_to: Option<Id>,
        error: DomainError,
        now: Millis,
    ) {
        let (code, reason) = match error.code {
            ErrorCode::Revoked => (close::REVOKED, error.message.clone()),
            ErrorCode::Internal => (CLOSE_INTERNAL, "the server failed".to_owned()),
            _ => (close::UNAUTHENTICATED, error.message.clone()),
        };
        self.error(socket, reply_to, error);
        self.end(socket, id, code, &reason, now);
    }

    /// Closes a session, and tells the others if they saw it.
    fn end(&self, socket: &H::Socket, id: &Id, code: u16, reason: &str, now: Millis) {
        if self.cut(socket, id, code, reason) {
            self.announce(id, None, now);
        }
    }

    /// Closes a session. Returns whether the others saw it, and so have to be told.
    fn cut(&self, socket: &H::Socket, id: &Id, code: u16, reason: &str) -> bool {
        let shown = self.forget(socket, id);
        socket.close(code, &snippet(reason, 120));
        shown
    }

    /// Marks a session as over. Returns whether the others saw it, and so have to be told.
    fn forget(&self, socket: &H::Socket, id: &Id) -> bool {
        let shown = match self.session(socket).map(|session| session.phase) {
            Some(Phase::Active(active)) => active.presence.is_some(),
            _ => false,
        };
        self.delivered(self.attach(socket, id.clone(), Phase::Closed));
        shown
    }

    // ------------------------------------------------------------ sockets

    fn session(&self, socket: &H::Socket) -> Option<Session> {
        serde_json::from_str(&socket.attachment()?).ok()
    }

    /// Every session that got in and has not ended.
    fn active(&self) -> Vec<(H::Socket, Id, Active)> {
        let mut found = vec![];
        for socket in self.host.sockets() {
            if let Some(Session { id, phase }) = self.session(&socket)
                && let Phase::Active(active) = phase
            {
                found.push((socket, id, active));
            }
        }
        found
    }

    fn attach(&self, socket: &H::Socket, id: Id, phase: Phase) -> Result<()> {
        socket.attach(&encode(&Session { id, phase })?)
    }

    fn send(&self, socket: &H::Socket, message: &ServerMessage) -> Result<()> {
        let text = encode(message)?;
        if text.len() > MAX_MESSAGE_BYTES {
            let why = "the answer is too large for one message";
            return Err(DomainError::new(ErrorCode::LimitExceeded, why));
        }
        socket.send(&text)
    }

    /// Internal errors are for the log. Their text can name parts of this server.
    fn error(&self, socket: &H::Socket, reply_to: Option<Id>, mut error: DomainError) {
        if error.code == ErrorCode::Internal {
            self.host.log(&error.message);
            error.message = "the server failed; try again".into();
        }
        self.delivered(self.send(socket, &ServerMessage::Error { reply_to, error }));
    }

    /// For sending to a peer that may be gone, which is nobody's fault.
    fn delivered(&self, result: Result<()>) {
        if let Err(error) = result {
            self.host.log(&error.message);
        }
    }
}

/// How the others see a session.
fn entry(id: &Id, active: &Active) -> Option<PresenceEntry> {
    let presence = active.presence.as_ref()?;
    Some(PresenceEntry {
        session_id: id.clone(),
        actor: active.actor.clone(),
        status: presence.status,
        objective_id: presence.objective_id.clone(),
        task_id: presence.task_id.clone(),
        connected_at: active.connected_at,
    })
}

fn lost_access(error: &DomainError) -> bool {
    matches!(error.code, ErrorCode::Revoked | ErrorCode::Unauthenticated)
}

/// Whether `key` may found a workspace. `founders` lists key fingerprints, separated by commas or
/// whitespace. An empty list, or one with anything else in it, admits nobody, so that a mistake cannot open
/// the server.
///
/// [`LOCAL_DEVELOPMENT`] instead admits everybody whose connection was made to an address of this computer.
/// Deployed Workers are never reached by such a URL.
pub fn may_found(founders: &str, key: &str, authority: &str) -> bool {
    if founders == LOCAL_DEVELOPMENT {
        return is_loopback(authority);
    }
    let separator = |c: char| c == ',' || c.is_whitespace();
    let listed: Vec<&str> = founders
        .split(separator)
        .filter(|id| !id.is_empty())
        .collect();
    listed.iter().all(|id| is_fingerprint(id)) && listed.contains(&key)
}

/// An address such as `127.0.0.1:8787` or `[::1]`, but no name: a name can point anywhere.
fn is_loopback(authority: &str) -> bool {
    let with_port = authority.parse().map(|address: SocketAddr| address.ip());
    let host = authority
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'));
    let ip = with_port.or_else(|_| host.unwrap_or(authority).parse());
    ip.is_ok_and(|ip: IpAddr| ip.is_loopback())
}

/// The ID of a request that this version cannot read.
fn request_id(text: &str) -> Option<Id> {
    let message: serde_json::Value = serde_json::from_str(text).ok()?;
    let (_, fields) = message.as_object()?.iter().next()?;
    let id = fields.get("op_id").or_else(|| fields.get("request_id"))?;
    id.as_str().filter(|id| is_valid_id(id)).map(Into::into)
}
