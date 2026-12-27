use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Resource identifier: 1..=64 chars of `[A-Za-z0-9_-]`.
pub type Id = String;
/// Unix epoch milliseconds.
pub type Millis = i64;
pub type Result<T, E = DomainError> = std::result::Result<T, E>;

/// Hard bounds. Byte limits are UTF-8 bytes.
pub mod limits {
    pub const ID_MAX: usize = 64;
    /// base64url SHA-256. Reserved: member IDs never have this length.
    pub const FINGERPRINT_LEN: usize = 43;
    /// Op IDs double as resource IDs and may gain a `-N` suffix.
    pub const OP_ID_MIN: usize = 16;
    pub const OP_ID_MAX: usize = 48;
    pub const NAME_MAX: usize = 120;
    pub const TITLE_MAX: usize = 300;
    pub const DESCRIPTION_MAX: usize = 2 * 1024;
    pub const ENDPOINT_MAX: usize = 256;
    pub const TEXT_MAX: usize = 16 * 1024;
    pub const REVIEW_BODY_MAX: usize = 64 * 1024;
    pub const SUBMISSION_BODY_MAX: usize = 256 * 1024;

    pub const MEMBERS_MAX: usize = 200;
    pub const IDENTITIES_MAX: usize = 1_000;
    pub const PENDING_INVITES_MAX: usize = 100;
    pub const PROJECTS_MAX: usize = 200;
    pub const TASKS_MAX: i64 = 10_000;
    pub const SUBMISSIONS_PER_TASK: u32 = 100;
    pub const REVIEWS_PER_TASK: usize = 200;
    pub const REVIEWERS_PER_REQUEST: usize = 10;
    pub const QUESTIONS_PER_TASK: u32 = 200;
    pub const COMMENTS_PER_TASK: u32 = 1_000;
    pub const ATTACHMENT_BYTES: u32 = 16 * 1024 * 1024;
    pub const WORKSPACE_FILE_BYTES: u32 = 256 * 1024 * 1024;
    pub const WORKSPACE_FILES: usize = 4096;
    pub const ACKS_PER_COMMAND: usize = 100;
    /// A setup prompt is a one-use bearer grant. This limits redemption, not the lifetime of the key.
    pub const AGENT_PASS_MS: i64 = 10 * 60_000;
    pub const RESTORE_RECORDS: usize = 500;

    // Revoking a member writes all their keys and claimed records into one
    // event, stored as one SQLite row of at most 2 MB and sent as one message.
    // Worst case: 100 keys of 0.8 KB, and 16 records of 101 KB (a 16 KB text
    // whose every byte JSON escapes to six) are 1.7 MB.
    /// Unrevoked devices and agents of one member.
    pub const KEYS_PER_MEMBER: usize = 100;
    /// Task and review claims of one member, across all their keys.
    pub const CLAIMS_PER_MEMBER: usize = 16;

    pub const LEASE_MIN_MS: i64 = 60_000;
    pub const LEASE_DEFAULT_MS: i64 = 30 * 60_000;
    pub const LEASE_MAX_MS: i64 = 24 * 60 * 60_000;
    pub const CHALLENGE_TTL_MS: i64 = 30_000;
    pub const INVITE_TTL_MAX_MS: i64 = 30 * 24 * 60 * 60_000;
    /// Whoever holds an invitation link can use it, so it lives shorter.
    pub const INVITE_LINK_TTL_MAX_MS: i64 = 24 * 60 * 60_000;

    /// Closed tasks included in a snapshot (most recently updated first).
    pub const SNAPSHOT_CLOSED_TASKS: usize = 500;
    /// Activity entries in a snapshot and retained by an in-memory `State`.
    pub const ACTIVITY_WINDOW: usize = 500;
    pub const QUERY_LIMIT_DEFAULT: usize = 100;
    pub const QUERY_LIMIT_MAX: usize = 500;
}

