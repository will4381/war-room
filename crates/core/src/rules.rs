use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::state::{State, Store};
use crate::types::*;
use crate::views::inbox_item;

/// Server-side context of one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    /// Client generated. Becomes the ID of any record the command creates.
    pub op_id: Id,
    /// The key this connection has proven.
    pub identity_id: Id,
    /// Last committed sequence + 1.
    pub seq: i64,
    pub now: Millis,
}

/// Commit all of it in one transaction, or none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub event: Event,
    /// Store these; they are never broadcast.
    pub bodies: Vec<SubmissionBody>,
    /// Never included in the public event, replay, snapshot or export.
    pub sealed: Vec<Sealed>,
}

/// Current authority of an identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub actor: Actor,
    pub role: Role,
    pub capabilities: BTreeSet<Capability>,
}

impl Access {
    /// Agents are never administrators, whoever owns them.
    pub fn is_admin(&self) -> bool {
        self.actor.is_human() && self.role == Role::Admin
    }
    pub fn can(&self, capability: Capability) -> bool {
        self.actor.is_human() || self.capabilities.contains(&capability)
    }
}

/// Resolves an identity to its present authority. Call for every operation.
pub fn authorize(store: &impl Store, identity_id: &str, now: Millis) -> Result<Access> {
    let identity = store
        .identity(identity_id)?
        .ok_or_else(|| DomainError::new(ErrorCode::Unauthenticated, "unknown identity"))?;
    if !identity.is_active(now) {
        return Err(DomainError::new(
            ErrorCode::Revoked,
            "identity revoked or expired",
        ));
    }
    let member = store
        .member(&identity.member_id)?
        .filter(|m| m.revoked_at.is_none())
        .ok_or_else(|| DomainError::new(ErrorCode::Revoked, "membership revoked"))?;
    Ok(Access {
        actor: identity.actor(),
        role: member.role,
        capabilities: identity.capabilities,
    })
}

// ---------------------------------------------------------------- entry points

/// Founds an empty workspace. `identity` is the key proven by the challenge.
#[allow(clippy::too_many_arguments)]
pub fn create_workspace(
    store: &impl Store,
    op: &Op,
    workspace_id: &str,
    identity: &PublicIdentity,
    workspace_name: &str,
    member_name: &str,
    device_label: &str,
    restore: bool,
) -> Result<Decision> {
    if !is_valid_id(workspace_id) {
        return Err(DomainError::invalid("invalid workspace ID"));
    }
    if store.workspace()?.is_some() {
        return Err(DomainError::new(
            ErrorCode::WorkspaceExists,
            "workspace already exists",
        ));
    }
    let workspace = Workspace {
        id: workspace_id.to_owned(),
        name: line("workspace name", workspace_name, limits::NAME_MAX)?,
        created_at: op.now,
        restoring: restore,
    };
    let (member, key) = enroll(op, identity, Role::Admin, member_name, device_label)?;
    let actor = key.actor();
    let draft = Draft::new(
        ActivityKind::WorkspaceCreated,
        workspace_id,
        &workspace.name,
    )
    .change(Change::Workspace(workspace))
    .change(Change::Member(member))
    .change(Change::Identity(key));
    Ok(draft.commit(op, actor))
}

/// Consumes an invitation. The caller has already verified its signature and, for a link, the proof
/// of the link's own key.
pub fn join_workspace(
    store: &impl Store,
    op: &Op,
    workspace_id: &str,
    identity: &PublicIdentity,
    invitation: &SignedInvitation,
    member_name: &str,
    device_label: &str,
) -> Result<Decision> {
    let unavailable = |why: &str| DomainError::new(ErrorCode::InviteUnavailable, why);
    let workspace = store
        .workspace()?
        .ok_or_else(|| DomainError::not_found("workspace"))?;
    if workspace.id != workspace_id || invitation.invitation.workspace_id != workspace_id {
        return Err(DomainError::forbidden(
            "invitation is for another workspace",
        ));
    }
    if workspace.restoring {
        return Err(DomainError::conflict("workspace is being restored"));
    }
    // The key of a link travels with it, so it must never become somebody's identity.
    if (invitation.invitation.recipient_id == identity.id) == invitation.invitation.is_link() {
        return Err(DomainError::forbidden("invitation is for another identity"));
    }
    if let Some(existing) = store.identity(&identity.id)? {
        return Err(if existing.is_active(op.now) {
            DomainError::new(ErrorCode::AlreadyMember, "identity is already a member")
        } else {
            DomainError::new(ErrorCode::Revoked, "identity was revoked; use a new key")
        });
    }
    let mut invite = store
        .invite(&invitation.invitation.id)?
        .filter(|stored| stored.signed == *invitation)
        .ok_or_else(|| unavailable("invitation is not registered"))?;
    if invite.consumed_at.is_some() || invite.revoked_at.is_some() {
        return Err(unavailable("invitation was already used or revoked"));
    }
    if !invite.is_pending(op.now) {
        return Err(DomainError::new(
            ErrorCode::InviteExpired,
            "invitation expired",
        ));
    }
    // An invitation is only as good as its inviter's current authority.
    match authorize(store, &invitation.invitation.inviter.id, op.now) {
        Ok(inviter) if inviter.is_admin() => {}
        Ok(_) => return Err(unavailable("inviter is no longer an administrator")),
        Err(e) if e.code == ErrorCode::Revoked => {
            return Err(unavailable(
                "the inviter's key was replaced or revoked; ask for a new invitation",
            ));
        }
        Err(e) => return Err(e),
    }
    if store.member(&op.op_id)?.is_some() {
        return Err(DomainError::conflict("ID already in use"));
    }
    check_people_limits(store, true)?;

    let role = invitation.invitation.role;
    let (member, key) = enroll(op, identity, role, member_name, device_label)?;
    invite.consumed_at = Some(op.now);
    invite.consumed_by = Some(member.id.clone());
    let actor = key.actor();
    let draft = Draft::new(ActivityKind::MemberJoined, &member.id, &member.name)
        .change(Change::Invite(invite))
        .change(Change::Member(member))
        .change(Change::Identity(key));
    Ok(draft.commit(op, actor))
}

/// Authorizes and evaluates one command against current state. Pure: the caller
/// deduplicates `op.op_id` first and commits the decision atomically.
pub fn decide(store: &impl Store, op: &Op, command: Command) -> Result<Decision> {
    let restoring = matches!(&command, Command::Restore { .. } | Command::FinishRestore);
    let deployment = matches!(&command, Command::Strategy(a) if matches!(**a, crate::strategy::Action::DeployInvestigator { .. }));
    let mut decision = evaluate(store, op, command, true)?;
    if !restoring {
        crate::ops::after(store, op, &mut decision)?;
        // An explicit deployment promises a reservation opportunity. Roll back
        // the task as well if owner opt-in or routing prevented its dispatch.
        if deployment && !decision.event.changes.iter().any(|c| matches!(c,
            Change::Ops(record) if matches!(&**record, crate::ops::Record::Run(r) if r.task_id == op.op_id)
        )) {
            return Err(DomainError::conflict("no run queued; check the operator's work opt-in, projects and routing"));
        }
    }
    Ok(decision)
}

pub(crate) fn base(store: &impl Store, op: &Op, command: Command) -> Result<Decision> {
    evaluate(store, op, command, false)
}

fn evaluate(store: &impl Store, op: &Op, command: Command, extensions: bool) -> Result<Decision> {
    check_op_id(op)?;
    let access = authorize(store, &op.identity_id, op.now)?;
    let workspace = store
        .workspace()?
        .ok_or_else(|| DomainError::not_found("workspace"))?;
    let restore_command = matches!(command, Command::Restore { .. } | Command::FinishRestore);
    if workspace.restoring != restore_command {
        return Err(DomainError::conflict(if workspace.restoring {
            "workspace is being restored"
        } else {
            "workspace is not being restored"
        }));
    }
    if extensions {
        match command {
            Command::Ops(a) => return crate::ops::decide(store, op, &access, *a),
            Command::Strategy(a) => return crate::strategy::decide(store, op, &access, *a),
            Command::Intel(a) => return crate::intel::decide(store, op, &access, *a),
            _ => {}
        }
    }
    crate::strategy::guard_assignment(store, &command, &access.actor, extensions)?;
    crate::strategy::guard(store, &command, op.now)?;
    let actor = access.actor.clone();
    let draft = Cx { store, op, access }.run(workspace, command)?;
    Ok(draft.commit(op, actor))
}

// ---------------------------------------------------------------- plumbing

struct Draft {
    kind: ActivityKind,
    subject_id: Id,
    project_id: Option<Id>,
    task_id: Option<Id>,
    detail: String,
    attachment_name: Option<String>,
    changes: Vec<Change>,
    bodies: Vec<SubmissionBody>,
}

impl Draft {
    fn new(kind: ActivityKind, subject_id: &str, detail: &str) -> Self {
        Self {
            kind,
            subject_id: subject_id.to_owned(),
            project_id: None,
            task_id: None,
            detail: snippet(detail, 200),
            attachment_name: None,
            changes: vec![],
            bodies: vec![],
        }
    }
    /// About `subject_id` within `task`.
    fn on_task(kind: ActivityKind, subject_id: &str, task: &Task) -> Self {
        Self {
            project_id: task.project_id.clone(),
            task_id: Some(task.id.clone()),
            ..Self::new(kind, subject_id, &task.title)
        }
    }
    /// A change to the task itself.
    fn of_task(kind: ActivityKind, task: Task) -> Self {
        Self::on_task(kind, &task.id, &task).change(Change::Task(task))
    }
    fn change(mut self, change: Change) -> Self {
        self.changes.push(change);
        self
    }
    fn commit(self, op: &Op, actor: Actor) -> Decision {
        Decision {
            event: Event {
                op_id: op.op_id.clone(),
                activity: Activity {
                    seq: op.seq,
                    at: op.now,
                    actor,
                    kind: self.kind,
                    subject_id: self.subject_id,
                    project_id: self.project_id,
                    task_id: self.task_id,
                    detail: self.detail,
                    attachment_name: self.attachment_name,
                },
                changes: self.changes,
            },
            bodies: self.bodies,
            sealed: Vec::new(),
        }
    }
}

