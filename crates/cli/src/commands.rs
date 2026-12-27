//! What each command does.

use crate::args::*;
use crate::output::{Code, Error, Out, Result, json_line, line, print, quote, text};
use crate::session::{Ctx, Place, Session, choose, keys, unexpected};
use crate::{input, launch, render, update};
use serde_json::{Value, json};
use std::collections::{BTreeMap, btree_map::Entry};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use war_client::{Ack, Destination, Endpoint, Mode, Start, Status, Update, doctor, new_id};
use war_core::*;
use war_identity::{
    InvitationLink, PrivateIdentity, ProfileName, decode_identity, decode_invitation,
    encode_identity, encode_invitation,
};
use war_protocol::{Query, QueryResult};

mod enrollment;
mod inbox;
pub(crate) mod intel;
pub(crate) mod ops;
pub(crate) mod runtime;
pub(crate) mod strategy;
mod wake;

/// Far above any real workspace, and still a limit.
const EXPORT_MAX: usize = 1 << 30;

pub fn run(cli: Cli) -> Result<()> {
    let json = cli.global.json;
    let out = match cli.command {
        None => {
            let app = launch::desktop()?;
            Out::new(json!({ "launched": app }), "")
        }
        Some(Cmd::Agent(AgentCmd::Guide)) => agent_guide(),
        // Blocking, and independent of any configuration, so that a broken setup can still be updated.
        Some(Cmd::Update {
            check,
            online: false,
        }) => updated(update::run(check).map_err(|e| Error::new(Code::Internal, e))?),
        Some(command) => {
            let ctx = Ctx::new(cli.global)?;
            return tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| Error::new(Code::Internal, e.to_string()))?
                .block_on(async {
                    match command {
                        Cmd::Watch(args) => watch(&ctx, args).await,
                        Cmd::Inbox {
                            wait: true,
                            all,
                            count,
                            limit,
                            ..
                        } => inbox::wait(&ctx, all, limit, count, None).await,
                        Cmd::Agent(AgentCmd::Wake(args)) => {
                            inbox::wait(&ctx, false, None, None, Some(args)).await
                        }
                        command => dispatch(&ctx, command).await?.print(json),
                    }
                });
        }
    };
    out.print(json)
}

async fn dispatch(ctx: &Ctx, command: Cmd) -> Result<Out> {
    match command {
        Cmd::Ops(cmd) => ops::run(ctx, cmd).await,
        Cmd::Strategy(cmd) => strategy::run(ctx, cmd).await,
        Cmd::Intel(cmd) => intel::run(ctx, cmd).await,
        Cmd::Init { agent } => init(ctx, agent),
        Cmd::Identity { action } => identity(ctx, action.unwrap_or(IdentityCmd::Show)).await,
        Cmd::Workspace(action) => workspace(ctx, action).await,
        Cmd::Invite(args) => invite(ctx, args).await,
        Cmd::Join(args) => join(ctx, args).await,
        Cmd::Member(action) => member(ctx, action).await,
        Cmd::Agent(action) => agent(ctx, action).await,
        Cmd::Doctor => diagnose(ctx).await,
        Cmd::Update { check, .. } => {
            let (client, _) = ctx.sign_in().await?;
            Ok(updated(update::online(&client, check).await?))
        }
        command => work(ctx, command).await,
    }
}

fn updated(data: Value) -> Out {
    let message = text(data["message"].as_str().unwrap_or_default()) + "\n";
    Out::new(data, message)
}

// ---------------------------------------------------------------- reading

async fn query(s: &Session, query: Query) -> Result<QueryResult> {
    Ok(s.client.query(query).await?)
}

/// Adds names and current lease state to contract records.
fn present(s: &Session, value: impl serde::Serialize) -> Value {
    let mut value = json!(value);
    render::settle(&mut value, s.now());
    s.people.annotate(&mut value);
    value
}

/// The same fields as a `war watch` event, plus `duplicate`.
fn event_json(event: &Event) -> Value {
    let mut value = json!(event.activity);
    value["changes"] = json!(event.changes);
    value
}

async fn change(ctx: &Ctx, s: &Session, command: Command) -> Result<Out> {
    let op_id = ctx.op_id();
    let ack = s.command(&op_id, command).await?;
    Ok(changed(s, &op_id, &ack))
}

fn changed(s: &Session, op_id: &str, ack: &Ack) -> Out {
    let a = &ack.event.activity;
    let task = ack.event.changes.iter().find_map(|c| match c {
        Change::Task(t) if a.task_id.as_ref() == Some(&t.id) => Some(t),
        _ => None,
    });
    let number = task.map_or(String::new(), |t| format!("#{} ", t.number));
    let mut human = format!(
        "{}: {number}{}\n  id {}\n",
        render::word(a.kind),
        line(&a.detail),
        line(&a.subject_id)
    );
    let claim = ack.event.changes.iter().find_map(|c| match c {
        Change::Task(t) if a.subject_id == t.id => t.claim.as_ref(),
        Change::Review(r) if a.subject_id == r.id => r.claim.as_ref(),
        _ => None,
    });
    if let Some(claim) = claim.filter(|c| c.holder.principal_id() == s.people.me.principal_id()) {
        human += &format!(
            "  your claim expires {}\n",
            render::when(claim.expires_at, s.now())
        );
    }
    if ack.duplicate {
        human += "  this operation had already been applied\n";
    }
    let mut data = present(s, event_json(&ack.event));
    data["duplicate"] = json!(ack.duplicate);
    Out {
        op_id: Some(op_id.to_owned()),
        ..Out::new(data, human)
    }
}

impl Body {
    fn read(&self, max: usize) -> Result<String> {
        let body = match (&self.text, &self.file) {
            (Some(text), _) if text != "-" => text.clone(),
            (_, Some(path)) => input::read(path, max)?.to_string(),
            _ => input::read(Path::new("-"), max)?.to_string(),
        };
        if body.trim().is_empty() {
            return Err(Error::usage("the text is empty"));
        }
        Ok(body)
    }
}

impl Description {
    fn read(self) -> Result<Option<String>> {
        match (self.body, self.file) {
            (Some(body), _) if body != "-" => Ok(Some(body)),
            (None, None) => Ok(None),
            (_, path) => {
                let path = path.unwrap_or_else(|| "-".into());
                Ok(Some(input::read(&path, limits::TEXT_MAX)?.to_string()))
            }
        }
    }
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn local_now() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, millis)
}

// ---------------------------------------------------------------- work

