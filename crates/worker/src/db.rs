//! One workspace in SQLite: schema, records, the transaction of a command, and catching up.

mod files;
mod webhook;

use std::cell::Cell;

use serde::de::DeserializeOwned;
use war_core::{
    Actor, Change, Comment, Decision, DomainError, ErrorCode, Event, Id, Identity, Invite, Member,
    Millis, Op, Project, Question, Result, Review, SnapshotPage, Store, Submission, SubmissionBody,
    Task, Workspace, limits,
};
use war_protocol::{
    MAX_MESSAGE_BYTES, MAX_RESYNC_EVENTS, PAGE_BYTES, PAGE_RECORDS, encode, take_page,
};

use crate::host::{Row, Sql, Value};

/// In order. The position, counted from 1, is the version.
const MIGRATIONS: &[&str] = &[
    include_str!("../../../migrations/0001_init.sql"),
    include_str!("../../../migrations/0002_files.sql"),
    include_str!("../../../migrations/0003_operations.sql"),
];

/// Newest events kept in full. Older ones keep their activity row, which is enough to recognise a
/// repeated operation, and whoever is that far behind takes a snapshot.
const EVENTS_KEPT: i64 = 10_000;
/// More than this is caught up with a snapshot, which only holds the latest state of each record.
const REPLAY_BYTES_MAX: i64 = 8 * 1024 * 1024;
/// Room for everything around the changes in a frame: the activity row and the envelope.
const FRAME_OVERHEAD: usize = 8 * 1024;

pub struct Db<S> {
    pub(crate) sql: S,
    /// The schema is known to be there and current. Forgetting it costs one query.
    ready: Cell<bool>,
    /// A warm object can make several routing decisions and alarm checks on
    /// one version of the board. SQLite is authoritative, including on rollback.
    operators: Cell<Option<(i64, war_core::ops::Board)>>,
}

/// What a command, or a new membership, did.
#[derive(Debug)]
pub struct Committed {
    pub event: Event,
    /// This operation had already been committed; `event` is the original.
    pub duplicate: bool,
    /// `false`: the event was too large for one message, so `event.changes` is only its beginning.
    /// Whoever follows the workspace needs a snapshot instead.
    pub whole: bool,
}

/// Tasks in a snapshot. ?1 limits recent closed tasks. ?2 pins referenced tasks.
macro_rules! snapshot_tasks {
    () => {
        "SELECT id FROM tasks WHERE closed = 0 UNION ALL SELECT id FROM \
         (SELECT id FROM tasks WHERE closed ORDER BY updated_at DESC, id DESC LIMIT ?1) UNION ALL SELECT value FROM json_each(?2)"
    };
}

/// Inserts a record or replaces it by its ID.
macro_rules! upsert {
    ($table:literal) => {
        concat!(
            "INSERT INTO ",
            $table,
            " (id, data) VALUES (?1, ?2) ON CONFLICT (id) DO UPDATE SET data = excluded.data"
        )
    };
}

impl<S: Sql> Db<S> {
    pub fn new(sql: S) -> Self {
        Self {
            sql,
            ready: Cell::new(false),
            operators: Cell::new(None),
        }
    }

    // ------------------------------------------------------------ schema

    /// Returns `false`, and writes nothing, if this workspace was never founded. Otherwise brings the
    /// schema up to date.
    pub fn open(&self, now: Millis) -> Result<bool> {
        if self.ready.get() {
            return Ok(true);
        }
        let tables =
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_version'";
        if self.number(tables, vec![])? == 0 {
            return Ok(false);
        }
        self.sql.transaction(|| self.migrate(now))?;
        self.ready.set(true);
        Ok(true)
    }

