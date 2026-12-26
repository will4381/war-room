//! `war agent host`: the runtime protocol as single commands, for agents that have a shell and no local
//! runtime. Each changes only the caller's own host and runs, and starts no process.

use super::view::span;
use super::{CATEGORIES, act, board, choice, present, runs_in, unexpected};
use crate::output::{Code, Error, Out, Result, line};
use crate::render::word;
use crate::session::{Ctx, Session};
use clap::Subcommand;
use serde_json::{Value, json};
use war_core::ops::{
    Action, Board, Category, HEARTBEAT_MS, HOST_TTL_MS, Lease, Outcome, Run, RunStatus, Trigger,
};
use war_core::*;

const OUTCOMES: &[&str] = &["succeeded", "failed", "rejected", "timed-out", "stopped"];

#[derive(Subcommand)]
pub(crate) enum HostCmd {
    /// Announce this process, once per start. It takes work after that
    Register {
        /// Stable ID of this process [default: the operation ID]
        #[arg(long, value_name = "HOST")]
        id: Option<String>,
        /// Name that members see. Leave out anything private
        #[arg(long, value_name = "NAME")]
        label: String,
        /// Stay available between requests and suppress webhook deliveries while listening
        #[arg(long)]
        listening: bool,
        /// Runs at the same time, 1 to 16
        #[arg(long, value_name = "N", default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=16))]
        capacity: u32,
        /// Work this host accepts within its owner's permissions
        #[arg(long, value_delimiter = ',', value_parser = choice::<Category>(CATEGORIES), default_value = "work,review,question")]
        category: Vec<Category>,
        /// Checkouts it has, such as acme/app. Never paths
        #[arg(long, value_name = "NAME", value_delimiter = ',')]
        repo: Vec<String>,
        #[arg(long, value_name = "NAME", default_value = std::env::consts::OS)]
        platform: String,
        /// What executes the work, such as grok
        #[arg(
            long,
            value_name = "NAME",
            default_value = "",
            hide_default_value = true
        )]
        adapter: String,
        /// Optional public model name for this host. This never changes the runner.
        #[arg(long, value_name = "NAME")]
        model: Option<String>,
    },
    /// What waits for this agent and what it holds. Changes nothing
    Poll,
    /// Report that this host is alive, at least once a minute, and renew what it executes
    Heartbeat {
        host: String,
        /// A run whose process is alive now; repeat for several. A run that is not listed is not renewed
        #[arg(long, value_name = "RUN:RESERVATION", value_parser = lease)]
        running: Vec<Lease>,
        /// Finish what it has and take nothing new
        #[arg(long)]
        draining: bool,
    },
    /// Take one run exclusively, and claim its task or review
    Reserve {
        host: String,
        /// This run [default: the most urgent]
        run: Option<String>,
    },
    /// Ask for permission to execute. Begin only after this succeeds
    Start { run: String, reservation: String },
    /// Report how a run ended
    Finish {
        run: String,
        reservation: String,
        /// `stopped` confirms a stop, `rejected` and `timed-out` are not tried again
        #[arg(long, value_parser = choice::<Outcome>(OUTCOMES))]
        outcome: Outcome,
        #[arg(long, value_name = "CODE", allow_negative_numbers = true)]
        exit_code: Option<i32>,
        /// One line that members see. Results belong in `war submit`
        #[arg(
            long,
            value_name = "TEXT",
            default_value = "",
            hide_default_value = true
        )]
        note: String,
    },
}

pub(super) fn lease(value: &str) -> std::result::Result<Lease, String> {
    match value.split_once(':') {
        Some((run, reservation)) if is_valid_id(run) && is_valid_id(reservation) => Ok(Lease {
            run_id: run.into(),
            reservation_id: reservation.into(),
        }),
        _ => Err("use RUN:RESERVATION, as printed by `war agent host reserve`".into()),
    }
}

/// Whether the process of this lease may go on.
pub(super) fn keeps(board: &Board, host: &str, lease: &Lease, now: Millis) -> bool {
    board.runs.get(&lease.run_id).is_some_and(|run| {
        matches!(run.status, RunStatus::Reserved | RunStatus::Running)
            && run.reservation.as_ref().is_some_and(|r| {
                r.id == lease.reservation_id && r.host_id == host && now < r.expires_at
            })
    })
}

/// The command that shows what a run is about.
fn read_with(run: &Run) -> String {
    let n = run.task_number;
    match run.trigger {
        Trigger::ReviewRequested => format!("war task {n}   (review {})", line(&run.subject_id)),
        Trigger::QuestionAsked | Trigger::Answered => {
            format!("war task {n}   (question {})", line(&run.subject_id))
        }
        _ => format!("war task {n}"),
    }
}

