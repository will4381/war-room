//! Everything but `runtime`, on SQLite with the limits of the Workers runtime, and with sockets that record
//! what they are sent.
//!
//! Every call gets a new [`Server`], as if the object had been evicted in between, so nothing here can
//! depend on its memory.

mod attachments;
mod enrollment;
mod extensions;
mod webhooks;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use rusqlite::limits::Limit;
use rusqlite::types::{Value as Sqlite, ValueRef};
use war_core::*;
use war_identity::PrivateIdentity;
use war_protocol::*;

use crate::db::Db;
use crate::host::{Host, Row, Socket, Sql, Value};
use crate::server::{
    CLOSE_TRY_LATER, DOWNLOADS_MAX, Download, FIRST_MESSAGE_MAX, LOCAL_DEVELOPMENT,
    SESSIONS_PER_KEY, STRANGERS_MAX, Server, may_found,
};
use crate::{Route, route};

const MINUTE: Millis = 60_000;
const DAY: Millis = 24 * 60 * MINUTE;
const AUTHORITY: &str = "127.0.0.1:8787";
const WORKSPACE: &str = "workspace-0123456789";

// ---------------------------------------------------------------- the runtime

#[derive(Default)]
struct Wire {
    attachment: RefCell<Option<String>>,
    sent: RefCell<Vec<String>>,
    closed: RefCell<Option<(u16, String)>>,
}

impl Socket for Rc<Wire> {
    fn attachment(&self) -> Option<String> {
        self.attachment.borrow().clone()
    }
    fn attach(&self, text: &str) -> Result<()> {
        assert!(text.len() < 16_000, "too large for an attachment");
        self.attachment.replace(Some(text.to_owned()));
        Ok(())
    }
    fn send(&self, text: &str) -> Result<()> {
        if self.closed.borrow().is_some() {
            return Err(DomainError::internal("already closed"));
        }
        assert!(
            text.len() <= MAX_MESSAGE_BYTES,
            "frame of {} bytes",
            text.len()
        );
        self.sent.borrow_mut().push(text.to_owned());
        Ok(())
    }
    fn close(&self, code: u16, reason: &str) {
        assert!(reason.len() <= 123, "the runtime refuses longer reasons");
        self.closed
            .borrow_mut()
            .get_or_insert((code, reason.to_owned()));
    }
}

#[derive(Clone)]
struct World(Rc<Inner>);

struct Inner {
    sqlite: rusqlite::Connection,
    /// Never shrinks: the runtime can also list sockets that are closing.
    sockets: RefCell<Vec<Rc<Wire>>>,
    now: Cell<Millis>,
    count: Cell<u64>,
    founders: RefCell<String>,
    statements: RefCell<Vec<String>>,
    /// Statements that contain this fail.
    broken: Cell<Option<&'static str>>,
}

impl Host for World {
    type Socket = Rc<Wire>;

    fn sockets(&self) -> Vec<Rc<Wire>> {
        self.0.sockets.borrow().clone()
    }
    fn now(&self) -> Millis {
        self.0.now.get()
    }
    fn random(&self) -> Result<[u8; 32]> {
        let mut bytes = [7; 32];
        bytes[..8].copy_from_slice(&self.next().to_be_bytes());
        Ok(bytes)
    }
    fn log(&self, _: &str) {}
}

impl Sql for World {
    type Rows = std::vec::IntoIter<Result<Row>>;

    fn query(&self, sql: &str, params: Vec<Value>) -> Result<Self::Rows> {
        self.0.statements.borrow_mut().push(sql.to_owned());
        if self.0.broken.get().is_some_and(|text| sql.contains(text)) {
            return Err(DomainError::internal("disk of host-17 failed"));
        }
        let params = params.into_iter().map(|value| match value {
            Value::Null => Sqlite::Null,
            // Every number in JavaScript is a double.
            Value::Integer(number) => Sqlite::Real(number as f64),
            Value::Text(text) => Sqlite::Text(text),
        });
        let mut statement = self.0.sqlite.prepare(sql).map_err(refused)?;
        let columns = statement.column_count();
        let read = |row: &rusqlite::Row| {
            let value = |n| {
                Ok(match row.get_ref(n)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(number) => Value::Integer(number),
                    ValueRef::Text(text) => Value::Text(String::from_utf8_lossy(text).into()),
                    other => panic!("unexpected {other:?} from {sql}"),
                })
            };
            (0..columns).map(value).collect::<rusqlite::Result<Row>>()
        };
        let rows = statement
            .query_map(rusqlite::params_from_iter(params), read)
            .map_err(refused)?;
        let rows: Vec<Result<Row>> = rows.map(|row| row.map_err(refused)).collect();
        Ok(rows.into_iter())
    }

    fn script(&self, sql: &str) -> Result<()> {
        self.0.statements.borrow_mut().push(sql.to_owned());
        self.0.sqlite.execute_batch(sql).map_err(refused)
    }

    fn transaction<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        self.script("SAVEPOINT t")?;
        let result = work();
        self.script(if result.is_ok() {
            "RELEASE t"
        } else {
            "ROLLBACK TO t; RELEASE t"
        })?;
        result
    }
}

fn refused(error: rusqlite::Error) -> DomainError {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::ConstraintViolation) => DomainError::conflict(error.to_string()),
        _ => panic!("{error}"),
    }
}

impl World {
    fn new() -> Self {
        let sqlite = rusqlite::Connection::open_in_memory().unwrap();
        sqlite.pragma_update(None, "foreign_keys", true).unwrap();
        for (limit, value) in [
            (Limit::SQLITE_LIMIT_LENGTH, 2_100_000),
            (Limit::SQLITE_LIMIT_SQL_LENGTH, 100_000),
            (Limit::SQLITE_LIMIT_COLUMN, 100),
            (Limit::SQLITE_LIMIT_EXPR_DEPTH, 100),
            (Limit::SQLITE_LIMIT_COMPOUND_SELECT, 5),
            (Limit::SQLITE_LIMIT_FUNCTION_ARG, 32),
            (Limit::SQLITE_LIMIT_VARIABLE_NUMBER, 100),
            (Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, 50),
        ] {
            sqlite.set_limit(limit, value).unwrap();
        }
        Self(Rc::new(Inner {
            sqlite,
            sockets: RefCell::default(),
            now: Cell::new(1_800_000_000_000),
            count: Cell::new(0),
            founders: RefCell::new(LOCAL_DEVELOPMENT.into()),
            statements: RefCell::default(),
            broken: Cell::default(),
        }))
    }
    fn next(&self) -> u64 {
        self.0.count.set(self.0.count.get() + 1);
        self.0.count.get()
    }
    fn op(&self) -> Id {
        format!("op-{:016}", self.next())
    }
    fn wait(&self, ms: Millis) {
        self.0.now.set(self.now() + ms);
    }
    fn server(&self) -> Server<World, World> {
        Server::new(self.clone(), self.clone(), self.0.founders.borrow().clone())
    }
    fn db(&self) -> Db<World> {
        Db::new(self.clone())
    }
    fn count(&self, table: &str) -> i64 {
        let sql = format!("SELECT count(*) FROM {table}");
        self.0.sqlite.query_row(&sql, [], |row| row.get(0)).unwrap()
    }
    /// Statements since the last call.
    fn statements(&self) -> Vec<String> {
        self.0.statements.take()
    }

    // ------------------------------------------------------------ clients

    fn dial(&self, key: &Rc<PrivateIdentity>) -> Peer {
        self.dial_at(key, WORKSPACE, AUTHORITY)
    }
    fn dial_at(&self, key: &Rc<PrivateIdentity>, workspace_id: &str, authority: &str) -> Peer {
        let socket = Rc::new(Wire::default());
        self.0.sockets.borrow_mut().push(socket.clone());
        self.server()
            .opened(&socket, workspace_id, authority)
            .unwrap();
        let mut peer = Peer {
            world: self.clone(),
            key: key.clone(),
            socket,
            challenge: None,
            state: State::default(),
            presence: BTreeMap::new(),
        };
        let first = peer.read();
        let [
            ServerMessage::Challenge {
                protocol: 1,
                challenge,
                ..
            },
        ] = &first[..]
        else {
            panic!("expected a challenge, not {first:?}");
        };
        peer.challenge = Some(challenge.clone());
        peer
    }
    fn login(&self, key: &Rc<PrivateIdentity>, sync: Sync) -> Peer {
        let mut peer = self.dial(key);
        if let Sync::Since(seq) = sync {
            peer.state.seq = seq;
        }
        peer.say(&peer.authenticate(sync));
        peer.welcomed();
        peer
    }
    fn found(&self) -> Peer {
        let mut peer = self.dial(&person());
        peer.say(&peer.create(false));
        peer.welcomed();
        peer
    }
}

fn person() -> Rc<PrivateIdentity> {
    Rc::new(PrivateIdentity::ephemeral(ActorKind::Human).unwrap())
}
fn agent() -> Rc<PrivateIdentity> {
    Rc::new(PrivateIdentity::ephemeral(ActorKind::Agent).unwrap())
}

/// A client: applies what it receives as the real one does, and fails on any gap.
struct Peer {
    world: World,
    key: Rc<PrivateIdentity>,
    socket: Rc<Wire>,
    challenge: Option<Challenge>,
    state: State,
    presence: BTreeMap<Id, PresenceEntry>,
}

