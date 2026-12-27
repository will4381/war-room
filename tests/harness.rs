//! Real `war-client` connections with in-memory keys, against a real local Worker.
//!
//! Failure messages name the person and what they were doing, because most assertions run inside `async`
//! helpers where `#[track_caller]` has no effect.

use std::{
    collections::BTreeSet,
    env,
    fmt::Debug,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
    time::{sleep, timeout},
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};
use war_client::{Client, ConnectOptions, Endpoint, Error, Start, Status, Update, new_id};
use war_core::{
    Actor, ActorKind, Capability, Challenge, Command, ErrorCode, Event, InboxItem, InboxKind,
    Invitation, Millis, Priority, PublicIdentity, Role, SignedInvitation, State, Target, Task,
};
use war_identity::PrivateIdentity;
use war_protocol::{
    ClientMessage, Query, QueryResult, ServerMessage, decode, encode, workspace_path,
};

/// Long enough for a busy machine. Nothing sleeps this long unless it is about to fail.
pub const PATIENCE: Duration = Duration::from_secs(20);
pub const HOUR: Millis = 60 * 60_000;

pub type Key = Arc<PrivateIdentity>;

pub fn human() -> Key {
    Arc::new(PrivateIdentity::ephemeral(ActorKind::Human).expect("the OS random generator works"))
}

pub fn agent() -> Key {
    Arc::new(PrivateIdentity::ephemeral(ActorKind::Agent).expect("the OS random generator works"))
}

/// Only plaintext loopback is accepted, so this suite can never reach a deployed Worker.
pub fn endpoint() -> Endpoint {
    let url = env::var("WAR_TEST_ENDPOINT")
        .expect("set WAR_TEST_ENDPOINT to a local Worker, or run scripts/test-live.sh");
    assert!(
        url.starts_with("ws://"),
        "WAR_TEST_ENDPOINT must be ws:// on loopback, not {url}"
    );
    Endpoint::parse(&url).expect("WAR_TEST_ENDPOINT is a loopback origin")
}

// ---------------------------------------------------------------- people

/// One key with one live connection. Every update is recorded with its arrival time.
pub struct Peer {
    pub name: String,
    pub key: Key,
    pub client: Client,
    journal: Arc<Mutex<Vec<(Instant, Update)>>>,
}

impl Peer {
    pub async fn connect(name: &str, key: &Key, options: ConnectOptions) -> Result<Self, Error> {
        let client = Client::connect(options).await?;
        let journal = Arc::new(Mutex::new(Vec::new()));
        let mut updates = client.updates();
        let sink = journal.clone();
        tokio::spawn(async move {
            while let Some(update) = updates.next().await {
                sink.lock().unwrap().push((Instant::now(), update));
            }
        });
        Ok(Self {
            name: name.into(),
            key: key.clone(),
            client,
            journal,
        })
    }

    pub fn actor(&self) -> Actor {
        self.client
            .welcome()
            .expect("connected clients have a welcome")
            .identity
            .actor()
    }

    pub fn member_id(&self) -> String {
        self.actor().member_id
    }

    /// Addresses exactly this key if it is an agent, else the person.
    pub fn target(&self) -> Target {
        self.actor().as_target()
    }

    /// Runs a command that must succeed.
    pub async fn does(&self, what: &str, command: Command) -> Arc<Event> {
        let result = self.client.command(command).await;
        result
            .unwrap_or_else(|e| panic!("{} could not {what}: {e:?}", self.name))
            .event
    }

    /// Runs a command that the server must refuse with this code.
    pub async fn cannot(&self, what: &str, command: Command, code: ErrorCode) {
        refused(
            &format!("{}: {what}", self.name),
            self.client.command(command).await,
            code,
        );
    }

    pub async fn query(&self, what: &str, query: Query) -> QueryResult {
        let result = self.client.query(query).await;
        result.unwrap_or_else(|e| panic!("{} could not read {what}: {e:?}", self.name))
    }

    /// Waits until this client's own in-memory state shows something.
    pub async fn sees<T>(&self, what: &str, find: impl Fn(&State) -> Option<T>) -> T {
        eventually(|| find(&self.client.state()))
            .await
            .unwrap_or_else(|| {
                let status = self.client.status().borrow().clone();
                let seq = self.client.state().seq;
                panic!(
                    "{} never saw {what}; stuck at seq {seq}, connection {status:?}",
                    self.name
                )
            })
    }

