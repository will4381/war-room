//! Real TCP and Rustls on loopback, and a server that runs the real `war-core` rules and
//! `war-identity` checks, with injected faults.

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use rustls::{
    HandshakeKind, NamedGroup, RootCertStore, ServerConfig, SupportedProtocolVersion,
    crypto::{CryptoProvider, SupportedKxGroup, aws_lc_rs},
    pki_types::PrivateKeyDer,
    version::{TLS12, TLS13},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tokio_tungstenite::tungstenite::{Message, protocol::CloseFrame};
use war_core::*;
use war_identity::{PrivateIdentity, new_challenge, verify_invitation, verify_proof};
use war_protocol::*;

use crate::{client::lock, transport::Connector, *};

const HYBRID: &[&dyn SupportedKxGroup] = &[aws_lc_rs::kx_group::X25519MLKEM768];
const CLASSICAL: &[&dyn SupportedKxGroup] =
    &[aws_lc_rs::kx_group::X25519, aws_lc_rs::kx_group::SECP256R1];

// ---------------------------------------------------------------- TLS

struct Tls {
    roots: RootCertStore,
    acceptor: TlsAcceptor,
    connector: Connector,
}

fn tls(
    name: &str,
    groups: &[&'static dyn SupportedKxGroup],
    versions: &[&'static SupportedProtocolVersion],
) -> Tls {
    let cert = rcgen::generate_simple_self_signed([name.to_owned()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let provider = CryptoProvider {
        kx_groups: groups.to_vec(),
        ..aws_lc_rs::default_provider()
    };
    let key = PrivateKeyDer::Pkcs8(cert.signing_key.serialize_der().into());
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key)
        .unwrap();
    Tls {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        connector: Connector::with_roots(roots.clone()),
        roots,
    }
}

/// What a server saw of one connection.
#[derive(Debug, PartialEq)]
struct Seen {
    handshake: Option<HandshakeKind>,
    /// Decrypted, so any HTTP would be counted.
    application_bytes: usize,
}

/// Accepts one connection, answers its first bytes with `reply`, and reads until the end.
async fn observe(acceptor: TlsAcceptor, reply: &'static str) -> (Endpoint, JoinHandle<Seen>) {
    let listener = listen().await;
    let endpoint = endpoint(listener.local_addr().unwrap());
    let seen = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let Ok(mut stream) = acceptor.accept(tcp).await else {
            return Seen {
                handshake: None,
                application_bytes: 0,
            };
        };
        let handshake = stream.get_ref().1.handshake_kind();
        let mut buffer = [0; 4096];
        let mut application_bytes = 0;
        while let Ok(n @ 1..) = stream.read(&mut buffer).await {
            application_bytes += n;
            stream.write_all(reply.as_bytes()).await.ok();
            stream.shutdown().await.ok();
        }
        Seen {
            handshake,
            application_bytes,
        }
    });
    (endpoint, seen)
}

/// On the address that clients try first. Otherwise a client can reach another program that has the same
/// port number on the other loopback address, or even its own socket.
async fn listen() -> TcpListener {
    TcpListener::bind("localhost:0").await.unwrap()
}

fn endpoint(addr: SocketAddr) -> Endpoint {
    Endpoint::parse(&format!("wss://localhost:{}", addr.port())).unwrap()
}

/// Tries a full WebSocket connection. It must fail before any application byte.
async fn refused(acceptor: TlsAcceptor, connector: &Connector) -> Error {
    let (endpoint, seen) = observe(acceptor, "").await;
    let error = connector
        .websocket(&endpoint, "/v1/workspaces/w", 1024)
        .await
        .err()
        .unwrap();
    assert_eq!(soon("server", seen).await.unwrap().application_bytes, 0);
    error
}

#[tokio::test]
async fn doctor_reports_the_negotiated_hybrid_connection() {
    let t = tls("localhost", HYBRID, &[&TLS13]);
    for _ in 0..2 {
        let (endpoint, seen) = observe(t.acceptor.clone(), "").await;
        let report = t.connector.doctor(&endpoint).await;
        assert_eq!(report.error, None);
        assert!(report.secure && report.remote_address.is_some());
        let tls = report.tls.clone().unwrap();
        assert_eq!(
            (&*tls.protocol, &*tls.key_exchange),
            ("TLS 1.3", "X25519MLKEM768")
        );
        assert!(
            tls.cipher_suite.starts_with("TLS13_"),
            "{}",
            tls.cipher_suite
        );
        assert!(tls.certificate_verified && !tls.resumed && !tls.early_data);
        // Never resumed, although this server hands out tickets. Diagnosis sends no HTTP.
        let full = Seen {
            handshake: Some(HandshakeKind::Full),
            application_bytes: 0,
        };
        assert_eq!(seen.await.unwrap(), full);
        assert_eq!(
            serde_json::to_value(&report).unwrap()["tls"]["key_exchange"],
            "X25519MLKEM768"
        );
    }
}

#[tokio::test]
async fn downgrades_are_refused_without_application_bytes() {
    for (groups, version) in [(CLASSICAL, &TLS13), (CLASSICAL, &TLS12), (HYBRID, &TLS12)] {
        let t = tls("localhost", groups, &[version]);
        let error = refused(t.acceptor.clone(), &t.connector).await;
        assert!(
            matches!(error, Error::Insecure(_)),
            "{version:?}: {error:?}"
        );
        let (endpoint, _seen) = observe(t.acceptor, "").await;
        let report = t.connector.doctor(&endpoint).await;
        assert!(!report.secure && report.tls.is_none());
        assert!(matches!(report.error, Some(Error::Insecure(_))));
    }
}

/// The second line of defence: here the configuration itself is wrong and the handshake succeeds.
#[tokio::test]
async fn negotiated_parameters_are_checked_after_the_handshake() {
    for (version, expected) in [(&TLS13, "X25519"), (&TLS12, "TLS 1.3")] {
        let t = tls("localhost", CLASSICAL, &[version]);
        let lax =
            Connector::with_provider(t.roots, aws_lc_rs::default_provider(), &[&TLS13, &TLS12]);
        let (endpoint, seen) = observe(t.acceptor, "").await;
        let error = lax
            .websocket(&endpoint, "/v1/workspaces/w", 1024)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(&error, Error::Insecure(why) if why.contains(expected)),
            "{error:?}"
        );
        let seen = seen.await.unwrap();
        assert!(
            seen.handshake.is_some(),
            "this test needs a completed handshake"
        );
        assert_eq!(seen.application_bytes, 0);
    }
}

#[tokio::test]
async fn certificates_and_host_names_are_verified() {
    let t = tls("localhost", HYBRID, &[&TLS13]);
    let error = refused(t.acceptor.clone(), Connector::shared()).await;
    assert!(
        matches!(error, Error::Certificate(_)),
        "unknown issuer: {error:?}"
    );
    let t = tls("other.example", HYBRID, &[&TLS13]);
    let error = refused(t.acceptor, &t.connector).await;
    assert!(
        matches!(error, Error::Certificate(_)),
        "wrong host: {error:?}"
    );
}

#[tokio::test]
async fn client_hello_offers_only_the_hybrid_group() {
    let listener = listen().await;
    let endpoint = endpoint(listener.local_addr().unwrap());
    let probe = tokio::spawn(async move { doctor(&endpoint).await });
    let (mut tcp, _) = listener.accept().await.unwrap();
    let mut acceptor = rustls::server::Acceptor::default();
    let accepted = loop {
        let mut buffer = [0; 4096];
        let n = tcp.read(&mut buffer).await.unwrap();
        acceptor.read_tls(&mut &buffer[..n]).unwrap();
        if let Some(accepted) = acceptor.accept().map_err(|(e, _)| e).unwrap() {
            break accepted;
        }
    };
    let hello = accepted.client_hello();
    assert_eq!(hello.named_groups().unwrap(), [NamedGroup::X25519MLKEM768]);
    assert_eq!(hello.server_name(), Some("localhost"));
    drop(tcp);
    assert!(probe.await.unwrap().error.is_some());
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let t = tls("localhost", HYBRID, &[&TLS13]);
    let reply = "HTTP/1.1 302 Found\r\nLocation: https://localhost:1/\r\nContent-Length: 0\r\n\r\n";
    let (endpoint, _seen) = observe(t.acceptor, reply).await;
    let error = t
        .connector
        .websocket(&endpoint, "/v1/workspaces/w", 1024)
        .await
        .err()
        .unwrap();
    assert_eq!(error, Error::Upgrade(302));
    assert!(error.is_final());
}

#[cfg(feature = "insecure-loopback")]
#[tokio::test]
async fn plaintext_loopback_works_but_is_never_reported_as_secure() {
    let listener = listen().await;
    let url = format!("ws://localhost:{}", listener.local_addr().unwrap().port());
    let endpoint = Endpoint::parse(&url).unwrap();
    let server = tokio::spawn(async move {
        listener.accept().await.unwrap();
        tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
            .await
            .is_ok()
    });
    let report = doctor(&endpoint).await;
    assert!(report.error.is_none() && report.tls.is_none() && !report.secure);
    let connected = Connector::shared().websocket(&endpoint, "/", 1024).await;
    assert!(connected.unwrap().1.is_none());
    assert!(server.await.unwrap());
}

#[test]
fn endpoints_are_strict_and_errors_do_not_leak() {
    for good in [
        "wss://war.example.com",
        "https://war.example.com/",
        " wss://war.example.com:443 ",
    ] {
        assert_eq!(
            Endpoint::parse(good).unwrap().as_str(),
            "wss://war.example.com"
        );
    }
    assert_eq!(
        Endpoint::parse("wss://[::1]:8443").unwrap().authority(),
        "[::1]:8443"
    );
    for bad in [
        "",
        "war.example.com",
        "ftp://hunter2",
        "ws://hunter2.example",
        "http://hunter2.example",
        "wss://user:hunter2@war.example.com",
        "wss://war.example.com/hunter2",
        "wss://war.example.com?token=hunter2",
        "wss://war.example.com#hunter2",
        "wss://hunter2:99999",
    ] {
        let error = Endpoint::parse(bad).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("hunter2"), "{error}");
        let json = serde_json::to_string(bad).unwrap();
        let error = serde_json::from_str::<Endpoint>(&json).unwrap_err();
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }
    assert_eq!(
        Endpoint::parse("ws://127.0.0.1:8787").is_ok(),
        cfg!(feature = "insecure-loopback")
    );
    assert_eq!(
        Endpoint::parse("ws://localhost:8787").is_ok(),
        cfg!(feature = "insecure-loopback")
    );
}