impl Peer {
    fn id(&self) -> &str {
        &self.key.public().id
    }
    fn actor(&self) -> Actor {
        self.state.identities[self.id()].actor()
    }
    fn closed(&self) -> Option<u16> {
        self.socket.closed.borrow().as_ref().map(|(code, _)| *code)
    }
    fn say(&self, message: &ClientMessage) {
        self.say_text(&encode(message).unwrap());
    }
    fn say_text(&self, text: &str) {
        self.world
            .server()
            .received(&self.socket, Some(text.to_owned()));
    }
    /// What arrived since the last call.
    fn read(&mut self) -> Vec<ServerMessage> {
        let messages: Vec<ServerMessage> = self
            .socket
            .sent
            .take()
            .iter()
            .map(|text| decode(text).unwrap())
            .collect();
        for message in &messages {
            match message {
                ServerMessage::Welcome(welcome) => {
                    let entries = welcome.presence.iter();
                    self.presence = entries.map(|e| (e.session_id.clone(), e.clone())).collect();
                }
                ServerMessage::Snapshot(page) => drop(self.state.load_page(page.clone())),
                ServerMessage::Events { events } => {
                    for event in events {
                        assert_eq!(self.state.apply(event), Applied::Applied, "{event:?}");
                    }
                }
                ServerMessage::Ack {
                    event,
                    duplicate: false,
                } if self.state.seq > 0 => {
                    assert_eq!(self.state.apply(event), Applied::Applied, "{event:?}");
                }
                ServerMessage::Presence { session_id, entry } => match entry {
                    Some(entry) => drop(self.presence.insert(session_id.clone(), entry.clone())),
                    None => drop(self.presence.remove(session_id)),
                },
                _ => {}
            }
        }
        messages
    }
    fn welcomed(&mut self) {
        let messages = self.read();
        assert!(
            matches!(messages[0], ServerMessage::Welcome(_)),
            "{messages:?}"
        );
    }
    /// The error that ended the connection, and the close code.
    fn refused(&mut self) -> (ErrorCode, String, u16) {
        let messages = self.read();
        let [
            ServerMessage::Error {
                reply_to: None,
                error,
            },
        ] = &messages[..]
        else {
            panic!("expected one error, not {messages:?}");
        };
        (
            error.code,
            error.message.clone(),
            self.closed().expect("still open"),
        )
    }

    fn proof(&self, purpose: AuthPurpose) -> AuthProof {
        self.proof_for(purpose, AUTHORITY)
    }
    fn proof_for(&self, purpose: AuthPurpose, authority: &str) -> AuthProof {
        let challenge = self.challenge.as_ref().unwrap();
        self.key
            .prove(challenge, &challenge.workspace_id, purpose, authority)
            .unwrap()
    }
    fn authenticate(&self, sync: Sync) -> ClientMessage {
        let proof = self.proof(AuthPurpose::Authenticate);
        ClientMessage::Authenticate { proof, sync }
    }
    fn create(&self, restore: bool) -> ClientMessage {
        ClientMessage::CreateWorkspace {
            proof: self.proof(AuthPurpose::CreateWorkspace),
            op_id: self.world.op(),
            workspace_name: "Ops".into(),
            member_name: "Ada".into(),
            device_label: "laptop".into(),
            restore,
            sync: Sync::Snapshot,
        }
    }
    fn join(&self, invitation: SignedInvitation, sync: Sync) -> ClientMessage {
        ClientMessage::JoinWorkspace {
            proof: self.proof(AuthPurpose::JoinWorkspace),
            op_id: self.world.op(),
            invitation,
            link_proof: None,
            member_name: "Grace".into(),
            device_label: "phone".into(),
            sync,
        }
    }

