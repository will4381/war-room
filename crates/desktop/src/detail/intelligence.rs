//! A report has a reporter, observation time and commit. A review of another
//! commit remains useful context, but it never counts as approval of this one.

use super::*;
use crate::keys::{FromBriefing, InspectRecord};
use war_core::{
    Verdict,
    intel::{Briefing, Concern, Mergeable, PrRef, PrState, PullRequest, Reference},
};

fn pr_link(id: impl Into<gpui::ElementId>, pr: &PrRef) -> gpui::Stateful<Div> {
    let url = pr.url();
    div()
        .id(id)
        .role(Role::Link)
        .aria_label(pr.to_string())
        .aria_description(url.clone())
        .tooltip(war_ui::tooltip(url.clone()))
        .tab_index(0)
        .cursor_pointer()
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(3.))
        .text_color(color::LINK)
        .hover(|s| s.underline())
        .focus_visible(|s| s.underline())
        .child(div().min_w_0().child(pr.to_string()))
        .child(war_ui::icon(Icon::ArrowUpRight, color::LINK).size(px(12.)))
        .on_click(move |_, _, cx| crate::reader::activate(&url, cx))
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(8).collect()
}

fn checks(report: &PullRequest) -> String {
    let Some(checks) = report.checks.as_ref() else {
        return "Not reported".into();
    };
    let parts = [
        (checks.passed, "passed"),
        (checks.failed, "failed"),
        (checks.pending, "pending"),
        (checks.skipped, "skipped"),
    ];
    let mut summary = parts
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, word)| format!("{n} {word}"))
        .collect::<Vec<_>>()
        .join(" · ");
    if summary.is_empty() {
        summary = "No checks".into();
    }
    if !checks.failing.is_empty() {
        summary.push_str(&format!(" ({})", checks.failing.join(", ")));
    }
    if let Some(at) = report.checks_at
        && at != report.verified_at
    {
        summary.push_str(&format!(" · checked {}", time::short(at)));
    }
    summary
}

fn reviews(report: &PullRequest) -> String {
    if report.reviews_at.is_none() {
        return "Not reported".into();
    }
    if report.reviews.is_empty() {
        return "No reviews".into();
    }
    let mut results = report
        .reviews
        .iter()
        .map(|review| {
            let (verdict, about) = match review.verdict {
                Verdict::Approved => ("approved", "a different commit"),
                Verdict::ChangesRequested => ("requested changes", "to a different commit"),
                Verdict::Commented => ("commented", "on a different commit"),
            };
            let mut result = format!("{} {verdict}", review.reviewer);
            if report.is_stale(review) {
                result.push_str(&format!(" {about} ({})", short_sha(&review.sha)));
            }
            result
        })
        .collect::<Vec<_>>()
        .join(" · ");
    if let Some(at) = report.reviews_at
        && at != report.verified_at
    {
        results.push_str(&format!(" · checked {}", time::short(at)));
    }
    results
}

/// Show just the change and, if necessary, the reason to open the report.
/// Never promote a stale observation to a current GitHub status.
fn summary(report: &PullRequest, concerns: &[Concern]) -> Option<(&'static str, Rgba)> {
    let concern = if report.restored || concerns.contains(&Concern::Outdated) {
        Concern::Outdated
    } else {
        *concerns.first()?
    };
    let label = match concern {
        Concern::Conflicts => "Merge conflicts",
        Concern::ChecksFailing => "Checks failed",
        Concern::ChangesRequested => "Changes requested",
        Concern::StaleReviews => "Outdated review",
        Concern::WaitingOnDependency => "Waiting on a PR",
        Concern::Outdated => "Needs verification",
    };
    Some((
        label,
        if concern.is_actionable() {
            color::ACTION
        } else {
            color::MUTED
        },
    ))
}