    pub async fn sees_task(&self, what: &str, id: &str, is: impl Fn(&Task) -> bool) -> Task {
        self.sees(what, |s| s.tasks.get(id).filter(|t| is(t)).cloned())
            .await
    }

    pub async fn catches_up(&self, seq: i64) {
        self.sees(&format!("seq {seq}"), |s| (s.seq >= seq).then_some(()))
            .await;
    }

    /// The server's inbox, after checking that the in-memory view derives the same one.
    pub async fn inbox(&self, include_acked: bool) -> Vec<InboxItem> {
        let query = Query::Inbox {
            include_acked,
            limit: None,
            after: None,
        };
        let QueryResult::Inbox { items, .. } = self.query("the inbox", query).await else {
            panic!(
                "{}: an inbox query was answered with something else",
                self.name
            )
        };
        let me = self.actor();
        self.sees("the same inbox as the server", |state| {
            let local = war_core::inbox(state, &me, self.client.server_now(), include_acked);
            (local == items).then_some(())
        })
        .await;
        items
    }

    pub async fn inbox_kinds(&self) -> BTreeSet<String> {
        self.inbox(false)
            .await
            .iter()
            .map(|i| format!("{:?}", i.kind))
            .collect()
    }

    /// The one unhandled inbox item of this kind.
    pub async fn inbox_item(&self, kind: InboxKind) -> InboxItem {
        let mut items = self.inbox(false).await;
        items.retain(|i| i.kind == kind);
        assert_eq!(
            items.len(),
            1,
            "{}: {kind:?} items in the inbox: {items:#?}",
            self.name
        );
        items.remove(0)
    }

    /// Waits for the final status after the server ended the session, and returns the reason.
    pub async fn is_cut_off(&self, what: &str) -> Error {
        let mut status = self.client.status();
        let closed = status.wait_for(|s| matches!(s, Status::Closed { .. }));
        match timeout(PATIENCE, closed).await {
            Ok(Ok(s)) => match &*s {
                Status::Closed { error: Some(error) } => error.clone(),
                other => panic!(
                    "{} after {what}: closed without a reason: {other:?}",
                    self.name
                ),
            },
            _ => panic!(
                "{} is still connected after {what}: {:?}",
                self.name,
                self.client.status().borrow().clone()
            ),
        }
    }

    // ------------------------------------------------------------ journal

    pub fn received_at(&self, op_id: &str) -> Option<Instant> {
        self.journal
            .lock()
            .unwrap()
            .iter()
            .find_map(|(at, update)| match update {
                Update::Event(event) if event.op_id == op_id => Some(*at),
                _ => None,
            })
    }

    /// Sequence numbers in order of arrival: of every snapshot, and of every event.
    fn sequences(&self) -> (Vec<i64>, Vec<i64>) {
        let (mut snapshots, mut events) = (vec![], vec![]);
        for (_, update) in self.journal.lock().unwrap().iter() {
            match update {
                Update::Reset { seq } => snapshots.push(*seq),
                Update::Event(event) => events.push(event.seq()),
                _ => {}
            }
        }
        (snapshots, events)
    }

    pub fn snapshots(&self) -> usize {
        self.sequences().0.len()
    }

    /// Since the first snapshot, every event up to `seq` was announced exactly once and in order, and
    /// no second snapshot papered over a gap.
    pub async fn assert_unbroken_until(&self, seq: i64) {
        self.catches_up(seq).await;
        eventually(|| (self.sequences().1.last() >= Some(&seq)).then_some(())).await;
        let (snapshots, mut events) = self.sequences();
        let [first] = snapshots[..] else {
            panic!(
                "{}: expected one snapshot, but got them at {snapshots:?}",
                self.name
            )
        };
        events.retain(|s| *s <= seq);
        let expected: Vec<i64> = (first + 1..=seq).collect();
        assert_eq!(
            events, expected,
            "{}: the event sequence has a gap, repeat or swap",
            self.name
        );
    }
}