    /// Runs inside a transaction.
    fn migrate(&self, now: Millis) -> Result<()> {
        let done =
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_version'";
        let version = match self.number(done, vec![])? {
            0 => 0,
            _ => self.number(
                "SELECT coalesce(max(version), 0) FROM schema_version",
                vec![],
            )?,
        };
        if version > MIGRATIONS.len() as i64 {
            // Older code after a rollback. Refuse rather than misread newer records.
            return Err(DomainError::internal(
                "the database is newer than this server",
            ));
        }
        for (migration, version) in MIGRATIONS.iter().zip(1..).skip(version as usize) {
            self.sql.script(migration)?;
            let done = "INSERT INTO schema_version (version, applied_at) VALUES (?1, ?2)";
            self.run(done, vec![i64::from(version).into(), now.into()])?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ writing

    /// Founds the workspace. This is the only place that creates tables, so the caller must have checked
    /// the proof, and that this key may found workspaces. If `decide` refuses, nothing is left behind.
    pub fn found(
        &self,
        op_id: Id,
        identity_id: &str,
        now: Millis,
        decide: impl FnOnce(&Op) -> Result<Decision>,
    ) -> Result<Committed> {
        if self.open(now)? {
            return Err(DomainError::new(
                ErrorCode::WorkspaceExists,
                "workspace already exists",
            ));
        }
        let committed = self.sql.transaction(|| {
            self.migrate(now)?;
            self.append(op_id, identity_id, now, decide)
        })?;
        self.ready.set(true);
        Ok(committed)
    }

    /// Admits a new member. Not deduplicated: a repetition is `already_member`, or `revoked`.
    pub fn join(
        &self,
        op_id: Id,
        identity_id: &str,
        now: Millis,
        decide: impl FnOnce(&Op) -> Result<Decision>,
    ) -> Result<Committed> {
        self.sql
            .transaction(|| self.append(op_id, identity_id, now, decide))
    }

    /// Runs a command once. `decide` is not called for a repetition.
    pub fn command(
        &self,
        op_id: Id,
        identity_id: &str,
        now: Millis,
        decide: impl FnOnce(&Op) -> Result<Decision>,
    ) -> Result<Committed> {
        self.sql.transaction(|| match self.committed(&op_id)? {
            Some(event) if event.activity.actor.identity_id == identity_id => Ok(Committed {
                event,
                duplicate: true,
                whole: true,
            }),
            Some(_) => Err(DomainError::new(
                ErrorCode::OpConflict,
                "operation ID already used",
            )),
            None => self.append(op_id, identity_id, now, decide),
        })
    }

    fn committed(&self, op_id: &str) -> Result<Option<Event>> {
        let sql = "SELECT op_id, data, changes FROM activity WHERE op_id = ?1";
        let mut rows = self
            .sql
            .query(sql, vec![op_id.into()])?
            .map(|row| event(row?));
        rows.next().transpose()
    }

    /// Decides, and writes the records, submission bodies and activity row. Runs inside a transaction.
    fn append(
        &self,
        op_id: Id,
        identity_id: &str,
        now: Millis,
        decide: impl FnOnce(&Op) -> Result<Decision>,
    ) -> Result<Committed> {
        let op = Op {
            op_id,
            identity_id: identity_id.to_owned(),
            seq: self.seq()? + 1,
            now,
        };
        let Decision {
            mut event,
            bodies,
            sealed,
        } = decide(&op)?;
        for row in sealed {
            if row.value.is_empty() {
                self.run(
                    "DELETE FROM sealed_contributions WHERE group_id = ?1 AND principal_id = ?2",
                    vec![row.group.into(), row.author.into()],
                )?;
            } else {
                self.run(
                    "INSERT INTO sealed_contributions (group_id, principal_id, value) VALUES (?1, ?2, ?3) \
                     ON CONFLICT DO UPDATE SET value = excluded.value",
                    vec![row.group.into(), row.author.into(), row.value.into()],
                )?;
            }
        }
        // Once decide has finished, take its read cache for the writes. If
        // this transaction fails, the next read checks the committed sequence
        // before it can use any speculative state. Never keep a partial write.
        let mut history = self.take_operators(op.seq - 1);
        if history.is_none() && event.changes.iter().any(|c| matches!(c, Change::Ops(_))) {
            history = Some(self.load_operators()?);
        }
        for change in &event.changes {
            if let Change::Ops(record) = change {
                let board = history.as_mut().unwrap();
                for key in board.evicts(record) {
                    self.run("DELETE FROM operators WHERE id = ?1", vec![key.into()])?;
                }
                board.put((**record).clone());
            }
            if let Change::Comment(comment) = change
                && let Some(file) = &comment.attachment
            {
                self.publish_file(identity_id, &comment.id, file, now)?;
            }
            self.put(change, &bodies)?;
        }
        let (activity, changes) = (encode(&event.activity)?, encode(&event.changes)?);
        let whole = changes.len() + FRAME_OVERHEAD <= MAX_MESSAGE_BYTES;
        let stored = if whole { changes.into() } else { Value::Null };
        self.run(
            "INSERT INTO activity (seq, op_id, data, changes) VALUES (?1, ?2, ?3, ?4)",
            vec![op.seq.into(), op.op_id.into(), activity.into(), stored],
        )?;
        self.run(
            "UPDATE activity SET changes = NULL WHERE seq = ?1",
            vec![(op.seq - EVENTS_KEPT).into()],
        )?;
        self.operators.set(history.map(|board| (op.seq, board)));
        if !whole {
            event.changes = take_page(event.changes, usize::MAX).0;
        }
        Ok(Committed {
            event,
            duplicate: false,
            whole,
        })
    }

    fn put(&self, change: &Change, bodies: &[SubmissionBody]) -> Result<()> {
        let (sql, id, data) =
            match change {
                Change::Ops(r) => {
                    return self.run(
                        upsert!("operators"),
                        vec![r.key().into(), encode(r)?.into()],
                    );
                }
                Change::Strategy(r) => {
                    return self.run(upsert!("strategy"), vec![r.key().into(), encode(r)?.into()]);
                }
                Change::Intel(r) => {
                    return self.run(
                        upsert!("intelligence"),
                        vec![r.key().into(), encode(r)?.into()],
                    );
                }
                Change::Workspace(r) => (upsert!("workspace"), &r.id, encode(r)?),
                Change::Member(r) => (upsert!("members"), &r.id, encode(r)?),
                Change::Identity(r) => (upsert!("identities"), &r.public.id, encode(r)?),
                Change::Invite(r) => (upsert!("invites"), &r.signed.invitation.id, encode(r)?),
                Change::Project(r) => (upsert!("projects"), &r.id, encode(r)?),
                Change::Task(r) => (upsert!("tasks"), &r.id, encode(r)?),
                Change::Review(r) => (upsert!("reviews"), &r.id, encode(r)?),
                Change::Question(r) => (upsert!("questions"), &r.id, encode(r)?),
                Change::Comment(r) => (upsert!("comments"), &r.id, encode(r)?),
                // Immutable, so it is never replaced.
                Change::Submission(r) => {
                    let body = bodies.iter().find(|body| body.submission_id == r.id);
                    let body =
                        body.ok_or_else(|| DomainError::internal("a submission lacks its body"))?;
                    return self.run(
                        "INSERT INTO submissions (id, data, body) VALUES (?1, ?2, ?3)",
                        vec![(&r.id).into(), encode(r)?.into(), (&body.markdown).into()],
                    );
                }
                Change::InboxAck(r) => {
                    return self.run(
                    "INSERT INTO inbox_state (principal_id, item_id, acked_at) VALUES (?1, ?2, ?3) \
                     ON CONFLICT DO UPDATE SET acked_at = excluded.acked_at",
                    vec![(&r.principal_id).into(), (&r.item_id).into(), r.acked_at.into()],
                );
                }
            };
        self.run(sql, vec![id.into(), data.into()])
    }

    // ------------------------------------------------------------ catching up

    /// Sequence number of the latest event.
    pub fn seq(&self) -> Result<i64> {
        self.number("SELECT coalesce(max(seq), 0) FROM activity", vec![])
    }

    /// Whether every event after `since` is still there, and few and small enough to replay.
    pub fn can_replay(&self, since: i64) -> Result<bool> {
        let behind = self.seq()? - since.max(0);
        if since < 0 || !(0..=MAX_RESYNC_EVENTS as i64).contains(&behind) {
            return Ok(false);
        }
        let sql = "SELECT count(*) - count(changes), coalesce(sum(octet_length(changes)), 0) \
                   FROM activity WHERE seq > ?1";
        let [missing, bytes] = self.row(sql, vec![since.into()])?;
        Ok(missing.integer()? == 0 && bytes.integer()? <= REPLAY_BYTES_MAX)
    }

    /// Sends the events after `since` in order, in bounded pages.
    pub fn replay(&self, since: i64, send: &mut dyn FnMut(Vec<Event>) -> Result<()>) -> Result<()> {
        let sql = "SELECT op_id, data, changes, octet_length(data) + octet_length(changes) \
                   FROM activity WHERE seq > ?1 ORDER BY seq";
        let (mut page, mut bytes) = (vec![], 0);
        for row in self.sql.query(sql, vec![since.into()])? {
            let mut row = row?;
            let size = row.pop().unwrap_or(Value::Null).integer()?;
            if !page.is_empty() && bytes + size > PAGE_BYTES as i64 {
                send(std::mem::take(&mut page))?;
                bytes = 0;
            }
            bytes += size;
            page.push(event(row)?);
        }
        if page.is_empty() { Ok(()) } else { send(page) }
    }

    fn take_operators(&self, seq: i64) -> Option<war_core::ops::Board> {
        self.operators
            .take()
            .filter(|(old, _)| *old == seq)
            .map(|(_, board)| board)
    }

    fn load_operators(&self) -> Result<war_core::ops::Board> {
        let mut board = war_core::ops::Board::default();
        for row in self.stream("SELECT data FROM operators ORDER BY id", vec![])? {
            board.put(row?);
        }
        Ok(board)
    }

    /// A large operator history can exceed the wire limit. Send a single
    /// ordinary reply when possible. Otherwise stream consecutive parts under
    /// the original request ID, without a cursor that might straddle a write.
    pub fn send_ops(
        &self,
        mut reply: impl FnMut(war_protocol::QueryResult) -> Result<()>,
    ) -> Result<()> {
        use war_protocol::QueryResult;
        let mut records = Vec::new();
        let mut bytes = 0;
        let mut split = false;
        for data in self.texts("SELECT data FROM operators ORDER BY id", vec![])? {
            let data = data?;
            if !records.is_empty()
                && (records.len() >= PAGE_RECORDS || bytes + data.len() > PAGE_BYTES)
            {
                reply(QueryResult::OpsPart {
                    records: std::mem::take(&mut records),
                    last: false,
                })?;
                split = true;
                bytes = 0;
            }
            bytes += data.len();
            records.push(parse(&data)?);
        }
        if split {
            reply(QueryResult::OpsPart {
                records,
                last: true,
            })
        } else {
            let mut board = war_core::ops::Board::default();
            for record in records {
                board.put(record);
            }
            reply(QueryResult::Ops(Box::new(board)))
        }
    }

    /// Sends the current state as `actor` sees it. Holds one page at a time, because a large workspace
    /// does not fit in the memory of the object.
    pub fn snapshot(
        &self,
        actor: &Actor,
        now: Millis,
        send: &mut dyn FnMut(SnapshotPage) -> Result<()>,
    ) -> Result<()> {
        // The same bounded set is used for tasks and their detail rows. Keep
        // the selected IDs in one binding instead of a query per dependency.
        let mut linked = self.strategy()?.planned_tasks();
        let intel = self.intel()?;
        linked.extend(intel.pull_requests.values().map(|r| r.task_id.clone()));
        linked.extend(intel.briefings.values().map(|b| b.task_id.clone()));
        let linked = encode(&linked)?;
        let closed = || {
            vec![
                (limits::SNAPSHOT_CLOSED_TASKS as i64).into(),
                linked.clone().into(),
            ]
        };
        let records = [
            ("workspace", "SELECT data FROM workspace", vec![]),
            ("member", "SELECT data FROM members", vec![]),
            ("identity", "SELECT data FROM identities", vec![]),
            ("invite", PENDING_INVITES, vec![now.into()]),
            ("project", "SELECT data FROM projects", vec![]),
            (
                "task",
                concat!(
                    "SELECT data FROM tasks WHERE id IN (",
                    snapshot_tasks!(),
                    ")"
                ),
                closed(),
            ),
            (
                "submission",
                concat!(
                    "SELECT data FROM submissions WHERE task_id IN (",
                    snapshot_tasks!(),
                    ")"
                ),
                closed(),
            ),
            (
                "review",
                concat!(
                    "SELECT data FROM reviews WHERE task_id IN (",
                    snapshot_tasks!(),
                    ")"
                ),
                closed(),
            ),
            (
                "question",
                concat!(
                    "SELECT data FROM questions WHERE task_id IN (",
                    snapshot_tasks!(),
                    ")"
                ),
                closed(),
            ),
            (
                "inbox_ack",
                "SELECT json_object('principal_id', principal_id, 'item_id', item_id, 'acked_at', acked_at) \
                 FROM inbox_state WHERE principal_id = ?1",
                vec![actor.principal_id().into()],
            ),
            ("ops", "SELECT data FROM operators ORDER BY id", vec![]),
            ("strategy", "SELECT data FROM strategy ORDER BY id", vec![]),
            ("intel", "SELECT data FROM intelligence ORDER BY id", vec![]),
            (
                "activity",
                "SELECT data FROM (SELECT seq, data FROM activity WHERE data ->> '$.kind' <> 'runtime_tick' ORDER BY seq DESC LIMIT ?1) ORDER BY seq",
                vec![(limits::ACTIVITY_WINDOW as i64).into()],
            ),
        ];

        let seq = self.seq()?;
        let blank = |first| SnapshotPage {
            seq,
            first,
            last: false,
            changes: vec![],
            activity: vec![],
        };
        let (mut page, mut bytes) = (blank(true), 0);
        for (kind, sql, params) in records {
            for data in self.texts(sql, params)? {
                let data = data?;
                let rows = page.changes.len() + page.activity.len();
                if rows == PAGE_RECORDS || rows > 0 && bytes + data.len() > PAGE_BYTES {
                    send(std::mem::replace(&mut page, blank(false)))?;
                    bytes = 0;
                }
                bytes += data.len();
                match kind {
                    "activity" => page.activity.push(parse(&data)?),
                    _ => page.changes.push(change(kind, &data)?),
                }
            }
        }
        page.last = true;
        send(page)
    }

    // ------------------------------------------------------------ helpers

    pub(crate) fn run(&self, sql: &str, params: Vec<Value>) -> Result<()> {
        self.sql
            .query(sql, params)?
            .try_for_each(|row| row.map(drop))
    }

    /// The first column of each row.
    pub(crate) fn texts(
        &self,
        sql: &str,
        params: Vec<Value>,
    ) -> Result<impl Iterator<Item = Result<String>>> {
        let first = |row: Result<Row>| columns::<1>(row?).and_then(|[text]| text.text());
        Ok(self.sql.query(sql, params)?.map(first))
    }

    /// Records from their `data`, one at a time.
    pub(crate) fn stream<T: DeserializeOwned>(
        &self,
        sql: &str,
        params: Vec<Value>,
    ) -> Result<impl Iterator<Item = Result<T>>> {
        Ok(self.texts(sql, params)?.map(|data| parse(&data?)))
    }

    pub(crate) fn list<T: DeserializeOwned>(
        &self,
        sql: &str,
        params: Vec<Value>,
    ) -> Result<Vec<T>> {
        self.stream(sql, params)?.collect()
    }

    /// The record that `sql` finds, if any. Reads to the end, which also ends the statement.
    pub(crate) fn get<T: DeserializeOwned>(
        &self,
        sql: &str,
        params: Vec<Value>,
    ) -> Result<Option<T>> {
        Ok(self.list(sql, params)?.pop())
    }

    /// The only row of `sql`.
    pub(crate) fn row<const N: usize>(&self, sql: &str, params: Vec<Value>) -> Result<[Value; N]> {
        let mut rows = self.sql.query(sql, params)?.collect::<Result<Vec<_>>>()?;
        columns(rows.pop().unwrap_or_default())
    }

    pub(crate) fn number(&self, sql: &str, params: Vec<Value>) -> Result<i64> {
        let [number] = self.row(sql, params)?;
        number.integer()
    }
}

pub(crate) const PENDING_INVITES: &str =
    "SELECT data FROM invites WHERE unused AND expires_at > ?1";

pub(crate) fn columns<const N: usize>(row: Row) -> Result<[Value; N]> {
    row.try_into()
        .map_err(|_| DomainError::internal("unexpected columns in the database"))
}

pub(crate) fn parse<T: DeserializeOwned>(data: &str) -> Result<T> {
    // The message of `serde_json` can quote the record, which must not end up in a log.
    serde_json::from_str(data).map_err(|e| {
        let (kind, column) = (e.classify(), e.column());
        DomainError::internal(format!(
            "unreadable record in the database: {kind:?} error at {column}"
        ))
    })
}

/// A record as the change that wrote it. `kind` is the name of the `Change` variant on the wire.
pub(crate) fn change(kind: &str, data: &str) -> Result<Change> {
    parse(&format!(r#"{{"{kind}":{data}}}"#))
}

/// From the columns `op_id, data, changes` of `activity`.
fn event(row: Row) -> Result<Event> {
    let [op_id, data, changes] = columns(row)?;
    Ok(Event {
        op_id: op_id.text()?,
        activity: parse(&data.text()?)?,
        changes: match changes.optional_text()? {
            Some(changes) => parse(&changes)?,
            None => vec![],
        },
    })
}

impl<S: Sql> Store for Db<S> {
    fn ops(&self) -> Result<war_core::ops::Board> {
        let seq = self.seq()?;
        let board = match self.take_operators(seq) {
            Some(board) => board,
            None => self.load_operators()?,
        };
        self.operators.set(Some((seq, board.clone())));
        Ok(board)
    }

    fn investigation_work(
        &self,
        task_id: &str,
    ) -> Result<Option<war_core::strategy::InvestigationWork>> {
        // Do not load the whole strategy board to check an ordinary comment.
        let plan = self.get(
            "SELECT data FROM strategy WHERE id = ?1",
            vec![format!("plan:{task_id}").into()],
        )?;
        Ok(match plan {
            Some(war_core::strategy::Record::Plan(p)) => p.investigation,
            _ => None,
        })
    }
    fn strategy(&self) -> Result<war_core::strategy::Board> {
        let mut board = war_core::strategy::Board::default();
        for row in self.stream("SELECT data FROM strategy ORDER BY id", vec![])? {
            board.put(row?);
        }
        Ok(board)
    }
    fn intel(&self) -> Result<war_core::intel::Board> {
        let mut board = war_core::intel::Board::default();
        for row in self.stream("SELECT data FROM intelligence ORDER BY id", vec![])? {
            board.put(row?);
        }
        Ok(board)
    }
    fn tasks(&self) -> Result<Vec<Task>> {
        self.list("SELECT data FROM tasks ORDER BY id", vec![])
    }
    fn sealed(&self, group: &str) -> Result<Vec<war_core::Sealed>> {
        let rows = self.sql.query(
            "SELECT principal_id, value FROM sealed_contributions WHERE group_id = ?1 ORDER BY principal_id",
            vec![group.into()],
        )?;
        rows.map(|row| {
            let [author, value] = columns(row?)?;
            Ok(war_core::Sealed {
                group: group.into(),
                author: author.text()?,
                value: value.text()?,
            })
        })
        .collect()
    }
    fn workspace(&self) -> Result<Option<Workspace>> {
        self.get("SELECT data FROM workspace", vec![])
    }
    fn member(&self, id: &str) -> Result<Option<Member>> {
        self.get("SELECT data FROM members WHERE id = ?1", vec![id.into()])
    }
    fn members(&self) -> Result<Vec<Member>> {
        self.list("SELECT data FROM members", vec![])
    }
    fn identity(&self, id: &str) -> Result<Option<Identity>> {
        self.get("SELECT data FROM identities WHERE id = ?1", vec![id.into()])
    }
    fn identities(&self) -> Result<Vec<Identity>> {
        self.list("SELECT data FROM identities", vec![])
    }
    fn invite(&self, id: &str) -> Result<Option<Invite>> {
        self.get("SELECT data FROM invites WHERE id = ?1", vec![id.into()])
    }
    fn pending_invite_count(&self, now: Millis) -> Result<usize> {
        let sql = "SELECT count(*) FROM invites WHERE unused AND expires_at > ?1";
        Ok(self.number(sql, vec![now.into()])? as usize)
    }
    fn project(&self, id: &str) -> Result<Option<Project>> {
        self.get("SELECT data FROM projects WHERE id = ?1", vec![id.into()])
    }
    fn projects(&self) -> Result<Vec<Project>> {
        self.list("SELECT data FROM projects", vec![])
    }
    fn task(&self, id: &str) -> Result<Option<Task>> {
        self.get("SELECT data FROM tasks WHERE id = ?1", vec![id.into()])
    }
    fn max_task_number(&self) -> Result<i64> {
        self.number("SELECT coalesce(max(number), 0) FROM tasks", vec![])
    }
    fn submission(&self, id: &str) -> Result<Option<Submission>> {
        self.get(
            "SELECT data FROM submissions WHERE id = ?1",
            vec![id.into()],
        )
    }
    fn submission_version(&self, task_id: &str, version: u32) -> Result<Option<Submission>> {
        let sql = "SELECT data FROM submissions WHERE task_id = ?1 AND version = ?2";
        self.get(sql, vec![task_id.into(), i64::from(version).into()])
    }
    fn review(&self, id: &str) -> Result<Option<Review>> {
        self.get("SELECT data FROM reviews WHERE id = ?1", vec![id.into()])
    }
    fn reviews_for_task(&self, task_id: &str) -> Result<Vec<Review>> {
        self.list(
            "SELECT data FROM reviews WHERE task_id = ?1",
            vec![task_id.into()],
        )
    }
    fn question(&self, id: &str) -> Result<Option<Question>> {
        self.get("SELECT data FROM questions WHERE id = ?1", vec![id.into()])
    }
    fn comment(&self, id: &str) -> Result<Option<Comment>> {
        self.get("SELECT data FROM comments WHERE id = ?1", vec![id.into()])
    }
    fn tasks_claimed_by(&self, member_id: &str) -> Result<Vec<Task>> {
        let sql = "SELECT data FROM tasks WHERE claim_member_id = ?1";
        self.list(sql, vec![member_id.into()])
    }
    fn reviews_claimed_by(&self, member_id: &str) -> Result<Vec<Review>> {
        let sql = "SELECT data FROM reviews WHERE claim_member_id = ?1 AND status = 'pending'";
        self.list(sql, vec![member_id.into()])
    }
}
