//! A live queue for decisions, questions and reviews. Workspace changes
//! and published reports stay available on a separate reading page.
use super::*;
use war_client::Destination as Link;
use war_core::{
    ActivityKind, Actor, InboxItem, InboxKind, State,
    intel::{self, Attention, Concern, Recap},
    ops::RunStatus,
    strategy::WaitingKind,
};

const PREVIEW: usize = 3;

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub(super) enum Group {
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
        let action = match self {
            Self::Request(_) => Button::new("recap", "Needs you").on_click(dispatch(ShowBriefing)),
            Self::Changes => Button::new("recap", "Updates").on_click(dispatch(ShowUpdates)),
        };
        div()
            .id("recap-shortcut")
            .layout_probe("catch-up")
            .child(action)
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
                WaitingKind::FollowUp => "A decision has work to approve.",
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

// The number in the title bar and the queue it opens must agree.
pub(super) fn requests<'a>(
    session: &Session,
    state: &State,
    queue: &'a [Attention],
) -> Vec<&'a Attention> {
    let reports = state.intel.latest_briefings();
    // An explicit review takes priority over the generic notice of the
    // same submission. A published report already has its own section.
    let reviews: HashSet<_> = queue
        .iter()
        .filter_map(|row| match row {
            Attention::Inbox(i) if i.kind == InboxKind::ReviewRequested => Some(&i.task_id),
            _ => None,
        })
        .collect();
    let mut attention: Vec<_> = queue
        .iter()
        .filter(|item| match item {
            Attention::Inbox(i) => match i.kind {
                InboxKind::Assigned => i.from.principal_id() != session.me().principal_id(),
                InboxKind::SubmissionReceived => {
                    let version = state.tasks.get(&i.task_id).map(|t| t.latest_version);
                    !reports
                        .iter()
                        .any(|b| b.task_id == i.task_id && Some(b.version) == version)
                        && !reviews.contains(&i.task_id)
                }
                kind => !kind.is_notification(),
            },
            _ => true,
        })
        .collect();
    attention.sort_by_key(|item| match item {
        Attention::Inbox(i) if i.blocking => 0,
        Attention::Strategy(_) => 1,
        Attention::Run { .. } => 2,
        Attention::PullRequest { .. } => 3,
        Attention::Inbox(_) => 4,
    });

    attention
}

enum Destination {
    Task(Id),
    Link(Link),
    Record(Id),
    Operators,
    Activity,
}

/// Keep the person and the time in a fixed column so the subjects and
/// actions line up, even when a question takes two lines.
struct Source {
    face: Face,
    name: SharedString,
    at: String,
}

impl Source {
    fn new(scene: &Scene<'_>, actor: &Actor, at: i64) -> Self {
        Self {
            face: Face::actor(actor),
            name: scene.session.who(scene.state, actor),
            at: time::short(at),
        }
    }
}

struct Message {
    glyph: Icon,
    tint: gpui::Rgba,
    title: String,
    context: String,
    source: Option<Source>,
    action: Option<&'static str>,
}

impl Message {
    fn inbox(scene: &Scene<'_>, i: &InboxItem) -> Self {
        let question = scene.state.questions.get(&i.subject_id);
        let mut title = i.title.clone();
        let mut context = format!("#{}", i.task_number);
        let (glyph, tint, kind, verb) = match i.kind {
            InboxKind::QuestionAsked | InboxKind::QuestionAnswered => {
                let answered = i.kind == InboxKind::QuestionAnswered;
                if let Some(q) = question {
                    let body = if answered {
                        q.answer.as_ref().map(|a| a.body.as_str())
                    } else {
                        Some(q.body.as_str())
                    };
                    if let Some(excerpt) = body
                        .map(|s| lists::excerpt(s, 190))
                        .filter(|s| !s.is_empty())
                    {
                        title = excerpt;
                        context.push_str(&format!("  {}", i.title));
                    }
                }
                if answered {
                    (Icon::Reply, color::SUCCESS, "Answered", "Read answer")
                } else if i.blocking {
                    (Icon::ChatDots, color::ACTION, "Blocking question", "Answer")
                } else {
                    (Icon::ChatDots, color::LINK, "Question", "Answer")
                }
            }
            InboxKind::ReviewRequested => (Icon::Eye, color::REVIEW, "Review requested", "Review"),
            InboxKind::ReviewCompleted => {
                let (tint, kind) = match scene
                    .state
                    .reviews
                    .get(&i.subject_id)
                    .and_then(|r| r.outcome.as_ref())
                    .map(|o| o.verdict)
                {
                    Some(war_core::Verdict::Approved) => (color::SUCCESS, "Approved"),
                    Some(war_core::Verdict::ChangesRequested) => {
                        (color::ACTION, "Changes requested")
                    }
                    _ => (color::MUTED, "Reviewed"),
                };
                (Icon::Eye, tint, kind, "Read review")
            }
            InboxKind::SubmissionReceived => {
                (Icon::FileText, color::LINK, "Work submitted", "Check work")
            }
            InboxKind::Assigned => (
                Icon::ListChecks,
                color::TEXT,
                "Assigned to you",
                "Open task",
            ),
        };
        Self {
            glyph,
            tint,
            title,
            context: format!("{kind} · {context}"),
            source: Some(Source::new(scene, &i.from, i.at)),
            action: Some(verb),
        }
    }

