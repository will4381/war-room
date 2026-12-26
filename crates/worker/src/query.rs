//! What clients ask of a workspace. SQL narrows rows down through indexes; `war-core` applies the rules.
//!
//! Every answer is bounded, and no more than about one page of records is in memory at a time.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde::de::DeserializeOwned;
use war_core::{
    Access, Change, DomainError, ErrorCode, ExportPage, Id, Millis, Result, SearchHit, SearchKind,
    State, StatusSummary, Store, Submission, SubmissionBody, Task, TaskDetail, TaskFilter, limits,
    snippet_around, text_matches,
};
use war_protocol::{
    PAGE_BYTES, PAGE_RECORDS, Query, QueryResult, page_task_detail, query_limit, take_page,
};

use crate::db::{Db, PENDING_INVITES, change, columns, parse};
use crate::host::{Sql, Value};

const SEARCH_BYTES_MAX: usize = 256;
const SEARCH_WORDS_MAX: usize = 8;

/// Above every time and sequence number, and exact as a JavaScript number.
const LAST: i64 = (1 << 53) - 1;

/// Tasks that may put something in a member's inbox. `?1`: the member.
const INBOX_WORK: [&str; 4] = [
    "SELECT id FROM tasks WHERE assignee_member_id = ?1 AND NOT closed",
    "SELECT id FROM tasks WHERE creator_member_id = ?1 AND status = 'in_review'",
    "SELECT task_id FROM reviews WHERE status = 'pending' AND reviewer_member_id = ?1 UNION ALL \
     SELECT task_id FROM reviews WHERE status = 'pending' AND reviewer_member_id IS NULL",
    "SELECT task_id FROM questions WHERE status = 'open' AND target_member_id = ?1 UNION ALL \
     SELECT task_id FROM questions WHERE status = 'open' AND target_member_id IS NULL",
];

/// The same for notifications, which stay until acknowledged. `?2`: the principal, `?3`: 1 to include
/// what it has acknowledged.
const INBOX_NEWS: [&str; 3] = [
    "SELECT task_id FROM reviews WHERE status = 'completed' AND author_member_id = ?1 AND (?3 = 1 OR \
     NOT EXISTS (SELECT 1 FROM inbox_state WHERE principal_id = ?2 AND item_id = 'outcome:' || id))",
    "SELECT task_id FROM reviews WHERE status = 'completed' AND requester_member_id = ?1 AND (?3 = 1 OR \
     NOT EXISTS (SELECT 1 FROM inbox_state WHERE principal_id = ?2 AND item_id = 'outcome:' || id))",
    "SELECT task_id FROM questions WHERE status = 'answered' AND asker_member_id = ?1 AND (?3 = 1 OR \
     NOT EXISTS (SELECT 1 FROM inbox_state WHERE principal_id = ?2 AND item_id = 'answer:' || id))",
];

/// Newest rows first, with their task, their submission body if any, and the lower-case text to search.
// ponytail: reads every task, and the newest 5,000 rows of each other kind. FTS5 if workspaces outgrow that.
macro_rules! searchable {
    ($columns:literal, $text:literal, $from:literal, $rows:literal) => {
        concat!(
            "SELECT data, task, body FROM (SELECT ",
            $columns,
            ", lower(",
            $text,
            ") AS text FROM ",
            $from,
            " ORDER BY r.rowid DESC LIMIT ",
            $rows,
            ") WHERE 1"
        )
    };
}
const SEARCHES: [(SearchKind, &str, &str); 6] = [
    (
        SearchKind::Project,
        "project",
        searchable!(
            "r.data, NULL AS task, NULL AS body",
            "(r.data ->> '$.name') || char(10) || (r.data ->> '$.description')",
            "projects r",
            5000
        ),
    ),
    (
        SearchKind::Task,
        "task",
        searchable!(
            "r.data, NULL AS task, NULL AS body",
            "(r.data ->> '$.title') || char(10) || (r.data ->> '$.body')",
            "tasks r",
            10000
        ),
    ),
    (
        SearchKind::Submission,
        "submission",
        searchable!(
            "r.data, t.data AS task, r.body AS body",
            "(r.data ->> '$.title') || char(10) || r.body",
            "submissions r CROSS JOIN tasks t ON t.id = r.task_id",
            5000
        ),
    ),
    (
        SearchKind::Review,
        "review",
        searchable!(
            "r.data, t.data AS task, NULL AS body",
            "r.data ->> '$.outcome.body'",
            "reviews r CROSS JOIN tasks t ON t.id = r.task_id",
            5000
        ),
    ),
    (
        SearchKind::Question,
        "question",
        searchable!(
            "r.data, t.data AS task, NULL AS body",
            "(r.data ->> '$.body') || char(10) || coalesce(r.data ->> '$.answer.body', '')",
            "questions r CROSS JOIN tasks t ON t.id = r.task_id",
            5000
        ),
    ),
    (
        SearchKind::Comment,
        "comment",
        searchable!(
            "r.data, t.data AS task, NULL AS body",
            "r.data ->> '$.body'",
            "comments r CROSS JOIN tasks t ON t.id = r.task_id",
            5000
        ),
    ),
];