    fn command(&mut self, op_id: &str, command: Command) -> Result<(Event, bool)> {
        self.read();
        self.say(&ClientMessage::Command {
            op_id: op_id.to_owned(),
            command,
        });
        let mut answers = vec![];
        for message in self.read() {
            match message {
                ServerMessage::Ack { event, duplicate } => answers.push(Ok((event, duplicate))),
                ServerMessage::Error {
                    reply_to: Some(id),
                    error,
                } if id == op_id => {
                    answers.push(Err(error));
                }
                ServerMessage::Presence { .. } | ServerMessage::Snapshot(_) => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(answers.len(), 1, "one answer to each command");
        answers.remove(0)
    }
    fn run(&mut self, command: Command) -> Result<Event> {
        let op_id = self.world.op();
        self.command(&op_id, command).map(|(event, _)| event)
    }
    fn task(&mut self, title: &str) -> Id {
        self.run(new_task(title, "", None)).unwrap().op_id
    }
    fn ask(&mut self, query: Query) -> Result<QueryResult> {
        self.read();
        self.say(&ClientMessage::Query {
            request_id: "q".into(),
            query,
        });
        match self.read().remove(0) {
            ServerMessage::Reply { result, .. } => Ok(*result),
            ServerMessage::Error { error, .. } => Err(error),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn invitation(&self, op_id: &str, recipient: &PrivateIdentity) -> SignedInvitation {
        let invitation = Invitation {
            id: op_id.to_owned(),
            workspace_id: WORKSPACE.into(),
            workspace_name: "Ops".into(),
            endpoint: "https://war.example.com".into(),
            inviter: self.key.public().clone(),
            recipient_id: recipient.public().id.clone(),
            role: Role::Member,
            issued_at: self.world.now(),
            expires_at: self.world.now() + DAY,
            link_from: None,
        };
        self.key.sign_invitation(invitation).unwrap()
    }
    /// Invites somebody, who joins and follows the workspace.
    fn admit(&mut self) -> Peer {
        let mut peer = self.world.dial(&person());
        let op_id = self.world.op();
        let invitation = self.invitation(&op_id, &peer.key);
        self.command(
            &op_id,
            Command::CreateInvite {
                invitation: invitation.clone(),
            },
        )
        .unwrap();
        peer.say(&peer.join(invitation, Sync::Snapshot));
        peer.welcomed();
        self.read();
        peer
    }
    fn delegate(&mut self, expires_at: Option<Millis>) -> Rc<PrivateIdentity> {
        let key = agent();
        self.run(Command::AuthorizeAgent {
            identity: key.public().clone(),
            label: "bot".into(),
            capabilities: Capability::all(),
            expires_at,
        })
        .unwrap();
        key
    }
}

fn new_task(title: &str, body: &str, assignee: Option<Target>) -> Command {
    Command::CreateTask {
        title: title.into(),
        body: body.into(),
        project_id: None,
        priority: Priority::Normal,
        assignee,
    }
}
fn claim(task_id: &str) -> Command {
    Command::ClaimTask {
        task_id: task_id.into(),
        lease_ms: None,
    }
}
fn code<T>(result: Result<T>) -> ErrorCode {
    result.err().expect("an error").code
}

// ---------------------------------------------------------------- getting in

#[test]
fn routes() {
    let ask = |method: &str, path: &str, headers: &[(&str, &str)]| {
        let found = |name: &str| {
            headers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        };
        match route(method, path, found) {
            Route::Health => 200,
            Route::Workspace(id) => {
                assert_eq!(id, WORKSPACE);
                101
            }
            Route::Refuse(status, _) => status,
        }
    };
    let upgrade = [("upgrade", "WebSocket"), ("sec-websocket-version", "13")];
    let path = &workspace_path(WORKSPACE);
    assert_eq!(ask("GET", path, &upgrade), 101);
    assert_eq!(ask("GET", path, &[]), 426);
    assert_eq!(ask("GET", path, &[("upgrade", "h2c")]), 426);
    assert_eq!(
        ask(
            "GET",
            path,
            &[("upgrade", "websocket"), ("sec-websocket-version", "8")]
        ),
        426
    );
    assert_eq!(ask("POST", path, &upgrade), 405);
    let browser = [("upgrade", "websocket"), ("origin", "https://evil.example")];
    assert_eq!(ask("GET", path, &browser), 403);
    for bad in ["", "a/b", "%2e%2e", "ä", "a b", &"x".repeat(65)] {
        assert_eq!(
            ask("GET", &format!("/v1/workspaces/{bad}"), &upgrade),
            404,
            "{bad}"
        );
    }
    for bad in [
        "/",
        "/v1",
        "/v2/workspaces/x",
        "/v1/workspaces",
        "/releases/macos-aarch64/latest.json",
        "/releases/macos-aarch64/1.2.3/0.b64",
    ] {
        assert_eq!(ask("GET", bad, &upgrade), 404, "{bad}");
    }
    assert_eq!(
        (ask("GET", "/health", &[]), ask("HEAD", "/health", &[])),
        (200, 200)
    );
    assert_eq!(ask("POST", "/health", &[]), 405);
}

#[test]
fn strangers_leave_no_trace() {
    let world = World::new();
    world.0.founders.replace(person().public().id.clone());

    // Not even a read until the key is proven.
    let mut peer = world.dial(&person());
    peer.say_text("{}");
    assert_eq!(peer.refused().2, close::UNAUTHENTICATED);
    let mut peer = world.dial(&person());
    let proof = peer.proof_for(AuthPurpose::CreateWorkspace, "evil.example");
    peer.say(&ClientMessage::Authenticate {
        proof,
        sync: Sync::None,
    });
    assert_eq!(peer.refused().2, close::UNAUTHENTICATED);
    // Nor for a proven key that may not found workspaces.
    let mut peer = world.dial(&person());
    peer.say(&peer.create(false));
    assert_eq!(peer.refused().0, ErrorCode::Forbidden);
    assert_eq!(world.statements(), [""; 0]);

    let mut peer = world.dial(&person());
    peer.say(&peer.authenticate(Sync::Snapshot));
    let unknown_workspace = peer.refused();
    assert_eq!(
        (unknown_workspace.0, unknown_workspace.2),
        (ErrorCode::Unauthenticated, 4401)
    );
    let mut peer = world.dial(&person());
    let invitation = peer.invitation(&world.op(), &peer.key);
    peer.say(&peer.join(invitation, Sync::None));
    let unknown_invitation = peer.refused();
    assert_eq!(unknown_invitation.0, ErrorCode::InviteUnavailable);
    assert!(
        world
            .statements()
            .iter()
            .all(|sql| sql.starts_with("SELECT"))
    );
    assert_eq!(world.count("sqlite_master"), 0, "no tables");

    // A workspace that exists gives strangers the same answers.
    world.0.founders.replace(LOCAL_DEVELOPMENT.into());
    world.found();
    let mut peer = world.dial(&person());
    peer.say(&peer.authenticate(Sync::Snapshot));
    assert_eq!(peer.refused(), unknown_workspace);
    let mut peer = world.dial(&person());
    let invitation = peer.invitation(&world.op(), &peer.key);
    peer.say(&peer.join(invitation, Sync::None));
    assert_eq!(peer.refused(), unknown_invitation);
}

#[test]
fn a_refused_founding_leaves_no_tables() {
    let world = World::new();
    let mut peer = world.dial(&person());
    let ClientMessage::CreateWorkspace { proof, op_id, .. } = peer.create(false) else {
        panic!()
    };
    peer.say(&ClientMessage::CreateWorkspace {
        proof,
        op_id,
        workspace_name: "two\nlines".into(),
        member_name: "Ada".into(),
        device_label: "laptop".into(),
        restore: false,
        sync: Sync::None,
    });
    assert_eq!(peer.refused().0, ErrorCode::Invalid);
    assert_eq!(world.count("sqlite_master"), 0);

    // Too easy to guess.
    let mut peer = world.dial_at(&person(), "ops", AUTHORITY);
    peer.say(&peer.create(false));
    assert_eq!(peer.refused().0, ErrorCode::Invalid);
    assert_eq!(world.count("sqlite_master"), 0);

    let mut peer = world.found();
    assert_eq!(peer.state.seq, 1);
    assert_eq!(peer.closed(), None);
    assert_eq!(code(peer.run(Command::FinishRestore)), ErrorCode::Conflict);
    let mut late = world.dial(&person());
    late.say(&late.create(false));
    assert_eq!(late.refused().0, ErrorCode::WorkspaceExists);
}

#[test]
fn who_may_found() {
    let (a, b) = (person().public().id.clone(), person().public().id.clone());
    let public = "war.example.com";
    assert!(may_found(&a, &a, public));
    assert!(may_found(&format!(" {b},\n{a} "), &a, public));
    for nobody in [
        "",
        " , ",
        "*",
        &b,
        &a[1..],
        &format!("{a},oops"),
        &format!("{a};{b}"),
        &format!("{a},{LOCAL_DEVELOPMENT}"),
        &format!(" {LOCAL_DEVELOPMENT}"),
    ] {
        assert!(!may_found(nobody, &a, public), "{nobody}");
        assert!(!may_found(nobody, &a, AUTHORITY), "{nobody}");
    }

    for here in ["127.0.0.1", AUTHORITY, "127.9.9.9:1", "[::1]", "[::1]:8787"] {
        assert!(may_found(LOCAL_DEVELOPMENT, &a, here), "{here}");
    }
    for elsewhere in [
        "",
        public,
        "localhost",
        "localhost:8787",
        "127.0.0.1.example.com",
        "127.0.0.1.example.com:8787",
        "10.0.0.1:8787",
        "0.0.0.0:8787",
        "[::]:8787",
        "[2001:db8::1]",
    ] {
        assert!(!may_found(LOCAL_DEVELOPMENT, &a, elsewhere), "{elsewhere}");
    }

    let world = World::new();
    let key = person();
    world.0.founders.replace(String::new());
    let mut peer = world.dial(&key);
    peer.say(&peer.create(false));
    assert_eq!(peer.refused().0, ErrorCode::Forbidden);
    world.0.founders.replace(key.public().id.clone());
    let mut peer = world.dial(&key);
    peer.say(&peer.create(false));
    peer.welcomed();
}

#[test]
fn a_challenge_works_once() {
    let world = World::new();
    let founder = world.found();
    let key = founder.key.clone();
    let failed = |peer: &mut Peer| {
        let (error, _, code) = peer.refused();
        assert_eq!(
            (error, code),
            (ErrorCode::Unauthenticated, close::UNAUTHENTICATED)
        );
    };

    // Replayed on the same socket, before and after success.
    let mut peer = world.dial(&key);
    let answer = peer.authenticate(Sync::None);
    let wrong = ClientMessage::Authenticate {
        proof: peer.proof(AuthPurpose::JoinWorkspace),
        sync: Sync::None,
    };
    peer.say(&wrong);
    failed(&mut peer);
    peer.say(&answer);
    assert_eq!(peer.read(), []);
    let mut peer = world.login(&key, Sync::None);
    peer.say(&peer.authenticate(Sync::None));
    assert_eq!(
        (peer.read(), peer.closed()),
        (vec![], Some(close::BAD_MESSAGE))
    );

    // Replayed on another socket.
    let (first, mut second) = (world.dial(&key), world.dial(&key));
    second.say(&first.authenticate(Sync::None));
    failed(&mut second);

    // Made for another server, as a hostile one would relay it.
    let mut peer = world.dial(&key);
    let proof = peer.proof_for(AuthPurpose::Authenticate, "evil.example");
    peer.say(&ClientMessage::Authenticate {
        proof,
        sync: Sync::None,
    });
    failed(&mut peer);

    // Signed by another key in the name of a member.
    let mut peer = world.dial(&key);
    let mut proof = peer.proof(AuthPurpose::Authenticate);
    peer.key = person();
    proof.signature = peer.proof(AuthPurpose::Authenticate).signature;
    peer.say(&ClientMessage::Authenticate {
        proof,
        sync: Sync::None,
    });
    failed(&mut peer);

    // Too late.
    let mut peer = world.dial(&key);
    let answer = peer.authenticate(Sync::None);
    world.wait(limits::CHALLENGE_TTL_MS);
    peer.say(&answer);
    failed(&mut peer);

    // Something else first.
    let mut peer = world.dial(&key);
    peer.say(&ClientMessage::Resync {
        sync: Sync::Snapshot,
    });
    failed(&mut peer);

    // Too long, or not text.
    let peer = world.dial(&key);
    peer.say_text(&" ".repeat(FIRST_MESSAGE_MAX + 1));
    assert_eq!(peer.closed(), Some(close::BAD_MESSAGE));
    let peer = world.dial(&key);
    world.server().received(&peer.socket, None);
    assert_eq!(peer.closed(), Some(close::BAD_MESSAGE));
}

#[test]
fn invitations() {
    let world = World::new();
    let mut admin = world.found();
    let guest = person();
    let op_id = world.op();
    let invitation = admin.invitation(&op_id, &guest);

    // Signed by somebody else, changed, or for a key that is not the caller's.
    let mut forged = invitation.clone();
    forged.invitation.role = Role::Admin;
    let register = |admin: &mut Peer, invitation: SignedInvitation| {
        admin.command(&op_id, Command::CreateInvite { invitation })
    };
    assert_eq!(
        code(register(&mut admin, forged.clone())),
        ErrorCode::Unauthenticated
    );
    register(&mut admin, invitation.clone()).unwrap();
    let attempt = |key: &Rc<PrivateIdentity>, invitation: &SignedInvitation| {
        let peer = world.dial(key);
        peer.say(&peer.join(invitation.clone(), Sync::Snapshot));
        peer
    };
    assert_eq!(
        attempt(&guest, &forged).refused().0,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        attempt(&person(), &invitation).refused().0,
        ErrorCode::Forbidden
    );

    let mut peer = attempt(&guest, &invitation);
    peer.welcomed();
    assert_eq!(peer.state.members.len(), 2);
    admin.read();
    assert_eq!(admin.state.members.len(), 2);
    assert_eq!(
        attempt(&guest, &invitation).refused().0,
        ErrorCode::AlreadyMember
    );

    admin
        .run(Command::RevokeMember {
            member_id: peer.actor().member_id,
        })
        .unwrap();
    let refusal = attempt(&guest, &invitation).refused();
    assert_eq!((refusal.0, refusal.2), (ErrorCode::Revoked, close::REVOKED));

    let (late, op_id) = (person(), world.op());
    let invitation = admin.invitation(&op_id, &late);
    let register = Command::CreateInvite {
        invitation: invitation.clone(),
    };
    admin.command(&op_id, register).unwrap();
    world.wait(DAY);
    assert_eq!(
        attempt(&late, &invitation).refused().0,
        ErrorCode::InviteExpired
    );
}

#[test]
fn crowds() {
    let world = World::new();
    let founder = world.found();
    let strangers: Vec<Peer> = (0..STRANGERS_MAX + 3)
        .map(|_| world.dial(&person()))
        .collect();
    let dropped = strangers
        .iter()
        .filter(|peer| peer.closed().is_some())
        .count();
    assert_eq!(dropped, 3);
    assert!(
        strangers[..3]
            .iter()
            .all(|peer| peer.closed() == Some(close::UNAUTHENTICATED))
    );

    // Whoever never answers is dropped when somebody else connects.
    world.wait(limits::CHALLENGE_TTL_MS);
    world.dial(&person());
    assert!(strangers.iter().all(|peer| peer.closed().is_some()));

    let own: Vec<Peer> = (0..SESSIONS_PER_KEY)
        .map(|_| world.login(&founder.key, Sync::None))
        .collect();
    assert_eq!(
        founder.closed(),
        Some(CLOSE_TRY_LATER),
        "the oldest makes room"
    );
    assert!(own.iter().all(|peer| peer.closed().is_none()));
}

// ---------------------------------------------------------------- commands

#[test]
fn commands_happen_completely_or_not_at_all() {
    let world = World::new();
    let mut admin = world.found();
    let op_id = world.op();
    let command = || new_task("Ship", "", None);

    // The last write of the transaction fails.
    world.0.broken.set(Some("INSERT INTO activity"));
    let error = admin.command(&op_id, command()).unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal);
    assert!(!error.message.contains("host-17"), "{}", error.message);
    world.0.broken.set(None);
    assert_eq!((world.count("tasks"), world.count("activity")), (0, 1));

    // So the same operation is still free, and happens once.
    let (event, duplicate) = admin.command(&op_id, command()).unwrap();
    assert!(!duplicate);
    assert_eq!(
        admin.command(&op_id, command()).unwrap(),
        (event.clone(), true)
    );
    // Whatever the second message says.
    assert_eq!(
        admin.command(&op_id, claim("other")).unwrap(),
        (event, true)
    );
    assert_eq!((world.count("tasks"), world.count("activity")), (1, 2));

    let mut member = admin.admit();
    assert_eq!(
        code(member.command(&op_id, command())),
        ErrorCode::OpConflict
    );

    // Refusals are not recorded either.
    let op_id = world.op();
    assert_eq!(
        code(admin.command(&op_id, claim("nothing"))),
        ErrorCode::NotFound
    );
    let task_id = admin.task("Exists");
    admin.command(&op_id, claim(&task_id)).unwrap();
}

#[test]
fn everybody_sees_the_same_order() {
    let world = World::new();
    let mut admin = world.found();
    let mut member = admin.admit();
    let mut other_device = world.login(&admin.key, Sync::Snapshot);
    let mut one_shot = world.login(&member.key, Sync::None);

    for n in 0..20 {
        let peer = if n % 2 == 0 { &mut admin } else { &mut member };
        // Its own event only as the answer, checked by `command`.
        peer.task("Work");
        admin.read();
        member.read();
        other_device.read();
    }
    assert_eq!(trimmed(&admin), trimmed(&member));
    assert_eq!(trimmed(&admin), trimmed(&other_device));
    assert_eq!(one_shot.read(), []);
    // Nor does the one-shot client's own command bring it others' events.
    one_shot.task("Work");
    admin.task("Work");
    assert_eq!(one_shot.read(), []);
}

#[test]
fn unreadable_requests() {
    let world = World::new();
    let mut admin = world.found();
    // From a newer client: an answer, and the connection stays.
    let error = |peer: &mut Peer| match &peer.read()[..] {
        [
            ServerMessage::Error {
                reply_to: Some(id),
                error,
            },
        ] => (id.clone(), error.code),
        other => panic!("{other:?}"),
    };
    admin.say_text(r#"{"command":{"op_id":"op-new","command":{"teleport":{}}}}"#);
    assert_eq!(error(&mut admin), ("op-new".into(), ErrorCode::Invalid));
    admin.say_text(r#"{"query":{"request_id":"q-new","query":"weather"}}"#);
    assert_eq!(error(&mut admin), ("q-new".into(), ErrorCode::Invalid));
    assert_eq!(admin.closed(), None);
    admin.say_text(r#"{"dance":{}}"#);
    assert_eq!(admin.closed(), Some(close::BAD_MESSAGE));
}

#[test]
fn nobody_can_flood() {
    let world = World::new();
    let mut admin = world.found();
    // One server, because being evicted refills the budget.
    let server = world.server();
    let query = |query| {
        encode(&ClientMessage::Query {
            request_id: "q".into(),
            query,
        })
        .unwrap()
    };
    let projects = query(Query::Projects {
        include_archived: false,
    });
    let mut limited = |text: &str| {
        server.received(&admin.socket, Some(text.to_owned()));
        let refusal = |message: &ServerMessage| match message {
            ServerMessage::Error { error, .. } => error.code == ErrorCode::RateLimited,
            _ => false,
        };
        admin.read().iter().any(refusal)
    };
    assert!((0..1000).all(|_| !limited(&projects)));
    assert!(limited(&projects));
    world.wait(1000);
    assert!(
        (0..5).all(|_| !limited(&query(Query::Status))),
        "expensive, but affordable"
    );
    assert!(limited(&projects));
    assert_eq!(admin.closed(), None);
}

// ---------------------------------------------------------------- releases

const TARGET: &str = "macos-aarch64";
const SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\nU1NIU0lH\n-----END SSH SIGNATURE-----\n";

fn latest() -> Query {
    Query::Release {
        target: TARGET.into(),
    }
}
fn part(index: u32) -> Query {
    Query::ReleasePart {
        target: TARGET.into(),
        version: "1.2.3".into(),
        index,
    }
}
fn manifest() -> serde_json::Value {
    serde_json::json!({"target": TARGET, "version": "1.2.3", "bytes": 9, "signature": SIGNATURE})
}

impl Peer {
    /// Asks `server`. The answer may have to wait for a file.
    fn download(&self, server: &Server<World, World>, query: Query) -> Option<Download> {
        let request_id = "q".into();
        let text = encode(&ClientMessage::Query { request_id, query }).unwrap();
        server.received(&self.socket, Some(text))
    }
    /// Asks, and then the file turns out to be `text`.
    fn fetch(&mut self, query: Query, text: Option<&str>) -> Result<QueryResult> {
        self.read();
        let download = self.download(&self.world.server(), query).expect("a file");
        assert_eq!(self.read(), [], "nothing before the file is there");
        let text = Ok(text.map(Into::into));
        self.world.server().downloaded(&self.socket, download, text);
        self.answer()
    }
    fn answer(&mut self) -> Result<QueryResult> {
        match &self.read()[..] {
            [ServerMessage::Reply { request_id, result }] if request_id == "q" => {
                Ok((**result).clone())
            }
            [
                ServerMessage::Error {
                    reply_to: Some(id),
                    error,
                },
            ] if id == "q" => Err(error.clone()),
            other => panic!("expected one answer, not {other:?}"),
        }
    }
}

#[test]
fn releases_come_from_static_files() {
    let world = World::new();
    let mut member = world.found().admit();
    let server = world.server();
    // The first request to a server also looks for migrations.
    member.download(&server, latest());
    world.statements();
    let file = |query| member.download(&server, query).unwrap().asset;
    assert_eq!(file(latest()).path, "/releases/macos-aarch64/latest.json");
    assert_eq!(file(part(0)).path, "/releases/macos-aarch64/1.2.3/0.b64");
    assert_eq!(file(part(85)).path, "/releases/macos-aarch64/1.2.3/85.b64");
    for sql in world.statements() {
        assert!(sql.starts_with("SELECT"), "{sql}");
    }

    let text = manifest().to_string();
    let release: Release = serde_json::from_str(&text).unwrap();
    assert_eq!(release.signature, SIGNATURE);
    assert_eq!(
        member.fetch(latest(), Some(&text)),
        Ok(QueryResult::Release(Some(release)))
    );
    assert_eq!(member.fetch(latest(), None), Ok(QueryResult::Release(None)));
    let full = "A".repeat(RELEASE_PART_BYTES / 3 * 4);
    for text in [&full, "AA==", "+/8="] {
        assert_eq!(
            member.fetch(part(0), Some(text)),
            Ok(QueryResult::ReleasePart(text.into()))
        );
    }
    assert_eq!(code(member.fetch(part(0), None)), ErrorCode::NotFound);
    assert_eq!(member.closed(), None);
}

#[test]
fn only_people_in_the_workspace_get_releases() {
    let world = World::new();
    let mut admin = world.found();
    let key = admin.delegate(None);
    let mut bot = world.login(&key, Sync::None);
    for query in [latest(), part(0)] {
        assert!(bot.download(&world.server(), query.clone()).is_none());
        assert_eq!(code(bot.answer()), ErrorCode::Forbidden);

        let mut stranger = world.dial(&person());
        assert!(stranger.download(&world.server(), query).is_none());
        let (error, _, code) = stranger.refused();
        assert_eq!(
            (error, code),
            (ErrorCode::Unauthenticated, close::UNAUTHENTICATED)
        );
    }
}

#[test]
fn only_release_files_can_be_named() {
    let world = World::new();
    let mut admin = world.found();
    let mut refused = |query: Query| {
        assert!(
            admin.download(&world.server(), query.clone()).is_none(),
            "{query:?}"
        );
        assert_eq!(code(admin.answer()), ErrorCode::Invalid, "{query:?}");
    };
    for target in [
        "",
        ".",
        "..",
        "../secrets",
        "macos-aarch64/..",
        "macos-aarch64/1.2.3",
        "macos-aarch64\0",
        "macos-aarch64?",
        "MACOS-AARCH64",
        "windows-x86_64",
        "%2e%2e",
        "//evil.example",
    ] {
        let target = target.to_owned();
        refused(Query::Release {
            target: target.clone(),
        });
        refused(Query::ReleasePart {
            target,
            version: "1.2.3".into(),
            index: 0,
        });
    }
    let endless = "1".repeat(100_000);
    for version in [
        "",
        "..",
        "../..",
        "1.2",
        "1.2.3.4",
        "1.2.3/..",
        "1..3",
        "01.2.3",
        "+1.2.3",
        "-1.2.3",
        "1.2.3-beta",
        " 1.2.3",
        "1.2.3\n",
        "1.2.%33",
        "1.2.٣",
        "1.2.99999999999999999999",
        &endless,
    ] {
        refused(Query::ReleasePart {
            target: TARGET.into(),
            version: version.into(),
            index: 0,
        });
    }
    refused(part(86));
    refused(part(u32::MAX));
}

#[test]
fn broken_release_files_are_not_passed_on() {
    let world = World::new();
    let mut admin = world.found();
    let with = |field: &str, value: serde_json::Value| {
        let mut manifest = manifest();
        manifest[field] = value;
        manifest.to_string()
    };
    let largest = with("bytes", MAX_RELEASE_BYTES.into());
    assert!(admin.fetch(latest(), Some(&largest)).is_ok());
    let long = SIGNATURE.replace("U1NI", &"U1NI".repeat(4096));
    for text in [
        "",
        "null",
        "{}",
        "<!doctype html>",
        &with("target", "linux-x86_64".into()),
        &with("version", "../1".into()),
        &with("bytes", 0.into()),
        &with("bytes", (-1).into()),
        &with("bytes", 1.5.into()),
        &with("bytes", (MAX_RELEASE_BYTES + 1).into()),
        &with("signature", "".into()),
        &with("signature", SIGNATURE.replace("U1NI", "ü").into()),
        &with("signature", SIGNATURE.replace("END", "").into()),
        &with("signature", long.into()),
    ] {
        let error = admin.fetch(latest(), Some(text)).unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal, "{text:.80}");
        assert!(!error.message.contains("manifest"), "{}", error.message);
    }

    let long = "A".repeat(RELEASE_PART_BYTES / 3 * 4 + 4);
    for text in [
        "", "====", "A", "AAA", "A===", "AA=A", "AAA\n", "AAAA\n", "AA-_", "AÄA", &long,
    ] {
        let error = admin.fetch(part(0), Some(text)).unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal, "{text:.80}");
    }

    // The runtime could not read it.
    let server = world.server();
    let download = admin.download(&server, part(0)).unwrap();
    let error = DomainError::internal("binding of host-17");
    server.downloaded(&admin.socket, download, Err(error));
    let error = admin.answer().unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal);
    assert!(!error.message.contains("host-17"));
    assert_eq!(admin.closed(), None);
}

#[test]
fn access_is_checked_again_after_reading_a_file() {
    let world = World::new();
    let server = world.server();
    let mut admin = world.found();
    let text = || Ok(Some("AAAA".to_owned()));
    let revoke = |peer: &Peer| Command::RevokeMember {
        member_id: peer.actor().member_id,
    };

    // The revocation closed the session.
    let mut member = admin.admit();
    let download = member.download(&server, part(0)).unwrap();
    admin.run(revoke(&member)).unwrap();
    assert_eq!(member.closed(), Some(close::REVOKED));
    member.read();
    world.statements();
    server.downloaded(&member.socket, download, text());
    assert_eq!(member.read(), []);
    assert_eq!(world.statements(), [""; 0]);

    // The key lost access, but its session was not found to be closed.
    let mut member = admin.admit();
    let download = member.download(&server, part(0)).unwrap();
    let sockets = world.0.sockets.take();
    admin.run(revoke(&member)).unwrap();
    world.0.sockets.replace(sockets);
    assert_eq!(member.closed(), None);
    server.downloaded(&member.socket, download, text());
    assert_eq!(code(member.answer()), ErrorCode::Revoked);
    assert_eq!(member.closed(), Some(close::REVOKED));

    // The peer left.
    let mut member = admin.admit();
    let download = member.download(&server, latest()).unwrap();
    server.closed(&member.socket);
    server.downloaded(&member.socket, download, Ok(None));
    assert_eq!(member.read(), []);
}

#[test]
fn downloads_are_bounded() {
    let world = World::new();
    let server = world.server();
    let mut admin = world.found();
    let mut waiting: Vec<_> = (0..DOWNLOADS_MAX as u32)
        .map(|n| admin.download(&server, part(n)).unwrap())
        .collect();
    assert!(admin.download(&server, part(0)).is_none());
    assert_eq!(code(admin.answer()), ErrorCode::RateLimited);

    // Other requests go on, and are answered first.
    let query = Query::Projects {
        include_archived: false,
    };
    assert!(admin.download(&server, query).is_none());
    assert!(matches!(admin.answer(), Ok(QueryResult::Projects { .. })));

    // Answered or given up, each makes room for another.
    let text = Ok(Some("AAAA".to_owned()));
    server.downloaded(&admin.socket, waiting.remove(0), text);
    assert!(admin.answer().is_ok());
    drop(waiting.remove(0));
    waiting.push(admin.download(&server, part(0)).unwrap());
    waiting.push(admin.download(&server, part(1)).unwrap());
    assert!(admin.download(&server, part(2)).is_none());

    // The largest release fits in the requests that a key can send at once.
    let mut member = admin.admit();
    let server = world.server();
    let parts = MAX_RELEASE_BYTES.div_ceil(RELEASE_PART_BYTES) as u32;
    for query in [latest()].into_iter().chain((0..parts).map(part)) {
        assert!(member.download(&server, query).is_some());
    }
    assert_eq!(member.read(), []);
}

// ---------------------------------------------------------------- losing access

#[test]
fn revocation_disconnects_at_once() {
    let world = World::new();
    let mut admin = world.found();
    let mut member = admin.admit();
    let mut witness = admin.admit();
    member.read();

    // Four agents with 25 connections each, one of which will be named by the revocation.
    let agents: Vec<_> = (0..4).map(|_| member.delegate(None)).collect();
    let mut sessions = vec![];
    for key in agents.iter().cycle().take(100) {
        sessions.push(world.login(key, Sync::Snapshot));
    }
    let tasks: Vec<Id> = (0..limits::CLAIMS_PER_MEMBER)
        .map(|_| admin.task("Hold"))
        .collect();
    for (n, task_id) in tasks.iter().enumerate() {
        sessions[n].read();
        sessions[n].command(&world.op(), claim(task_id)).unwrap();
    }
    witness.read();
    assert_eq!(witness.presence.len(), 102);
    world.statements();

    admin
        .run(Command::RevokeMember {
            member_id: member.actor().member_id,
        })
        .unwrap();

    // One pass: each key is looked up once, however many connections go.
    let lookups = |sql: &&String| sql.contains("FROM identities WHERE id");
    let looked_up = world.statements().iter().filter(lookups).count();
    assert!(looked_up <= 12, "{looked_up} lookups");

    for peer in sessions.iter_mut().chain([&mut member]) {
        assert_eq!(peer.closed(), Some(close::REVOKED));
        let told = |m: &ServerMessage| {
            matches!(m, ServerMessage::Events { events }
            if events.iter().any(|e| e.activity.kind == ActivityKind::MemberRevoked))
        };
        assert!(!peer.read().iter().any(told), "nothing after losing access");
        peer.say(&ClientMessage::Resync {
            sync: Sync::Snapshot,
        });
        assert_eq!(peer.read(), []);
    }
    let messages = witness.read();
    assert!(matches!(&messages[0], ServerMessage::Events { events } if events.len() == 1));
    assert_eq!(
        messages.len(),
        1 + 101,
        "one event, and one message for each session that left"
    );
    assert_eq!(witness.presence.len(), 1);
    assert!(
        tasks
            .iter()
            .all(|id| witness.state.tasks[id].status_at(world.now()) == TaskStatus::Open)
    );
    assert_eq!(trimmed(&witness), trimmed(&admin));

    for key in agents.iter().chain([&member.key]) {
        let mut peer = world.dial(key);
        peer.say(&peer.authenticate(Sync::Snapshot));
        let (error, _, code) = peer.refused();
        assert_eq!((error, code), (ErrorCode::Revoked, close::REVOKED));
    }
}

#[test]
fn the_largest_revocation_is_sent_whole() {
    let world = World::new();
    let mut admin = world.found();
    let mut member = admin.admit();
    for _ in 1..limits::KEYS_PER_MEMBER {
        member.delegate(None);
    }
    // Each byte becomes six in JSON.
    let body = "\u{1}".repeat(limits::TEXT_MAX);
    for _ in 0..limits::CLAIMS_PER_MEMBER {
        let task_id = member.run(new_task("Hold", &body, None)).unwrap().op_id;
        member.run(claim(&task_id)).unwrap();
        admin.read();
    }
    let task_id = member.task("One more");
    assert_eq!(code(member.run(claim(&task_id))), ErrorCode::LimitExceeded);
    admin.read();

    let mut witness = world.login(&admin.key, Sync::Snapshot);
    let event = admin
        .run(Command::RevokeMember {
            member_id: member.actor().member_id,
        })
        .unwrap();
    assert_eq!(
        event.changes.len(),
        1 + limits::KEYS_PER_MEMBER + limits::CLAIMS_PER_MEMBER
    );
    let sent = witness.socket.sent.borrow().iter().map(String::len).max();
    assert!(sent > Some(1_600_000), "{sent:?}");
    witness.read();
    assert!(
        witness
            .state
            .tasks
            .values()
            .all(|task| task.claim.is_none())
    );
    assert_eq!(trimmed(&witness), trimmed(&admin));
    // Also for whoever was away.
    assert!(world.db().can_replay(admin.state.seq - 1).unwrap());
}

#[test]
fn a_replaced_key_hands_over_its_claims() {
    let world = World::new();
    let mut admin = world.found();
    let key = admin.delegate(None);
    let mut bot = world.login(&key, Sync::Snapshot);
    let task_id = admin.task("Work");
    bot.read();
    bot.run(claim(&task_id)).unwrap();
    admin.read();

    let next = agent();
    let mut forged = next.public().clone();
    forged.id = person().public().id.clone();
    let replace = |replacement| Command::ReplaceKey {
        identity_id: key.public().id.clone(),
        replacement,
    };
    assert_eq!(code(admin.run(replace(forged))), ErrorCode::Invalid);
    admin.run(replace(next.public().clone())).unwrap();
    assert_eq!(bot.closed(), Some(close::REVOKED));
    let holder = &admin.state.tasks[&task_id].claim.as_ref().unwrap().holder;
    assert_eq!(holder.identity_id, next.public().id);
    world
        .login(&next, Sync::Snapshot)
        .run(Command::ReleaseClaim { task_id })
        .unwrap();
}

#[test]
fn expiry_and_leaving() {
    let world = World::new();
    let mut admin = world.found();
    let mut member = admin.admit();
    let key = admin.delegate(Some(world.now() + DAY));
    let mut silent = world.login(&key, Sync::Snapshot);
    let mut busy = world.login(&key, Sync::Snapshot);
    member.read();
    world.wait(DAY);

    // The answer to a command that did not happen comes before the close.
    let error = busy
        .command(&world.op(), new_task("Late", "", None))
        .unwrap_err();
    assert_eq!(
        (error.code, busy.closed()),
        (ErrorCode::Revoked, Some(close::REVOKED))
    );
    assert_eq!(world.count("tasks"), 0);
    silent.read();
    member.task("Secret");
    assert_eq!(
        (silent.read(), silent.closed()),
        (vec![], Some(close::REVOKED))
    );

    // Leaving is a revocation of oneself: first the answer, then the close.
    let member_id = member.actor().member_id;
    member.run(Command::RevokeMember { member_id }).unwrap();
    assert_eq!(member.closed(), Some(close::REVOKED));
}

// ---------------------------------------------------------------- presence and catching up

#[test]
fn presence() {
    let world = World::new();
    let mut admin = world.found();
    let member = admin.admit();
    let of = |peer: &Peer| peer.challenge.as_ref().unwrap().session_id.clone();
    assert!(admin.presence.contains_key(&of(&member)));
    assert!(member.presence.contains_key(&of(&admin)));

    let update = |status, task_id: Option<&str>| {
        ClientMessage::Presence(PresenceUpdate {
            objective_id: None,
            status,
            task_id: task_id.map(Into::into),
        })
    };
    member.say(&update(PresenceStatus::Working, Some("task-1")));
    member.say(&update(PresenceStatus::Working, Some("task-1")));
    assert_eq!(admin.read().len(), 1, "only changes are sent");
    let entry = &admin.presence[&of(&member)];
    assert_eq!(
        (entry.status, entry.task_id.as_deref()),
        (PresenceStatus::Working, Some("task-1"))
    );
    member.say(&update(PresenceStatus::Idle, Some("not an ID")));
    admin.read();
    assert_eq!(admin.presence[&of(&member)].task_id, None);

    // One-shot clients are invisible, until they follow.
    let mut quiet = world.login(&member.key, Sync::None);
    assert!(quiet.presence.is_empty() && admin.read().is_empty());
    quiet.say(&ClientMessage::Resync {
        sync: Sync::Snapshot,
    });
    quiet.read();
    admin.read();
    assert_eq!((quiet.presence.len(), admin.presence.len()), (2, 2));
    quiet.say(&ClientMessage::Resync { sync: Sync::None });
    admin.read();
    assert_eq!(admin.presence.len(), 1);

    // The runtime may report the end of a connection twice.
    world.server().closed(&member.socket);
    world.server().closed(&member.socket);
    assert_eq!(admin.read().len(), 1);
    assert!(admin.presence.is_empty());
}

#[test]
fn catching_up() {
    let world = World::new();
    let mut admin = world.found();
    let key = admin.key.clone();
    let back = |state: &State, seq: i64| {
        let mut peer = world.dial(&key);
        peer.state = state.clone();
        peer.say(&peer.authenticate(Sync::Since(seq)));
        let messages = peer.read();
        let snapshots = messages
            .iter()
            .filter(|m| matches!(m, ServerMessage::Snapshot(_)))
            .count();
        (peer, messages.len(), snapshots)
    };
    let old = admin.state.clone();

    // Up to date: only the welcome.
    let (peer, messages, _) = back(&old, old.seq);
    assert_eq!((messages, peer.state == old), (1, true));

    for _ in 0..MAX_RESYNC_EVENTS {
        admin.task("Work");
    }
    let (peer, _, snapshots) = back(&old, old.seq);
    assert_eq!(snapshots, 0);
    assert_eq!(peer.state, admin.state);

    // One event too far behind, from the future, or nonsense: the whole state.
    admin.task("Work");
    for seq in [old.seq, admin.state.seq + 1, -1, i64::MIN, i64::MAX] {
        let (peer, _, snapshots) = back(&old, seq);
        assert!(snapshots > 0, "{seq}");
        assert_eq!(peer.state, admin.state);
    }

    // Events that are no longer there.
    let gone = admin.state.seq - 5;
    let forget = "UPDATE activity SET changes = NULL WHERE seq = ?1";
    world.0.sqlite.execute(forget, [gone]).unwrap();
    assert!(!world.db().can_replay(gone - 1).unwrap());
    assert!(back(&old, gone - 1).2 > 0);
    assert!(world.db().can_replay(gone).unwrap());
}

#[test]
fn an_event_that_is_too_large_becomes_a_snapshot() {
    let world = World::new();
    let admin = world.found();
    let db = world.db();
    db.open(world.now()).unwrap();
    let op_id = world.op();
    let huge = |op: &Op| {
        let project = |n: usize| {
            Change::Project(Project {
                id: format!("project-{n:010}"),
                name: "Huge".into(),
                description: "x".repeat(100_000),
                created_by: admin.actor(),
                created_at: op.now,
                updated_at: op.now,
                archived_at: None,
            })
        };
        let mut decision = decide(&db, op, Command::RenameWorkspace { name: "Big".into() })?;
        decision.event.changes.extend((0..30).map(project));
        Ok(decision)
    };
    let committed = db
        .command(op_id.clone(), admin.id(), world.now(), huge)
        .unwrap();
    assert!(!committed.whole && !committed.duplicate);
    assert!(encode(&committed.event).unwrap().len() < MAX_MESSAGE_BYTES);
    assert_eq!(world.count("projects"), 30, "committed all the same");
    assert!(!db.can_replay(admin.state.seq).unwrap());
    assert!(
        db.command(op_id, admin.id(), world.now(), huge)
            .unwrap()
            .duplicate
    );
    assert_eq!(
        world
            .login(&admin.key, Sync::Since(admin.state.seq))
            .state
            .projects
            .len(),
        30
    );
}

// ---------------------------------------------------------------- agreement with core

/// A small deterministic generator, so that a failure can be repeated.
struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides.max(1) as u64) as usize
    }
    fn pick<T: Clone>(&mut self, from: impl Iterator<Item = T>) -> Option<T> {
        let all: Vec<T> = from.collect();
        all.get(self.roll(all.len())).cloned()
    }
}

