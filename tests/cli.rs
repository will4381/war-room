//! The real `war` binary, as two people and an agent use it from scripts.
//!
//! `WAR_TEST_BIN` must be a build with `insecure-loopback`: only that one can use a file instead of the OS
//! Keychain. The first command of every machine proves it, before any command that needs a key.

use std::{
    env, fs,
    io::Write,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

use serde_json::Value;
use war_client::new_id;

use super::harness::endpoint;

mod enrollment;
mod intelligence;
#[cfg(unix)]
mod runtime;

/// One person's computer: its own configuration and key file, in a directory that is deleted at the end.
struct Machine {
    owner: &'static str,
    dir: PathBuf,
}

impl Drop for Machine {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).ok();
    }
}

impl Machine {
    fn new(owner: &'static str) -> Self {
        let dir = env::temp_dir().join(format!("war-smoke-{}", new_id()));
        fs::create_dir(&dir).expect("a new temporary directory");
        let machine = Self { owner, dir };
        // `doctor` needs no key while no workspace is set up.
        let output = machine.run(&["doctor"], "");
        let report: Value = serde_json::from_slice(&output.stderr).unwrap_or_default();
        assert_eq!(
            report["error"]["details"]["development_build"],
            true,
            "WAR_TEST_BIN was built without insecure-loopback and would open the real Keychain. Another build \
             may have replaced it; run scripts/test-live.sh again.\n{}",
            machine.describe(&["doctor"], &output)
        );
        machine
    }