async fn work(ctx: &Ctx, command: Cmd) -> Result<Out> {
    // Input is read before connecting: a slow pipe must not hold a connection open, and a missing file
    // must not cost one.
    let command = match command {
        Cmd::Submit(args) => {
            let body = args.body.read(limits::SUBMISSION_BODY_MAX)?;
            return submit(ctx, args, body).await;
        }
        Cmd::Review(ReviewCmd::Submit {
            review,
            verdict,
            body,
            claim,
        }) => {
            let body = body.read(limits::REVIEW_BODY_MAX)?;
            return submit_review(ctx, review, verdict, body, claim).await;
        }
        Cmd::Create(args) => return create(ctx, args).await,
        Cmd::Edit(args) => return edit(ctx, args).await,
        Cmd::Ask(args) => {
            let body = args.body.read(limits::TEXT_MAX)?;
            let s = ctx.session().await?;
            let target = args.to.map(|who| s.people.resolve(&who)).transpose()?;
            let task_id = s.task_id(&args.task).await?;
            let (submission_id, blocking) = (args.submission, args.blocking);
            return change(
                ctx,
                &s,
                Command::AskQuestion {
                    task_id,
                    submission_id,
                    target,
                    blocking,
                    body,
                },
            )
            .await;
        }
        Cmd::Answer { question, body } => {
            let body = body.read(limits::TEXT_MAX)?;
            let s = ctx.session().await?;
            return change(
                ctx,
                &s,
                Command::AnswerQuestion {
                    question_id: question,
                    body,
                },
            )
            .await;
        }
        Cmd::Attach { task, file } => {
            let upload = war_client::files::File::read(&file)?;
            let s = ctx.session().await?;
            let detail = s.task(&task).await?;
            let id = ctx.op_id();
            let ack = s
                .client
                .attach_with_id(&id, &detail.task.id, &upload)
                .await
                .map_err(|e| Error {
                    op_id: Some(id.clone()),
                    ..e.into()
                })?;
            let mut out = changed(&s, &id, &ack);
            let url = s
                .place
                .link(Destination::Entry(detail.task.number, id.clone()));
            out.human = format!(
                "Attached {} to #{}\n  id {}\n  {}\n",
                line(&upload.metadata().name),
                detail.task.number,
                id,
                url
            );
            out.data["url"] = json!(url);
            out.data["file_id"] = json!(id);
            out.data["attachment"] = json!(upload.metadata());
            return Ok(out);
        }
        Cmd::Comment { task, body } => {
            let body = body.read(limits::TEXT_MAX)?;
            let s = ctx.session().await?;
            let task_id = s.task_id(&task).await?;
            return change(ctx, &s, Command::AddComment { task_id, body }).await;
        }
        command => command,
    };

    let s = ctx.session().await?;
    let now = s.now();
    let command = match command {
        Cmd::Inbox {
            action: Some(InboxCmd::Ack { items }),
            ..
        } => Command::AckInbox { item_ids: items },
        Cmd::Inbox {
            all,
            limit,
            after,
            action: None,
            ..
        } => {
            return inbox::show(&s, all, limit, after).await;
        }
        Cmd::Status => {
            let QueryResult::Status(summary) = query(&s, Query::Status).await? else {
                return Err(unexpected());
            };
            let human = render::status(&s.welcome.workspace, &summary);
            let mut data = json!(summary);
            data["workspace"] = json!(s.welcome.workspace);
            data["me"] = me(&s);
            return Ok(Out::new(data, human));
        }
        Cmd::Projects { action } => match action.unwrap_or(ProjectCmd::List { all: false }) {
            ProjectCmd::List { all } => {
                let result = query(
                    &s,
                    Query::Projects {
                        include_archived: all,
                    },
                )
                .await?;
                let QueryResult::Projects { projects } = result else {
                    return Err(unexpected());
                };
                let human = render::projects(&projects);
                return Ok(Out::new(
                    json!({ "projects": present(&s, projects) }),
                    human,
                ));
            }
            ProjectCmd::Create {
                project_name,
                description,
            } => Command::CreateProject {
                name: project_name,
                description,
            },
            ProjectCmd::Edit {
                project,
                name,
                description,
            } => Command::UpdateProject {
                project_id: s.project_id(&project).await?,
                name,
                description,
                archived: None,
            },
            ProjectCmd::Archive { project, undo } => Command::UpdateProject {
                project_id: s.project_id(&project).await?,
                name: None,
                description: None,
                archived: Some(!undo),
            },
        },
        Cmd::Download { file, output } => {
            let id = match s.place.destination(&file)? {
                Some(Destination::Entry(n, id)) => {
                    let detail = s.whole_task(&format!("#{n}")).await?;
                    if !detail
                        .comments
                        .iter()
                        .any(|c| c.id == id && c.attachment.is_some())
                    {
                        return Err(Error::usage("this entry does not contain an attachment"));
                    }
                    id
                }
                None => file,
                _ => return Err(Error::usage("expected an attachment ID or an entry link")),
            };
            let download = s.client.file(&id).await?;
            download.save(&output)?;
            return Ok(Out::new(
                json!({"file_id":id,"output":output,"attachment":download.metadata()}),
                format!(
                    "Saved {} bytes to {}\n",
                    download.metadata().bytes,
                    output.display()
                ),
            ));
        }
        Cmd::Tasks(args) => return tasks(&s, args).await,
        Cmd::Task { task } => return show_task(&s, &task).await,
        Cmd::Link {
            target,
            project,
            revision,
            entry,
        } => {
            let destination = if project {
                Destination::Project(s.project_id(&target).await?)
            } else {
                let original = s.place.destination(&target)?;
                let needs_history = revision.is_some()
                    || entry.is_some()
                    || matches!(
                        original,
                        Some(Destination::Revision(..) | Destination::Entry(..))
                    );
                let detail = if needs_history {
                    s.whole_task(&target).await?
                } else {
                    s.task(&target).await?
                };
                let number = detail.task.number;
                let destination = if let Some(version) = revision {
                    Destination::Revision(number, version)
                } else if let Some(id) = entry {
                    Destination::Entry(number, id)
                } else {
                    original.unwrap_or(Destination::Task(number))
                };
                linked_revision(&detail, &destination)?;
                destination
            };
            let url = s.place.link(destination);
            return Ok(Out::new(json!({"url":url}), format!("{url}\n")));
        }
        Cmd::Submission { submission, output } => {
            return submission_body(&s, submission, output.as_deref()).await;
        }
        Cmd::Assign(Assign {
            task,
            who,
            none: _,
            work_type,
            no_work_type,
        }) => {
            let assignee = who.map(|who| s.people.resolve(&who)).transpose()?;
            let task_id = s.task_id(&task).await?;
            if work_type.is_some() || no_work_type {
                Command::Ops(Box::new(war_core::ops::Action::AssignTask {
                    task_id,
                    assignee,
                    work_type,
                }))
            } else {
                Command::AssignTask { task_id, assignee }
            }
        }
        Cmd::Claim { task, lease } => {
            let lease_ms = lease.length.map(millis);
            if lease.renew {
                let task = s.task(&task).await?.task;
                let claim_id = held(&s, task.active_claim(now))
                    .ok_or_else(|| lost("you have no active claim on this task; claim it again"))?;
                Command::RenewClaim {
                    task_id: task.id,
                    claim_id,
                    lease_ms,
                }
            } else {
                let task_id = s.task_id(&task).await?;
                if lease.release {
                    Command::ReleaseClaim { task_id }
                } else {
                    Command::ClaimTask { task_id, lease_ms }
                }
            }
        }
        Cmd::Review(ReviewCmd::Request {
            task,
            reviewer,
            submission,
            instructions,
        }) => {
            let reviewers = s.people.reviewers(&reviewer)?;
            let submission_id = match submission {
                Some(id) => id,
                None => {
                    let detail = s.whole_task(&task).await?;
                    let latest = detail.submissions.into_iter().max_by_key(|x| x.version);
                    latest
                        .ok_or_else(|| {
                            Error::new(Code::NotFound, "this task has no submission to review")
                        })?
                        .id
                }
            };
            Command::RequestReviews {
                submission_id,
                reviewers,
                instructions,
            }
        }
        Cmd::Review(ReviewCmd::Claim { review, lease }) => {
            let lease_ms = lease.length.map(millis);
            if lease.renew {
                let claim_id = held_review(&s, &review).await?.ok_or_else(|| {
                    lost("you have no active claim on this review; claim it again")
                })?;
                Command::RenewReview {
                    review_id: review,
                    claim_id,
                    lease_ms,
                }
            } else if lease.release {
                Command::ReleaseReview { review_id: review }
            } else {
                Command::ClaimReview {
                    review_id: review,
                    lease_ms,
                }
            }
        }
        Cmd::Review(ReviewCmd::Withdraw { review }) => {
            Command::WithdrawReview { review_id: review }
        }
        Cmd::Withdraw { question } => Command::WithdrawQuestion {
            question_id: question,
        },
        Cmd::Done { task, note, force } => Command::CompleteTask {
            task_id: s.task_id(&task).await?,
            note,
            force,
        },
        Cmd::Cancel { task, note } => Command::CancelTask {
            task_id: s.task_id(&task).await?,
            note,
        },
        Cmd::Reopen { task } => Command::ReopenTask {
            task_id: s.task_id(&task).await?,
        },
        Cmd::Search { query: text, limit } => {
            let QueryResult::Search { hits } = query(&s, Query::Search { text, limit }).await?
            else {
                return Err(unexpected());
            };
            let human = render::search(&hits);
            return Ok(Out::new(json!({ "hits": hits }), human));
        }
        Cmd::Activity {
            task,
            project,
            before,
            limit,
        } => {
            let task_id = match task {
                Some(task) => Some(s.task_id(&task).await?),
                None => None,
            };
            let project_id = match project {
                Some(project) => Some(s.project_id(&project).await?),
                None => None,
            };
            let result = query(
                &s,
                Query::Activity {
                    before_seq: before,
                    task_id,
                    project_id,
                    limit,
                },
            )
            .await?;
            let QueryResult::Activity { activity, next } = result else {
                return Err(unexpected());
            };
            let human = render::activity(&activity, &s.people, now);
            return Ok(Out::new(
                json!({ "activity": present(&s, activity), "next": next }),
                human,
            ));
        }
        _ => unreachable!("every other command is dispatched before"),
    };
    change(ctx, &s, command).await
}

fn lost(message: &str) -> Error {
    DomainError::new(ErrorCode::ClaimLost, message).into()
}

/// The claim ID, if the caller holds this claim.
fn held(s: &Session, claim: Option<&Claim>) -> Option<Id> {
    claim
        .filter(|c| c.holder.principal_id() == s.people.me.principal_id())
        .map(|c| c.id.clone())
}

