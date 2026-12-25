//! Exercise the public setup commands against a real local Worker with separate key stores.
use super::*;

#[test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
fn local_enrollment_reuses_keys_and_does_not_switch_workspaces() {
    let mac = Machine::new("Mac");
    mac.ok(&["init"]);
    mac.ok(&["workspace", "create", "Studio", "--as", "Will"]);
    let id = mac.ok(&["workspace", "list"])["workspaces"][0]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    mac.ok(&["workspace", "create", "Other", "--as", "Will"]);
    let current = mac.ok(&["status"])["workspace"]["id"].clone();
    let key = mac.ok(&["--profile", "claude", "init", "--agent"]);
    mac.fails(
        &[
            "agent",
            "add",
            "claude",
            "missing",
            "--existing-only",
            "--workspace",
            "studio",
        ],
        8,
        None,
    );
    assert_eq!(
        mac.ok(&["--workspace", &id, "agent", "list"])["agents"],
        serde_json::json!([])
    );
    let saved = mac.ok(&["workspace", "list"]);
    let request = [
        "agent",
        "add",
        "Claude",
        "codex",
        "gemini",
        "--workspace",
        "studio",
        "--can",
        "work,review",
    ];
    let linked = mac.ok(&request);
    assert_eq!(linked["workspace"]["id"], id);
    assert_eq!(mac.ok(&["workspace", "list"]), saved);
    let agents = linked["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 3);
    assert_eq!(agents[0]["identity_id"], key["fingerprint"]);
    assert!(agents.iter().all(|a| a["already_connected"] == false));
    for agent in agents {
        let profile = text(agent, "profile");
        let check = mac.ok(&["--profile", profile, "--workspace", &id, "status"]);
        assert_eq!(check["me"]["kind"], "agent");
        assert_eq!(check["me"]["identity_id"], agent["identity_id"]);
        assert_eq!(
            check["me"]["capabilities"],
            serde_json::json!(["work", "review"])
        );
        assert!(agent["inbox_count"].is_number());
        assert_eq!(
            mac.ok(&["--profile", profile, "--workspace", "Studio", "status"])["workspace"]["id"],
            id
        );
    }
    assert_eq!(mac.ok(&["status"])["workspace"]["id"], current);
    let before = mac.ok(&["--workspace", &id, "status"]);
    let retry = mac.ok(&["agent", "add", "claude", "--workspace", "Studio"]);
    assert_eq!(retry["agents"][0]["already_connected"], true);
    assert_eq!(
        retry["agents"][0]["capabilities"],
        agents[0]["capabilities"]
    );
    assert_eq!(
        mac.ok(&["--workspace", &id, "status"])["seq"],
        before["seq"]
    );
    mac.fails(
        &["agent", "add", "default", "--workspace", "studio"],
        2,
        None,
    );
    mac.fails(&["agent", "add", "bot", "--workspace", "missing"], 8, None);
    mac.fails(
        &[
            "agent",
            "add",
            "bot",
            "--workspace",
            &id,
            "--profile",
            "claude",
        ],
        4,
        None,
    );
    mac.fails(
        &[
            "agent",
            "add",
            "bot",
            "--workspace",
            "Studio",
            "--endpoint",
            "wss://example.test",
        ],
        2,
        None,
    );
    mac.ok(&["--profile", "personal", "init"]);
    mac.fails(
        &[
            "agent",
            "add",
            "new-bot",
            "personal",
            "--workspace",
            "studio",
        ],
        5,
        None,
    );
    assert_eq!(
        mac.ok(&["--workspace", &id, "agent", "list"])["agents"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    mac.ok(&["--workspace", &id, "agent", "revoke", "Claude"]);
    mac.fails(
        &["agent", "add", "claude", "--workspace", "Studio"],
        5,
        None,
    );
}

#[test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
fn remote_enrollment_uses_one_private_prompt_and_the_agents_existing_key() {
    let mac = Machine::new("Mac");
    let remote = Machine::new("Remote");
    let other = Machine::new("Other");
    mac.ok(&["init"]);
    mac.ok(&["workspace", "create", "Studio", "--as", "Will"]);
    let key = remote.ok(&["--profile", "gemini", "init", "--agent"]);
    let issued = mac.ok(&[
        "agent",
        "invite",
        "--agent-profile",
        "gemini",
        "--can",
        "discuss",
        "--expires",
        "1d",
    ]);
    let id = text(&issued, "workspace_id");
    let prompt = text(&issued, "prompt");
    assert!(!prompt.contains("warid1."));
    let code = prompt
        .lines()
        .find(|s| s.starts_with("waragent1."))
        .expect("setup code on stdin");
    let line = prompt
        .lines()
        .find_map(|s| s.strip_prefix("war --json "))
        .unwrap()
        .split_once(" <<")
        .unwrap()
        .0
        .replace('\'', "");
    let command: Vec<_> = line.split_ascii_whitespace().collect();
    let denied = remote.run(
        &[
            "--profile",
            "gemini",
            "--workspace",
            "another-workspace-id",
            "agent",
            "connect",
        ],
        code,
    );
    assert_eq!(denied.status.code(), Some(4));
    assert!(!String::from_utf8_lossy(&denied.stderr).contains(code));
    let personal = remote.run(
        &[
            "--profile",
            "default",
            "--workspace",
            id,
            "agent",
            "connect",
        ],
        code,
    );
    assert_eq!(personal.status.code(), Some(2));
    let bad = remote.run(&command, &format!("{code}x"));
    assert_eq!(bad.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&bad.stderr).contains(code));
    let data = remote.ok_with(&command, code);
    assert_eq!(data["profile"], "gemini");
    assert_eq!(data["workspace"]["id"], id);
    assert_eq!(data["me"]["identity_id"], key["fingerprint"]);
    assert_eq!(data["me"]["kind"], "agent");
    assert_eq!(data["me"]["capabilities"], serde_json::json!(["discuss"]));
    assert_eq!(data["me"]["expires_at"], issued["agent_expires_at"]);
    assert!(data["items"].is_array());
    assert!(!data.to_string().contains(code));
    assert_eq!(remote.ok_with(&command, code)["me"], data["me"]);
    let reuse = other.run(&command, code);
    assert_eq!(reuse.status.code(), Some(5));
    assert_eq!(
        serde_json::from_slice::<Value>(&reuse.stderr).unwrap()["error"]["reason"],
        "invite_unavailable"
    );
    assert_eq!(
        mac.ok(&["agent", "list"])["agents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    remote.fails(
        &["--profile", "gemini", "--workspace", id, "agent", "invite"],
        4,
        None,
    );
    assert!(remote.ok(&["--profile", "gemini", "--workspace", id, "inbox"])["items"].is_array());
}