    fn command(&self, args: &[&str]) -> Command {
        let bin = env::var("WAR_TEST_BIN").expect("run scripts/test-live.sh, which builds `war`");
        let mut cmd = Command::new(bin);
        cmd.env_clear() // No WAR_* variable, home directory or credential of the caller.
            .env("HOME", &self.dir)
            .env("WAR_CONFIG_DIR", self.dir.join("config"))
            .env("WAR_DEV_KEYSTORE", self.dir.join("keys"))
            .env("WAR_ENDPOINT", endpoint().as_str())
            .args(["--json", "--timeout", "20s"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self
            .command(args)
            .spawn()
            .expect("WAR_TEST_BIN is executable");
        // A command that does not read stdin may have ended already.
        child
            .stdin
            .take()
            .expect("piped")
            .write_all(stdin.as_bytes())
            .ok();
        child.wait_with_output().expect("the command ends")
    }

    fn describe(&self, args: &[&str], output: &Output) -> String {
        format!(
            "{}: war {} -> {}\nstdout: {}\nstderr: {}",
            self.owner,
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    fn ok(&self, args: &[&str]) -> Value {
        self.ok_with(args, "")
    }

    /// Runs a command that must succeed, and returns `data`.
    fn ok_with(&self, args: &[&str], stdin: &str) -> Value {
        let output = self.run(args, stdin);
        let context = self.describe(args, &output);
        assert!(output.status.success(), "{context}");
        let mut document: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document: {e}\n{context}"));
        assert_eq!(document["ok"], true, "{context}");
        document["data"].take()
    }

    /// Runs a command that must fail with this exit code and server reason, and returns `error`.
    fn fails(&self, args: &[&str], exit: i32, reason: Option<&str>) -> Value {
        let output = self.run(args, "");
        let context = self.describe(args, &output);
        assert_eq!(output.status.code(), Some(exit), "{context}");
        assert!(
            output.stdout.is_empty(),
            "a failure must not write to stdout\n{context}"
        );
        let mut document: Value = serde_json::from_slice(&output.stderr)
            .unwrap_or_else(|e| panic!("stderr is not one JSON document: {e}\n{context}"));
        assert_eq!(document["ok"], false, "{context}");
        assert_eq!(document["error"]["exit_code"], exit, "{context}");
        if let Some(reason) = reason {
            assert_eq!(document["error"]["reason"], reason, "{context}");
        }
        document["error"].take()
    }
}

/// The ID of the record that a change was about.
fn subject(data: &Value) -> String {
    data["subject_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no subject_id in {data}"))
        .to_owned()
}

fn text<'a>(data: &'a Value, field: &str) -> &'a str {
    data[field]
        .as_str()
        .unwrap_or_else(|| panic!("no {field} in {data}"))
}

#[test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
fn two_people_and_an_agent_finish_a_task_from_the_command_line() {
    const REPORT: &str = "# Log\n\nOne *error*, at 09:14. 日本語 \u{1b}[31m\n";
    const BOT: &[&str] = &["--profile", "alexs-agent"];
    let (will, alex) = (Machine::new("Will"), Machine::new("Alex"));
    let bot = |args: &[&str]| alex.ok(&[BOT, args].concat());
    let bot_fails = |args: &[&str], exit, why| alex.fails(&[BOT, args].concat(), exit, Some(why));

    // Keys. Nothing exists before `init`, and a second `init` changes nothing.
    will.fails(&["status"], 8, None);
    assert_eq!(will.ok(&["init"])["created"], true);
    assert_eq!(will.ok(&["init"])["created"], false);
    assert!(
        will.dir.join("keys").exists(),
        "the key is not in the test key file"
    );
    let alexs_identity = alex.ok(&["init"]);

    // A workspace, an invitation and an agent.
    will.ok(&["workspace", "create", "Smoke", "--as", "Will"]);
    let invited = will.ok(&["invite", text(&alexs_identity, "public_identity")]);
    let joined = alex.ok(&["join", text(&invited, "invitation"), "--as", "Alex"]);
    assert_eq!(joined["member"]["role"], "member");
    alex.ok(&["agent", "create", "alexs-agent"]);

    // Will asks, and Alex's agent takes it.
    will.ok(&["projects", "create", "Launch"]);
    let created = will.ok(&[
        "create",
        "Read the log",
        "--project",
        "Launch",
        "--assignee",
        "Alex",
    ]);
    let inbox = bot(&["inbox"]);
    assert_eq!(inbox["items"][0]["kind"], "assigned", "{inbox}");
    assert_eq!(
        inbox["items"][0]["task_id"], created["subject_id"],
        "{inbox}"
    );
    bot(&["claim", "1"]);
    let claimed = will.fails(&["claim", "1"], 5, Some("already_claimed"));
    assert_eq!(claimed["retryable"], false, "{claimed}");

    // A question blocks the task until Will answers.
    let question = subject(&bot(&["ask", "1", "Which log?", "--blocking"]));
    bot_fails(&["done", "1"], 5, "blocked");
    will.ok(&["answer", &question, "The Worker log"]);

    // The findings come from a file, and the review from a pipe.
    let file = alex.dir.join("report.md");
    fs::write(&file, REPORT).unwrap();
    let file = file.to_str().expect("a UTF-8 path");
    let submission = subject(&bot(&["submit", "1", "--file", file, "--reviewer", "Will"]));
    bot_fails(&["done", "1"], 5, "reviews_pending");
    let review = format!("{submission}-0");
    let approve = [
        "review",
        "submit",
        &review,
        "--verdict",
        "approve",
        "--file",
        "-",
    ];
    will.ok_with(&approve, "Exactly what I needed.\n");
    will.ok(&["done", "1", "--note", "Thanks"]);
    let task = alex.ok(&["task", "1"]);
    assert_eq!(task["task"]["status"], "done", "{task}");
    assert_eq!(task["submissions"][0]["markdown"], REPORT, "{task}");
    assert_eq!(
        task["reviews"][0]["outcome"]["verdict"], "approved",
        "{task}"
    );

    // Repeating an operation is safe.
    let op = new_id();
    let first = will.ok(&["--op-id", &op, "create", "Only once"]);
    let again = will.ok(&["--op-id", &op, "create", "Only once"]);
    assert_eq!(
        (&first["duplicate"], &again["duplicate"]),
        (&false.into(), &true.into())
    );
    assert_eq!(first["seq"], again["seq"]);

    // A stream that starts at the beginning has no gap.
    let watch = ["watch", "--since", "0", "--count", "10"];
    let output = alex.run(&watch, "");
    let context = alex.describe(&watch, &output);
    assert!(output.status.success(), "{context}");
    let rows = String::from_utf8(output.stdout).expect("UTF-8");
    let rows = rows
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("one document per line"));
    let seqs: Vec<_> = rows
        .filter(|r| r["type"] == "event")
        .map(|r| r["seq"].as_i64())
        .collect();
    assert_eq!(seqs, (1..=10).map(Some).collect::<Vec<_>>(), "{context}");