/// Something that might be allowed.
fn random_command(
    dice: &mut Dice,
    state: &State,
    actors: &[Actor],
    actor: &Actor,
    now: Millis,
) -> Option<Command> {
    let person = |dice: &mut Dice| dice.pick(state.members.keys()).map(Target::member);
    let anyone = |dice: &mut Dice| {
        let identity = dice.pick(actors.iter())?;
        Some(if dice.roll(2) == 0 {
            identity.as_target()
        } else {
            person(dice)?
        })
    };
    let mine = |claim: Option<&Claim>| claim.is_some_and(|c| c.holder == *actor);
    let task = |dice: &mut Dice| dice.pick(state.tasks.keys().cloned());
    let words = ["harbor", "Lantern", "ÉCLAIR", "quiet river", "50%_done"];
    let text = |dice: &mut Dice| format!("{} {}", words[dice.roll(5)], words[dice.roll(5)]);
    Some(match dice.roll(24) {
        0..=2 => Command::CreateTask {
            title: text(dice),
            body: text(dice),
            project_id: dice.pick(state.projects.keys().cloned().map(Some).chain([None]))?,
            priority: [Priority::Low, Priority::Normal, Priority::Urgent][dice.roll(3)],
            assignee: if dice.roll(2) == 0 {
                None
            } else {
                anyone(dice)
            },
        },
        3..=6 => {
            let lease_ms = Some(MINUTE * (1 + dice.roll(90) as i64));
            Command::ClaimTask {
                task_id: task(dice)?,
                lease_ms,
            }
        }
        7..=9 => {
            let held = state.tasks.values().filter(|t| mine(t.active_claim(now)));
            let reviewers = (0..dice.roll(3)).map(|_| anyone(dice)).collect();
            let task_id = dice.pick(held.map(|t| t.id.clone()))?;
            let (title, body) = (text(dice), "Unsearched prose.".into());
            Command::SubmitWork {
                task_id,
                claim_id: None,
                title,
                body,
                reviewers,
            }
        }
        10..=11 => {
            let lease_ms = Some(MINUTE * (1 + dice.roll(60) as i64));
            Command::ClaimReview {
                review_id: dice.pick(state.reviews.keys().cloned())?,
                lease_ms,
            }
        }
        12..=13 => Command::SubmitReview {
            review_id: dice.pick(state.reviews.keys().cloned())?,
            claim_id: None,
            verdict: [
                Verdict::Approved,
                Verdict::ChangesRequested,
                Verdict::Commented,
            ][dice.roll(3)],
            body: text(dice),
        },
        14..=15 => Command::AskQuestion {
            task_id: task(dice)?,
            submission_id: None,
            target: if dice.roll(2) == 0 {
                None
            } else {
                person(dice)
            },
            blocking: dice.roll(2) == 0,
            body: text(dice),
        },
        16 => {
            let question_id = dice.pick(state.questions.keys().cloned())?;
            Command::AnswerQuestion {
                question_id,
                body: text(dice),
            }
        }
        17 => Command::AddComment {
            task_id: task(dice)?,
            body: text(dice),
        },
        18 => {
            let force = dice.roll(3) == 0;
            Command::CompleteTask {
                task_id: task(dice)?,
                note: None,
                force,
            }
        }
        19 => Command::ReopenTask {
            task_id: task(dice)?,
        },
        20 => {
            let items = inbox(state, actor, now, false).into_iter();
            Command::AckInbox {
                item_ids: items.take(3).map(|item| item.id).collect(),
            }
        }
        21 => Command::CreateProject {
            name: text(dice),
            description: text(dice),
        },
        22 => Command::WithdrawReview {
            review_id: dice.pick(state.reviews.keys().cloned())?,
        },
        _ => match dice.roll(3) {
            0 => Command::CancelTask {
                task_id: task(dice)?,
                note: Some(text(dice)),
            },
            1 => Command::ReleaseClaim {
                task_id: task(dice)?,
            },
            _ => Command::AssignTask {
                task_id: task(dice)?,
                assignee: anyone(dice),
            },
        },
    })
}