macro_rules! export {
    ($columns:literal, $table:literal) => {
        concat!(
            "SELECT rowid, ",
            $columns,
            " FROM ",
            $table,
            " WHERE rowid > ?1 ORDER BY rowid"
        )
    };
}
/// Parents before children, then the activity log. A cursor is a position in this list and a row ID.
const EXPORTS: [(&str, &str); 14] = [
    ("workspace", export!("data, NULL", "workspace")),
    ("member", export!("data, NULL", "members")),
    ("identity", export!("data, NULL", "identities")),
    ("invite", export!("data, NULL", "invites")),
    ("project", export!("data, NULL", "projects")),
    ("task", export!("data, NULL", "tasks")),
    ("submission", export!("data, body", "submissions")),
    ("review", export!("data, NULL", "reviews")),
    ("question", export!("data, NULL", "questions")),
    ("comment", export!("data, NULL", "comments")),
    (
        "inbox_ack",
        export!(
            "json_object('principal_id', principal_id, 'item_id', item_id, 'acked_at', acked_at), NULL",
            "inbox_state"
        ),
    ),
    // An export is portable. No host, opt-in, webhook, lease or sealed vote
    // may move with a workspace. Published results live in strategy records.
    ("strategy", export!("data, NULL", "strategy")),
    ("intel", export!("data, NULL", "intelligence")),
    ("activity", export!("data, NULL", "activity")),
];

// A position, independent of whether that particular row is still in the inbox.
fn inbox_cursor(cursor: &str) -> Result<(u8, Reverse<Millis>, &str)> {
    let invalid = || DomainError::invalid("invalid inbox cursor");
    let mut parts = cursor.splitn(3, ':');
    let group: u8 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)?;
    let at = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)?;
    let id = parts.next().ok_or_else(invalid)?;
    if group > 3
        || id.len() > limits::ID_MAX + 40
        || !id.contains(':')
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_:".contains(&c))
    {
        return Err(invalid());
    }
    Ok((group, Reverse(at), id))
}

