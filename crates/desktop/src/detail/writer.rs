//! A short text, on request only: the answer to a question, or what a revision still needs.
//! The session keeps the draft, and sends a form without a clear answer again as it was.

use gpui::Focusable as _;
use war_client::Error;
use war_core::{Command, Verdict};
use war_ui::{
    field,
    orb::{Orb, OrbSize, orb},
};

use super::*;
use crate::{
    input::{Input, InputEvent},
    session::{Answers, Form, Scope},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Writing {
    /// The question.
    Answer(Id),
    /// The review.
    Changes(Id),
}

pub(super) struct Writer {
    writing: Writing,
    /// Where this was written, and the only place where it is sent.
    scope: Scope,
    input: Entity<Input>,
    error: Option<SharedString>,
    sending: Option<Task<()>>,
}

impl Writing {
    /// A form has two texts. This one uses only the first.
    fn form(&self) -> Form {
        ["body", "none"].map(|part| format!("{self:?} {part}"))
    }

    fn command(&self, body: String) -> Command {
        match self {
            Self::Answer(id) => Command::AnswerQuestion {
                question_id: id.clone(),
                body,
            },
            Self::Changes(id) => Command::SubmitReview {
                review_id: id.clone(),
                claim_id: None,
                verdict: Verdict::ChangesRequested,
                body,
            },
        }
    }

    /// The name of the field, its button, and what is said afterwards.
    fn words(&self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Answer(_) => ("Your answer", "Send answer", "Answer sent."),
            Self::Changes(_) => (
                "What needs to change?",
                "Request changes",
                "Changes requested.",
            ),
        }
    }
}

impl Detail {
    pub(super) fn write(&mut self, writing: Writing, window: &mut Window, cx: &mut Context<Self>) {
        let (label, ..) = writing.words();
        let form = writing.form();
        let input = cx.new(|cx| Input::new(label, window, cx).multiline(3..=12).label(label));
        if let Some(text) = self.session.read(cx).draft(&form[0]).cloned() {
            input.update(cx, |input, cx| input.set_text(text, cx));
        }
        cx.subscribe(&input, |this, _, event, cx| match event {
            InputEvent::Changed => this.written(cx),
            InputEvent::Submit => this.send(cx),
            InputEvent::Escape => this.close_writer(cx),
        })
        .detach();
        window.focus(&input.focus_handle(cx), cx);

        // It may have been sent before it was closed.
        let session = self.session.read(cx);
        let answers = session.answer(&form);
        let unsure = answers.is_none() && session.unsure(&form).is_some();
        let error = unsure.then(|| session.explain(&Error::OutcomeUnknown { op_id: Id::new() }));
        self.writer = Some(Writer {
            writing,
            scope: session.scope(),
            input,
            error,
            sending: None,
        });
        if let Some(answers) = answers {
            self.wait(answers, cx);
        }
        self.sync(cx);
    }

    /// The draft stays with the session.
    fn close_writer(&mut self, cx: &mut Context<Self>) {
        self.writer = None;
        self.sync(cx);
        cx.emit(DetailEvent::Refocus);
    }

    fn written(&mut self, cx: &mut Context<Self>) {
        let Some(writer) = &mut self.writer else {
            return;
        };
        writer.error = None;
        let [key, _] = writer.writing.form();
        let text = writer.input.read(cx).text().to_owned();
        self.session
            .update(cx, |session, _| session.set_draft(key, text));
        // The field grows with its text.
        self.remeasure(cx);
    }

    fn remeasure(&mut self, cx: &mut Context<Self>) {
        self.list.remeasure_items(0..self.entries.len());
        cx.notify();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let Some(writer) = self.writer.as_ref().filter(|w| w.sending.is_none()) else {
            return;
        };
        let (scope, form) = (writer.scope.clone(), writer.writing.form());
        let body = writer.input.read(cx).text().to_owned();
        let session = self.session.read(cx);
        let command = match session.unsure(&form).cloned() {
            Some(command) => Ok(command),
            None => session.check(&session.state(), writer.writing.command(body)),
        };
        match command {
            Ok(command) => {
                let answers = self
                    .session
                    .update(cx, |session, cx| session.submit(&scope, form, command, cx));
                self.wait(answers, cx);
            }
            Err(why) => self.fail(why, cx),
        }
        self.remeasure(cx);
    }

    fn fail(&mut self, why: SharedString, cx: &mut Context<Self>) {
        if let Some(writer) = &mut self.writer {
            writer.error = Some(why);
        }
        self.remeasure(cx);
    }

    fn wait(&mut self, mut answers: Answers, cx: &mut Context<Self>) {
        let sending = cx.spawn(async move |this, cx| {
            let answer = answers.wait_for(Option::is_some).await;
            let answer = answer.ok().and_then(|answer| answer.clone());
            this.update(cx, |this, cx| {
                let Some(writer) = &mut this.writer else {
                    return;
                };
                writer.sending = None;
                let (_, _, done) = writer.writing.words();
                match answer {
                    Some(Ok((_, false))) => {
                        this.close_writer(cx);
                        this.session.update(cx, |session, cx| {
                            session.set_notice(Some(Notice::info(done)), cx)
                        });
                    }
                    Some(Ok((_, true))) => this.fail(
                        "Sent, without your later changes. They are still here.".into(),
                        cx,
                    ),
                    Some(Err(error)) => {
                        let why = this.session.read(cx).explain(&error);
                        this.fail(why, cx);
                    }
                    // Another workspace is open.
                    None => this.remeasure(cx),
                }
            })
            .ok();
        });
        if let Some(writer) = &mut self.writer {
            writer.error = None;
            writer.sending = Some(sending);
        }
    }

    pub(super) fn draw_writer(&self, cx: &Context<Self>) -> Option<Div> {
        let writer = self.writer.as_ref()?;
        let sending = writer.sending.is_some();
        let (_, send, _) = writer.writing.words();
        let unsure = self.session.read(cx).unsure(&writer.writing.form());
        let send = if unsure.is_some() { "Retry" } else { send };
        let error = writer.error.clone().map(|why| {
            div()
                .id("error")
                .role(Role::Alert)
                .aria_label(why.clone())
                .text_color(color::ACTION)
                .child(why)
        });
        Some(
            div()
                .pt(px(14.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(field().child(writer.input.clone()))
                .children(error)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            Button::new("send", send)
                                .primary()
                                .key("⌘↵")
                                .disabled(sending)
                                .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                        )
                        .child(
                            Button::new("cancel", "Cancel")
                                .quiet()
                                .key("esc")
                                .disabled(sending)
                                .on_click(cx.listener(|this, _, _, cx| this.close_writer(cx))),
                        )
                        .when(sending, |el| {
                            el.child(orb("sending", Orb::Working, OrbSize::Inline))
                        }),
                ),
        )
    }
}
