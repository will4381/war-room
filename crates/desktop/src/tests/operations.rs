//! Navigate across the real Room, operator picker, map and document reader.
use super::*;
use crate::session::SessionEvent;

#[test]
fn map_briefing_and_operators_return_to_the_inbox_without_executing() {
    let mut desk = Desk::open(Scene::Briefing, SIZES[2]);
    let seq = desk.act(|s, _| s.state().seq);
    assert!(desk.has("Heading", "Catch up"));
    assert!(desk.has("Heading", "Waiting for you"));
    assert!(desk.has("Heading", "Team reports"));
    let more = desk
        .labels("Button")
        .into_iter()
        .find(|title| title.starts_with("Show ") && title.ends_with(" more"))
        .unwrap();
    desk.press(&more);
    let labels = desk.labels("Button");
    assert!(!labels.iter().any(|s| s.starts_with("Research notes — ")));
    assert_eq!(
        labels
            .iter()
            .filter(|s| s.starts_with("Compare sparse attention variants at 1M tokens — "))
            .count(),
        1
    );
    assert!(desk.has("Button", "Show less"));
    desk.press("Show less");
    desk.keep("catch-up-compact");
    desk.choose("cmd-k", "Agent activity");
    assert!(desk.has("Heading", "Agent activity"));
    desk.keys("escape");
    assert!(desk.has("Heading", "Catch up"));
    desk.press("Map");
    assert!(desk.chosen("Tab").iter().any(|name| name == "Map"));
    desk.keys("1");
    assert!(
        desk.chosen("Tab")
            .iter()
            .any(|name| name.starts_with("Inbox"))
    );
    desk.keys("5");
    desk.keep("map-compact");
    assert!(desk.chosen("Tab").iter().any(|name| name == "Map"));
    desk.keys("cmd-shift-b");
    assert!(desk.has("Heading", "Catch up"));
    desk.keys("escape");
    assert!(!desk.has("Heading", "Catch up"));
    assert_eq!(seq, desk.act(|s, _| s.state().seq));
}

#[test]
fn the_engineering_view_shows_the_report_and_opens_deployment_as_a_preview() {
    let mut desk = Desk::open(Scene::Engineering, SIZES[0]);
    let before = desk.act(|s, _| s.state().ops.clone());
    assert!(desk.has("Button", REPORT));
    assert!(desk.has("Button", "Catch up"));
    desk.choose("cmd-k", "Assign to agent…");
    assert!(
        desk.labels("Heading")
            .iter()
            .any(|name| name.starts_with("Assign task #"))
    );
    desk.keep("deploy-from-task");
    desk.keys("escape");
    assert!(desk.has("Button", REPORT));
    assert_eq!(before, desk.act(|s, _| s.state().ops.clone()));
}

const REPORT: &str =
    "Pull request example/retrieval#42 · Split accuracy by position · Outdated review";

#[test]
fn the_task_starts_at_the_title_and_the_report_opens_in_place() {
    for size in SIZES {
        let mut desk = Desk::open(Scene::Engineering, size);
        let seq = desk.act(|s, _| s.state().seq);
        assert!(!desk.has("Button", "Objective: Validate retrieval"));
        assert!(!desk.has("Link", "example/retrieval#42"));
        assert!(!desk.says("17 passed · 1 pending"));
        let row = desk.bounds("pull-request");
        assert!(row.size.height <= px(44.));
        assert!(row.size.width > px(200.));
        desk.keep(&format!("task-{}", size.0));
        desk.press(REPORT);
        assert!(desk.says("17 passed · 1 pending"));
        assert!(desk.says("scout approved a different commit (2f7adc00)"));
        assert!(desk.has("Link", "example/retrieval#42"));
        let details = desk.bounds("report-details");
        assert!(details.left() >= row.left() && details.right() <= row.right());
        assert_eq!(desk.bounds("pull-request").top(), row.top());
        desk.keep(&format!("report-{}", size.0));
        desk.press(REPORT);
        assert_eq!(desk.bounds("pull-request"), row);
        assert!(!desk.has("Link", "example/retrieval#42"));
        let more = desk.bounds("detail-more");
        desk.hands.simulate_click(more.center(), Modifiers::none());
        let items = desk.rows();
        assert!(
            items.iter().any(|s| s.starts_with("View objective")),
            "{items:?}"
        );
        desk.keys("escape");
        desk.choose("cmd-k", "View objective");
        assert!(desk.has("Heading", "Validate retrieval"));
        assert_eq!(seq, desk.act(|s, _| s.state().seq));
    }
}