/// There is no query for a single review, but a review that you hold is always in your inbox.
async fn held_review(s: &Session, review_id: &str) -> Result<Option<Id>> {
    let mut after = None;
    let task = loop {
        let page = inbox::page(&s.client, false, Some(limits::QUERY_LIMIT_MAX), after).await?;
        if let Some(item) = page
            .items
            .into_iter()
            .find(|i| i.kind == InboxKind::ReviewRequested && i.subject_id == review_id)
        {
            break item.task_id;
        }
        let Some(next) = page.next else {
            return Ok(None);
        };
        after = Some(next);
    };
    let detail = s.whole_task(&task).await?;
    Ok(detail
        .reviews
        .iter()
        .find(|r| r.id == review_id)
        .and_then(|r| held(s, r.active_claim(s.now()))))
}

async fn tasks(s: &Session, args: Tasks) -> Result<Out> {
    let who = if args.mine {
        Some("me".to_owned())
    } else {
        args.assignee
    };
    let assignee = who.map(|who| s.people.resolve(&who)).transpose()?;
    let (assignee_member_id, assignee_identity_id) = match assignee {
        // Work for an agent's owner is also work for the agent, so `--mine` must not hide it.
        Some(target) if args.mine => (Some(target.member_id), None),
        Some(target) => (Some(target.member_id), target.identity_id),
        None => (None, None),
    };
    let filter = TaskFilter {
        project_id: match &args.project {
            Some(project) => Some(s.project_id(project).await?),
            None => None,
        },
        statuses: args.status.into_iter().map(Into::into).collect(),
        assignee_member_id,
        assignee_identity_id,
        text: args.query,
        before_number: args.before,
        limit: args.limit,
        ..TaskFilter::default()
    };
    let (mut tasks, next) = if let Some(name) = &args.objective {
        let refs = strategy::Refs::new(s).await?;
        let goal = refs.objective(name)?;
        let ids = refs
            .board
            .plans
            .values()
            .filter(|p| p.objective_id.as_ref() == Some(&goal.id))
            .map(|p| &p.task_id);
        // Apply the same status, text and cursor semantics as an ordinary task page.
        let limit = war_protocol::query_limit(filter.limit);
        let now = s.now();
        let mut matches: Vec<_> = refs
            .tasks(ids)
            .await?
            .into_values()
            .filter(|task| filter.matches(task, now))
            .filter(|task| {
                !args.mine
                    || task
                        .assignee
                        .as_ref()
                        .is_some_and(|a| a.includes(&s.people.me))
            })
            .collect();
        matches.sort_by_key(|task| std::cmp::Reverse(task.number));
        let more = matches.len() > limit;
        matches.truncate(limit);
        let next = matches.last().filter(|_| more).map(|task| task.number);
        (matches, next)
    } else {
        let QueryResult::Tasks { tasks, next } = query(s, Query::Tasks(filter)).await? else {
            return Err(unexpected());
        };
        (tasks, next)
    };
    if args.mine && args.objective.is_none() {
        tasks.retain(|t| {
            t.assignee
                .as_ref()
                .is_some_and(|a| a.includes(&s.people.me))
        });
    }
    let human = render::tasks(&tasks, next, &s.people, s.now());
    Ok(Out::new(
        json!({ "tasks": present(s, tasks), "next": next }),
        human,
    ))
}

async fn body_of(s: &Session, submission_id: Id) -> Result<(Submission, String)> {
    match query(s, Query::Submission { submission_id }).await? {
        QueryResult::Submission {
            submission,
            markdown,
        } => Ok((submission, markdown)),
        _ => Err(unexpected()),
    }
}

/// Validate the requested anchor, and make its submission readable even if it is old.
fn linked_revision(detail: &TaskDetail, dest: &Destination) -> Result<Option<Id>> {
    match dest {
        Destination::Revision(_, v) => detail
            .submissions
            .iter()
            .find(|s| s.version == *v)
            .map(|s| Some(s.id.clone()))
            .ok_or_else(|| Error::usage("no such revision on this task")),
        Destination::Entry(_, id) => {
            if detail.submissions.iter().any(|s| s.id == *id) {
                return Ok(Some(id.clone()));
            }
            if let Some(review) = detail.reviews.iter().find(|r| r.id == *id) {
                return Ok(Some(review.submission_id.clone()));
            }
            if detail.comments.iter().any(|c| c.id == *id)
                || detail.questions.iter().any(|q| q.id == *id)
            {
                Ok(None)
            } else {
                Err(Error::usage("no such entry on this task"))
            }
        }
        _ => Ok(None),
    }
}

/// Include the latest revision, pending reviews and the specific revision requested by a link.
async fn show_task(s: &Session, reference: &str) -> Result<Out> {
    let detail = s.whole_task(reference).await?;
    let destination = s
        .place
        .destination(reference)?
        .unwrap_or(Destination::Task(detail.task.number));
    let linked = linked_revision(&detail, &destination)?;
    let latest = detail
        .submissions
        .iter()
        .max_by_key(|x| x.version)
        .map(|x| x.id.clone());
    let pending = detail
        .reviews
        .iter()
        .filter(|r| r.status == ReviewStatus::Pending)
        .map(|r| r.submission_id.clone());
    let mut bodies = BTreeMap::new();
    for id in latest.into_iter().chain(pending).chain(linked) {
        if let Entry::Vacant(slot) = bodies.entry(id.clone()) {
            slot.insert(body_of(s, id).await?.1);
        }
    }
    let human = render::task(&detail, &bodies, &s.people, s.now());
    let mut data = present(s, &detail);
    let number = detail.task.number;
    data["url"] = json!(s.place.link(destination));
    for collection in ["reviews", "comments", "questions"] {
        for item in data[collection].as_array_mut().into_iter().flatten() {
            if let Some(id) = item["id"].as_str() {
                item["url"] = json!(s.place.link(Destination::Entry(number, id.to_owned())));
            }
        }
    }
    for submission in data["submissions"].as_array_mut().into_iter().flatten() {
        if let Some(version) = submission["version"].as_u64() {
            submission["url"] = json!(s.place.link(Destination::Revision(number, version as u32)));
        }
        if let Some(markdown) = submission["id"].as_str().and_then(|id| bodies.get(id)) {
            submission["markdown"] = json!(markdown);
        }
    }
    Ok(Out::new(data, human))
}

async fn submission_body(s: &Session, id: Id, output: Option<&Path>) -> Result<Out> {
    let (submission, markdown) = body_of(s, id).await?;
    let mut data = present(s, submission);
    if let Some(path) = output {
        input::write_private(path, markdown.as_bytes())?;
        data["output"] = json!(path);
        return Ok(Out::new(data, format!("Saved {}\n", path.display())));
    }
    data["markdown"] = json!(markdown);
    Ok(Out::new(data, quote(&markdown)))
}

async fn create(ctx: &Ctx, args: Create) -> Result<Out> {
    let body = args.description.read()?.unwrap_or_default();
    let s = ctx.session().await?;
    let project_id = match &args.project {
        Some(project) => Some(s.project_id(project).await?),
        None => None,
    };
    let assignee = args
        .assignee
        .map(|who| s.people.resolve(&who))
        .transpose()?;
    let (title, priority) = (args.title, args.priority.into());
    if args.objective.is_some() || !args.after.is_empty() {
        use war_core::strategy::{Action, Dependency, TaskDraft};
        let refs = strategy::Refs::new(&s).await?;
        let objective_id = args
            .objective
            .as_deref()
            .map(|o| refs.objective(o).map(|o| o.id.clone()))
            .transpose()?;
        let mut depends_on = Vec::with_capacity(args.after.len());
        for item in args.after {
            depends_on.push(Dependency {
                on: refs.node(&item).await?,
                optional: false,
            });
        }
        let task = TaskDraft {
            title,
            body,
            project_id,
            priority,
            assignee,
            objective_id,
            depends_on,
            ..TaskDraft::default()
        };
        return change(
            ctx,
            &s,
            Command::Strategy(Box::new(Action::add_task(task, args.work_type))),
        )
        .await;
    }
    let command = match args.work_type {
        // One operation, so that the task is never routed without its type.
        Some(work_type) => Command::Ops(Box::new(war_core::ops::Action::CreateTask {
            title,
            body,
            project_id,
            priority,
            assignee,
            work_type: Some(work_type),
        })),
        None => Command::CreateTask {
            title,
            body,
            project_id,
            priority,
            assignee,
        },
    };
    change(ctx, &s, command).await
}

