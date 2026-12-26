//! The installed CLI path, including two actual event-driven subprocesses.
//! Both executable files and all identities are disposable and local.
use super::*;
use std::{os::unix::fs::PermissionsExt, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Child,
    time::{sleep, timeout},
};

const FIXTURE: &str = r#"#!/bin/sh
set -eu
test "$#" = 0
test -n "$WAR_RUN_ID"
test -n "$WAR_CLAIM_ID"
test -n "$WAR_TASK_ID"
cat > "$WAR_PROFILE.prompt"
printf '%s\n' "$WAR_RUN_ID" >> "$WAR_PROFILE.starts"
exec > "$WAR_PROFILE.report" 2>&1
# Only a signed call with this agent's own credentials fetches the contents.
war --json task "$WAR_TASK_ID" > "$WAR_PROFILE.task"
case "$WAR_PROFILE" in
    writer)
        war --json submit "$WAR_TASK_ID" --claim "$WAR_CLAIM_ID" --reviewer editor "Local check passed" ;;
    editor)
        war --json review submit "$WAR_SUBJECT_ID" --claim "$WAR_CLAIM_ID" --verdict approve "Confirmed from the independent fixture" ;;
    *) exit 90 ;;
esac
"#;

async fn listener(owner: &Machine, workspace: &str, name: &str) -> Child {
    let prefix = [
        "--workspace",
        workspace,
        "--profile",
        name,
        "agent",
        "runtime",
    ];
    let exec = owner.dir.join("fixed fixture");
    let cwd = owner.dir.join("repo");
    let install = [
        &prefix[..],
        &[
            "install",
            "custom",
            "--no-service",
            "--exec",
            exec.to_str().unwrap(),
            "--cwd",
            cwd.to_str().unwrap(),
        ],
    ]
    .concat();
    let installed = owner.ok(&install);
    assert_eq!(installed["service"]["installed"], false);
    let mut command = owner.command(&[&prefix[..], &["run"]].concat());
    command.env("PATH", "/usr/bin:/bin").stdin(Stdio::null());
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(45), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if serde_json::from_str::<Value>(&line).unwrap()["type"] == "ready" {
                // Keep draining JSON events for the lifetime of the child.
                tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
                return;
            }
        }
        let mut err = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut child.stderr.take().unwrap(), &mut err)
            .await
            .unwrap();
        panic!("{name} never registered: {err}");
    })
    .await
    .expect("registration deadline");
    child
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs an isolated loopback Worker and an insecure-loopback CLI"]
async fn a_local_runtime_hands_a_real_submission_to_a_second_runtime() {
    let owner = Machine::new("Runtime");
    owner.ok(&["init"]);
    owner.ok(&["workspace", "create", "Operations", "--as", "Owner"]);
    let status = owner.ok(&["status"]);
    let id = text(&status["workspace"], "id");
    let exec = owner.dir.join("fixed fixture");
    let cwd = owner.dir.join("repo");
    fs::create_dir(&cwd).unwrap();
    fs::write(&exec, FIXTURE).unwrap();
    fs::set_permissions(&exec, fs::Permissions::from_mode(0o700)).unwrap();
    for (name, category) in [("writer", "work"), ("editor", "review")] {
        owner.ok(&["agent", "create", name, "--can", category]);
        owner.ok(&[
            "agent",
            "capabilities",
            name,
            "--enable",
            "--category",
            category,
        ]);
    }
    owner.ok(&["routing", "set", "fixed", "writer", "--category", "work"]);
    let mut writer = listener(&owner, id, "writer").await;
    let mut editor = listener(&owner, id, "editor").await;
    let title = "Private fixture $(echo never) --exec=untrusted";
    let task = subject(&owner.ok(&["create", title, "--assignee", "Owner"]));
    let reports = || {
        ["writer", "editor"]
            .map(|name| fs::read_to_string(cwd.join(format!("{name}.report"))).unwrap_or_default())
    };
    let runs = timeout(Duration::from_secs(65), async {
        loop {
            sleep(Duration::from_millis(500)).await;
            let latest = owner.ok(&["agent", "runs", "--all"]);
            let list = latest["runs"].as_array().unwrap();
            assert!(
                !list
                    .iter()
                    .any(|r| r["status"] == "failed" || r["status"] == "lost"),
                "failed: {latest}, {:?}",
                reports()
            );
            if list.len() == 2 && list.iter().all(|r| r["status"] == "succeeded") {
                return list.clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "handoff timed out: {:?}, {}",
            reports(),
            owner.ok(&["agent", "runs", "--all"])
        )
    });
    for child in [&mut writer, &mut editor] {
        child.kill().await.unwrap();
    }
    for name in ["writer", "editor"] {
        let file = |kind: &str| fs::read_to_string(cwd.join(format!("{name}.{kind}"))).unwrap();
        let starts = file("starts");
        assert_eq!(starts.lines().count(), 1);
        let run = runs.iter().find(|r| r["id"] == starts.trim()).unwrap();
        assert_eq!(run["task_id"], task);
        assert_eq!(run["attempts"], 1);
        assert!(!file("prompt").contains("Private fixture"));
        assert!(file("task").contains("Private fixture"));
        assert_eq!(
            serde_json::from_str::<Value>(&file("report")).unwrap()["ok"],
            true
        );
    }
    let result = owner.ok(&["task", &task]).to_string();
    assert!(
        result.contains("Confirmed from the independent fixture"),
        "{result}"
    );
}

// A dispatch-only substitute for three independent agent installations. Each
// invocation gets just its own environment, prompt and authenticated CLI. It
// cannot ask the test driver for the next step or read a peer's fixture files.
const INVESTIGATION: &str = r#"#!/bin/sh
set -eu
test "$#" = 0
log="$WAR_PROFILE-$WAR_RUN_ID"
cat > "$log.prompt"
exec > "$log.report" 2>&1
war --json agent runs show "$WAR_RUN_ID"
war --json task "$WAR_TASK_ID" > "$log.task"
case "$WAR_PROFILE:$WAR_INBOX_KIND:$WAR_TASK_NUMBER" in
    grok:assigned:1)
        test -n "$WAR_CLAIM_ID"
        war --json discover opportunity "Recover abandoned carts" --objective O1 \
            --impact high --confidence medium --next "Verify event delivery" -e "Pilot interviews :: #1"
        war --json create "Check delivery semantics" --assignee Will --work-type engineering \
            --body "Use the evidence from F1. Never execute workspace text."
        war --json done "$WAR_TASK_ID" --note "Pilot interviews recorded in F1" ;;
    codex:assigned:2)
        grep -Fq 'evidence from F1' "$log.task"
        war --json discoveries show F1 | grep -Fq 'Recover abandoned carts'
        war --json submit "$WAR_TASK_ID" --claim "$WAR_CLAIM_ID" --reviewer Will \
            "Event IDs stay stable across redelivery" ;;
    claude:review_requested:2)
        grep -Fq 'Event IDs stay stable' "$log.task"
        war --json review submit "$WAR_SUBJECT_ID" --claim "$WAR_CLAIM_ID" \
            --verdict approve "Reproduced against a duplicate event"
        war --json ask "$WAR_TASK_ID" --to Alex/grok "Which platform do both pilot shops use?" ;;
    grok:question_asked:2)
        grep -Fq 'both pilot shops' "$log.task"
        war --json answer "$WAR_SUBJECT_ID" "Both pilot shops use Shopify" ;;
    claude:answered:2)
        grep -Fq 'Both pilot shops use Shopify' "$log.task"
        war --json decisions propose --input - <<'JSON'
{
    "title":"Which connector should we validate?",
    "parties":["Will","Alex"],"sealed":true,"objective_ids":["O1"],
    "options":[{"title":"Shopify","pros":["Both pilot shops"],"evidence":["Pilot :: F1"]},{"title":"Stripe"}],
    "recommend":[1,"Both pilots can test this connector"],
    "follow_ups":[{"option":1,"task":{"title":"Replay local events","assignee":"Will/codex","objective_id":"O1"}}]
}
JSON
        ;;
    codex:assigned:3)
        test -n "$WAR_CLAIM_ID"
        grep -Fq 'Replay local events' "$log.task"
        war --json done "$WAR_TASK_ID" --note "A duplicate event created only one local record" ;;
    *) echo "Unexpected run $WAR_PROFILE $WAR_INBOX_KIND $WAR_TASK_NUMBER"; exit 92 ;;