// ---------------------------------------------------------------- errors

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Malformed or out-of-bounds input.
    Invalid,
    /// Unknown identity, bad signature, or an expired/used challenge.
    Unauthenticated,
    Forbidden,
    /// Identity or member revoked, or delegated credential expired.
    Revoked,
    NotFound,
    /// Valid request, wrong current state.
    Conflict,
    /// Another holder has an active lease.
    AlreadyClaimed,
    /// The presented claim expired or was superseded. Claim again.
    ClaimLost,
    /// Open blocking questions prevent this.
    Blocked,
    /// Unresolved reviews on the latest revision prevent this.
    ReviewsPending,
    InviteExpired,
    /// Invitation consumed, revoked, or not registered, or its inviter lost
    /// the admin role or the key that signed it. Ask for a new one.
    InviteUnavailable,
    /// Key already registered here. Authenticate instead.
    AlreadyMember,
    WorkspaceExists,
    /// Op ID already used by another identity.
    OpConflict,
    LimitExceeded,
    RateLimited,
    UnsupportedVersion,
    Internal,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainError {
    pub code: ErrorCode,
    pub message: String,
}

impl DomainError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Invalid, message)
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Forbidden, message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, message)
    }
    pub fn not_found(what: &str) -> Self {
        Self::new(ErrorCode::NotFound, format!("{what} not found"))
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for DomainError {}

// ---------------------------------------------------------------- identity

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Algorithm {
    #[serde(rename = "ed25519")]
    Ed25519,
}

impl Algorithm {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
        }
    }
}

/// `id` is the key fingerprint. `war-identity` computes and checks it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PublicIdentity {
    pub id: Id,
    pub algorithm: Algorithm,
    /// base64url, no padding.
    pub public_key: String,
}

impl PublicIdentity {
    /// Hash input for the fingerprint:
    /// `id = base64url_nopad(SHA-256(fingerprint_bytes()))`.
    pub fn fingerprint_bytes(&self) -> Vec<u8> {
        signing_bytes(
            "war-room/identity/v1",
            &[self.algorithm.as_str(), &self.public_key],
        )
    }
}

/// Unambiguous signing input: every part is prefixed with its u32 big-endian
/// byte length, domain first. Integers are passed as decimal strings.
pub fn signing_bytes(domain: &str, fields: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in std::iter::once(&domain).chain(fields) {
        out.extend_from_slice(&(part.len() as u32).to_be_bytes());
        out.extend_from_slice(part.as_bytes());
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthPurpose {
    Authenticate,
    CreateWorkspace,
    JoinWorkspace,
    EnrollAgent,
}

impl AuthPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Authenticate => "authenticate",
            Self::CreateWorkspace => "create_workspace",
            Self::JoinWorkspace => "join_workspace",
            Self::EnrollAgent => "enroll_agent",
        }
    }
}

/// Sent by the server as the first frame. Single use, bound to one socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    pub session_id: Id,
    pub workspace_id: Id,
    /// At least 32 random bytes, base64url.
    pub nonce: String,
    pub expires_at: Millis,
}

impl Challenge {
    /// Bytes the client signs. `authority` is the `host[:port]` each side
    /// knows independently: the client from the endpoint it dialed, the Worker
    /// from the URL of the upgrade request. Never take it from a frame. It stops
    /// a hostile server from relaying another server's challenge.
    pub fn signing_bytes(
        &self,
        identity_id: &str,
        purpose: AuthPurpose,
        authority: &str,
    ) -> Vec<u8> {
        signing_bytes(
            "war-room/auth/v1",
            &[
                &self.session_id,
                &self.workspace_id,
                &self.nonce,
                &self.expires_at.to_string(),
                identity_id,
                purpose.as_str(),
                authority,
            ],
        )
    }
}