async fn edit(ctx: &Ctx, args: Edit) -> Result<Out> {
    let body = args.description.read()?;
    let moving = args.project.is_some() || args.no_project;
    if !moving && args.title.is_none() && args.priority.is_none() && body.is_none() {
        return Err(Error::usage("nothing to change; see `war edit --help`"));
    }
    let s = ctx.session().await?;
    let task_id = s.task_id(&args.task).await?;
    let command = match &args.project {
        Some(project) => Command::MoveTask {
            task_id,
            project_id: Some(s.project_id(project).await?),
        },
        None if args.no_project => Command::MoveTask {
            task_id,
            project_id: None,
        },
        None => Command::UpdateTask {
            task_id,
            title: args.title,
            body,
            priority: args.priority.map(Into::into),
        },
    };
    change(ctx, &s, command).await
}

async fn submit(ctx: &Ctx, args: Submit, body: String) -> Result<Out> {
    let s = ctx.session().await?;
    let reviewers = s.people.reviewers(&args.reviewer)?;
    let task = s.task(&args.task).await?.task;
    // Without a claim of its own, the server decides: it claims a free task, or refuses a taken one.
    let claim_id = args.claim.or_else(|| held(&s, task.active_claim(s.now())));
    change(
        ctx,
        &s,
        Command::SubmitWork {
            task_id: task.id,
            claim_id,
            title: args.title,
            body,
            reviewers,
        },
    )
    .await
}

async fn submit_review(
    ctx: &Ctx,
    review: Id,
    verdict: VerdictArg,
    body: String,
    claim: Option<Id>,
) -> Result<Out> {
    let s = ctx.session().await?;
    let claim_id = match claim {
        Some(id) => Some(id),
        None => held_review(&s, &review).await?,
    };
    change(
        ctx,
        &s,
        Command::SubmitReview {
            review_id: review,
            claim_id,
            verdict: verdict.into(),
            body,
        },
    )
    .await
}

// ---------------------------------------------------------------- identity

fn public_json(profile: &ProfileName, kind: ActorKind, public: &PublicIdentity) -> Value {
    json!({
        "profile": profile.as_str(),
        "kind": kind,
        "fingerprint": public.id,
        "public_identity": encode_identity(public),
    })
}

fn public_out(profile: &ProfileName, key: &PrivateIdentity) -> Out {
    let public = key.public();
    let human = format!(
        "profile      {profile} ({})\nfingerprint  {}\nidentity     {}\n",
        render::word(key.kind()),
        public.id,
        encode_identity(public),
    );
    Out::new(public_json(profile, key.kind(), public), human)
}

/// Creates the key, or returns the existing one if it is of the same kind.
fn ensure_key(profile: &ProfileName, kind: ActorKind) -> Result<(PrivateIdentity, bool)> {
    let store = keys()?;
    match store.create(profile, kind) {
        Ok(key) => Ok((key, true)),
        Err(war_identity::StoreError::ProfileExists(_)) => {
            let key = store.load(profile)?;
            if key.kind() != kind {
                let found = render::word(key.kind());
                return Err(Error::new(
                    Code::Conflict,
                    format!("profile `{profile}` already holds the key of a {found}"),
                ));
            }
            Ok((key, false))
        }
        Err(e) => Err(e.into()),
    }
}

fn init(ctx: &Ctx, agent: bool) -> Result<Out> {
    // Not the active workspace's profile: without --profile this is always `default`.
    let profile: ProfileName = ctx.global.profile.as_deref().unwrap_or("default").parse()?;
    let kind = if agent {
        ActorKind::Agent
    } else {
        ActorKind::Human
    };
    let (key, created) = ensure_key(&profile, kind)?;
    let mut out = public_out(&profile, &key);
    out.data["created"] = json!(created);
    out.human += match (created, agent) {
        (false, _) => "This key already existed. Nothing was changed.\n",
        (true, false) => {
            "To join a workspace, ask an administrator for an invitation link and run `war join -`.\n"
        }
        (true, true) => "Send the identity to the agent's owner, who runs `war agent delegate`.\n",
    };
    Ok(out)
}

async fn identity(ctx: &Ctx, action: IdentityCmd) -> Result<Out> {
    let json = ctx.global.json;
    match action {
        IdentityCmd::Show => {
            let profile = ctx.profile_name()?;
            Ok(public_out(&profile, &keys()?.load(&profile)?))
        }
        IdentityCmd::List => {
            let names: Vec<String> = keys()?.list()?.iter().map(ToString::to_string).collect();
            let human = names.iter().map(|n| format!("{n}\n")).collect::<String>();
            Ok(Out::new(json!({ "profiles": names }), human))
        }
        IdentityCmd::Export { output, passphrase } => {
            let profile = ctx.profile_name()?;
            let password = input::passphrase(passphrase.passphrase_file.as_deref(), json, true)?;
            let code = keys()?.export_recovery(&profile, &password)?;
            input::write_private(&output, format!("{code}\n").as_bytes())?;
            let human = format!(
                "Saved {}\nKeep it apart from its passphrase.\n",
                output.display()
            );
            Ok(Out::new(
                json!({ "profile": profile.as_str(), "output": output }),
                human,
            ))
        }
        IdentityCmd::Restore {
            input: file,
            passphrase,
        } => {
            let secret = passphrase.passphrase_file.as_deref();
            if file == Path::new("-") && secret.is_none_or(|p| p == Path::new("-")) {
                return Err(Error::usage(
                    "stdin has the recovery export, so --passphrase-file must name a file",
                ));
            }
            let profile = ctx.profile_name()?;
            let code = input::read(&file, 4096)?;
            let password = input::passphrase(secret, json, false)?;
            Ok(public_out(
                &profile,
                &keys()?.import_recovery(&profile, &code, &password)?,
            ))
        }
        IdentityCmd::Authorize {
            public_identity,
            label,
            member,
        } => {
            let identity = decode_identity(&public_identity)?;
            let s = ctx.session().await?;
            let member_id = s
                .people
                .member(member.as_deref().unwrap_or("me"))?
                .id
                .clone();
            let mut out = change(
                ctx,
                &s,
                Command::AuthorizeDevice {
                    member_id,
                    identity,
                    label,
                },
            )
            .await?;
            out.human += &on_the_other_machine(&s);
            Ok(out)
        }
        IdentityCmd::Rotate { cancel: true } => cancel_rotation(ctx).await,
        IdentityCmd::Rotate { cancel: false } => {
            let profile = ctx.profile_name()?;
            if keys()?.load(&profile)?.kind() == ActorKind::Agent {
                return Err(Error::usage(format!(
                    "`{profile}` is an agent; its owner runs `war agent rotate {profile}`"
                )));
            }
            rotate(ctx, &profile, None).await
        }
        IdentityCmd::Delete { fingerprint } => {
            let profile = ctx.profile_name()?;
            let store = keys()?;
            let public = store.load(&profile)?.public().clone();
            if public.id != fingerprint {
                return Err(Error::new(
                    Code::Conflict,
                    format!("this is not the fingerprint of profile `{profile}`"),
                ));
            }
            store.delete(&profile, &public)?;
            let human = format!("Deleted the key of profile {profile}\n");
            Ok(Out::new(
                json!({ "profile": profile.as_str(), "fingerprint": fingerprint, "deleted": true }),
                human,
            ))
        }
    }
}

/// The key lives under a profile name that only the other machine knows. Without `--profile`, a machine that has
/// only an agent's key would look for `default` and fail, or worse, find a person's key there.
fn on_the_other_machine(s: &Session) -> String {
    let (id, endpoint) = (line(&s.place.workspace_id), line(s.place.endpoint.as_str()));
    format!(
        "On the other machine, with the profile name that `war init` used there:\n  \
         war workspace add {id} --endpoint {endpoint} --profile PROFILE\n"
    )
}

/// Every configured workspace that uses this key.
fn places_of(ctx: &Ctx, profile: &ProfileName) -> Result<Vec<Place>> {
    let config = ctx.config.load()?;
    let places: Vec<Place> = config
        .profiles
        .iter()
        .filter(|p| p.identity == profile.as_str())
        .map(|p| {
            let (workspace_id, identity) = (p.workspace_id.clone(), profile.clone());
            Ok(Place {
                workspace_id,
                identity,
                endpoint: ctx.endpoint(Some(p))?,
            })
        })
        .collect::<Result<_>>()?;
    if places.is_empty() {
        let message = format!("profile `{profile}` is not used in any workspace on this device");
        return Err(Error::new(Code::NotConfigured, message));
    }
    Ok(places)
}

