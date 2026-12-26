//! Reads what `gh pr view --json` printed. The CLI neither runs `gh` nor contacts GitHub.

use crate::output::{Error, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use war_core::intel::{Checks, Mergeable, PrRef, PrReview, PrState, Report, bounds};
use war_core::{Verdict, snippet};

pub(super) const FIELDS: &str =
    "url,title,state,isDraft,headRefOid,mergeable,statusCheckRollup,reviews";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct View {
    url: String,
    title: String,
    state: String,
    is_draft: bool,
    head_ref_oid: String,
    #[serde(default)]
    mergeable: String,
    status_check_rollup: Option<Vec<Check>>,
    reviews: Option<Vec<Review>>,
}

/// A check run has `name`, `status` and `conclusion`; a commit status has `context` and `state`.
#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
#[derive(Default)]
struct Check {
    name: String,
    context: String,
    status: String,
    conclusion: String,
    state: String,
}

#[derive(Deserialize)]
struct Review {
    author: Option<Author>,
    state: String,
    #[serde(default)]
    commit: Option<Commit>,
}
#[derive(Deserialize)]
struct Author {
    login: String,
}
#[derive(Deserialize)]
struct Commit {
    oid: String,
}

pub(super) fn parse(json: &str, task_id: String) -> Result<Report> {
    let view: View = serde_json::from_str(json).map_err(|e| {
        Error::usage(format!(
            "this is not the output of `gh pr view NUMBER --json {FIELDS}`: {e}"
        ))
    })?;
    let pr: PrRef = view.url.parse()?;
    let state = match (view.state.as_str(), view.is_draft) {
        ("OPEN", true) => PrState::Draft,
        ("OPEN", false) => PrState::Ready,
        ("MERGED", _) => PrState::Merged,
        ("CLOSED", _) => PrState::Closed,
        (other, _) => {
            return Err(Error::usage(format!(
                "unknown pull request state {other:?}"
            )));
        }
    };
    Ok(Report {
        task_id,
        repo: pr.repo,
        number: pr.number,
        title: snippet(&view.title, war_core::limits::TITLE_MAX),
        state,
        head_sha: view.head_ref_oid,
        mergeable: match view.mergeable.as_str() {
            "MERGEABLE" => Mergeable::Clean,
            "CONFLICTING" => Mergeable::Conflicting,
            _ => Mergeable::Unknown,
        },
        checks: view.status_check_rollup.map(checks),
        reviews: view.reviews.map(reviews).transpose()?,
        depends_on: None,
        verified_at: None,
        source: "gh pr view".into(),
    })
}

fn checks(rows: Vec<Check>) -> Checks {
    let mut sum = Checks::default();
    for row in rows {
        let result = [&row.conclusion, &row.state]
            .into_iter()
            .find(|r| !r.is_empty());
        let unfinished = !row.status.is_empty() && row.status != "COMPLETED";
        match result.map(String::as_str) {
            _ if unfinished => sum.pending += 1,
            Some("SUCCESS") => sum.passed += 1,
            Some("SKIPPED" | "NEUTRAL") => sum.skipped += 1,
            Some("PENDING" | "EXPECTED") | None => sum.pending += 1,
            // Failure, error, cancelled, timed out, action required, and whatever comes next:
            // an unknown result must not read as a pass.
            Some(_) => {
                sum.failed += 1;
                let name = snippet(&format!("{}{}", row.name, row.context), 100);
                if sum.failing.len() < bounds::FAILING && !name.is_empty() {
                    sum.failing.push(name);
                }
            }
        }
    }
    sum
}

/// Oldest first, as `gh` prints them. A later comment does not lift an approval or a request for changes.
fn reviews(rows: Vec<Review>) -> Result<Vec<PrReview>> {
    let mut latest: BTreeMap<String, PrReview> = BTreeMap::new();
    for row in rows {
        let Some(author) = row.author.filter(|a| !a.login.is_empty()) else {
            continue; // A deleted account.
        };
        let key = author.login.to_lowercase();
        let verdict = match row.state.as_str() {
            "APPROVED" => Verdict::Approved,
            "CHANGES_REQUESTED" => Verdict::ChangesRequested,
            "COMMENTED" => Verdict::Commented,
            "DISMISSED" => {
                latest.remove(&key);
                continue;
            }
            _ => continue, // Pending: not submitted yet.
        };
        if verdict == Verdict::Commented
            && latest
                .get(&key)
                .is_some_and(|r| r.verdict != Verdict::Commented)
        {
            continue;
        }
        let Some(commit) = row.commit.filter(|c| !c.oid.is_empty()) else {
            return Err(Error::usage(
                "a review does not name its commit; update gh and use its `reviews` field",
            ));
        };
        latest.insert(
            key,
            PrReview {
                reviewer: author.login,
                verdict,
                sha: commit.oid,
            },
        );
    }
    Ok(latest.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gh_output_becomes_a_report_that_never_overstates() {
        let (old, head) = ("a".repeat(40), "b".repeat(40));
        let json = serde_json::json!({
            "url": "https://github.com/Acme/API/pull/7", "title": "Add\nretry", "state": "OPEN",
            "isDraft": false, "headRefOid": head, "mergeable": "UNKNOWN",
            "statusCheckRollup": [
                { "__typename": "CheckRun", "name": "unit", "status": "COMPLETED", "conclusion": "SUCCESS" },
                { "__typename": "CheckRun", "name": "e2e", "status": "IN_PROGRESS", "conclusion": "" },
                { "__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "NEW_THING" },
                { "__typename": "StatusContext", "context": "ci/build", "state": "ERROR" },
                { "__typename": "StatusContext", "context": "ci/docs", "state": "PENDING" }
            ],
            "reviews": [
                { "author": { "login": "kim" }, "state": "APPROVED", "commit": { "oid": old } },
                { "author": { "login": "kim" }, "state": "COMMENTED", "commit": { "oid": head } },
                { "author": { "login": "lee" }, "state": "CHANGES_REQUESTED", "commit": { "oid": old } },
                { "author": { "login": "lee" }, "state": "DISMISSED", "commit": { "oid": old } },
                { "author": { "login": "" }, "state": "APPROVED", "commit": { "oid": old } }
            ]
        });
        let r = parse(&json.to_string(), "t".into()).unwrap();
        assert_eq!((r.repo.as_str(), r.number), ("acme/api", 7));
        assert_eq!((r.state, r.mergeable), (PrState::Ready, Mergeable::Unknown));
        assert_eq!(r.title, "Add retry");
        let checks = r.checks.unwrap();
        assert_eq!((checks.passed, checks.failed, checks.pending), (1, 2, 2));
        assert_eq!(checks.failing, ["lint", "ci/build"]);
        // Kim approved the old commit, and the comment on the new one does not renew that.
        let reviews = r.reviews.unwrap();
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].verdict, Verdict::Approved);
        assert_eq!(reviews[0].sha, old);

        let mut without = json.clone();
        without["reviews"][0]["commit"] = serde_json::Value::Null;
        assert!(parse(&without.to_string(), "t".into()).is_err());
        without.as_object_mut().unwrap().remove("reviews");
        assert_eq!(
            parse(&without.to_string(), "t".into()).unwrap().reviews,
            None
        );
        let mut elsewhere = json;
        elsewhere["url"] = "https://github.example/a/b/pull/7".into();
        assert!(parse(&elsewhere.to_string(), "t".into()).is_err());
    }
}
