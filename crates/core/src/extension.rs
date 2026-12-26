//! Extensions run under the same authentication, operation ID and SQLite
//! transaction as the original commands. A composed command may include one
//! ordinary mutation, keeping its original validation, attribution and body.

use crate::{
    Access, Activity, ActivityKind, Change, Command, Decision, Event, Op, Result, Store, snippet,
};

pub(crate) fn base(store: &impl Store, op: &Op, command: Command) -> Result<Decision> {
    crate::rules::base(store, op, command)
}

pub(crate) fn decision(
    op: &Op,
    access: &Access,
    kind: ActivityKind,
    subject: &str,
    detail: &str,
    changes: Vec<Change>,
) -> Decision {
    Decision {
        event: Event {
            op_id: op.op_id.clone(),
            activity: Activity {
                seq: op.seq,
                at: op.now,
                actor: access.actor.clone(),
                kind,
                subject_id: subject.to_owned(),
                task_id: None,
                project_id: None,
                detail: snippet(detail, 200),
                attachment_name: None,
            },
            changes,
        },
        bodies: Vec::new(),
        sealed: Vec::new(),
    }
}
