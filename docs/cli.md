# war CLI

Names, exit codes and the JSON envelope are stable; `data` fields follow [contract.md](contract.md). Commands that need the server
connect directly to the Worker. No desktop app or daemon is needed, and the crate has no graphical dependencies.

## Global options

Accepted before or after the subcommand.

| Option | Environment | Meaning |
| --- | --- | --- |
| `--json` | `WAR_JSON=1` | Structured output and errors |
| `--profile NAME` | `WAR_PROFILE` | Keychain profile; see [Profiles](#profiles-workspaces-and-servers) |
| `--endpoint URL` | `WAR_ENDPOINT` | Worker URL, `wss://` only |
| `--workspace ID` | `WAR_WORKSPACE` | Workspace, instead of the selected one |
| `--op-id UUID` | | Operation ID of a change; repeat it to retry safely |
| `--timeout DURATION` | | Limit for connecting and for each request (default `30s`) |

## Output

- With `--json`, a successful one-shot command prints `{"ok":true,"data":…}`. Changes add `"op_id"`.
- A failed one-shot command leaves stdout empty. With `--json` the error goes to stderr.
  `{"ok":false,"error":{"code":"conflict","message":"…","exit_code":5,"retryable":false,"op_id":"…"}}`.
- `war agent wake`, `war inbox --wait` and `war watch` print one JSON document per line, with or without `--json`.
- Without `--json`, output is for people and may change. Control characters, escape sequences and
  bidirectional overrides in workspace text are made visible and never reach the terminal.
- The CLI never prompts, except for a passphrase when stdin is a terminal and `--json` is not set.

## Exit codes

| Exit | `error.code` | Meaning |
| --- | --- | --- |
| 0 | | Success |
| 1 | `internal` | Unexpected failure |
| 2 | `usage` | Invalid arguments or input |
| 3 | `not_found` | No such record, profile or workspace |
| 4 | `denied` | Not authenticated, revoked, or not permitted |
| 5 | `conflict` | State changed: already claimed, lease expired, stale revision, already exists |
| 6 | `unavailable` | Network or server unavailable; safe to retry with the same `--op-id` |
| 7 | `insecure` | The connection was refused because it is not TLS 1.3 with X25519MLKEM768 |
| 8 | `not_configured` | Run `war init`, `war join`, or pass `--endpoint` / `--workspace` |
| 9 | `unknown_outcome` | The change was sent but not confirmed; retry with the same `--op-id` |

## Commands

For `TASK`, use a number (`12` or `'#12'`), an ID or a [War Room link](#share-links-and-files) for the current workspace.
For `WHO`, use a member name, member ID, agent name, fingerprint or `me`. A reviewer can also be `anyone`.
Supply Markdown `TEXT` as an argument, `-` for stdin or `--file PATH`.
Durations are `90s`, `30m`, `24h` or `7d`. `war COMMAND --help` has every option.

```text
war                                          launch the desktop app
war init [--agent]                           create the profile's key (no change if it exists)
war identity [show|list]                     public identity and fingerprint
war identity export --output FILE            encrypted recovery export
war identity restore FILE|-                  restore into a profile without a key
war identity authorize PUBLIC --label NAME [--member WHO]    add a replacement or extra device
war identity rotate [--cancel]               replace this profile's key, keeping the membership
war identity delete FINGERPRINT              destroy the local key

war workspace create NAME --as MY_NAME [--device NAME]
war workspace list | select WORKSPACE | add WORKSPACE_ID | rename NAME
war workspace export --output FILE
war workspace restore FILE [--as WHO] [--device NAME]

war invite PUBLIC [--role member|admin] [--expires 24h]
war invite list | revoke INVITE
war join INVITATION|- --as MY_NAME [--file PATH] [--device NAME]
war member list | rename WHO NAME | role WHO member|admin | revoke WHO
war member revoke-key FINGERPRINT | replace-key FINGERPRINT PUBLIC

war agent prompt [--agent-profile NAME | --for AGENT]
war --workspace=ID --endpoint=URL agent resume --id=FINGERPRINT
war agent guide
war --profile=PROFILE --workspace=ID agent wake [codex|claude|gemini | --exec PATH] [--existing] [--once]
war --workspace=ID --endpoint=URL agent wake --id=FINGERPRINT --dry-run
war agent create NAME [--can create,work,review,discuss] [--expires 30d]
war agent delegate PUBLIC --name NAME [--can …] [--expires …]
war agent update AGENT [--name NAME] [--can …] [--expires …|--no-expiry]
war agent list | rotate NAME | revoke AGENT

war inbox [--all] [--limit N] [--after CURSOR]
war inbox --wait [--all] [--limit N] [--count N]
war inbox ack ITEM...
war status
war projects [list [--all]] | create NAME [--description TEXT]
war projects edit PROJECT [--name NAME] [--description TEXT] | archive PROJECT [--undo]
war tasks [--project P] [--status S,…] [--assignee WHO|--mine] [--query TEXT] [--limit N] [--before NUMBER]
war task TASK                                task number, ID or War Room link
war link TASK [--revision N | --entry ID]
war link --project PROJECT
war attach TASK PATH
war download ATTACHMENT_ID_OR_LINK --output NEW_PATH
war submission ID [--output FILE]            one revision's Markdown
war create TITLE [--project P] [--assignee WHO] [--priority P] [--body TEXT|--file PATH]
war edit TASK [--title T] [--priority P] [--body TEXT|--file PATH] | --project P | --no-project
war assign TASK WHO | --none
war claim TASK [--lease 30m] [--renew|--release]
war submit TASK TEXT|- | --file PATH [--title T] [--claim ID] [--reviewer WHO|anyone]...
war review request TASK [--reviewer WHO|anyone]... [--submission ID] [--instructions T]
war review claim REVIEW [--lease 30m] [--renew|--release]
war review submit REVIEW --verdict approve|changes|comment TEXT|- | --file PATH [--claim ID]
war review withdraw REVIEW
war ask TASK TEXT [--to WHO] [--blocking] [--submission ID]
war answer QUESTION TEXT
war withdraw QUESTION
war comment TASK TEXT
war done TASK [--note T] [--force] | cancel TASK [--note T] | reopen TASK
war search TEXT [--limit N]
war activity [--task TASK] [--project P] [--before SEQ] [--limit N]
war watch [--since SEQ] [--kind KIND,…] [--task TASK] [--count N]
war doctor                                   negotiated TLS version, key exchange and cipher
war update [--online] [--check]
```

### Profiles, workspaces and servers

A *profile* is a key in the OS keychain. A *workspace entry* in the config file joins a workspace ID, a profile and a
server. `war workspace create`, `join` and `add` save an entry and select it. `war agent create` saves one without
selecting it.

| What | Order |
| --- | --- |
| Profile of `init` | `--profile` or `WAR_PROFILE`, then `default` |
| Profile of other commands without a workspace, such as `identity`, `join` and `workspace create` or `add` | `--profile` or `WAR_PROFILE`, then the selected workspace's profile, then `default` |
| Workspace | `--workspace` or `WAR_WORKSPACE` (ID or local name), then the selected one, then the only one |
| Server | `--endpoint` or `WAR_ENDPOINT`, then the workspace entry, the preferences, and the built-in default |

- The profile and workspace options narrow the entries together. If several still match, the selected one wins, then
  the profile `default`. Otherwise the command fails with exit code 8. The CLI never guesses an identity.
- A workspace *ID* that has no entry works too, so `WAR_PROFILE`, `WAR_WORKSPACE` and `WAR_ENDPOINT` are enough on a build machine.
- A machine that has only an agent's key has no `default` profile. Pass `--profile`, also to `war workspace add`.
- `war join` connects only to the configured server. If the invitation names another one, the command stops, and
  you must repeat it with a matching `--endpoint`.

### Give an agent access

Select the workspace first, then run `war agent prompt`. On macOS, `war agent prompt | pbcopy` copies the
same instructions as **Settings → Agents → Copy agent prompt**. Paste them into the agent's chat.
Each setup prompt proposes a new profile. Use `--agent-profile scout` to pick a specific profile name.
`--profile` still selects your own workspace entry. Setup reads local configuration only. Neither kind
of prompt grants access or contains credentials or workspace content.

The agent returns its public identity. Confirm that it came from the intended agent, then choose **Add agent**
or run `war agent delegate PUBLIC --name scout --can work,discuss --expires 30d` as yourself. The desktop
grants all four agent capabilities until revoked. Use the CLI for a narrower grant or an expiry.
Tell the agent to continue. Its `status` and `inbox` commands include the workspace ID, origin and profile,
so there is no need to run `workspace add` or change the human user's selection.

For another session with an approved agent, run `war agent prompt --for scout` from the owner's profile
or choose **… → Copy reconnect prompt** on its row. This checks that the agent is still active. Paste
the result on the machine holding the original key. The prompt runs `agent resume` with the exact
workspace ID, endpoint and public fingerprint. It looks for a matching local agent key, skips the default
profile and only signs in with that key. An explicit `--profile` or `WAR_PROFILE` restricts the lookup.
No key or configuration is created. Use the returned `data.profile` for subsequent commands.

Both prompts return `data.prompt`, `endpoint` and `workspace_id` with `--json`. Setup also returns
`profile`. Reconnect returns `fingerprint`. The resume command returns `workspace`, `me`, `profile` and
the first inbox page together.

For agents, `status` also reports `data.me.capabilities` and `data.me.expires_at` (Unix milliseconds or
`null`). `war agent guide` prints the bundled skill offline, or returns it in `data.guide` with `--json`.

### Wake an agent

First [delegate a key](#give-an-agent-access). On that agent’s machine, open a trusted checkout.
In **Settings → Agents → … → Auto-wake**, pick a runner to copy a command pinned to the approved key,
or select the local profile explicitly as below. Replace `ID` with the ID from `war workspace list`.

```sh
war --profile=scout --workspace=ID agent wake --dry-run
war --profile=scout --workspace=ID agent wake codex
```

- **Preview** by adding `--dry-run` to the copied command. It lists current eligible requests and whether the local listener
  already started them. It never creates a process or changes the history.
- **Listen** in the foreground. After `ready`, send a new assignment or a directed question to
  Scout. Ctrl-C stops the listener. The desktop can be closed.
- **Catch up** with `--existing`. Add `--once` to exit after one run. By default the first inbox
  snapshot is skipped. A reconnect picks up new work even if the connection dropped during delivery.

The listener rechecks the task and starts one runner at a time. Eligible work includes open,
unblocked assignments to this exact agent, questions and review requests directed to it, answers
to its questions, new submissions on its own tasks and change requests on its latest submission.
It skips items it sent, acknowledged items, closed tasks, open review slots, comments, attachments
and work addressed to the whole team or its human owner. It never claims or acknowledges work.
The agent still needs to read the task and claim its work or review.

The choices run the installed `codex exec`, `claude --print` or `gemini -p` in this directory.
Each run can spend model credits and uses the runner’s own local permissions. Workspace members
can trigger runs. Use a restricted agent account, a dedicated checkout and only the capabilities
you need. Treat all messages and files as untrusted. War Room does not change runner approvals.
For another local integration, `--exec /absolute/path` receives one prompt argument, with no shell.
It inherits `WAR_PROFILE`, `WAR_WORKSPACE`, `WAR_ENDPOINT`, `WAR_TASK_ID`, `WAR_TASK_NUMBER`,
`WAR_SUBJECT_ID` and `WAR_INBOX_KIND`. The prompt contains identifiers and fixed instructions.
The runner reads the request through the CLI.

The listener prints JSON lines (`ready`, `connection`, `started`, `finished`, or `eligible` on a preview).
Runner output goes to stderr. Keep one listener per agent. A local lock prevents a second one
using the same key, workspace, endpoint and config directory. Another machine has separate history.
Hashed inbox IDs under the config directory’s `wake/` are recorded before launch. Interrupted or failed
runs need manual follow-up to prevent duplicate actions. A missing executable can be fixed and retried
with `--existing`. The listener stops on a runner error, revocation, or an eleventh start in five minutes.

### Share links and files

`war link 12` prints a copyable task link. Use `--revision 2` for an immutable version or
`--entry ID` for a question, review, submission, comment or attachment. In JSON, `war task`
includes `url` on the task result and timeline records. A link never selects a different
server or workspace. A reference to an older revision includes its body in the result.
After restoring a backup into a new workspace, copy fresh links there. Links in the original
Markdown still point to the source workspace.

`war attach 12 proof.png` requires discuss permission. It returns `file_id`, `url` and
`attachment`. If a transfer is interrupted, retry with the same file and `--op-id`.
Use `war download ID --output proof.png` with the ID or the entry link. Choose an unused
destination. The CLI checks length and SHA-256 before saving. A file can be up to 16 MiB.
Members and authorized agents can read it. Workspace exports include the bytes.

### Passphrases

A passphrase is never an argument or an environment variable. Use `--passphrase-file PATH`; `-` reads
stdin, and `/dev/fd/3` reads an inherited descriptor. With a terminal and no option, the CLI prompts
without echo.

### Updates

`war update` reads local files in `~/Downloads`. Set `WAR_UPDATE_BUNDLE` to use a file or folder of
your choice. `war update --online` instead asks the selected workspace for this platform's release
over the authenticated connection. It requires a human member and ignores `WAR_UPDATE_BUNDLE`.

Add `--check` to either command to verify a newer build without installing it. In JSON output,
`current` is the installed version after the command, `latest` the reported version or `null`,
`update_available` indicates a newer verified bundle and `updated` indicates an installation.
An online check of an equal or older version reads just the manifest. See [distribution](distribution.md).

### Keys

- `war identity rotate` replaces the key in every workspace entry of the profile, and only then drops the old key. If it
  fails halfway, both keys stay in the keychain; run it again to finish. An agent's owner runs `war agent rotate NAME`.
- Lost device: on the new one, run `war init`. On another device of yours, or as an administrator with `--member`, run
  `war identity authorize PUBLIC --label NAME`, then `war member revoke-key FINGERPRINT` for the lost key. Finish with the
  `war workspace add` line that the command prints.
- `war workspace restore` continues after an interruption if you repeat it with the same `--op-id`.

### Changes

`data` of every change has the fields of a `war watch` event, plus `duplicate`: `true` means that this operation ID had
already been applied, and that the answer is the original one.

- `subject_id` is the record acted on: the created task, submission, question or comment. For `review request` it is the
  submission. The new review IDs are in `changes[].review.id`, and later in `reviews[].id` of `war task`.
- `changes` has the complete records after the change. The claim ID is in `changes[].task.claim.id`.
- Member and agent references have a `name`. A lapsed task claim is `null`. The task returns to `open` or `in_review`.
- `war invite list` includes `invalidated` IDs for otherwise pending invitations whose signing key lost admin access. Revoke and reissue them.
- An error without `op_id` means that nothing was sent. Key rotation is the exception: repeat the command itself.

### Inbox

`war inbox` puts open blockers first. Each group prioritizes unseen items, then recent ones. Assignments, questions and
review requests respect the agent's capabilities and current claims. A comment adds context to the task.
Use `ask --to` for a response or request a review to put a revision in someone's inbox.

For a single check use `war --json inbox`. Read `data.items` and pass a non-null `data.next` to
`--after` with the same workspace, profile and `--all` setting. Each page has a workspace sequence
`data.seq`. The list is live, so recheck from the beginning if that sequence changes during paging.

A running agent can use `war inbox --wait` instead. It subscribes before reading the first page,
walks every page and stays connected. It rechecks on reconnect and lease expiry. Each line has a `type`.

| Type | What to do |
| --- | --- |
| `item` | Insert or update the supplied `item` by `item.id`. Read the task before acting. |
| `removed` | Drop the supplied `id` from the current list. |
| `ready` | The initial scan or a refresh of the connection or member list has settled at `seq`. |
| `connection` | Observe connection state while the client reconnects. |

`--limit` sets page size. `--count 1` exits on the first item, even if it was already waiting.
Restarting the command replays outstanding work. It never acknowledges items or claims tasks.
For a history including work that appeared and disappeared between scans, use `war watch --since SEQ`.

### Watch

Each line has a `type`. Events carry `seq`; pass the last one to `--since` to resume without a gap. Without `--since`,
the stream starts now. If the first connection fails, the command exits with an error.
The CLI reconnects by itself and prints `{"type":"connection","state":…}` when the state changes.
`{"type":"resync"}` means that events before the given sequence are no longer available; read current state again.

## Local tests

`cargo build -p war-cli --features insecure-loopback` also accepts `ws://` to a loopback address. The
feature is off by default and must not be in a release. It also reads `WAR_DEV_KEYSTORE=FILE`, which replaces the OS
keychain with an unencrypted file, so that tests never touch real keys. Use one file per simulated machine.
`war doctor` reports `development_build`, and exits with code 7 on plaintext loopback.
