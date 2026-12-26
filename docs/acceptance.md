# Acceptance tests

Several people and their agents work together on one real local Worker (workerd). There is no fake backend.
See "Results" for what has really been run.

## Running

```sh
scripts/worker.sh dev                              # terminal 1: a local Worker; see docs/deployment.md
scripts/test-live.sh                               # terminal 2: everything
scripts/test-live.sh revocation                    # only tests whose name contains this
```

| Variable | Default | Meaning |
| --- | --- | --- |
| `WAR_TEST_ENDPOINT` | `ws://127.0.0.1:18787` | Use a literal loopback IP and port. Creation via `localhost` is denied. |
| `WAR_TEST_P95_MS` | `1000` | Limit for the 95th percentile of propagation |
| `WAR_TEST_BIN` | set by the script | A `war` binary built with `insecure-loopback` |
| `WAR_TEST_BUNDLE` | unset | Path to the expected bundle for this computer. When set, the private feed test compares every byte and the signature against this copy. |

The Worker must run without `WAR_WORKSPACE_CREATORS`, because every test founds a workspace with a new key.
Plain `cargo test` never runs the suite: it needs the `insecure-loopback` feature and `--ignored`.

## Safety

- Keys come from `PrivateIdentity::ephemeral` and exist only in memory. The CLI test uses `WAR_DEV_KEYSTORE` in a
  temporary directory with an empty environment. Before any command that needs a key, it checks that the binary
  is a development build, because any other build would open the real Keychain.
- The script tests a private copy of `war`, so another build in this checkout cannot swap it during the run.
- Both the script and the suite refuse anything but plaintext loopback, so a deployed Worker cannot be reached.
- Each test has its own workspace with a random ID. Local workspaces are not deleted afterwards: the protocol has no
  such command. Delete the Worker's local state directory to remove them.

## Coverage

Files: [multiplayer.rs](../tests/multiplayer.rs), [cli.rs](../tests/cli.rs), [harness.rs](../tests/harness.rs). Cargo finds them through
`crates/client/tests/multiplayer.rs`.

| Test | Proves |
| --- | --- |
| `a_task_goes_from_request_to_approved_result…` | Will (admin), Alex (invited member) and an agent each: project, task, assignment, claim, presence, blocking question and answer, Markdown revisions, independent review, completion, inbox, history, search. Both people see each step live |
| `exactly_one_of_four_simultaneous_claims_wins` | 10 races of 4 participants, and fencing of superseded claims |
| `an_operation_id_commits_once…` | The same operation from two devices at once, a later repeat, reuse by someone else, reuse after a refusal |
| `a_broken_connection_resumes…` | Offline work, resumption by sequence number, and a commit whose answer was lost |
| `a_long_absence_ends_with_a_complete_snapshot` | 520 missed events, a snapshot of several pages, then live again |
| `ten_readers_load_large_snapshots…` | Ten independent readers simultaneously load 3 MiB of task text and receive the next event with no sequence gap |
| `markdown_arrives_byte_for_byte…` | Round-trip control characters, bidirectional text and exactly 256 KiB. Reject embedded NUL and one byte over the limit. |
| `agents_and_members_stay_within_their_authority` | Read-only agent, capability changes on an open connection, admin-only actions, last admin, strangers |
| `an_invitation_admits_only_its_recipient…` | Theft, tampering, simultaneous joins, reuse, withdrawal, expiry, demoted inviter |
| `revocation_closes_open_connections…` | One agent, then a person on two devices: closed, refused again, claims released |
| `idle_sockets_keep_their_session…` | An owner and a delegated reader idle twice. Delivery preserves both session IDs, and revocation closes the existing agent connection. |
| `a_replaced_key_keeps_the_person…` | A second device, key replacement: the old key is cut off, membership and claims stay |
| `a_delegation_ends_on_time` | An expired agent can neither write nor receive |
| `a_signature_works_once…` | Replay, other purpose, other server, other key, command before signing in |
| `a_backup_restores_people_and_work…` | Export, restore into a new workspace, old keys still work |
| `changes_reach_everybody_quickly` | 100 commands, 300 arrivals: prints p50, p95 and maximum |
| `two_people_and_an_agent_finish_a_task_from_the_command_line` | The real `war`: exit codes, JSON envelope, files and pipes, retries, `watch` without a gap |
| `copied_agent_prompt_sets_up_a_separate_profile_without_switching` | Set up and reconnect an agent under a separate profile, even after renaming it. Check missing, personal and revoked keys and preserve the current workspace. |
| `inbox_wait_catches_up_and_follows_the_right_agent` | Reject impossible handoffs, put a blocker ahead of a newer assignment, follow one-row pages, remove a resolved question and deliver the next one. |
| `a_listening_agent_tracks_permissions_until_its_key_is_revoked` | Remove and restore the agent's work permission during the same stream. Revoking the key ends the process with a refusal. |
| `communication_attachments_links_and_restore_are_portable` | Share a file between keys, follow scoped links, verify retries, back up and restore bytes, and refuse a damaged backup. |
| `communication_wake_hands_direct_requests_to_each_runner` | Put temporary stand-ins for Codex, Claude and Gemini on an isolated PATH. Check a review request, an answer and requested changes. The runner gets IDs and fixed instructions, with no workspace prose. |
| `communication_wake_is_direct_and_runs_only_once_per_request` | Run a harmless local test executable for a direct question and assignment. Check the preview, duplicate listener lock, restart history, shared items and key revocation. No model or external service is called. |
| `a_release_is_private_and_leaves_the_workspace_unchanged` | Agent refusal, path validation, latest version, full release download and cleanup without changing workspace history |