pub(super) async fn run(ctx: &Ctx, action: HostCmd) -> Result<Out> {
    let s = ctx.session().await?;
    if s.people.me.is_human() {
        return Err(Error::new(
            Code::Denied,
            "only an agent can run a host; name its key with --profile",
        ));
    }
    let op_id = ctx.op_id();
    match action {
        HostCmd::Register {
            id,
            label,
            listening,
            capacity,
            category,
            repo,
            platform,
            adapter,
            model,
        } => {
            let host_id = id.unwrap_or_else(|| op_id.clone());
            let action = Action::RegisterHost {
                host_id: host_id.clone(),
                on_demand: !listening,
                label,
                platform,
                adapter,
                model,
                capacity,
                categories: category.into_iter().collect(),
                repos: repo.into_iter().collect(),
            };
            let human = format!(
                "Host {}\n  report with `war agent host heartbeat` every {}\n",
                line(&host_id),
                span(HEARTBEAT_MS)
            );
            let mut out = act(&s, &op_id, action, |_| human).await?;
            out.data["host_id"] = json!(host_id);
            timing(&mut out.data);
            Ok(out)
        }
        HostCmd::Poll => poll(&s).await,
        HostCmd::Heartbeat {
            host,
            running,
            draining,
        } => {
            let action = Action::Heartbeat {
                host_id: host.clone(),
                draining,
                running: running.clone(),
            };
            let mut out = act(&s, &op_id, action, |_| String::new()).await?;
            // The event only has what was renewed. The board also says what must stop.
            let (board, now) = (board(&s).await?, s.now());
            let mut rows = vec![];
            out.human = "Reported.\n".into();
            for lease in &running {
                let keep = keeps(&board, &host, lease, now);
                let run = board.runs.get(&lease.run_id);
                rows.push(json!({
                    "run_id": lease.run_id,
                    "reservation_id": lease.reservation_id,
                    "keep": keep,
                    "status": run.map(|r| r.status),
                    "stop": run.and_then(|r| r.stop.as_ref()),
                    "expires_at": run
                        .and_then(|r| r.reservation.as_ref())
                        .filter(|r| r.id == lease.reservation_id)
                        .map(|r| r.expires_at),
                }));
                let what = if keep {
                    "go on"
                } else {
                    "STOP this process now, then report `--outcome stopped`"
                };
                out.human += &format!("  {}: {what}\n", line(&lease.run_id));
            }
            out.data["runs"] = json!(rows);
            Ok(out)
        }
        HostCmd::Reserve { host, run } => {
            let action = Action::Reserve {
                host_id: host,
                run_id: run,
            };
            let mut taken = None;
            let mut out = act(&s, &op_id, action, |ack| {
                let mine = |r: &&Run| r.reservation.as_ref().is_some_and(|l| l.id == op_id);
                taken = runs_in(ack).find(mine).cloned();
                String::new()
            })
            .await?;
            let run = taken.ok_or_else(unexpected)?;
            out.human = format!(
                "Reserved #{} for up to {}\n  {}\n  war agent host start {} {}\n",
                run.task_number,
                span(run.reservation.as_ref().map_or(0, |r| r.max_run_ms)),
                read_with(&run),
                line(&run.id),
                line(&op_id)
            );
            out.data["run_id"] = json!(run.id);
            out.data["reservation_id"] = json!(op_id);
            out.data["claim_id"] = json!(run.claim_id);
            out.data["run"] = present(&s, &run);
            Ok(out)
        }
        HostCmd::Start { run, reservation } => {
            let action = Action::Start {
                run_id: run,
                reservation_id: reservation,
            };
            let human = "Started. You may execute it now; keep reporting heartbeats.\n";
            act(&s, &op_id, action, |_| human.into()).await
        }
        HostCmd::Finish {
            run,
            reservation,
            outcome,
            exit_code,
            note,
        } => {
            let action = Action::Finish {
                run_id: run.clone(),
                reservation_id: reservation,
                outcome,
                exit_code,
                note,
            };
            act(&s, &op_id, action, |ack| {
                let now = runs_in(ack).find(|r| r.id == run);
                let status = now.map_or("over".into(), |r| match r.status {
                    RunStatus::Queued => "queued again".into(),
                    status => word(status),
                });
                format!("Reported {}. The run is now {status}.\n", word(outcome))
            })
            .await
        }
    }
}

fn timing(data: &mut Value) {
    data["heartbeat_ms"] = json!(HEARTBEAT_MS);
    data["offline_after_ms"] = json!(HOST_TTL_MS);
}

async fn poll(s: &Session) -> Result<Out> {
    let (board, now) = (board(s).await?, s.now());
    let me = &s.people.me.identity_id;
    let key = &s.welcome.identity;
    let queued = board.queued_for(me, now);
    let all = board.runs.values();
    let active: Vec<&Run> = all
        .filter(|r| r.operator == *me && r.status.is_active())
        .collect();
    let state = board.operator_state(key, now);
    let mut human = format!(
        "{}: {} waiting, {} taken\n",
        word(state),
        queued.len(),
        active.len()
    );
    for run in &queued {
        human += &format!(
            "  #{} {}  {}\n",
            run.task_number,
            word(run.trigger),
            line(&run.id)
        );
    }
    for run in &active {
        human += &format!(
            "  #{} {}  {}\n",
            run.task_number,
            word(run.status),
            line(&run.id)
        );
    }
    let mut data = json!({ "state": state, "queued": queued, "active": active });
    timing(&mut data);
    Ok(Out::new(present(s, data), human))
}