/// `signature` covers `Challenge::signing_bytes(identity.id, purpose, authority)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthProof {
    /// Wire-format support only. Does not change the challenge, signature or
    /// access checks. Servers predating the extension ignore this field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extensions: bool,
    pub identity: PublicIdentity,
    /// base64url, no padding.
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invitation {
    /// Also the `op_id` of the `create_invite` command that registers it.
    pub id: Id,
    pub workspace_id: Id,
    pub workspace_name: String,
    /// Server origin the recipient should connect to, e.g. `https://war.example.com`.
    pub endpoint: String,
    pub inviter: PublicIdentity,
    /// Fingerprint of the only key allowed to consume this invitation.
    pub recipient_id: Id,
    pub role: Role,
    pub issued_at: Millis,
    pub expires_at: Millis,
    /// The inviter's name, on a private link only. `recipient_id` is then a key made for the
    /// link, and the one who joins proves that key besides their own. Never for administrators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_from: Option<String>,
}

impl Invitation {
    pub fn is_link(&self) -> bool {
        self.link_from.is_some()
    }

    pub fn signing_bytes(&self) -> Vec<u8> {
        let (issued_at, expires_at) = (self.issued_at.to_string(), self.expires_at.to_string());
        let bound: [&str; 11] = [
            &self.id,
            &self.workspace_id,
            &self.workspace_name,
            &self.endpoint,
            &self.inviter.id,
            self.inviter.algorithm.as_str(),
            &self.inviter.public_key,
            &self.recipient_id,
            self.role.as_str(),
            &issued_at,
            &expires_at,
        ];
        let mut fields = bound.to_vec();
        let domain = match &self.link_from {
            None => "war-room/invitation/v1",
            Some(name) => {
                fields.push(name);
                "war-room/invitation-link/v1"
            }
        };
        signing_bytes(domain, &fields)
    }
}

/// `signature` is the inviter's, over `Invitation::signing_bytes()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedInvitation {
    pub invitation: Invitation,
    pub signature: String,
}

/// Permission to enroll exactly one agent under the signing member. The key is
/// chosen on the receiving machine. No bearer credential enters the activity log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPass {
    /// The single-use operation ID in the workspace's activity log.
    pub id: Id,
    pub workspace_id: Id,
    pub authority: String,
    pub owner: PublicIdentity,
    pub member_id: Id,
    pub issued_at: Millis,
    pub capabilities: BTreeSet<Capability>,
    pub agent_expires_at: Option<Millis>,
}

impl AgentPass {
    pub fn valid_until(&self) -> Millis {
        self.issued_at.saturating_add(limits::AGENT_PASS_MS)
    }

    pub fn signing_bytes(&self) -> Vec<u8> {
        // A new capability must have an explicit wire representation before it can be granted.
        let mut permissions: Vec<&str> = self
            .capabilities
            .iter()
            .map(|cap| match cap {
                Capability::Create => "create",
                Capability::Work => "work",
                Capability::Review => "review",
                Capability::Discuss => "discuss",
            })
            .collect();
        permissions.sort_unstable();
        signing_bytes(
            "war-room/agent-pass/v1",
            &[
                &self.id,
                &self.workspace_id,
                &self.authority,
                &self.owner.id,
                self.owner.algorithm.as_str(),
                &self.owner.public_key,
                &self.member_id,
                &self.issued_at.to_string(),
                &self.valid_until().to_string(),
                &permissions.join(","),
                &self
                    .agent_expires_at
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
            ],
        )
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedAgentPass {
    pub grant: AgentPass,
    pub signature: String,
}

impl fmt::Debug for SignedAgentPass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SignedAgentPass([redacted])")
    }
}

// ---------------------------------------------------------------- people

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    Member,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    /// A person's device key.
    Human,
    /// A delegated agent key.
    Agent,
}

/// What a delegated agent may do. Humans implicitly have all of these; agents
/// never get membership, identity, invitation, project, export or admin rights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Create, edit, assign, cancel tasks.
    Create,
    /// Claim, submit, request reviews, complete, reopen.
    Work,
    /// Claim and submit reviews.
    Review,
    /// Ask, answer, comment.
    Discuss,
}