/// Replaces the key in every workspace, and only then drops the old one. Any failure leaves both keys in the
/// keychain, so running the command again finishes the rest. `owner` signs for an agent.
async fn rotate(ctx: &Ctx, profile: &ProfileName, owner: Option<&ProfileName>) -> Result<Out> {
    for place in places_of(ctx, profile)? {
        replace_in(ctx, &place, profile, owner)
            .await
            .map_err(|e| Error {
                message: format!(
                    "{} (workspace {}). Run the same command again to finish the change",
                    e.message, place.workspace_id
                ),
                op_id: None,
                ..e
            })?;
    }
    let store = keys()?;
    let next = store.begin_rotation(profile)?.next.public().clone();
    Ok(public_out(profile, &store.commit_rotation(profile, &next)?))
}

async fn replace_in(
    ctx: &Ctx,
    place: &Place,
    profile: &ProfileName,
    owner: Option<&ProfileName>,
) -> Result<()> {
    let keys = keys()?;
    let rotation = keys.begin_rotation(profile)?;
    let (identity_id, replacement) = (
        rotation.current.public().id.clone(),
        rotation.next.public().clone(),
    );
    let replacement_id = replacement.id.clone();
    let signer = match owner {
        Some(owner) => keys.load(owner)?,
        None => rotation.current,
    };
    drop(keys);
    let client = match ctx
        .connect(place, signer, Start::Authenticate, Mode::Once)
        .await
    {
        Ok(client) => client,
        // An earlier attempt may have replaced the key before its answer got lost. Then the new key works.
        Err(e) if owner.is_none() && e.code == Code::Denied => {
            return match ctx
                .connect(place, rotation.next, Start::Authenticate, Mode::Once)
                .await
            {
                Ok(_) => Ok(()),
                Err(_) => Err(e),
            };
        }
        Err(e) => return Err(e),
    };
    if owner.is_some() {
        let QueryResult::Members { identities, .. } = client.query(Query::Members).await? else {
            return Err(unexpected());
        };
        if identities
            .iter()
            .any(|i| i.public.id == replacement_id && i.revoked_at.is_none())
        {
            return Ok(());
        }
    }
    client
        .command(Command::ReplaceKey {
            identity_id,
            replacement,
        })
        .await?;
    Ok(())
}

async fn cancel_rotation(ctx: &Ctx) -> Result<Out> {
    let profile = ctx.profile_name()?;
    for place in places_of(ctx, &profile)? {
        // Proof that the current key still works. Otherwise the new key is the only one left.
        let key = keys()?.load(&profile)?;
        let proof = ctx
            .connect(&place, key, Start::Authenticate, Mode::Once)
            .await;
        proof.map_err(|e| Error {
            message: format!(
                "{}. The new key was kept; `war identity rotate` finishes the change",
                e.message
            ),
            ..e
        })?;
    }
    let store = keys()?;
    store.cancel_rotation(&profile)?;
    Ok(public_out(&profile, &store.load(&profile)?))
}

// ---------------------------------------------------------------- workspaces

async fn workspace(ctx: &Ctx, action: WorkspaceCmd) -> Result<Out> {
    match action {
        WorkspaceCmd::Create { workspace_name, me } => {
            let op_id = ctx.op_id();
            let start = Start::CreateWorkspace {
                op_id: op_id.clone(),
                workspace_name,
                member_name: me.name,
                device_label: me.device,
                restore: false,
            };
            let identity = ctx.profile_name()?;
            // The operation ID is also the workspace ID, so that a retry reaches the same workspace.
            let place = Place {
                workspace_id: op_id.clone(),
                identity,
                endpoint: ctx.endpoint(None)?,
            };
            enter(ctx, place, start, &op_id, ErrorCode::WorkspaceExists).await
        }
        WorkspaceCmd::List => {
            let config = ctx.config.load()?;
            let rows: Vec<Value> = config
                .profiles
                .iter()
                .map(|p| {
                    json!({
                        "workspace_id": p.workspace_id,
                        "name": p.name,
                        "profile": p.identity,
                        "endpoint": p.endpoint,
                        "active": Some(&p.id) == config.active.as_ref(),
                    })
                })
                .collect();
            let mut human = String::new();
            for p in &config.profiles {
                let mark = if Some(&p.id) == config.active.as_ref() {
                    "*"
                } else {
                    " "
                };
                human += &format!(
                    "{mark} {}  {}  (profile {})\n",
                    line(&p.name),
                    line(&p.workspace_id),
                    line(&p.identity)
                );
            }
            if rows.is_empty() {
                human = "No workspaces on this device.\n".into();
            }
            Ok(Out::new(json!({ "workspaces": rows }), human))
        }
        WorkspaceCmd::Select { target } => {
            let config = ctx.config.load()?;
            let found = choose(&config, Some(&target), ctx.global.profile.as_deref())?;
            let p = found.ok_or_else(|| {
                Error::new(
                    Code::NotFound,
                    format!("no workspace {target:?} on this device"),
                )
            })?;
            ctx.config.update(|c| {
                c.active = Some(p.id.clone());
                Ok(())
            })?;
            let data =
                json!({ "workspace_id": p.workspace_id, "name": p.name, "profile": p.identity });
            Ok(Out::new(data, format!("Selected {}\n", line(&p.name))))
        }
        WorkspaceCmd::Add { id } => {
            let place = Place {
                workspace_id: id,
                identity: ctx.profile_name()?,
                endpoint: ctx.endpoint(None)?,
            };
            enter(
                ctx,
                place,
                Start::Authenticate,
                &new_id(),
                ErrorCode::Unknown,
            )
            .await
        }
        WorkspaceCmd::Rename { new_name } => {
            let s = ctx.session().await?;
            change(ctx, &s, Command::RenameWorkspace { name: new_name }).await
        }
        WorkspaceCmd::Export { output } => {
            let s = ctx.session().await?;
            let export = s.client.export().await?;
            let bytes = serde_json::to_vec(&export)
                .map_err(|e| Error::new(Code::Internal, e.to_string()))?;
            input::write_private(&output, &bytes)?;
            let human = format!(
                "Saved {} ({} bytes). It contains all workspace content.\n",
                output.display(),
                bytes.len()
            );
            Ok(Out::new(
                json!({ "output": output, "seq": export.seq, "bytes": bytes.len() }),
                human,
            ))
        }
        WorkspaceCmd::Restore {
            input: file,
            member,
            device,
        } => restore(ctx, &file, member.as_deref(), device).await,
    }
}

/// Creates, joins or opens a workspace, then makes it the active one. `exists` is the refusal that means an
/// earlier attempt succeeded and only its answer was lost.
async fn enter(
    ctx: &Ctx,
    place: Place,
    start: Start,
    op_id: &str,
    exists: ErrorCode,
) -> Result<Out> {
    let load = || Ok::<_, Error>(keys()?.load(&place.identity)?);
    let named = |e: Error| Error {
        op_id: Some(op_id.to_owned()),
        ..e
    };
    let (client, duplicate) = match ctx.connect(&place, load()?, start, Mode::Once).await {
        Ok(client) => (client, false),
        Err(e) if e.reason == Some(exists) => {
            // If the key is not a member, the first refusal explains more than the second.
            let again = ctx
                .connect(&place, load()?, Start::Authenticate, Mode::Once)
                .await;
            (again.map_err(|_| named(e))?, true)
        }
        Err(e) => return Err(named(e)),
    };
    let welcome = client.welcome().ok_or_else(unexpected)?;
    ctx.remember(&place, &welcome.workspace.name, true)?;
    let data = json!({
        "workspace": welcome.workspace,
        "member": welcome.member,
        "fingerprint": welcome.identity.public.id,
        "profile": place.identity.as_str(),
        "endpoint": place.endpoint,
        "duplicate": duplicate,
    });
    let human = format!(
        "{} is ready, and is now the selected workspace.\n  id {}\n  you are {} ({})\n",
        line(&welcome.workspace.name),
        line(&welcome.workspace.id),
        line(&welcome.member.name),
        render::word(welcome.member.role),
    );
    Ok(Out {
        op_id: Some(op_id.to_owned()),
        ..Out::new(data, human)
    })
}

