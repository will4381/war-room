# Worker

`crates/worker` (`war-worker`) is one Cloudflare Worker with one Durable Object class. Every workspace is its own
object with its own SQLite database. The messages are in [contract.md](contract.md). Building, running and deploying
are in [deployment.md](deployment.md).

## Deployment requirements

| Setting | Value |
| --- | --- |
| Main module | `crates/worker/build/index.js` with `index_bg.wasm`, written by `scripts/worker.sh build` |
| Compatibility date | `2026-11-24`, no flags |
| Durable Object binding | `WORKSPACES`, class `Workspace`. It must be SQLite-backed |
| Durable Object migration | None to write. Alchemy 2 declares the class as a SQLite export, without a tag such as `v1` |
| Variable | `WAR_WORKSPACE_CREATORS` |
| Private release assets | `ASSETS`, with `runWorkerFirst: true` and no HTML handling |
| Optional encrypted secret | `WAR_WEBHOOKS` contains the approved destinations for hosted operators |
| Alarm | One per workspace when a lease, routing change or webhook is due |
| KV, D1, R2 and external queues | None |

### Execution

Migration 0003 adds three replicated record tables and a private table for sealed responses.
An assignment and its queued run commit together. Each host must reserve the run, then get
a start acknowledgement. A heartbeat renews only the leases listed by that host. A late
or repeated alarm uses fresh state and rechecks authorization. Delivery bookkeeping
shares the run's transaction and leaves task completion to the ordinary work commands.

A [hosted operator](v2-webhooks.md) receives only workspace, agent, run and delivery IDs.
A local runtime uses the existing authenticated WebSocket. Workspaces without automation
need no periodic poll. See [routing and runs](v2-ops.md) for stop, expiry and recovery rules.

### Private updates

A signed-in human can query `release` for the latest manifest or `release_part` for one versioned chunk.
The public router never serves the staged files. The object checks target, version and index before the read,
and rechecks the session and membership after it. Each read has a 10 second limit. Up to eight can be pending
per workspace. A missing manifest means there is no build for that platform. See [deployment](deployment.md)
for staging and [distribution](distribution.md) for client verification.

### `WAR_WORKSPACE_CREATORS`

| Value | Who can create a workspace |
| --- | --- |
| `war identity` fingerprints, separated by commas or whitespace | These keys |
| Absent, empty, or with an entry that is not a fingerprint | Nobody |
| Exactly `local-development` | Every key, but only over a loopback IP address: `127.0.0.0/8` or `[::1]`, on any port. Names are refused, `localhost` too |

- It only gates creation. Joining and signing in do not depend on it.
- A key that is not allowed gets `forbidden`, after its proof was checked and before any storage is touched.
- [`infra/alchemy.run.ts`](../infra/alchemy.run.ts) sets `local-development` for `scripts/worker.sh dev` if the variable is unset. Nobody
  reaches a deployed Worker through a loopback address, so there the marker would admit nobody.
- Only with the marker, the Worker logs `War Room resumed N hibernated sockets` when an object returns to memory with
  open connections.

## Routes

| Request | Answer |
| --- | --- |
| `GET` or `HEAD` `/health` | `200`, without a Durable Object |
| `GET /v1/workspaces/{workspace_id}` with `Upgrade: websocket` | `101` |
| Any other path, or a malformed workspace ID | `404` |
| Any other method | `405` |
| No WebSocket upgrade, or a version other than 13 | `426` |
| An upgrade with an `Origin` header, which browsers always send | `403` |
| The object did not answer | `503`. Try again |

None of these tells whether the workspace exists.

## Inbox

The Worker checks the caller’s current permissions and claims before building each
inbox page. It keeps at most the requested number of candidates plus one
while ranking items, then applies the wire size limit. The next cursor refers to the last item returned.
`refresh_at` lets a connected client wake on lease or agent expiry without polling. A task lease paused
by a blocking question has no timer until the last blocker is resolved.

## Connections

1. The Worker accepts the socket and sends a challenge. The challenge is kept in the socket's attachment, together with
   the host and port from the URL of the upgrade request. Headers such as `X-Forwarded-Host` are ignored.
2. The first message must prove a key for that challenge, host and purpose. The challenge is used up before the proof is checked.
3. Each later message reads the key and its member from SQLite again. Memory holds no session state, only the request
   budgets below, so the object can hibernate between any two messages.

| Limit | Value | Beyond it |
| --- | --- | --- |
| First message | 16 KiB | Closed with `4400` |
| Later messages | 2 MiB | Closed with `4400` |
| Connections of one workspace without a proven key | 64 | The oldest is closed with `4401` |
| Connections of one key | 32 | The oldest is closed with `1013` |
| Requests of one key | 1,000 at once, refilled by 50 per second. `inbox`, `status`, `tasks`, `search`, `resync`, `release` and `release_part` count as 10 | `rate_limited`, and the connection stays open |
| ID of a new workspace | At least 16 characters, chosen at random | `invalid` |

