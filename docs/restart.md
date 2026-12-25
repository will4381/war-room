# Restart test

`scripts/test-restart.sh` checks that files and the `war watch`, `war inbox --wait` and `war agent wake`
listeners survive a restart of the local Worker. It covers what `scripts/test-live.sh` cannot, because it starts and stops its own Worker.
See [acceptance.md](acceptance.md) for the main suite.

## Running

```sh
scripts/worker.sh build
cargo build --locked -p war-cli --features insecure-loopback
WAR_TEST_BIN=target/debug/war scripts/test-restart.sh
```

- The script builds nothing. It needs `curl`, `jq`, `nc`, `pgrep` and `uuidgen`.
- It takes at least one minute, because the shortest lease that the server accepts is one minute.
- Do not run `scripts/worker.sh build` at the same time. The local Worker reloads after a build, so the script fails
  if the build has changed.

| Exit | Meaning |
| --- | --- |
| 0 | Everything passed |
| 1 | A check failed. The message names the step, and the end of the Worker log follows |
| 2 | Something is missing: `WAR_TEST_BIN`, the Worker build, or a tool |

## Checks

Ana's key is the only one in `WAR_WORKSPACE_CREATORS`. Ben is invited.

| Step | Proves |
| --- | --- |
| First setup | Ben's key cannot create a workspace (`forbidden`), and the attempt leaves nothing behind. Ana's key can. Ben joins by invitation |
| Before the restart | `war watch` receives events live. Ben claims one task for 1 minute and one for the default 30 minutes. Ana gets `already_claimed` |
| Key replacement | `war identity rotate` works, and a copy of the old key gets `revoked` |
| Restart | While the Worker is down, commands exit with code 6. Afterwards a task with its comment, the members with their keys, and the history are identical |
| Attachments | Ben shares a binary file before rotation. After the restart Ana downloads it through the original entry link and compares every byte. |
| Agent wake | A local stand-in runs once for a direct assignment after the restart. It skips the initial backlog and a human assignment that becomes available later. |
| Watcher | The same process reconnects and delivers an event that was committed after the restart |
| Agent inbox | The original listener reconnects, catches up and picks up an expired assignment without a new write. Each item appears once. |
| Replaced key | The new key signs in as Ben and renews the claim made with the old key. The old key is still refused |
| Lease | After the minute, Ana claims the task. Ben's result under the old claim gets `claim_lost` |
| Event stream | No gap, repeat or `resync` in the whole run |

## Restart is not hibernation

| | This test | Hibernation at Cloudflare |
| --- | --- | --- |
| What ends | The whole local server: Alchemy gets `SIGTERM` and then kills `workerd` with `SIGKILL` | Only the Durable Object's memory |
| WebSockets | Closed. Clients must reconnect and sign in again | Stay open. Clients notice nothing |
| What must survive | SQLite data | SQLite data, and the session state attached to each socket |

So this test proves durable data and client recovery. It does **not** prove that a session continues after the object wakes
up on an open socket. The local object may or may not be evicted while the script waits for the lease; the script cannot tell,
and claims nothing about it.

## Safety

- Everything is in one temporary directory: configuration, keys, Worker data, logs and a private copy of `war`. It is
  deleted at the end, also after a failure or Ctrl-C. Only `target/tools/alchemy-home`, which `worker.sh` always uses, is outside.
- Before any command that needs a key, the script checks that `war` is a development build. Any other build would open
  the real Keychain.
- `war` and the Worker start with an empty environment and a temporary home directory, so they get no credentials, and
  other local Alchemy projects do not see this Worker.
- The port is random, between 20000 and 39999, on `127.0.0.1`. The script turns off Alchemy's version check, which would contact npm.
- Only processes that the script started are stopped, never by name. It fails if the port is still in use at the end.
- After `kill -9` of the script itself, nothing is cleaned up. Stop the remaining `alchemy dev` process and delete
  `$TMPDIR/war-restart.*`.

## Not covered

- Hibernation, eviction, deployments and power loss.
- Restarts in the middle of a command, and an absence that is long enough to need a snapshot. The main suite has a lost
  answer and a long absence, without a restart.
- `war member replace-key` for a lost device.

## Results

The complete script passed on December 24, 2026 with the real CLI and the Rust Worker under
Alchemy on macOS. The creator restriction held, and the replacement key retained its claim
across a process restart. The old key stayed revoked. The same watcher received every event
exactly once in order, and after lease expiry the server refused the previous holder's submission.
The saved link still downloaded the original bytes. The same wake listener reconnected and
started the test runner exactly once for a new direct assignment.