/// Every step has an operation ID derived from one base, so that repeating the command continues it.
async fn restore(ctx: &Ctx, file: &Path, who: Option<&str>, device: String) -> Result<Out> {
    let base = ctx.op_id();
    if base.len() > 40 {
        return Err(Error::usage(
            "--op-id can have at most 40 characters here; use a UUID",
        ));
    }
    let export: WorkspaceExport = serde_json::from_str(&input::read(file, EXPORT_MAX)?)
        .map_err(|e| Error::usage(format!("this is not a workspace export: {e}")))?;
    if !matches!(
        export.format,
        WorkspaceExport::FORMAT | WorkspaceExport::FILES_FORMAT
    ) {
        return Err(Error::usage(format!(
            "export format {} is not supported; run `war update`",
            export.format
        )));
    }
    let identity = ctx.profile_name()?;
    let me = keys()?.load(&identity)?.public().id.clone();
    let mut workspace_name = None;
    let mut mine = None;
    let mut members = Vec::new();
    for change in &export.changes {
        match change {
            Change::Workspace(w) => workspace_name = Some(w.name.clone()),
            Change::Member(m) => members.push(m),
            Change::Identity(i) if i.public.id == me && i.kind == ActorKind::Human => {
                mine = Some(i.member_id.as_str())
            }
            _ => {}
        }
    }
    // The founder keeps the old member ID, so that everything they created stays theirs.
    let wanted = who.or(mine).ok_or_else(|| {
        Error::usage("this identity is not in the export; name your old membership with --as")
    })?;
    let found: Vec<_> = members
        .iter()
        .filter(|m| m.id == wanted || m.name == wanted)
        .collect();
    let [member] = found[..] else {
        return Err(Error::usage(format!(
            "{} members in the export match {wanted:?}; use a member ID",
            found.len()
        )));
    };
    let start = Start::CreateWorkspace {
        op_id: member.id.clone(),
        workspace_name: workspace_name
            .ok_or_else(|| Error::usage("the export has no workspace record"))?,
        member_name: member.name.clone(),
        device_label: device,
        restore: true,
    };
    let place = Place {
        workspace_id: base.clone(),
        identity: identity.clone(),
        endpoint: ctx.endpoint(None)?,
    };
    let restore = war_client::files::Restore::prepare(export)?;
    let mut out = enter(ctx, place, start, &base, ErrorCode::WorkspaceExists).await?;

    let place = Place {
        workspace_id: base.clone(),
        identity,
        endpoint: ctx.endpoint(None)?,
    };
    let client = ctx
        .connect(
            &place,
            keys()?.load(&place.identity)?,
            Start::Authenticate,
            Mode::Once,
        )
        .await?;
    let count = restore.apply(&client, &base).await.map_err(|e| Error {
        op_id: Some(base.clone()),
        retryable: true,
        ..e.into()
    })?;
    out.data["restored_batches"] = json!(count);
    out.data["workspace"]["restoring"] = json!(false);
    out.human += "The export was restored. Invite people again with their identities if they were not in it.\n";
    Ok(out)
}

// ---------------------------------------------------------------- people

async fn invite(ctx: &Ctx, args: InviteArgs) -> Result<Out> {
    let s_now;
    let s = match args.action {
        Some(InviteCmd::Revoke { invite }) => {
            let s = ctx.session().await?;
            return change(ctx, &s, Command::RevokeInvite { invite_id: invite }).await;
        }
        Some(InviteCmd::List) => {
            let s = ctx.session().await?;
            let now = s.now();
            let pending: Vec<_> = s.invites.iter().filter(|i| i.is_pending(now)).collect();
            let human = match pending.len() {
                0 => "No pending invitations.\n".into(),
                _ => pending
                    .iter()
                    .map(|i| render::invite(i, &s.people, now) + "\n")
                    .collect::<String>(),
            };
            let invalidated: Vec<_> = pending
                .iter()
                .filter(|i| !s.people.inviter_active(i, now))
                .map(|i| i.id())
                .collect();
            return Ok(Out::new(
                json!({ "invites": pending, "invalidated": invalidated }),
                human,
            ));
        }
        None => {
            let s = ctx.session().await?;
            s_now = s.now();
            s
        }
    };
    // Without a recipient, the invitation is for a key that only the link contains.
    let (recipient_id, link_key) = match args.public_identity.as_deref() {
        Some(code) => (decode_identity(code)?.id, None),
        None if args.role == RoleArg::Admin => {
            return Err(Error::usage(
                "a link cannot invite an administrator; pass the person's public identity",
            ));
        }
        None if millis(args.expires) > limits::INVITE_LINK_TTL_MAX_MS => {
            return Err(Error::usage("a link can last at most 24h"));
        }
        None => {
            let key = InvitationLink::create()?;
            (key.recipient_id().to_owned(), Some(key))
        }
    };
    let op_id = ctx.op_id();
    let key = keys()?.load(&s.place.identity)?;
    let signed = key.sign_invitation(Invitation {
        id: op_id.clone(),
        workspace_id: s.place.workspace_id.clone(),
        workspace_name: s.welcome.workspace.name.clone(),
        endpoint: s.place.endpoint.to_string(),
        inviter: key.public().clone(),
        recipient_id: recipient_id.clone(),
        role: args.role.into(),
        issued_at: s_now,
        expires_at: s_now.saturating_add(millis(args.expires)),
        link_from: link_key.is_some().then(|| s.welcome.member.name.clone()),
    })?;
    let ack = s
        .command(&op_id, Command::CreateInvite { invitation: signed })
        .await?;
    // From the event, because a retry must return the invitation that the server knows.
    let registered = ack.event.changes.iter().find_map(|c| match c {
        Change::Invite(i) => Some(&i.signed),
        _ => None,
    });
    // The server may have dropped the details of an old operation.
    let pending = || {
        s.invites
            .iter()
            .find(|i| i.id() == op_id)
            .map(|i| &i.signed)
    };
    let registered = registered.or_else(pending).ok_or_else(unexpected)?;
    let v = &registered.invitation;
    let mut out = changed(&s, &op_id, &ack);
    out.data["expires_at"] = json!(v.expires_at);
    if let Some(key) = link_key {
        if v.recipient_id != recipient_id {
            return Err(Error::new(
                Code::Conflict,
                format!(
                    "a link is shown only once; run `war invite revoke {op_id}` and make a new one"
                ),
            ));
        }
        let link = key.encode(registered)?;
        out.human = format!(
            "{link}\n\nSend this privately. Whoever has it can join once as a member. It expires {}.\n",
            render::when(v.expires_at, s_now),
        );
        out.data["link"] = json!(link);
        return Ok(out);
    }
    let code = encode_invitation(registered);
    out.data["invitation"] = json!(code);
    out.data["recipient"] = json!(v.recipient_id);
    out.human = format!(
        "{code}\n\nSend this to the owner of {}. It works once, only for that key, and expires {}.\n",
        v.recipient_id,
        render::when(v.expires_at, s_now),
    );
    Ok(out)
}

/// Anyone can write an invitation, so it cannot decide which server gets this workspace's content. It must name
/// the configured server, or the one that the caller gave with `--endpoint`.
fn trusted(configured: Endpoint, invited: Endpoint) -> Result<Endpoint> {
    if configured == invited {
        return Ok(configured);
    }
    Err(Error::usage(format!(
        "the invitation is for the server {invited}, but this device uses {configured}. \
         If you trust that server, repeat the command with --endpoint {invited}"
    )))
}

async fn join(ctx: &Ctx, args: Join) -> Result<Out> {
    let code = match (&args.invitation, &args.file) {
        (Some(code), _) if code != "-" => code.clone(),
        (_, Some(path)) => input::read(path, 64 * 1024)?.to_string(),
        _ => input::read(Path::new("-"), 64 * 1024)?.to_string(),
    };
    let (signed, link_key) = if InvitationLink::is_link(&code) {
        let (invitation, key) = InvitationLink::decode(&code)?;
        (invitation, Some(key))
    } else {
        (decode_invitation(&code)?, None)
    };
    let identity = ctx.profile_name()?;
    let agent = || {
        Error::usage("an agent does not join by invitation; its owner runs `war agent delegate`")
    };
    let v = &signed.invitation;
    let recipient = match &link_key {
        Some(key) => key.public().id.clone(),
        None => {
            let key = keys()?.load(&identity)?;
            if key.kind() == ActorKind::Agent {
                return Err(agent());
            }
            key.public().id.clone()
        }
    };
    war_identity::verify_invitation(&signed, &v.workspace_id, &recipient, local_now())?;
    let endpoint = trusted(ctx.endpoint(None)?, v.endpoint.parse()?)?;
    if link_key.is_some() {
        // A link needs no key beforehand, so it may be the first thing that somebody runs.
        ensure_key(&identity, ActorKind::Human).map_err(|e| match e.code {
            Code::Conflict => agent(),
            _ => e,
        })?;
    }
    let place = Place {
        workspace_id: v.workspace_id.clone(),
        identity,
        endpoint,
    };
    let (inviter, op_id) = (v.inviter.id.clone(), ctx.op_id());
    let invited_by = v.link_from.clone().unwrap_or_else(|| inviter.clone());
    let start = Start::JoinWorkspace {
        op_id: op_id.clone(),
        invitation: Box::new(signed),
        link_key,
        member_name: args.me.name,
        device_label: args.me.device,
    };
    let mut out = enter(ctx, place, start, &op_id, ErrorCode::AlreadyMember).await?;
    out.data["inviter"] = json!(inviter);
    out.human += &format!("  invited by {}\n", line(&invited_by));
    Ok(out)
}