fn check_op_id(op: &Op) -> Result<()> {
    if is_valid_op_id(&op.op_id) {
        Ok(())
    } else {
        Err(DomainError::invalid("invalid op ID"))
    }
}

/// One line of display text: trimmed, non-empty, no control characters.
fn line(what: &str, text: &str, max: usize) -> Result<String> {
    let text = text.trim();
    if text.is_empty() || text.len() > max || text.chars().any(char::is_control) {
        return Err(DomainError::invalid(format!(
            "{what} must be 1 to {max} bytes on one line"
        )));
    }
    Ok(text.to_owned())
}

/// Markdown, stored verbatim.
fn text(what: &str, text: String, max: usize) -> Result<String> {
    if text.len() > max {
        return Err(DomainError::new(
            ErrorCode::LimitExceeded,
            format!("{what} exceeds {max} bytes"),
        ));
    }
    if text.contains('\0') {
        return Err(DomainError::invalid(format!(
            "{what} contains a NUL character"
        )));
    }
    Ok(text)
}

fn required(what: &str, value: String, max: usize) -> Result<String> {
    if value.trim().is_empty() {
        return Err(DomainError::invalid(format!("{what} must not be empty")));
    }
    text(what, value, max)
}

fn limit(ok: bool, what: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(DomainError::new(
            ErrorCode::LimitExceeded,
            format!("too many {what}"),
        ))
    }
}

fn is_base64url(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Shape only. `war-identity` checks that the fingerprint matches the key.
fn check_public(identity: &PublicIdentity) -> Result<()> {
    let key_len = match identity.algorithm {
        Algorithm::Ed25519 => 43,
    };
    if is_fingerprint(&identity.id) && is_base64url(&identity.public_key, key_len) {
        Ok(())
    } else {
        Err(DomainError::invalid("malformed public identity"))
    }
}

fn enroll(
    op: &Op,
    identity: &PublicIdentity,
    role: Role,
    member_name: &str,
    device_label: &str,
) -> Result<(Member, Identity)> {
    if !is_valid_member_id(&op.op_id) {
        return Err(DomainError::invalid("invalid member ID"));
    }
    check_public(identity)?;
    if op.identity_id != identity.id {
        return Err(DomainError::new(
            ErrorCode::Unauthenticated,
            "identity was not proven",
        ));
    }
    let member = Member {
        id: op.op_id.clone(),
        name: line("name", member_name, limits::NAME_MAX)?,
        role,
        joined_at: op.now,
        revoked_at: None,
    };
    let key = Identity {
        public: identity.clone(),
        member_id: member.id.clone(),
        kind: ActorKind::Human,
        label: line("device label", device_label, limits::NAME_MAX)?,
        capabilities: BTreeSet::new(),
        authorized_by: identity.id.clone(),
        created_at: op.now,
        expires_at: None,
        revoked_at: None,
    };
    Ok((member, key))
}

fn check_people_limits(store: &impl Store, new_member: bool) -> Result<()> {
    if new_member {
        limit(store.members()?.len() < limits::MEMBERS_MAX, "members")?;
    }
    limit(
        store.identities()?.len() < limits::IDENTITIES_MAX,
        "identities",
    )
}

fn lease(requested: Option<i64>) -> Result<i64> {
    let ms = requested.unwrap_or(limits::LEASE_DEFAULT_MS);
    if (limits::LEASE_MIN_MS..=limits::LEASE_MAX_MS).contains(&ms) {
        Ok(ms)
    } else {
        Err(DomainError::invalid(
            "lease must be between 1 minute and 24 hours",
        ))
    }
}

/// Drops a lapsed claim so that stored state matches what everyone sees.
fn settle(task: &mut Task, now: Millis) {
    if task.active_claim(now).is_none() {
        release(task);
    }
}

/// Back to `Open`, or still `InReview` if nobody requested changes meanwhile.
fn release(task: &mut Task) {
    task.claim = None;
    if task.status == TaskStatus::InProgress {
        task.status = TaskStatus::Open;
    }
}

fn unblock(task: &mut Task, now: Millis) {
    task.blocking_questions = task.blocking_questions.saturating_sub(1);
    if task.blocking_questions == 0
        && let Some(claim) = &mut task.claim
    {
        claim.expires_at = claim.expires_at.max(now + limits::LEASE_DEFAULT_MS);
    }
}

fn already_claimed(claim: &Claim) -> DomainError {
    DomainError::new(
        ErrorCode::AlreadyClaimed,
        format!(
            "already claimed by {} until {}",
            claim.holder.principal_id(),
            claim.expires_at
        ),
    )
}

fn closed(task: &Task) -> Result<()> {
    if task.status.is_closed() {
        Err(DomainError::conflict("task is closed"))
    } else {
        Ok(())
    }
}

/// Restored records name people the rules never saw. Unbounded IDs would break
/// the size guarantees of events.
fn check_ids<'a>(
    actors: impl IntoIterator<Item = &'a Actor>,
    target: Option<&Target>,
) -> Result<()> {
    let target = target.map(|t| (&t.member_id, t.identity_id.as_ref()));
    let mut ids = actors
        .into_iter()
        .map(|a| (&a.member_id, Some(&a.identity_id)))
        .chain(target);
    if ids.all(|(member, key)| is_valid_id(member) && key.is_none_or(|k| is_valid_id(k))) {
        Ok(())
    } else {
        Err(DomainError::invalid("malformed restored ID"))
    }
}

struct Cx<'a, S> {
    store: &'a S,
    op: &'a Op,
    access: Access,
}

