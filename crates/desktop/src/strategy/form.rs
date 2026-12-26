//! What a person writes here, in the place where it will show: evidence, a reason for a vote, a finding. One at a time.
//! The session keeps the text until the server confirms it, as for every other form of the app.

use gpui::{Entity, SharedString, Window, div, prelude::*, px};
use war_client::Error;
use war_core::{
    Command, Event, Id, State,
    strategy::{
        Action, Dependency, Evidence, FindingDraft, Level, Node, ObjectiveDraft, Source, Subject,
        TaskDraft,
    },
};
use war_ui::{
    Button, Type, color, field,
    orb::{Orb, OrbSize, orb},
};

use super::*;
use crate::{
    input::{Input, InputEvent},
    session::{Answers, Form as Drafts},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    NewObjective,
    /// For the criterion with this ID.
    Evidence(u32),
    Blocker,
    Task,
    Abandon,
    /// For an option, counted from 1, or for none of them.
    Vote(Option<u32>),
    Withdraw,
    Finding,
    Conclude,
    Cancel,
    Remark,
    ToTask,
    ToObjective,
}

pub(super) struct Form {
    pub kind: Kind,
    /// What it is about. For a new objective: what was open, as a place to put it.
    about: Option<About>,
    fields: Vec<(&'static str, Entity<Input>)>,
    /// Where a new objective goes, or how sure a finding is.
    choice: usize,
    drafts: Drafts,
    error: Option<SharedString>,
    sending: bool,
}

#[cfg(all(test, feature = "demo"))]
impl Form {
    pub fn text(&self, index: usize, cx: &App) -> String {
        self.fields[index].1.read(cx).text().to_owned()
    }
}

/// Never in a text: inputs drop control characters.
const BETWEEN: char = '\u{1f}';

struct Spec {
    label: &'static str,
    placeholder: &'static str,
    /// More than one row makes it a text of several lines.
    rows: usize,
    text: String,
}

fn spec(label: &'static str, placeholder: &'static str, rows: usize) -> Spec {
    Spec {
        label,
        placeholder,
        rows,
        text: String::new(),
    }
}

impl Kind {
    fn page_title(self) -> Option<&'static str> {
        match self {
            Self::NewObjective | Self::ToObjective => Some("New objective"),
            Self::Task | Self::ToTask => Some("New task"),
            _ => None,
        }
    }

    fn specs(self, about: Option<&About>, state: &State) -> Vec<Spec> {
        let discovery = match about {
            Some(About::Discovery(id)) => state.strategy.discoveries.get(id),
            _ => None,
        };
        let with = |text: Option<&String>, spec: Spec| Spec {
            text: text.cloned().unwrap_or_default(),
            ..spec
        };
        // A suggestion of several lines is no title.
        let next = discovery.map(|d| &d.next_action);
        let next = next.filter(|t| !t.is_empty() && !t.contains('\n') && t.len() <= 200);
        let title = next.or(discovery.map(|d| &d.title));
        match self {
            Self::NewObjective | Self::ToObjective => vec![
                with(
                    discovery.map(|d| &d.title),
                    spec("Objective title", "New objective", 1),
                ),
                spec("Outcome", "What do you want to achieve?", 3),
                spec("Success criteria", "Add one measurable result per line", 3),
            ],
            Self::Evidence(_) => vec![
                spec("Evidence", "What shows that it is met?", 2),
                spec("Source", "Where to check: #12, F3, I2 or a web address", 1),
            ],
            Self::Blocker => vec![spec("Blocker", "What holds it up?", 2)],
            Self::Task => vec![
                spec("Task title", "New task", 1),
                spec("Description", "Describe the work (optional)", 2),
            ],
            Self::ToTask => vec![
                with(title, spec("Task title", "New task", 1)),
                with(
                    discovery.map(|d| &d.detail),
                    spec("Description", "Describe the work (optional)", 3),
                ),
            ],
            Self::Vote(_) | Self::Abandon | Self::Withdraw | Self::Cancel => {
                vec![spec("Reason", "Why?", 2)]
            }
            Self::Finding => vec![
                spec("Conclusion", "What did you conclude?", 2),
                spec("Detail", "How did you get there? (optional)", 4),
                spec("Uncertainty", "What is still uncertain? (optional)", 1),
            ],
            Self::Conclude => vec![spec("Summary", "What follows from the findings?", 3)],
            Self::Remark => vec![spec("Comment", "Comment", 1)],
        }
    }