    fn draw(self, session: &Session, base: Stateful<Div>, compact: bool) -> Stateful<Div> {
        let Self {
            glyph,
            tint,
            title,
            context,
            source,
            action,
        } = self;
        let mut label = format!("{title} · {context}");
        if let Some(source) = &source {
            label.push_str(&format!(" · {} · {}", source.name, source.at));
        }
        if let Some(verb) = action {
            label.push_str(&format!(" · {verb}"));
        }
        let mark = div()
            .flex_none()
            .size(px(34.))
            .rounded(px(9.))
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(tint).opacity(0.09))
            .child(icon(glyph, tint).size(px(17.)));
        let subject = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .type_prose()
                    .line_height(px(20.))
                    .line_clamp(if compact { 1 } else { 2 })
                    .overflow_hidden()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                one_line("context", context)
                    .type_label()
                    .text_color(color::MUTED),
            );
        let author = div()
            .flex_none()
            .w(px(174.))
            .flex()
            .items_center()
            .gap(px(9.))
            .when_some(source, |el, person| {
                el.child(person.face.draw(session, 26.)).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(one_line("source", person.name).type_body())
                        .child(div().type_label().text_color(color::MUTED).child(person.at)),
                )
            });
        base.aria_label(label)
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(14.))
            .child(mark)
            .child(subject)
            .child(author)
            .when_some(action, |el, verb| {
                let urgent = tint == color::ACTION;
                el.child(
                    div()
                        .flex_none()
                        .w(px(112.))
                        .h(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .type_body()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(if urgent { color::ACTION } else { color::TEXT })
                        .bg(if urgent {
                            Hsla::from(color::ACTION).opacity(0.11)
                        } else {
                            color::CONTROL.into()
                        })
                        .rounded(RADIUS)
                        .child(verb),
                )
            })
    }
}

/// Use the same visual language in the searchable, virtualized list. Its
/// fixed row height leaves one line for the subject and one for context.
pub(super) fn message(
    scene: &Scene<'_>,
    i: &InboxItem,
    index: usize,
    selected: bool,
) -> Stateful<Div> {
    let base = war_ui::row(("row", index), selected)
        .h_full()
        .px(px(12.))
        .when(i.acked && !i.blocking, |el| el.text_color(color::MUTED));
    Message::inbox(scene, i).draw(scene.session, base, true)
}

fn entry(
    index: &mut usize,
    message: Message,
    target: Destination,
    session: &Session,
    cx: &Context<Room>,
) -> Stateful<Div> {
    *index += 1;
    let base = div()
        .id(("recap-entry", *index))
        .role(gpui::Role::Button)
        .focusable()
        .tab_stop(true)
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|el| el.border_color(color::ACTION))
        .hover(|el| el.bg(color::FRAME))
        .rounded(px(9.))
        .py(px(12.))
        .px(px(11.));
    message.draw(session, base, false).on_click(cx.listener(
        move |room, _, window, cx| match &target {
            Destination::Task(id) => room.show_task(id.clone(), window, cx),
            Destination::Link(link) => room.navigate(link.clone(), window, cx),
            Destination::Record(id) => room.go_map(Some(id.clone()), window, cx),
            Destination::Operators => room.go_operators(None, window, cx),
            Destination::Activity => room.go(View::Activity, window, cx),
        },
    ))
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

