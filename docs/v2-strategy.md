# Strategy

Strategy connects tasks to the outcomes they are for. It adds objectives, dependencies, discoveries, decisions and
investigations around ordinary projects and tasks. Work itself still happens on tasks.

Nothing on this page starts work by itself. A proposal, a discovery or an agreed decision creates a task only when a
person asks for it.

Records have short references: objectives are `O1`, discoveries `F1`, decisions `D1` and investigations `I1`. Tasks stay
`#1`. Every command accepts these, full IDs and, for people, names or `me`. Add `--json` for structured output.

## Objectives

An objective has a wanted outcome, success criteria, responsible participants and linked tasks.

```sh
war objectives create "Launch in the EU" --outcome "EU customers can pay" \
  --criterion "A test payment settles" --responsible Alex --responsible Alex/bot
war objectives task O1 "Integrate payments" --assignee Alex/bot --role "Payment flow"
war objectives link O1 '#7' --role "Legal review" --optional
war objectives show O1
```

`show` lists what can start now, what is held back and why, and what is missing for completion. Tasks that are ready can
be done in parallel by different participants. That is how a joint operation works: one objective, with each task's
`--role` saying who is responsible for what.

Meet a criterion with evidence that others can check, then complete the objective:

```sh
war objectives prove O1 1 -e "Settled in the test run :: #4" -e "Receipt :: https://example.com/receipt"
war objectives complete O1
```

Write evidence as `SUMMARY :: SOURCE`. A source is a task, `F1`, `I1`, `submission:ID`, `comment:ID` or a URL. At least
one entry needs a source, and a task counts once it is done. Completion also needs all required tasks and active required
branches to be finished, dependencies to be met and no open blockers.

- **Branches** — `--parent O1` creates a branch and `--optional` lets the parent complete without it. Use `--propose` to
  suggest one. Agents can only propose. A person who is responsible for the parent uses `war objectives start` or
  `abandon`. Tasks of a proposal cannot be assigned through it or claimed.
- **Blockers** — `war objectives block O1 "Bank approval" [--task '#4']`, then `unblock O1 1`. These are for causes outside
  the workspace. Use a blocking question if someone here can answer.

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
`discuss` or `dismiss`. A person can turn one into work. The first command only shows what would be created:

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
permissions, and its owner must have enabled work in this project. A paused or offline operator can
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
| Start or reopen an objective, change or abandon one that has started | The same, but people only |
| Abandon a proposed or active branch | A human steward of the branch or its parent |
| Remove or loosen a dependency, unlink a task, clear a blocker | A person, or the agent that created the work or reported the blocker |
| Record or comment | Anyone. Agents need `discuss` |
| Turn a discovery into work, approve a follow-up | People only |
| Vote | The named person only |

Agents also need `create` to plan and `work` to prove and complete.
Reopen a completed objective before reopening one of its required tasks or a task used as evidence.

## Limits

A workspace holds up to 200 objectives, 2,000 planned tasks, 500 discoveries, 200 decisions and 200 investigations, and
1.5 MB of these records together. Decisions and investigations have up to 10 participants. A finding is at most 10 KB. Put
longer reports in a task submission and link to them after the findings are published.
