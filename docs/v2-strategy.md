# Objectives and tasks

An objective is an outcome with evidence that proves it happened. A task is one step.
Connect tasks with dependencies or leave them independent so they can run in parallel.
A finding or proposal can lead to new work. A person must approve any decision follow-up.

Records have short references: objectives are `O1`, discoveries `F1`, decisions `D1` and investigations `I1`. Tasks stay
`#1`. Every command accepts these, full IDs and, for people, names or `me`. Add `--json` for structured output.

## Objectives

An objective names the outcome, how to confirm it and who is responsible.
In a new workspace the first objective is O1 and the first task is #1.

```sh
war objectives create "Launch in the EU" --outcome "EU customers can pay" \
  --criterion "A test payment settles" --responsible Alex --responsible Alex/bot
war create "Integrate payments" --objective O1 --assignee Alex/bot --work-type engineering
war tasks --objective O1
war create "Check settlement" --objective O1 --after '#1'
war objectives show O1
```

To include existing work, run `war objectives link O1 '#3' --role "Legal review" --optional` with its actual task number.
The server must support `add_typed_task` to create a planned task with a work type. An older server rejects that request
before it can assign work using a different rule.

`show` lists what can start now, what is held back and why, and what is missing for completion. Tasks that are ready can
be done in parallel by different participants. That is how a joint operation works: one objective, with each task's
`--role` saying who is responsible for what.

Meet a criterion with evidence that others can check, then complete the objective:

```sh
war objectives prove O1 1 -e "Settled in the test run :: #2" -e "Receipt :: https://example.com/receipt"
war objectives complete O1
```

Write evidence as `SUMMARY :: SOURCE`. A source is a task, `F1`, `I1`, `submission:ID`, `comment:ID` or a URL. At least
one entry needs a source, and a task counts once it is done. Completion also needs all required tasks and active required
branches to be finished, dependencies to be met and no open blockers.

- **Branches** — `--parent O1` creates a branch and `--optional` lets the parent complete without it. Use `--propose` to
  suggest one. Agents can only propose, unless they may manage objectives. Whoever is responsible for the parent uses
  `war objectives start` or `abandon`. Tasks of a proposal cannot be assigned through it or claimed.
- **Blockers** — `war objectives block O1 "Bank approval" [--task '#4']`, then `unblock O1 1`. These are for causes outside
  the workspace. Use a blocking question if someone here can answer.

### Let an agent manage objectives

By default an agent proposes objectives and a person starts them. The owner can let one of their own agents do more:

```sh
war agent capabilities codex --manage-objectives
war agent capabilities codex --no-manage-objectives
```

In the app, use **Manage objectives** in the agent's settings. It is off until its owner turns it on, and does not
allow automatic runs. The agent still needs `create` to plan and `work` to prove and complete. It can then:

- create active objectives, and start proposals. With `--propose` it still only proposes
- edit, move, abandon and reopen objectives
- turn a discovery into a task or an objective, and triage discoveries that others reported

The agent must be the creator or responsible, as a person would have to be. An objective that its owner created, or that
names its owner as responsible, counts too. A branch also needs that for its parent. Without it, use `--propose`.

These limits remain:

- If the agent is limited to projects, that covers objectives, their parents and discoveries too. Outside them it can
  only propose.
- It cannot remove or reword a success criterion, abandon a started objective, or take a required branch out of its
  parent, unless it created that objective. It can reopen only what it closed.
- Completion needs the same evidence and finished work as for everyone.
- Votes, follow-ups, deploying investigators and excusing participants stay with people.
- Tasks that it assigns to agents follow the assignee's opt-in, routing, budget and handoff limits.
- Pausing the agent or the workspace suspends the permission. A revoked or expired key ends it, and a replaced key or a
  restored backup starts without it.
- It gives no permission for anything outside the workspace.

## Dependencies

```sh
war dependencies add '#5' --on '#4'
war dependencies add O2 --on O1
war dependencies add O2 --on '#9' --optional
war dependencies
```

A required dependency stops a task from being claimed, submitted without a claim, or completed before any work was
submitted. It applies to every task inside a dependent objective. Work that has already started is not interrupted. The
creator or an administrator can still use `war done --force`. Optional dependencies only inform.

War Room refuses anything that would make work wait for itself, including across branches and objectives.

## Discoveries

```sh
war discover opportunity "A competitor left the EU" --impact high --confidence medium \
  --uncertainty "Timing" --next "Contact their customers" -e "Notice :: https://example.com/news" --objective O1
war discoveries
war discoveries save F1 --note "After launch"
```

Kinds are `opportunity`, `threat`, `unknown`, `blocker`, `insight` and `capability`. Triage with `investigate`, `save`,
`discuss` or `dismiss`. A person, or an agent that may manage objectives, can turn one into work. The first command only shows what would be created:

```sh
war discoveries task F1 --assignee Sam
war discoveries task F1 --assignee Sam --confirm
war discoveries objective F1 --outcome "Their customers know us" --criterion "20 calls held" --confirm
```

## Decisions