/// Both hold the same workspace. Compares record by record, so a failure names the record. Leaves out what
/// a snapshot does: comments, spent invitations, and other people's inbox acks.
pub fn assert_same_workspace(what: &str, left: &State, right: &State, now: Millis) {
    assert_eq!(left.seq, right.seq, "{what}: sequence");
    assert_eq!(left.workspace, right.workspace, "{what}: workspace");
    macro_rules! same {
        ($($field:ident)*) => {$(
            let ids = |s: &State| s.$field.keys().cloned().collect::<Vec<_>>();
            assert_eq!(ids(left), ids(right), "{what}: IDs of {}", stringify!($field));
            for (id, record) in &left.$field {
                assert_eq!(record, &right.$field[id], "{what}: {} {id}", stringify!($field));
            }
        )*};
    }
    same!(members identities projects tasks submissions reviews questions);
    // A connected administrator also saw the consume/revoke events. Only still-pending
    // invitations are sent to late arrivals. Compare the complete records for that set.
    let pending = |state: &State| {
        state
            .invites
            .values()
            .filter(|i| i.is_pending(now))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(pending(left), pending(right), "{what}: pending invitations");
    assert_eq!(left.activity, right.activity, "{what}: activity");
}

#[track_caller]
pub fn refused<T: Debug>(what: &str, result: Result<T, Error>, code: ErrorCode) {
    match result {
        Err(error) if error.code() == Some(code) => {}
        Err(error) => panic!("{what}: expected {code:?}, but got {error:?}"),
        Ok(value) => panic!("{what}: expected {code:?}, but it was allowed: {value:#?}"),
    }
}

/// Polls until there is a value, or gives up after [`PATIENCE`].
pub async fn eventually<T>(mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        sleep(Duration::from_millis(5)).await;
    }
}

// ---------------------------------------------------------------- workspace

/// A disposable workspace with a random ID.
pub struct Room {
    pub id: String,
    pub endpoint: Endpoint,
}

impl Room {
    /// An address where nothing exists yet.
    pub fn vacant() -> Self {
        Self {
            id: format!("test-{}", new_id()),
            endpoint: endpoint(),
        }
    }

    /// Will founds a workspace and is its administrator.
    pub async fn found() -> (Self, Peer) {
        let room = Self::vacant();
        let key = human();
        let options = room.founding(&key);
        let will = Peer::connect("Will", &key, options)
            .await
            .unwrap_or_else(|e| {
                let hint = match e.code() {
                    Some(ErrorCode::Forbidden) => {
                        "\nRun the local Worker without WAR_WORKSPACE_CREATORS."
                    }
                    _ => "",
                };
                panic!(
                    "Will could not create a workspace at {}: {e:?}{hint}",
                    room.endpoint
                )
            });
        (room, will)
    }

    pub fn founding(&self, key: &Key) -> ConnectOptions {
        let mut options = self.options(key);
        options.start = Start::CreateWorkspace {
            op_id: new_id(),
            workspace_name: "Acceptance".into(),
            member_name: "Will".into(),
            device_label: "Will's laptop".into(),
            restore: false,
        };
        options
    }

    pub fn options(&self, key: &Key) -> ConnectOptions {
        let mut options = ConnectOptions::new(self.endpoint.clone(), &*self.id, key.clone());
        options.timeout = PATIENCE;
        options
    }

    /// Another connection for a key that is already registered.
    pub async fn enter(&self, name: &str, key: &Key) -> Result<Peer, Error> {
        Peer::connect(name, key, self.options(key)).await
    }

    /// Signed, but not registered: send `CreateInvite` to make it usable.
    pub fn invitation(
        &self,
        inviter: &Peer,
        recipient: &PublicIdentity,
        role: Role,
        lifetime: Millis,
    ) -> SignedInvitation {
        let now = inviter.client.server_now();
        let invitation = Invitation {
            id: new_id(),
            workspace_id: self.id.clone(),
            workspace_name: "Acceptance".into(),
            endpoint: self.endpoint.as_str().into(),
            inviter: inviter.key.public().clone(),
            recipient_id: recipient.id.clone(),
            role,
            issued_at: now,
            expires_at: now + lifetime,
            link_from: None,
        };
        inviter
            .key
            .sign_invitation(invitation)
            .expect("the invitation is well-formed")
    }

    /// Signs and registers an invitation.
    pub async fn invite(
        &self,
        inviter: &Peer,
        recipient: &Key,
        lifetime: Millis,
    ) -> SignedInvitation {
        let signed = self.invitation(inviter, recipient.public(), Role::Member, lifetime);
        let result = inviter
            .client
            .command_with_id(&*signed.invitation.id, invite(&signed))
            .await;
        result.unwrap_or_else(|e| panic!("{} could not invite: {e:?}", inviter.name));
        signed
    }