/// Queries answer in SQL what `war_core` answers from the whole state.
fn compare(peer: &mut Peer, full: &State, now: Millis) {
    let actor = peer.actor();
    for include_acked in [false, true] {
        let expected = inbox(full, &actor, now, include_acked);
        let limit = Some(500);
        let answer = peer
            .ask(Query::Inbox {
                include_acked,
                limit,
                after: None,
            })
            .unwrap();
        let QueryResult::Inbox {
            items,
            seq,
            next,
            refresh_at,
        } = answer
        else {
            panic!("wrong reply")
        };
        assert_eq!(items, expected);
        assert_eq!(seq, full.seq);
        assert!(next.is_none());
        assert!(refresh_at.is_none_or(|at| at > now));
    }
    assert_eq!(
        peer.ask(Query::Status).unwrap(),
        QueryResult::Status(status(full, now))
    );

    let limit = Some(500);
    let mut filters = vec![TaskFilter {
        limit,
        ..Default::default()
    }];
    for member_id in full.members.keys().cloned().map(Some) {
        filters.extend([
            TaskFilter {
                limit,
                assignee_member_id: member_id.clone(),
                ..Default::default()
            },
            TaskFilter {
                limit,
                claimed_by_member_id: member_id.clone(),
                ..Default::default()
            },
            TaskFilter {
                limit,
                creator_member_id: member_id,
                ..Default::default()
            },
        ]);
    }
    use TaskStatus::*;
    for statuses in [
        vec![Open],
        vec![InProgress],
        vec![InReview],
        vec![Done, Open],
        vec![Cancelled],
    ] {
        filters.push(TaskFilter {
            limit,
            statuses,
            ..Default::default()
        });
    }
    let project_id = full.projects.keys().next().cloned();
    filters.push(TaskFilter {
        limit,
        project_id,
        blocked: Some(true),
        ..Default::default()
    });
    filters.push(TaskFilter {
        limit,
        text: Some("lantern éclair".into()),
        ..Default::default()
    });
    for filter in filters {
        let expected = list_tasks(full, &filter, now)
            .into_iter()
            .cloned()
            .collect();
        let answer = peer.ask(Query::Tasks(filter)).unwrap();
        assert_eq!(
            answer,
            QueryResult::Tasks {
                tasks: expected,
                next: None
            }
        );
    }

    for text in [
        "lantern",
        "ÉCLAIR harbor",
        "éclair",
        "50%_",
        "river quiet",
        "absent",
        " ",
    ] {
        let query = Query::Search {
            text: text.into(),
            limit,
        };
        let QueryResult::Search { mut hits } = peer.ask(query).unwrap() else {
            panic!()
        };
        // Core does not have the text of submissions.
        let submissions = hits
            .iter_mut()
            .filter(|hit| hit.kind == SearchKind::Submission);
        submissions.for_each(|hit| hit.snippet.clear());
        assert_eq!(hits, search(full, text, 500), "{text}");
    }
    for id in full.tasks.keys().take(5) {
        let expected = task_detail(full, id).unwrap();
        let number = format!("#{}", expected.task.number);
        assert_eq!(
            peer.ask(Query::Task { task: id.clone() }).unwrap(),
            QueryResult::Task(expected.clone())
        );
        assert_eq!(
            peer.ask(Query::Task { task: number }).unwrap(),
            QueryResult::Task(expected)
        );
    }
}

