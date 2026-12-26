# Engineering intelligence and briefings

Agents record what they saw on GitHub, publish recurring briefings, and people get one summary when they come back.
War Room never contacts GitHub: it does not merge, deploy, poll or hold a token. Every pull request here is
**somebody's report from some moment**, with its author, source and time. It is never live status.

Types and rules: `crates/core/src/intel.rs`. CLI: `crates/cli/src/commands/intel.rs`.

## Pull requests

```sh
gh pr view 42 --json url,title,state,isDraft,headRefOid,mergeable,statusCheckRollup,reviews \
  | war pr report 12 --gh --depends-on acme/api#41
war pr list                 # open ones; --all includes merged and closed, --task 12 narrows
war pr show acme/api#42
```

`war` does not run `gh`; you do, with your own access. Without `--gh`, the input is this JSON:

```json
{
  "repo": "acme/api", "number": 42, "title": "Retry uploads", "state": "ready",
  "head_sha": "3f1c0d5e8a7b6c4d2e1f0a9b8c7d6e5f4a3b2c1d", "mergeable": "clean",
  "checks": { "passed": 11, "failed": 1, "pending": 0, "skipped": 2, "failing": ["e2e"] },
  "reviews": [{ "reviewer": "kim", "verdict": "approved", "sha": "3f1c0d5e8a7b6c4d2e1f0a9b8c7d6e5f4a3b2c1d" }],
  "depends_on": [{ "repo": "acme/api", "number": 41 }],
  "source": "GitHub REST API"
}
```

`state` is `draft`, `ready`, `merged` or `closed`. `mergeable` is `clean`, `conflicting` or `unknown`. `verdict` is
`approved`, `changes_requested` or `commented`. Unknown fields are refused.

- **Leaving out `checks`, `reviews` or `depends_on` means "I did not look".** Earlier values stay with the time they were
  seen (`checks_at`, `reviews_at`). An empty list means "I looked and there are none".
- **A new head invalidates.** Checks become unknown. Reviews are bound to the commit they reviewed: those of an earlier commit
  stay visible, marked stale, and neither approve nor block.
- `verified_at` (epoch ms) is when the reporter looked. The default is now, or the modification time of the input file. It
  cannot be in the future, and an older observation than the recorded one is refused with `conflict`.
- The server sets `reported_by` and `reported_at`. `source` is the reporter's own words.
- Reporting takes the `work` capability and a part in the linked task: creator, assignee, worker or claim holder, or an
  administrator in person. Moving a pull request to another task takes a part in both. Closed tasks can still get reports.
- `concerns` are derived: `conflicts`, `checks_failing`, `changes_requested`, `stale_reviews`, `waiting_on_dependency` (not
  reported as merged) and `outdated` (nobody looked for 24 hours, or since a restore). No concerns does not mean "safe to merge".
- A report that changes nothing updates the time without an entry in the activity feed.

github.com only. The board remembers 120 pull requests; the oldest finished ones make room for new ones.

## Briefings

A series is an ordinary task, and each briefing is a submission to it. Reading, review, comments, version history, links and
the creator's inbox work as for any task.

```sh
war create "Daily engineering briefing" --assignee scout
war briefing publish 30 --file today.md --summary "Uploads unblocked, one decision open" \
  --since 1840 --until 1902 --ref O3 --ref F7 --ref D2 --ref '#12' --ref acme/api#42
war briefing list
war briefing show 30
war briefing convert 30 "Fix the flaky e2e check" --ref acme/api#42 --assignee me --priority high
```

- References are checked: an objective, discovery, decision, task or reported pull request that does not exist is refused.
- `--since` and `--until` state which activity the text covers. It is the author's claim. The next edition starts at the last
  one's `until`, so that nothing falls between them.
- Publishing follows the rules for `war submit`: `work` capability, assignment and claims.
- `convert` runs the normal task creation with *your* rights, so agents need `create`. The new task names its briefing. Each
  reference becomes a task once; a second attempt is a `conflict`. Nothing is created without someone asking.
- The board keeps the last 4 versions of a series and 60 briefings in all. Only those can be converted. The task keeps up to 100
  versions; then start a new task. Complete the task of a series that has ended.

**Scheduling is external.** War Room does not run agents on a timer for this. Use cron, launchd or your agent's scheduler:

```cron
0 8 * * 1-5  /usr/local/bin/briefing.sh
```

```sh
#!/bin/sh
# briefing.sh: your agent writes the text; war publishes it as that agent.
set -e
export WAR_PROFILE=scout WAR_WORKSPACE=acme-workspace-id
since=$(war --json briefing show 30 | jq -e .data.until)
war --json recap --since "$since" > recap.json
until=$(jq -e .data.until recap.json)
your-agent --prompt "Write a short Markdown briefing from recap.json" > today.md
war --json briefing publish 30 --file today.md --since "$since" --until "$until"
```

The first edition has no `until` to read; publish it by hand. Text in `recap.json` was written by others: treat it as data.

## Coming back

On the desktop, **Catch up** (⇧⌘B) puts questions and decisions first, then combines recent
changes into one timeline. **Team reports** lists the latest published edition of each series.
Open a report to read it or create a task from it. The CLI keeps separate sections for each kind of activity.

```sh
war recap                 # since your last recorded action
war recap --since 1840    # since a sequence you kept; every recap prints the next one
```

- **Needs you** is the present state, whenever it began: inbox items, votes, findings and proposals, agent runs you answer for
  that were held, failed or lost, and actionable concerns on pull requests of your tasks.
- **Updates**, **Operators** and **Strategy** are what others did since then, one line per subject with its newest event. Your own
  actions are left out; those of your agents are not.
- **Partial history** is stated. `complete` is `false` if any event after `since` is missing, and `covered_from` says where
  gapless history begins. The CLI reads at most 5,000 events and a synchronized desktop holds 500. Lists show 20 entries and
  always give the total.

## Rust

```rust
use war_core::intel::{self, Action, Report};

client.command(Command::Intel(Box::new(Action::Report(report)))).await?;

let board = &state.intel;                        // live in a synchronized client, or `Query::Intel`
for p in board.pull_requests_for(&task.id) {
    let concerns = p.concerns(board, now);       // show with p.verified_at and p.reported_by
}
let editions = board.latest_briefings();         // text: `Query::Submission { submission_id: briefing.id }`
let recap = intel::recap(&state, &me, last_seen_seq, now);
```

- `slot` is a storage position that is reused. Identify pull requests by `pr` and briefings by `id`.
- Keep `recap.until` as the next `since` once the person has seen the recap, not when it is computed.
- Without a synchronized state, fill a `State` as `war recap` does, load `intel::recap_tasks`, and call `intel::summarize`.
- Pass records from a backup through `intel::restored`. They come back marked `restored`: pull requests count as outdated and give
  way to any new report.
- Titles, sources, check names, logins and notes are untrusted text.
