//! Operations of the server itself: time that ran out, and wake-ups of hosted agents.

use super::{Committed, Db, Sql};
use war_core::{Decision, Id, Millis, Op, Result, ops};

impl<S: Sql> Db<S> {
    /// Commits what `decide` returns, if anything. No client can get here: these are not commands.
    pub(crate) fn system(
        &self,
        op_id: Id,
        now: Millis,
        decide: impl FnOnce(&Op) -> Result<Option<Decision>>,
    ) -> Result<Option<Committed>> {
        self.sql.transaction(|| {
            let op = Op {
                op_id,
                identity_id: ops::SYSTEM.to_owned(),
                seq: self.seq()? + 1,
                now,
            };
            let Some(decision) = decide(&op)? else {
                return Ok(None);
            };
            self.append(op.op_id, ops::SYSTEM, now, |_| Ok(decision))
                .map(Some)
        })
    }
}
