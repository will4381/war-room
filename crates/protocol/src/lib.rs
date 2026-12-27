//! Versioned War Room wire protocol: one JSON message per WebSocket text frame
//! on `/v1/workspaces/{workspace_id}`. See `docs/contract.md`.

pub mod files;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use war_core::{
    Activity, Actor, AuthProof, Challenge, Change, Command, DomainError, ErrorCode, Event,
    ExportPage, Id, Identity, InboxItem, Invite, Member, Millis, Project, Result, SearchHit,
    SignedInvitation, SnapshotPage, StatusSummary, Submission, SubmissionBody, Task, TaskDetail,
    TaskFilter, Workspace, WorkspaceExport, limits,
};

pub const PROTOCOL_VERSION: u32 = 1;

/// Raw text frames answered by the runtime without waking the Durable Object.
pub const PING: &str = "ping";
pub const PONG: &str = "pong";

/// Either direction. Fits the largest single record even when fully escaped.
pub const MAX_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
/// Target size of any page or list. One larger record may stand alone.
pub const PAGE_BYTES: usize = 512 * 1024;
pub const PAGE_RECORDS: usize = 500;
/// Larger gaps are served as a snapshot.
pub const MAX_RESYNC_EVENTS: usize = 500;
/// Bytes in every part of a release but the last, before Base64.
pub const RELEASE_PART_BYTES: usize = 768 * 1024;
pub const MAX_RELEASE_BYTES: usize = 64 * 1024 * 1024;

/// WebSocket close codes.
pub mod close {
    pub const BAD_MESSAGE: u16 = 4400;
    pub const UNAUTHENTICATED: u16 = 4401;
    /// Identity or member revoked, or delegated credential expired.
    pub const REVOKED: u16 = 4403;
    pub const TOO_SLOW: u16 = 4408;
}

pub fn workspace_path(workspace_id: &str) -> String {
    format!("/v1/workspaces/{workspace_id}")
}