## V2 handoffs

The multiplayer suite includes these cases. The runtime tests use the built CLI with local scripts
standing in for paid agents. The simulations use real identity, routing, claim, event and storage rules.

| Test filter | What must happen |
| --- | --- |
| `local_enrollment`, `remote_enrollment` | Reuse a local agent and redeem a one-use remote invitation while keeping the owner's active workspace. |
| `a_local_runtime_hands` | A submission from one listener queues a second listener for review. |
| `three_listeners_finish` | A hosted-agent stand-in reports an opportunity. Routing selects the investigator, an independent reviewer takes the review and the commercial question goes back to the scout. Both people decide. An explicit approval releases follow-up work. |
| `two_listeners_return_concealed` | Each investigator gets a distinct task and claim. Nobody receives the first finding through a task body while the second investigation is open. |
| `two_people_compare_sealed` | Compare the revealed findings and flag a review after a PR head changes. |
| `an_opportunity_reaches` | Observe the complete decision and evidence-backed objective on both human sessions, including the return briefing. |
| `two_hosts_reserve_once` | Competing hosts get a single reservation. Requesting cancellation cannot stand in for a confirmed stop. |

Every client also checks that its event sequence has no gap, repeat or swap, and that its derived inbox equals the server's.

## Hosted delivery

This separate test starts and stops its own local Worker. It needs the same Alchemy installation
as `scripts/worker.sh dev`, the compiled Worker and `curl`. It makes temporary keys and uses a local
HTTP receiver. It takes about two minutes because it waits for the real retry alarm.

```sh
scripts/worker.sh build
cargo test --locked -p war-cli --features insecure-loopback --test hosted -- --ignored
```

The receiver checks authentication and the exact set of fields. It returns a redirect on the first
attempt. After restarting the Worker with the same storage, a retry must arrive at the original
destination with the same delivery ID, without a client connection. An accepted delivery leaves
the run queued. The test agent then polls, reserves, starts, renews, submits and finishes.
A second reservation must fail, and the next assignment must wake the routine immediately.

## Results

On December 26, 2026 all 32 multiplayer cases passed with the compiled Rust Worker in local
Alchemy on Apple silicon. Each run measured acknowledgement of 100 commands and receipt of
300 events by the other participants. These measurements cover loopback only.

| Local run | Acknowledgement p50 / p95 | Receipt p50 / p95 |
| --- | --- | --- |
| First pass | 1.8 / 2.2 ms | 1.9 / 2.4 ms |
| Rerun during concurrent builds | 2.7 / 10.8 ms | 2.7 / 9.7 ms |

The separate hosted delivery test passed in three runs of 84 to 110 seconds. In each test both
attempts carried the same ID, the receiver saw no redirect request and the routine completed
one authenticated run.

The Linux ARM64 build passed 98 CLI and client tests. A fresh user in a disposable
container also passed the identity round trip through GNOME Keyring over D-Bus.
`systemd-analyze --user verify` accepted the unit generated by the CLI. The service
manager commands used a stand-in to avoid installing a listener. Both ARM64 and
emulated x86-64 packages were unpacked and checked against their binaries and agent guide.

A mixed-version check used the CLI built from the `v0.1.8` tag and the 0.2.0 development CLI
against the same local Worker. A watcher on 0.1.8 received the next task comment after an
objective was created and linked. Fresh reads and comments worked in both directions.
The older client refused the incomplete export. The 0.2.0 export included the objective.
The Worker regression test `an_old_client_can_follow_and_edit_tasks_across_new_events`
exercises the compatibility path without building the tag.

A separate SQLite regression test (`one_alarm_scan` in `war-worker`) queues 17 runs for one
operator, 16 linked to an objective. Scheduling the next alarm read the strategy board once.
The scan used 27 SQL statements, down from 141 before the per-decision cache.

A separate CLI check transferred empty and 16 MiB files byte for byte to another identity.
A file one byte over the limit was refused without leaving a comment.

Run `scripts/test-live.sh idle_sockets` against a fresh development instance. During the two
16-second idle periods, the real runtime hibernated both connections. On each wake the constructor
reported `War Room resumed 2 hibernated sockets`. Check for both messages in the development log
to distinguish hibernation from an uninterrupted idle connection. A separate [restart test](restart.md)
restarts the runtime and checks reconnection.

A refused command must be answered with its error before the socket is closed with `4403`. Otherwise the client can only
report an unknown outcome, and `a_delegation_ends_on_time` fails.

## Not covered

- TLS and the post-quantum key exchange: loopback is plaintext. `crates/client` tests that with a local TLS server.
- Production eviction, deployments and network latency outside this machine.
- The OS Keychain. The [desktop test](live-desktop.md) uses ephemeral keys.
- [Restart checks](restart.md) cover `war identity rotate`, `WAR_WORKSPACE_CREATORS` and lease expiry separately.
- Real provider accounts, their tool permissions, service managers at login and a public webhook destination.
- More than 11 connections, slow readers with backed-up sockets, and workspaces larger than the test fixtures.