impl Detail {
    pub(super) fn report(
        &self,
        index: usize,
        report: &PullRequest,
        state: &State,
        session: &Session,
        cx: &Context<Self>,
    ) -> Div {
        use war_ui::icon;
        let pr = report.pr.clone();
        let expanded = self.expanded_reports.contains(&pr);
        let concerns = report.concerns(&state.intel, session.now());
        let note = summary(report, &concerns);
        let title = format!("{} · {}", pr, report.title);
        let name = match note {
            Some((reason, _)) => format!("Pull request {title} · {reason}"),
            None => format!("Pull request {title}"),
        };
        let arrow = if expanded {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        let toggle = div()
            .id("report")
            .role(Role::Button)
            .aria_label(name)
            .aria_expanded(expanded)
            .tab_index(0)
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(7.))
            .h(px(30.))
            .mx(px(-7.))
            .px(px(7.))
            .rounded(RADIUS)
            .text_color(color::MUTED)
            .hover(|s| s.bg(color::HOVER).text_color(color::TEXT))
            .focus_visible(|s| s.bg(color::CONTROL).text_color(color::TEXT))
            .tooltip(war_ui::tooltip(title))
            .child(icon(Icon::GitPullRequest, color::MUTED))
            .child(div().min_w_0().truncate().child(report.title.clone()))
            .child(
                div()
                    .flex_none()
                    .type_label()
                    .child(format!("#{}", pr.number)),
            )
            .child(div().flex_1())
            .when_some(note, |el, (text, tint)| {
                el.child(div().flex_none().type_label().text_color(tint).child(text))
            })
            .child(icon(arrow, color::MUTED))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.expanded_reports.remove(&pr) {
                    this.expanded_reports.insert(pr.clone());
                }
                this.arriving = false;
                this.list.remeasure_items(index..index + 1);
                cx.notify();
            }));
        div()
            .layout_probe("pull-request")
            .flex()
            .flex_col()
            .pb(px(12.))
            .child(toggle)
            .when(expanded, |el| {
                el.child(details(report, state, session, &concerns))
            })
    }
}

fn details(report: &PullRequest, state: &State, session: &Session, concerns: &[Concern]) -> Div {
    let status = match report.state {
        PrState::Ready => "Ready for review",
        PrState::Draft => "Draft",
        PrState::Closed => "Closed",
        PrState::Merged => "Merged",
    };
    let conflicts = match report.mergeable {
        Mergeable::Clean => "None reported",
        Mergeable::Conflicting => "Needs resolution",
        Mergeable::Unknown => "Not checked",
    };
    let source = if report.restored {
        "Restored from backup".to_owned()
    } else {
        let who = session.who(state, &report.reported_by);
        format!(
            "{who} · Checked {} · {}",
            time::short(report.verified_at),
            report.source
        )
    };
    let field = |label: &'static str| {
        div().flex().items_start().gap(px(8.)).child(
            div()
                .w(px(68.))
                .flex_none()
                .type_label()
                .line_height(px(20.))
                .text_color(color::FAINT)
                .child(label),
        )
    };
    let row = |label: &'static str, value: String, warn: bool| {
        field(label).child(
            div()
                .id(label)
                .role(Role::Label)
                .aria_label(label)
                .aria_value(value.clone())
                .flex_1()
                .min_w_0()
                .text_color(if warn { color::ACTION } else { color::MUTED })
                .child(value),
        )
    };
    div()
        .layout_probe("report-details")
        .flex()
        .flex_col()
        .pl(px(21.))
        .py(px(8.))
        .gap(px(6.))
        .child(field("GitHub").child(pr_link("github", &report.pr)))
        .child(row(
            "Commit",
            format!("{} · {status}", short_sha(&report.head_sha)),
            false,
        ))
        .child(row(
            "Checks",
            checks(report),
            concerns.contains(&Concern::ChecksFailing),
        ))
        .child(row(
            "Conflicts",
            conflicts.into(),
            concerns.contains(&Concern::Conflicts),
        ))
        .child(row(
            "Reviews",
            reviews(report),
            concerns.contains(&Concern::ChangesRequested),
        ))
        .when(!report.depends_on.is_empty(), |el| {
            el.child(
                field("Depends on").child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(
                            report
                                .depends_on
                                .iter()
                                .enumerate()
                                .map(|(i, pr)| pr_link(("pr-dep", i), pr)),
                        ),
                ),
            )
        })
        .child(row("Report by", source, false))
}