// ---------------------------------------------------------------- server

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fault {
    /// Commit, then drop the connection instead of answering.
    LoseAnswer,
    /// Do not deliver the next event to anyone else.
    SkipEvent,
    /// Read the next command, then never read or write again.
    Hang,
    /// Drop the connection after the first page of a snapshot.
    CutSnapshot,
    CutOps,
    /// Too many people are asking for the next release.
    BusyRelease,
    /// A deploy takes the previous version off the server during a download.
    ReplaceRelease,
}

enum Out {
    Message(Box<ServerMessage>),
    Close(u16),
    Drop,
}

#[derive(Default)]
struct World {
    state: State,
    events: Vec<Event>,
    /// Older events are served as a snapshot.
    oldest: i64,
    sessions: BTreeMap<Id, (Id, mpsc::UnboundedSender<Out>)>,
    presence: BTreeMap<Id, PresenceEntry>,
    faults: Vec<Fault>,
    syncs: Vec<Sync>,
    connections: usize,
    /// Host and port that signatures must name.
    authority: String,
    release: Option<Release>,
    /// Sent as they are, by index.
    parts: Vec<String>,
}

struct Server {
    world: Mutex<World>,
    endpoint: Endpoint,
    connector: Connector,
}

const WORKSPACE: &str = "workspace-1";