    // Limits of authority, and the end of the agent.
    let backup = alex.dir.join("backup.json");
    let export = [
        "workspace",
        "export",
        "--output",
        backup.to_str().expect("a UTF-8 path"),
    ];
    alex.fails(&export, 4, Some("forbidden"));
    assert!(!backup.exists(), "a refused export left a file");
    alex.ok(&["agent", "revoke", "alexs-agent"]);
    bot_fails(&["status"], 4, "revoked");
    assert_eq!(alex.ok(&["status"])["done"], 1);
}

/// Follow the commands actually emitted by both Settings and the CLI. No saved
/// workspace, owner key, or manual selection is required on the agent's side.
#[test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
fn copied_agent_prompt_sets_up_a_separate_profile_without_switching() {
    let owner = Machine::new("Owner");
    let remote = Machine::new("Agent");
    owner.ok(&["init"]);
    owner.ok(&["workspace", "create", "Studio", "--as", "Owner"]);
    let workspace = owner.ok(&["workspace", "list"]);
    let id = text(&workspace["workspaces"][0], "workspace_id");
    for machine in [&remote, &owner] {
        let before = machine.ok(&["workspace", "list"]);
        let generated = owner.ok(&["agent", "prompt"]);
        assert_eq!(generated["workspace_id"], id);
        let profile = text(&generated, "profile");
        let mut cmds = text(&generated, "prompt").lines().filter_map(|line| {
            // Machine already supplies --json. Strip the literal POSIX quotes around the origin.
            line.strip_prefix("war --json ")
                .map(|args| args.replace('\'', ""))
        });
        let (init, status, inbox) = (
            cmds.next().unwrap(),
            cmds.next().unwrap(),
            cmds.next().unwrap(),
        );
        assert!(cmds.next().is_none());
        fn args(i: &str) -> Vec<&str> {
            i.split_ascii_whitespace().collect()
        }
        let key = machine.ok(&args(&init));
        assert_eq!(key["kind"], "agent");
        assert_eq!(key["created"], true);
        assert_eq!(key["profile"], profile);
        let again = machine.ok(&args(&init));
        assert_eq!(again["created"], false);
        assert_eq!(again["fingerprint"], key["fingerprint"]);
        machine.fails(&args(&status), 4, None);

        owner.ok(&[
            "agent",
            "delegate",
            text(&key, "public_identity"),
            "--name",
            profile,
            "--can",
            "review",
            "--expires",
            "1d",
        ]);
        let report = machine.ok(&args(&status));
        assert_eq!(report["workspace"]["id"], id);
        assert_eq!(report["me"]["kind"], "agent");
        assert_eq!(report["me"]["identity_id"], key["fingerprint"]);
        assert_eq!(report["me"]["capabilities"], serde_json::json!(["review"]));
        assert!(report["me"]["expires_at"].is_number());
        assert!(machine.ok(&args(&inbox))["items"].is_array());
        assert_eq!(machine.ok(&["workspace", "list"]), before);

        let reconnect = owner.ok(&["agent", "prompt", "--for", profile]);
        let fingerprint = text(&key, "fingerprint");
        assert_eq!(reconnect["fingerprint"], fingerprint);
        let resume = text(&reconnect, "prompt")
            .lines()
            .find_map(|line| line.strip_prefix("war --json "))
            .unwrap()
            .replace('\'', "");
        let renamed = format!("Renamed-{profile}");
        owner.ok(&["agent", "update", profile, "--name", &renamed]);
        assert_eq!(owner.ok(&["agent", "prompt", "--for", &renamed]), reconnect);
        // The owner's machine must not create a key or fall back to the owner.
        if machine.owner == "Agent" {
            owner.fails(&args(&resume), 8, None);
        }
        machine.fails(
            &[&["--profile=default"][..], &args(&resume)].concat(),
            8,
            None,
        );
        let resumed = machine.ok(&args(&resume));
        assert_eq!(resumed["profile"], profile);
        assert_eq!(resumed["me"]["identity_id"], fingerprint);
        assert_eq!(resumed["me"]["capabilities"], serde_json::json!(["review"]));
        assert_eq!(resumed["workspace"]["id"], id);
        assert_eq!(resumed["items"], machine.ok(&args(&inbox))["items"]);
        assert_eq!(machine.ok(&["workspace", "list"]), before);
        owner.ok(&["agent", "revoke", &renamed]);
        machine.fails(&args(&resume), 4, Some("revoked"));
        machine.fails(&args(&status), 4, Some("revoked"));
        assert_eq!(owner.ok(&["status"])["me"]["kind"], "human");
        assert_eq!(owner.ok(&["workspace", "list"]), workspace);
    }
}