    pub fn joining(&self, key: &Key, name: &str, invitation: &SignedInvitation) -> ConnectOptions {
        let mut options = self.options(key);
        options.start = Start::JoinWorkspace {
            op_id: new_id(),
            invitation: Box::new(invitation.clone()),
            link_key: None,
            member_name: name.into(),
            device_label: format!("{name}'s laptop"),
        };
        options
    }

    pub async fn join(
        &self,
        name: &str,
        key: &Key,
        invitation: &SignedInvitation,
    ) -> Result<Peer, Error> {
        Peer::connect(name, key, self.joining(key, name, invitation)).await
    }

    /// Invites a new person and lets them join.
    pub async fn admit(&self, inviter: &Peer, name: &str) -> Peer {
        let key = human();
        let invitation = self.invite(inviter, &key, HOUR).await;
        let joined = self.join(name, &key, &invitation).await;
        joined.unwrap_or_else(|e| panic!("{name} could not join: {e:?}"))
    }

    /// `owner` delegates a new agent key, and the agent connects with it.
    pub async fn delegate(
        &self,
        owner: &Peer,
        name: &str,
        capabilities: impl IntoIterator<Item = Capability>,
        expires_at: Option<Millis>,
    ) -> Peer {
        let key = agent();
        let command = Command::AuthorizeAgent {
            identity: key.public().clone(),
            label: name.into(),
            capabilities: capabilities.into_iter().collect(),
            expires_at,
        };
        owner.does(&format!("delegate to {name}"), command).await;
        let connected = self.enter(name, &key).await;
        connected.unwrap_or_else(|e| panic!("{name} could not connect: {e:?}"))
    }
}

/// Two people, each with an agent that can do everything an agent can do.
pub struct Team {
    pub room: Room,
    pub will: Peer,
    pub wills_agent: Peer,
    pub alex: Peer,
    pub alexs_agent: Peer,
}

impl Team {
    pub async fn assemble() -> Self {
        let (room, will) = Room::found().await;
        let wills_agent = room
            .delegate(&will, "Will's agent", Capability::all(), None)
            .await;
        let alex = room.admit(&will, "Alex").await;
        let alexs_agent = room
            .delegate(&alex, "Alex's agent", Capability::all(), None)
            .await;
        Self {
            room,
            will,
            wills_agent,
            alex,
            alexs_agent,
        }
    }

    pub fn everyone(&self) -> [&Peer; 4] {
        [&self.will, &self.wills_agent, &self.alex, &self.alexs_agent]
    }
}

// ---------------------------------------------------------------- commands

pub fn invite(signed: &SignedInvitation) -> Command {
    Command::CreateInvite {
        invitation: signed.clone(),
    }
}

pub fn create_project(name: &str) -> Command {
    Command::CreateProject {
        name: name.into(),
        description: String::new(),
    }
}

pub fn create_task(title: &str) -> Command {
    create_task_in(None, title)
}

pub fn create_task_in(project_id: Option<&str>, title: &str) -> Command {
    Command::CreateTask {
        title: title.into(),
        body: String::new(),
        project_id: project_id.map(Into::into),
        priority: Priority::Normal,
        assignee: None,
    }
}

pub fn claim(task_id: &str) -> Command {
    Command::ClaimTask {
        task_id: task_id.into(),
        lease_ms: None,
    }
}

pub fn submit(task_id: &str, claim: Option<&str>, body: &str, reviewer: Option<&Peer>) -> Command {
    Command::SubmitWork {
        task_id: task_id.into(),
        claim_id: claim.map(Into::into),
        title: String::new(),
        body: body.into(),
        reviewers: reviewer
            .map(|peer| Some(peer.target()))
            .into_iter()
            .collect(),
    }
}

pub fn complete(task_id: &str, note: Option<&str>) -> Command {
    Command::CompleteTask {
        task_id: task_id.into(),
        note: note.map(Into::into),
        force: false,
    }
}

pub fn ask(task_id: &str, blocking: bool, body: &str) -> Command {
    Command::AskQuestion {
        task_id: task_id.into(),
        submission_id: None,
        target: None,
        blocking,
        body: body.into(),
    }
}

pub fn comment(task_id: &str, body: &str) -> Command {
    Command::AddComment {
        task_id: task_id.into(),
        body: body.into(),
    }
}

// ---------------------------------------------------------------- broken networks

#[derive(Clone, Copy, PartialEq)]
enum Line {
    Up,
    /// The Worker hears the client, but its answers are lost.
    Deaf,
    /// Open connections break, and new ones are dropped.
    Down,
}