impl<S: Sql> Db<S> {
    pub fn query(&self, access: &Access, query: Query, now: Millis) -> Result<QueryResult> {
        Ok(match query {
            Query::Ops => QueryResult::Ops(Box::new(self.ops()?)),
            Query::Strategy => QueryResult::Strategy(Box::new(self.strategy()?)),
            Query::Intel => QueryResult::Intel(Box::new(self.intel()?)),
            Query::Inbox {
                include_acked,
                limit,
                after,
            } => self.inbox(
                access,
                include_acked,
                now,
                query_limit(limit),
                after.as_deref(),
            )?,
            Query::Status => QueryResult::Status(self.status(now)?),
            Query::Projects { include_archived } => {
                let mut projects = self.projects()?;
                projects.retain(|p| include_archived || p.archived_at.is_none());
                QueryResult::Projects { projects }
            }
            Query::Tasks(filter) => {
                let (tasks, more) = self.tasks(&filter, now)?;
                let next = tasks.last().filter(|_| more).map(|task| task.number);
                QueryResult::Tasks { tasks, next }
            }
            Query::Task { task } => QueryResult::Task(self.task_detail(&task, None)?),
            Query::TaskHistory { task_id, before } => {
                QueryResult::Task(self.task_detail(&task_id, Some(&before))?)
            }
            Query::Submission { submission_id } => {
                let sql = "SELECT data, body FROM submissions WHERE id = ?1";
                let row = self.sql.query(sql, vec![submission_id.into()])?.next();
                let row = row.ok_or_else(|| DomainError::not_found("submission"))??;
                let [data, body] = columns(row)?;
                QueryResult::Submission {
                    submission: parse(&data.text()?)?,
                    markdown: body.text()?,
                }
            }
            Query::Activity {
                before_seq,
                task_id,
                project_id,
                limit,
            } => {
                let before = before_seq.unwrap_or(LAST).min(LAST);
                let mut select = Select::new(
                    "SELECT data FROM activity WHERE seq < ?1 AND data ->> '$.kind' <> 'runtime_tick'",
                    before,
                );
                select.and("task_id", task_id);
                select.and("project_id", project_id);
                select.sql += " ORDER BY seq DESC";
                let rows = self.stream(&select.sql, select.params)?;
                let (activity, more) = page::<war_core::Activity>(rows, query_limit(limit))?;
                let next = activity.last().filter(|_| more).map(|row| row.seq);
                QueryResult::Activity { activity, next }
            }
            Query::Members => QueryResult::Members {
                members: self.members()?,
                identities: self.identities()?,
                invites: self.list(PENDING_INVITES, vec![now.into()])?,
            },
            Query::Search { text, limit } => QueryResult::Search {
                hits: self.search(&text, query_limit(limit))?,
            },
            Query::FilePart { file_id, index } => self.file_part(&file_id, index)?,
            Query::Export { cursor, files } => {
                if !access.is_admin() {
                    return Err(DomainError::forbidden("administrators only"));
                }
                if !files
                    && self.number(
                        "SELECT EXISTS (SELECT 1 FROM file_parts WHERE owner = '')",
                        vec![],
                    )? != 0
                {
                    return Err(DomainError::new(
                        ErrorCode::UnsupportedVersion,
                        "update War Room to include attachments in this export",
                    ));
                }
                QueryResult::Export(self.export(cursor.as_deref())?)
            }
            // Answered by `Server::downloaded`.
            Query::Release { .. } | Query::ReleasePart { .. } => {
                return Err(DomainError::internal("releases are not in the database"));
            }
        })
    }

    /// The same as `war_core::inbox` over the whole workspace. Every item belongs to one task, so core can
    /// derive it task by task.
    fn inbox(
        &self,
        access: &Access,
        include_acked: bool,
        now: Millis,
        limit: usize,
        after: Option<&str>,
    ) -> Result<QueryResult> {
        let after = after.map(inbox_cursor).transpose()?;
        let actor = &access.actor;
        let principal = actor.principal_id();
        let mut refresh_at = if actor.is_human() {
            None
        } else {
            self.identity(&actor.identity_id)?
                .and_then(|i| i.expires_at)
        };
        let mut tasks: BTreeSet<Id> = BTreeSet::new();
        for sql in INBOX_WORK {
            for id in self.texts(sql, vec![(&actor.member_id).into()])? {
                tasks.insert(id?);
            }
        }
        for sql in INBOX_NEWS {
            let all = i64::from(include_acked);
            let params = vec![(&actor.member_id).into(), principal.into(), all.into()];
            for id in self.texts(sql, params)? {
                tasks.insert(id?);
            }
        }

        // Only the first page plus a lookahead row need to stay in memory.
        let mut items = BTreeMap::new();
        for id in tasks {
            let mut state = State::default();
            for (kind, sql) in [
                ("task", "SELECT data FROM tasks WHERE id = ?1"),
                ("review", "SELECT data FROM reviews WHERE task_id = ?1"),
                ("question", "SELECT data FROM questions WHERE task_id = ?1"),
            ] {
                for data in self.texts(sql, vec![(&id).into()])? {
                    state.put(change(kind, &data?)?);
                }
            }
            let task_expiry = state
                .tasks
                .get(&id)
                .filter(|t| !t.is_blocked())
                .and_then(|t| t.active_claim(now))
                .map(|c| c.expires_at);
            let review_expiries = state
                .reviews
                .values()
                .filter_map(|r| r.active_claim(now).map(|c| c.expires_at));
            refresh_at = refresh_at
                .into_iter()
                .chain(task_expiry)
                .chain(review_expiries)
                .min();
            for mut item in access.inbox(&state, now, true) {
                let sql =
                    "SELECT count(*) FROM inbox_state WHERE principal_id = ?1 AND item_id = ?2";
                item.acked = self.number(sql, vec![principal.into(), (&item.id).into()])? > 0;
                if !include_acked && item.acked && item.kind.is_notification() {
                    continue;
                }
                let key = item.sort_key();
                if after.is_some_and(|cursor| key <= cursor) {
                    continue;
                }
                items.insert((key.0, key.1, key.2.to_owned()), item);
                if items.len() > limit + 1 {
                    items.pop_last();
                }
            }
        }
        let (items, more) = take_page(items.into_values(), limit);
        let next = items.last().filter(|_| more).map(|item| {
            let (group, Reverse(at), id) = item.sort_key();
            format!("{group}:{at}:{id}")
        });
        Ok(QueryResult::Inbox {
            items,
            next,
            seq: self.seq()?,
            refresh_at,
        })
    }