/// Follow the actual shell stream while another process writes in the same workspace.
#[tokio::test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn inbox_wait_catches_up_and_follows_the_right_agent() {
    use std::time::Duration;
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        time::timeout,
    };

    let owner = Machine::new("Owner");
    owner.ok(&["init"]);
    owner.ok(&["workspace", "create", "Studio", "--as", "Owner"]);
    owner.ok(&["agent", "create", "writer", "--can", "work,discuss"]);
    owner.ok(&["agent", "create", "editor", "--can", "review"]);
    owner.fails(
        &["create", "Cannot claim", "--assignee", "editor"],
        5,
        Some("conflict"),
    );
    owner.ok(&["create", "Decide"]);
    owner.fails(
        &["ask", "1", "Cannot answer", "--to", "editor", "--blocking"],
        5,
        Some("conflict"),
    );
    let question = subject(&owner.ok(&["ask", "1", "Which?", "--to", "writer", "--blocking"]));
    let newer = subject(&owner.ok(&["create", "Shared work", "--assignee", "me"]));
    assert!(
        owner.ok(&["--profile=editor", "inbox"])["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let first = owner.ok(&["--profile=writer", "inbox", "--limit=1"]);
    assert_eq!(first["items"][0]["blocking"], true);
    assert_eq!(first["items"][0]["subject_id"], question);
    let second = owner.ok(&["--profile=writer", "inbox", "--after", text(&first, "next")]);
    assert_eq!(second["items"][0]["subject_id"], newer);
    assert_eq!(second["seq"], first["seq"]);
    assert!(second["next"].is_null());

    let cmd = owner.command(&[
        "--profile=writer",
        "inbox",
        "--wait",
        "--limit=1",
        "--count=3",
    ]);
    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut rows = Vec::new();
    let mut latest = None;
    timeout(Duration::from_secs(20), async {
        while let Some(line) = output.next_line().await.unwrap() {
            let row: Value = serde_json::from_str(&line).unwrap();
            match text(&row, "type") {
                "connection" => continue,
                "ready" => {
                    assert_eq!(rows, [question.clone(), newer.clone()]);
                    // An unrelated event must not re-deliver existing work.
                    owner.ok(&["comment", "1", "For context"]);
                    owner.ok(&["--profile=writer", "answer", &question, "The first one"]);
                }
                "removed" => {
                    assert_eq!(row["id"], format!("question:{question}"));
                    latest = Some(subject(
                        &owner.ok(&["ask", "1", "Another?", "--to", "writer"]),
                    ));
                }
                "item" => rows.push(subject(&row["item"])),
                other => panic!("unexpected stream record {other}"),
            }
        }
    })
    .await
    .expect("writer receives the next question without restarting");
    let result = child.wait_with_output().await.unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(rows, [question, newer, latest.unwrap()]);
}

#[tokio::test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn a_listening_agent_tracks_permissions_until_its_key_is_revoked() {
    use std::time::Duration;
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        time::timeout,
    };

    let owner = Machine::new("Owner");
    owner.ok(&["init"]);
    owner.ok(&["workspace", "create", "Studio", "--as", "Owner"]);
    owner.ok(&["agent", "create", "writer", "--can", "work,discuss"]);
    owner.ok(&["create", "Shared work", "--assignee", "me"]);
    let cmd = owner.command(&["--profile=writer", "inbox", "--wait"]);
    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(20), async {
        let mut assignment = None;
        let mut visible = false;
        let mut step = 0;
        while let Some(line) = output.next_line().await.unwrap() {
            let row: Value = serde_json::from_str(&line).unwrap();
            match text(&row, "type") {
                "connection" => continue,
                "item" => {
                    assert!(!visible);
                    let id = text(&row["item"], "id");
                    assert_eq!(assignment.get_or_insert_with(|| id.to_owned()), id);
                    visible = true;
                }
                "removed" => {
                    assert!(visible);
                    assert_eq!(assignment.as_deref(), Some(text(&row, "id")));
                    visible = false;
                }
                "ready" => {
                    assert_eq!(visible, step != 1);
                    match step {
                        0 => owner.ok(&["agent", "update", "writer", "--can", "discuss"]),
                        1 => owner.ok(&["agent", "update", "writer", "--can", "work,discuss"]),
                        2 => owner.ok(&["agent", "revoke", "writer"]),
                        _ => panic!("listener continued after revocation"),
                    };
                    step += 1;
                }
                other => panic!("unexpected stream record {other}"),
            }
        }
        let result = child.wait_with_output().await.unwrap();
        assert_eq!(step, 3);
        assert_eq!(result.status.code(), Some(4));
        let error: Value = serde_json::from_slice(&result.stderr).unwrap();
        assert_eq!(error["error"]["reason"], "revoked");
    })
    .await
    .expect("the listener must exit after revocation");
}

