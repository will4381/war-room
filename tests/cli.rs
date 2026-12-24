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

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let bin = env::var("WAR_TEST_BIN").expect("run scripts/test-live.sh, which builds `war`");
        let mut child = Command::new(bin)
            .env_clear() // No WAR_* variable, home directory or credential of the caller.
            .env("HOME", &self.dir)
            .env("WAR_CONFIG_DIR", self.dir.join("config"))
            .env("WAR_DEV_KEYSTORE", self.dir.join("keys"))
            .env("WAR_ENDPOINT", endpoint().as_str())
            .args(["--json", "--timeout", "20s"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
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

        owner.ok(&["agent", "revoke", profile]);
        machine.fails(&args(&status), 4, Some("revoked"));
        assert_eq!(owner.ok(&["status"])["me"]["kind"], "human");
        assert_eq!(owner.ok(&["workspace", "list"]), workspace);
    }
}