/// What this client would have if it had just taken a snapshot.
fn trimmed(peer: &Peer) -> State {
    let mut state = peer.state.clone();
    let (actor, now) = (peer.actor(), peer.world.now());
    state.comments.clear();
    state.invites.retain(|_, invite| invite.is_pending(now));
    state
        .inbox_acks
        .retain(|(principal, _), _| principal == actor.principal_id());
    state
}

#[test]
fn queries_and_snapshots_agree_with_core() {
    let mut done: BTreeSet<String> = BTreeSet::new();
    for seed in 1..=4 {
        let world = World::new();
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15 ^ seed);
        let mut admin = world.found();
        let mut people = vec![admin.admit(), admin.admit()];
        let keys = [admin.delegate(None), admin.delegate(None)];
        people.extend(keys.iter().map(|key| world.login(key, Sync::Snapshot)));

        // The ephemeral keys sort differently in every run. Choose targets in
        // enrollment order so the same seed exercises the same permissions.
        let actors: Vec<_> = std::iter::once(&admin)
            .chain(&people)
            .map(Peer::actor)
            .collect();
        for step in 0..400 {
            world.wait(dice.roll(8) as i64 * MINUTE);
            let turn = dice.roll(people.len() + 1);
            let peer = people.get_mut(turn).unwrap_or(&mut admin);
            peer.read();
            let command =
                random_command(&mut dice, &peer.state, &actors, &peer.actor(), world.now());
            if let Some(Ok(event)) = command.map(|command| peer.run(command)) {
                done.insert(format!("{:?}", event.activity.kind));
            }
            admin.read();
            if step % 80 == 79 {
                let full = admin.state.clone();
                for peer in people.iter_mut().chain([&mut admin]) {
                    peer.read();
                    compare(peer, &full, world.now());
                    assert_eq!(world.login(&peer.key, Sync::Snapshot).state, trimmed(peer));
                }
            }
        }
        assert_eq!(
            moved(&world, &admin),
            0,
            "records that a new workspace would lack"
        );
    }
    assert_eq!(done.len(), 16, "every kind of command happened: {done:?}");
}