/// There is one focus target per request. The verb is part of the same row,
/// so opening an item can never cast a vote, approve a review or retry a run.
fn request(
    index: &mut usize,
    item: &Attention,
    scene: &Scene<'_>,
    cx: &Context<Room>,
) -> Stateful<Div> {
    let state = scene.state;
    let (message, dest) = match item {
        Attention::Inbox(i) => {
            let link = match i.kind {
                InboxKind::Assigned | InboxKind::SubmissionReceived => Link::Task(i.task_number),
                _ => Link::Entry(i.task_number, i.subject_id.clone()),
            };
            (Message::inbox(scene, i), Destination::Link(link))
        }
        Attention::Strategy(w) => {
            let (glyph, tint, detail, verb) = match w.kind {
                WaitingKind::Vote => (Icon::GitBranch, color::LINK, "Decision", "Decide"),
                WaitingKind::Disagreement => {
                    (Icon::GitBranch, color::ACTION, "Votes differ", "Compare")
                }
                WaitingKind::FollowUp => (
                    Icon::ListChecks,
                    color::LINK,
                    "Proposed next steps",
                    "Review",
                ),
                WaitingKind::Finding => {
                    (Icon::Search, color::LINK, "Investigation", "Share findings")
                }
                WaitingKind::Comparison => {
                    (Icon::BookOpen, color::REVIEW, "Findings are in", "Compare")
                }
                WaitingKind::Proposal => {
                    (Icon::Network, color::LINK, "Proposed objective", "Review")
                }
            };
            let board = &state.strategy;
            let source = match w.kind {
                WaitingKind::Proposal => board
                    .objectives
                    .get(&w.id)
                    .map(|o| Source::new(scene, &o.created_by, o.created_at)),
                WaitingKind::Finding | WaitingKind::Comparison => board
                    .investigations
                    .get(&w.id)
                    .map(|i| Source::new(scene, &i.created_by, i.created_at)),
                _ => board
                    .decisions
                    .get(&w.id)
                    .map(|d| Source::new(scene, &d.created_by, d.created_at)),
            };
            (
                Message {
                    glyph,
                    tint,
                    title: w.title.clone(),
                    context: detail.into(),
                    source,
                    action: Some(verb),
                },
                Destination::Record(w.id.clone()),
            )
        }
        Attention::PullRequest {
            pr,
            title,
            task_id,
            verified_at,
            concerns,
        } => {
            let report = state.intel.pull_request(pr);
            let context = if report.is_some_and(|p| p.restored) {
                format!("{pr} · Restored report needs verification")
            } else {
                let reason = if concerns.contains(&Concern::Outdated) {
                    "Outdated report"
                } else {
                    pr_reason(concerns)
                };
                format!("{pr} · {reason} · Checked {}", time::short(*verified_at))
            };
            let source = report.map(|p| Source::new(scene, &p.reported_by, p.reported_at));
            (
                Message {
                    glyph: Icon::GitPullRequest,
                    tint: color::REVIEW,
                    title: title.clone(),
                    context,
                    source,
                    action: Some("Check PR"),
                },
                Destination::Task(task_id.clone()),
            )
        }
        Attention::Run {
            task_number,
            task_id,
            status,
            operator,
            at,
            ..
        } => {
            let why = match status {
                RunStatus::Held => "Paused for review",
                RunStatus::Lost => "No response · Check the result before retrying",
                _ => "Couldn’t finish",
            };
            let title = state
                .tasks
                .get(task_id)
                .map_or_else(|| format!("Task #{task_number}"), |t| t.title.clone());
            let source = Some(Source {
                face: Face::Agent(operator.clone()),
                name: state
                    .identities
                    .get(operator)
                    .map_or_else(|| "Agent".into(), |agent| agent.label.clone().into()),
                at: time::short(*at),
            });
            (
                Message {
                    glyph: Icon::Bot,
                    tint: color::ACTION,
                    title,
                    context: why.into(),
                    source,
                    action: Some("View activity"),
                },
                Destination::Operators,
            )
        }
    };
    entry(index, message, dest, scene.session, cx)
}

