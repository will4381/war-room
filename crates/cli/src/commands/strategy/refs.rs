//! From what the caller typed (`O3`, `#12`, names) to the IDs that actions need. Flags and JSON input take
//! the same path, so both accept the same references and report the same mistakes.

use crate::output::{Code, Error, Result};
use crate::session::{Session, unexpected};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use war_core::strategy::*;
use war_core::{Id, Task, TaskFilter, limits};
use war_protocol::{Query, QueryResult};

pub(super) struct Refs<'a> {
    pub s: &'a Session,
    pub board: Board,
}

/// `O3`, `o3` or `3` for the prefix `O`.
fn number(reference: &str, prefix: char) -> Option<u32> {
    let digits = reference
        .strip_prefix(prefix)
        .or_else(|| reference.strip_prefix(prefix.to_ascii_lowercase()))
        .unwrap_or(reference);
    digits.parse().ok()
}

fn find<'a, T>(
    all: &'a BTreeMap<Id, T>,
    what: &str,
    prefix: char,
    number_of: impl Fn(&T) -> u32,
    reference: &str,
) -> Result<&'a T> {
    let known = all.get(reference).or_else(|| {
        let n = number(reference, prefix)?;
        all.values().find(|r| number_of(r) == n)
    });
    known.ok_or_else(|| {
        Error::new(
            Code::NotFound,
            format!("no {what} {reference:?}; use its number, for example {prefix}1"),
        )
    })
}

impl<'a> Refs<'a> {
    pub async fn new(s: &'a Session) -> Result<Self> {
        match s.client.query(Query::Strategy).await? {
            QueryResult::Strategy(board) => Ok(Self { s, board: *board }),
            _ => Err(unexpected()),
        }
    }

    pub fn objective(&self, reference: &str) -> Result<&Objective> {
        find(
            &self.board.objectives,
            "objective",
            'O',
            |r| r.number,
            reference,
        )
    }
    pub fn discovery(&self, reference: &str) -> Result<&Discovery> {
        find(
            &self.board.discoveries,
            "discovery",
            'F',
            |r| r.number,
            reference,
        )
    }
    pub fn decision(&self, reference: &str) -> Result<&Decision> {
        find(
            &self.board.decisions,
            "decision",
            'D',
            |r| r.number,
            reference,
        )
    }
    pub fn investigation(&self, reference: &str) -> Result<&Investigation> {
        let all = &self.board.investigations;
        find(all, "investigation", 'I', |r| r.number, reference)
    }
    /// `O3` or an objective ID; anything else is a task.
    pub async fn node(&self, reference: &str) -> Result<Node> {
        let numbered = reference.starts_with(['O', 'o']) && number(reference, 'O').is_some();
        if numbered || self.board.objectives.contains_key(reference) {
            return Ok(Node::Objective(self.objective(reference)?.id.clone()));
        }
        Ok(Node::Task(self.s.task_id(reference).await?))
    }

    async fn source(&self, reference: &str) -> Result<Source> {
        if reference.contains("://") && self.s.place.destination(reference).is_err() {
            return Ok(Source::Url(reference.to_owned()));
        }
        let numbered = |prefix: char| {
            let starts = reference.starts_with([prefix, prefix.to_ascii_lowercase()]);
            starts && number(reference, prefix).is_some()
        };
        Ok(match reference.split_once(':') {
            Some(("submission", id)) => Source::Submission(id.to_owned()),
            Some(("comment", id)) => Source::Comment(id.to_owned()),
            _ if numbered('F') => Source::Discovery(self.discovery(reference)?.id.clone()),
            _ if numbered('I') => Source::Investigation(self.investigation(reference)?.id.clone()),
            _ => Source::Task(self.s.task_id(reference).await?),
        })
    }

    /// Resolves every reference in `value` and reads it as `T`. A field that `T` does not know is an error,
    /// because a silently dropped field could, for example, publish what should be sealed.
    pub async fn read<T: Serialize + DeserializeOwned>(&self, mut value: Value) -> Result<T> {
        self.resolve("", &mut value).await?;
        let read: T = serde_json::from_value(value.clone())
            .map_err(|e| Error::usage(format!("invalid input: {e}")))?;
        if let Some(field) = unknown_field(&value, &json!(read)) {
            return Err(Error::usage(format!(
                "invalid input: unknown field {field:?}"
            )));
        }
        Ok(read)
    }

