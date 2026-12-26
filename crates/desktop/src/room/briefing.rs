//! Catch up from Inbox. A report is a document somebody wrote. The catch-up
//! view combines live requests with changes since the last visit.
use super::*;
use war_client::Destination as Link;
use war_core::{
    ActivityKind, InboxKind, State,
    intel::{self, Attention, Concern, Recap},
    ops::RunStatus,
    strategy::WaitingKind,
};

const PREVIEW: usize = 3;

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub(super) enum Group {
    Requests,
    Changes,
    Reports,
}

#[derive(Clone, Copy)]
pub(super) enum Shortcut {
    Request(&'static str),
    Changes,
}

impl Shortcut {
    pub(super) fn button(self) -> Stateful<Div> {
        let hint_text = match self {
            Self::Request(reason) => reason,
            Self::Changes => "See what changed since your last visit.",
        };
        hint(
            format!("{hint_text}  ⇧⌘B"),
            Button::new("recap", "Catch up").on_click(dispatch(ShowBriefing)),
        )
        .layout_probe("catch-up")
    }
}

pub(super) fn shortcut(session: &Session, state: &State) -> Option<Shortcut> {
    // No ordinary inbox rows here. They are already on screen. Reuse the
    // same rules as the CLI for unresolved agent runs and PR reports.
    let has_work = !state.strategy.objectives.is_empty()
        || !state.strategy.investigations.is_empty()
        || !state.strategy.decisions.is_empty()
        || !state.intel.pull_requests.is_empty()
        || !state.ops.runs.is_empty();
    if has_work
        && let Some(item) = intel::summarize(state, vec![], session.me(), state.seq, session.now())
            .attention
            .into_iter()
            .next()
    {
        let reason = match item {
            Attention::Strategy(w) => match w.kind {
                WaitingKind::Vote => "A decision needs your vote.",
                WaitingKind::Disagreement => "You and a teammate chose different options.",
                WaitingKind::Finding => "An investigation needs your findings.",
                WaitingKind::Comparison => "Your team’s findings are ready to compare.",
                WaitingKind::Proposal => "An objective needs your approval.",
            },
            Attention::PullRequest { .. } => "A pull request needs another look.",
            Attention::Run { .. } => "An agent needs your attention.",
            Attention::Inbox(_) => unreachable!("no inbox supplied"),
        };
        return Some(Shortcut::Request(reason));
    }
    let seq = session.since_last_visit(state)?;
    state
        .activity
        .iter()
        .rev()
        .take_while(|a| a.seq > seq)
        .any(|a| !a.kind.is_noise() && a.actor.principal_id() != session.me().principal_id())
        .then_some(Shortcut::Changes)
}

pub(super) fn recap(session: &Session, state: &State) -> Box<Recap> {
    let since = session
        .since_last_visit(state)
        .or_else(|| intel::last_action(state, session.me()))
        .unwrap_or(0);
    Box::new(intel::recap(state, session.me(), since, session.now()))
}

enum Destination {
    Task(Id),
    Link(Link),
    Record(Id),
    Operators,
    Activity,
}

fn entry(
    index: &mut usize,
    title: impl Into<SharedString>,
    line: impl Into<SharedString>,
    target: Destination,
    cx: &Context<Room>,
) -> Stateful<Div> {
    *index += 1;
    let (title, line) = (title.into(), line.into());
    div()
        .id(("recap-entry", *index))
        .role(gpui::Role::Button)
        .aria_label(format!("{title} — {line}"))
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|el| el.border_color(color::ACTION))
        .hover(|el| el.bg(color::HOVER))
        .rounded(RADIUS)
        .mx(px(-9.))
        .py(px(7.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(one_line("title", title).type_body())
                .child(
                    one_line("detail", line)
                        .type_label()
                        .text_color(color::MUTED),
                ),
        )
        .child(
            icon(Icon::ChevronRight, color::FAINT)
                .size(GLYPH)
                .flex_none(),
        )
        .on_click(cx.listener(move |room, _, window, cx| match &target {
            Destination::Task(id) => room.show_task(id.clone(), window, cx),
            Destination::Link(link) => room.navigate(link.clone(), window, cx),
            Destination::Record(id) => room.go_map(Some(id.clone()), window, cx),
            Destination::Operators => room.go_operators(None, window, cx),
            Destination::Activity => room.go(View::Activity, window, cx),
        }))
}

/// Expansion belongs to the rows beside it. Showing older changes shouldn't
/// also reveal twenty more inbox items above the reader's current position.
fn section(
    group: Group,
    title: &'static str,
    rows: impl ExactSizeIterator<Item = Stateful<Div>>,
    expanded: &HashSet<Group>,
    cx: &Context<Room>,
) -> Div {
    let count = rows.len();
    let open = expanded.contains(&group);
    let limit = if open { count } else { PREVIEW };
    let heading = div()
        .id(title)
        .role(gpui::Role::Heading)
        .aria_label(title)
        .type_title()
        .flex_1()
        .child(title);
    div()
        .mt(px(26.))
        .child(
            div()
                .flex()
                .items_center()
                .mb(px(6.))
                .min_h(px(28.))
                .child(heading)
                .when(count > PREVIEW, |el| {
                    let label = if open {
                        "Show less".to_owned()
                    } else {
                        format!("Show {} more", count - PREVIEW)
                    };
                    el.child(
                        Button::new(("expand", group as usize), label)
                            .text()
                            .on_click(cx.listener(move |room, _, _, cx| {
                                if let Some(Surface::Briefing { expanded, .. }) = &mut room.surface
                                {
                                    if !expanded.insert(group) {
                                        expanded.remove(&group);
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                }),
        )
        .children(rows.take(limit))
}

fn pr_reason(concerns: &[Concern]) -> &'static str {
    if concerns.contains(&Concern::Conflicts) {
        "Resolve merge conflicts"
    } else if concerns.contains(&Concern::ChecksFailing) {
        "Review the failed checks"
    } else if concerns.contains(&Concern::ChangesRequested) {
        "Address the requested changes"
    } else {
        "Review the latest commit"
    }
}

impl Room {
    pub(super) fn briefing(
        &self,
        scroll: &gpui::ScrollHandle,
        recap: &Recap,
        expanded: &HashSet<Group>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let session = self.session.read(cx);
        let state = session.state();
        let scene = Scene {
            session,
            state: &state,
            now: session.now(),
            live: &self.live,
        };
        let mut index = 0;
        let mut page = crate::look::column(px(40.)).py(px(32.)).child(
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .id("heading")
                        .role(gpui::Role::Heading)
                        .aria_label("Catch up")
                        .type_heading()
                        .flex_1()
                        .child("Catch up"),
                )
                .child(
                    Button::new("back", "Back")
                        .key("esc")
                        .on_click(dispatch(Back)),
                ),
        );

        let reports = state.intel.latest_briefings();
        // An explicit review takes priority over the generic notice of the
        // same submission. A published report already has its own section.
        let mut attention: Vec<_> = recap
            .attention
            .iter()
            .filter(|item| match item {
                Attention::Inbox(i) => match i.kind {
                    InboxKind::Assigned => i.from.principal_id() != session.me().principal_id(),
                    InboxKind::SubmissionReceived => {
                        let version = state.tasks.get(&i.task_id).map(|t| t.latest_version);
                        !reports.iter().any(|b| b.task_id == i.task_id && Some(b.version) == version)
                            && !recap.attention.iter().any(|row| matches!(row,
                                Attention::Inbox(r) if r.kind == InboxKind::ReviewRequested && r.task_id == i.task_id
                            ))
                    }
                    kind => !kind.is_notification(),
                },
                _ => true,
            })
            .collect();
        attention.sort_by_key(|item| match item {
            Attention::Strategy(_) => 0,
            Attention::Inbox(i) if i.blocking => 1,
            Attention::Run { .. } => 2,
            Attention::PullRequest { .. } => 3,
            Attention::Inbox(_) => 4,
        });

        // Keep a teammate's update beside the request for the same decision
        // or objective. This also avoids a second link to the same record.
        let requested: HashSet<_> = attention
            .iter()
            .filter_map(|item| match item {
                Attention::Strategy(w) => Some(&w.id),
                _ => None,
            })
            .collect();
        if !attention.is_empty() {
            let rows = attention.into_iter().map(|item| match item {
                Attention::Inbox(i) => {
                    let who = session.who(&state, &i.from);
                    let (reason, target) = match i.kind {
                        InboxKind::QuestionAsked => {
                            let urgency = if i.blocking {
                                " · Work is blocked"
                            } else {
                                ""
                            };
                            (
                                format!("Answer {who}’s question{urgency}"),
                                Destination::Link(Link::Entry(i.task_number, i.subject_id.clone())),
                            )
                        }
                        InboxKind::ReviewRequested => (
                            format!("Review requested by {who}"),
                            Destination::Link(Link::Entry(i.task_number, i.subject_id.clone())),
                        ),
                        // SubmissionReceived names the task, not an entry.
                        InboxKind::SubmissionReceived
                            if let Some(t) = state.tasks.get(&i.task_id) =>
                        {
                            (
                                format!("Read {who}’s submission"),
                                Destination::Link(Link::Revision(i.task_number, t.latest_version)),
                            )
                        }
                        _ => (
                            scene.reason(i).1.to_string(),
                            Destination::Task(i.task_id.clone()),
                        ),
                    };
                    entry(&mut index, i.title.clone(), reason, target, cx)
                }
                Attention::Strategy(w) => {
                    let reason = match w.kind {
                        WaitingKind::Vote => "Choose an option",
                        WaitingKind::Disagreement => {
                            "Your votes differ. Review the options together."
                        }
                        WaitingKind::Finding => "Share your findings",
                        WaitingKind::Comparison => "Compare the findings",
                        WaitingKind::Proposal => "Review this proposed objective",
                    };
                    let change = recap
                        .strategy
                        .items
                        .iter()
                        .map(|update| &update.latest)
                        .find(|a| a.subject_id == w.id);
                    let detail = match change {
                        Some(a) if let Some((action, _)) = lists::strategy_change(a) => {
                            let who = session.who(&state, &a.actor);
                            let by = if action == "Voted privately" {
                                format!("{who} voted privately")
                            } else {
                                format!("{action} · {who}")
                            };
                            format!("{reason} · {by} · {}", time::short(a.at))
                        }
                        _ => reason.to_owned(),
                    };
                    entry(
                        &mut index,
                        w.title.clone(),
                        detail,
                        Destination::Record(w.id.clone()),
                        cx,
                    )
                }
                Attention::PullRequest {
                    pr,
                    title,
                    task_id,
                    verified_at,
                    concerns,
                } => {
                    let reason = if state.intel.pull_request(pr).is_some_and(|p| p.restored) {
                        "Verify the report restored from backup".to_owned()
                    } else if concerns.contains(&Concern::Outdated) {
                        format!(
                            "Check the latest status · last checked {}",
                            time::short(*verified_at)
                        )
                    } else {
                        format!(
                            "{} · last checked {}",
                            pr_reason(concerns),
                            time::short(*verified_at)
                        )
                    };
                    entry(
                        &mut index,
                        format!("{pr} · {title}"),
                        reason,
                        Destination::Task(task_id.clone()),
                        cx,
                    )
                }
                Attention::Run {
                    task_number,
                    task_id,
                    status,
                    note,
                    ..
                } => {
                    let reason = match status {
                        RunStatus::Held => "Agent paused for your review",
                        RunStatus::Lost => {
                            "Agent stopped responding. Check the result before retrying."
                        }
                        _ => "Agent couldn’t finish this task",
                    };
                    let title = state
                        .tasks
                        .get(task_id)
                        .map_or_else(|| format!("Task #{task_number}"), |t| t.title.clone());
                    let detail = if note.is_empty() {
                        reason.to_string()
                    } else {
                        format!("{reason} · {note}")
                    };
                    entry(&mut index, title, detail, Destination::Operators, cx)
                }
            });
            page = page.child(section(
                Group::Requests,
                "Waiting for you",
                rows,
                expanded,
                cx,
            ));
        }

        // Present one timeline across the workspace. Keep a published report
        // in one place instead of also listing it as a task submission.
        let mut changes: Vec<_> = [&recap.updates, &recap.strategy, &recap.operators]
            .into_iter()
            .flat_map(|s| &s.items)
            .map(|change| &change.latest)
            .filter(|a| match a.kind {
                ActivityKind::Strategy => !requested.contains(&a.subject_id),
                ActivityKind::WorkSubmitted => state.intel.briefing(&a.subject_id).is_none(),
                _ => true,
            })
            .collect();
        changes.sort_by_key(|a| std::cmp::Reverse(a.seq));
        if !changes.is_empty() {
            let name = if session.since_last_visit(&state).is_some() {
                "Since your last visit"
            } else {
                "Recent changes"
            };
            let rows = changes.into_iter().map(|a| {
                let target = match a.kind {
                    ActivityKind::Operator => Destination::Operators,
                    ActivityKind::Strategy if a.task_id.is_none() => {
                        Destination::Record(a.subject_id.clone())
                    }
                    _ => a
                        .task_id
                        .clone()
                        .map_or(Destination::Activity, Destination::Task),
                };
                let actor = session.who(&state, &a.actor);
                let at = time::short(a.at);
                let (title, detail) = if let Some((action, subject)) = lists::strategy_change(a) {
                    (subject.to_owned(), format!("{actor} · {action} · {at}"))
                } else if a.kind == ActivityKind::Operator {
                    let task = a.task_id.as_ref().and_then(|id| state.tasks.get(id));
                    let title = task.map_or("Agent activity", |task| task.title.as_str());
                    (title.to_owned(), format!("{actor} · {} · {at}", a.detail))
                } else {
                    let title = format!("{actor} {} {}", scene.phrase(a), a.detail);
                    (title.trim().to_owned(), at)
                };
                entry(&mut index, title, detail, target, cx)
            });
            page = page.child(section(Group::Changes, name, rows, expanded, cx));
        }
        if !recap.complete {
            page = page.child(
                div()
                    .mt(px(12.))
                    .type_label()
                    .text_color(color::MUTED)
                    .child("Some older changes aren’t shown here. ")
                    .child(
                        Button::new("activity", "Open Activity")
                            .text()
                            .on_click(dispatch(Go(View::Activity))),
                    ),
            );
        }
        if !reports.is_empty() {
            let rows = reports.into_iter().map(|b| {
                entry(
                    &mut index,
                    b.title.clone(),
                    format!(
                        "{} · {} · {}",
                        session.who(&state, &b.author),
                        time::short(b.published_at),
                        b.summary
                    ),
                    state.tasks.get(&b.task_id).map_or_else(
                        || Destination::Task(b.task_id.clone()),
                        |task| Destination::Link(Link::Revision(task.number, b.version)),
                    ),
                    cx,
                )
            });
            page = page.child(section(Group::Reports, "Team reports", rows, expanded, cx));
        }
        if index == 0 && recap.complete {
            page = page.child(
                div()
                    .mt(px(24.))
                    .text_color(color::MUTED)
                    .child("You’re all caught up."),
            );
        }
        div()
            .id("briefing")
            .layout_probe("briefing")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .child(page)
    }
}