async fn member(ctx: &Ctx, action: MemberCmd) -> Result<Out> {
    // Checked before connecting, so that a damaged code costs nothing.
    let replacement = match &action {
        MemberCmd::ReplaceKey {
            public_identity, ..
        } => Some(decode_identity(public_identity)?),
        _ => None,
    };
    let s = ctx.session().await?;
    let command = match action {
        MemberCmd::List => {
            let human = render::members(&s.people, &s.invites, s.now());
            let data = json!({ "members": s.people.members, "identities": s.people.identities, "invites": s.invites });
            return Ok(Out::new(data, human));
        }
        MemberCmd::Rename { member, new_name } => Command::RenameMember {
            member_id: s.people.member(&member)?.id.clone(),
            name: new_name,
        },
        MemberCmd::Role { member, role } => Command::SetMemberRole {
            member_id: s.people.member(&member)?.id.clone(),
            role: role.into(),
        },
        MemberCmd::Revoke { member } => Command::RevokeMember {
            member_id: s.people.member(&member)?.id.clone(),
        },
        MemberCmd::RevokeKey { fingerprint } => Command::RevokeIdentity {
            identity_id: fingerprint,
        },
        MemberCmd::ReplaceKey { fingerprint, .. } => {
            let replacement = replacement.ok_or_else(unexpected)?;
            Command::ReplaceKey {
                identity_id: fingerprint,
                replacement,
            }
        }
    };
    change(ctx, &s, command).await
}

fn agent_guide() -> Out {
    let guide = include_str!("../../../skills/war-room/SKILL.md");
    Out::new(json!({ "guide": guide }), guide)
}

fn me(s: &Session) -> Value {
    let mut me = present(s, &s.people.me);
    if s.welcome.identity.kind == ActorKind::Agent {
        me["capabilities"] = json!(s.welcome.identity.capabilities);
        me["expires_at"] = json!(s.welcome.identity.expires_at);
    }
    me
}

/// The local profile can differ from the display name. Never sign a request
/// until both the local key kind and the approved public fingerprint match.
fn agent_key(ctx: &Ctx, id: &str) -> Result<(Place, PrivateIdentity)> {
    if !is_fingerprint(id) {
        return Err(Error::usage("expected the agent's full fingerprint"));
    }
    let workspace = ctx
        .global
        .workspace
        .as_deref()
        .filter(|id| is_valid_op_id(id))
        .ok_or_else(|| Error::usage("use the --workspace ID from the reconnect prompt"))?;
    let endpoint = Endpoint::parse(
        ctx.global
            .endpoint
            .as_deref()
            .ok_or_else(|| Error::usage("use the --endpoint from the reconnect prompt"))?,
    )?;
    let store = keys()?;
    let profiles = match &ctx.global.profile {
        Some(name) => vec![name.parse()?],
        None => store.list()?,
    };
    for profile in profiles {
        if profile.as_str() == "default" {
            continue;
        }
        let key = store.load(&profile)?;
        if key.kind() != ActorKind::Agent || key.public().id != id {
            continue;
        }
        let place = Place {
            workspace_id: workspace.to_owned(),
            endpoint,
            identity: profile,
        };
        return Ok((place, key));
    }
    Err(Error::new(
        Code::NotConfigured,
        "this agent key is unavailable here. Reconnect on the original machine with its agent profile",
    ))
}

async fn resume_agent(ctx: &Ctx, id: &str) -> Result<Out> {
    let (place, key) = agent_key(ctx, id)?;
    let client = ctx
        .connect(&place, key, Start::Authenticate, Mode::Once)
        .await?;
    let s = Session::new(client, place).await?;
    connected_agent(&s, id).await
}

async fn connected_agent(s: &Session, id: &str) -> Result<Out> {
    if s.welcome.identity.kind != ActorKind::Agent
        || s.welcome.identity.public.id != id
        || s.welcome.workspace.id != s.place.workspace_id
    {
        return Err(Error::new(
            Code::Denied,
            "this connection is not the requested agent",
        ));
    }
    let mut out = inbox::show(s, false, None, None).await?;
    out.data["me"] = me(s);
    out.data["profile"] = json!(s.place.identity.as_str());
    out.data["workspace"] = json!(s.welcome.workspace);
    out.human = format!(
        "Connected as {} in {}.\n{}",
        s.place.identity,
        line(&s.welcome.workspace.name),
        out.human
    );
    Ok(out)
}

async fn agent(ctx: &Ctx, action: AgentCmd) -> Result<Out> {
    match action {
        AgentCmd::Add {
            profiles,
            grant,
            existing_only,
        } => enrollment::add(ctx, profiles, grant, existing_only).await,
        AgentCmd::Invite {
            agent_profile,
            grant,
        } => enrollment::invite(ctx, agent_profile.as_deref(), grant).await,
        AgentCmd::Connect => enrollment::connect(ctx).await,
        AgentCmd::Wake(_) => unreachable!("wake streams its own output"),
        AgentCmd::Guide => Ok(agent_guide()),
        AgentCmd::Runtime(cmd) => runtime::agent(ctx, cmd).await,
        AgentCmd::Ops(cmd) => ops::agent(ctx, cmd).await,
        AgentCmd::Resume {
            agent: Some(who), ..
        } => ops::resume(ctx, &who).await,
        AgentCmd::Resume { id: Some(id), .. } => resume_agent(ctx, &id).await,
        AgentCmd::Resume { .. } => Err(Error::usage("give an agent or --id")),
        AgentCmd::Prompt {
            existing: Some(agent),
            ..
        } => {
            let s = ctx.session().await?;
            let key = s.people.agent(&agent)?;
            if !s.people.me.is_human()
                || s.people.me.member_id != key.member_id
                || !key.is_active(s.now())
            {
                return Err(Error::new(
                    Code::Denied,
                    "choose an active agent that belongs to you",
                ));
            }
            let prompt = war_client::AgentPrompt::reconnect(
                &s.place.workspace_id,
                &s.place.endpoint,
                &key.public.id,
            )
            .map_err(Error::usage)?;
            let data = json!({
                "workspace_id": s.place.workspace_id, "endpoint": s.place.endpoint,
                "fingerprint": key.public.id, "prompt": prompt,
            });
            Ok(Out::new(data, prompt))
        }
        AgentCmd::Prompt {
            agent_profile,
            existing: None,
        } => {
            let place = ctx.place()?;
            let prompt = war_client::AgentPrompt::new(
                &place.workspace_id,
                &place.endpoint,
                agent_profile.as_deref(),
            )
            .map_err(Error::usage)?;
            if prompt.profile == place.identity.as_str() {
                return Err(Error::usage("choose a separate profile for the agent"));
            }
            let data = json!({
                "workspace_id": place.workspace_id,
                "endpoint": place.endpoint,
                "profile": prompt.profile,
                "prompt": prompt.text,
            });
            Ok(Out::new(data, prompt.text))
        }
        AgentCmd::Create { name, grant } => {
            let profile: ProfileName = name.parse()?;
            let s = ctx.session().await?;
            if s.place.identity == profile {
                return Err(Error::usage(
                    "an agent needs a profile of its own; choose another name",
                ));
            }
            // The key first: if the server cannot be reached, running this again uses the same key.
            let (key, _) = ensure_key(&profile, ActorKind::Agent)?;
            let public = key.public().clone();
            let mut out = change(ctx, &s, delegate(&s, public.clone(), name, grant)).await?;
            let place = Place {
                identity: profile.clone(),
                workspace_id: s.place.workspace_id.clone(),
                endpoint: s.place.endpoint.clone(),
            };
            ctx.remember(&place, &s.welcome.workspace.name, false)?;
            out.data["agent"] = public_json(&profile, ActorKind::Agent, &public);
            out.human += &format!("The agent uses its own key: WAR_PROFILE={profile} war inbox\n");
            Ok(out)
        }
        AgentCmd::Delegate {
            public_identity,
            name,
            grant,
        } => {
            let public = decode_identity(&public_identity)?;
            let s = ctx.session().await?;
            let mut out = change(ctx, &s, delegate(&s, public, name, grant)).await?;
            out.human += &on_the_other_machine(&s);
            Ok(out)
        }
        AgentCmd::Update {
            agent,
            name,
            can,
            expires,
            no_expiry,
        } => {
            let s = ctx.session().await?;
            let current = s.people.agent(&agent)?;
            let command = Command::UpdateAgent {
                identity_id: current.public.id.clone(),
                label: name.unwrap_or_else(|| current.label.clone()),
                capabilities: if can.is_empty() {
                    current.capabilities.clone()
                } else {
                    can.into_iter().map(Into::into).collect()
                },
                expires_at: match expires {
                    Some(after) => Some(s.now().saturating_add(millis(after))),
                    None if no_expiry => None,
                    None => current.expires_at,
                },
            };
            change(ctx, &s, command).await
        }
        AgentCmd::List => {
            let s = ctx.session().await?;
            let agents: Vec<_> = s.people.active_agents().collect();
            let mut human = String::new();
            for a in &agents {
                human += &format!(
                    "{}  {}\n",
                    line(&s.people.name(&a.member_id, None)),
                    render::identity(a, s.now())
                );
            }
            if agents.is_empty() {
                human = "No agents.\n".into();
            }
            Ok(Out::new(json!({ "agents": agents }), human))
        }
        AgentCmd::Rotate { name } => {
            let (profile, owner): (ProfileName, _) = (name.parse()?, ctx.profile_name()?);
            if keys()?.load(&profile)?.kind() != ActorKind::Agent {
                return Err(Error::usage(format!(
                    "`{profile}` is not an agent; use `war identity rotate`"
                )));
            }
            rotate(ctx, &profile, Some(&owner)).await
        }
        AgentCmd::Revoke { agent } => {
            let s = ctx.session().await?;
            let identity_id = s.people.agent(&agent)?.public.id.clone();
            change(ctx, &s, Command::RevokeIdentity { identity_id }).await
        }
    }
}