#[test]
fn a_workstream_reads_as_a_name_and_copies_as_original_markdown() {
    let body = "Workstream · Agent tool latency and wait time (t3-thread://v2/a0e8d384-52d7-4007-b63f-5572062274ff/mcp:launch:027b5f52ffce1bdff518ab6e84ad7b80)";
    let mut desk = assignment(SIZES[1], body);
    let visible = "Workstream · Agent tool latency and wait time";
    assert!(desk.says(visible));
    desk.keep("workstream");
    desk.keys("cmd-enter");
    assert!(desk.says(visible));
    desk.press("Copy");
    assert_eq!(desk.clipboard(), body);
}

#[test]
fn a_published_briefing_is_an_inspectable_document() {
    let mut desk = Desk::open(Scene::Engineering, SIZES[0]);
    desk.act(|s, cx| {
        let state = s.state();
        let task = state
            .tasks
            .values()
            .find(|t| t.title == "Research notes")
            .unwrap();
        cx.emit(SessionEvent::Show(task.id.clone()));
    });
    desk.keys("cmd-enter");
    desk.keep("briefing-document");
    assert!(desk.has("Button", "Create task from report"));
    desk.press("Create task from report");
    assert!(desk.has("Button", "Create task"));
    desk.keys("escape");
    assert!(!desk.has("Button", "Cancel"));
}

#[test]
fn catch_up_shares_the_inbox_filter_row_and_opens_the_actual_decision() {
    for size in SIZES {
        let mut desk = Desk::open(Scene::Engineering, size);
        let list = desk.bounds("list");
        let field = desk.bounds("list-search");
        let button = desk.bounds("catch-up");
        assert_eq!(field.top(), button.top());
        assert_eq!(field.size.height, px(28.));
        assert_eq!(button.size.height, field.size.height);
        assert!(button.size.width < px(110.));
        assert_eq!(button.left() - field.right(), px(6.));
        assert_eq!(list.right() - button.right(), px(8.));
        assert_eq!(desk.bounds("rows").top(), list.top() + crate::room::BAR);
        desk.keep(&format!("inbox-catch-up-{}", size.0));
        desk.keys("cmd-f");
        desk.write("research");
        assert!(!desk.has("Button", "Catch up"));
        desk.keys("escape");
        let before = desk.act(|s, _| s.state().seq);
        desk.press("Catch up");
        desk.keep(&format!("catch-up-{}", size.0));
        let vote = desk
            .labels("Button")
            .into_iter()
            .find(|row| row.contains("Choose an option"))
            .unwrap();
        desk.press(&vote);
        assert!(
            desk.chosen("Tab")
                .iter()
                .any(|tab| tab.starts_with("Decisions"))
        );
        desk.keep(&format!("decision-{}", size.0));
        assert_eq!(before, desk.act(|s, _| s.state().seq));
    }
}

#[test]
fn an_empty_inbox_needs_no_recap_shortcut() {
    let mut desk = Desk::open(Scene::Empty, SIZES[2]);
    assert!(!desk.has("Button", "Catch up"));
    desk.keys("cmd-shift-b");
    assert!(desk.has("Heading", "Catch up"));
    assert!(!desk.has("Heading", "Waiting for you"));
    desk.keys("escape");
    assert!(!desk.has("Heading", "Catch up"));
}

#[test]
fn catch_up_opens_the_question_and_the_submitted_version() {
    let mut desk = Desk::open(Scene::Briefing, SIZES[0]);
    let question = desk
        .labels("Button")
        .into_iter()
        .find(|row| row.ends_with("Work is blocked"))
        .unwrap();
    desk.press(&question);
    assert!(desk.has("Group", "Blocking question: work waits for the answer"));
    assert!(!desk.has("Heading", "Catch up"));
    desk.keys("cmd-shift-b");
    let more = desk
        .labels("Button")
        .into_iter()
        .find(|title| title.starts_with("Show ") && title.ends_with(" more"))
        .unwrap();
    desk.press(&more);
    let submission = desk
        .labels("Button")
        .into_iter()
        .find(|row| row.ends_with("’s submission"))
        .unwrap();
    desk.press(&submission);
    assert!(desk.has("Button", "Back"));
    assert!(!desk.has("Heading", "Catch up"));
    assert!(desk.act(|s, _| s.notice().is_none()));
    desk.keys("escape");
    desk.keys("cmd-shift-b");
    let report = desk
        .labels("Button")
        .into_iter()
        .find(|row| row.starts_with("Retrieval study · weekly report"))
        .unwrap();
    desk.press(&report);
    assert!(desk.has("Button", "Create task from report"));
}

#[test]
fn a_map_dependency_names_the_actual_work() {
    let mut desk = Desk::open(Scene::Map, SIZES[0]);
    let nodes = desk.rows();
    assert!(
        nodes
            .iter()
            .any(|name| name.contains("After “Validate retrieval”")),
        "{nodes:?}"
    );
    assert!(desk.has("Tab", "Findings"));
    desk.keep("map-1180");
    desk.press("Findings");
    desk.keep("findings-1180");
}
