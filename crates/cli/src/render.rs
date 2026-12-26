//! Text for people. All workspace content passes through `line`, `quote` or `table`.

use crate::output::{line, quote, table};
use crate::people::People;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use war_core::*;

/// The snake_case name used on the wire, with spaces.
pub fn word(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(s)) => s.replace('_', " "),
        _ => "?".into(),
    }
}

/// `3h ago` or `in 25m`.
pub fn when(at: Millis, now: Millis) -> String {
    let seconds = now.abs_diff(at) / 1000;
    let amount = match seconds {
        0..60 => {
            return if at > now {
                "in <1m".into()
            } else {
                "now".into()
            };
        }
        60..3_600 => format!("{}m", seconds / 60),
        3_600..172_800 => format!("{}h", seconds / 3_600),
        _ => format!("{}d", seconds / 86_400),
    };
    if at > now {
        format!("in {amount}")
    } else {
        format!("{amount} ago")
    }
}

/// Leases lapse without an event, so the stored status and claim can be stale. Reports what holds now.
pub fn settle(value: &mut Value, now: Millis) {
    match value {
        Value::Object(map) => {
            if map.contains_key("blocking_questions")
                && let Ok(mut task) = serde_json::from_value::<Task>(Value::Object(map.clone()))
            {
                task.status = task.status_at(now);
                task.claim = task.active_claim(now).cloned();
                map.insert("status".into(), json!(task.status));
                map.insert("claim".into(), json!(task.claim));
            }
            map.values_mut().for_each(|v| settle(v, now));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| settle(v, now)),
        _ => {}
    }
}

pub fn inbox(items: &[InboxItem], people: &People, now: Millis) -> String {
    if items.is_empty() {
        return "Nothing needs your attention.\n".into();
    }
    let rows: Vec<_> = items
        .iter()
        .map(|i| {
            let mut kind = if i.blocking {
                "blocking question".into()
            } else {
                word(i.kind)
            };
            if i.acked {
                kind.push_str(" (acked)");
            }
            vec![
                format!("#{}", i.task_number),
                kind,
                people.actor(&i.from),
                when(i.at, now),
                snippet(&i.title, 60),
                i.id.clone(),
            ]
        })
        .collect();
    table(&["TASK", "WHAT", "FROM", "WHEN", "TITLE", "ITEM"], &rows)
}

pub fn status(workspace: &Workspace, s: &StatusSummary) -> String {
    format!(
        "{}  {}\n\
         {} members, {} agents, {} projects\n\
         {} open, {} in progress, {} in review, {} done, {} cancelled\n\
         {} blocked, {} pending reviews, {} open questions\n",
        line(&workspace.name),
        line(&workspace.id),
        s.members,
        s.agents,
        s.projects,
        s.open,
        s.in_progress,
        s.in_review,
        s.done,
        s.cancelled,
        s.blocked,
        s.pending_reviews,
        s.open_questions,
    )
}

pub fn projects(projects: &[Project]) -> String {
    if projects.is_empty() {
        return "No projects.\n".into();
    }
    let rows: Vec<_> = projects
        .iter()
        .map(|p| {
            let state = if p.archived_at.is_some() {
                "archived"
            } else {
                "active"
            };
            vec![
                snippet(&p.name, 60),
                state.into(),
                p.id.clone(),
                snippet(&p.description, 60),
            ]
        })
        .collect();
    table(&["NAME", "STATE", "ID", "DESCRIPTION"], &rows)
}

pub fn tasks(tasks: &[Task], next: Option<i64>, people: &People, now: Millis) -> String {
    if tasks.is_empty() {
        return "No matching tasks.\n".into();
    }
    let rows: Vec<_> = tasks
        .iter()
        .map(|t| {
            let blocked = if t.is_blocked() { " (blocked)" } else { "" };
            vec![
                format!("#{}", t.number),
                word(t.status_at(now)) + blocked,
                word(t.priority),
                t.assignee.as_ref().map_or("-".into(), |a| people.target(a)),
                snippet(&t.title, 80),
            ]
        })
        .collect();
    let mut out = table(&["TASK", "STATUS", "PRIORITY", "ASSIGNEE", "TITLE"], &rows);
    if let Some(next) = next {
        let _ = writeln!(out, "More: --before {next}");
    }
    out
}