    /// The same as `war_core::status` over the whole workspace.
    fn status(&self, now: Millis) -> Result<StatusSummary> {
        let mut people = State {
            seq: self.seq()?,
            ..State::default()
        };
        for member in self.members()? {
            people.put(Change::Member(member));
        }
        for identity in self.identities()? {
            people.put(Change::Identity(identity));
        }
        for project in self.projects()? {
            people.put(Change::Project(project));
        }
        let mut summary = war_core::status(&people, now);

        // The same as `Task::status_at`.
        let sql = "SELECT CASE \
             WHEN NOT closed AND claim_expires_at IS NOT NULL \
                AND (blocking_questions > 0 OR claim_expires_at > ?1) THEN 'in_progress' \
             WHEN status = 'in_progress' THEN 'open' \
             ELSE status END, \
             count(*), \
             count(*) FILTER (WHERE blocking_questions > 0 AND NOT closed) \
             FROM tasks GROUP BY 1";
        for row in self.sql.query(sql, vec![now.into()])? {
            let [status, count, blocked] = columns(row?)?;
            let count = count.integer()? as usize;
            summary.blocked += blocked.integer()? as usize;
            match status.text()?.as_str() {
                "open" => summary.open = count,
                "in_progress" => summary.in_progress = count,
                "in_review" => summary.in_review = count,
                "done" => summary.done = count,
                _ => summary.cancelled = count,
            }
        }
        let reviews = "SELECT count(*) FROM reviews r JOIN tasks t ON t.id = r.task_id \
                       WHERE r.status = 'pending' AND NOT t.closed";
        summary.pending_reviews = self.number(reviews, vec![])? as usize;
        let questions = "SELECT count(*) FROM questions WHERE status = 'open'";
        summary.open_questions = self.number(questions, vec![])? as usize;
        Ok(summary)
    }

    /// Newest first, and whether there are more.
    fn tasks(&self, filter: &TaskFilter, now: Millis) -> Result<(Vec<Task>, bool)> {
        let before = filter.before_number.unwrap_or(LAST).min(LAST);
        let mut select = Select::new("SELECT data FROM tasks WHERE number < ?1", before);
        select.and("project_id", filter.project_id.clone());
        select.and("assignee_member_id", filter.assignee_member_id.clone());
        select.and("creator_member_id", filter.creator_member_id.clone());
        select.and("claim_member_id", filter.claimed_by_member_id.clone());
        if !filter.statuses.is_empty() && !filter.statuses.iter().any(|s| s.is_closed()) {
            select.sql += " AND closed = 0";
        }
        select.sql += " ORDER BY number DESC";
        let rows = self.stream(&select.sql, select.params)?;
        let rows = rows.filter(|task: &Result<Task>| {
            // An error stays, and ends the page.
            task.as_ref().map_or(true, |task| filter.matches(task, now))
        });
        page(rows, query_limit(filter.limit))
    }

