//! Only claims can change an existing document from the desktop. The CLI owns writing and review.

use gpui::{Action, SharedString};
use war_core::{Command, Id, Millis, ReviewStatus, State, Task, TaskStatus};

use crate::session::Session;

/// People do not renew a claim every half hour like an agent does. This covers a working day.
const CLAIM_MS: Millis = 8 * 60 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verb {
    Claim,
    Renew,
    Release,
}

/// Runs a verb on the task on screen. Buttons, keys, menus and the palette all dispatch this.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = room, no_json)]
pub struct Do(pub Verb);

/// Action, label, keystroke and keyboard hint.
pub const TABLE: [(Verb, &str, &str, &str); 3] = [
    (Verb::Claim, "Claim", "c", "C"),
    (Verb::Renew, "Renew claim", "", ""),
    (Verb::Release, "Release claim", "shift-c", "⇧C"),
];

impl Verb {
    fn entry(self) -> &'static (Verb, &'static str, &'static str, &'static str) {
        TABLE
            .iter()
            .find(|entry| entry.0 == self)
            .expect("every verb is in the table")
    }
    pub fn label(self) -> &'static str {
        self.entry().1
    }
    pub fn cap(self) -> &'static str {
        self.entry().3
    }

    pub fn label_for(self, command: &Command) -> &'static str {
        match command {
            Command::ClaimReview { .. } => "Claim review",
            Command::RenewReview { .. } => "Renew review claim",
            Command::ReleaseReview { .. } => "Release review",
            _ => self.label(),
        }
    }
}

/// One task as the current user sees it.
pub struct Case<'a> {
    pub session: &'a Session,
    pub state: &'a State,
    pub task: &'a Task,
    /// The question or review that the user came here for. It goes first if there are several.
    pub about: Option<&'a str>,
}

impl Case<'_> {
    fn check(&self, command: Command) -> Result<Command, SharedString> {
        self.session.check(self.state, command)
    }

    /// `Err` says why not, for people to read.
    pub fn offer(&self, verb: Verb) -> Result<Command, SharedString> {
        let task_id = || self.task.id.clone();
        match verb {
            Verb::Claim => {
                if self.held().is_some()
                    || self.reviews().any(|id| self.review_claim(&id).is_some())
                {
                    return Err("You already have a claim here.".into());
                }
                let task = self.check(Command::ClaimTask {
                    task_id: task_id(),
                    lease_ms: Some(CLAIM_MS),
                });
                let review = |refusal| {
                    let claims = self.reviews().map(|review_id| {
                        self.check(Command::ClaimReview {
                            review_id,
                            lease_ms: Some(CLAIM_MS),
                        })
                    });
                    claims.into_iter().find_map(Result::ok).ok_or(refusal)
                };
                // Submitted work can still be claimed for a next revision, but a review comes first.
                if self.task.status == TaskStatus::InReview {
                    review(SharedString::default()).or(task)
                } else {
                    task.or_else(review)
                }
            }
            Verb::Renew => {
                let lease_ms = Some(CLAIM_MS);
                for review_id in self.reviews() {
                    if let Some(claim_id) = self.review_claim(&review_id) {
                        return self.check(Command::RenewReview {
                            review_id,
                            claim_id,
                            lease_ms,
                        });
                    }
                }
                let claim_id = self
                    .held()
                    .ok_or_else(|| SharedString::from("You have not claimed this task."))?;
                self.check(Command::RenewClaim {
                    task_id: task_id(),
                    claim_id,
                    lease_ms,
                })
            }
            Verb::Release => {
                let held = self.reviews().find(|id| self.review_claim(id).is_some());
                let command = match held {
                    Some(review_id) => Command::ReleaseReview { review_id },
                    None if self.held().is_some() => Command::ReleaseClaim { task_id: task_id() },
                    // Admins can release another worker's lease through the CLI.
                    None => return Err("You have not claimed this task.".into()),
                };
                self.check(command)
            }
        }
    }

    /// The fencing token of our active claim on the task.
    fn held(&self) -> Option<Id> {
        let claim = self.task.active_claim(self.session.now())?;
        (claim.holder.principal_id() == self.session.me().principal_id()).then(|| claim.id.clone())
    }

    fn review_claim(&self, id: &str) -> Option<Id> {
        let claim = self
            .state
            .reviews
            .get(id)?
            .active_claim(self.session.now())?;
        (claim.holder.principal_id() == self.session.me().principal_id()).then(|| claim.id.clone())
    }

    /// Pending reviews of this task: the one in question, then ours, then those that name us, then the rest.
    fn reviews(&self) -> impl Iterator<Item = Id> {
        let me = self.session.me();
        let mut reviews: Vec<_> = self
            .state
            .reviews
            .values()
            .filter(|r| r.task_id == self.task.id && r.status == ReviewStatus::Pending)
            .map(|r| {
                let rank = match &r.reviewer {
                    _ if self.about == Some(&r.id) => 0,
                    _ if self.review_claim(&r.id).is_some() => 1,
                    Some(target) if target.includes(me) => 2,
                    _ => 3,
                };
                (rank, r.created_at, r.id.clone())
            })
            .collect();
        reviews.sort();
        reviews.into_iter().map(|(_, _, id)| id)
    }
}
