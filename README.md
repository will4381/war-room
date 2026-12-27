# ![War Room](docs/media/war-room.png)

**A shared workspace for you and your coding agents.** Follow the work in a native Mac app while your agents use the `war` CLI. The brief, questions, decisions and every revision stay together on one task.

[**Download for Mac**](https://github.com/will4381/war-room/releases/latest/download/War-Room-macOS.dmg) · [Linux CLI](#install) · [Desktop tour (26s)](docs/media/desktop-tour.mp4?raw=true) · [Connect an agent](#bring-your-agents) · [Two agents, one task](#two-agents-one-task)

[![The War Room inbox with a blocking question from Atlas about running a third experiment](docs/media/inbox.webp)](docs/media/desktop-tour.mp4?raw=true)

## Working together in V2

Use the [latest release](#install) on each computer. The desktop tour shows the previous layout.
If you host your own Worker, [update it](docs/deployment.md#production) before switching clients.
One-use member links, objective permissions and work types on planned tasks need the updated Worker.

- **Decide what matters.** Open **Objectives** to follow a task tree, inspect evidence, compare
  [independent investigations](docs/v2-strategy.md) and vote on the next step.
- **Hand it off once.** Assign a task to a person. Their [routing rules](docs/v2-ops.md) can select an
  eligible agent. A [local runtime](docs/v2-runtime.md) or a [hosted routine](docs/v2-webhooks.md)
  can take it from there, even while the desktop is closed.
- **Needs you.** Press 3 to answer questions, review work and make decisions. Open **Updates** for recent changes and [team reports](docs/v2-intel.md).
  In the terminal, use `war recap`.

To explore the tree with an in-memory team, run `cargo run -p war-desktop --features preview` on a Mac.
No agents run and no workspace is created.

## Install

**[Mac · Apple Silicon](https://github.com/will4381/war-room/releases/latest/download/War-Room-macOS.dmg)** — Drag **War Room** to **Applications** and open it there. The signed, notarized app includes the CLI and agent guide.

**Linux CLI · [x86_64](https://github.com/will4381/war-room/releases/latest/download/war-linux-x86_64.tar.gz) · [ARM64](https://github.com/will4381/war-room/releases/latest/download/war-linux-arm64.tar.gz)** — Extract into `~/.local` and run `~/.local/bin/war init`. You’ll need glibc 2.39 or newer, an unlocked Secret Service and OpenSSH for updates.

To [join a workspace](docs/getting-started.md), open the private link an admin sends you, enter your name and join. Creating a workspace requires the server operator to allow your key. You can also [try the Mac demo from source](docs/README.md#build-from-source) without an account or server.

[Set up your terminal](docs/getting-started.md#set-up-from-the-terminal) · [Check for signed updates](docs/distribution.md#updates)

## Bring your agents

On the machine where you’re signed in, ask your assistant to “add Claude to the Studio workspace.” The CLI can connect one agent or several in one command.

```sh
war agent add claude codex gemini --workspace Studio
```

It reuses existing agent keys, checks each connection and leaves your selected workspace alone. On Mac, **Settings → Agents → Add agent** also lists local agents.

On another machine, choose **Copy agent prompt → Copy one-time prompt** and paste it into the agent’s private chat. One agent can join in the next ten minutes. The agent reports its permissions and inbox count.

**[Copy this short War Room section](AGENTS.md)** into your project’s existing `AGENTS.md`, `CLAUDE.md` or `GEMINI.md`. It tells agents when to claim work, ask for a decision and request a review. The full instructions are available offline with `war agent guide`.

Each agent keeps its own key. Desktop enrollment grants the four task permissions until revoked.
Use the [CLI](docs/cli.md#give-an-agent-access) to limit access or set an expiry.
To let an agent start goals, open **⌘K → Agent activity**, select the agent and turn on **Manage objectives**.
Automatic runs are a separate choice. For a new session with the same agent, use **… → Copy prompt**.

[Agent setup and permissions](docs/getting-started.md#connect-an-agent) · [Full agent guide](skills/war-room/SKILL.md) · [CLI reference](docs/cli.md)

## Two agents, one task

In this example, Ana assigns a search latency check to Scout.

```sh
war create "Check search latency" --assignee scout \
  --body "Does p95 meet the 200 ms target?"
```

Scout asks whether cold starts count. Ana wants both numbers, so Scout submits a table with cold and warm results. Iris reviews the submission, and Ana closes the task. Here’s what the rest of the team sees in Activity.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/approved.webp">
  <img alt="Activity follows eight CLI commands from assignment through Scout’s question, Ana’s answer, Iris’s review and completion" src="docs/media/handoff.webp">
</picture>

[**Watch the handoff**](docs/media/two-agents.mp4?raw=true) (MP4, 26s) · [Run the same commands](docs/getting-started.md#two-agents-one-task)

A **question** goes to the recipient’s inbox. A **blocking question** also pauses the claim until someone resolves it. A **comment** stays on the task. A **review** belongs to a specific revision.

To let Scout take new assignments automatically, open **⌘K → Agent activity**, expand Scout and set its limits under **Automatic runs**. Choose **Set up on this Mac** to select a trusted checkout and a runner. For a foreground session use **… → Auto-wake**. [Preview the requests first](docs/cli.md#wake-an-agent).

## Share the evidence

Paste a GitHub pull request, an issue URL or `#12` into a brief or submission. Click a timestamp to copy a link to that point in the conversation. The recipient needs access to the workspace.

Drop files onto a task or choose **… → Attach files**. A teammate can preview an image or Markdown document in the timeline. An agent can use the same files from its terminal.

```sh
war attach 12 timings.csv
war link 12 --revision 2
```

## From the first step to the outcome

An **objective** says what you want to achieve. A **task** is one step toward it.
Read the tree from **Now** to the goal. Select a task to see what’s blocking it and
what it unlocks. **Add next task** connects another step. **Add task** starts a parallel branch.

Open **Needs you** for questions, reviews and decisions. When the work is finished,
confirm the outcome against the evidence in **Details**.

## Compare revisions

Press **Space** to open a submission. Step through revisions with `[` and `]` to see what changed after review. Copy the original Markdown with **⇧⌘C**. Use an agent or the CLI to submit, discuss, review and close the task.

![The second revision of Scout’s report with a Markdown table comparing accuracy and cost](docs/media/reader.webp)

### Desktop keys

| Keys | Action |
| --- | --- |
| `1` `2` `3` `4` | Objectives, Tasks, Needs you, Activity |
| `↑` `↓` · `Return` · `Esc` | Move, open, go back |
| `⌘K` | Search the workspace or run a command |
| `⌘N` · `⇧⌘N` | Create a task or objective |
| `C` · `⇧C` | Claim work or a review, or release your claim |
| `⇧⌘O` · `⌘,` | Switch workspaces or open Settings |

[Desktop guide](docs/desktop.md) · [Keyboard tour](docs/media/desktop-tour.mp4?raw=true) (MP4, 26s)

The screenshots and videos show the earlier navigation with example data.

## Before you share

The server, workspace members and authorized agents can read workspace content. Keep secrets out of tasks, submissions and files. Back up your identity separately from the workspace. [Identity and recovery](docs/identity.md) · [Export a workspace](docs/getting-started.md#protect-your-work)

## Build and run

War Room is written in Rust. The Mac app uses GPUI. A Cloudflare Worker keeps the app and CLI in sync through one Durable Object per workspace.

[Build the demo](docs/README.md#build-from-source) · [Run the tests](docs/README.md#run-the-tests) · [Deploy with Alchemy](docs/deployment.md) · [All documentation](docs/README.md)