/// Exports the workspace, restores it into a new one, and counts the differences.
fn moved(world: &World, admin: &Peer) -> usize {
    let mut source = world.login(&admin.key, Sync::None);
    let mut backup = WorkspaceExport {
        format: WorkspaceExport::FORMAT,
        files: Default::default(),
        exported_at: world.now(),
        seq: 0,
        changes: vec![],
        bodies: vec![],
        activity: vec![],
    };
    let mut cursor = None;
    loop {
        let QueryResult::Export(page) = source
            .ask(Query::Export {
                cursor,
                files: true,
            })
            .unwrap()
        else {
            panic!()
        };
        backup.seq = page.seq;
        backup.changes.extend(page.changes);
        backup.bodies.extend(page.bodies);
        backup.activity.extend(page.activity);
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(backup.activity.len() as i64, backup.seq);

    // Compare what was exported to the sending client first. On restore,
    // unverified reports and unpublished contributions are normalized.
    let mut strategy = strategy::Board::default();
    let mut intel = intel::Board::default();
    let mut restored_strategy = strategy::Board::default();
    let mut restored_intel = intel::Board::default();
    for change in &backup.changes {
        match change {
            Change::Strategy(record) => {
                strategy.put(*record.clone());
                restored_strategy.put(strategy::restored(*record.clone()).unwrap());
            }
            Change::Intel(record) => {
                intel.put(*record.clone());
                restored_intel.put(intel::restored(*record.clone()).unwrap());
            }
            Change::Ops(_) => panic!("a restore must not reinstate operator authority"),
            _ => {}
        }
    }
    assert_eq!(strategy, admin.state.strategy);
    assert_eq!(intel, admin.state.intel);

    let copy = World::new();
    copy.0.now.set(world.now());
    let mut target = copy.dial(&admin.key);
    let ClientMessage::CreateWorkspace { proof, .. } = target.create(true) else {
        panic!()
    };
    target.say(&ClientMessage::CreateWorkspace {
        proof,
        op_id: admin.actor().member_id,
        workspace_name: "Copy".into(),
        member_name: "Ada".into(),
        device_label: "laptop".into(),
        restore: true,
        sync: Sync::Snapshot,
    });
    target.welcomed();
    for command in restore_commands(backup).unwrap() {
        target.run(command).unwrap();
    }
    let (old, new) = (&admin.state, &target.state);
    assert_eq!(new.strategy, restored_strategy);
    assert_eq!(new.intel, restored_intel);
    assert_eq!(new.ops, ops::Board::default());
    assert_eq!(copy.count("sealed_contributions"), 0);
    let same_text = |id: &Id| {
        let query = || Query::Submission {
            submission_id: id.clone(),
        };
        let from = copy.login(&admin.key, Sync::None).ask(query());
        from == world.login(&admin.key, Sync::None).ask(query())
    };
    old.tasks.len().abs_diff(new.tasks.len())
        + old.reviews.len().abs_diff(new.reviews.len())
        + usize::from(old.submissions != new.submissions)
        + usize::from(old.questions != new.questions)
        + usize::from(old.comments != new.comments)
        + usize::from(old.projects != new.projects)
        + usize::from(old.inbox_acks != new.inbox_acks)
        + old
            .submissions
            .keys()
            .take(3)
            .filter(|id| !same_text(id))
            .count()
}

// ---------------------------------------------------------------- bounds

#[test]
fn long_histories_come_in_pages() {
    let world = World::new();
    let mut admin = world.found();
    let task_id = admin.task("Long");
    let body = "word ".repeat(3_000);
    for _ in 0..90 {
        admin
            .run(Command::AddComment {
                task_id: task_id.clone(),
                body: body.clone(),
            })
            .unwrap();
    }
    let largest = "x".repeat(limits::SUBMISSION_BODY_MAX);
    admin.run(claim(&task_id)).unwrap();
    let submission_id = admin
        .run(Command::SubmitWork {
            task_id: task_id.clone(),
            claim_id: None,
            title: "Needle".into(),
            body: format!("{} haystack", &largest[9..]),
            reviewers: vec![None],
        })
        .unwrap()
        .op_id;

    let mut comments = vec![];
    let mut query = Query::Task { task: "#1".into() };
    let mut pages = 0;
    loop {
        let QueryResult::Task(page) = admin.ask(query).unwrap() else {
            panic!()
        };
        assert!(encode(&page).unwrap().len() < PAGE_BYTES + 110_000);
        comments.splice(0..0, page.comments);
        pages += 1;
        match page.older {
            Some(before) => {
                query = Query::TaskHistory {
                    task_id: task_id.clone(),
                    before,
                }
            }
            None => break,
        }
    }
    assert!(pages > 1);
    assert_eq!(comments, task_detail(&admin.state, "1").unwrap().comments);
    let bad = Query::TaskHistory {
        task_id: task_id.clone(),
        before: "yesterday".into(),
    };
    assert_eq!(code(admin.ask(bad)), ErrorCode::Invalid);

    // Bodies are searched here, because clients do not have them.
    let QueryResult::Search { hits } = admin
        .ask(Query::Search {
            text: "needle haystack".into(),
            limit: None,
        })
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        hits.iter().map(|hit| &hit.id).collect::<Vec<_>>(),
        [&submission_id]
    );
    let words = Query::Search {
        text: "a ".repeat(9),
        limit: None,
    };
    assert_eq!(code(admin.ask(words)), ErrorCode::LimitExceeded);

    let mut before_seq = None;
    let mut rows = 0;
    loop {
        let limit = Some(40);
        let query = Query::Activity {
            before_seq,
            task_id: Some(task_id.clone()),
            project_id: None,
            limit,
        };
        let QueryResult::Activity { activity, next } = admin.ask(query).unwrap() else {
            panic!()
        };
        rows += activity.len();
        before_seq = next;
        if next.is_none() {
            break;
        }
    }
    assert_eq!(rows, 93);

    let mut member = admin.admit();
    assert_eq!(
        code(member.ask(Query::Export {
            cursor: None,
            files: false
        })),
        ErrorCode::Forbidden
    );
    let bad = Query::Export {
        files: false,
        cursor: Some("99:0".into()),
    };
    assert_eq!(code(admin.ask(bad)), ErrorCode::Invalid);
}