    fn send_label(self) -> &'static str {
        match self {
            Self::NewObjective | Self::ToObjective => "Create objective",
            Self::Evidence(_) => "Add evidence",
            Self::Blocker => "Report blocker",
            Self::Task | Self::ToTask => "Create task",
            Self::Abandon => "Abandon objective",
            Self::Vote(Some(_)) => "Vote for this",
            Self::Vote(None) => "Vote for none",
            Self::Withdraw => "Withdraw decision",
            Self::Finding => "Submit finding",
            Self::Conclude => "Conclude",
            Self::Cancel => "Cancel investigation",
            Self::Remark => "Comment",
        }
    }

    fn done(self) -> Option<&'static str> {
        Some(match self {
            Self::NewObjective | Self::ToObjective => "Objective created.",
            Self::Task | Self::ToTask => "Task created.",
            Self::Vote(_) => "Your vote is in.",
            Self::Finding => "Your finding is in.",
            _ => return None,
        })
    }

    fn ends_something(self) -> bool {
        matches!(self, Self::Abandon | Self::Withdraw | Self::Cancel)
    }
}

/// `#12`, `F3`, `I2` or a web address.
fn source(state: &State, text: &str) -> Result<Option<Source>, SharedString> {
    let text = text.trim();
    let board = &state.strategy;
    if text.is_empty() {
        return Ok(None);
    }
    if text.starts_with("https://") || text.starts_with("http://") {
        return Ok(Some(Source::Url(text.into())));
    }
    let number = |prefix: char| text.strip_prefix([prefix, prefix.to_ascii_lowercase()]);
    let found = if let Some(n) = number('#') {
        let task = state.tasks.values().find(|t| t.number.to_string() == n);
        task.map(|t| Source::Task(t.id.clone()))
    } else if let Some(n) = number('F') {
        let discovery = board
            .discoveries
            .values()
            .find(|d| d.number.to_string() == n);
        discovery.map(|d| Source::Discovery(d.id.clone()))
    } else if let Some(n) = number('I') {
        let i = board
            .investigations
            .values()
            .find(|i| i.number.to_string() == n);
        i.map(|i| Source::Investigation(i.id.clone()))
    } else {
        None
    };
    match found {
        Some(source) => Ok(Some(source)),
        None => {
            Err(format!("“{text}” is not a task, discovery, investigation or web address.").into())
        }
    }
}

fn lines(text: &str) -> Vec<String> {
    let lines = text
        .lines()
        .map(|l| l.trim().trim_start_matches(['-', '*', '•']).trim());
    lines.filter(|l| !l.is_empty()).map(Into::into).collect()
}