impl Room {
    pub(super) fn show_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.surface, Some(Surface::Briefing { .. })) {
            self.go_briefing(window, cx);
        } else {
            crate::audio::play(crate::audio::Cue::Select, cx);
        }
        if let Some(Surface::Briefing {
            updates, scroll, ..
        }) = &mut self.surface
        {
            *updates = true;
            scroll.set_offset(point(px(0.), px(0.)));
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    pub(super) fn briefing(
        &self,
        scroll: &gpui::ScrollHandle,
        recap: &Recap,
        expanded: &HashSet<Group>,
        updates: bool,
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
        let title = if updates { "Updates" } else { "Needs you" };
        let mut page = div()
            .w_full()
            .min_w_0()
            .px(crate::look::QUEUE_INSET)
            .pt(px(20.))
            .pb(px(48.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .mb(px(14.))
                    .child(
                        div()
                            .id("heading")
                            .role(gpui::Role::Heading)
                            .aria_label(title)
                            .type_display()
                            .flex_1()
                            .child(title),
                    )
                    .when(!updates, |el| {
                        el.child(
                            Button::new("all", "All messages").on_click(dispatch(Go(View::Inbox))),
                        )
                        .child(Button::new("updates", "Updates").on_click(dispatch(ShowUpdates)))
                    })
                    .when(updates, |el| {
                        el.child(
                            Button::new("all", "All messages")
                                .text()
                                .on_click(dispatch(Go(View::Inbox))),
                        )
                        .child(
                            Button::new("activity-log", "Activity")
                                .text()
                                .on_click(dispatch(Go(View::Activity))),
                        )
                        .child(
                            Button::new("requests", "Needs you").on_click(dispatch(ShowBriefing)),
                        )
                    }),
            );
        let viewport = div()
            .id("briefing")
            .layout_probe("briefing")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(scroll);
        if !updates {
            if self.waiting.is_empty() {
                page = page.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .pt(px(66.))
                        .gap(px(18.))
                        .child(mark_reveal("caught-up", px(78.), color::MUTED))
                        .child(div().type_title().child("You’re all caught up."))
                        .child(
                            Button::new("back-to-tasks", "View tasks")
                                .on_click(dispatch(Go(View::Tasks))),
                        ),
                );
            } else {
                page = page.children(
                    self.waiting
                        .iter()
                        .map(|item| request(&mut index, item, &scene, cx)),
                );
            }
            return viewport.child(page);
        }

        let reports = state.intel.latest_briefings();
        // Present one timeline across the workspace. Keep a published report
        // in one place instead of also listing it as a task submission.
        let mut changes: Vec<_> = [&recap.updates, &recap.strategy, &recap.operators]
            .into_iter()
            .flat_map(|s| &s.items)
            .map(|change| &change.latest)
            .filter(|a| match a.kind {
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
                let (glyph, title, context) =
                    if let Some((action, subject)) = lists::strategy_change(a) {
                        (Icon::Network, subject.to_owned(), action.to_owned())
                    } else if a.kind == ActivityKind::Operator {
                        let task = a.task_id.as_ref().and_then(|id| state.tasks.get(id));
                        let title = task.map_or("Agent activity", |task| task.title.as_str());
                        (Icon::Bot, title.to_owned(), a.detail.clone())
                    } else {
                        let actor = session.who(&state, &a.actor);
                        let title = format!("{actor} {} {}", scene.phrase(a), a.detail);
                        let context = a
                            .task_id
                            .as_ref()
                            .and_then(|id| state.tasks.get(id))
                            .map_or_else(
                                || "Workspace".to_string(),
                                |task| format!("Task #{}", task.number),
                            );
                        (Icon::Activity, title.trim().to_owned(), context)
                    };
                let message = Message {
                    glyph,
                    tint: color::MUTED,
                    title,
                    context,
                    source: Some(Source::new(&scene, &a.actor, a.at)),
                    action: None,
                };
                entry(&mut index, message, target, session, cx)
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
                    Message {
                        glyph: Icon::BookOpen,
                        tint: color::LINK,
                        title: b.title.clone(),
                        context: lists::excerpt(&b.summary, 190),
                        source: Some(Source::new(&scene, &b.author, b.published_at)),
                        action: Some("Read report"),
                    },
                    state.tasks.get(&b.task_id).map_or_else(
                        || Destination::Task(b.task_id.clone()),
                        |task| Destination::Link(Link::Revision(task.number, b.version)),
                    ),
                    session,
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
                    .child("No new updates."),
            );
        }
        viewport.child(page)
    }
}