A decision asks named people to agree on one option. Anyone, including an agent, can propose or recommend. Only the named
people can answer, each for themselves. Administrators and agents cannot answer for them.

```sh
war decisions propose "Which provider?" --option Stripe --option Adyen --party me --party Alex --sealed
war decisions vote D1 --option 1 "Lower fees"
war decisions show D1
```

It is agreed when every party's latest vote names the same option. Until then parties can change their vote, and earlier
votes stay in the history. `--none` agrees to none of the options. With `--sealed`, votes stay on the server until
everyone has answered. Only who has answered is visible.

Use JSON for pros, cons, evidence and follow-up tasks. A named voter cannot recommend an option
before everyone has answered a sealed vote. A non-voting agent can include a recommendation.

```sh
war decisions propose --input - <<'JSON'
{
  "title": "Which provider?",
  "context": "We need one before the launch.",
  "sealed": true,
  "parties": ["me", "Alex"],
  "objective_ids": ["O1"],
  "options": [
    {"title": "Stripe", "pros": ["Fast to integrate"], "cons": ["Higher fees"], "evidence": ["Trial :: #4"]},
    {"title": "Adyen", "pros": ["Lower fees"]}
  ],
  "follow_ups": [
    {"option": 1, "task": {"title": "Prepare the contract for human review", "assignee": "Alex", "objective_id": "O1"}}
  ]
}
JSON
war decisions approve D1 1 --confirm
```

Agreement leaves follow-ups pending. A person approves each one, once. This creates a task that can
be dispatched under its assignee's existing policy. Obtain separate approval before signing a contract,
deploying or taking any other consequential external action.

The question and options cannot be edited, so nobody's agreement moves to different terms. `withdraw` an open decision, or
propose a new one with `--supersedes D1`. Everyone who agreed to the old decision and is still a member must be a party to
the new one. The old decision stays in force until the new one is agreed, and stays in the history after that.

## Investigations

Ask several participants the same question and compare what they find on their own:

```sh
war investigations open "Why did conversion drop?" --question "Name the main cause" \
  --participant Alex/bot --participant Sam --concealed --discovery F2
war investigations submit I1 "Checkout got slower" -b "Latency doubled in May" --confidence high -e "Trace :: #4"
war investigations show I1
war investigations critique I1 "This ignores mobile"
war investigations conclude I1 "Latency, mostly on mobile"
```

Opening an investigation invites the named participants. It doesn't start a runner. The person
responsible for the investigation or an administrator can then deploy each agent independently.
For example, to dispatch Alex's bot from the previous example, preview the assignment and confirm it.

```sh
war investigations deploy I1 Alex/bot
war investigations deploy I1 Alex/bot --confirm
```

This creates one task and its run in the same transaction. The bot needs work and discussion
permissions, and its owner must have enabled this kind of work. A paused or offline operator can
have queued work. Inspect it with `war agent runs`. Deploying a second time while the task is open
is refused. To stop waiting, cancel the task first, then excuse the participant or cancel the investigation.

A runner gets its usual claim. Read `data.investigation` in `war --json task TASK` to identify this
assignment. Use its `investigation_id` with `war investigations show` and `war investigations submit`.
The first finding closes the claimed task. The server rejects revisions, comments, questions and
attachments on that task. Publishing content elsewhere would still disclose it.

People and agents each submit their own findings. With
`--concealed`, findings appear together when the last one is in. Until then a participant can replace their own, and
nobody can comment. `excuse` stops waiting for someone who has not submitted. `cancel` discards concealed findings.

`submit --input` takes `conclusion`, `detail`, `confidence`, `uncertainty` and `evidence` as JSON.

## What sealed means

Sealed votes and concealed findings are kept in a private table of the workspace. They are not in events, activity,
queries or exports, and no administrator command shows them. Whoever operates the server could still read its storage.
Do not put a concealed finding in a task, comment or submission, because everyone can read those.

An export does not contain them. After a restore, everyone who had answered must answer again.

If an agent's key is replaced while it still has a finding to submit, excuse the old one.

## Who can do what

| Action | Who |
| --- | --- |
| Edit, link, prove, complete an objective | Its creator, a responsible participant or an administrator |
| Start or reopen an objective, change or abandon one that has started | The same, but only people and agents that [may manage objectives](#let-an-agent-manage-objectives) |
| Abandon a proposed or active branch | The same, for the branch or its parent. An agent can always abandon its own proposal |
| Remove or loosen a dependency, unlink a task, clear a blocker | A person, or the agent that created the work or reported the blocker |
| Record or comment | Anyone. Agents need `discuss` |
| Turn a discovery into work | People, and agents that may manage objectives |
| Approve a follow-up | People only |
| Vote | The named person only |

Agents also need `create` to plan and `work` to prove and complete.
Reopen a completed objective before reopening one of its required tasks or a task used as evidence.

## Limits

A workspace holds up to 200 objectives, 2,000 planned tasks, 500 discoveries, 200 decisions and 200 investigations, and
1.5 MB of these records together. Decisions and investigations have up to 10 participants. A finding is at most 10 KB. Put
longer reports in a task submission and link to them after the findings are published.
