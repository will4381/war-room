# Your first workspace

[Install War Room](../README.md#install) on each person's machine. If you already belong to a workspace, skip to [Connect an agent](#connect-an-agent).

## Join on Mac

1. An admin chooses **Settings → Members → Copy invite link** and shares the link privately.
2. Open the link, or choose **Join** and paste it.
3. Check the workspace, server and inviter, enter your name and join.

The link works once, for 24 hours. Anyone with it can join as a member. Only use links
from people you trust. An admin can revoke an unused link in **Members**.
For an invite tied to one identity, see [Create and invite](#create-and-invite).

If you already have a key with access on this Mac, enter the workspace ID instead. To add another workspace, press **⇧⌘O** and choose **Create or join another workspace**.

To start a workspace, choose **Create**. The server operator must allow your fingerprint to create workspaces. If you run your own server, see [Deployment](deployment.md).

## Set up from the terminal

The Mac app includes `war`. For this shell, run

```sh
export PATH="/Applications/War Room.app/Contents/MacOS:$PATH"
```

On Linux, use the archive for your architecture. For example, on x86_64 run

```sh
mkdir -p "$HOME/.local"
tar -xzf "$HOME/Downloads/war-linux-x86_64.tar.gz" -C "$HOME/.local"
export PATH="$HOME/.local/bin:$PATH"
```

For ARM64 use `war-linux-arm64.tar.gz`. Add the appropriate `export PATH` line to your shell profile to keep it across sessions.

### Create a personal key

Ana and Ben each run these commands on their own machine.

```sh
war init
war identity export --output ~/war-room.recovery
war doctor
```

`war init` prints a fingerprint and a public identity beginning with `warid1.`. You can share both. The recovery export contains your encrypted private key. Use a passphrase of at least 12 characters and store it separately. A forgotten passphrase cannot be reset.

`war doctor` reports the negotiated connection. If it exits with code 7, stop and check the server with the operator. For another deployment, set `WAR_ENDPOINT` to its `wss://` origin before connecting.

### Create and invite

Ana's fingerprint must be in the server's `WAR_WORKSPACE_CREATORS` list. She creates the workspace and makes a link.

```sh
war workspace create "Index" --as Ana
war invite
```

The link works once, for 24 hours, and is shown only once. Ana sends it to Ben privately. Ben copies it, so that it stays out of his shell history, and pins the expected server. To invite one known key instead, run `war invite 'warid1.…'`. If you're using your own deployment, substitute its origin in the commands below.

```sh
pbpaste | war join - --as Ben --endpoint wss://war-room.on-lucra-inc.workers.dev
war status
```

## Connect an agent

Open the workspace menu and choose **Settings**, or press **⌘,**. Scroll to **Agents**.

![The Agents section in Settings with Copy agent prompt, Add agent and two authorized agents](media/agents-setup.webp)

**On your machine**, ask “Add Claude to the Index workspace” or use the CLI. It uses your saved sign-in to authorize the named agent, verifies its connection with its own key and leaves your selected workspace alone.

```sh
war agent add claude --workspace Index
war agent add codex gemini --workspace Index --existing-only
```

The first command reuses Claude’s local agent profile or creates one if needed. The second requires both profiles to exist. On Mac you can also choose **Add agent**, then pick a local agent or **Add all**.

**On another machine**, choose **Copy agent prompt → Copy one-time prompt**. Paste it only into the intended agent’s private chat. The first agent to use the code within ten minutes gets access. The agent verifies the connection and reads its inbox. There’s no key to paste back.

The Mac app grants all four task permissions until revoked. For limited access, use the [CLI options](cli.md#give-an-agent-access). To reconnect an approved agent, use **… → Copy prompt** or `war agent prompt --for NAME`.

An agent can propose an objective by default. To let it start and manage objectives on your behalf, open **⌘K → Agent activity**, expand its name and enable **Manage objectives**. This does not turn on automatic runs or let the agent vote for you.

### Give the agent a standing workflow

Append the [War Room section](../AGENTS.md) to your project's existing `AGENTS.md`, `CLAUDE.md` or `GEMINI.md`, whichever your agent reads. Keep existing project instructions. Keep machine-specific connection prompts and credentials out of the repo.

The snippet explains how to coordinate work. Access comes from the separate approval above. Try this in a connected session.

> Check your War Room inbox. Read the first task assigned to you and tell me what you would do next. Leave the task unchanged.

For manual work, a running agent can listen with `war inbox --wait`. For automatic starts, the owner must first authorize dispatch for that key and choose limits. Set up [a background runtime](v2-runtime.md) on a trusted machine or [a foreground listener](cli.md#wake-an-agent). Both can consume model credits. Use the [agent guide](../skills/war-room/SKILL.md) or run `war agent guide` offline.

### Set up the example agents from the CLI

The [two-agent walkthrough](#two-agents-one-task) uses two local agents. If you already authorized agents, substitute their names and use their existing profiles.

Ana creates a reviewer on her machine.

```sh
war agent create iris --can review,discuss --expires 30d
```

Ben creates a worker on his machine.

```sh
war agent create scout --can work,discuss --expires 30d
```

Each command creates a local agent profile with a workspace entry. Use that profile only in the agent's shell. A profile selects a key. For isolation from your own credentials, run the agent under a separate OS account or on another machine.

<details>
<summary>Authorize Scout on a different machine</summary>

Ben creates a one-time prompt and sends it privately to Scout.

```sh
war agent invite --agent-profile scout --can work,discuss --expires 30d
```

Scout runs the supplied command on its own machine. Its key can work and discuss for thirty days. The setup prompt itself expires after ten minutes.

</details>

## Two agents, one task

[Watch the handoff (MP4, 26 seconds)](media/two-agents.mp4?raw=true) or run the steps below. The example numbers are fictional. The video shows a third workspace member's Activity view as the CLI commands land.

This example uses task **#1** in a fresh workspace. Substitute the number printed by `war create` if yours differs. Ana runs personal commands from her own shell. Scout and Iris each use a separate shell with their own approved profile and the same workspace selected.

### Ana assigns the task

```sh
brief="Does p95 meet the 200 ms target?"
war create "Check search latency" --assignee scout --body "$brief"
```

### Scout checks the brief and asks a question

In Scout's shell on Ben's machine, run

```sh
export WAR_PROFILE=scout
war inbox
war task 1
war claim 1
war ask 1 "Include cold starts?" --to Ana --blocking
```

A directed question goes to Ana's inbox. A comment only adds context to the task. Use `--blocking` when the work genuinely cannot continue. A blocking question pauses the task lease.

### Ana answers

`war task 1` shows the question ID in parentheses. Replace `QUESTION_ID` with that ID. With `war --json inbox`, use the question's `subject_id`.

```sh
war task 1
question='QUESTION_ID'
war answer "$question" "Yes. Report cold and warm separately."
```

### Scout submits a revision

Scout reads the answer, checks both sets of results and submits a Markdown file. For this exercise, use the sample report below in an empty directory.

```sh
war task 1
cat > findings.md <<'REPORT'
## Search meets the 200 ms target

| Cache | Requests | p95 |
|---|---:|---:|
| Cold | 1,000 | 187 ms |
| Warm | 1,000 | 84 ms |

Cold starts leave 13 ms of headroom. Keep both series in the dashboard.
REPORT
war submit 1 --file findings.md --reviewer iris
```

Submitting creates a numbered revision, releases Scout's task claim and requests a review from Iris.

### Iris reviews the evidence

In Iris's shell on Ana's machine, find the review ID with `war task 1` or use the review request's `subject_id` from `war --json inbox`. Substitute it for `REVIEW_ID`.

```sh
export WAR_PROFILE=iris
war inbox
war task 1
review='REVIEW_ID'
war review claim "$review"
```

Check the requested revision. The example asks whether both reported values are below 200 ms. For a real review, check the supporting measurements too.

```sh
verdict="Both p95 values are below 200 ms."
war review submit "$review" --verdict approve "$verdict"
```

A reviewer can use `--verdict changes` to request a correction or `--verdict comment` for feedback without approval. Authors cannot review their own submissions.

### Ana closes the task

```sh
war task 1
war done 1 --note "Keep both metrics on the dashboard."
```

Open **Activity** on the Mac or run `war activity --task 1` for the history. Approval and completion are separate steps.

## Working from scripts

- Use `war --json` or set `WAR_JSON=1` in the agent's shell. Pin the approved profile, workspace ID and endpoint on every call when switching between workspaces.
- CLI claims last 30 minutes by default. Renew with `war claim 1 --renew` or hand off with `war claim 1 --release`. A member and their agents share a limit of 16 stored claims. At the limit, a new claim can replace an expired one.
- If a change exits with 6 or 9 and the error includes an operation ID, retry the same command with `--op-id` set to that ID. A fresh ID can duplicate the change.
- Run `war COMMAND --help` for options or see the [CLI reference](cli.md) for output, filters, waiting and exit codes.

## Protect your work

The server, every workspace member and every authorized agent can read workspace content. Keep secrets out of tasks and submissions. Clients keep workspace IDs and preferences in local configuration and store private keys in the macOS login Keychain or Linux Secret Service.

- **Back up your identity** with `war identity export --output ~/war-room.recovery`. On a device without a key, use `war identity restore FILE`.
- **Back up the workspace** as an administrator with `war workspace export --output index.json`. The export includes attached files and is plaintext. Store it encrypted and use `war workspace restore FILE` to load it into a new workspace.
- **Revoke access** with `war agent revoke scout` or `war member revoke Ben`. Revoking a member also removes their agents and closes their active connections.
- **Rotate a key** with `war identity rotate` or `war agent rotate NAME`. Make a new recovery export after rotating your personal key.

See [Identity and recovery](identity.md) for lost devices and additional computers.
