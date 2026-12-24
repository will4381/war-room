//! What can be done to a task now. The server's rules answer that, so no condition is written twice: a verb is
//! offered if [`war_core::decide`] would accept it, and otherwise explains itself in the server's words.

use gpui::{Action, SharedString};
use war_core::{Command, Id, InboxKind, Millis, ReviewStatus, State, Task, TaskStatus, Verdict};

use crate::session::Session;

/// People do not renew a claim every half hour like an agent does. This covers a working day.
const CLAIM_MS: Millis = 8 * 60 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verb {
    Answer,
    Review,
    Submit,
    Claim,
    Complete,
    Reopen,
    RequestReview,
    Comment,
    Ask,
    Assign,
    Move,
    Prioritize,
    Edit,
    Renew,
    Release,
    CompleteWithNote,
    CompleteAnyway,
    Cancel,
}

/// Runs a verb on the task on screen. Buttons, keys, menus and the palette all dispatch this.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = room, no_json)]
pub struct Do(pub Verb);

/// What a verb leads to.
#[derive(Debug, Clone, PartialEq)]
pub enum Offer {
    /// Nothing to ask: commit it.
    Now(Command),
    /// Opens a composer.
    Write(Writing),
    /// Opens a list of choices.
    Pick(Choice),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Writing {
    Comment,
    Ask,
    Answer(Id),
    Submit,
    Review(Id),
    RequestReview(Id),
    Complete { force: bool },
    Cancel,
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Assignee,
    Project,
    Priority,
}

/// Verb, label, keystroke, key cap. In the order of the palette.
pub const TABLE: [(Verb, &str, &str, &str); 18] = [
    (Verb::Answer, "Answer", "w", "W"),
    (Verb::Review, "Review", "r", "R"),
    (Verb::Submit, "Submit work", "s", "S"),
    (Verb::Claim, "Claim", "c", "C"),
    (Verb::Complete, "Complete", "d", "D"),
    (Verb::Reopen, "Reopen", "o", "O"),
    (Verb::RequestReview, "Request review", "shift-r", "⇧R"),
    (Verb::Comment, "Comment", "m", "M"),
    (Verb::Ask, "Ask", "q", "Q"),
    (Verb::Assign, "Assign", "a", "A"),
    (Verb::Move, "Move to project", "p", "P"),
    (Verb::Prioritize, "Set priority", "shift-p", "⇧P"),
    (Verb::Edit, "Edit", "e", "E"),
    (Verb::Renew, "Renew claim", "", ""),
    (Verb::Release, "Release claim", "shift-c", "⇧C"),
    (
        Verb::CompleteWithNote,
        "Complete with a note",
        "shift-d",
        "⇧D",
    ),
    (
        Verb::CompleteAnyway,
        "Complete despite open reviews",
        "",
        "",
    ),
    (Verb::Cancel, "Cancel task", "", ""),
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
    /// For a tooltip: the label and the key.
    pub fn hint(self) -> String {
        format!("{}  {}", self.label(), self.cap())
            .trim_end()
            .to_owned()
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
    pub fn offer(&self, verb: Verb) -> Result<Offer, SharedString> {
        let task_id = || self.task.id.clone();
        let some_text = || "x".to_owned();
        let write = |command, writing| self.check(command).map(|_| Offer::Write(writing));
        match verb {
            Verb::Claim => {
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
                    review(SharedString::default()).or(task).map(Offer::Now)
                } else {
                    task.or_else(review).map(Offer::Now)
                }
            }
            Verb::Renew => {
                let task = self.held().map(|claim_id| {
                    let lease_ms = Some(CLAIM_MS);
                    self.check(Command::RenewClaim {
                        task_id: task_id(),
                        claim_id,
                        lease_ms,
                    })
                });
                task.unwrap_or_else(|| Err("You have not claimed this task.".into()))
                    .map(Offer::Now)
            }
            Verb::Release => {
                let held = self.reviews().find(|id| self.holds_review(id));
                let command = match held {
                    Some(review_id) => Command::ReleaseReview { review_id },
                    None => Command::ReleaseClaim { task_id: task_id() },
                };
                self.check(command).map(Offer::Now)
            }
            Verb::Submit => write(
                Command::SubmitWork {
                    task_id: task_id(),
                    claim_id: self.held(),
                    title: String::new(),
                    body: some_text(),
                    reviewers: vec![],
                },
                Writing::Submit,
            ),
            Verb::Review => {
                let mut refusal = SharedString::from("No review of this revision is waiting.");
                for review_id in self.reviews() {
                    let claim_id = None;
                    let (verdict, body) = (Verdict::Approved, String::new());
                    match self.check(Command::SubmitReview {
                        review_id: review_id.clone(),
                        claim_id,
                        verdict,
                        body,
                    }) {
                        Ok(_) => return Ok(Offer::Write(Writing::Review(review_id))),
                        Err(why) => refusal = why,
                    }
                }
                Err(refusal)
            }
            Verb::RequestReview => {
                let latest = self
                    .state
                    .submissions
                    .values()
                    .filter(|s| s.task_id == self.task.id);
                let Some(latest) = latest.max_by_key(|s| s.version) else {
                    return Err("There is nothing to review yet.".into());
                };
                let (submission_id, instructions) = (latest.id.clone(), String::new());
                write(
                    Command::RequestReviews {
                        submission_id: submission_id.clone(),
                        reviewers: vec![None],
                        instructions,
                    },
                    Writing::RequestReview(submission_id),
                )
            }
            Verb::Answer => {
                let mut refusal = SharedString::from("No question is open.");
                for question_id in self.questions() {
                    match self.check(Command::AnswerQuestion {
                        question_id: question_id.clone(),
                        body: some_text(),
                    }) {
                        Ok(_) => return Ok(Offer::Write(Writing::Answer(question_id))),
                        Err(why) => refusal = why,
                    }
                }
                Err(refusal)
            }
            Verb::Ask => write(
                Command::AskQuestion {
                    task_id: task_id(),
                    submission_id: None,
                    target: None,
                    blocking: false,
                    body: some_text(),
                },
                Writing::Ask,
            ),
            Verb::Comment => write(
                Command::AddComment {
                    task_id: task_id(),
                    body: some_text(),
                },
                Writing::Comment,
            ),
            Verb::Complete => self
                .check(Command::CompleteTask {
                    task_id: task_id(),
                    note: None,
                    force: false,
                })
                .map(Offer::Now),
            Verb::CompleteWithNote => write(
                Command::CompleteTask {
                    task_id: task_id(),
                    note: None,
                    force: false,
                },
                Writing::Complete { force: false },
            ),
            Verb::CompleteAnyway => {
                if self.offer(Verb::Complete).is_ok() {
                    return Err("Nothing stands in the way.".into());
                }
                write(
                    Command::CompleteTask {
                        task_id: task_id(),
                        note: None,
                        force: true,
                    },
                    Writing::Complete { force: true },
                )
            }
            Verb::Cancel => write(
                Command::CancelTask {
                    task_id: task_id(),
                    note: None,
                },
                Writing::Cancel,
            ),
            Verb::Reopen => self
                .check(Command::ReopenTask { task_id: task_id() })
                .map(Offer::Now),
            Verb::Assign => self
                .check(Command::AssignTask {
                    task_id: task_id(),
                    assignee: self.task.assignee.clone(),
                })
                // Without an assignee, taking the task yourself needs fewer rights than clearing it.
                .or_else(|_| {
                    let assignee = Some(self.session.me().as_target());
                    self.check(Command::AssignTask {
                        task_id: task_id(),
                        assignee,
                    })
                })
                .map(|_| Offer::Pick(Choice::Assignee)),
            Verb::Move => self.check_edit().map(|_| Offer::Pick(Choice::Project)),
            Verb::Prioritize => self.check_edit().map(|_| Offer::Pick(Choice::Priority)),
            Verb::Edit => self.check_edit().map(|_| Offer::Write(Writing::Edit)),
        }
    }

    fn check_edit(&self) -> Result<Command, SharedString> {
        let task_id = self.task.id.clone();
        self.check(Command::UpdateTask {
            task_id,
            title: None,
            body: None,
            priority: None,
        })
    }

    /// What this task needs from the user, if anything. The inbox already knows.
    pub fn primary(&self) -> Option<Verb> {
        let (me, now) = (self.session.me(), self.session.now());
        let items = war_core::inbox(self.state, me, now, true);
        let waiting = |kind| {
            items
                .iter()
                .any(|i| i.task_id == self.task.id && i.kind == kind)
        };
        let offered = |verb| self.offer(verb).is_ok().then_some(verb);
        if waiting(InboxKind::QuestionAsked) {
            return offered(Verb::Answer);
        }
        if waiting(InboxKind::ReviewRequested) {
            return offered(Verb::Review);
        }
        if self.held().is_some() {
            return offered(Verb::Submit);
        }
        match self.task.status_at(now) {
            TaskStatus::Open => offered(Verb::Claim),
            TaskStatus::InReview => offered(Verb::Complete),
            _ => None,
        }
    }

    /// The verbs worth a button: the primary one, what usually follows, and the two ways to talk.
    pub fn bar(&self) -> Vec<Verb> {
        let now = self.session.now();
        let (status, held) = (self.task.status_at(now), self.held().is_some());
        let reviewed = !self.state.reviews.values().any(|r| {
            r.task_id == self.task.id
                && r.submission_version == self.task.latest_version
                && r.status == ReviewStatus::Pending
        });
        let mine = self
            .task
            .assignee
            .as_ref()
            .is_some_and(|a| a.includes(self.session.me()));
        let mut verbs: Vec<Verb> = self.primary().into_iter().collect();
        for (verb, relevant) in [
            (Verb::Claim, status == TaskStatus::Open),
            (Verb::Submit, held || mine && status == TaskStatus::Open),
            (Verb::Complete, held || status == TaskStatus::InReview),
            (
                Verb::RequestReview,
                reviewed && status == TaskStatus::InReview,
            ),
            (
                Verb::Release,
                held || self.reviews().any(|id| self.holds_review(&id)),
            ),
            (Verb::Reopen, status.is_closed()),
            (Verb::Comment, true),
            (Verb::Ask, !status.is_closed()),
        ] {
            if relevant && !verbs.contains(&verb) && self.offer(verb).is_ok() {
                verbs.push(verb);
            }
        }
        verbs
    }

    /// The label for this task. A claim can be about the task or about a review.
    pub fn label(&self, verb: Verb) -> &'static str {
        match (verb, self.offer(verb)) {
            (Verb::Claim, Ok(Offer::Now(Command::ClaimReview { .. }))) => "Claim review",
            (Verb::Release, Ok(Offer::Now(Command::ReleaseReview { .. }))) => "Release review",
            _ => verb.label(),
        }
    }