/// `bodies` maps submission IDs to Markdown.
pub fn task(d: &TaskDetail, bodies: &BTreeMap<Id, String>, people: &People, now: Millis) -> String {
    let t = &d.task;
    let mut out = format!("#{} {}\n", t.number, line(&t.title));
    let mut field = |name: &str, value: String| {
        let _ = writeln!(out, "  {name:<10}{}", line(&value));
    };
    if let Some(work) = &d.investigation {
        field(
            "investigate",
            format!("{} · use investigations submit", work.investigation_id),
        );
    }
    let blocked = if t.is_blocked() {
        " (blocked by a question)"
    } else {
        ""
    };
    field(
        "status",
        format!(
            "{}{blocked}, {} priority",
            word(t.status_at(now)),
            word(t.priority)
        ),
    );
    field("id", t.id.clone());
    if let Some(project) = &t.project_id {
        field("project", project.clone());
    }
    if let Some(work_type) = &t.work_type {
        field("type", work_type.clone());
    }
    field(
        "creator",
        format!("{}, {}", people.actor(&t.creator), when(t.created_at, now)),
    );
    field(
        "assignee",
        t.assignee
            .as_ref()
            .map_or("nobody".into(), |a| people.target(a)),
    );
    if let Some(claim) = t.active_claim(now) {
        field(
            "claim",
            format!(
                "{}, expires {} ({})",
                people.actor(&claim.holder),
                when(claim.expires_at, now),
                claim.id
            ),
        );
    }
    if let Some(resolution) = &t.resolution {
        field("result", resolution.clone());
    }
    out += &quote(&t.body);

    let mut section = |title: String, body: &str| {
        let _ = writeln!(out, "\n{}", line(&title));
        out += &quote(body);
    };
    for s in &d.submissions {
        let head = format!(
            "submission v{} by {}, {}: {} ({})",
            s.version,
            people.actor(&s.author),
            when(s.created_at, now),
            s.title,
            s.id
        );
        section(head, bodies.get(&s.id).map_or("", String::as_str));
    }
    for r in &d.reviews {
        let state = match (&r.outcome, r.active_claim(now), &r.reviewer) {
            (Some(o), ..) => format!("{} by {}", word(o.verdict), people.actor(&o.reviewer)),
            (None, Some(c), _) => {
                format!("{}, claimed by {}", word(r.status), people.actor(&c.holder))
            }
            (None, None, Some(who)) => {
                format!("{}, requested from {}", word(r.status), people.target(who))
            }
            (None, None, None) => format!("{}, open to anyone", word(r.status)),
        };
        let body = r.outcome.as_ref().map_or(&r.instructions, |o| &o.body);
        section(
            format!("review of v{}: {state} ({})", r.submission_version, r.id),
            body,
        );
    }
    for q in &d.questions {
        let blocking = if q.blocking { "blocking " } else { "" };
        let to = q
            .target
            .as_ref()
            .map_or("anyone".into(), |t| people.target(t));
        section(
            format!(
                "{blocking}question from {} to {to}, {} ({})",
                people.actor(&q.asker),
                word(q.status),
                q.id
            ),
            &q.body,
        );
        if let Some(a) = &q.answer {
            section(
                format!("answer by {}, {}", people.actor(&a.by), when(a.at, now)),
                &a.body,
            );
        }
    }
    for c in &d.comments {
        if let Some(file) = &c.attachment {
            section(
                format!(
                    "file by {}, {}",
                    people.actor(&c.author),
                    when(c.created_at, now)
                ),
                &format!(
                    "{} ({} bytes)\nwar download {} --output PATH",
                    line(&file.name),
                    file.bytes,
                    c.id
                ),
            );
            continue;
        }
        section(
            format!(
                "comment by {}, {}",
                people.actor(&c.author),
                when(c.created_at, now)
            ),
            &c.body,
        );
    }
    out
}