    /// `reference` is an ID, `12` or `#12`.
    fn find_task(&self, reference: &str) -> Result<Option<Task>> {
        if let Some(task) = self.task(reference)? {
            return Ok(Some(task));
        }
        match reference
            .strip_prefix('#')
            .unwrap_or(reference)
            .parse::<i64>()
        {
            Ok(number) if (1..=limits::TASKS_MAX).contains(&number) => {
                let sql = "SELECT data FROM tasks WHERE number = ?1";
                self.get(sql, vec![number.into()])
            }
            _ => Ok(None),
        }
    }

    /// The newest page of a task's history, or the page before the cursor.
    fn task_detail(&self, reference: &str, before: Option<&str>) -> Result<TaskDetail> {
        let task = self
            .find_task(reference)?
            .ok_or_else(|| DomainError::not_found("task"))?;
        let cursor = match before {
            None => (LAST, ""),
            Some(cursor) => cursor
                .split_once(':')
                .and_then(|(at, id)| Some((at.parse().ok().filter(|at| *at <= LAST)?, id)))
                .ok_or_else(|| DomainError::invalid("malformed cursor"))?,
        };
        macro_rules! newest {
            ($table:literal) => {
                self.newest(
                    concat!(
                        "SELECT data FROM ", $table, " WHERE task_id = ?1 \
                         AND (created_at, id) < (?2, ?3) ORDER BY created_at DESC, id DESC"
                    ),
                    vec![(&task.id).into(), cursor.0.into(), cursor.1.into()],
                )?
            };
        }
        let detail = TaskDetail {
            investigation: self.investigation_work(&task.id)?,
            submissions: newest!("submissions"),
            reviews: newest!("reviews"),
            questions: newest!("questions"),
            comments: newest!("comments"),
            older: None,
            task: task.clone(),
        };
        page_task_detail(detail, before)
    }

    /// Rows until they are just too many for one page, so that `page_task_detail` can tell there are more.
    fn newest<T: DeserializeOwned>(&self, sql: &str, params: Vec<Value>) -> Result<Vec<T>> {
        let (mut rows, mut bytes) = (vec![], 0);
        for data in self.texts(sql, params)? {
            let data = data?;
            rows.push(parse(&data)?);
            bytes += data.len();
            if bytes > PAGE_BYTES {
                break;
            }
        }
        Ok(rows)
    }

    /// The same as `war_core::search` over the newest rows of each kind, and also submission bodies.
    fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        let lower = query.to_lowercase();
        let words: Vec<&str> = lower.split_whitespace().collect();
        if words.is_empty() {
            return Ok(vec![]);
        }
        if query.len() > SEARCH_BYTES_MAX || words.len() > SEARCH_WORDS_MAX {
            return Err(DomainError::new(
                ErrorCode::LimitExceeded,
                format!("search for at most {SEARCH_WORDS_MAX} words and {SEARCH_BYTES_MAX} bytes"),
            ));
        }
        let params = || {
            words
                .iter()
                .map(|word| needle(word).into())
                .collect::<Vec<Value>>()
        };
        let conditions: String = (1..=words.len())
            .map(|n| format!(" AND instr(text, ?{n})"))
            .collect();

