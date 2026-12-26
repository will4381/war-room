//! Choose at most one cue for a real committed operation. A change can carry
//! several records, including lease renewals that must stay silent.
use crate::audio::Cue;
use war_core::{ActivityKind as K, Actor, Change, Event, ops, strategy};

pub(super) fn cue(event: &Event, me: &Actor) -> Option<Cue> {
    let activity = &event.activity;
    if activity.kind.is_noise() {
        return None;
    }
    let incoming = activity.actor.principal_id() != me.principal_id();
    let mut cue = None;
    for change in &event.changes {
        let next = match change {
            Change::Task(t)
                if incoming
                    && matches!(activity.kind, K::TaskAssigned | K::TaskCreated)
                    && t.assignee.as_ref().is_some_and(|who| who.includes(me)) =>
            {
                Cue::Assignment
            }
            Change::Review(r)
                if incoming
                    && matches!(activity.kind, K::ReviewRequested | K::WorkSubmitted)
                    && r.reviewer.as_ref().is_some_and(|who| who.includes(me)) =>
            {
                Cue::Assignment
            }
            Change::Question(q)
                if incoming
                    && activity.kind == K::QuestionAsked
                    && q.target.as_ref().is_some_and(|who| who.includes(me)) =>
            {
                Cue::Question
            }
            Change::Strategy(record) => match &**record {
                strategy::Record::Discovery(d) if incoming && d.id == event.op_id => Cue::Discovery,
                strategy::Record::Decision(d)
                    if d.status == strategy::DecisionStatus::Agreed
                        && d.agreed_at == Some(activity.at) =>
                {
                    Cue::Decision
                }
                strategy::Record::Objective(o)
                    if o.status == strategy::ObjectiveStatus::Completed
                        && o.closed.as_ref().is_some_and(|c| c.at == activity.at) =>
                {
                    Cue::Objective
                }
                _ => continue,
            },
            Change::Ops(record)
                if matches!(&**record, ops::Record::Run(r)
                if r.accountable == me.member_id && r.status == ops::RunStatus::Running
                    && r.reservation.as_ref().is_some_and(|v| v.started_at == Some(activity.at))) =>
            {
                Cue::Deployed
            }
            _ => continue,
        };
        cue = cue.max(Some(next));
    }
    cue
}
