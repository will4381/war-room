//! Dispatch from opt-in to result, with the built binary, key files instead of the OS keychain, and an
//! in-memory server that applies the real rules. No agent runs.
//! `cargo test -p war-cli --features insecure-loopback --test ops`
#![cfg(feature = "insecure-loopback")]

use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio_tungstenite::tungstenite::Message;
use war_core::{DomainError, Event, Op, State, create_workspace, decide, task_detail};
use war_identity::new_challenge;
use war_protocol::*;

const WORKSPACE: &str = "0199f0c0-0000-7000-8000-000000000001";

#[derive(Default)]
struct Server {
    state: State,
    seen: BTreeMap<String, Event>,
}

type Shared = Arc<Mutex<Server>>;

fn now() -> i64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64
}

fn answer(state: &State, query: Query) -> Result<QueryResult, DomainError> {
    Ok(match query {
        Query::Ops => QueryResult::Ops(Box::new(state.ops.clone())),
        Query::Members => QueryResult::Members {
            members: state.members.values().cloned().collect(),
            identities: state.identities.values().cloned().collect(),
            invites: vec![],
        },
        Query::Projects { .. } => QueryResult::Projects {
            projects: state.projects.values().cloned().collect(),
        },
        Query::Task { task } => QueryResult::Task(
            task_detail(state, &task).ok_or_else(|| DomainError::not_found("task"))?,
        ),
        other => panic!("unexpected {other:?}"),
    })
}

async fn serve(tcp: TcpStream, server: Shared) {
    let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
    let challenge = ServerMessage::Challenge {
        protocol: PROTOCOL_VERSION,
        challenge: new_challenge("session-1".into(), WORKSPACE.into(), &[7; 32], now()),
        server_time: now(),
    };
    let text = encode(&challenge).unwrap();
    socket.send(Message::text(text)).await.unwrap();
    let mut me = String::new();
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let message = decode(&text).unwrap();
        let reply = {
            let Server { state, seen } = &mut *server.lock().unwrap();
            match message {
                ClientMessage::Authenticate { proof, .. } => {
                    me = proof.identity.id.clone();
                    if state.workspace.is_none() {
                        let op = Op {
                            op_id: "founding-operation-1".into(),
                            identity_id: me.clone(),
                            seq: 1,
                            now: now(),
                        };
                        let key = &proof.identity;
                        let first = create_workspace(
                            state, &op, WORKSPACE, key, "Lab", "Will", "Mac", false,
                        );
                        state.commit(&first.unwrap());
                    }
                    let identity = state.identities[&me].clone();
                    ServerMessage::Welcome(Box::new(Welcome {
                        session_id: "session-1".into(),
                        workspace: state.workspace.clone().unwrap(),
                        member: state.members[&identity.member_id].clone(),
                        identity,
                        seq: state.seq,
                        server_time: now(),
                        presence: vec![],
                    }))
                }
                ClientMessage::Query { request_id, query } => match answer(state, query) {
                    Ok(result) => ServerMessage::Reply {
                        request_id,
                        result: Box::new(result),
                    },
                    Err(error) => ServerMessage::Error {
                        reply_to: Some(request_id),
                        error,
                    },
                },
                ClientMessage::Command { op_id, command } => {
                    if let Some(event) = seen.get(&op_id) {
                        ServerMessage::Ack {
                            event: event.clone(),
                            duplicate: true,
                        }
                    } else {
                        let op = Op {
                            op_id: op_id.clone(),
                            identity_id: me.clone(),
                            seq: state.seq + 1,
                            now: now(),
                        };
                        match decide(state, &op, command) {
                            Ok(decision) => {
                                state.commit(&decision);
                                seen.insert(op_id, decision.event.clone());
                                ServerMessage::Ack {
                                    event: decision.event,
                                    duplicate: false,
                                }
                            }
                            Err(error) => ServerMessage::Error {
                                reply_to: Some(op_id),
                                error,
                            },
                        }
                    }
                }
                other => panic!("unexpected {other:?}"),
            }
        };
        let text = encode(&reply).unwrap();
        socket.send(Message::text(text)).await.unwrap();
    }
}

struct Lab {
    home: tempfile::TempDir,
    endpoint: String,
    server: Shared,
}

