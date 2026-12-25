//! Navigation stays local to the visible session. Older closed tasks and comments
//! may need an authenticated lookup before there is anything to select.

use super::*;
use war_client::Destination;
use war_core::State;

fn entry_in(state: &State, id: &str, task: &str) -> bool {
    state.questions.get(id).is_some_and(|e| e.task_id == task)
        || state.comments.get(id).is_some_and(|e| e.task_id == task)
        || state.reviews.get(id).is_some_and(|e| e.task_id == task)
        || state.submissions.get(id).is_some_and(|e| e.task_id == task)
}

impl Room {
    pub(super) fn link_commands(&self, cx: &App) -> Vec<Item> {
        let session = self.session.read(cx);
        let state = session.state();
        let detail = self.detail.read(cx);
        let mut items = Vec::new();
        let mut add = |label: &'static str, destination| {
            if let Some(location) = session.location(destination) {
                items.push(Item::new(label, move |_, cx| {
                    crate::detail::copy_link(&location, cx);
                }));
            }
        };
        match detail.subject() {
            Subject::Task(id) => {
                let Some(task) = state.tasks.get(id) else {
                    return items;
                };
                let n = task.number;
                add("Copy task link", Destination::Task(n));
                let subject = detail.reading_id().or_else(|| detail.about());
                if let Some(entry) = subject
                    .filter(|e| entry_in(&state, e, id) && !state.submissions.contains_key(*e))
                {
                    add("Copy entry link", Destination::Entry(n, entry.to_owned()));
                }
                let revision = subject
                    .and_then(|e| state.submissions.get(e))
                    .filter(|s| s.task_id == *id)
                    .or_else(|| {
                        state
                            .submissions
                            .values()
                            .filter(|s| s.task_id == *id)
                            .max_by_key(|s| s.version)
                    });
                if let Some(rev) = revision {
                    add("Copy revision link", Destination::Revision(n, rev.version));
                }
            }
            Subject::Project(id) => add("Copy project link", Destination::Project(id.clone())),
            Subject::Nothing => {}
        }
        items
    }

    pub fn navigate(
        &mut self,
        destination: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigation = None;
        if self.follow(&destination, window, cx) {
            return;
        }
        let number = match destination {
            Destination::Task(n) | Destination::Revision(n, _) | Destination::Entry(n, _) => n,
            Destination::Project(_) => return self.missing_link(cx),
        };
        let mut query = Query::Task {
            task: format!("#{number}"),
        };
        self.navigation = Some(cx.spawn_in(window, async move |this, cx| {
            // The same cursor twice means a broken server. Never spin on a bad link.
            let mut seen = HashSet::new();
            loop {
                let Ok(reply) = this.update(cx, |this, cx| this.session.read(cx).query(query, cx))
                else {
                    return;
                };
                let answer = reply.await;
                let next = this.update_in(cx, |this, window, cx| {
                    if this.follow(&destination, window, cx) {
                        return None;
                    }
                    match answer {
                        Ok(QueryResult::Task(page)) if page.task.number == number => {
                            if let Some(before) = page.older
                                && seen.insert(before.clone())
                            {
                                return Some(Query::TaskHistory {
                                    task_id: page.task.id,
                                    before,
                                });
                            }
                            this.missing_link(cx);
                        }
                        Err(e) => this.session.update(cx, |session, cx| {
                            let why = session.explain(&e);
                            session.set_notice(Some(Notice::error(why)), cx);
                        }),
                        _ => this.missing_link(cx),
                    }
                    None
                });
                let Ok(Some(more)) = next else {
                    return;
                };
                query = more;
            }
        }));
    }

    fn missing_link(&self, cx: &mut Context<Self>) {
        self.session.update(cx, |session, cx| {
            session.set_notice(
                Some(Notice::error(
                    "This link doesn’t point to an available item.",
                )),
                cx,
            )
        });
    }

    fn follow(
        &mut self,
        destination: &Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = self.session.read(cx).state();
        let number = match destination {
            Destination::Project(id) => {
                let Some(project) = state.projects.get(id) else {
                    return false;
                };
                self.go(View::Projects, window, cx);
                self.pane().filter = Filter {
                    closed: project.archived_at.is_some(),
                    ..Filter::default()
                };
                self.clear_search(cx);
                if let Some(index) = self
                    .pane()
                    .rows
                    .iter()
                    .position(|row| matches!(row, Row::Project(p) if p == id))
                {
                    self.select(index, cx);
                    return true;
                }
                return false;
            }
            Destination::Task(n) | Destination::Revision(n, _) | Destination::Entry(n, _) => n,
        };
        let Some(task) = state.tasks.values().find(|t| t.number == *number) else {
            return false;
        };
        let id = task.id.clone();
        let mut about = None;
        let mut read = None;
        match destination {
            Destination::Entry(_, entry) => {
                if !entry_in(&state, entry, &id) {
                    return false;
                }
                about = Some(entry.clone());
            }
            Destination::Revision(_, version) => {
                let Some(rev) = state
                    .submissions
                    .values()
                    .find(|r| r.task_id == id && r.version == *version)
                else {
                    return false;
                };
                read = Some(rev.id.clone());
            }
            _ => {}
        }
        self.show_task(id.clone(), window, cx);
        self.in_detail = true;
        self.detail.update(cx, |detail, cx| {
            detail.show(Subject::Task(id), about, cx);
            if let Some(rev) = read {
                detail.read(rev, cx);
            } else {
                detail.reveal_link(cx);
            }
        });
        cx.notify();
        true
    }
}