fn now() -> Millis {
    crate::client::local_now()
}

impl World {
    fn fault(&mut self, fault: Fault) -> bool {
        let found = self.faults.iter().position(|f| *f == fault);
        found.map(|i| self.faults.remove(i)).is_some()
    }

    fn op(&self, op_id: Id, identity_id: &str) -> Op {
        Op {
            op_id,
            identity_id: identity_id.into(),
            seq: self.state.seq + 1,
            now: now(),
        }
    }

    fn commit(&mut self, event: Event, from: &str) {
        assert_eq!(self.state.apply(&event), Applied::Applied);
        self.events.push(event.clone());
        let skip = self.fault(Fault::SkipEvent);
        let revoked: Vec<_> = event.revoked_identities().map(str::to_owned).collect();
        for (id, (identity, out)) in &self.sessions {
            if id != from && !skip {
                let events = vec![event.clone()];
                out.send(Out::Message(Box::new(ServerMessage::Events { events })))
                    .ok();
            }
            if revoked.contains(identity) {
                out.send(Out::Close(close::REVOKED)).ok();
            }
        }
    }

    fn deliver(&mut self, sync: Sync) -> Vec<Out> {
        self.syncs.push(sync);
        let message = |m| Out::Message(Box::new(m));
        match sync {
            Sync::None => vec![],
            Sync::Since(seq) if (self.oldest..=self.state.seq).contains(&seq) => {
                let missed: Vec<_> = self
                    .events
                    .iter()
                    .filter(|e| e.seq() > seq)
                    .cloned()
                    .collect();
                missed
                    .chunks(100)
                    .map(|c| message(ServerMessage::Events { events: c.to_vec() }))
                    .collect()
            }
            _ => {
                // One record per page, to make every boundary visible. No closed task is recent here.
                let s = &self.state;
                let shown = |id: &str| s.tasks.get(id).is_some_and(|t| !t.status.is_closed());
                let submissions = s.submissions.values().filter(|r| shown(&r.task_id));
                let reviews = s.reviews.values().filter(|r| shown(&r.task_id));
                let changes = (s.workspace.iter().cloned().map(Change::Workspace))
                    .chain(s.members.values().cloned().map(Change::Member))
                    .chain(s.identities.values().cloned().map(Change::Identity))
                    .chain((s.tasks.values().filter(|t| shown(&t.id)).cloned()).map(Change::Task))
                    .chain(submissions.cloned().map(Change::Submission))
                    .chain(reviews.cloned().map(Change::Review));
                let mut pages: Vec<_> = changes
                    .map(|c| SnapshotPage {
                        seq: s.seq,
                        first: false,
                        last: false,
                        changes: vec![c],
                        activity: vec![],
                    })
                    .collect();
                pages.first_mut().unwrap().first = true;
                pages.last_mut().unwrap().last = true;
                let cut = self.fault(Fault::CutSnapshot);
                pages.truncate(if cut { 1 } else { usize::MAX });
                let mut out: Vec<_> = pages
                    .into_iter()
                    .map(|p| message(ServerMessage::Snapshot(p)))
                    .collect();
                out.extend(cut.then_some(Out::Drop));
                out
            }
        }
    }
}