impl Lab {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}", listener.local_addr().unwrap());
        let server = Shared::default();
        let shared = server.clone();
        tokio::spawn(async move {
            loop {
                tokio::spawn(serve(listener.accept().await.unwrap().0, shared.clone()));
            }
        });
        let home = tempfile::tempdir().unwrap();
        Self {
            home,
            endpoint,
            server,
        }
    }

    /// Exit code, and `data` or `error`. `SHOW=1` prints the text output.
    async fn war(&self, profile: &str, args: &str) -> (i32, Value) {
        let home: &Path = self.home.path();
        let run = |json: bool| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_war"));
            command
                .env_clear()
                .env("HOME", home)
                .env("WAR_CONFIG_DIR", home.join("config"))
                .env("WAR_DEV_KEYSTORE", home.join("keys"))
                .env("WAR_ENDPOINT", &self.endpoint)
                .env("WAR_WORKSPACE", WORKSPACE)
                .env("WAR_PROFILE", profile)
                .args(json.then_some("--json"))
                .args(args.split_whitespace());
            command
        };
        let output = run(true).output().await.unwrap();
        let code = output.status.code().unwrap();
        let (document, part) = match code {
            0 => (output.stdout, "data"),
            _ => (output.stderr, "error"),
        };
        let document: Value = serde_json::from_slice(&document).unwrap();
        // Every change can be repeated with its operation ID, even if it changed what the command names.
        if code == 0 && args.contains(" --op-id ") {
            let text = run(false).output().await.unwrap();
            let error = String::from_utf8_lossy(&text.stderr);
            assert!(text.status.success(), "again: {args}: {error}");
            if std::env::var_os("SHOW").is_some() {
                print!("$ war {args}\n{}", String::from_utf8_lossy(&text.stdout));
            }
        }
        (code, document[part].clone())
    }

    async fn ok(&self, profile: &str, args: &str) -> Value {
        // Known here, so that `war` can repeat it.
        let id = args
            .bytes()
            .fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
        let args = format!(
            "{args} --op-id op-{id:020}-{}",
            self.server.lock().unwrap().state.seq
        );
        let (code, data) = self.war(profile, &args).await;
        assert_eq!(code, 0, "{args}: {data}");
        data
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn work_goes_from_opt_in_to_result() {
    let lab = Lab::new().await;
    let me = "default";
    assert_eq!(lab.war(me, "init").await.0, 0);
    lab.ok(me, "projects create Payroll").await;
    for agent in ["codex", "grok"] {
        let (_, key) = lab.war(agent, "init --agent").await;
        let public = key["public_identity"].as_str().unwrap();
        lab.ok(me, &format!("agent delegate {public} --name {agent}"))
            .await;
    }
    for title in ["one", "two", "three"] {
        lab.ok(me, &format!("create {title}")).await;
    }

    // Nothing happens before the owner opts in, and only the owner in person can.
    let (code, error) = lab.war(me, "deploy 1 --to grok").await;
    assert_eq!(code, 5, "{error}");
    assert!(error["message"].as_str().unwrap().contains("capabilities"));
    let limits = lab.ok(me, "agent capabilities grok --max-run 45m").await;
    assert_eq!(
        limits["changes"][0]["ops"]["operator"]["settings"]["enabled"],
        false
    );
    assert_eq!(lab.war("grok", "agent host register --label x").await.0, 4);
    assert_eq!(
        lab.war("grok", "agent capabilities grok --enable").await.0,
        4
    );
    lab.ok(me, "agent capabilities grok --enable --max-concurrent 2")
        .await;
    let shown = lab.ok(me, "agent capabilities grok").await;
    assert_eq!(shown["settings"]["max_run_ms"], 45 * 60_000);
    assert_eq!(shown["state"], "offline");

    // Several tasks, repeated with the same operation ID.
    let id = "0199f0c0-0000-7000-8000-0000000000aa";
    let twice = format!("deploy 1 2 --to grok --op-id {id}");
    let (code, first) = lab.war(me, &twice).await;
    assert_eq!(code, 0, "{first}");
    assert_eq!(first["deployed"][1]["duplicate"], false);
    let (_, again) = lab.war(me, &twice).await;
    assert_eq!(again["deployed"][1]["duplicate"], true);
    assert_eq!(lab.server.lock().unwrap().state.ops.runs.len(), 2);
    let run = lab.ok(me, "agent runs show 1").await;
    assert_eq!(run["waiting"], "the agent is offline");
    assert_eq!(run["operator_name"], "Will/grok");
    let health = lab.ok(me, "agent health").await;
    assert!(
        health["problems"][0]
            .as_str()
            .unwrap()
            .contains("offline with 2 queued")
    );

    // The agent takes it with single commands.
    lab.ok(
        "grok",
        "agent host register --id h1 --label cloud --adapter grok --capacity 2",
    )
    .await;
    assert_eq!(
        lab.ok("grok", "agent host poll").await["queued"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let taken = lab.ok("grok", "agent host reserve h1").await;
    let (run, lease) = (
        taken["run_id"].as_str().unwrap(),
        taken["reservation_id"].as_str().unwrap(),
    );
    assert!(taken["claim_id"].is_string());
    let (code, error) = lab
        .war(
            "grok",
            &format!("agent host finish {run} {lease} --outcome succeeded"),
        )
        .await;
    assert_eq!(code, 5, "never started: {error}");
    lab.ok("grok", &format!("agent host start {run} {lease}"))
        .await;
    assert_eq!(
        lab.war("grok", &format!("agent host start {run} {lease}"))
            .await
            .0,
        5
    );
    let beat = lab
        .ok(
            "grok",
            &format!("agent host heartbeat h1 --running {run}:{lease}"),
        )
        .await;
    assert_eq!(beat["runs"][0]["keep"], true);

    // A pause asks. Only the host confirms. Resuming alone cannot repeat a started run.
    lab.ok(me, "agent pause grok --reason lunch").await;
    let runs = lab.ok(me, "agent runs --status stopping").await;
    assert_eq!(runs["total"], 1);
    let beat = lab
        .ok(
            "grok",
            &format!("agent host heartbeat h1 --running {run}:{lease}"),
        )
        .await;
    assert_eq!(beat["runs"][0]["keep"], false);
    lab.ok(
        "grok",
        &format!("agent host finish {run} {lease} --outcome stopped"),
    )
    .await;
    let shown = lab.ok(me, "agent runs show 1").await;
    assert_eq!(shown["status"], "held");
    assert!(shown["stop"]["confirmed_at"].is_number());
    lab.ok(me, "agent resume grok").await;
    assert_eq!(lab.ok(me, "agent runs show 1").await["status"], "held");
    lab.ok(me, "agent runs retry 1").await;

    let taken = lab.ok("grok", "agent host reserve h1").await;
    let (run, lease) = (
        taken["run_id"].as_str().unwrap(),
        taken["reservation_id"].as_str().unwrap(),
    );
    lab.ok("grok", &format!("agent host start {run} {lease}"))
        .await;
    lab.ok(
        "grok",
        &format!("agent host finish {run} {lease} --outcome succeeded --exit-code 0"),
    )
    .await;
    lab.ok(me, "agent runs cancel 2 --reason later").await;
    lab.ok(me, "agent runs retry 2").await;
    lab.ok(me, "agent runs --all").await;
    assert_eq!(lab.war(me, "agent runs cancel 9").await.0, 3);
    let unknown = format!("agent runs cancel 9 --op-id {id}-new");
    assert_eq!(lab.war(me, &unknown).await.0, 3);

    // Groups and routing.
    lab.ok(me, "agent groups create builders grok codex").await;
    lab.ok(me, "deploy 3 --group builders").await;
    lab.ok(me, "agent groups").await;
    lab.ok(me, "agent groups retire builders").await;
    assert_eq!(lab.war(me, "deploy 3 --group builders").await.0, 3);
    lab.ok(me, "routing set fallback codex grok --category work")
        .await;
    lab.ok(me, "routing set human-only --project Payroll").await;
    lab.ok(me, "routing budget --daily-runs 9").await;
    let routing = lab.ok(me, "routing").await;
    assert_eq!(routing["rules"].as_array().unwrap().len(), 2);
    let file = lab.home.path().join("routing.json");
    let plan = serde_json::json!({ "rules": routing["rules"] });
    std::fs::write(&file, plan.to_string()).unwrap();
    lab.ok(me, &format!("routing apply {}", file.display()))
        .await;
    let after = lab.ok(me, "routing").await;
    assert_eq!(
        (&after["rules"], &after["budget"]),
        (&routing["rules"], &routing["budget"])
    );
    lab.ok(me, "create secret --project Payroll").await;
    let (code, error) = lab.war(me, "deploy 4 --to grok").await;
    assert_eq!(code, 5, "{error}");
    lab.ok(me, "agent pause --all --reason incident").await;
    lab.ok(me, "agent health").await;
    lab.ok(me, "agent pause --all --undo").await;
    lab.ok(me, "routing clear --category work").await;
    lab.ok(me, "agent capabilities").await;

    // A work type is part of the same operation as the task or its assignment.
    lab.ok(me, "agent capabilities codex --enable").await;
    lab.ok(me, "routing set fixed grok").await;
    lab.ok(me, "routing set fixed codex --work-type engineering")
        .await;
    lab.ok(me, "routing set human-only --work-type commercial")
        .await;
    let agent = |number: i64| {
        let state = &lab.server.lock().unwrap().state;
        let mut runs = state.ops.runs.values().filter(|r| r.task_number == number);
        let live = runs.find(|r| r.status.is_live())?;
        Some(state.identities[&live.operator].label.clone())
    };
    lab.ok(me, "create typed --assignee me --work-type engineering")
        .await;
    assert_eq!(agent(5).as_deref(), Some("codex"));
    lab.ok(me, "create deal --assignee me --work-type commercial")
        .await;
    assert_eq!(agent(6), None);
    lab.ok(me, "create plain --assignee me").await;
    assert_eq!(agent(7).as_deref(), Some("grok"));
    lab.ok(me, "create later --work-type commercial").await;
    lab.ok(me, "assign 8 me").await;
    assert_eq!(agent(8), None, "an ordinary assignment keeps the type");
    lab.ok(me, "assign 8 me --work-type engineering").await;
    assert_eq!(agent(8).as_deref(), Some("codex"));
    lab.ok(me, "assign 8 me --no-work-type").await;
    assert_eq!(agent(8).as_deref(), Some("grok"));
    let routing = lab.ok(me, "routing").await;
    let plan = serde_json::json!({ "rules": routing["rules"] });
    std::fs::write(&file, plan.to_string()).unwrap();
    lab.ok(me, &format!("routing apply {}", file.display()))
        .await;
    lab.ok(me, "routing clear --work-type commercial").await;
    let after = lab.ok(me, "routing").await;
    let count = |routing: &Value| routing["rules"].as_array().unwrap().len();
    assert_eq!(count(&after), count(&routing) - 1);
}