impl Strategy {
    pub(super) fn begin(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        self.asked = None;
        if let Some(form) = &self.form
            && form.kind == kind
        {
            return window.focus(&form.fields[0].1.focus_handle(cx), cx);
        }
        let about = self.about().cloned();
        let session = self.session.read(cx);
        let state = session.state();
        let key = format!("strategy {kind:?} {about:?}");
        let drafts = [key.clone(), format!("{key} choice")];
        let draft = session.draft(&drafts[0]).cloned();
        let choice = session.draft(&drafts[1]).and_then(|c| c.parse().ok());
        let mut texts = draft.as_deref().map(|d| d.split(BETWEEN));
        let specs = kind.specs(about.as_ref(), &state);
        let last = specs.len() - 1;
        let fields: Vec<_> = specs
            .into_iter()
            .enumerate()
            .map(|(index, spec)| {
                let written = texts.as_mut().and_then(Iterator::next);
                let text = written.map_or(spec.text, Into::into);
                let input = cx.new(|cx| {
                    let input = Input::new(spec.placeholder, window, cx).label(spec.label);
                    match spec.rows {
                        1 => input,
                        _ if kind.page_title().is_some() && index == last => input.fill_height(),
                        _ if kind.page_title().is_some() => input.multiline(1..=3),
                        rows => input.multiline(rows..=8),
                    }
                });
                input.update(cx, |input, cx| input.set_text(text, cx));
                cx.subscribe_in(&input, window, Self::on_input).detach();
                (spec.label, input)
            })
            .collect();
        window.focus(&fields[0].1.focus_handle(cx), cx);
        self.form = Some(Form {
            kind,
            about,
            fields,
            // Medium confidence, or on its own.
            choice: choice.unwrap_or(usize::from(kind == Kind::Finding)),
            drafts: drafts.clone(),
            error: None,
            sending: false,
        });
        // It may have been sent before somebody closed it.
        let session = self.session.read(cx);
        if let Some(answers) = session.answer(&drafts) {
            self.wait(answers, cx);
        } else if session.unsure(&drafts).is_some() {
            let why = session.explain(&Error::OutcomeUnknown { op_id: Id::new() });
            self.refuse(why, cx);
        }
        cx.notify();
    }

    fn on_input(
        &mut self,
        input: &Entity<Input>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &self.form else { return };
        // A field of a form that is gone has nothing to say.
        let Some(at) = form.fields.iter().position(|(_, f)| f == input) else {
            return;
        };
        match event {
            InputEvent::Changed => self.keep(cx),
            InputEvent::Submit => match form.fields.get(at + 1) {
                Some((_, next)) if !window.modifiers().platform => {
                    window.focus(&next.focus_handle(cx), cx)
                }
                _ => self.send(cx),
            },
            InputEvent::Escape => {
                self.form = None;
                window.focus(&self.focus, cx);
            }
        }
        cx.notify();
    }

    /// Keeps what is written, for when the form opens again.
    fn keep(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        form.error = None;
        let texts: Vec<_> = form
            .fields
            .iter()
            .map(|(_, f)| f.read(cx).text().to_owned())
            .collect();
        let empty = texts.iter().all(|t| t.trim().is_empty());
        let text = if empty {
            String::new()
        } else {
            texts.join(&BETWEEN.to_string())
        };
        let choice = if empty {
            String::new()
        } else {
            form.choice.to_string()
        };
        let [key, choice_key] = form.drafts.clone();
        self.session.update(cx, |session, _| {
            session.set_draft(key, text);
            session.set_draft(choice_key, choice);
        });
    }