/// What a session receives after authentication.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sync {
    /// One-shot use: replies and acks only, no events or presence.
    #[default]
    None,
    /// Full state, then live events.
    Snapshot,
    /// Events after this sequence (or a snapshot if unavailable), then live.
    Since(i64),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientMessage {
    // Exactly one of these messages answers the challenge.
    Authenticate {
        proof: AuthProof,
        #[serde(default)]
        sync: Sync,
    },
    CreateWorkspace {
        proof: AuthProof,
        /// Becomes the founding member's ID.
        op_id: Id,
        workspace_name: String,
        member_name: String,
        device_label: String,
        /// Start empty and accept `restore` commands.
        #[serde(default)]
        restore: bool,
        #[serde(default)]
        sync: Sync,
    },
    JoinWorkspace {
        proof: AuthProof,
        /// Becomes the new member's ID.
        op_id: Id,
        invitation: SignedInvitation,
        /// For an invitation link: the same challenge, signed by the link's own key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link_proof: Option<AuthProof>,
        member_name: String,
        device_label: String,
        #[serde(default)]
        sync: Sync,
    },

    EnrollAgent {
        proof: AuthProof,
        pass: Box<war_core::SignedAgentPass>,
        label: String,
        #[serde(default)]
        sync: Sync,
    },

    // Authenticated sessions only.
    /// Private upload staging. Only the final AttachFile command publishes a timeline entry.
    StageFile {
        request_id: Id,
        file_id: Id,
        index: u32,
        data: String,
    },
    Resync {
        sync: Sync,
    },
    Query {
        request_id: Id,
        query: Query,
    },
    Command {
        op_id: Id,
        command: Command,
    },
    Presence(PresenceUpdate),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerMessage {
    /// Always the first frame.
    Challenge {
        protocol: u32,
        challenge: Challenge,
        server_time: Millis,
    },
    Welcome(Box<Welcome>),
    /// Pages at one sequence. Apply with `State::load_page`.
    Snapshot(SnapshotPage),
    /// Catch-up or live, in ascending contiguous sequence order.
    Events {
        events: Vec<Event>,
    },
    Reply {
        request_id: Id,
        result: Box<QueryResult>,
    },
    /// Committed. The issuing session gets its event here, not in `events`.
    Ack {
        event: Event,
        /// The op ID had already committed; `event` is the original.
        duplicate: bool,
    },
    /// `entry: None` means the session left.
    Presence {
        session_id: Id,
        entry: Option<PresenceEntry>,
    },
    Error {
        /// The `request_id` or `op_id` that failed, if any.
        #[serde(default)]
        reply_to: Option<Id>,
        error: DomainError,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    pub session_id: Id,
    pub workspace: Workspace,
    pub member: Member,
    pub identity: Identity,
    /// Latest committed sequence.
    pub seq: i64,
    pub server_time: Millis,
    /// Other connected sessions. Empty for `Sync::None`.
    pub presence: Vec<PresenceEntry>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceStatus {
    #[default]
    Online,
    Idle,
    Working,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceUpdate {
    /// Transient focus. Never enters an event, export or operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective_id: Option<Id>,
    pub status: PresenceStatus,
    #[serde(default)]
    pub task_id: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective_id: Option<Id>,
    pub session_id: Id,
    pub actor: Actor,
    pub status: PresenceStatus,
    pub task_id: Option<Id>,
    pub connected_at: Millis,
}

/// Limits default to `limits::QUERY_LIMIT_DEFAULT`, capped at `QUERY_LIMIT_MAX`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Query {
    Ops,
    Strategy,
    Intel,
    Inbox {
        #[serde(default)]
        include_acked: bool,
        #[serde(default)]
        limit: Option<usize>,
        /// Opaque position from the previous page, exclusive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    Status,
    Projects {
        #[serde(default)]
        include_archived: bool,
    },
    Tasks(TaskFilter),
    /// Task ID, or its number as `12` or `#12`.
    Task {
        task: String,
    },
    /// Entries before `TaskDetail::older`, as another `QueryResult::Task`.
    TaskHistory {
        task_id: Id,
        before: String,
    },
    Submission {
        submission_id: Id,
    },
    /// Newest first.
    Activity {
        #[serde(default)]
        before_seq: Option<i64>,
        #[serde(default)]
        task_id: Option<Id>,
        #[serde(default)]
        project_id: Option<Id>,
        #[serde(default)]
        limit: Option<usize>,
    },
    Members,
    Search {
        text: String,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Human admins only. Pass `next` back as `cursor` until it is `None`.
    /// If `seq` changes between pages, start over.
    Export {
        #[serde(default)]
        cursor: Option<String>,
        /// An older exporter would silently lose the bytes of attachment comments.
        #[serde(default)]
        files: bool,
    },
    FilePart {
        file_id: Id,
        index: u32,
    },
    /// Humans only. The latest desktop release for a target such as `macos-aarch64`.
    Release {
        target: String,
    },
    /// Humans only. Parts count from 0 and hold `RELEASE_PART_BYTES` each, but the last.
    ReleasePart {
        target: String,
        version: String,
        index: u32,
    },
}

/// Untrusted until its signature and the size of the download are checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub target: String,
    pub version: String,
    /// At most `MAX_RELEASE_BYTES`.
    pub bytes: u64,
    /// Armored SSH signature.
    pub signature: String,
}

// One value per reply, and `ServerMessage::Reply` boxes it.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryResult {
    Ops(Box<war_core::ops::Board>),
    /// Only for a large Ops reply. All parts are read in one synchronous
    /// operation. The client returns one Board after receiving the final part.
    OpsPart {
        records: Vec<war_core::ops::Record>,
        last: bool,
    },
    Strategy(Box<war_core::strategy::Board>),
    Intel(Box<war_core::intel::Board>),
    Inbox {
        items: Vec<InboxItem>,
        /// Workspace sequence at the time of this read. Zero on legacy servers.
        #[serde(default)]
        seq: i64,
        #[serde(default)]
        next: Option<String>,
        /// A lease or grant can expire even if no new event is written.
        #[serde(default)]
        refresh_at: Option<Millis>,
    },
    Status(StatusSummary),
    Projects {
        projects: Vec<Project>,
    },
    /// `next` is the `before_number` for the following page.
    Tasks {
        tasks: Vec<Task>,
        next: Option<i64>,
    },
    Task(TaskDetail),
    Submission {
        submission: Submission,
        markdown: String,
    },
    Activity {
        activity: Vec<Activity>,
        next: Option<i64>,
    },
    Members {
        members: Vec<Member>,
        identities: Vec<Identity>,
        invites: Vec<Invite>,
    },
    Search {
        hits: Vec<SearchHit>,
    },
    Export(ExportPage),
    Staged,
    FilePart {
        attachment: war_core::Attachment,
        data: String,
    },
    /// `None`: nothing is published for this target.
    Release(Option<Release>),
    /// Standard Base64 with padding.
    ReleasePart(String),
}

/// Effective row limit for a client-supplied value.
pub fn query_limit(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(limits::QUERY_LIMIT_DEFAULT)
        .clamp(1, limits::QUERY_LIMIT_MAX)
}

/// Takes rows until `limit` rows or `PAGE_BYTES`, but at least one. The flag
/// says whether rows remain. Use it for every list reply.
pub fn take_page<T: Serialize>(rows: impl IntoIterator<Item = T>, limit: usize) -> (Vec<T>, bool) {
    let (mut page, mut bytes) = (vec![], 0);
    for row in rows {
        bytes += json_len(&row);
        if !page.is_empty() && (page.len() >= limit || bytes > PAGE_BYTES) {
            return (page, true);
        }
        page.push(row);
    }
    (page, false)
}

/// Bounds a complete `war_core::task_detail` to one reply, keeping the newest
/// entries. `before` is a previous `TaskDetail::older`.
pub fn page_task_detail(detail: TaskDetail, before: Option<&str>) -> Result<TaskDetail> {
    let investigation = detail.investigation.clone();
    fn key(change: &Change) -> (Millis, &str) {
        match change {
            Change::Submission(r) => (r.created_at, &r.id),
            Change::Review(r) => (r.created_at, &r.id),
            Change::Question(r) => (r.created_at, &r.id),
            Change::Comment(r) => (r.created_at, &r.id),
            _ => unreachable!("only task children are paged"),
        }
    }
    let before = before
        .map(|cursor| {
            let (at, id) = cursor.split_once(':')?;
            Some((at.parse::<Millis>().ok()?, id))
        })
        .map(|cursor| cursor.ok_or_else(|| DomainError::invalid("malformed cursor")))
        .transpose()?;

    let task = detail.task.clone();
    let mut rows: Vec<Change> = detail.into_changes().skip(1).collect();
    rows.retain(|row| before.is_none_or(|cursor| key(row) < cursor));
    rows.sort_by(|a, b| key(b).cmp(&key(a)));
    let (rows, more) = take_page(rows, usize::MAX);
    let older = rows.last().filter(|_| more).map(|row| {
        let (at, id) = key(row);
        format!("{at}:{id}")
    });
    let mut page = TaskDetail {
        investigation,
        task,
        submissions: vec![],
        reviews: vec![],
        questions: vec![],
        comments: vec![],
        older,
    };
    for row in rows.into_iter().rev() {
        match row {
            Change::Submission(r) => page.submissions.push(r),
            Change::Review(r) => page.reviews.push(r),
            Change::Question(r) => page.questions.push(r),
            Change::Comment(r) => page.comments.push(r),
            _ => {}
        }
    }
    Ok(page)
}

/// Splits a snapshot taken at `seq` into ordered pages. `activity` is oldest
/// first. Always returns at least one page.
pub fn snapshot_pages(
    seq: i64,
    changes: impl IntoIterator<Item = Change>,
    activity: Vec<Activity>,
) -> Vec<SnapshotPage> {
    let mut pages = vec![];
    let mut page = SnapshotPage {
        seq,
        first: true,
        last: false,
        changes: vec![],
        activity: vec![],
    };
    let mut bytes = 0;
    let mut next = |page: &mut SnapshotPage, bytes: &mut usize, size: usize| {
        let records = page.changes.len() + page.activity.len();
        if records > 0 && (records == PAGE_RECORDS || *bytes + size > PAGE_BYTES) {
            let empty = SnapshotPage {
                seq,
                first: false,
                last: false,
                changes: vec![],
                activity: vec![],
            };
            pages.push(std::mem::replace(page, empty));
            *bytes = 0;
        }
        *bytes += size;
    };
    for change in changes {
        next(&mut page, &mut bytes, json_len(&change));
        page.changes.push(change);
    }
    for row in activity {
        next(&mut page, &mut bytes, json_len(&row));
        page.activity.push(row);
    }
    page.last = true;
    pages.push(page);
    pages
}

/// Turns a backup into `restore` commands followed by `finish_restore`. Send
/// them in order to a workspace created with `restore: true`.
pub fn restore_commands(export: WorkspaceExport) -> Result<Vec<Command>> {
    if export.format != WorkspaceExport::FORMAT {
        return Err(DomainError::new(
            ErrorCode::UnsupportedVersion,
            format!("unsupported export format {}", export.format),
        ));
    }
    let mut bodies: BTreeMap<Id, SubmissionBody> = export
        .bodies
        .into_iter()
        .map(|b| (b.submission_id.clone(), b))
        .collect();
    let mut changes = export.changes;
    changes.retain(|c| !matches!(c, Change::Workspace(_) | Change::Invite(_)));
    changes.sort_by_key(Change::rank);

    let mut commands = vec![];
    let (mut batch, mut batch_bodies, mut bytes) = (vec![], vec![], 0);
    for change in changes {
        let body = match &change {
            Change::Submission(s) => Some(bodies.remove(&s.id).ok_or_else(|| {
                DomainError::invalid(format!("export lacks the body of submission {}", s.id))
            })?),
            _ => None,
        };
        let size = json_len(&change) + body.as_ref().map_or(0, json_len);
        // Each file gets its own transaction so restore never has to stage
        // a workspace's worth of bytes at once.
        let file = matches!(&change, Change::Comment(c) if c.attachment.is_some());
        if !batch.is_empty() && (file || batch.len() == PAGE_RECORDS || bytes + size > PAGE_BYTES) {
            commands.push(Command::Restore {
                changes: std::mem::take(&mut batch),
                bodies: std::mem::take(&mut batch_bodies),
            });
            bytes = 0;
        }
        if file {
            commands.push(Command::Restore {
                changes: vec![change],
                bodies: vec![],
            });
            continue;
        }
        bytes += size;
        batch.push(change);
        batch_bodies.extend(body);
    }
    if !batch.is_empty() {
        commands.push(Command::Restore {
            changes: batch,
            bodies: batch_bodies,
        });
    }
    commands.push(Command::FinishRestore);
    Ok(commands)
}

/// Encoded size without allocating the text.
fn json_len<T: Serialize>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Counting cannot fail, and these types always serialize.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

pub fn encode<T: Serialize>(message: &T) -> Result<String> {
    serde_json::to_string(message).map_err(|e| DomainError::internal(e.to_string()))
}

/// Size-checked decode for either direction.
pub fn decode<T: DeserializeOwned>(text: &str) -> Result<T> {
    if text.len() > MAX_MESSAGE_BYTES {
        return Err(DomainError::new(
            ErrorCode::LimitExceeded,
            "message too large",
        ));
    }
    serde_json::from_str(text).map_err(|e| DomainError::invalid(format!("malformed message: {e}")))
}