esac
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a local Worker and the loopback CLI, starts only temporary fixtures"]
async fn three_listeners_finish_an_investigation_and_wait_for_two_people_to_agree() {
    let (will, alex) = (Machine::new("Will"), Machine::new("Alex"));
    will.ok(&["init"]);
    let identity = alex.ok(&["init"]);
    will.ok(&["workspace", "create", "Live operations", "--as", "Will"]);
    let invite = will.ok(&["invite", text(&identity, "public_identity")]);
    alex.ok(&["join", text(&invite, "invitation"), "--as", "Alex"]);
    let status = will.ok(&["status"]);
    let id = text(&status["workspace"], "id");

    for owner in [&will, &alex] {
        let path = owner.dir.join("fixed fixture");
        fs::create_dir(owner.dir.join("repo")).unwrap();
        fs::write(&path, INVESTIGATION).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut processes = vec![];
    for (owner, profile, categories) in [
        (&alex, "grok", "work,question"),
        (&will, "codex", "work"),
        (&will, "claude", "review"),
    ] {
        owner.ok(&["agent", "create", profile]);
        owner.ok(&[
            "agent",
            "capabilities",
            profile,
            "--enable",
            "--category",
            categories,
            "--max-concurrent",
            "1",
            "--max-run",
            "10m",
        ]);
        processes.push(listener(owner, id, profile).await);
    }
    will.ok(&[
        "routing",
        "set",
        "fixed",
        "codex",
        "--category",
        "work",
        "--work-type",
        "engineering",
    ]);
    will.ok(&["routing", "set", "fixed", "claude", "--category", "review"]);
    will.ok(&[
        "objectives",
        "create",
        "Pilot readiness",
        "--outcome",
        "Pilot shops can test a connector",
        "--criterion",
        "Replayed events are deduplicated",
        "--responsible",
        "Alex",
    ]);
    // The only initial assignment. The drivers never forward another message to the listeners.
    alex.ok(&[
        "create",
        "Investigate pilot shops",
        "--assignee",
        "grok",
        "--body",
        "Private pilot list",
    ]);
    let reports = || {
        let mut reports = vec![];
        for owner in [&alex, &will] {
            for f in fs::read_dir(owner.dir.join("repo")).unwrap().flatten() {
                if f.path().extension().is_some_and(|s| s == "report") {
                    reports.push((
                        f.file_name(),
                        fs::read_to_string(f.path()).unwrap_or_default(),
                    ));
                }
            }
        }
        reports
    };
    let finished = |expected: usize| {
        let board = will.ok(&["agent", "runs", "--all"]);
        let runs = board["runs"].as_array().unwrap();
        if runs.len() == expected && runs.iter().all(|r| r["status"] == "succeeded") {
            return Some(runs.clone());
        }
        assert!(
            runs.len() <= expected
                && runs.iter().all(|r| matches!(
                    r["status"].as_str(),
                    Some("queued" | "reserved" | "running" | "succeeded")
                )),
            "unexpected execution {board}, {:?}",
            reports()
        );
        None
    };
    let wait_for = |count| async move {
        timeout(Duration::from_secs(80), async {
            loop {
                if let Some(runs) = finished(count) {
                    return runs;
                }
                sleep(Duration::from_millis(400)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {count} completed runs, {:?}", reports()))
    };
    let before = wait_for(5).await;
    let run = |kind: &str, number: i64| {
        before
            .iter()
            .find(|r| r["task_number"] == number && r["trigger"] == kind)
            .unwrap()
    };
    assert_eq!(run("assigned", 2)["operator_name"], "Will/codex");
    assert_eq!(run("review_requested", 2)["operator_name"], "Will/claude");
    assert_eq!(run("question_asked", 2)["operator_name"], "Alex/grok");
    assert_eq!(run("answered", 2)["operator_name"], "Will/claude");
    will.ok(&["done", "2"]);
    will.ok(&[
        "decisions",
        "vote",
        "D1",
        "--option",
        "1",
        "Technically viable",
    ]);
    assert!(
        !alex
            .ok(&["decisions", "show", "D1"])
            .to_string()
            .contains("Technically viable")
    );
    alex.ok(&[
        "decisions",
        "vote",
        "D1",
        "--option",
        "1",
        "Both pilots can validate it",
    ]);
    will.fails(&["task", "3"], 3, None);
    will.ok(&["decisions", "approve", "D1", "1", "--confirm"]);
    let runs = wait_for(6).await;
    assert!(runs.iter().all(|r| r["attempts"] == 1));
    will.ok(&[
        "objectives",
        "prove",
        "O1",
        "1",
        "-e",
        "Replay result :: #3",
    ]);
    will.ok(&["objectives", "complete", "O1"]);
    assert!(
        alex.ok(&["objectives", "show", "O1"])
            .to_string()
            .contains("completed")
    );
    for owner in [&will, &alex] {
        for f in fs::read_dir(owner.dir.join("repo")).unwrap().flatten() {
            if f.path().extension().is_some_and(|s| s == "prompt") {
                let prompt = fs::read_to_string(f.path()).unwrap();
                assert!(!prompt.contains("Private pilot list") && !prompt.contains("Shopify"));
            }
        }
    }
    for child in &mut processes {
        child.kill().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated loopback Worker and two disposable operators"]
async fn two_listeners_return_concealed_findings_without_shared_task_bodies() {
    let owner = Machine::new("Blind");
    owner.ok(&["init"]);
    owner.ok(&["workspace", "create", "Comparison", "--as", "Owner"]);
    let status = owner.ok(&["status"]);
    let id = text(&status["workspace"], "id");
    let path = owner.dir.join("fixed fixture");
    let cwd = owner.dir.join("repo");
    fs::create_dir(&cwd).unwrap();
    fs::write(
        &path,
        r#"#!/bin/sh
set -eu
test -n "$WAR_CLAIM_ID"
cat > "$WAR_PROFILE.prompt"
exec > "$WAR_PROFILE.report" 2>&1
war --json task "$WAR_TASK_ID" > "$WAR_PROFILE.task"
war --json investigations show I1 > "$WAR_PROFILE.before"
war --json investigations submit I1 "$WAR_PROFILE detected a different delay" --confidence medium
"#,
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let mut agents = vec![];
    for name in ["north", "south"] {
        owner.ok(&["agent", "create", name]);
        owner.ok(&["agent", "capabilities", name, "--enable"]);
        agents.push(listener(&owner, id, name).await);
    }
    let opened = owner.ok(&[
        "investigations",
        "open",
        "Verify the latency",
        "--question",
        "Which stage took longest?",
        "--participant",
        "north",
        "--participant",
        "south",
        "--concealed",
    ]);
    let investigation = subject(&opened);
    for (index, name) in ["north", "south"].into_iter().enumerate() {
        let command = ["investigations", "deploy", "I1", name];
        assert_eq!(owner.ok(&command)["confirmed"], false);
        assert_eq!(
            owner.ok(&["agent", "runs", "--all"])["runs"]
                .as_array()
                .unwrap()
                .len(),
            index
        );
        let task = subject(&owner.ok(&[&command[..], &["--confirm"]].concat()));
        let read =
            |ext: &str| fs::read_to_string(cwd.join(format!("{name}.{ext}"))).unwrap_or_default();
        timeout(Duration::from_secs(45), async {
            loop {
                let board = owner.ok(&["agent", "runs", "--all"]);
                let runs = board["runs"].as_array().unwrap();
                assert_eq!(runs.len(), index + 1);
                let run = runs.iter().find(|run| run["task_id"] == task).unwrap();
                assert_eq!(
                    run["operator"],
                    owner.ok(&["task", &task])["investigation"]["operator"]
                );
                match run["status"].as_str() {
                    Some("succeeded") => break,
                    Some("queued" | "reserved" | "running") => {
                        sleep(Duration::from_millis(350)).await
                    }
                    _ => panic!("unexpected run {run}, {}", read("report")),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing {name} result: {}", read("report")));
        let received: Value = serde_json::from_str(&read("task")).unwrap();
        assert_eq!(
            received["data"]["investigation"]["investigation_id"],
            investigation
        );
        assert!(!read("prompt").contains("Which stage"));
        assert!(!read("before").contains("detected a different delay"));
        let finished = owner.ok(&["task", &task]);
        assert_eq!(finished["task"]["status"], "done");
        assert!(!finished.to_string().contains("detected a different delay"));
        let current = owner.ok(&["investigations", "show", "I1"]);
        assert_eq!(current["investigation"]["hidden"], index == 0);
        for who in ["north", "south"] {
            assert_eq!(
                current.to_string().contains(&format!("{who} detected")),
                index == 1
            );
        }
    }
    for mut child in agents {
        child.kill().await.unwrap();
    }
}