#[test]
fn the_schema_refuses_what_core_would_never_write() {
    let world = World::new();
    let mut admin = world.found();
    let task_id = admin.task("Work");
    let submit = |body: &str| Command::SubmitWork {
        task_id: task_id.clone(),
        claim_id: None,
        title: String::new(),
        body: body.into(),
        reviewers: vec![],
    };
    admin.run(submit("First")).unwrap();
    let refuses = |sql: &str| assert!(world.0.sqlite.execute(sql, []).is_err(), "{sql}");
    refuses("UPDATE submissions SET body = 'Changed'");
    refuses("UPDATE submissions SET data = json_set(data, '$.title', 'Changed')");
    refuses("INSERT INTO tasks (id, data) SELECT 'copy', data FROM tasks");
    refuses("INSERT INTO submissions (id, data, body) SELECT 'copy', data, body FROM submissions");
    refuses(
        "INSERT INTO comments (id, data) VALUES ('c', '{\"task_id\":\"none\",\"created_at\":1}')",
    );
    refuses("INSERT INTO activity (seq, op_id, data) SELECT seq + 1, op_id, data FROM activity");

    // A newer schema than this code knows, after a rollback of the Worker.
    let newer = "INSERT INTO schema_version VALUES (99, 0)";
    world.0.sqlite.execute(newer, []).unwrap();
    let mut peer = world.dial(&admin.key);
    peer.say(&peer.authenticate(Sync::None));
    assert_eq!(peer.refused().0, ErrorCode::Internal);
}

/// Statements that read a whole table, each for a reason.
const SCANS: [&str; 17] = [
    // One row, or bounded by core to a few hundred short ones.
    "FROM sqlite_master",
    "SELECT data FROM workspace",
    "SELECT data FROM members",
    "SELECT data FROM identities",
    "SELECT data FROM projects",
    // Complete, size-limited boards. No other reads of these tables get an exception.
    "SELECT data FROM operators ORDER BY id",
    "SELECT data FROM strategy ORDER BY id",
    "SELECT data FROM intelligence ORDER BY id",
    "FROM schema_version",
    // Status counts everything, search looks at the newest rows.
    "count(*) FILTER",
    "count(*) FROM reviews",
    "count(*) FROM questions",
    "LIMIT 5000",
    "LIMIT 10000",
    // Newest first until the page is full.
    "FROM activity WHERE data ->> '$.kind' <> 'runtime_tick' ORDER BY seq DESC LIMIT",
    "WHERE closed ORDER BY updated_at DESC, id DESC LIMIT",
    "SELECT data FROM tasks WHERE number <",
];

#[test]
fn statements_use_indexes() {
    let world = World::new();
    let mut admin = world.found();
    let mut member = admin.admit();
    let task_id = admin.task("Work");
    member.read();
    let member_id = member.actor().member_id;
    let reviewers = vec![Some(Target::member(&member_id))];
    let submit = Command::SubmitWork {
        task_id,
        claim_id: None,
        title: String::new(),
        body: "Done".into(),
        reviewers,
    };
    admin.run(submit).unwrap();
    let full = admin.state.clone();
    compare(&mut admin, &full, world.now());
    moved(&world, &admin);
    world.login(&admin.key, Sync::Since(1));
    let activity = |task_id, project_id| Query::Activity {
        before_seq: None,
        task_id,
        project_id,
        limit: None,
    };
    admin.ask(activity(None, None)).unwrap();
    admin.ask(activity(Some("t".into()), None)).unwrap();
    admin.ask(activity(None, Some("p".into()))).unwrap();
    admin.ask(Query::Members).unwrap();
    admin.run(Command::RevokeMember { member_id }).unwrap();

    let statements: BTreeSet<String> = world.statements().into_iter().collect();
    assert!(statements.len() > 60, "{}", statements.len());
    for sql in statements {
        if !["SELECT", "INSERT", "UPDATE"]
            .iter()
            .any(|verb| sql.starts_with(verb))
        {
            continue;
        }
        let mut statement = world
            .0
            .sqlite
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let params = vec![Sqlite::Null; statement.parameter_count()];
        let plan = statement
            .query_map(rusqlite::params_from_iter(params), |row| row.get(3))
            .unwrap();
        let plan: Vec<String> = plan.map(Result::unwrap).collect();
        let scans = |step: &String| {
            step.starts_with("SCAN")
                && !step.starts_with("SCAN (")
                // The bounded list of pinned task IDs, supplied as a parameter.
                && !step.starts_with("SCAN json_each VIRTUAL TABLE")
        };
        if plan.iter().any(scans) && !SCANS.iter().any(|known| sql.contains(known)) {
            panic!("reads a whole table: {sql}\n{plan:#?}");
        }
    }
}

#[test]
fn inbox_pages_prioritize_blockers_and_continue_after_a_removed_row() {
    let world = World::new();
    let mut owner = world.found();
    let mut other = owner.admit();
    let task = owner.task("Choose");
    let question = owner
        .run(Command::AskQuestion {
            task_id: task,
            submission_id: None,
            target: Some(other.actor().as_target()),
            blocking: true,
            body: "Which option?".into(),
        })
        .unwrap()
        .op_id;
    world.wait(1);
    let mut assigned = vec![];
    for name in ["A", "B", "C"] {
        assigned.push(
            owner
                .run(new_task(name, "", Some(other.actor().as_target())))
                .unwrap()
                .op_id,
        );
    }
    let page = |after| Query::Inbox {
        include_acked: false,
        limit: Some(1),
        after,
    };
    let QueryResult::Inbox {
        items, next, seq, ..
    } = other.ask(page(None)).unwrap()
    else {
        panic!()
    };
    assert_eq!(items.len(), 1);
    assert!(items[0].blocking);
    assert_eq!(items[0].subject_id, question);
    assert_eq!(seq, world.db().seq().unwrap());
    let mut cursor = next.unwrap();
    other
        .run(Command::AnswerQuestion {
            question_id: question,
            body: "A".into(),
        })
        .unwrap();
    let mut ids = vec![];
    loop {
        let QueryResult::Inbox { items, next, .. } = other.ask(page(Some(cursor))).unwrap() else {
            panic!()
        };
        assert_eq!(items.len(), 1);
        ids.push(items[0].task_id.clone());
        let Some(next) = next else { break };
        cursor = next;
        assert!(ids.len() < 3);
    }
    assert_eq!(ids, assigned);
    assert_eq!(
        other.ask(page(Some("invalid".into()))).unwrap_err().code,
        ErrorCode::Invalid
    );
}

#[test]
fn the_inbox_rechecks_hidden_assignments_at_lease_expiry() {
    let world = World::new();
    let mut owner = world.found();
    let agent = owner.delegate(None);
    let mut sibling = world.login(&agent, Sync::Snapshot);
    let task = owner
        .run(new_task("Wait", "", Some(owner.actor().as_target())))
        .unwrap()
        .op_id;
    owner.run(claim(&task)).unwrap();
    let page = || Query::Inbox {
        include_acked: false,
        limit: None,
        after: None,
    };
    let QueryResult::Inbox {
        items,
        refresh_at,
        seq,
        ..
    } = sibling.ask(page()).unwrap()
    else {
        panic!()
    };
    assert!(items.is_empty());
    let at = refresh_at.unwrap();
    assert_eq!(
        at,
        owner.state.tasks[&task].claim.as_ref().unwrap().expires_at
    );
    world.wait(at - world.now());
    let QueryResult::Inbox {
        items,
        refresh_at,
        seq: later,
        ..
    } = sibling.ask(page()).unwrap()
    else {
        panic!()
    };
    assert_eq!(items[0].task_id, task);
    assert_eq!(seq, later);
    assert!(refresh_at.is_none());
}