pub fn members(people: &People, invites: &[Invite], now: Millis) -> String {
    let mut out = String::new();
    for m in &people.members {
        let role = if m.revoked_at.is_some() {
            "revoked".into()
        } else {
            word(m.role)
        };
        let _ = writeln!(out, "{}  {role}  {}", line(&m.name), line(&m.id));
        for i in people.identities.iter().filter(|i| i.member_id == m.id) {
            let _ = writeln!(out, "  {}", identity(i, now));
        }
    }
    for i in invites.iter().filter(|i| i.is_pending(now)) {
        let _ = writeln!(out, "{}", invite(i, people, now));
    }
    out
}

pub fn invite(i: &Invite, people: &People, now: Millis) -> String {
    let v = &i.signed.invitation;
    if !people.inviter_active(i, now) {
        return line(&format!(
            "invitation {} for {} is invalid. Revoke it and issue a new one.",
            v.id, v.recipient_id
        ));
    }
    line(&format!(
        "invitation {}  {} for {}, expires {}",
        v.id,
        word(v.role),
        v.recipient_id,
        when(v.expires_at, now)
    ))
}

/// One line per key.
pub fn identity(i: &Identity, now: Millis) -> String {
    let state = if i.revoked_at.is_some() {
        "revoked".into()
    } else {
        match i.expires_at {
            Some(at) if at <= now => "expired".into(),
            Some(at) => format!("active, expires {}", when(at, now)),
            None => "active".to_owned(),
        }
    };
    let can: Vec<_> = i.capabilities.iter().map(word).collect();
    let can = if can.is_empty() {
        String::new()
    } else {
        format!("  can {}", can.join(", "))
    };
    line(&format!(
        "{} {}  {state}{can}  {}",
        word(i.kind),
        i.label,
        i.public.id
    ))
}

pub fn search(hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return "No matches.\n".into();
    }
    hits.iter().fold(String::new(), |mut out, h| {
        let _ = writeln!(out, "{} {}  {}", word(h.kind), line(&h.title), line(&h.id));
        out + &quote(&h.snippet)
    })
}

pub fn activity(rows: &[Activity], people: &People, now: Millis) -> String {
    let rows: Vec<_> = rows
        .iter()
        .filter(|a| !a.kind.is_noise())
        .map(|a| {
            vec![
                a.seq.to_string(),
                when(a.at, now),
                people.actor(&a.actor),
                if a.attachment_name.is_some() {
                    "attached".into()
                } else {
                    word(a.kind)
                },
                match &a.attachment_name {
                    Some(name) => snippet(&format!("{name} · {}", a.detail), 80),
                    None => snippet(&a.detail, 80),
                },
            ]
        })
        .collect();
    if rows.is_empty() {
        return "No activity.\n".into();
    }
    table(&["SEQ", "WHEN", "WHO", "WHAT", "DETAIL"], &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_times() {
        assert_eq!(when(0, 59_000), "now");
        assert_eq!(when(0, 3_600_000), "1h ago");
        assert_eq!(when(1_800_000, 0), "in 30m");
        assert_eq!(when(0, 86_400_000 * 3), "3d ago");
    }

    #[test]
    fn a_lapsed_lease_is_reported_as_open() {
        let who = Actor {
            member_id: "m".into(),
            identity_id: "i".into(),
            kind: ActorKind::Human,
        };
        let task = Task {
            id: "t".into(),
            number: 1,
            project_id: None,
            title: "T".into(),
            body: String::new(),
            priority: Priority::Normal,
            status: TaskStatus::InProgress,
            creator: who.clone(),
            assignee: None,
            assigned_by: None,
            assigned_at: None,
            claim: Some(Claim {
                id: "c".into(),
                holder: who,
                claimed_at: 0,
                expires_at: 10,
            }),
            worker: None,
            latest_version: 0,
            submitted_at: None,
            blocking_questions: 0,
            question_count: 0,
            comment_count: 0,
            created_at: 0,
            updated_at: 0,
            closed_by: None,
            closed_at: None,
            resolution: None,
            work_type: None,
        };
        let mut live = json!({ "changes": [{ "task": task }] });
        let mut lapsed = live.clone();
        settle(&mut live, 9);
        settle(&mut lapsed, 10);
        assert_eq!(live["changes"][0]["task"]["status"], "in_progress");
        assert_eq!(lapsed["changes"][0]["task"]["status"], "open");
        assert_eq!(lapsed["changes"][0]["task"]["claim"], Value::Null);
    }
}