impl Capability {
    pub fn all() -> BTreeSet<Self> {
        [Self::Create, Self::Work, Self::Review, Self::Discuss].into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: Id,
    pub name: String,
    pub created_at: Millis,
    /// Only `restore` and `finish_restore` are accepted while set.
    #[serde(default)]
    pub restoring: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: Id,
    pub name: String,
    pub role: Role,
    pub joined_at: Millis,
    pub revoked_at: Option<Millis>,
}

/// An authorized key: one of a member's devices or agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub public: PublicIdentity,
    pub member_id: Id,
    pub kind: ActorKind,
    pub label: String,
    /// Empty for humans.
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
    /// Identity that authorized this one (itself for founders and joiners).
    pub authorized_by: Id,
    pub created_at: Millis,
    /// Agents only.
    pub expires_at: Option<Millis>,
    pub revoked_at: Option<Millis>,
}

impl Identity {
    pub fn is_active(&self, now: Millis) -> bool {
        self.revoked_at.is_none() && self.expires_at.is_none_or(|at| now < at)
    }
    pub fn actor(&self) -> Actor {
        Actor {
            member_id: self.member_id.clone(),
            identity_id: self.public.id.clone(),
            kind: self.kind,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub signed: SignedInvitation,
    pub created_at: Millis,
    pub consumed_at: Option<Millis>,
    pub consumed_by: Option<Id>,
    pub revoked_at: Option<Millis>,
}

impl Invite {
    pub fn id(&self) -> &str {
        &self.signed.invitation.id
    }
    pub fn is_pending(&self, now: Millis) -> bool {
        self.consumed_at.is_none()
            && self.revoked_at.is_none()
            && now < self.signed.invitation.expires_at
    }
}

/// Who did something.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Actor {
    pub member_id: Id,
    pub identity_id: Id,
    pub kind: ActorKind,
}

impl Actor {
    /// A person is one principal across devices; each agent is its own.
    /// The two never collide: see `is_valid_member_id`.
    /// Used for claim ownership, review independence and inbox acks.
    pub fn principal_id(&self) -> &str {
        match self.kind {
            ActorKind::Human => &self.member_id,
            ActorKind::Agent => &self.identity_id,
        }
    }
    pub fn is_human(&self) -> bool {
        self.kind == ActorKind::Human
    }
    /// The audience that should hear about this actor's own work.
    pub fn as_target(&self) -> Target {
        Target {
            member_id: self.member_id.clone(),
            identity_id: (!self.is_human()).then(|| self.identity_id.clone()),
        }
    }
}

/// Addressee of work: a member (any of their devices or agents), or one agent.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Target {
    pub member_id: Id,
    #[serde(default)]
    pub identity_id: Option<Id>,
}

impl Target {
    pub fn member(member_id: impl Into<Id>) -> Self {
        Self {
            member_id: member_id.into(),
            identity_id: None,
        }
    }
    /// A person can always act on work addressed to their own agents.
    pub fn includes(&self, actor: &Actor) -> bool {
        self.member_id == actor.member_id
            && (actor.is_human()
                || self
                    .identity_id
                    .as_ref()
                    .is_none_or(|id| *id == actor.identity_id))
    }
}

// ---------------------------------------------------------------- work

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: Id,
    pub name: String,
    pub description: String,
    pub created_by: Actor,
    pub created_at: Millis,
    pub updated_at: Millis,
    pub archived_at: Option<Millis>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
    Urgent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Nobody is working on it.
    Open,
    /// Claimed. Once the lease lapses, `Task::status_at` reports `Open`, or
    /// `InReview` if the claim was for a further revision.
    InProgress,
    /// The latest revision awaits review or completion.
    InReview,
    Done,
    Cancelled,
}