    fn action(&self, form: &Form, cx: &Context<Self>) -> Result<Action, SharedString> {
        let text = |index: usize| form.fields[index].1.read(cx).text().trim().to_owned();
        if text(0).is_empty() {
            return Err(format!("{} is empty.", form.fields[0].0).into());
        }
        let id = form
            .about
            .as_ref()
            .map(|a| a.id().clone())
            .unwrap_or_default();
        let objective = || {
            let mut draft = ObjectiveDraft {
                title: text(0),
                outcome: text(1),
                criteria: lines(&text(2)),
                project_id: self.project.clone(),
                ..ObjectiveDraft::default()
            };
            if draft.outcome.is_empty() {
                return Err("Say what is true when it is reached.");
            }
            if draft.criteria.is_empty() {
                return Err("Add at least one criterion.");
            }
            if let (Kind::NewObjective, Some(About::Objective(id))) = (form.kind, &form.about) {
                match form.choice {
                    // It takes the project of what it belongs to.
                    1 => (draft.parent, draft.project_id) = (Some(id.clone()), None),
                    2 => draft.depends_on.push(Dependency {
                        on: Node::Objective(id.clone()),
                        optional: false,
                    }),
                    _ => {}
                }
            }
            Ok(draft)
        };
        let task = |objective_id| TaskDraft {
            title: text(0),
            body: text(1),
            objective_id,
            ..TaskDraft::default()
        };
        Ok(match form.kind {
            Kind::NewObjective => Action::CreateObjective(objective()?),
            Kind::ToObjective => Action::DiscoveryToObjective {
                discovery_id: id,
                objective: objective()?,
            },
            Kind::Evidence(criterion) => {
                let state = self.session.read(cx).state();
                let source = source(&state, &text(1))?;
                let objective = state.strategy.objectives.get(&id);
                let known = objective.and_then(|o| o.criteria.iter().find(|c| c.id == criterion));
                // The command replaces the list, so what is there comes along.
                let mut evidence = known.map(|c| c.evidence.clone()).unwrap_or_default();
                if source.is_none() && evidence.iter().all(|e| e.source.is_none()) {
                    return Err("Say where others can check it.".into());
                }
                evidence.push(Evidence {
                    summary: text(0),
                    source,
                });
                Action::ProveCriterion {
                    objective_id: id,
                    criterion,
                    evidence,
                    note: String::new(),
                }
            }
            Kind::Blocker => Action::ReportBlocker {
                objective_id: id,
                task_id: None,
                note: text(0),
            },
            Kind::Task => Action::AddTask {
                task: task(Some(id)),
            },
            Kind::ToTask => {
                let state = self.session.read(cx).state();
                let discovery = state.strategy.discoveries.get(&id);
                // Work can only be added to an objective that is still open.
                let open = |o: &Id| {
                    let o = state.strategy.objectives.get(o);
                    o.is_some_and(|o| !o.status.is_closed())
                };
                let objective = discovery.and_then(|d| d.objective_id.clone()).filter(open);
                Action::DiscoveryToTask {
                    discovery_id: id,
                    task: task(objective),
                }
            }
            Kind::Abandon => Action::AbandonObjective {
                objective_id: id,
                reason: text(0),
            },
            Kind::Vote(option) => Action::Vote {
                decision_id: id,
                option,
                reason: text(0),
            },
            Kind::Withdraw => Action::WithdrawDecision {
                decision_id: id,
                reason: text(0),
            },
            Kind::Finding => Action::SubmitFinding {
                investigation_id: id,
                finding: FindingDraft {
                    conclusion: text(0),
                    detail: text(1),
                    uncertainty: text(2),
                    confidence: LEVELS[form.choice.min(2)],
                    evidence: vec![],
                },
            },
            Kind::Conclude => Action::ConcludeInvestigation {
                investigation_id: id,
                summary: text(0),
            },
            Kind::Cancel => Action::CancelInvestigation {
                investigation_id: id,
                reason: text(0),
            },
            Kind::Remark => Action::Remark {
                on: match form.about {
                    Some(About::Decision(_)) => Subject::Decision(id),
                    Some(About::Investigation(_)) => Subject::Investigation(id),
                    _ => Subject::Discovery(id),
                },
                body: text(0),
            },
        })
    }

    pub(super) fn send(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref().filter(|form| !form.sending) else {
            return;
        };
        let session = self.session.read(cx);
        let command = match session.unsure(&form.drafts).cloned() {
            Some(command) => Ok(command),
            None => self
                .action(form, cx)
                .map(|action| Command::Strategy(Box::new(action))),
        };
        let command = match command {
            Ok(command) => command,
            Err(why) => return self.refuse(why, cx),
        };
        let (scope, drafts) = (session.scope(), form.drafts.clone());
        // A text that nobody changed is no draft yet, but it is what gets sent.
        self.keep(cx);
        let answers = self.session.update(cx, |session, cx| {
            session.submit(&scope, drafts, command, cx)
        });
        self.wait(answers, cx);
        cx.notify();
    }