#[test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
fn communication_attachments_links_and_restore_are_portable() {
    let owner = Machine::new("Owner");
    let reader = Machine::new("Reader");
    owner.ok(&["init"]);
    let identity = reader.ok(&["init"]);
    owner.ok(&["workspace", "create", "Transfers", "--as", "Owner"]);
    let invitation = owner.ok(&["invite", text(&identity, "public_identity")]);
    reader.ok(&["join", text(&invitation, "invitation"), "--as", "Reader"]);
    let project = subject(&owner.ok(&["projects", "create", "Product"]));
    let project_link = owner.ok(&["link", "--project", "Product"]);
    assert!(text(&project_link, "url").ends_with(&format!("/project/{project}")));
    owner.ok(&[
        "create",
        "Check the proof",
        "--project",
        text(&project_link, "url"),
    ]);
    let reference = owner.ok(&["link", "1"]);
    let link = text(&reference, "url");
    assert!(link.starts_with("warroom://127.0.0.1:") && link.ends_with("/task/1"));
    assert_eq!(reader.ok(&["task", link])["task"]["project_id"], project);
    let file = owner.dir.join("Motion proof.bin");
    let data: Vec<_> = (0..=255u8).cycle().take(1024 * 1024 + 73).collect();
    fs::write(&file, &data).unwrap();
    let op = new_id();
    let command = ["--op-id", &op, "attach", link, file.to_str().unwrap()];
    let attached = owner.ok(&command);
    assert_eq!(attached["file_id"], op);
    assert_eq!(owner.ok(&command)["duplicate"], true);
    let received = reader.ok(&["task", link]);
    let comments = received["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0]["attachment"]["bytes"], data.len());
    assert_eq!(comments[0]["url"], attached["url"]);
    // Activity can name a file without fetching its comment or downloading the bytes.
    let activity = reader.ok(&["activity", "--task", link]);
    let logged = &activity["activity"][0];
    assert_eq!(logged["subject_id"], op);
    assert_eq!(logged["attachment_name"], "Motion proof.bin");
    assert_eq!(
        reader.ok(&["link", "1", "--entry", &op])["url"],
        attached["url"]
    );
    let copy = reader.dir.join("copy.bin");
    let save = [
        "download",
        text(&attached, "url"),
        "--output",
        copy.to_str().unwrap(),
    ];
    reader.ok(&save);
    assert!(fs::read(&copy).unwrap() == data);
    fs::write(&copy, b"keep this").unwrap();
    reader.fails(&save, 5, Some("conflict"));
    assert_eq!(fs::read(&copy).unwrap(), b"keep this");
    owner.ok(&["claim", link]);
    owner.ok(&["submit", link, "First revision"]);
    let revision = owner.ok(&["link", link, "--revision", "1"]);
    assert!(text(&revision, "url").ends_with("/task/1/revision/1"));
    assert_eq!(
        reader.ok(&["task", text(&revision, "url")])["submissions"][0]["markdown"],
        "First revision"
    );

    let backup = owner.dir.join("backup.json");
    let path = backup.to_str().unwrap();
    owner.ok(&["workspace", "export", "--output", path]);
    let mut doc: Value = serde_json::from_slice(&fs::read(&backup).unwrap()).unwrap();
    assert_eq!(doc["format"], 2);
    assert_eq!(doc["files"][&op].as_array().unwrap().len(), 3);
    doc["files"][&op][1] = Value::from("AAAA");
    let bad = owner.dir.join("bad.json");
    fs::write(&bad, serde_json::to_vec(&doc).unwrap()).unwrap();
    owner.fails(
        &["workspace", "restore", bad.to_str().unwrap()],
        2,
        Some("invalid"),
    );
    assert_eq!(
        owner.ok(&["workspace", "list"])["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    owner.ok(&["workspace", "restore", path]);
    owner.fails(&["task", link], 2, None);
    let restored = owner.dir.join("restored.bin");
    owner.ok(&["download", &op, "--output", restored.to_str().unwrap()]);
    assert!(fs::read(&restored).unwrap() == data);
    let current = owner.ok(&["task", "1"]);
    assert_ne!(current["url"], link);
    assert_eq!(current["comments"][0]["attachment"], attached["attachment"]);
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn communication_wake_is_direct_and_runs_only_once_per_request() {
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        time::timeout,
    };
    async fn ready(rows: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>) {
        while let Some(line) = rows.next_line().await.unwrap() {
            let row: Value = serde_json::from_str(&line).unwrap();
            match row["type"].as_str() {
                Some("connection") => continue,
                Some("ready") => return,
                _ => panic!("unexpected event before ready: {row}"),
            }
        }
        panic!("wake exited before ready");
    }

    let owner = Machine::new("Owner");
    owner.ok(&["init"]);
    owner.ok(&["workspace", "create", "Agents", "--as", "Owner"]);
    let workspace = owner.ok(&["status"]);
    let id = text(&workspace["workspace"], "id");
    owner.ok(&["agent", "create", "writer", "--can", "work,discuss,review"]);
    owner.ok(&["agent", "create", "editor", "--can", "work,discuss"]);
    owner.fails(&["agent", "wake", "--dry-run"], 2, None);
    let script = owner.dir.join("test runner");
    fs::write(
        &script,
        r#"#!/bin/sh
set -eu
test "$#" = 1
test "$WAR_PROFILE" = writer
test -n "$WAR_WORKSPACE"
test -n "$WAR_ENDPOINT"
printf '%s\n' "$WAR_TASK_ID" "$WAR_SUBJECT_ID" "$WAR_INBOX_KIND" "$1" >> "$HOME/calls"
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    owner.ok(&["--profile=person", "init"]);
    owner.fails(
        &[
            "--workspace",
            id,
            "--profile=person",
            "agent",
            "wake",
            "--dry-run",
        ],
        4,
        None,
    );
    let allow = |agent: &str, categories: &str| {
        owner.ok(&[
            "agent",
            "capabilities",
            agent,
            "--enable",
            "--category",
            categories,
        ]);
    };
    allow("writer", "work,question");
    let writer = owner.ok(&["--profile=writer", "status"]);
    let fingerprint = text(&writer["me"], "identity_id");
    let args = ["--profile=writer", "--workspace", id, "agent", "wake"];
    let runner = ["--exec", script.to_str().unwrap()];
    let dry = [&args[..], &["--dry-run"]].concat();
    let listen = [
        &["--workspace", id, "agent", "wake", "--id", fingerprint][..],
        &runner,
    ]
    .concat();
    let old = subject(&owner.ok(&["create", "Already here", "--assignee", "writer"]));
    let inspect = || {
        let out = owner.run(&dry, "");
        assert!(out.status.success(), "{}", owner.describe(&dry, &out));
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|row| row["type"] == "eligible")
            .collect::<Vec<_>>()
    };
    assert_eq!(inspect()[0]["item"]["subject_id"], old);
    assert!(!owner.dir.join("calls").exists());
    assert!(!owner.dir.join("config/wake").exists());

    // Nobody allowed this one to start by itself, so an open terminal is not enough.
    owner.ok(&["create", "Not automatic", "--assignee", "editor"]);
    let editor = ["--profile=editor", "--workspace", id, "agent", "wake"];
    owner.fails(
        &[&editor[..], &runner, &["--existing", "--once"]].concat(),
        4,
        None,
    );
    assert!(!owner.dir.join("calls").exists());

    let mut child = tokio::process::Command::from(owner.command(&listen))
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut rows = BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(120), async {
        ready(&mut rows).await;
        owner.fails(&listen, 5, None);
        owner.ok(&["create", "Shared", "--assignee", "Owner"]);
        owner.ok(&["ask", "3", "Open question?"]);
        owner.ok(&["ask", "3", "Someone else?", "--to", "editor"]);
        owner.ok(&["comment", "3", "@writer this is not a trigger"]);
        let direct =
            subject(&owner.ok(&["ask", "3", "UNTRUSTED $(touch unsafe)", "--to", "writer"]));
        let work = subject(&owner.ok(&["create", "UNTRUSTED --flag", "--assignee", "writer"]));
        let mut completed = vec![];
        while completed.len() < 2 {
            let row: Value =
                serde_json::from_str(&rows.next_line().await.unwrap().unwrap()).unwrap();
            if row["type"] == "finished" {
                assert_eq!(row["success"], true);
                completed.push(text(&row["item"], "subject_id").to_owned());
            }
        }
        assert!(completed.contains(&direct) && completed.contains(&work));
        let calls = fs::read_to_string(owner.dir.join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 8);
        assert!(!calls.contains("UNTRUSTED"));
        assert!(
            calls.contains(id) && calls.contains("question_asked") && calls.contains("assigned")
        );
        let listed = inspect();
        assert_eq!(listed.len(), 1, "the server knows that the others are done");
        assert_eq!(listed[0]["already_started"], false);
        child.kill().await.unwrap();
        let once = [&listen[..], &["--existing", "--once"]].concat();
        let resumed = tokio::process::Command::from(owner.command(&once))
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(
            resumed.status.success(),
            "{}",
            owner.describe(&once, &resumed)
        );
        assert!(String::from_utf8(resumed.stdout).unwrap().contains(&old));
        assert_eq!(
            fs::read_to_string(owner.dir.join("calls"))
                .unwrap()
                .lines()
                .count(),
            12
        );
        assert!(inspect().is_empty());

        // The same key on two computers. Another config directory has another lock.
        let mut listeners = vec![];
        for config in ["config", "second computer"] {
            let mut command = owner.command(&listen);
            command.env("WAR_CONFIG_DIR", owner.dir.join(config));
            let mut child = tokio::process::Command::from(command)
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut events = BufReader::new(child.stdout.take().unwrap()).lines();
            ready(&mut events).await;
            // Closing the pipe would end the listener.
            tokio::spawn(async move { while let Ok(Some(_)) = events.next_line().await {} });
            listeners.push(child);
        }
        let calls = || {
            let calls = fs::read_to_string(owner.dir.join("calls")).unwrap();
            calls.lines().count()
        };
        owner.ok(&["agent", "pause", "writer"]);
        owner.ok(&["create", "During a pause", "--assignee", "writer"]);
        let out = owner.run(&dry, "");
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains("\"blocked\"")
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(calls(), 12, "nothing starts during a pause");
        owner.ok(&["agent", "resume", "writer"]);
        while calls() == 12 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(calls(), 16, "only one computer may take it");
        owner.ok(&["agent", "revoke", "writer"]);
        for mut child in listeners {
            assert_eq!(child.wait().await.unwrap().code(), Some(4));
        }
    })
    .await
    .expect("wake should react to direct inbox events and stop on revocation");
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
async fn communication_wake_hands_direct_requests_to_each_runner() {
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    let owner = Machine::new("Owner");
    owner.ok(&["init"]);
    owner.ok(&["workspace", "create", "Team", "--as", "Owner"]);
    owner.ok(&[
        "agent",
        "create",
        "assistant",
        "--can",
        "work,discuss,review",
    ]);
    owner.ok(&[
        "agent",
        "capabilities",
        "assistant",
        "--enable",
        "--category",
        "work,review",
    ]);
    let workspace = owner.ok(&["status"]);
    let id = text(&workspace["workspace"], "id");
    let agent = |args: &[&str]| owner.ok(&[&["--profile=assistant"][..], args].concat());

    // Only these stubs are on PATH. Never start an installed model or inherit its credentials.
    let run = async |program: &str, flag: &str, reason: &str| {
        let path = owner.dir.join(program);
        fs::write(
            &path,
            r#"#!/bin/sh
set -eu
test "$#" = 2
test "$WAR_PROFILE" = assistant
test -n "$WAR_WORKSPACE"
test -n "$WAR_TASK_ID"
test -n "$WAR_SUBJECT_ID"
printf '%s\n' "$1" "$WAR_INBOX_KIND" "$2" > "$HOME/log"
"#,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let args = [
            "--profile=assistant",
            "--workspace",
            id,
            "agent",
            "wake",
            program,
            "--existing",
            "--once",
        ];
        let mut command = owner.command(&args);
        command.env("PATH", &owner.dir);
        let out = tokio::time::timeout(
            Duration::from_secs(30),
            tokio::process::Command::from(command)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("a direct handoff should start exactly one local runner")
        .unwrap();
        assert!(out.status.success(), "{}", owner.describe(&args, &out));
        let log = fs::read_to_string(owner.dir.join("log")).unwrap();
        assert!(log.starts_with(&format!("{flag}\n{reason}\n")), "{log}");
        assert!(log.contains(id) && log.contains("war agent guide") && !log.contains("PRIVATE"));
        fs::remove_file(owner.dir.join("log")).unwrap();
        fs::remove_file(path).unwrap();
    };

    owner.ok(&["create", "First"]);
    owner.ok(&["submit", "1", "PRIVATE result", "--reviewer", "assistant"]);
    run("codex", "exec", "review_requested").await;

    let question = subject(&agent(&["ask", "1", "PRIVATE question?", "--to", "Owner"]));
    owner.ok(&["answer", &question, "PRIVATE answer"]);
    run("claude", "--print", "question_answered").await;

    owner.ok(&["create", "Second"]);
    agent(&["claim", "2"]);
    let submission = subject(&agent(&["submit", "2", "Work", "--reviewer", "Owner"]));
    owner.ok(&[
        "review",
        "submit",
        &format!("{submission}-0"),
        "--verdict",
        "changes",
        "PRIVATE changes",
    ]);
    run("gemini", "-p", "review_completed").await;
}
