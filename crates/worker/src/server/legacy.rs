//! A 0.1 client cannot decode new enum variants. Project the event, preserving
//! the operation ID and sequence, so that a subsequent task change never looks
//! like a gap. The client already treats an inbox acknowledgement as invisible
//! bookkeeping. Sensitive contributions are absent from both representations.

use war_core::{Activity, ActivityKind, Change, Event, SnapshotPage};

fn classic(change: &Change) -> bool {
    !matches!(
        change,
        Change::Ops(_) | Change::Strategy(_) | Change::Intel(_)
    )
}

fn visible(activity: &Activity) -> bool {
    !matches!(
        activity.kind,
        ActivityKind::Operator
            | ActivityKind::RuntimeTick
            | ActivityKind::Strategy
            | ActivityKind::Intelligence
    )
}

pub(super) fn event(event: &mut Event) {
    event.changes.retain(classic);
    if !visible(&event.activity) {
        let row = &mut event.activity;
        row.kind = ActivityKind::InboxAcked;
        row.task_id = None;
        row.project_id = None;
        row.detail.clear();
    }
}

pub(super) fn snapshot(page: &mut SnapshotPage) {
    page.changes.retain(classic);
    page.activity.retain(visible);
}

pub(super) fn query(result: &mut war_protocol::QueryResult) -> war_core::Result<()> {
    use war_protocol::QueryResult;
    match result {
        QueryResult::Activity { activity, .. } => activity.retain(visible),
        QueryResult::Export(page) => {
            if page.changes.iter().any(|change| !classic(change)) {
                return Err(war_core::DomainError::new(
                    war_core::ErrorCode::UnsupportedVersion,
                    "update War Room to export objectives and intelligence",
                ));
            }
            page.activity.retain(visible);
        }
        _ => {}
    }
    Ok(())
}