    /// The session carries the form on by itself. This only shows what became of it, if it is still open.
    fn wait(&mut self, mut answers: Answers, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        (form.sending, form.error) = (true, None);
        let (kind, drafts) = (form.kind, form.drafts.clone());
        cx.spawn(async move |this, cx| {
            let answer = answers.wait_for(Option::is_some).await;
            let answer = answer.ok().and_then(|answer| answer.clone());
            this.update(cx, |this, cx| {
                let shown = this.form.as_ref().is_some_and(|f| f.drafts == drafts);
                match answer {
                    Some(Ok((event, changed))) => {
                        if shown && !changed {
                            this.form = None;
                        } else if shown && let Some(form) = &mut this.form {
                            form.sending = false;
                        }
                        this.committed(kind, &event, shown && !changed, cx);
                    }
                    Some(Err(error)) => {
                        let why = this.session.read(cx).explain(&error);
                        if shown {
                            this.refuse(why, cx);
                        } else {
                            let notice = Some(Notice::error(why));
                            this.session
                                .update(cx, |session, cx| session.set_notice(notice, cx));
                        }
                    }
                    None => {
                        if let Some(form) = this.form.as_mut().filter(|_| shown) {
                            form.sending = false;
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn committed(&mut self, kind: Kind, event: &Event, shown: bool, cx: &mut Context<Self>) {
        // The ID of a created record is the operation ID.
        let id = event.op_id.clone();
        let notice = kind.done().map(|done| match kind {
            Kind::Task | Kind::ToTask => Notice::info(done).action("Open", move |_, cx| {
                cx.emit(SessionEvent::Show(id.clone()));
            }),
            _ => Notice::info(done),
        });
        if notice.is_some() {
            self.session
                .update(cx, |session, cx| session.set_notice(notice, cx));
        }
        if shown && matches!(kind, Kind::NewObjective | Kind::ToObjective) {
            self.go(About::Objective(event.op_id.clone()), cx);
        }
    }

    fn refuse(&mut self, why: SharedString, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form {
            (form.error, form.sending) = (Some(why), false);
        }
        cx.notify();
    }

    // ------------------------------------------------------------ drawing

    pub(super) fn is_writing(&self, kind: Kind) -> bool {
        self.form.as_ref().is_some_and(|f| f.kind == kind)
    }

    /// The map and its inspector are replaced while creating a document. Keep
    /// the relation to the selected record visible without squeezing the editor.
    pub(crate) fn creating(&self) -> bool {
        self.form
            .as_ref()
            .is_some_and(|f| f.kind.page_title().is_some())
    }

    pub(super) fn creation_page(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let form = self.form.as_ref()?;
        let heading = form.kind.page_title()?;
        let session = self.session.read(cx);
        let state = session.state();
        let objective = match &form.about {
            Some(About::Objective(id)) => state.strategy.objectives.get(id),
            _ => None,
        };
        let source = match &form.about {
            Some(About::Discovery(id)) => state.strategy.discoveries.get(id),
            _ => None,
        };
        let relation = match form.kind {
            Kind::NewObjective => {
                if let Some(o) = objective.filter(|o| !o.status.is_closed()) {
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(self.choices(
                                form,
                                vec![
                                    "On its own".into(),
                                    format!("Part of O{}", o.number).into(),
                                    format!("After O{}", o.number).into(),
                                ],
                                cx,
                            ))
                            .child(one_line("objective", o.title.clone()).flex_1()),
                    )
                } else {
                    self.project
                        .as_ref()
                        .and_then(|id| state.projects.get(id))
                        .map(|project| {
                            div().child(one_line("project", format!("Project · {}", project.name)))
                        })
                }
            }
            Kind::Task => objective
                .map(|o| div().child(one_line("objective", format!("Objective · {}", o.title)))),
            Kind::ToTask | Kind::ToObjective => source.map(|d| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .id("discovery")
                            .role(gpui::Role::Label)
                            .aria_value(format!("From finding F{} · {}", d.number, d.title))
                            .flex_1()
                            .child(format!("From finding F{}", d.number))
                            .tooltip(war_ui::tooltip(d.title.clone())),
                    )
                    .when(form.kind == Kind::ToTask, |el| el.child("Unassigned"))
            }),
            _ => unreachable!(),
        };
        let relation = relation.map(|el| el.text_color(color::MUTED).min_w_0());
        let (options, body, body_label) = match form.fields.as_slice() {
            [_, (_, outcome), (_, criteria)] => {
                let options = div().children(relation.map(|row| row.mb(px(16.)))).child(
                    div()
                        .layout_probe("objective-outcome")
                        .type_prose()
                        .child(outcome.clone()),
                );
                (Some(options), criteria, Some("Success criteria"))
            }
            [_, (_, description)] => (relation, description, None),
            _ => unreachable!(),
        };
        let page = crate::compose::Page {
            heading,
            title: &form.fields[0].1,
            options,
            body,
            body_label,
            error: form.error.clone(),
            buttons: self.form_buttons(form, cx),
        };
        Some(
            page.draw(session, &self.focus, window)
                .size_full()
                .on_action(cx.listener(|this, _: &crate::input::Escape, window, cx| {
                    this.back(window, cx);
                }))
                .on_action(cx.listener(|this, _: &crate::input::Submit, window, cx| {
                    if window.modifiers().platform {
                        this.send(cx)
                    } else {
                        cx.propagate()
                    }
                })),
        )
    }

    fn choices(
        &self,
        form: &Form,
        choices: Vec<SharedString>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id("choices")
            .role(gpui::Role::TabList)
            .flex()
            .flex_wrap()
            .gap(px(2.))
            .children(choices.into_iter().enumerate().map(|(index, choice)| {
                text_tab(("choice", index), choice, form.choice == index).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(form) = &mut this.form {
                            form.choice = index;
                        }
                        this.keep(cx);
                        cx.notify();
                    },
                ))
            }))
    }

    fn form_buttons(&self, form: &Form, cx: &Context<Self>) -> Div {
        let unsure = self.session.read(cx).unsure(&form.drafts).is_some();
        let label = if unsure {
            "Retry"
        } else {
            form.kind.send_label()
        };
        let send = Button::new("send", label).key("⌘↵").disabled(form.sending);
        let send = if form.kind.ends_something() {
            send.danger()
        } else {
            send.primary()
        };
        let mut cancel = Button::new("cancel", "Cancel").quiet();
        if form.kind.page_title().is_some() {
            cancel = cancel.key("esc");
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .child(cancel.on_click(cx.listener(|this, _, window, cx| {
                this.form = None;
                window.focus(&this.focus, cx);
                cx.notify();
            })))
            .child(send.on_click(cx.listener(|this, _, _, cx| this.send(cx))))
            .when(form.sending, |el| {
                el.child(orb("sending", Orb::Working, OrbSize::Inline))
            })
    }

    /// Short edits such as a vote or evidence stay beside their subject.
    pub(super) fn form(
        &self,
        kind: Kind,
        hint: Option<SharedString>,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let form = self.form.as_ref().filter(|form| form.kind == kind)?;
        let error = form.error.clone().map(|why| {
            div()
                .id("error")
                .role(gpui::Role::Alert)
                .aria_label(why.clone())
                .text_color(color::ACTION)
                .child(why)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .min_w_0()
                .py(px(10.))
                .children(
                    form.fields
                        .iter()
                        .map(|(_, input)| field().child(input.clone())),
                )
                .when(kind == Kind::Finding, |el| {
                    let levels = LEVELS.map(|l| format!("{} confidence", level(l)).into());
                    el.child(self.choices(form, levels.into(), cx))
                })
                .children(hint.map(|hint| div().type_label().text_color(color::MUTED).child(hint)))
                .children(error)
                .child(self.form_buttons(form, cx)),
        )
    }
}

const LEVELS: [Level; 3] = [Level::Low, Level::Medium, Level::High];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn criteria_are_lines_and_sources_must_exist() {
        assert_eq!(lines("- One\n\n * Two \nThree"), ["One", "Two", "Three"]);
        let state = State::default();
        assert_eq!(source(&state, " "), Ok(None));
        let url = "https://example.com/a";
        assert_eq!(source(&state, url), Ok(Some(Source::Url(url.into()))));
        for wrong in ["#12", "F3", "i1", "javascript:alert(1)", "é"] {
            assert!(source(&state, wrong).is_err(), "{wrong}");
        }
    }
}
