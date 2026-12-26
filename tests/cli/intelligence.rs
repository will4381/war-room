//! Exercise V2 through the shipped command syntax, separate identities and real SQLite.
//! GitHub input is local recorded-shape JSON. No provider or repository access.
use super::*;
use serde_json::json;

#[test]
#[ignore = "needs a local Worker: scripts/test-live.sh"]
fn two_people_compare_sealed_findings_and_recheck_a_reported_pull_request() {
    let (will, alex) = (Machine::new("Will"), Machine::new("Alex"));
    will.ok(&["init"]);
    let identity = alex.ok(&["init"]);
    will.ok(&["workspace", "create", "Research", "--as", "Will"]);
    let invite = will.ok(&["invite", text(&identity, "public_identity")]);
    alex.ok(&["join", text(&invite, "invitation"), "--as", "Alex"]);
    alex.ok(&["agent", "create", "scout"]);
    let scout = |args: &[&str]| alex.ok(&[&["--profile", "scout"][..], args].concat());

    will.ok(&[
        "objectives",
        "create",
        "Ship search",
        "--outcome",
        "Search works offline",
        "--criterion",
        "The offline smoke test passes",
        "--responsible",
        "Alex",
    ]);
    will.ok(&[
        "objectives",
        "task",
        "O1",
        "Snapshot the index",
        "--assignee",
        "Alex/scout",
    ]);
    will.ok(&["objectives", "task", "O1", "Test offline", "--after", "#1"]);
    will.fails(&["claim", "2"], 5, None);
    scout(&[
        "discover",
        "unknown",
        "Missing entries",
        "--objective",
        "O1",
        "--impact",
        "high",
        "--next",
        "Reproduce on a cold cache",
        "-e",
        "Index log :: #1",
    ]);
    will.ok(&[
        "investigations",
        "open",
        "Offline gaps",
        "--question",
        "Which entries are missing?",
        "--participant",
        "me",
        "--participant",
        "Alex/scout",
        "--concealed",
        "--discovery",
        "F1",
    ]);
    let original = "Only the last batch is missing";
    will.ok(&[
        "investigations",
        "submit",
        "I1",
        original,
        "--confidence",
        "high",
        "-e",
        "Local log :: #1",
    ]);
    let concealed = scout(&["investigations", "show", "I1"]);
    assert!(!concealed.to_string().contains(original), "{concealed}");
    let other = "Missing after a cold restart";
    scout(&[
        "investigations",
        "submit",
        "I1",
        other,
        "--confidence",
        "medium",
        "-e",
        "Trace :: #1",
    ]);
    let revealed = alex.ok(&["investigations", "show", "I1"]).to_string();
    assert!(
        revealed.contains(original) && revealed.contains(other),
        "{revealed}"
    );

    let proposal = json!({
        "title":"How do we repair it?", "sealed":true, "parties":["me","Alex"],
        "objective_ids":["O1"],"options":[{"title":"Replay"},{"title":"Rebuild"}],
        "follow_ups":[{"option":1,"task":{"title":"Rehearse a replay","objective_id":"O1"}}]
    });
    will.ok_with(
        &["decisions", "propose", "--input", "-"],
        &proposal.to_string(),
    );
    let reason = "Replay preserves unflushed writes";
    will.ok(&["decisions", "vote", "D1", "--option", "1", reason]);
    assert!(
        !alex
            .ok(&["decisions", "show", "D1"])
            .to_string()
            .contains(reason)
    );
    alex.ok(&[
        "decisions",
        "vote",
        "D1",
        "--option",
        "1",
        "Replay is reversible",
    ]);
    assert!(
        scout(&["decisions", "show", "D1"])
            .to_string()
            .contains(reason)
    );
    let preview = ["decisions", "approve", "D1", "1"];
    will.ok(&preview);
    will.fails(&["task", "3"], 3, None);
    will.ok(&["decisions", "approve", "D1", "1", "--confirm"]);
    assert!(
        alex.ok(&["task", "3"])
            .to_string()
            .contains("Rehearse a replay")
    );

    let head = "a".repeat(40);
    let gh = json!({
        "url":"https://github.com/acme/app/pull/42","title":"Catch up the missing batch",
        "state":"OPEN","isDraft":false,"mergeable":"MERGEABLE","headRefOid":head,
        "statusCheckRollup":[{"__typename":"CheckRun","name":"offline","status":"COMPLETED","conclusion":"SUCCESS"}],
        "reviews":[{"author":{"login":"reviewer"},"state":"APPROVED","commit":{"oid":head}}]
    });
    alex.ok_with(
        &["--profile", "scout", "pr", "report", "1", "--gh"],
        &gh.to_string(),
    );
    let show = ["pr", "show", "acme/app#42"];
    let first = will.ok(&show);
    assert_eq!(first["reviews"][0]["stale"], false, "{first}");
    assert_eq!(first["checks"]["passed"], 1);
    let changed = json!({
        "repo":"acme/app","number":42, "head_sha":"b".repeat(40),
        "title":"Catch up the missing batch","state":"ready","source":"local fixture"
    });
    alex.ok_with(
        &["--profile", "scout", "pr", "report", "1"],
        &changed.to_string(),
    );
    let new = will.ok(&show);
    assert_eq!(new["reviews"][0]["stale"], true, "{new}");
    assert!(new["checks"].is_null(), "{new}");

    let recap = will.ok(&["recap", "--since", "0"]);
    assert_eq!(recap["complete"], true, "{recap}");
    let until = recap["until"].as_i64().unwrap().to_string();
    will.ok(&["create", "Engineering brief", "--assignee", "Alex/scout"]);
    scout(&["claim", "4"]);
    let body = "# Offline support\n\nA fresh review is needed.";
    scout(&[
        "briefing",
        "publish",
        "4",
        body,
        "--ref",
        "O1",
        "--ref",
        "F1",
        "--ref",
        "D1",
        "--ref",
        "acme/app#42",
        "--since",
        "0",
        "--until",
        &until,
    ]);
    let brief = will.ok(&["briefing", "show", "4"]);
    assert_eq!(brief["markdown"], body);
    let convert = [
        "briefing",
        "convert",
        "4",
        "Verify the new revision",
        "--ref",
        "acme/app#42",
    ];
    will.ok(&convert);
    will.fails(&convert, 5, None);
    assert!(
        alex.ok(&["task", "5"])
            .to_string()
            .contains("Verify the new revision")
    );
    let later = alex.ok(&["recap", "--since", &until]);
    assert_eq!(later["complete"], true, "{later}");
    assert!(later["until"].as_i64().unwrap() > recap["until"].as_i64().unwrap());
}
