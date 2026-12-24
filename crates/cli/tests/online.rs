//! `war update --online` with the built binary, a key file instead of the OS keychain, and a server that lies.
//! `cargo test -p war-cli --features insecure-loopback --test online`
#![cfg(feature = "insecure-loopback")]

use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::Value;
use std::path::Path;
use std::process::Output;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio_tungstenite::tungstenite::Message;
use war_client::release::target;
use war_core::{DomainError, ErrorCode, Op, State, create_workspace};
use war_identity::new_challenge;
use war_protocol::*;

const WORKSPACE: &str = "0199f0c0-0000-7000-8000-000000000001";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

type Answer = std::result::Result<QueryResult, DomainError>;

/// Accepts any key, and answers one connection until it ends.
async fn serve(tcp: TcpStream, answer: impl Fn(Query) -> Answer) {
    let mut socket = tokio_tungstenite::accept_async(tcp).await.unwrap();
    let challenge = ServerMessage::Challenge {
        protocol: PROTOCOL_VERSION,
        challenge: new_challenge("session-1".into(), WORKSPACE.into(), &[7; 32], now()),
        server_time: now(),
    };
    let text = encode(&challenge).unwrap();
    socket.send(Message::text(text)).await.unwrap();
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let reply = match decode(&text).unwrap() {
            ClientMessage::Authenticate { proof, .. } => {
                let mut state = State::default();
                let op = Op {
                    op_id: "founding-operation-1".into(),
                    identity_id: proof.identity.id.clone(),
                    seq: 1,
                    now: now(),
                };
                let id = &proof.identity;
                let founded =
                    create_workspace(&state, &op, WORKSPACE, id, "Lab", "Will", "Mac", false);
                state.apply(&founded.unwrap().event);
                ServerMessage::Welcome(Box::new(Welcome {
                    session_id: "session-1".into(),
                    workspace: state.workspace.unwrap(),
                    member: state.members.into_values().next().unwrap(),
                    identity: state.identities.into_values().next().unwrap(),
                    seq: 1,
                    server_time: now(),
                    presence: vec![],
                }))
            }
            ClientMessage::Query { request_id, query } => match answer(query) {
                Ok(result) => ServerMessage::Reply {
                    request_id,
                    result: Box::new(result),
                },
                Err(error) => ServerMessage::Error {
                    reply_to: Some(request_id),
                    error,
                },
            },
            other => panic!("unexpected {other:?}"),
        };
        let text = encode(&reply).unwrap();
        socket.send(Message::text(text)).await.unwrap();
    }
}

fn now() -> i64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64
}

fn released(version: &str, bytes: u64) -> Answer {
    Ok(QueryResult::Release(Some(Release {
        target: target(),
        version: version.into(),
        bytes,
        signature: "-----BEGIN SSH SIGNATURE-----\n".into(),
    })))
}

/// Runs `war` against a server with these answers. Nothing may stay in the temporary directory.
async fn war(home: &Path, args: &[&str], answer: impl Fn(Query) -> Answer) -> (i32, Value) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let temporary = home.join("tmp");
    let run = Command::new(env!("CARGO_BIN_EXE_war"))
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", &temporary)
        .env("WAR_CONFIG_DIR", home.join("config"))
        .env("WAR_DEV_KEYSTORE", home.join("keys"))
        .env("WAR_ENDPOINT", endpoint)
        .env("WAR_WORKSPACE", WORKSPACE)
        .arg("--json")
        .args(args)
        .kill_on_drop(true)
        .output();
    let server = async {
        loop {
            serve(listener.accept().await.unwrap().0, &answer).await;
        }
    };
    let output: Output = tokio::select! {
        output = run => output.unwrap(),
        () = server => unreachable!(),
        () = tokio::time::sleep(Duration::from_secs(60)) => panic!("timed out: {args:?}"),
    };
    let left: Vec<_> = std::fs::read_dir(temporary).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
    let code = output.status.code().unwrap();
    let document = if code == 0 {
        output.stdout
    } else {
        output.stderr
    };
    let document: Value = serde_json::from_slice(&document).unwrap();
    let part = if code == 0 { "data" } else { "error" };
    (code, document[part].clone())
}

#[tokio::test]
async fn an_online_update_reports_versions_and_refuses_what_is_not_signed() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    std::fs::create_dir(home.join("tmp")).unwrap();
    let (code, _) = war(home, &["init"], |_| unreachable!()).await;
    assert_eq!(code, 0);

    for args in [
        &["update", "--online"][..],
        &["update", "--online", "--check"],
    ] {
        let nothing = |_| Ok(QueryResult::Release(None));
        let (code, data) = war(home, args, nothing).await;
        assert_eq!((code, &data["latest"]), (0, &Value::Null), "{data}");
        assert_eq!(data["update_available"], false);

        for version in [CURRENT, "0.0.1"] {
            let (code, data) = war(home, args, |_| released(version, 1)).await;
            assert_eq!((code, data["latest"].as_str()), (0, Some(version)));
            assert_eq!(data["current"], CURRENT);
            assert_eq!((&data["update_available"], &data["updated"]), {
                let no = &Value::Bool(false);
                (no, no)
            });
        }

        // This program is a development build, so installing stops even before the signature.
        let refused = if args.contains(&"--check") {
            "not signed by a War Room release key"
        } else {
            "outside a War Room installation"
        };
        for (part, reason) in [
            ("AAAA", refused),
            ("AA==", "part 0 of the release is damaged"),
        ] {
            let (code, error) = war(home, args, |query| match query {
                Query::ReleasePart { .. } => Ok(QueryResult::ReleasePart(part.into())),
                _ => released("999.0.0", 3),
            })
            .await;
            assert_eq!(code, 1, "{error}");
            let message = error["message"].as_str().unwrap();
            assert!(message.contains(reason), "{message}");
        }

        let (code, error) = war(home, args, |_| {
            Err(DomainError::new(ErrorCode::Forbidden, "people only"))
        })
        .await;
        assert_eq!((code, &*error["code"].to_string()), (4, "\"denied\""));
    }
}