    fn resolve<'b>(
        &'b self,
        key: &'b str,
        value: &'b mut Value,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'b>> {
        Box::pin(async move {
            match value {
                Value::Object(map) => {
                    for (key, value) in map {
                        self.resolve(key, value).await?;
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        self.resolve(key, item).await?;
                    }
                }
                Value::String(text) => {
                    let text = text.trim().to_owned();
                    *value = match key {
                        "responsible" | "participants" | "assignee" => {
                            json!(self.s.people.resolve(&text)?)
                        }
                        "parties" => json!(self.s.people.member(&text)?.id),
                        "project_id" => json!(self.s.project_id(&text).await?),
                        "objective_id" | "objective_ids" | "parent" | "objective" => {
                            json!(self.objective(&text)?.id)
                        }
                        "discovery_id" | "discovery" => json!(self.discovery(&text)?.id),
                        "supersedes" => json!(self.decision(&text)?.id),
                        "investigation" => json!(self.investigation(&text)?.id),
                        "task" => json!(self.s.task_id(&text).await?),
                        "on" => json!(self.node(&text).await?),
                        "depends_on" => json!({ "on": self.node(&text).await? }),
                        "source" => json!(self.source(&text).await?),
                        "evidence" => match text.rsplit_once(" :: ") {
                            Some((summary, source)) => json!({
                                "summary": summary.trim(),
                                "source": self.source(source.trim()).await?,
                            }),
                            None => json!({ "summary": text, "source": null }),
                        },
                        _ => return Ok(()),
                    };
                }
                _ => {}
            }
            Ok(())
        })
    }

    /// The named tasks, by ID.
    // ponytail: pages through tasks, newest first, until all are found. If plans over old tasks make that
    // slow, add a query by IDs.
    pub async fn tasks(&self, ids: impl IntoIterator<Item = &Id>) -> Result<BTreeMap<Id, Task>> {
        let mut wanted: BTreeSet<Id> = ids.into_iter().cloned().collect();
        let mut found = BTreeMap::new();
        let mut before_number = None;
        while !wanted.is_empty() {
            let filter = TaskFilter {
                before_number,
                limit: Some(limits::QUERY_LIMIT_MAX),
                ..TaskFilter::default()
            };
            let QueryResult::Tasks { tasks, next } =
                self.s.client.query(Query::Tasks(filter)).await?
            else {
                return Err(unexpected());
            };
            for task in tasks {
                if wanted.remove(&task.id) {
                    found.insert(task.id.clone(), task);
                }
            }
            if next.is_none() || next == before_number {
                break;
            }
            before_number = next;
        }
        Ok(found)
    }

    /// Every task that the plan mentions.
    pub async fn planned(&self) -> Result<BTreeMap<Id, Task>> {
        let ids = self.board.planned_tasks();
        self.tasks(&ids).await
    }
}

/// The first field of `given` that is not in `read`.
fn unknown_field(given: &Value, read: &Value) -> Option<String> {
    match (given, read) {
        (Value::Object(given), Value::Object(read)) => {
            given.iter().find_map(|(k, v)| match read.get(k) {
                Some(known) => unknown_field(v, known),
                None => Some(k.clone()),
            })
        }
        (Value::Array(given), Value::Array(read)) => given
            .iter()
            .zip(read)
            .find_map(|(g, r)| unknown_field(g, r)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_take_an_optional_prefix() {
        assert_eq!(number("O3", 'O'), Some(3));
        assert_eq!(number("o3", 'O'), Some(3));
        assert_eq!(number("3", 'O'), Some(3));
        assert_eq!(number("D3", 'O'), None);
        assert_eq!(number("OO3", 'O'), None);
    }

    #[test]
    fn misspelled_nested_fields_are_found() {
        let given = json!({"options": [{"title": "A", "proz": []}], "sealed": true});
        let read = json!({"options": [{"title": "A", "pros": []}], "sealed": true, "context": ""});
        assert_eq!(unknown_field(&given, &read), Some("proz".into()));
        assert_eq!(unknown_field(&read, &read), None);
    }
}