fn delegate(s: &Session, identity: PublicIdentity, label: String, grant: Grant) -> Command {
    Command::AuthorizeAgent {
        identity,
        label,
        capabilities: if grant.capabilities.is_empty() {
            Capability::all()
        } else {
            grant.capabilities.into_iter().map(Into::into).collect()
        },
        expires_at: grant
            .expires
            .map(|after| s.now().saturating_add(millis(after))),
    }
}

// ---------------------------------------------------------------- live and diagnostics

async fn watch(ctx: &Ctx, args: Watch) -> Result<()> {
    let kinds: Vec<ActivityKind> = args
        .kind
        .iter()
        .map(|k| {
            serde_json::from_value(json!(k))
                .map_err(|_| Error::usage(format!("unknown event kind {k:?}")))
        })
        .collect::<Result<_>>()?;
    // A separate one-shot session, because a watching client must read its events without pause.
    let s = ctx.session().await?;
    let task = match &args.task {
        Some(task) => Some(s.task_id(task).await?),
        None => None,
    };
    let Session {
        client: first,
        place,
        welcome,
        mut people,
        ..
    } = s;
    first.close().await;
    // Starting where the first session ended leaves no gap between the two.
    let since = args.since.unwrap_or(welcome.seq);
    let key = keys()?.load(&place.identity)?;
    let client = ctx
        .connect(
            &place,
            key,
            Start::Authenticate,
            Mode::Watch { since: Some(since) },
        )
        .await?;
    let mut updates = client.updates();
    let mut left = args.count;
    while let Some(update) = updates.next().await {
        let row = match update {
            Update::Event(event) => {
                for change in &event.changes {
                    people.update(change);
                }
                let a = &event.activity;
                let wanted = (kinds.is_empty() || kinds.contains(&a.kind))
                    && (task.is_none() || a.task_id == task);
                if !wanted {
                    continue;
                }
                let mut row = event_json(&event);
                render::settle(&mut row, client.server_now());
                people.annotate(&mut row);
                row["type"] = json!("event");
                row["op_id"] = json!(event.op_id);
                left = left.map(|n| n - 1);
                row
            }
            Update::Reset { seq } => json!({ "type": "resync", "seq": seq }),
            Update::Presence { .. } => continue,
            Update::Status(Status::Closed { error }) => {
                return Err(error.unwrap_or(war_client::Error::Closed).into());
            }
            Update::Status(status) => connection(&status),
        };
        print(&(json_line(&row) + "\n"))?;
        if left == Some(0) {
            client.close().await;
            return Ok(());
        }
    }
    Err(war_client::Error::Closed.into())
}

fn connection(status: &Status) -> Value {
    let (state, error, retry_in) = match status {
        Status::Ready => ("ready", None, None),
        Status::Connecting { error } => ("connecting", error.as_ref(), None),
        Status::Offline { error, retry_in } => ("offline", Some(error), Some(retry_in)),
        Status::Closed { error } => ("closed", error.as_ref(), None),
    };
    let mut row = json!({ "type": "connection", "state": state });
    if let Some(error) = error {
        row["error"] = json!(error.to_string());
    }
    if let Some(wait) = retry_in {
        row["retry_in_ms"] = json!(millis(*wait));
    }
    row
}

async fn diagnose(ctx: &Ctx) -> Result<Out> {
    // Without a workspace, the transport can still be checked.
    let (place, endpoint) = match ctx.place() {
        Ok(place) => {
            let endpoint = place.endpoint.clone();
            (Some(place), endpoint)
        }
        Err(e) if e.code == Code::NotConfigured => (None, ctx.endpoint(None)?),
        Err(e) => return Err(e),
    };
    let report = doctor(&endpoint).await;
    let mut data = json!(report);
    data["version"] = json!(env!("CARGO_PKG_VERSION"));
    data["development_build"] = json!(cfg!(feature = "insecure-loopback"));
    if !report.secure {
        let plain = || {
            Error::new(
                Code::Insecure,
                "this development connection is not encrypted",
            )
        };
        let error = report.error.map_or_else(plain, Error::from);
        return Err(Error {
            details: Some(Box::new(data)),
            ..error
        });
    }
    let tls = report.tls.as_ref().ok_or_else(unexpected)?;
    let mut human = format!(
        "server         {endpoint}\nprotocol       {}\nkey exchange   {}\ncipher         {}\ncertificate    verified\n",
        line(&tls.protocol),
        line(&tls.key_exchange),
        line(&tls.cipher_suite),
    );
    data["session"] = Value::Null;
    match place {
        None => human += "sign-in        not tested; no workspace is selected\n",
        Some(place) => {
            let signed_in = async {
                let key = keys()?.load(&place.identity)?;
                ctx.connect(&place, key, Start::Authenticate, Mode::Once)
                    .await
            };
            let client = signed_in.await.map_err(|e| Error {
                details: Some(Box::new(data.clone())),
                ..e
            })?;
            let w = client.welcome().ok_or_else(unexpected)?;
            human += &format!(
                "sign-in        {} in {}\n",
                line(&w.member.name),
                line(&w.workspace.name)
            );
            data["session"] = json!({
                "workspace_id": w.workspace.id,
                "member": w.member.name,
                "role": w.member.role,
                "kind": w.identity.kind,
                "capabilities": w.identity.capabilities,
                "seq": w.seq,
                "tls": client.tls(),
            });
        }
    }
    Ok(Out::new(data, human))
}

// ---------------------------------------------------------------- arguments to contract types

macro_rules! convert {
    ($from:ident => $to:ident { $($a:ident => $b:ident),+ }) => {
        impl From<$from> for $to {
            fn from(value: $from) -> Self {
                match value { $($from::$a => $to::$b),+ }
            }
        }
    };
}
convert!(RoleArg => Role { Member => Member, Admin => Admin });
convert!(CapabilityArg => Capability { Create => Create, Work => Work, Review => Review, Discuss => Discuss });
convert!(PriorityArg => Priority { Low => Low, Normal => Normal, High => High, Urgent => Urgent });
convert!(VerdictArg => Verdict { Approve => Approved, Changes => ChangesRequested, Comment => Commented });
convert!(StatusArg => TaskStatus {
    Open => Open, InProgress => InProgress, InReview => InReview, Done => Done, Cancelled => Cancelled
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invitation_cannot_choose_the_server() {
        let at = |s: &str| s.parse::<Endpoint>().unwrap();
        assert!(trusted(at("wss://war.example"), at("wss://WAR.example:443/")).is_ok());
        let refused = trusted(at("wss://war.example"), at("wss://evil.example")).unwrap_err();
        assert_eq!(refused.code, Code::Usage);
        assert!(refused.message.contains("--endpoint wss://evil.example"));
    }
}