/// A loopback TCP relay in front of the Worker, for breaking one client's network. It never reads or
/// writes a message of its own.
pub struct Network {
    pub endpoint: Endpoint,
    line: watch::Sender<Line>,
}

impl Network {
    pub async fn to(worker: &Endpoint) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a free loopback port");
        let address = listener.local_addr().expect("a bound address");
        let (line, state) = watch::channel(Line::Up);
        let worker = worker.authority().to_owned();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                if *state.borrow() != Line::Down {
                    tokio::spawn(relay(client, worker.clone(), state.clone()));
                }
            }
        });
        let endpoint = Endpoint::parse(&format!("ws://{address}")).expect("a loopback origin");
        Self { endpoint, line }
    }

    pub fn lose_answers(&self) {
        self.line.send_replace(Line::Deaf);
    }

    /// Breaks the connection, and waits until the client has noticed.
    pub async fn go_down(&self, peer: &Peer) {
        self.line.send_replace(Line::Down);
        let noticed =
            eventually(|| (*peer.client.status().borrow() != Status::Ready).then_some(())).await;
        assert!(
            noticed.is_some(),
            "{} did not notice the broken connection",
            peer.name
        );
    }

    /// Comes back, and waits until the client has reconnected by itself.
    pub async fn come_back(&self, peer: &Peer) {
        self.line.send_replace(Line::Up);
        let ready = eventually(|| {
            peer.client.retry_now(); // Skips the back-off, not the reconnection logic.
            matches!(*peer.client.status().borrow(), Status::Ready).then_some(())
        });
        let status = || peer.client.status().borrow().clone();
        assert!(
            ready.await.is_some(),
            "{} never reconnected: {:?}",
            peer.name,
            status()
        );
    }
}

async fn relay(client: TcpStream, worker: String, mut line: watch::Receiver<Line>) {
    let Ok(server) = TcpStream::connect(worker).await else {
        return;
    };
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let now = line.clone();
    let answers = async {
        let mut buffer = vec![0; 16 * 1024];
        while let Ok(n @ 1..) = from_server.read(&mut buffer).await {
            let lost = *now.borrow() == Line::Deaf;
            if !lost && to_client.write_all(&buffer[..n]).await.is_err() {
                break;
            }
        }
    };
    let down = async {
        line.wait_for(|line| *line == Line::Down).await.ok();
    };
    // Dropping the sockets at the end closes both sides.
    tokio::select! {
        _ = tokio::io::copy(&mut from_client, &mut to_server) => {}
        _ = answers => {}
        _ = down => {}
    }
}

// ---------------------------------------------------------------- bare connections

/// A WebSocket without `war-client`, for answers to a challenge that the client would never send.
pub struct Wire {
    socket: WebSocketStream<TcpStream>,
    pub challenge: Challenge,
}

/// How the server answered an attempt to sign in.
#[derive(Debug, PartialEq)]
pub enum Answer {
    Welcomed,
    /// The close code.
    Closed(Option<u16>),
}

impl Wire {
    pub async fn open(room: &Room) -> Self {
        let tcp = TcpStream::connect(room.endpoint.authority())
            .await
            .expect("the Worker is up");
        let url = format!("{}{}", room.endpoint, workspace_path(&room.id));
        let (mut socket, _) = tokio_tungstenite::client_async(url, tcp)
            .await
            .expect("the upgrade is accepted");
        let first = timeout(PATIENCE, socket.next())
            .await
            .expect("the server speaks first");
        let Some(Ok(Message::Text(text))) = first else {
            panic!("not a challenge: {first:?}")
        };
        let Ok(ServerMessage::Challenge { challenge, .. }) = decode(&text) else {
            panic!("not a challenge: {text}")
        };
        Self { socket, challenge }
    }

    /// Sends one message and reads until the server decides.
    pub async fn send(mut self, message: &ClientMessage) -> Answer {
        let text = encode(message).expect("the message is encodable");
        self.socket
            .send(Message::text(text))
            .await
            .expect("the socket is open");
        let decision = async {
            loop {
                match self.socket.next().await {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(ServerMessage::Welcome(_)) = decode(&text) {
                            return Answer::Welcomed;
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return Answer::Closed(frame.map(|f| f.code.into()));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return Answer::Closed(None),
                }
            }
        };
        timeout(PATIENCE, decision)
            .await
            .expect("the server decides")
    }
}