fn task_link(state: &State, id: &str) -> Option<Button> {
    let task = state.tasks.get(id)?;
    let target = format!("#{}", task.number);
    Some(
        Button::new("open-task", target.clone())
            .on_click(move |_, _, cx| crate::reader::activate(&target, cx)),
    )
}

fn reference(state: &State, item: &Reference) -> Option<AnyElement> {
    let (id, label) = match item {
        Reference::Task(id) => return task_link(state, id).map(IntoElement::into_any_element),
        Reference::PullRequest(pr) => return Some(pr_link("ref", pr).into_any_element()),
        Reference::Objective(id) => (
            id,
            format!("Objective {}", state.strategy.objectives.get(id)?.number),
        ),
        Reference::Discovery(id) => (
            id,
            format!("Finding {}", state.strategy.discoveries.get(id)?.number),
        ),
        Reference::Decision(id) => (
            id,
            format!("Decision {}", state.strategy.decisions.get(id)?.number),
        ),
    };
    Some(
        Button::new("ref", label)
            .on_click(dispatch(InspectRecord(id.clone())))
            .into_any_element(),
    )
}

/// References stay with their revision. Opening a task always uses the normal
/// composer, even when a report already suggests a specific follow-up.
pub(super) fn links(b: &Briefing, state: &State) -> Div {
    let row = |i: usize, item: Option<&Reference>| {
        let tasks = b
            .converted
            .iter()
            .filter(|done| done.reference.as_ref() == item)
            .filter_map(|done| task_link(state, &done.task_id))
            .collect::<Vec<_>>();
        let create = item.is_none() || tasks.is_empty();
        let action = FromBriefing(b.id.clone(), item.cloned());
        let title = item.and_then(|r| match r {
            Reference::Task(id) => state.tasks.get(id).map(|t| &t.title),
            Reference::PullRequest(pr) => state.intel.pull_request(pr).map(|p| &p.title),
            Reference::Objective(id) => state.strategy.objectives.get(id).map(|o| &o.title),
            Reference::Discovery(id) => state.strategy.discoveries.get(id).map(|d| &d.title),
            Reference::Decision(id) => state.strategy.decisions.get(id).map(|d| &d.title),
        });
        div()
            .id(("ref", i))
            .flex()
            .w_full()
            .items_center()
            .flex_wrap()
            .gap(px(6.))
            .children(item.and_then(|r| reference(state, r)))
            .when(item.is_some(), |row| {
                row.child(
                    one_line("reference-title", title.cloned().unwrap_or_default())
                        .text_color(color::MUTED)
                        .flex_1()
                        .min_w_0(),
                )
            })
            .children(
                tasks
                    .into_iter()
                    .enumerate()
                    .map(|(i, t)| div().id(("linked", i)).child(t)),
            )
            .when(create, |el| {
                if item.is_some() {
                    let label = title.map_or_else(
                        || "Create task from reference".to_string(),
                        |t| format!("Create task from {t}"),
                    );
                    el.child(
                        IconButton::new("convert", Icon::Plus, label).on_click(dispatch(action)),
                    )
                } else {
                    el.mt(px(8.)).child(
                        Button::new("convert", "Create task from report")
                            .on_click(dispatch(action)),
                    )
                }
            })
    };
    div()
        .layout_probe("briefing-links")
        .mt(px(12.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(
            b.refs
                .iter()
                .enumerate()
                .map(|(index, r)| row(index, Some(r))),
        )
        .child(row(b.refs.len(), None))
}