impl TaskStatus {
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

/// `id` is a fencing token: the op ID of the claiming command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub id: Id,
    pub holder: Actor,
    pub claimed_at: Millis,
    pub expires_at: Millis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: Id,
    /// Short human reference (`#12`): sequential, unique, never reused.
    pub number: i64,
    pub project_id: Option<Id>,
    pub title: String,
    pub body: String,
    pub priority: Priority,
    /// Stored status: stays `InReview` under a claim. Use `status_at(now)`.
    pub status: TaskStatus,
    pub creator: Actor,
    pub assignee: Option<Target>,
    pub assigned_by: Option<Actor>,
    pub assigned_at: Option<Millis>,
    /// Stored claim. Trust only `active_claim(now)`.
    pub claim: Option<Claim>,
    /// Most recent submitter, or claimant of an open task.
    pub worker: Option<Actor>,
    /// 0 until the first submission.
    pub latest_version: u32,
    pub submitted_at: Option<Millis>,
    /// Open blocking questions. The task is blocked while this is non-zero.
    pub blocking_questions: u32,
    pub question_count: u32,
    pub comment_count: u32,
    pub created_at: Millis,
    pub updated_at: Millis,
    pub closed_by: Option<Actor>,
    pub closed_at: Option<Millis>,
    /// Note given on completion or cancellation.
    pub resolution: Option<String>,
    /// Such as `engineering`, as somebody said it. Never guessed from the text.
    /// Routing rules may ask for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
}

impl Task {
    /// Leases do not lapse while a blocking question is open.
    pub fn active_claim(&self, now: Millis) -> Option<&Claim> {
        self.claim
            .as_ref()
            .filter(|c| self.is_blocked() || now < c.expires_at)
    }
    pub fn status_at(&self, now: Millis) -> TaskStatus {
        match self.status {
            status if status.is_closed() => status,
            _ if self.active_claim(now).is_some() => TaskStatus::InProgress,
            TaskStatus::InProgress => TaskStatus::Open,
            status => status,
        }
    }
    pub fn is_blocked(&self) -> bool {
        self.blocking_questions > 0
    }
}

/// Immutable revision metadata. The Markdown body travels separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub id: Id,
    pub task_id: Id,
    /// 1-based per task.
    pub version: u32,
    pub author: Actor,
    pub title: String,
    pub body_bytes: u32,
    pub created_at: Millis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmissionBody {
    pub submission_id: Id,
    pub markdown: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Pending,
    Completed,
    Withdrawn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewOutcome {
    pub reviewer: Actor,
    pub verdict: Verdict,
    pub body: String,
    pub at: Millis,
}

/// One independently claimable review slot for one submission revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub id: Id,
    pub task_id: Id,
    pub submission_id: Id,
    pub submission_version: u32,
    /// Submission author, who cannot review their own work.
    pub author: Actor,
    pub requested_by: Actor,
    /// `None`: anyone eligible.
    pub reviewer: Option<Target>,
    pub instructions: String,
    pub status: ReviewStatus,
    pub claim: Option<Claim>,
    pub outcome: Option<ReviewOutcome>,
    pub created_at: Millis,
}

impl Review {
    pub fn active_claim(&self, now: Millis) -> Option<&Claim> {
        self.claim.as_ref().filter(|c| now < c.expires_at)
    }