impl Server {
    async fn start() -> Arc<Self> {
        let t = tls("localhost", HYBRID, &[&TLS13]);
        let listener = listen().await;
        let server = Arc::new(Self {
            world: Mutex::default(),
            endpoint: endpoint(listener.local_addr().unwrap()),
            connector: t.connector,
        });
        server.world().authority = server.endpoint.authority().into();
        let accepting = server.clone();
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let (server, acceptor) = (accepting.clone(), t.acceptor.clone());
                tokio::spawn(async move {
                    if let Ok(stream) = acceptor.accept(tcp).await {
                        server.connection(stream).await;
                    }
                });
            }
        });
        server
    }

    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        lock(&self.world)
    }

    fn options(&self, key: &Arc<PrivateIdentity>, mode: Mode) -> ConnectOptions {
        let mut options = ConnectOptions::new(self.endpoint.clone(), WORKSPACE, key.clone());
        options.connector = self.connector.clone();
        options.mode = mode;
        options
    }

    async fn founded() -> (Arc<Self>, Arc<PrivateIdentity>, Client) {
        let server = Self::start().await;
        let key = key(ActorKind::Human);
        let mut options = server.options(&key, Mode::Live);
        options.start = founding();
        let client = Client::connect(options).await.unwrap();
        (server, key, client)
    }

    fn publish(&self, version: &str, bytes: &[u8]) {
        let encode = |part| STANDARD.encode(part);
        let mut world = self.world();
        world.parts = bytes.chunks(RELEASE_PART_BYTES).map(encode).collect();
        world.release = Some(Release {
            target: release::target(),
            version: version.into(),
            bytes: bytes.len() as u64,
            signature: "signature\n".into(),
        });
    }

    /// Cuts every connection.
    fn cut(&self) {
        for (_, out) in self.world().sessions.values() {
            out.send(Out::Drop).ok();
        }
    }

    async fn connection(&self, stream: TlsStream<TcpStream>) {
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        self.world().connections += 1;
        let session = new_id();
        let challenge = new_challenge(session.clone(), WORKSPACE.into(), &[7; 32], now());
        let first = ServerMessage::Challenge {
            protocol: PROTOCOL_VERSION,
            challenge: challenge.clone(),
            server_time: now(),
        };
        socket
            .send(Message::text(encode(&first).unwrap()))
            .await
            .ok();
        let Some(Ok(Message::Text(text))) = socket.next().await else {
            return;
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        match self.authenticate(&session, &challenge, decode(&text).unwrap(), &tx) {
            Ok(out) => out.into_iter().for_each(|o| tx.send(o).unwrap()),
            Err(error) => {
                tx.send(Out::Message(Box::new(ServerMessage::Error {
                    reply_to: None,
                    error,
                })))
                .unwrap();
                tx.send(Out::Close(close::UNAUTHENTICATED)).unwrap();
            }
        }
        loop {
            tokio::select! {
                out = rx.recv() => match out.unwrap() {
                    Out::Message(m) => drop(socket.send(Message::text(encode(&*m).unwrap())).await),
                    Out::Close(code) => {
                        let frame = CloseFrame { code: code.into(), reason: "".into() };
                        socket.close(Some(frame)).await.ok();
                        break;
                    }
                    Out::Drop => break,
                },
                frame = socket.next() => match frame {
                    Some(Ok(Message::Text(text))) if text.as_str() == PING => {
                        socket.send(Message::text(PONG)).await.ok();
                    }
                    Some(Ok(Message::Text(text))) => {
                        let message = decode(&text).unwrap();
                        if matches!(message, ClientMessage::Command { .. })
                            && self.world().fault(Fault::Hang)
                        {
                            tokio::time::sleep(Duration::from_secs(60)).await;
                        }
                        self.handle(&session, message, &tx);
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                },
            }
        }
        let mut world = self.world();
        world.sessions.remove(&session);
        world.presence.remove(&session);
        for (_, out) in world.sessions.values() {
            let gone = ServerMessage::Presence {
                session_id: session.clone(),
                entry: None,
            };
            out.send(Out::Message(Box::new(gone))).ok();
        }
    }

    fn authenticate(
        &self,
        session: &str,
        challenge: &Challenge,
        message: ClientMessage,
        tx: &mpsc::UnboundedSender<Out>,
    ) -> Result<Vec<Out>> {
        let mut world = self.world();
        let world = &mut *world;
        let check = |proof: &AuthProof, purpose| {
            verify_proof(proof, challenge, purpose, now(), &world.authority)
                .map_err(DomainError::from)
        };
        let (identity, sync) = match message {
            ClientMessage::Authenticate { proof, sync } => {
                check(&proof, AuthPurpose::Authenticate)?;
                (proof.identity.id, sync)
            }
            ClientMessage::CreateWorkspace {
                proof,
                op_id,
                workspace_name,
                member_name,
                device_label,
                restore,
                sync,
            } => {
                check(&proof, AuthPurpose::CreateWorkspace)?;
                let op = world.op(op_id, &proof.identity.id);
                let decision = create_workspace(
                    &world.state,
                    &op,
                    WORKSPACE,
                    &proof.identity,
                    &workspace_name,
                    &member_name,
                    &device_label,
                    restore,
                )?;
                world.commit(decision.event, session);
                (proof.identity.id, sync)
            }
            ClientMessage::JoinWorkspace {
                proof,
                op_id,
                invitation,
                member_name,
                device_label,
                sync,
                ..
            } => {
                check(&proof, AuthPurpose::JoinWorkspace)?;
                verify_invitation(&invitation, WORKSPACE, &proof.identity.id, now())?;
                let op = world.op(op_id, &proof.identity.id);
                let decision = join_workspace(
                    &world.state,
                    &op,
                    WORKSPACE,
                    &proof.identity,
                    &invitation,
                    &member_name,
                    &device_label,
                )?;
                world.commit(decision.event, session);
                (proof.identity.id, sync)
            }
            other => panic!("not an authentication: {other:?}"),
        };
        let access = authorize(&world.state, &identity, now())?;
        if world.fault(Fault::LoseAnswer) {
            return Ok(vec![Out::Drop]);
        }
        let welcome = Welcome {
            session_id: session.into(),
            workspace: world.state.workspace.clone().unwrap(),
            member: world.state.members[&access.actor.member_id].clone(),
            identity: world.state.identities[&identity].clone(),
            seq: world.state.seq,
            // An hour ahead of the client.
            server_time: now() + 3_600_000,
            presence: world.presence.values().cloned().collect(),
        };
        let entry = PresenceEntry {
            objective_id: None,
            session_id: session.into(),
            actor: access.actor,
            status: PresenceStatus::Online,
            task_id: None,
            connected_at: now(),
        };
        world.show(entry);
        world
            .sessions
            .insert(session.into(), (identity, tx.clone()));
        let mut out = vec![Out::Message(Box::new(ServerMessage::Welcome(Box::new(
            welcome,
        ))))];
        out.extend(world.deliver(sync));
        Ok(out)
    }

    fn handle(&self, session: &str, message: ClientMessage, tx: &mpsc::UnboundedSender<Out>) {
        let mut world = self.world();
        let world = &mut *world;
        let identity = world.sessions[session].0.clone();
        let reply = |m| tx.send(Out::Message(Box::new(m))).unwrap();
        match message {
            ClientMessage::Resync { sync } => {
                world
                    .deliver(sync)
                    .into_iter()
                    .for_each(|o| tx.send(o).unwrap());
            }
            ClientMessage::Command { op_id, command } => {
                if let Some(event) = world.events.iter().find(|e| e.op_id == op_id) {
                    return reply(ServerMessage::Ack {
                        event: event.clone(),
                        duplicate: true,
                    });
                }
                match decide(&world.state, &world.op(op_id.clone(), &identity), command) {
                    Ok(decision) => {
                        world.commit(decision.event.clone(), session);
                        if world.fault(Fault::LoseAnswer) {
                            return tx.send(Out::Drop).unwrap();
                        }
                        reply(ServerMessage::Ack {
                            event: decision.event,
                            duplicate: false,
                        });
                    }
                    Err(error) => reply(ServerMessage::Error {
                        reply_to: Some(op_id),
                        error,
                    }),
                }
            }
            ClientMessage::Query { request_id, query } => {
                if matches!(query, Query::Release { .. } | Query::ReleasePart { .. })
                    && world.fault(Fault::BusyRelease)
                {
                    return reply(ServerMessage::Error {
                        reply_to: Some(request_id),
                        error: DomainError::new(ErrorCode::RateLimited, "busy"),
                    });
                }
                let result = match query {
                    Query::Ops => {
                        // A different first page after reconnect. Retaining even one
                        // row from the interrupted read would produce a mixed view.
                        let cut = world.fault(Fault::CutOps);
                        let part = |name: &str, last| QueryResult::OpsPart {
                            last,
                            records: vec![ops::Record::Usage(ops::Usage {
                                member_id: name.into(),
                                day: 1,
                                runs: 1,
                                ms: 10,
                            })],
                        };
                        reply(ServerMessage::Reply {
                            request_id: request_id.clone(),
                            result: Box::new(part(if cut { "stale" } else { "one" }, false)),
                        });
                        if cut {
                            return tx.send(Out::Drop).unwrap();
                        }
                        part("two", true)
                    }
                    Query::Task { task } => {
                        QueryResult::Task(task_detail(&world.state, &task).unwrap())
                    }
                    Query::Release { target } => {
                        assert_eq!(target, release::target());
                        QueryResult::Release(world.release.clone())
                    }
                    Query::ReleasePart {
                        target,
                        version,
                        index,
                    } => {
                        if index == 1 && world.fault(Fault::ReplaceRelease) {
                            let release = world.release.as_mut().unwrap();
                            release.version = "0.12.0".into();
                            release.bytes = 3;
                            world.parts = vec![STANDARD.encode(b"new")];
                            return reply(ServerMessage::Error {
                                reply_to: Some(request_id),
                                error: DomainError::not_found("part"),
                            });
                        }
                        let release = world.release.as_ref().unwrap();
                        assert_eq!((&target, &version), (&release.target, &release.version));
                        QueryResult::ReleasePart(world.parts[index as usize].clone())
                    }
                    _ => QueryResult::Status(status(&world.state, now())),
                };
                reply(ServerMessage::Reply {
                    request_id,
                    result: Box::new(result),
                });
            }
            ClientMessage::Presence(PresenceUpdate {
                status,
                task_id,
                objective_id,
            }) => {
                let mut entry = world.presence[session].clone();
                (entry.status, entry.task_id, entry.objective_id) = (status, task_id, objective_id);
                world.show(entry);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

impl World {
    fn show(&mut self, entry: PresenceEntry) {
        for (id, (_, out)) in &self.sessions {
            if *id != entry.session_id {
                let (session_id, entry) = (entry.session_id.clone(), Some(entry.clone()));
                let message = ServerMessage::Presence { session_id, entry };
                out.send(Out::Message(Box::new(message))).ok();
            }
        }
        self.presence.insert(entry.session_id.clone(), entry);
    }
}

// ---------------------------------------------------------------- helpers

type Result<T, E = DomainError> = std::result::Result<T, E>;

fn key(kind: ActorKind) -> Arc<PrivateIdentity> {
    Arc::new(PrivateIdentity::ephemeral(kind).unwrap())
}

fn founding() -> Start {
    Start::CreateWorkspace {
        op_id: new_id(),
        workspace_name: "Lab".into(),
        member_name: "Will".into(),
        device_label: "Mac".into(),
        restore: false,
    }
}

fn create_task(title: &str) -> Command {
    Command::CreateTask {
        title: title.into(),
        body: String::new(),
        project_id: None,
        priority: Priority::Normal,
        assignee: None,
    }
}

/// Panics instead of hanging.
async fn soon<T>(what: &str, work: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), work)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

async fn until_seq(client: &Client, seq: i64) {
    let work = async {
        while client.state().seq < seq {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(&format!("sequence {seq}"), work).await;
}

async fn until(client: &Client, ready: impl Fn(&Status) -> bool) -> Status {
    let mut status = client.status();
    soon("status", status.wait_for(|s| ready(s)))
        .await
        .unwrap()
        .clone()
}

// ---------------------------------------------------------------- sessions

#[tokio::test]
async fn create_invite_join_and_collaborate_live() {
    let (server, owner, alice) = Server::founded().await;
    let welcome = alice.welcome().unwrap();
    assert_eq!(welcome.member.role, Role::Admin);
    assert_eq!(alice.tls().unwrap().key_exchange, "X25519MLKEM768");
    assert!((alice.server_now() - now() - 3_600_000).abs() < 5_000);
    assert_eq!(alice.state().members.len(), 1);

    let guest = key(ActorKind::Human);
    let invite_id = new_id();
    let invitation = owner
        .sign_invitation(Invitation {
            id: invite_id.clone(),
            workspace_id: WORKSPACE.into(),
            workspace_name: "Lab".into(),
            endpoint: server.endpoint.to_string(),
            inviter: owner.public().clone(),
            recipient_id: guest.public().id.clone(),
            role: Role::Member,
            issued_at: now(),
            expires_at: now() + 60_000,
            link_from: None,
        })
        .unwrap();
    let mut joining = server.options(&guest, Mode::Live);
    joining.start = Start::JoinWorkspace {
        op_id: new_id(),
        invitation: Box::new(invitation.clone()),
        link_key: None,
        member_name: "Alex".into(),
        device_label: "Linux".into(),
    };
    // The invitation is not registered yet. The server's own code reaches the caller.
    let error = Client::connect(joining.clone()).await.err().unwrap();
    assert_eq!(error.code(), Some(ErrorCode::InviteUnavailable));
    alice
        .command_with_id(invite_id, Command::CreateInvite { invitation })
        .await
        .unwrap();
    let bob = Client::connect(joining).await.unwrap();
    until_seq(&alice, 3).await;
    assert_eq!(alice.state().members.len(), 2);
    assert_eq!(bob.state().seq, 3);

    let mut updates = bob.updates();
    let ack = alice.command(create_task("Research")).await.unwrap();
    assert!(!ack.duplicate);
    assert!(
        alice.state().tasks.contains_key(&ack.event.op_id),
        "a command includes its own effect"
    );
    let event = soon("event", async {
        loop {
            if let Some(Update::Event(event)) = updates.next().await {
                break event;
            }
        }
    })
    .await;
    assert_eq!(event, ack.event);
    assert!(bob.state().tasks.contains_key(&event.op_id));

    let error = bob
        .command(Command::RenameWorkspace {
            name: "Mine".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(ErrorCode::Forbidden));

    let working = PresenceUpdate {
        objective_id: None,
        status: PresenceStatus::Working,
        task_id: Some(event.op_id.clone()),
    };
    alice.set_presence(working).await.unwrap();
    soon("presence", async {
        while !bob
            .presence()
            .iter()
            .any(|p| p.status == PresenceStatus::Working)
        {
            updates.next().await.unwrap();
        }
    })
    .await;

    let text = "first".to_owned();
    alice
        .command(Command::AddComment {
            task_id: event.op_id.clone(),
            body: text,
        })
        .await
        .unwrap();
    let late = Client::connect(server.options(&guest, Mode::Live))
        .await
        .unwrap();
    assert!(
        late.state().comments.is_empty(),
        "snapshots have no comments"
    );
    late.query(Query::Task { task: "#1".into() }).await.unwrap();
    assert_eq!(late.state().comments.len(), 1);

    // Revocation is final: no reconnection, and the reason is kept.
    let member_id = bob.welcome().unwrap().member.id.clone();
    alice
        .command(Command::RevokeMember { member_id })
        .await
        .unwrap();
    let Status::Closed { error: Some(error) } =
        until(&bob, |s| matches!(s, Status::Closed { .. })).await
    else {
        panic!("closed without a reason")
    };
    assert_eq!(error.code(), Some(ErrorCode::Revoked));
    assert_eq!(bob.query(Query::Status).await.unwrap_err(), error);
    let again = Client::connect(server.options(&guest, Mode::Once))
        .await
        .err()
        .unwrap();
    assert_eq!(again.code(), Some(ErrorCode::Revoked));
}

#[tokio::test]
async fn a_command_with_a_lost_answer_is_applied_once() {
    let (server, _, client) = Server::founded().await;
    server.world().faults.push(Fault::LoseAnswer);
    let ack = soon("ack", client.command(create_task("Once")))
        .await
        .unwrap();
    assert!(ack.duplicate, "found again by its operation ID");
    assert_eq!(client.state().tasks.len(), 1);
    assert_eq!((client.state().seq, server.world().state.seq), (2, 2));
    assert_eq!(server.world().syncs, [Sync::Snapshot, Sync::Since(1)]);
}

#[tokio::test]
async fn a_lost_creation_answer_is_recovered() {
    let server = Server::start().await;
    server.world().faults.push(Fault::LoseAnswer);
    let owner = key(ActorKind::Human);
    let mut options = server.options(&owner, Mode::Once);
    options.start = founding();
    let client = soon("connect", Client::connect(options.clone()))
        .await
        .unwrap();
    assert_eq!(client.welcome().unwrap().member.role, Role::Admin);
    assert_eq!(server.world().state.seq, 1);
    // Without an earlier attempt, an existing workspace is an error.
    let error = Client::connect(options).await.err().unwrap();
    assert_eq!(error.code(), Some(ErrorCode::WorkspaceExists));
}

#[tokio::test]
async fn a_sequence_gap_is_filled() {
    let (server, owner, client) = Server::founded().await;
    let other = Client::connect(server.options(&owner, Mode::Once))
        .await
        .unwrap();
    let mut updates = client.updates();
    server.world().faults.push(Fault::SkipEvent);
    for title in ["a", "b", "c"] {
        other.command(create_task(title)).await.unwrap();
    }
    until_seq(&client, 4).await;
    assert_eq!(client.state().tasks.len(), 3);
    assert_eq!(server.world().syncs.last(), Some(&Sync::Since(1)));
    let mut seen = vec![];
    while seen.len() < 3 {
        if let Some(Update::Event(event)) = soon("event", updates.next()).await {
            seen.push(event.seq());
        }
    }
    assert_eq!(seen, [2, 3, 4]);
}

#[tokio::test]
async fn reconnection_catches_up_and_replaces_state_atomically() {
    let (server, owner, client) = Server::founded().await;
    let working = PresenceUpdate {
        objective_id: None,
        status: PresenceStatus::Working,
        task_id: None,
    };
    client.set_presence(working).await.unwrap();
    let mut updates = client.updates();
    let commit = |title: &str| {
        let mut world = server.world();
        let op = world.op(new_id(), &owner.public().id);
        let event = decide(&world.state, &op, create_task(title)).unwrap().event;
        world.commit(event, "");
    };

    // Missed events.
    server.cut();
    let Status::Offline { error, .. } =
        until(&client, |s| matches!(s, Status::Offline { .. })).await
    else {
        unreachable!()
    };
    assert!(error.is_retryable());
    commit("missed");
    client.retry_now();
    until_seq(&client, 2).await;
    until(&client, |s| *s == Status::Ready).await;
    assert_eq!(server.world().syncs.last(), Some(&Sync::Since(1)));
    soon("repeated presence", async {
        while !server
            .world()
            .presence
            .values()
            .any(|p| p.status == PresenceStatus::Working)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    // Too old for events, and the first snapshot breaks off after one page.
    let before = client.state();
    server.cut();
    until(&client, |s| matches!(s, Status::Offline { .. })).await;
    commit("a");
    commit("b");
    {
        let mut world = server.world();
        world.oldest = 4;
        world.faults.push(Fault::CutSnapshot);
    }
    soon("reset", async {
        loop {
            // Whatever the moment, readers see one complete sequence or the other.
            let state = client.state();
            assert!(
                state.seq == 2 && state.tasks.len() == 1
                    || state.seq == 4 && state.tasks.len() == 3
            );
            if let Ok(update) = timeout(Duration::from_millis(1), updates.next()).await
                && update == Some(Update::Reset { seq: 4 })
            {
                break;
            }
        }
    })
    .await;
    assert_eq!(client.state().tasks.len(), 3);
    assert_eq!(before.tasks.len(), 1, "a held state never changes");
}

#[tokio::test]
async fn a_server_restored_to_an_earlier_point_replaces_the_state() {
    let (server, _, client) = Server::founded().await;
    client.command(create_task("undone")).await.unwrap();
    {
        let mut world = server.world();
        let founding = world.events[0].clone();
        world.events.truncate(1);
        world.state = State::default();
        world.state.apply(&founding);
    }
    server.cut();
    soon("rewind", async {
        while client.state().seq != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(client.state().tasks.is_empty());
}

#[tokio::test]
async fn an_old_task_that_is_reopened_comes_back_with_its_reviews() {
    let (server, owner, author) = Server::founded().await;
    let task_id = author
        .command(create_task("Old"))
        .await
        .unwrap()
        .event
        .op_id
        .clone();
    let submit = Command::SubmitWork {
        task_id: task_id.clone(),
        claim_id: None,
        title: "Findings".into(),
        body: "text".into(),
        reviewers: vec![None],
    };
    author.command(submit).await.unwrap();
    let complete = Command::CompleteTask {
        task_id: task_id.clone(),
        note: None,
        force: true,
    };
    author.command(complete).await.unwrap();

    let late = Client::connect(server.options(&owner, Mode::Live))
        .await
        .unwrap();
    assert!(late.state().tasks.is_empty(), "too old for the snapshot");
    // A comment brings the task, but not the rest.
    let comment = Command::AddComment {
        task_id: task_id.clone(),
        body: "again?".into(),
    };
    author.command(comment).await.unwrap();
    until_seq(&late, 5).await;
    assert!(late.state().tasks.contains_key(&task_id) && late.state().submissions.is_empty());

    // The need for a snapshot survives a lost connection.
    server.world().faults.push(Fault::CutSnapshot);
    server.world().syncs.clear();
    let reopened = author
        .command(Command::ReopenTask {
            task_id: task_id.clone(),
        })
        .await
        .unwrap();
    author.command(create_task("Next")).await.unwrap();
    soon("complete context", async {
        while late.state().seq < 7 || late.state().reviews.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let state = late.state();
    assert_eq!((state.submissions.len(), state.tasks.len()), (1, 2));
    assert!(
        state
            .reviews
            .values()
            .all(|r| r.status == ReviewStatus::Pending)
    );
    // The author had everything, so only the other client asked, and only for snapshots.
    assert_eq!(server.world().syncs, [Sync::Snapshot, Sync::Snapshot]);
    assert_eq!(reopened.event.activity.kind, ActivityKind::TaskReopened);
    assert_eq!(author.state().reviews, state.reviews);
}

#[tokio::test]
async fn a_dead_connection_is_noticed_and_replaced() {
    let (server, _, client) = Server::founded().await;
    server.world().faults.push(Fault::Hang);
    let ack = soon("ack", client.command(create_task("Persistent")))
        .await
        .unwrap();
    assert!(!ack.duplicate);
    assert!(server.world().connections >= 2);
}

#[tokio::test]
async fn requests_have_a_deadline_and_say_whether_they_were_sent() {
    let (server, owner, client) = Server::founded().await;
    let mut options = server.options(&owner, Mode::Once);
    options.timeout = Duration::from_millis(1_500);
    let hasty = Client::connect(options).await.unwrap();
    server.world().faults.extend([Fault::Hang; 5]);
    let op_id = new_id();
    let error = hasty
        .command_with_id(&*op_id, create_task("x"))
        .await
        .unwrap_err();
    assert_eq!(error, Error::OutcomeUnknown { op_id });

    client.close().await;
    assert_eq!(*client.status().borrow(), Status::Closed { error: None });
    assert_eq!(
        client.command(create_task("y")).await.unwrap_err(),
        Error::Closed
    );
    let mut updates = client.updates();
    while let Some(update) = soon("end of updates", updates.next()).await {
        assert!(!matches!(update, Update::Event(_)));
    }
    assert_eq!(client.updates().next().await, None);
}

#[tokio::test]
async fn watch_resumes_and_never_drops_events_for_a_slow_reader() {
    let (server, owner, client) = Server::founded().await;
    const EVENTS: i64 = 1500;
    {
        let mut world = server.world();
        for i in 0..EVENTS {
            let op = world.op(new_id(), &owner.public().id);
            let event = decide(&world.state, &op, create_task(&i.to_string()))
                .unwrap()
                .event;
            world.commit(event, "");
        }
    }
    // `connect` returns although nobody reads the backlog yet.
    let options = server.options(&owner, Mode::Watch { since: Some(1) });
    let watch = timeout(Duration::from_secs(5), Client::connect(options))
        .await
        .expect("a backlog must not delay connecting")
        .unwrap();
    let mut updates = watch.updates();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut next = 2;
    while next <= EVENTS + 1 {
        match soon("event", updates.next()).await.unwrap() {
            Update::Event(event) => {
                assert_eq!(event.seq(), next);
                next += 1;
                if next == 700 {
                    server.cut();
                }
            }
            Update::Reset { .. } => panic!("lost events"),
            _ => {}
        }
    }
    assert_eq!(watch.state().seq, 0, "watching keeps no state");

    let present = Client::connect(server.options(&owner, Mode::Watch { since: None }))
        .await
        .unwrap();
    let mut updates = present.updates();
    client.command(create_task("new")).await.unwrap();
    let first = soon("live event", async {
        loop {
            if let Some(Update::Event(event)) = updates.next().await {
                break event.seq();
            }
        }
    })
    .await;
    assert_eq!(first, EVENTS + 2);
}

/// A host that forwards the real server's challenge gets a signature that names itself.
#[tokio::test]
async fn a_forwarded_challenge_does_not_authenticate() {
    let (server, owner, _client) = Server::founded().await;
    server.world().authority = "real.example".into();
    let error = Client::connect(server.options(&owner, Mode::Once))
        .await
        .err()
        .unwrap();
    assert_eq!(error.code(), Some(ErrorCode::Unauthenticated));
}

#[tokio::test]
async fn failures_before_the_first_success() {
    let server = Server::start().await;
    let stranger = key(ActorKind::Human);
    server.world().state.workspace = Some(Workspace {
        id: WORKSPACE.into(),
        name: "Lab".into(),
        created_at: 0,
        restoring: false,
    });
    let error = Client::connect(server.options(&stranger, Mode::Live))
        .await
        .err()
        .unwrap();
    assert_eq!(error.code(), Some(ErrorCode::Unauthenticated));

    let unused = listen().await.local_addr().unwrap();
    let mut options = server.options(&stranger, Mode::Live);
    options.endpoint = endpoint(unused);
    let error = Client::connect(options.clone()).await.err().unwrap();
    assert!(matches!(error, Error::Unreachable(_)) && error.is_retryable());

    // `open` keeps trying, and requests wait for the connection until their deadline.
    options.timeout = Duration::from_millis(100);
    let client = Client::open(options.clone()).unwrap();
    let error = client.command(create_task("x")).await.unwrap_err();
    assert!(
        matches!(error, Error::Unreachable(_)),
        "never sent: {error:?}"
    );
    until(&client, |s| matches!(s, Status::Offline { .. })).await;

    options.workspace_id = "../admin".into();
    assert_eq!(
        Client::open(options).err().unwrap().code(),
        Some(ErrorCode::Invalid)
    );
}

// ---------------------------------------------------------------- releases

#[tokio::test]
async fn a_newer_release_is_downloaded_privately_and_deleted_on_drop() {
    use std::os::unix::fs::PermissionsExt as _;
    let (server, _, client) = Server::founded().await;
    assert_eq!(release::latest(&client).await, Ok(None));
    assert!(release::download(&client, "0.1.0").await.unwrap().is_none());

    let bytes: Vec<u8> = (0..RELEASE_PART_BYTES * 2 + 5)
        .map(|i| (i % 251) as u8)
        .collect();
    server.publish("0.10.0", &bytes);
    // Moves to the background runtime of the desktop app, so the future has to be `Send`.
    let task = client.clone();
    let work = tokio::spawn(async move { release::download(&task, "0.9.0").await });
    let download = soon("download", work).await.unwrap().unwrap().unwrap();
    assert_eq!(download.version(), "0.10.0");
    let path = download.path().to_owned();
    let name = format!("war-room-0.10.0-{}.warroom", release::target());
    assert_eq!(path.file_name().unwrap(), &*name);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let signature = path.with_file_name(format!("{name}.sig"));
    assert_eq!(std::fs::read_to_string(signature).unwrap(), "signature\n");
    let dir = path.parent().unwrap();
    assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    drop(download);
    assert!(!dir.exists());

    // The same or an older release is not an update, but is still reported. No part is asked for.
    server.world().parts.clear();
    for current in ["0.10.0", "0.11.0", "1.0.0"] {
        let same = release::download(&client, current).await.unwrap();
        assert!(same.is_none(), "{current}");
    }
    let latest = release::latest(&client).await.unwrap().unwrap();
    assert_eq!(latest.version, "0.10.0");
    assert!(release::download(&client, "0.9").await.is_err());
}

#[tokio::test]
async fn a_busy_release_retries_and_a_replaced_one_starts_from_scratch() {
    let (server, _, client) = Server::founded().await;
    server.publish("0.11.0", &vec![1; RELEASE_PART_BYTES + 1]);
    server
        .world()
        .faults
        .extend([Fault::BusyRelease, Fault::ReplaceRelease]);
    let bundle = release::download(&client, "0.10.0").await.unwrap().unwrap();
    assert_eq!(bundle.version(), "0.12.0");
    assert_eq!(std::fs::read(bundle.path()).unwrap(), b"new");
    assert!(server.world().faults.is_empty());
}

#[tokio::test]
async fn damaged_or_foreign_releases_are_refused() {
    let (server, _, client) = Server::founded().await;
    type Edit = fn(&mut World);
    fn announced(world: &mut World) -> &mut Release {
        world.release.as_mut().unwrap()
    }
    let edits: [(&str, Edit); 14] = [
        ("another platform", |w| {
            announced(w).target = "plan9-mips".into()
        }),
        ("X.Y.Z", |w| announced(w).version = "0.2.0-rc1".into()),
        ("X.Y.Z", |w| announced(w).version = "../0.2.0".into()),
        ("empty or too large", |w| announced(w).bytes = 0),
        ("empty or too large", |w| {
            announced(w).bytes = MAX_RELEASE_BYTES as u64 + 1
        }),
        ("signature", |w| announced(w).signature.clear()),
        ("signature", |w| announced(w).signature = "é".into()),
        ("signature", |w| {
            announced(w).signature = "x".repeat((1 << 16) + 1)
        }),
        // One byte more or less than announced.
        ("part 1", |w| announced(w).bytes += 1),
        ("part 1", |w| announced(w).bytes -= 1),
        ("part 0", |w| w.parts.swap(0, 1)),
        // Not Base64, no padding, and nonzero bits after the last byte.
        ("part 1", |w| w.parts[1] = "!!!!".into()),
        ("part 1", |w| w.parts[1] = "AAA".into()),
        ("part 1", |w| w.parts[1] = "AAB=".into()),
    ];
    for (reason, edit) in edits {
        server.publish("0.2.0", &vec![0; RELEASE_PART_BYTES + 2]);
        assert!(release::download(&client, "0.1.0").await.unwrap().is_some());
        edit(&mut server.world());
        let error = release::download(&client, "0.1.0").await.unwrap_err();
        assert!(error.contains(reason), "{reason}: {error}");
    }
}

#[tokio::test]
async fn partial_ops_replies_are_discarded_on_reconnect() {
    let (server, _owner, client) = Server::founded().await;
    server.world().faults.push(Fault::CutOps);
    let QueryResult::Ops(board) = client.query(Query::Ops).await.unwrap() else {
        panic!("incomplete board")
    };
    assert_eq!(
        board.usage.keys().map(String::as_str).collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert!(server.world().faults.is_empty());
}