impl<S: Store> Cx<'_, S> {
    fn now(&self) -> Millis {
        self.op.now
    }
    fn actor(&self) -> &Actor {
        &self.access.actor
    }
    /// This principal, the person behind it, or that person's agent.
    fn is_mine(&self, other: &Actor) -> bool {
        other.as_target().includes(self.actor())
    }
    fn is_me(&self, other: &Actor) -> bool {
        other.principal_id() == self.actor().principal_id()
    }

    fn admin(&self) -> Result<()> {
        if self.access.is_admin() {
            Ok(())
        } else {
            Err(DomainError::forbidden("administrators only"))
        }
    }
    fn human(&self) -> Result<()> {
        if self.actor().is_human() {
            Ok(())
        } else {
            Err(DomainError::forbidden("not available to agents"))
        }
    }
    /// A person acting on their own member record, or an admin.
    fn human_for(&self, member_id: &str) -> Result<()> {
        self.human()?;
        if self.actor().member_id == member_id {
            Ok(())
        } else {
            self.admin()
        }
    }
    fn can(&self, capability: Capability) -> Result<()> {
        if self.access.can(capability) {
            Ok(())
        } else {
            Err(DomainError::forbidden(format!(
                "agent lacks the {capability:?} capability"
            )))
        }
    }
    fn allow(&self, ok: bool, why: &str) -> Result<()> {
        if ok || self.access.is_admin() {
            Ok(())
        } else {
            Err(DomainError::forbidden(why))
        }
    }

    fn fresh<T>(&self, existing: Option<T>) -> Result<Id> {
        match existing {
            Some(_) => Err(DomainError::conflict("ID already in use")),
            None => Ok(self.op.op_id.clone()),
        }
    }
    fn active_member(&self, id: &str) -> Result<Member> {
        let member = self
            .store
            .member(id)?
            .ok_or_else(|| DomainError::not_found("member"))?;
        match member.revoked_at {
            Some(_) => Err(DomainError::conflict("member is revoked")),
            None => Ok(member),
        }
    }
    fn active_identity(&self, id: &str) -> Result<Identity> {
        let identity = self
            .store
            .identity(id)?
            .ok_or_else(|| DomainError::not_found("identity"))?;
        match identity.revoked_at {
            Some(_) => Err(DomainError::conflict("identity is revoked")),
            None => Ok(identity),
        }
    }
    fn check_target(&self, target: &Target, required: Capability) -> Result<()> {
        self.active_member(&target.member_id)?;
        if let Some(id) = &target.identity_id {
            let identity = self.active_identity(id)?;
            if identity.member_id != target.member_id {
                return Err(DomainError::invalid("identity belongs to another member"));
            }
            if !identity.is_active(self.now()) {
                return Err(DomainError::conflict("identity has expired"));
            }
            if identity.kind == ActorKind::Agent && !identity.capabilities.contains(&required) {
                let permission = format!("{required:?}").to_lowercase();
                return Err(DomainError::conflict(format!(
                    "the selected agent needs the {permission} capability"
                )));
            }
        }
        Ok(())
    }
    fn check_project(&self, id: &str) -> Result<()> {
        let project = self
            .store
            .project(id)?
            .ok_or_else(|| DomainError::not_found("project"))?;
        match project.archived_at {
            Some(_) => Err(DomainError::conflict("project is archived")),
            None => Ok(()),
        }
    }

    /// The task with any lapsed claim dropped, stamped as updated.
    fn task(&self, id: &str) -> Result<Task> {
        let mut task = self
            .store
            .task(id)?
            .ok_or_else(|| DomainError::not_found("task"))?;
        settle(&mut task, self.now());
        task.updated_at = self.now();
        Ok(task)
    }
    fn open_task(&self, id: &str) -> Result<Task> {
        let task = self.task(id)?;
        closed(&task)?;
        Ok(task)
    }
    fn participates(&self, task: &Task) -> bool {
        self.is_mine(&task.creator)
            || task
                .assignee
                .as_ref()
                .is_some_and(|a| a.includes(self.actor()))
            || task.worker.as_ref().is_some_and(|w| self.is_mine(w))
            // Not always the worker: see `claim_task` and `replace_key`.
            || task.claim.as_ref().is_some_and(|c| self.is_mine(&c.holder))
    }

    fn new_claim(&self, lease_ms: Option<i64>) -> Result<Claim> {
        Ok(Claim {
            id: self.op.op_id.clone(),
            holder: self.actor().clone(),
            claimed_at: self.now(),
            expires_at: self.now() + lease(lease_ms)?,
        })
    }
    /// Keeps the caller's member within `CLAIMS_PER_MEMBER` stored claims once
    /// `subject` is claimed. Lapsed claims stay stored until something touches
    /// them, so at the limit this drops one, or fails if all are active.
    fn make_room(&self, subject: &str) -> Result<Option<Change>> {
        let member_id = &self.actor().member_id;
        let mut tasks = self.store.tasks_claimed_by(member_id)?;
        let mut reviews = self.store.reviews_claimed_by(member_id)?;
        tasks.retain(|t| t.id != subject);
        reviews.retain(|r| r.id != subject);
        if tasks.len() + reviews.len() < limits::CLAIMS_PER_MEMBER {
            return Ok(None);
        }
        let now = self.now();
        if let Some(mut task) = tasks.into_iter().find(|t| t.active_claim(now).is_none()) {
            release(&mut task);
            return Ok(Some(Change::Task(task)));
        }
        if let Some(mut review) = reviews.into_iter().find(|r| r.active_claim(now).is_none()) {
            review.claim = None;
            return Ok(Some(Change::Review(review)));
        }
        Err(DomainError::new(
            ErrorCode::LimitExceeded,
            format!(
                "you and your agents already hold {} claims; finish or release one first",
                limits::CLAIMS_PER_MEMBER
            ),
        ))
    }
    /// Whether the caller holds the active claim, checked against the fencing
    /// token if one is given. `false`: unclaimed and no token presented.
    fn holds(&self, claim: Option<&Claim>, token: Option<&str>) -> Result<bool> {
        match (claim, token) {
            (Some(c), None) if self.is_me(&c.holder) => Ok(true),
            (Some(c), Some(id)) if self.is_me(&c.holder) && c.id == id => Ok(true),
            (Some(c), None) => Err(already_claimed(c)),
            (_, Some(_)) => Err(DomainError::new(
                ErrorCode::ClaimLost,
                "claim expired or was superseded",
            )),
            (None, None) => Ok(false),
        }
    }

    fn run(&self, workspace: Workspace, command: Command) -> Result<Draft> {
        use Command as C;
        match command {
            C::Ops(_) | C::Strategy(_) | C::Intel(_) => Err(DomainError::invalid("nested command")),
            C::RenameWorkspace { name } => self.rename_workspace(workspace, &name),
            C::CreateInvite { invitation } => self.create_invite(&workspace, invitation),
            C::RevokeInvite { invite_id } => self.revoke_invite(&invite_id),
            C::RenameMember { member_id, name } => self.rename_member(&member_id, &name),
            C::SetMemberRole { member_id, role } => self.set_role(&member_id, role),
            C::RevokeMember { member_id } => self.revoke_member(&member_id),
            C::AuthorizeDevice {
                member_id,
                identity,
                label,
            } => {
                self.human_for(&member_id)?;
                self.authorize_key(member_id, identity, &label, None, None)
            }
            C::AuthorizeAgent {
                identity,
                label,
                capabilities,
                expires_at,
            } => {
                self.human()?;
                let owner = self.actor().member_id.clone();
                self.authorize_key(owner, identity, &label, Some(capabilities), expires_at)
            }
            C::UpdateAgent {
                identity_id,
                label,
                capabilities,
                expires_at,
            } => self.update_agent(&identity_id, &label, capabilities, expires_at),
            C::ReplaceKey {
                identity_id,
                replacement,
            } => self.replace_key(&identity_id, replacement),
            C::RevokeIdentity { identity_id } => self.revoke_identity(&identity_id),

            C::CreateProject { name, description } => self.create_project(&name, description),
            C::UpdateProject {
                project_id,
                name,
                description,
                archived,
            } => self.update_project(&project_id, name, description, archived),

            C::CreateTask {
                title,
                body,
                project_id,
                priority,
                assignee,
            } => self.create_task(&title, body, project_id, priority, assignee),
            C::UpdateTask {
                task_id,
                title,
                body,
                priority,
            } => {
                let mut task = self.editable_task(&task_id)?;
                if let Some(title) = title {
                    task.title = line("title", &title, limits::TITLE_MAX)?;
                }
                if let Some(body) = body {
                    task.body = text("body", body, limits::TEXT_MAX)?;
                }
                task.priority = priority.unwrap_or(task.priority);
                Ok(Draft::of_task(ActivityKind::TaskUpdated, task))
            }
            C::MoveTask {
                task_id,
                project_id,
            } => {
                let mut task = self.editable_task(&task_id)?;
                if let Some(id) = &project_id {
                    self.check_project(id)?;
                }
                task.project_id = project_id;
                Ok(Draft::of_task(ActivityKind::TaskUpdated, task))
            }
            C::AssignTask { task_id, assignee } => self.assign_task(&task_id, assignee),
            C::ClaimTask { task_id, lease_ms } => self.claim_task(&task_id, lease_ms),
            C::RenewClaim {
                task_id,
                claim_id,
                lease_ms,
            } => {
                self.can(Capability::Work)?;
                let mut task = self.open_task(&task_id)?;
                self.holds(task.claim.as_ref(), Some(&claim_id))?;
                let expires_at = self.now() + lease(lease_ms)?;
                if let Some(claim) = &mut task.claim {
                    claim.expires_at = expires_at;
                }
                Ok(Draft::of_task(ActivityKind::ClaimRenewed, task))
            }
            C::ReleaseClaim { task_id } => {
                self.can(Capability::Work)?;
                let mut task = self.task(&task_id)?;
                let Some(claim) = &task.claim else {
                    return Err(DomainError::conflict("task is not claimed"));
                };
                self.allow(
                    self.is_mine(&claim.holder) || self.is_mine(&task.creator),
                    "only the holder, task creator or an admin can release a claim",
                )?;
                release(&mut task);
                Ok(Draft::of_task(ActivityKind::ClaimReleased, task))
            }
            C::CompleteTask {
                task_id,
                note,
                force,
            } => self.complete_task(&task_id, note, force),
            C::CancelTask { task_id, note } => {
                self.can(Capability::Create)?;
                let task = self.open_task(&task_id)?;
                self.allow(
                    self.is_mine(&task.creator),
                    "only the task creator can cancel it",
                )?;
                self.close(task, TaskStatus::Cancelled, note)
            }
            C::ReopenTask { task_id } => {
                self.can(Capability::Work)?;
                let mut task = self.task(&task_id)?;
                if !task.status.is_closed() {
                    return Err(DomainError::conflict("task is not closed"));
                }
                self.allow(
                    self.participates(&task),
                    "only participants can reopen a task",
                )?;
                task.status = TaskStatus::Open;
                (task.closed_at, task.closed_by, task.resolution) = (None, None, None);
                Ok(Draft::of_task(ActivityKind::TaskReopened, task))
            }

            C::SubmitWork {
                task_id,
                claim_id,
                title,
                body,
                reviewers,
            } => self.submit_work(&task_id, claim_id, &title, body, reviewers),
            C::RequestReviews {
                submission_id,
                reviewers,
                instructions,
            } => {
                self.can(Capability::Work)?;
                let submission = self
                    .store
                    .submission(&submission_id)?
                    .ok_or_else(|| DomainError::not_found("submission"))?;
                let task = self.open_task(&submission.task_id)?;
                self.allow(
                    self.participates(&task),
                    "only participants can request reviews",
                )?;
                if submission.version != task.latest_version {
                    return Err(DomainError::conflict("submission has a newer revision"));
                }
                if reviewers.is_empty() {
                    return Err(DomainError::invalid("no reviewers given"));
                }
                let mut draft =
                    Draft::on_task(ActivityKind::ReviewRequested, &submission.id, &task);
                draft.changes = self.new_reviews(&submission, reviewers, instructions)?;
                Ok(draft)
            }
            C::ClaimReview {
                review_id,
                lease_ms,
            } => {
                let (mut review, task) = self.pending_review(&review_id)?;
                if let Some(claim) = review.active_claim(self.now()) {
                    return Err(already_claimed(claim));
                }
                self.check_reviewer(&review, &task)?;
                let dropped = self.make_room(&review.id)?;
                review.claim = Some(self.new_claim(lease_ms)?);
                let mut draft = Draft::on_task(ActivityKind::ReviewClaimed, &review.id, &task)
                    .change(Change::Review(review));
                draft.changes.extend(dropped);
                Ok(draft)
            }
            C::RenewReview {
                review_id,
                claim_id,
                lease_ms,
            } => {
                let (mut review, task) = self.pending_review(&review_id)?;
                self.holds(review.active_claim(self.now()), Some(&claim_id))?;
                let expires_at = self.now() + lease(lease_ms)?;
                if let Some(claim) = &mut review.claim {
                    claim.expires_at = expires_at;
                }
                Ok(
                    Draft::on_task(ActivityKind::ReviewRenewed, &review.id, &task)
                        .change(Change::Review(review)),
                )
            }
            C::ReleaseReview { review_id } => {
                // Also once the task is closed: the claim counts until it lapses.
                self.can(Capability::Review)?;
                let (mut review, task) = self.load_review(&review_id)?;
                let Some(claim) = review.active_claim(self.now()) else {
                    return Err(DomainError::conflict("review is not claimed"));
                };
                self.allow(
                    self.is_mine(&claim.holder) || self.is_mine(&review.requested_by),
                    "only the holder, requester or an admin can release a review",
                )?;
                review.claim = None;
                Ok(
                    Draft::on_task(ActivityKind::ReviewReleased, &review.id, &task)
                        .change(Change::Review(review)),
                )
            }
            C::SubmitReview {
                review_id,
                claim_id,
                verdict,
                body,
            } => self.submit_review(&review_id, claim_id, verdict, body),
            C::WithdrawReview { review_id } => {
                // Requesting takes `work`, so withdrawing does too.
                self.can(Capability::Work)?;
                let (mut review, task) = self.load_review(&review_id)?;
                self.allow(
                    self.is_mine(&review.requested_by) || self.is_mine(&task.creator),
                    "only the requester, task creator or an admin can withdraw a review",
                )?;
                review.status = ReviewStatus::Withdrawn;
                review.claim = None;
                Ok(
                    Draft::on_task(ActivityKind::ReviewWithdrawn, &review.id, &task)
                        .change(Change::Review(review)),
                )
            }

            C::AskQuestion {
                task_id,
                submission_id,
                target,
                blocking,
                body,
            } => self.ask(&task_id, submission_id, target, blocking, body),
            C::AnswerQuestion { question_id, body } => {
                let (mut question, mut task) = self.open_question(&question_id)?;
                if self.is_me(&question.asker) {
                    return Err(DomainError::forbidden("withdraw your own question instead"));
                }
                let addressed = question
                    .target
                    .as_ref()
                    .is_none_or(|t| t.includes(self.actor()));
                self.allow(
                    addressed || self.is_mine(&task.creator),
                    "question is addressed to someone else",
                )?;
                question.status = QuestionStatus::Answered;
                question.answer = Some(Answer {
                    by: self.actor().clone(),
                    body: required("answer", body, limits::TEXT_MAX)?,
                    at: self.now(),
                });
                if question.blocking {
                    unblock(&mut task, self.now());
                }
                Ok(
                    Draft::on_task(ActivityKind::QuestionAnswered, &question.id, &task)
                        .change(Change::Task(task))
                        .change(Change::Question(question)),
                )
            }
            C::WithdrawQuestion { question_id } => {
                let (mut question, mut task) = self.open_question(&question_id)?;
                self.allow(self.is_mine(&question.asker), "only the asker can withdraw")?;
                question.status = QuestionStatus::Withdrawn;
                if question.blocking {
                    unblock(&mut task, self.now());
                }
                Ok(
                    Draft::on_task(ActivityKind::QuestionWithdrawn, &question.id, &task)
                        .change(Change::Task(task))
                        .change(Change::Question(question)),
                )
            }
            C::AddComment { task_id, body } => self.comment(task_id, body, None),
            C::AttachFile {
                task_id,
                attachment,
            } => {
                attachment.validate()?;
                self.comment(
                    task_id,
                    format!("Attached {}", attachment.name),
                    Some(attachment),
                )
            }
            C::AckInbox { item_ids } => self.ack_inbox(item_ids),

            C::Restore { changes, bodies } => self.restore(&workspace, changes, bodies),
            C::FinishRestore => {
                self.admin()?;
                crate::strategy::validate_restored(&self.store.strategy()?)?;
                let workspace = Workspace {
                    restoring: false,
                    ..workspace
                };
                Ok(Draft::new(
                    ActivityKind::WorkspaceRestored,
                    &workspace.id,
                    &workspace.name,
                )
                .change(Change::Workspace(workspace)))
            }
        }
    }

    fn comment(&self, task_id: Id, body: String, attachment: Option<Attachment>) -> Result<Draft> {
        self.can(Capability::Discuss)?;
        let mut task = self.task(&task_id)?;
        limit(
            task.comment_count < limits::COMMENTS_PER_TASK,
            "comments on this task",
        )?;
        task.comment_count += 1;
        let comment = Comment {
            id: self.fresh(self.store.comment(&self.op.op_id)?)?,
            task_id,
            author: self.actor().clone(),
            attachment,
            body: required("comment", body, limits::TEXT_MAX)?,
            created_at: self.now(),
        };
        let mut draft = Draft::on_task(ActivityKind::CommentAdded, &comment.id, &task);
        draft.attachment_name = comment.attachment.as_ref().map(|file| file.name.clone());
        Ok(draft
            .change(Change::Task(task))
            .change(Change::Comment(comment)))
    }

    // ------------------------------------------------------------ administration

    fn rename_workspace(&self, mut workspace: Workspace, name: &str) -> Result<Draft> {
        self.admin()?;
        workspace.name = line("workspace name", name, limits::NAME_MAX)?;
        Ok(Draft::new(
            ActivityKind::WorkspaceRenamed,
            &workspace.id,
            &workspace.name,
        )
        .change(Change::Workspace(workspace)))
    }

    fn create_invite(&self, workspace: &Workspace, signed: SignedInvitation) -> Result<Draft> {
        self.admin()?;
        let invitation = &signed.invitation;
        let inviter = self.active_identity(&self.actor().identity_id)?;
        if invitation.id != self.op.op_id
            || invitation.workspace_id != workspace.id
            || invitation.inviter != inviter.public
        {
            return Err(DomainError::invalid(
                "invitation must carry this op ID, this workspace and your identity",
            ));
        }
        line(
            "workspace name",
            &invitation.workspace_name,
            limits::NAME_MAX,
        )?;
        line("endpoint", &invitation.endpoint, limits::ENDPOINT_MAX)?;
        if !is_fingerprint(&invitation.recipient_id) || !is_base64url(&signed.signature, 86) {
            return Err(DomainError::invalid("malformed invitation"));
        }
        let ttl = invitation.expires_at.saturating_sub(self.now());
        if !(1..=limits::INVITE_TTL_MAX_MS).contains(&ttl) {
            return Err(DomainError::invalid(
                "invitation must expire within 30 days",
            ));
        }
        if let Some(name) = &invitation.link_from {
            line("inviter name", name, limits::NAME_MAX)?;
            if invitation.workspace_name != workspace.name
                || self
                    .store
                    .member(&self.actor().member_id)?
                    .is_none_or(|member| member.name != *name)
            {
                return Err(DomainError::conflict(
                    "The workspace or inviter was renamed. Make a new link.",
                ));
            }
            if invitation.role != Role::Member {
                return Err(DomainError::forbidden(
                    "an invitation link cannot make somebody an administrator",
                ));
            }
            let lifetime = invitation.expires_at.saturating_sub(invitation.issued_at);
            if !(1..=limits::INVITE_LINK_TTL_MAX_MS).contains(&lifetime)
                || ttl > limits::INVITE_LINK_TTL_MAX_MS
            {
                return Err(DomainError::invalid(
                    "an invitation link must expire within 24 hours",
                ));
            }
        }
        if self.store.identity(&invitation.recipient_id)?.is_some() {
            return Err(DomainError::new(
                ErrorCode::AlreadyMember,
                "recipient key is already registered",
            ));
        }
        self.fresh(self.store.invite(&invitation.id)?)?;
        let pending = self.store.pending_invite_count(self.now())?;
        limit(pending < limits::PENDING_INVITES_MAX, "pending invitations")?;
        let invite = Invite {
            created_at: self.now(),
            consumed_at: None,
            consumed_by: None,
            revoked_at: None,
            signed,
        };
        Ok(Draft::new(ActivityKind::InviteCreated, invite.id(), "").change(Change::Invite(invite)))
    }

    fn revoke_invite(&self, id: &str) -> Result<Draft> {
        self.admin()?;
        let mut invite = self
            .store
            .invite(id)?
            .ok_or_else(|| DomainError::not_found("invite"))?;
        if invite.consumed_at.is_some() || invite.revoked_at.is_some() {
            return Err(DomainError::conflict(
                "invitation was already used or revoked",
            ));
        }
        invite.revoked_at = Some(self.now());
        Ok(Draft::new(ActivityKind::InviteRevoked, id, "").change(Change::Invite(invite)))
    }

    fn rename_member(&self, id: &str, name: &str) -> Result<Draft> {
        self.human_for(id)?;
        let mut member = self.active_member(id)?;
        member.name = line("name", name, limits::NAME_MAX)?;
        Ok(
            Draft::new(ActivityKind::MemberUpdated, id, &member.name)
                .change(Change::Member(member)),
        )
    }

    fn set_role(&self, id: &str, role: Role) -> Result<Draft> {
        self.admin()?;
        let mut member = self.active_member(id)?;
        member.role = role;
        self.keep_an_admin(Some(&member), &[])?;
        let detail = format!("{}: {}", member.name, role.as_str());
        Ok(Draft::new(ActivityKind::MemberUpdated, id, &detail).change(Change::Member(member)))
    }

    fn revoke_member(&self, id: &str) -> Result<Draft> {
        self.human_for(id)?;
        let mut member = self.active_member(id)?;
        member.revoked_at = Some(self.now());
        let mut keys = self.store.identities()?;
        keys.retain(|i| i.member_id == id && i.revoked_at.is_none());
        self.keep_an_admin(Some(&member), &[])?;
        let mut draft = Draft::new(ActivityKind::MemberRevoked, id, &member.name)
            .change(Change::Member(member));
        self.revoke_keys(id, keys, &mut draft)?;
        Ok(draft)
    }

    fn revoke_identity(&self, id: &str) -> Result<Draft> {
        let identity = self.active_identity(id)?;
        self.human_for(&identity.member_id)?;
        self.keep_an_admin(None, &[id])?;
        let member_id = identity.member_id.clone();
        let mut draft = Draft::new(ActivityKind::IdentityRevoked, id, &identity.label);
        self.revoke_keys(&member_id, vec![identity], &mut draft)?;
        Ok(draft)
    }

    /// Revokes keys of one member and releases what they were working on.
    fn revoke_keys(&self, member_id: &str, keys: Vec<Identity>, draft: &mut Draft) -> Result<()> {
        let ids: BTreeSet<Id> = keys.iter().map(|k| k.public.id.clone()).collect();
        for mut key in keys {
            key.revoked_at = Some(self.now());
            draft.changes.push(Change::Identity(key));
        }
        self.for_claims(member_id, &ids, draft, |claim| *claim = None)
    }

    /// Rewrites every active claim held through one of `keys`. Lapsed ones
    /// already mean nothing.
    fn for_claims(
        &self,
        member_id: &str,
        keys: &BTreeSet<Id>,
        draft: &mut Draft,
        edit: impl Fn(&mut Option<Claim>),
    ) -> Result<()> {
        let held =
            |claim: Option<&Claim>| claim.is_some_and(|c| keys.contains(&c.holder.identity_id));
        for mut task in self.store.tasks_claimed_by(member_id)? {
            if held(task.active_claim(self.now())) {
                edit(&mut task.claim);
                settle(&mut task, self.now());
                task.updated_at = self.now();
                draft.changes.push(Change::Task(task));
            }
        }
        for mut review in self.store.reviews_claimed_by(member_id)? {
            if held(review.active_claim(self.now())) {
                edit(&mut review.claim);
                draft.changes.push(Change::Review(review));
            }
        }
        Ok(())
    }

    /// Fails if no active admin with a usable device would remain.
    fn keep_an_admin(&self, updated: Option<&Member>, revoked: &[&str]) -> Result<()> {
        let mut members: BTreeMap<Id, Member> = self
            .store
            .members()?
            .into_iter()
            .map(|m| (m.id.clone(), m))
            .collect();
        if let Some(m) = updated {
            members.insert(m.id.clone(), m.clone());
        }
        let remains = self.store.identities()?.iter().any(|i| {
            i.kind == ActorKind::Human
                && i.is_active(self.now())
                && !revoked.contains(&i.public.id.as_str())
                && members
                    .get(&i.member_id)
                    .is_some_and(|m| m.role == Role::Admin && m.revoked_at.is_none())
        });
        if remains {
            Ok(())
        } else {
            Err(DomainError::conflict(
                "the workspace needs an administrator with a device",
            ))
        }
    }

    fn check_expiry(&self, expires_at: Option<Millis>) -> Result<()> {
        if expires_at.is_some_and(|at| at <= self.now()) {
            return Err(DomainError::invalid("expiry must be in the future"));
        }
        Ok(())
    }

    fn unused_key(&self, identity: &PublicIdentity) -> Result<()> {
        check_public(identity)?;
        match self.store.identity(&identity.id)? {
            Some(_) => Err(DomainError::new(
                ErrorCode::AlreadyMember,
                "key is or was already registered",
            )),
            None => Ok(()),
        }
    }

    /// `capabilities` is `None` for a device and `Some` for an agent.
    fn authorize_key(
        &self,
        member_id: Id,
        public: PublicIdentity,
        label: &str,
        capabilities: Option<BTreeSet<Capability>>,
        expires_at: Option<Millis>,
    ) -> Result<Draft> {
        self.active_member(&member_id)?;
        check_people_limits(self.store, false)?;
        self.unused_key(&public)?;
        let mut keys = self.store.identities()?;
        keys.retain(|i| i.member_id == member_id && i.revoked_at.is_none());
        limit(
            keys.len() < limits::KEYS_PER_MEMBER,
            "devices and agents of this member; revoke one first",
        )?;
        self.check_expiry(expires_at)?;
        let kind = if capabilities.is_some() {
            ActorKind::Agent
        } else {
            ActorKind::Human
        };
        let identity = Identity {
            public,
            member_id,
            kind,
            label: line("label", label, limits::NAME_MAX)?,
            capabilities: capabilities.unwrap_or_default(),
            authorized_by: self.actor().identity_id.clone(),
            created_at: self.now(),
            expires_at,
            revoked_at: None,
        };
        Ok(Draft::new(
            ActivityKind::IdentityAuthorized,
            &identity.public.id,
            &identity.label,
        )
        .change(Change::Identity(identity)))
    }

    fn update_agent(
        &self,
        id: &str,
        label: &str,
        capabilities: BTreeSet<Capability>,
        expires_at: Option<Millis>,
    ) -> Result<Draft> {
        let mut identity = self.active_identity(id)?;
        self.human_for(&identity.member_id)?;
        if identity.kind != ActorKind::Agent {
            return Err(DomainError::invalid("not an agent"));
        }
        self.check_expiry(expires_at)?;
        identity.label = line("label", label, limits::NAME_MAX)?;
        identity.capabilities = capabilities;
        identity.expires_at = expires_at;
        Ok(
            Draft::new(ActivityKind::IdentityUpdated, id, &identity.label)
                .change(Change::Identity(identity)),
        )
    }

    fn replace_key(&self, id: &str, replacement: PublicIdentity) -> Result<Draft> {
        let mut old = self.active_identity(id)?;
        self.human_for(&old.member_id)?;
        // Keep the old fingerprint as a tombstone. Rotation does not give anyone
        // another device and must still work when new registrations are full.
        self.unused_key(&replacement)?;
        let new = Identity {
            public: replacement,
            authorized_by: self.actor().identity_id.clone(),
            created_at: self.now(),
            ..old.clone()
        };
        old.revoked_at = Some(self.now());
        let mut draft = Draft::new(ActivityKind::IdentityUpdated, &new.public.id, &new.label);
        let holder = new.actor();
        let member_id = new.member_id.clone();
        draft.changes = vec![Change::Identity(old), Change::Identity(new)];
        self.for_claims(&member_id, &[id.to_owned()].into(), &mut draft, |claim| {
            if let Some(claim) = claim {
                claim.holder = holder.clone();
            }
        })?;
        Ok(draft)
    }

    // ------------------------------------------------------------ projects

    fn create_project(&self, name: &str, description: String) -> Result<Draft> {
        self.human()?;
        limit(
            self.store.projects()?.len() < limits::PROJECTS_MAX,
            "projects",
        )?;
        let project = Project {
            id: self.fresh(self.store.project(&self.op.op_id)?)?,
            name: line("project name", name, limits::NAME_MAX)?,
            description: text("description", description, limits::DESCRIPTION_MAX)?,
            created_by: self.actor().clone(),
            created_at: self.now(),
            updated_at: self.now(),
            archived_at: None,
        };
        Ok(Self::project_draft(ActivityKind::ProjectCreated, project))
    }

    fn update_project(
        &self,
        id: &str,
        name: Option<String>,
        description: Option<String>,
        archived: Option<bool>,
    ) -> Result<Draft> {
        self.human()?;
        let mut project = self
            .store
            .project(id)?
            .ok_or_else(|| DomainError::not_found("project"))?;
        self.allow(
            self.is_mine(&project.created_by),
            "only the project creator can edit it",
        )?;
        if let Some(name) = name {
            project.name = line("project name", &name, limits::NAME_MAX)?;
        }
        if let Some(description) = description {
            project.description = text("description", description, limits::DESCRIPTION_MAX)?;
        }
        if let Some(archived) = archived {
            project.archived_at = archived.then(|| project.archived_at.unwrap_or(self.now()));
        }
        project.updated_at = self.now();
        Ok(Self::project_draft(ActivityKind::ProjectUpdated, project))
    }

    fn project_draft(kind: ActivityKind, project: Project) -> Draft {
        let mut draft = Draft::new(kind, &project.id, &project.name);
        draft.project_id = Some(project.id.clone());
        draft.change(Change::Project(project))
    }

    // ------------------------------------------------------------ tasks

    fn create_task(
        &self,
        title: &str,
        body: String,
        project_id: Option<Id>,
        priority: Priority,
        assignee: Option<Target>,
    ) -> Result<Draft> {
        self.can(Capability::Create)?;
        if let Some(id) = &project_id {
            self.check_project(id)?;
        }
        if let Some(target) = &assignee {
            self.check_target(target, Capability::Work)?;
        }
        let last = self.store.max_task_number()?;
        limit(last < limits::TASKS_MAX, "tasks")?;
        let assigned = assignee.is_some();
        let task = Task {
            id: self.fresh(self.store.task(&self.op.op_id)?)?,
            number: last + 1,
            project_id,
            title: line("title", title, limits::TITLE_MAX)?,
            body: text("body", body, limits::TEXT_MAX)?,
            priority,
            status: TaskStatus::Open,
            creator: self.actor().clone(),
            assignee,
            assigned_by: assigned.then(|| self.actor().clone()),
            assigned_at: assigned.then_some(self.now()),
            claim: None,
            worker: None,
            latest_version: 0,
            submitted_at: None,
            blocking_questions: 0,
            question_count: 0,
            comment_count: 0,
            created_at: self.now(),
            updated_at: self.now(),
            closed_by: None,
            closed_at: None,
            resolution: None,
            work_type: None,
        };
        Ok(Draft::of_task(ActivityKind::TaskCreated, task))
    }

    fn editable_task(&self, id: &str) -> Result<Task> {
        self.can(Capability::Create)?;
        let task = self.open_task(id)?;
        let assigned = task
            .assignee
            .as_ref()
            .is_some_and(|a| a.includes(self.actor()));
        self.allow(
            assigned || self.is_mine(&task.creator),
            "only the creator, assignee or an admin can edit a task",
        )?;
        Ok(task)
    }

    fn assign_task(&self, id: &str, assignee: Option<Target>) -> Result<Draft> {
        self.can(Capability::Create)?;
        let mut task = self.open_task(id)?;
        let allowed = match (&task.assignee, &assignee) {
            (Some(current), _) => current.includes(self.actor()),
            (None, Some(new)) => new.includes(self.actor()),
            (None, None) => false,
        };
        self.allow(
            allowed || self.is_mine(&task.creator),
            "only the creator, current assignee or an admin can assign this task",
        )?;
        if let Some(target) = &assignee {
            self.check_target(target, Capability::Work)?;
            if task
                .claim
                .as_ref()
                .is_some_and(|c| !target.includes(&c.holder))
            {
                release(&mut task);
            }
        }
        task.assigned_by = assignee.is_some().then(|| self.actor().clone());
        task.assigned_at = assignee.is_some().then_some(self.now());
        task.assignee = assignee;
        Ok(Draft::of_task(ActivityKind::TaskAssigned, task))
    }

    fn check_assignee(&self, task: &Task) -> Result<()> {
        if task
            .assignee
            .as_ref()
            .is_none_or(|a| a.includes(self.actor()))
        {
            Ok(())
        } else {
            Err(DomainError::forbidden("task is assigned to someone else"))
        }
    }

    fn claim_task(&self, id: &str, lease_ms: Option<i64>) -> Result<Draft> {
        self.can(Capability::Work)?;
        let mut task = self.open_task(id)?;
        if let Some(claim) = &task.claim {
            return Err(already_claimed(claim));
        }
        self.check_assignee(&task)?;
        let dropped = self.make_room(&task.id)?;
        task.claim = Some(self.new_claim(lease_ms)?);
        // Submitted work stays in review, by its submitter, until the next
        // revision: letting go of the claim must not lose that.
        if task.status != TaskStatus::InReview {
            task.worker = Some(self.actor().clone());
            task.status = TaskStatus::InProgress;
        }
        let mut draft = Draft::of_task(ActivityKind::TaskClaimed, task);
        draft.changes.extend(dropped);
        Ok(draft)
    }

    fn complete_task(&self, id: &str, note: Option<String>, force: bool) -> Result<Draft> {
        self.can(Capability::Work)?;
        let task = self.open_task(id)?;
        self.allow(
            self.participates(&task),
            "only participants can complete a task",
        )?;
        if force {
            let creator = task.creator.member_id == self.actor().member_id;
            self.human()?;
            self.allow(creator, "only the creator or an admin can force completion")?;
        } else {
            self.holds(task.claim.as_ref(), None)?;
            if task.is_blocked() {
                return Err(DomainError::new(
                    ErrorCode::Blocked,
                    "blocking questions are open",
                ));
            }
            let unresolved = self.store.reviews_for_task(id)?.iter().any(|r| {
                let changes = r
                    .outcome
                    .as_ref()
                    .is_some_and(|o| o.verdict == Verdict::ChangesRequested);
                r.submission_version == task.latest_version
                    && (r.status == ReviewStatus::Pending || changes)
            });
            if unresolved {
                return Err(DomainError::new(
                    ErrorCode::ReviewsPending,
                    "the latest revision has unresolved reviews",
                ));
            }
        }
        self.close(task, TaskStatus::Done, note)
    }

    fn close(&self, mut task: Task, status: TaskStatus, note: Option<String>) -> Result<Draft> {
        task.claim = None;
        task.status = status;
        task.closed_by = Some(self.actor().clone());
        task.closed_at = Some(self.now());
        task.resolution = note
            .map(|n| text("note", n, limits::TEXT_MAX))
            .transpose()?;
        let kind = match status {
            TaskStatus::Done => ActivityKind::TaskCompleted,
            _ => ActivityKind::TaskCancelled,
        };
        Ok(Draft::of_task(kind, task))
    }

    // ------------------------------------------------------------ submissions

    fn submit_work(
        &self,
        task_id: &str,
        claim_id: Option<Id>,
        title: &str,
        body: String,
        reviewers: Vec<Option<Target>>,
    ) -> Result<Draft> {
        self.can(Capability::Work)?;
        let mut task = self.open_task(task_id)?;
        if !self.holds(task.claim.as_ref(), claim_id.as_deref())? {
            self.check_assignee(&task)?;
        }
        limit(
            task.latest_version < limits::SUBMISSIONS_PER_TASK,
            "submissions for this task",
        )?;
        let body = required("submission", body, limits::SUBMISSION_BODY_MAX)?;
        let title = if title.trim().is_empty() {
            &task.title
        } else {
            title
        };
        let submission = Submission {
            id: self.fresh(self.store.submission(&self.op.op_id)?)?,
            task_id: task.id.clone(),
            version: task.latest_version + 1,
            author: self.actor().clone(),
            title: line("title", title, limits::TITLE_MAX)?,
            body_bytes: body.len() as u32,
            created_at: self.now(),
        };
        let reviews = self.new_reviews(&submission, reviewers, String::new())?;
        task.latest_version = submission.version;
        task.submitted_at = Some(self.now());
        task.worker = Some(self.actor().clone());
        task.claim = None;
        task.status = TaskStatus::InReview;

        let mut draft = Draft::on_task(ActivityKind::WorkSubmitted, &submission.id, &task)
            .change(Change::Task(task));
        draft.bodies.push(SubmissionBody {
            submission_id: submission.id.clone(),
            markdown: body,
        });
        draft.changes.push(Change::Submission(submission));
        draft.changes.extend(reviews);
        Ok(draft)
    }

    // ------------------------------------------------------------ reviews

    fn new_reviews(
        &self,
        submission: &Submission,
        reviewers: Vec<Option<Target>>,
        instructions: String,
    ) -> Result<Vec<Change>> {
        if reviewers.is_empty() {
            return Ok(vec![]);
        }
        limit(
            reviewers.len() <= limits::REVIEWERS_PER_REQUEST,
            "reviewers",
        )?;
        let existing = self.store.reviews_for_task(&submission.task_id)?;
        limit(
            existing.len() + reviewers.len() <= limits::REVIEWS_PER_TASK,
            "reviews on this task",
        )?;
        let instructions = text("instructions", instructions, limits::TEXT_MAX)?;
        self.check_slots(submission, &existing, &reviewers)?;
        let mut changes = Vec::with_capacity(reviewers.len());
        for (index, reviewer) in reviewers.into_iter().enumerate() {
            // A restored review can have this ID: its op is not in the log.
            let id = format!("{}-{index}", self.op.op_id);
            self.fresh(self.store.review(&id)?)?;
            changes.push(Change::Review(Review {
                id,
                task_id: submission.task_id.clone(),
                submission_id: submission.id.clone(),
                submission_version: submission.version,
                author: submission.author.clone(),
                requested_by: self.actor().clone(),
                reviewer,
                instructions: instructions.clone(),
                status: ReviewStatus::Pending,
                claim: None,
                outcome: None,
                created_at: self.now(),
            }));
        }
        Ok(changes)
    }

    /// Every named slot needs a reviewer of its own: somebody it names who may
    /// review, is not the author, and does not review this revision already or
    /// have to fill another named slot. Open slots (`None`) are for anyone.
    fn check_slots(
        &self,
        submission: &Submission,
        existing: &[Review],
        reviewers: &[Option<Target>],
    ) -> Result<()> {
        let requested: Vec<&Target> = reviewers.iter().flatten().collect();
        if requested.is_empty() {
            return Ok(());
        }
        let author = &submission.author;
        // Principals that cannot fill a requested slot, and slots nobody took.
        let mut busy = BTreeSet::from([author.principal_id().to_owned()]);
        let mut named = HashSet::new();
        let mut waiting: Vec<&Target> = vec![];
        for review in existing {
            if review.submission_id != submission.id {
                continue;
            }
            let holder = review.active_claim(self.now()).map(|c| &c.holder);
            let reviewer = review.outcome.as_ref().map(|o| &o.reviewer).or(holder);
            busy.extend(reviewer.map(|a| a.principal_id().to_owned()));
            if review.status == ReviewStatus::Pending
                && let Some(target) = &review.reviewer
            {
                named.insert(target);
                if holder.is_none() {
                    waiting.push(target);
                }
            }
        }
        for target in &requested {
            self.check_target(target, Capability::Review)?;
            if !named.insert(target) {
                return Err(DomainError::conflict(
                    "a review of this revision is already requested from this reviewer",
                ));
            }
        }

        let unavailable = |target: &Target| {
            if *target == author.as_target() {
                DomainError::invalid("authors cannot review their own work")
            } else {
                DomainError::conflict(
                    "nobody can fill this review slot: the reviewer wrote this revision, \
                     already reviews it, or lacks the review capability",
                )
            }
        };
        let identities = self.store.identities()?;
        let may_review = |i: &Identity| {
            i.is_active(self.now())
                && (i.kind == ActorKind::Human || i.capabilities.contains(&Capability::Review))
        };
        // One agent or device can only fill its own slot, so those go first.
        let pinned = |target: &Target| {
            let id = target.identity_id.as_ref()?;
            identities.iter().find(|i| i.public.id == *id)
        };
        for identity in waiting.iter().filter_map(|t| pinned(t)) {
            busy.insert(identity.actor().principal_id().to_owned());
        }
        for target in &requested {
            if let Some(identity) = pinned(target)
                && !(may_review(identity)
                    && busy.insert(identity.actor().principal_id().to_owned()))
            {
                return Err(unavailable(target));
            }
        }
        // Then a member's slot takes any of their other principals. A waiting
        // one is only checked if this request could have used up its reviewer.
        let affected = |t: &&&Target| requested.iter().any(|r| r.member_id == t.member_id);
        for target in requested.iter().chain(waiting.iter().filter(affected)) {
            let free = |i: &Identity| {
                i.member_id == target.member_id
                    && may_review(i)
                    && !busy.contains(i.actor().principal_id())
            };
            if target.identity_id.is_none() && !identities.iter().any(free) {
                return Err(unavailable(target));
            }
        }
        Ok(())
    }

    fn load_review(&self, id: &str) -> Result<(Review, Task)> {
        let review = self
            .store
            .review(id)?
            .ok_or_else(|| DomainError::not_found("review"))?;
        if review.status != ReviewStatus::Pending {
            return Err(DomainError::conflict("review is already finished"));
        }
        let task = self.task(&review.task_id)?;
        Ok((review, task))
    }

    /// For reviewer actions: needs the capability and an open task.
    fn pending_review(&self, id: &str) -> Result<(Review, Task)> {
        self.can(Capability::Review)?;
        let (review, task) = self.load_review(id)?;
        closed(&task)?;
        Ok((review, task))
    }

    /// Whether the caller may take this unclaimed review.
    fn check_reviewer(&self, review: &Review, task: &Task) -> Result<()> {
        if self.is_me(&review.author) {
            return Err(DomainError::forbidden(
                "authors cannot review their own work",
            ));
        }
        if review
            .reviewer
            .as_ref()
            .is_some_and(|t| !t.includes(self.actor()))
        {
            return Err(DomainError::forbidden(
                "review is requested from someone else",
            ));
        }
        if review.submission_version != task.latest_version {
            return Err(DomainError::conflict("submission has a newer revision"));
        }
        let slots = self.store.reviews_for_task(&task.id)?;
        if review.reviewer.is_none()
            && slots.iter().any(|other| {
                other.submission_id == review.submission_id
                    && other.waiting_for(self.actor(), self.now())
            })
        {
            return Err(DomainError::conflict(
                "take the review assigned to you on this revision first",
            ));
        }
        let engaged = slots.iter().any(|other| {
            let holder = other.active_claim(self.now()).map(|c| &c.holder);
            let reviewer = other.outcome.as_ref().map(|o| &o.reviewer);
            other.id != review.id
                && other.submission_id == review.submission_id
                && (holder.is_some_and(|a| self.is_me(a))
                    || reviewer.is_some_and(|a| self.is_me(a)))
        });
        if engaged {
            return Err(DomainError::conflict("you already review this revision"));
        }
        Ok(())
    }

    fn submit_review(
        &self,
        id: &str,
        claim_id: Option<Id>,
        verdict: Verdict,
        body: String,
    ) -> Result<Draft> {
        let (mut review, mut task) = self.pending_review(id)?;
        if !self.holds(review.active_claim(self.now()), claim_id.as_deref())? {
            self.check_reviewer(&review, &task)?;
        }
        let body = match verdict {
            Verdict::Approved => text("review", body, limits::REVIEW_BODY_MAX)?,
            _ => required("review", body, limits::REVIEW_BODY_MAX)?,
        };
        review.claim = None;
        review.status = ReviewStatus::Completed;
        review.outcome = Some(ReviewOutcome {
            reviewer: self.actor().clone(),
            verdict,
            body,
            at: self.now(),
        });
        let mut draft = Draft::on_task(ActivityKind::ReviewSubmitted, &review.id, &task);
        if verdict == Verdict::ChangesRequested
            && review.submission_version == task.latest_version
            && task.status == TaskStatus::InReview
        {
            task.status = match task.claim {
                Some(_) => TaskStatus::InProgress,
                None => TaskStatus::Open,
            };
            draft.changes.push(Change::Task(task));
        }
        draft.changes.push(Change::Review(review));
        Ok(draft)
    }

    // ------------------------------------------------------------ discussion

    fn ask(
        &self,
        task_id: &str,
        submission_id: Option<Id>,
        target: Option<Target>,
        blocking: bool,
        body: String,
    ) -> Result<Draft> {
        self.can(Capability::Discuss)?;
        let mut task = self.task(task_id)?;
        limit(
            task.question_count < limits::QUESTIONS_PER_TASK,
            "questions on this task",
        )?;
        if let Some(id) = &submission_id
            && self
                .store
                .submission(id)?
                .is_none_or(|s| s.task_id != task.id)
        {
            return Err(DomainError::not_found("submission"));
        }
        if blocking {
            closed(&task)?;
            let reviewing = self.store.reviews_for_task(&task.id)?.iter().any(|r| {
                r.active_claim(self.now())
                    .is_some_and(|c| self.is_me(&c.holder))
                    || r.outcome.as_ref().is_some_and(|o| self.is_me(&o.reviewer))
                    || r.reviewer
                        .as_ref()
                        .is_some_and(|t| t.includes(self.actor()))
            });
            self.allow(
                reviewing || self.participates(&task),
                "only participants can block a task",
            )?;
            task.blocking_questions += 1;
        }
        let target = match target {
            Some(target) => {
                self.check_target(&target, Capability::Discuss)?;
                if target.identity_id.as_deref() == Some(self.actor().principal_id()) {
                    return Err(DomainError::invalid("cannot ask yourself"));
                }
                Some(target)
            }
            // The creator knows the intent; if they ask, the assignee does.
            // Skip defaults who left: nobody could answer.
            None => [Some(task.creator.as_target()), task.assignee.clone()]
                .into_iter()
                .flatten()
                .find(|t| {
                    let addressee = t.identity_id.as_ref().unwrap_or(&t.member_id);
                    addressee != self.actor().principal_id()
                        && self.check_target(t, Capability::Discuss).is_ok()
                }),
        };
        task.question_count += 1;
        let question = Question {
            id: self.fresh(self.store.question(&self.op.op_id)?)?,
            task_id: task.id.clone(),
            submission_id,
            asker: self.actor().clone(),
            target,
            blocking,
            body: required("question", body, limits::TEXT_MAX)?,
            status: QuestionStatus::Open,
            answer: None,
            created_at: self.now(),
        };
        Ok(
            Draft::on_task(ActivityKind::QuestionAsked, &question.id, &task)
                .change(Change::Task(task))
                .change(Change::Question(question)),
        )
    }

    fn open_question(&self, id: &str) -> Result<(Question, Task)> {
        self.can(Capability::Discuss)?;
        let question = self
            .store
            .question(id)?
            .ok_or_else(|| DomainError::not_found("question"))?;
        if question.status != QuestionStatus::Open {
            return Err(DomainError::conflict("question is already resolved"));
        }
        let task = self.task(&question.task_id)?;
        Ok((question, task))
    }

    fn ack_inbox(&self, item_ids: Vec<String>) -> Result<Draft> {
        limit(item_ids.len() <= limits::ACKS_PER_COMMAND, "items")?;
        let principal = self.actor().principal_id();
        let mut draft = Draft::new(ActivityKind::InboxAcked, principal, "");
        for item_id in item_ids.into_iter().collect::<BTreeSet<_>>() {
            // Items can vanish while the ack is in flight; skip those.
            if inbox_item(self.store, self.actor(), &item_id, self.now())?.is_some() {
                draft.changes.push(Change::InboxAck(InboxAck {
                    principal_id: principal.to_owned(),
                    item_id,
                    acked_at: self.now(),
                }));
            }
        }
        if draft.changes.is_empty() {
            return Err(DomainError::not_found("inbox item"));
        }
        Ok(draft)
    }

    // ------------------------------------------------------------ recovery

    /// Imports records, checking shape and references. Records arrive parents
    /// first, within one command or across several. Insert-only: a record that
    /// already exists is skipped if identical, else a conflict. Claims are
    /// dropped: the leases were granted by another workspace.
    fn restore(
        &self,
        workspace: &Workspace,
        mut changes: Vec<Change>,
        mut bodies: Vec<SubmissionBody>,
    ) -> Result<Draft> {
        self.admin()?;
        limit(
            changes.len() <= limits::RESTORE_RECORDS,
            "records in one restore",
        )?;
        changes.retain(|change| match change {
            // Old invitations and workspace metadata do not carry over, and an
            // import must not change who is performing it.
            Change::Workspace(_) | Change::Invite(_) => false,
            Change::Member(m) => m.id != self.actor().member_id,
            Change::Identity(i) => i.public.id != self.actor().identity_id,
            _ => true,
        });
        for change in &mut changes {
            match change {
                Change::Task(task) => release(task),
                Change::Review(review) => review.claim = None,
                Change::Strategy(r) => **r = crate::strategy::restored((**r).clone())?,
                Change::Intel(r) => **r = crate::intel::restored((**r).clone())?,
                _ => {}
            }
        }
        changes.sort_by_key(Change::rank);

        // Every submission arrives together with exactly its own body.
        let mut expected: BTreeMap<&str, u32> = BTreeMap::new();
        for change in &changes {
            if let Change::Submission(s) = change {
                expected.insert(&s.id, s.body_bytes);
            }
        }
        let complete = bodies.len() == expected.len()
            && bodies.iter().all(|b| {
                b.markdown.len() <= limits::SUBMISSION_BODY_MAX
                    && !b.markdown.contains('\0')
                    && expected.remove(b.submission_id.as_str()) == Some(b.markdown.len() as u32)
            });
        if !complete {
            return Err(DomainError::invalid("submissions and bodies do not match"));
        }

        // Accepted so far, layered over the store.
        let mut batch = State::default();
        let strategic = changes.iter().any(|c| matches!(c, Change::Strategy(_)));
        if strategic {
            batch.strategy = self.store.strategy()?;
        }
        if changes.iter().any(|c| matches!(c, Change::Intel(_))) {
            batch.intel = self.store.intel()?;
        }
        let mut accepted = Vec::with_capacity(changes.len());
        for change in changes {
            if self.restorable(&batch, &change)? {
                batch.put(change.clone());
                accepted.push(change);
            }
        }
        if strategic {
            let data = serde_json::to_vec(&batch.strategy)
                .map_err(|_| DomainError::invalid("malformed strategy records"))?;
            limit(
                data.len() <= crate::strategy::bounds::BOARD,
                "strategy records",
            )?;
        }
        bodies.retain(|b| batch.submissions.contains_key(&b.submission_id));
        if !batch.identities.is_empty() {
            // The admin's present key may be new, so it does not count: a member
            // at the limit must stay restorable.
            let mut keys: BTreeMap<&Id, usize> = BTreeMap::new();
            let stored = self.store.identities()?;
            for i in stored.iter().chain(batch.identities.values()) {
                if i.revoked_at.is_none() && i.public.id != self.actor().identity_id {
                    *keys.entry(&i.member_id).or_default() += 1;
                }
            }
            limit(
                keys.values().all(|n| *n <= limits::KEYS_PER_MEMBER),
                "devices and agents of one member",
            )?;
        }

        let mut draft = Draft::new(
            ActivityKind::WorkspaceRestored,
            &workspace.id,
            &workspace.name,
        );
        draft.changes = accepted;
        draft.bodies = bodies;
        Ok(draft)
    }

    /// `false`: an identical record is already stored.
    fn restorable(&self, batch: &State, change: &Change) -> Result<bool> {
        fn fresh<T: PartialEq>(stored: Option<&T>, incoming: &T) -> Result<bool> {
            match stored {
                Some(r) if r != incoming => {
                    Err(DomainError::conflict("conflicting restored record"))
                }
                Some(_) => Ok(false),
                None => Ok(true),
            }
        }
        let missing = |what: &str| DomainError::invalid(format!("restored {what} is missing"));
        // Finds a record in this batch, then in the store.
        macro_rules! find {
            ($lookup:ident($($arg:expr),+)) => {
                match Store::$lookup(batch, $($arg),+)? {
                    Some(record) => Some(record),
                    None => self.store.$lookup($($arg),+)?,
                }
            };
        }
        macro_rules! new {
            ($lookup:ident, $id:expr, $record:expr) => {
                match find!($lookup($id)) {
                    None => true,
                    Some(existing) if existing == *$record => false,
                    Some(_) => {
                        return Err(DomainError::conflict(format!(
                            "a different {} already has ID {}",
                            stringify!($lookup),
                            $id
                        )));
                    }
                }
            };
        }
        let task_of = |id: &str| -> Result<Task> {
            let task = find!(task(id));
            task.ok_or_else(|| missing("task"))
        };
        let (id, new) = match change {
            // Filtered out by the caller.
            // Restoring a backup must never enable a runner, import a live
            // credential binding or forge permission to execute.
            Change::Workspace(_) | Change::Invite(_) | Change::Ops(_) => return Ok(false),
            Change::Strategy(record) => {
                use crate::strategy::Record;
                let board = &batch.strategy;
                return match &**record {
                    Record::Objective(r) => fresh(board.objectives.get(&r.id), r),
                    Record::Plan(r) => fresh(board.plans.get(&r.task_id), r),
                    Record::Discovery(r) => fresh(board.discoveries.get(&r.id), r),
                    Record::Decision(r) => fresh(board.decisions.get(&r.id), r),
                    Record::Investigation(r) => fresh(board.investigations.get(&r.id), r),
                };
            }
            Change::Intel(record) => {
                use crate::intel::Record;
                let board = &batch.intel;
                return match &**record {
                    Record::PullRequest(r) => fresh(board.pull_requests.get(&r.slot), r),
                    Record::Briefing(r) => fresh(board.briefings.get(&r.slot), r),
                };
            }
            Change::Member(m) => {
                if !is_valid_member_id(&m.id) {
                    return Err(DomainError::invalid("invalid member ID"));
                }
                line("name", &m.name, limits::NAME_MAX)?;
                (&m.id, new!(member, &m.id, m))
            }
            Change::Identity(i) => {
                check_public(&i.public)?;
                line("label", &i.label, limits::NAME_MAX)?;
                check_ids([], Some(&Target::member(&i.authorized_by)))?;
                find!(member(&i.member_id)).ok_or_else(|| missing("member"))?;
                (&i.public.id, new!(identity, &i.public.id, i))
            }
            Change::Project(p) => {
                line("project name", &p.name, limits::NAME_MAX)?;
                check_ids([&p.created_by], None)?;
                text(
                    "description",
                    p.description.clone(),
                    limits::DESCRIPTION_MAX,
                )?;
                (&p.id, new!(project, &p.id, p))
            }
            Change::Task(t) => {
                line("title", &t.title, limits::TITLE_MAX)?;
                text("body", t.body.clone(), limits::TEXT_MAX)?;
                if let Some(note) = &t.resolution {
                    text("note", note.clone(), limits::TEXT_MAX)?;
                    if !t.status.is_closed() {
                        return Err(DomainError::invalid("only closed tasks have a note"));
                    }
                }
                crate::ops::check_work_type(t.work_type.as_ref())?;
                let others = [&t.assigned_by, &t.worker, &t.closed_by];
                check_ids(
                    others.into_iter().flatten().chain([&t.creator]),
                    t.assignee.as_ref(),
                )?;
                if !(1..=limits::TASKS_MAX).contains(&t.number) {
                    return Err(DomainError::invalid("task number out of range"));
                }
                if let Some(p) = &t.project_id {
                    find!(project(p)).ok_or_else(|| missing("project"))?;
                }
                (&t.id, new!(task, &t.id, t))
            }
            Change::Submission(s) => {
                line("title", &s.title, limits::TITLE_MAX)?;
                check_ids([&s.author], None)?;
                // Later revisions continue from `latest_version`, so nothing
                // restored may lie beyond it.
                if !(1..=task_of(&s.task_id)?.latest_version).contains(&s.version) {
                    return Err(DomainError::invalid("revision number out of range"));
                }
                let same = find!(submission_version(&s.task_id, s.version));
                if same.is_some_and(|other| other.id != s.id) {
                    return Err(DomainError::conflict("task already has this revision"));
                }
                (&s.id, new!(submission, &s.id, s))
            }
            Change::Review(r) => {
                task_of(&r.task_id)?;
                let s = find!(submission(&r.submission_id)).ok_or_else(|| missing("submission"))?;
                if (&s.task_id, s.version, &s.author)
                    != (&r.task_id, r.submission_version, &r.author)
                {
                    return Err(DomainError::invalid("review does not match its submission"));
                }
                text("instructions", r.instructions.clone(), limits::TEXT_MAX)?;
                if let Some(o) = &r.outcome {
                    text("review", o.body.clone(), limits::REVIEW_BODY_MAX)?;
                }
                if (r.status == ReviewStatus::Completed) != r.outcome.is_some() {
                    return Err(DomainError::invalid("review status and outcome differ"));
                }
                let reviewer = r.outcome.as_ref().map(|o| &o.reviewer);
                check_ids(
                    [&r.author, &r.requested_by].into_iter().chain(reviewer),
                    r.reviewer.as_ref(),
                )?;
                (&r.id, new!(review, &r.id, r))
            }
            Change::Question(q) => {
                task_of(&q.task_id)?;
                required("question", q.body.clone(), limits::TEXT_MAX)?;
                if let Some(id) = &q.submission_id
                    && find!(submission(id)).is_none_or(|s| s.task_id != q.task_id)
                {
                    return Err(DomainError::invalid("question does not match its revision"));
                }
                if (q.status == QuestionStatus::Answered) != q.answer.is_some() {
                    return Err(DomainError::invalid("question status and answer differ"));
                }
                if let Some(answer) = &q.answer {
                    required("answer", answer.body.clone(), limits::TEXT_MAX)?;
                }
                check_ids(
                    [&q.asker]
                        .into_iter()
                        .chain(q.answer.as_ref().map(|a| &a.by)),
                    q.target.as_ref(),
                )?;
                (&q.id, new!(question, &q.id, q))
            }
            Change::Comment(c) => {
                task_of(&c.task_id)?;
                if let Some(file) = &c.attachment {
                    file.validate()?;
                }
                required("comment", c.body.clone(), limits::TEXT_MAX)?;
                check_ids([&c.author], None)?;
                (&c.id, new!(comment, &c.id, c))
            }
            Change::InboxAck(a) => {
                line("item ID", &a.item_id, limits::ENDPOINT_MAX)?;
                (&a.principal_id, true)
            }
        };
        if !is_valid_id(id) {
            return Err(DomainError::invalid("malformed restored ID"));
        }
        Ok(new)
    }
}