    /// Take a named request before a general one on the same revision.
    /// Otherwise the one-review rule could leave the named request stranded.
    pub(crate) fn waiting_for(&self, actor: &Actor, now: Millis) -> bool {
        self.status == ReviewStatus::Pending
            && self.active_claim(now).is_none()
            && self.reviewer.as_ref().is_some_and(|target| {
                target.member_id == actor.member_id
                    && target
                        .identity_id
                        .as_ref()
                        .is_none_or(|id| id == &actor.identity_id)
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    Open,
    Answered,
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub by: Actor,
    pub body: String,
    pub at: Millis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: Id,
    pub task_id: Id,
    /// Revision the question is about, if any.
    pub submission_id: Option<Id>,
    pub asker: Actor,
    /// `None`: anyone but the asker.
    pub target: Option<Target>,
    pub blocking: bool,
    pub body: String,
    pub status: QuestionStatus,
    pub answer: Option<Answer>,
    pub created_at: Millis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// A display name. It is never a path or a URL.
    pub name: String,
    pub bytes: u32,
    pub sha256: String,
}

impl Attachment {
    pub fn validate(&self) -> Result<()> {
        if !(1..=180).contains(&self.name.len())
            || self.name.trim() != self.name
            || matches!(self.name.as_str(), "." | "..")
            || self.name.contains(|c: char| {
                c.is_control()
                    || matches!(c,
                '/' | '\\' | ':' | '\u{061c}' | '\u{200b}'..='\u{200f}' |
                '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
            })
        {
            return Err(DomainError::invalid(
                "choose a file name of up to 180 bytes without paths or hidden controls",
            ));
        }
        if self.bytes > limits::ATTACHMENT_BYTES {
            return Err(DomainError::new(
                ErrorCode::LimitExceeded,
                "files can be up to 16 MiB",
            ));
        }
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| matches!(b, b'a'..=b'f' | b'0'..=b'9'))
        {
            return Err(DomainError::invalid("invalid attachment checksum"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: Id,
    /// The file ID is the comment ID. Only its metadata travels with events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<Attachment>,
    pub task_id: Id,
    pub author: Actor,
    pub body: String,
    pub created_at: Millis,
}

/// Keyed by (`principal_id`, `item_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxAck {
    pub principal_id: Id,
    pub item_id: String,
    pub acked_at: Millis,
}

// ---------------------------------------------------------------- commands

/// Persistent mutations. A created record's ID is the command's op ID
/// (reviews: `{op_id}-{index}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Ops(Box<crate::ops::Action>),
    Strategy(Box<crate::strategy::Action>),
    Intel(Box<crate::intel::Action>),
    // Administration (humans only)
    RenameWorkspace {
        name: String,
    },
    /// Admin. `invitation.id` must equal the op ID.
    CreateInvite {
        invitation: SignedInvitation,
    },
    RevokeInvite {
        invite_id: Id,
    },
    /// Self or admin.
    RenameMember {
        member_id: Id,
        name: String,
    },
    SetMemberRole {
        member_id: Id,
        role: Role,
    },
    /// Admin, or yourself to leave.
    RevokeMember {
        member_id: Id,
    },
    /// Add a replacement/extra device (self, or admin for any member).
    AuthorizeDevice {
        member_id: Id,
        identity: PublicIdentity,
        label: String,
    },
    /// Delegate to an agent owned by the caller.
    AuthorizeAgent {
        identity: PublicIdentity,
        label: String,
        capabilities: BTreeSet<Capability>,
        #[serde(default)]
        expires_at: Option<Millis>,
    },
    /// Replaces capabilities and expiry. Owner or admin.
    UpdateAgent {
        identity_id: Id,
        label: String,
        capabilities: BTreeSet<Capability>,
        #[serde(default)]
        expires_at: Option<Millis>,
    },
    /// Atomically swap a key, keeping owner, kind, label, capabilities and
    /// expiry, and revoke the old one. Owner or admin. Active claims move to
    /// the new key; pending invitations signed with the old one stop working.
    ReplaceKey {
        identity_id: Id,
        replacement: PublicIdentity,
    },
    /// Owner or admin.
    RevokeIdentity {
        identity_id: Id,
    },

    // Projects (humans only)
    CreateProject {
        name: String,
        #[serde(default)]
        description: String,
    },
    /// Creator or admin. Absent fields are unchanged.
    UpdateProject {
        project_id: Id,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        archived: Option<bool>,
    },

    // Tasks
    CreateTask {
        title: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        project_id: Option<Id>,
        #[serde(default)]
        priority: Priority,
        #[serde(default)]
        assignee: Option<Target>,
    },
    /// Absent fields are unchanged.
    UpdateTask {
        task_id: Id,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        priority: Option<Priority>,
    },
    MoveTask {
        task_id: Id,
        project_id: Option<Id>,
    },
    AssignTask {
        task_id: Id,
        assignee: Option<Target>,
    },
    ClaimTask {
        task_id: Id,
        #[serde(default)]
        lease_ms: Option<i64>,
    },
    RenewClaim {
        task_id: Id,
        claim_id: Id,
        #[serde(default)]
        lease_ms: Option<i64>,
    },
    ReleaseClaim {
        task_id: Id,
    },
    CompleteTask {
        task_id: Id,
        #[serde(default)]
        note: Option<String>,
        /// Human creator or admin only: ignore claims, questions and reviews.
        #[serde(default)]
        force: bool,
    },
    CancelTask {
        task_id: Id,
        #[serde(default)]
        note: Option<String>,
    },
    ReopenTask {
        task_id: Id,
    },

    // Submissions and reviews
    /// Consumes the claim. Without `claim_id`, an unclaimed task is claimed
    /// implicitly. `reviewers` requests reviews atomically; `null` is anyone.
    SubmitWork {
        task_id: Id,
        #[serde(default)]
        claim_id: Option<Id>,
        /// Empty: the task title.
        #[serde(default)]
        title: String,
        body: String,
        #[serde(default)]
        reviewers: Vec<Option<Target>>,
    },
    RequestReviews {
        submission_id: Id,
        reviewers: Vec<Option<Target>>,
        #[serde(default)]
        instructions: String,
    },
    ClaimReview {
        review_id: Id,
        #[serde(default)]
        lease_ms: Option<i64>,
    },
    RenewReview {
        review_id: Id,
        claim_id: Id,
        #[serde(default)]
        lease_ms: Option<i64>,
    },
    ReleaseReview {
        review_id: Id,
    },
    SubmitReview {
        review_id: Id,
        #[serde(default)]
        claim_id: Option<Id>,
        verdict: Verdict,
        #[serde(default)]
        body: String,
    },
    WithdrawReview {
        review_id: Id,
    },

    // Discussion
    AskQuestion {
        task_id: Id,
        #[serde(default)]
        submission_id: Option<Id>,
        /// Defaults to the task creator, or the assignee if the creator asks.
        #[serde(default)]
        target: Option<Target>,
        #[serde(default)]
        blocking: bool,
        body: String,
    },
    AnswerQuestion {
        question_id: Id,
        body: String,
    },
    WithdrawQuestion {
        question_id: Id,
    },
    AttachFile {
        task_id: Id,
        attachment: Attachment,
    },
    AddComment {
        task_id: Id,
        body: String,
    },
    AckInbox {
        item_ids: Vec<String>,
    },

    // Recovery (admin, only while `workspace.restoring`)
    Restore {
        changes: Vec<Change>,
        #[serde(default)]
        bodies: Vec<SubmissionBody>,
    },
    FinishRestore,
}

// ---------------------------------------------------------------- events

/// Authoritative full-record upsert. Apply by replacing the record with the
/// same ID. Records are never deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Ops(Box<crate::ops::Record>),
    Strategy(Box<crate::strategy::Record>),
    Intel(Box<crate::intel::Record>),
    Workspace(Workspace),
    Member(Member),
    Identity(Identity),
    Invite(Invite),
    Project(Project),
    Task(Task),
    Submission(Submission),
    Review(Review),
    Question(Question),
    Comment(Comment),
    InboxAck(InboxAck),
}

impl Change {
    /// Parents sort before children.
    pub fn rank(&self) -> u8 {
        match self {
            Self::Workspace(_) => 0,
            Self::Member(_) => 1,
            Self::Identity(_) => 2,
            Self::Invite(_) => 3,
            Self::Project(_) => 4,
            Self::Task(_) => 5,
            Self::Submission(_) => 6,
            Self::Review(_) => 7,
            Self::Question(_) => 8,
            Self::Comment(_) => 9,
            Self::InboxAck(_) => 10,
            Self::Ops(_) => 11,
            Self::Strategy(_) => 12,
            Self::Intel(_) => 13,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Operator,
    RuntimeTick,
    Strategy,
    Intelligence,
    WorkspaceCreated,
    WorkspaceRenamed,
    WorkspaceRestored,
    MemberJoined,
    MemberUpdated,
    MemberRevoked,
    IdentityAuthorized,
    IdentityUpdated,
    IdentityRevoked,
    InviteCreated,
    InviteRevoked,
    ProjectCreated,
    ProjectUpdated,
    TaskCreated,
    TaskUpdated,
    TaskAssigned,
    TaskClaimed,
    ClaimRenewed,
    ClaimReleased,
    TaskCompleted,
    TaskCancelled,
    TaskReopened,
    WorkSubmitted,
    ReviewRequested,
    ReviewClaimed,
    ReviewRenewed,
    ReviewReleased,
    ReviewSubmitted,
    ReviewWithdrawn,
    QuestionAsked,
    QuestionAnswered,
    QuestionWithdrawn,
    CommentAdded,
    InboxAcked,
}

impl ActivityKind {
    /// Bookkeeping that activity feeds should hide.
    pub fn is_noise(self) -> bool {
        matches!(
            self,
            Self::RuntimeTick | Self::ClaimRenewed | Self::ReviewRenewed | Self::InboxAcked
        )
    }
}

/// One row of the activity log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub seq: i64,
    pub at: Millis,
    pub actor: Actor,
    pub kind: ActivityKind,
    /// The record acted on.
    pub subject_id: Id,
    pub project_id: Option<Id>,
    pub task_id: Option<Id>,
    /// Short plain-text label such as the task title.
    pub detail: String,
    /// Snapshots include activity but omit comments. Only file events carry this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_name: Option<String>,
}

/// Server-only state while a vote or investigation is sealed. There is
/// intentionally no Serialize implementation and no client query. An empty
/// value erases the sealed contribution in the same commit as the reveal.
#[derive(Clone, PartialEq, Eq)]
pub struct Sealed {
    pub group: Id,
    pub author: Id,
    pub value: String,
}

impl std::fmt::Debug for Sealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sealed").finish_non_exhaustive()
    }
}

/// One committed command: exactly one sequence number, applied atomically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub op_id: Id,
    pub activity: Activity,
    pub changes: Vec<Change>,
}

impl Event {
    pub fn seq(&self) -> i64 {
        self.activity.seq
    }
    /// Identities whose live connections must be closed after commit.
    pub fn revoked_identities(&self) -> impl Iterator<Item = &str> {
        self.changes.iter().filter_map(|change| match change {
            Change::Identity(i) if i.revoked_at.is_some() => Some(i.public.id.as_str()),
            _ => None,
        })
    }
}

// ---------------------------------------------------------------- validation

pub fn is_valid_id(id: &str) -> bool {
    (1..=limits::ID_MAX).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Op IDs are client generated: use a UUID or at least 128 random bits.
pub fn is_valid_op_id(id: &str) -> bool {
    (limits::OP_ID_MIN..=limits::OP_ID_MAX).contains(&id.len()) && is_valid_id(id)
}

/// Shape of a key fingerprint.
pub fn is_fingerprint(id: &str) -> bool {
    id.len() == limits::FINGERPRINT_LEN && is_valid_id(id)
}

/// Member IDs are chosen by the joining client, so they must not be able to
/// name an agent's key and share its principal.
pub fn is_valid_member_id(id: &str) -> bool {
    is_valid_op_id(id) && !is_fingerprint(id)
}

/// Truncate to at most `max` bytes on a character boundary, on one line.
pub fn snippet(text: &str, max: usize) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        for (i, c) in word.chars().enumerate() {
            let space = i == 0 && !out.is_empty();
            if out.len() + usize::from(space) + c.len_utf8() + '…'.len_utf8() > max {
                out.push('…');
                return out;
            }
            if space {
                out.push(' ');
            }
            out.push(c);
        }
    }
    out
}