| Close code | Meaning |
| --- | --- |
| `4400` | The message was malformed, binary or too long |
| `4401` | Not admitted: the proof was wrong or late, the key or workspace is unknown, or joining or creating was refused |
| `4403` | Access was revoked or has expired |
| `1011` | The server failed. Reconnect |
| `1013` | Too many connections with this key |

The close reason says why. A command that is refused because access ended gets its `error` first.

### Strangers

Anybody can open a WebSocket for any workspace ID, and that starts an object. It stays cheap:

- Nothing is read or written until a key is proven.
- A proven key that is unknown causes reads only. An unknown workspace and an unknown key get the same answer.
- Tables are created only for an allowed creator, in the transaction that creates the workspace. If that fails, no
  table remains.
- Cloudflare [removes an object](https://developers.cloudflare.com/durable-objects/best-practices/access-durable-objects-storage/#remove-a-durable-objects-storage)
  that never wrote to its storage once it shuts down. Local `workerd` keeps a 4 KiB file for each object it started.

### Revocation

After each commit, the access of every connection is checked in one pass. Whoever lost it is closed with `4403` and
receives nothing more. Then the others get the event and learn who left. An agent whose access expires is refused at its
next message. If it is silent, it is closed at the next event or change of presence, which it does not receive.

## Storage

- [The initial schema](../migrations/0001_init.sql) is followed by [attachment storage](../migrations/0002_files.sql). Each record is stored as `war-core` serializes it. Columns for keys,
  constraints and indexes are generated from that.
- `war-core` decides a command, and one `transactionSync` stores the records, the submission body and the activity row.
  Nothing is awaited in between, and any error rolls all of it back. Answers and events are sent after the commit.
- Activity rows are kept for ever, because their unique `op_id` recognizes repeated commands.
- The 10,000 newest events keep their changes. A client that missed up to 500 events and 8 MiB gets those events.
  Any other client gets a snapshot.
- An event that does not fit into one 2 MiB message is stored, and everybody gets a snapshot instead. The largest possible
  revocation is about 1.7 MB, so it always fits.
- A full database answers `limit_exceeded`, and a violated constraint `conflict`. Any other storage error is `internal`,
  with the detail only in the log.

**Migrations** run in a transaction when a workspace is first used after a deployment. Leave deployed
migrations intact. Give the next SQL file its own number and list it in `MIGRATIONS` in
[`db.rs`](../crates/worker/src/db.rs). Older code refuses a newer database, so a deployment with
a migration cannot be rolled back to the version before it.

### File storage

**Deploy the Worker before distributing file-enabled clients.** Migration 2 adds the
`file_parts` table and two indexes. The previous Worker refuses a workspace after it migrates.
There is no public download route. [The transfer protocol](contract.md#links-and-attachments)
uses the same authenticated socket as task commands.

- Each file can hold 16 MiB. A workspace can hold 4,096 files and 256 MiB of raw bytes.
  Base64 and SQLite indexes add storage overhead.
- Unfinished uploads share a separate 64 MiB and 512-part limit per workspace. A staged
  part expires after one hour. The next staging request removes expired parts.
- Reads and staging cost 10 request tokens per part. The Worker checks permissions on each
  request. Publishing verifies one chunk at a time inside the command transaction.

## Logs

- The Worker logs error texts and the count of resumed sockets, but no keys, names, IDs or content.
- Cloudflare's [invocation logs](https://developers.cloudflare.com/workers/observability/logs/workers-logs/) are on. They can contain the request URL, with
  the workspace ID, and the client's IP address. A workspace ID gives no access by itself.

## Tests

`cargo test -p war-worker` runs natively, on real SQLite with limits at least as strict as Cloudflare's. It covers everything
except [`runtime.rs`](../crates/worker/src/runtime.rs), the bindings to the Workers runtime. The tests build a new server for every call, as after
hibernation. They also compare the SQL with `war-core` over random histories: queries, snapshots, and an export restored
into a new workspace.

The bindings need `workerd`: see the [acceptance tests](acceptance.md), which include hibernation, and the [restart test](restart.md).

## Limitations

- Search covers all projects and tasks, but only the 5,000 newest submissions, reviews, questions and comments each.
- The Worker cannot see how much output is waiting for a slow client. It never sends `4408`, and the runtime buffers a
  large snapshot for a stalled connection.
- A person whose network vanished is shown as present until the runtime notices the broken connection.
- Somebody who knows a workspace ID can disturb new sign-ins by opening many connections quickly, because only 64 can wait
  for their proof. Open sessions continue. The remedy is a [rate limiting rule](https://developers.cloudflare.com/waf/rate-limiting-rules/) on `/v1/workspaces/`,
  which needs a custom domain instead of `workers.dev`.
- One workspace runs on one thread. Cloudflare's [limits](https://developers.cloudflare.com/durable-objects/platform/limits/) for an object are about 1,000 requests per second and
  10 GB, or 1 GB on the Free plan.
- No command deletes a workspace.