        let mut hits: Vec<(bool, SearchHit)> = vec![];
        for (kind, name, sql) in SEARCHES {
            let titled = matches!(
                kind,
                SearchKind::Project | SearchKind::Task | SearchKind::Submission
            );
            let mut found = 0;
            for row in self.sql.query(&format!("{sql}{conditions}"), params())? {
                let [data, task, body] = columns(row?)?;
                let task = task
                    .optional_text()?
                    .map(|task| parse::<Task>(&task))
                    .transpose()?;
                let hit = match body.optional_text()? {
                    Some(body) => submission_hit(parse(&data.text()?)?, task, &body, query),
                    None => {
                        let mut state = State::default();
                        state.put(change(name, &data.text()?)?);
                        task.into_iter()
                            .for_each(|task| state.put(Change::Task(task)));
                        let hits = war_core::search(&state, query, usize::MAX);
                        hits.into_iter().find(|hit| hit.kind == kind)
                    }
                };
                let Some(hit) = hit else { continue };
                hits.push((titled && text_matches(query, &[&hit.title]), hit));
                found += 1;
                // Only titles outrank newer hits.
                if !titled && found == limit {
                    break;
                }
            }
        }
        hits.sort_by(|(ta, a), (tb, b)| {
            (Reverse(ta), Reverse(a.at), &a.id).cmp(&(Reverse(tb), Reverse(b.at), &b.id))
        });
        Ok(take_page(hits.into_iter().map(|(_, hit)| hit), limit).0)
    }

    /// One page of a complete backup.
    fn export(&self, cursor: Option<&str>) -> Result<ExportPage> {
        let (mut table, mut after) = match cursor {
            None => (0, 0),
            Some(cursor) => cursor
                .split_once(':')
                .and_then(|(table, row)| Some((table.parse().ok()?, row.parse().ok()?)))
                .filter(|(table, row)| *table < EXPORTS.len() && (0..=LAST).contains(row))
                .ok_or_else(|| DomainError::invalid("malformed cursor"))?,
        };
        let mut page = ExportPage {
            seq: self.seq()?,
            changes: vec![],
            bodies: vec![],
            activity: vec![],
            next: None,
        };
        let mut bytes = 0;
        while let Some((kind, sql)) = EXPORTS.get(table) {
            for row in self.sql.query(sql, vec![after.into()])? {
                let [row, data, body] = columns(row?)?;
                let (data, body) = (data.text()?, body.optional_text()?);
                let size = data.len() + body.as_ref().map_or(0, String::len);
                let rows = page.changes.len() + page.activity.len();
                if rows == PAGE_RECORDS || rows > 0 && bytes + size > PAGE_BYTES {
                    page.next = Some(format!("{table}:{after}"));
                    return Ok(page);
                }
                bytes += size;
                after = row.integer()?;
                if *kind == "activity" {
                    page.activity.push(parse(&data)?);
                    continue;
                }
                let change = change(kind, &data)?;
                if let (Change::Submission(submission), Some(markdown)) = (&change, body) {
                    page.bodies.push(SubmissionBody {
                        submission_id: submission.id.clone(),
                        markdown,
                    });
                }
                page.changes.push(change);
            }
            (table, after) = (table + 1, 0);
        }
        Ok(page)
    }
}

/// A `WHERE` clause that grows. Column names come from this file, values are always bound.
struct Select {
    sql: String,
    params: Vec<Value>,
}

impl Select {
    fn new(sql: &str, first: i64) -> Self {
        Self {
            sql: sql.to_owned(),
            params: vec![first.into()],
        }
    }
    fn and(&mut self, column: &'static str, wanted: Option<Id>) {
        if let Some(id) = wanted {
            self.params.push(id.into());
            self.sql += &format!(" AND {column} = ?{}", self.params.len());
        }
    }
}

/// `take_page` for rows that can fail.
fn page<T: Serialize>(
    rows: impl Iterator<Item = Result<T>>,
    limit: usize,
) -> Result<(Vec<T>, bool)> {
    let mut failure = Ok(());
    let rows = rows.map_while(|row| row.map_err(|error| failure = Err(error)).ok());
    let page = take_page(rows, limit);
    failure.map(|()| page)
}

/// What SQLite should look for. Its `lower` only knows ASCII, so a word with other letters that have a
/// case is cut down to its longest ASCII part. Core then compares exactly.
fn needle(word: &str) -> &str {
    let cased = |c: char| !c.is_ascii() && (c.is_lowercase() || c.is_uppercase());
    if word.contains(cased) {
        let parts = word.split(|c: char| !c.is_ascii());
        parts.max_by_key(|part| part.len()).unwrap_or("")
    } else {
        word
    }
}

fn submission_hit(
    submission: Submission,
    task: Option<Task>,
    body: &str,
    query: &str,
) -> Option<SearchHit> {
    text_matches(query, &[&submission.title, body]).then(|| SearchHit {
        kind: SearchKind::Submission,
        id: submission.id,
        task_id: Some(submission.task_id),
        project_id: task.and_then(|task| task.project_id),
        title: submission.title,
        snippet: snippet_around(body, query),
        at: submission.created_at,
    })
}
