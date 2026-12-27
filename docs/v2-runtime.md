# Background runtime

A runtime starts a local agent when War Room dispatches work to it, without an open terminal. It is
optional. [Foreground wake](cli.md#wake-an-agent) uses the same dispatch and reservation rules.
A local lock allows one listener per agent key, workspace and server in a configuration directory.

One runtime is one agent key, in one workspace, with one runner and one folder. It runs as a service of
your own user: a LaunchAgent on macOS, a systemd user unit on Linux. It never needs administrator rights.

## Set it up

You need a [delegated agent key](cli.md#give-an-agent-access) on this machine, and an installed runner.

```sh
war --profile=scout --workspace=ID agent runtime install codex --cwd ~/code/app
war --profile=scout --workspace=ID agent runtime doctor
```

The owner enables **Automatic runs** in **⌘K → Agent activity** or with
`war --workspace=ID agent capabilities scout --enable --category work` on their own profile.
Until then the runtime waits. Previous assignments need an explicit deployment.
Each host reports its permitted categories, repository names and available capacity.
Its executable, local paths and local access settings stay on the host.

`install` saves the options and starts the service now and at every login. Repeat it to change an
option. The others keep their values, and the next run uses the new ones. `--no-service` only saves.

| Option | Meaning | Default |
| --- | --- | --- |
| `codex`, `claude`, `gemini`, `custom` | Runner. `custom` needs `--exec` | |
| `--exec PATH` | Program to start | found by name |
| `--cwd PATH` | Trusted checkout | current directory |
| `--model NAME` | Passed to the runner | the runner's own |
| `--share-model` | Show that name to workspace members | off |
| `--access` | `inherit`, `read-only` or `edit` | `inherit` |
| `--allow` | `work`, `review`, `question` | all that the owner enabled |
| `--max-concurrent N` | Runs at once, up to 8 | 1 |
| `--max-time DURATION` | For one run, 1 minute to 24 hours | 30m |
| `--max-per-hour N` | Started within any hour, up to 120 | 10 |
| `--repo acme/app` | Checkouts here, for routing. Members can see them | none |
| `--label TEXT` | Name of this machine for members | `Mac` or `Linux` |

The limits of the workspace apply as well. The stricter one wins.

The model stays local unless you choose **Show in workspace** or pass `--share-model` with
a configured name. Changing runner or model resets that choice. Use `--share-model=false`
to stop sharing on the next registration. Older events can still contain the previous name.
Only share a public identifier. The host reports this name, so it cannot establish which
model a provider ultimately ran. A runner using its own default reports no model.

## Control it

```sh
war agent runtime list
war agent runtime status            # settings, service, active and recent runs
war agent runtime pause             # nothing new on this machine, active runs finish
war agent runtime resume
war agent runtime restart           # after an update of War Room. Ends active runs
war agent runtime stop              # until the next login
war agent runtime disable           # also after the next login. `enable` turns it on again
war agent runtime uninstall         # removes the service, settings and logs, not the key
war agent runtime run               # in the foreground, instead of the service
```

With several runtimes, add the ID from `list`, or `--profile` and `--workspace`.

`pause` applies to this machine only. `war agent pause` applies to the agent everywhere.

## What a run does

1. An event says that work is queued for this agent. There is no polling, only a heartbeat every minute.
2. The runtime reserves the run. Only one host can, and the server also claims the task or review for it.
3. It writes the run down, asks the server for permission to start, and only then starts the runner.
4. The runner gets a fixed prompt with identifiers on stdin. It reads the task itself with `war`, as its
   own key. Titles, messages, links and files are never part of a prompt or a command line.
5. The heartbeat renews the reservation. The runtime ends the process if the run is cancelled or paused,
   the time limit is over, or the reservation could not be renewed.
6. It reports the outcome. A cancellation counts as confirmed only when no process of the run is left.

Each run has a process group. When the runner exits, the guard sends TERM to the remaining group
and then KILL if needed. A program that deliberately leaves that group is outside supervision.
The host records the outcome and operation ID locally before reporting the result. After a restart,
it resends a pending report under that ID, without launching the runner again. If the host cannot
confirm the group ended, the lease expires and the run becomes `lost`.

A reservation that never started can retry with backoff. Once a run has started, inspect the
result and any external effects before retrying it. A reconnect renews active leases immediately.
A successful runner exit tells you the process ended normally. Verify the submission, review or
answer on the task itself.

## Permissions

The runtime never turns off a sandbox or approvals, and has no option for that.

| `--access` | Codex | Claude Code | Gemini |
| --- | --- | --- | --- |
| `inherit` | your configuration | your configuration | your configuration |
| `read-only` | `--sandbox=read-only` | `--permission-mode=plan` | `--approval-mode=plan` |
| `edit` | `--sandbox=workspace-write` | `--permission-mode=acceptEdits` | `--approval-mode=auto_edit` |

Nobody can answer a question of a background agent, so a runner denies what is not allowed in advance.
The agent needs to run `war` with network access to read its task and to respond. Allow the
specific commands in the runner's own configuration for this folder. Codex blocks network access in both
sandbox modes by default, and refuses to run outside a git repository. On macOS, a folder in Documents,
Desktop or Downloads may need permission in **System Settings → Privacy & Security**.

A `custom` program gets the prompt on stdin, no arguments, and these variables, with names and
identifiers but no secret: `WAR_PROFILE`, `WAR_WORKSPACE`, `WAR_ENDPOINT`, `WAR_CONFIG_DIR`, `WAR_RUN_ID`,
`WAR_TASK_ID`, `WAR_TASK_NUMBER`, `WAR_SUBJECT_ID`, `WAR_INBOX_KIND`, `WAR_CLAIM_ID`, `WAR_ACCESS` and
`WAR_MODEL`. It enforces `WAR_ACCESS` itself. Exit code 0 means success.

The server learns the host's label, platform, runner name, capacity and repository names. It never learns
or chooses a path, program, model or argument.

## Files

Everything is in `runtime/` in the [configuration folder](client.md), readable only by you:
`ID.json` (settings), `ID.status` (last report) and `ID.runs/` (output of the last 20 runs, 1 MiB each).
Output can contain whatever the agent printed.

The key stays in the OS keychain. If that is locked, the service tries again every 30 seconds. If the key
was revoked or replaced, the service ends, and `status` says why.

On Linux, services of a user end at logout. `loginctl enable-linger` keeps them.

## Tests

The simulations use the built binary, the real domain rules, a key file and a harmless script. They never
install a service or start a real agent.

```sh
cargo test -p war-cli --features insecure-loopback --test runtime
cargo test -p war-client runtime::
```