    /// The fencing token of our active claim on the task.
    pub fn held(&self) -> Option<Id> {
        let claim = self.task.active_claim(self.session.now())?;
        (claim.holder.principal_id() == self.session.me().principal_id()).then(|| claim.id.clone())
    }

    fn holds_review(&self, id: &str) -> bool {
        let claim = self
            .state
            .reviews
            .get(id)
            .and_then(|r| r.active_claim(self.session.now()));
        claim.is_some_and(|c| c.holder.principal_id() == self.session.me().principal_id())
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
                    _ if self.holds_review(&r.id) => 1,
                    Some(target) if target.includes(me) => 2,
                    _ => 3,
                };
                (rank, r.created_at, r.id.clone())
            })
            .collect();
        reviews.sort();
        reviews.into_iter().map(|(_, _, id)| id)
    }

    /// Open questions on this task: the one in question, then those for us, then the rest. Oldest first.
    fn questions(&self) -> impl Iterator<Item = Id> {
        let me = self.session.me();
        let mut questions: Vec<_> = self
            .state
            .questions
            .values()
            .filter(|q| q.task_id == self.task.id && q.status == war_core::QuestionStatus::Open)
            .map(|q| {
                let rank = match &q.target {
                    _ if self.about == Some(&q.id) => 0,
                    Some(target) if target.includes(me) => 1,
                    _ => 2,
                };
                (rank, q.created_at, q.id.clone())
            })
            .collect();
        questions.sort();
        questions.into_iter().map(|(_, _, id)| id)
    }
}
