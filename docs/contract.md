# War Room contract

Shared domain (`war-core`) and wire protocol (`war-protocol`), protocol version **1**.
Field-level truth is the Rust source: [types.rs](../crates/core/src/types.rs),
[protocol lib.rs](../crates/protocol/src/lib.rs). This page is what the types do not say.

Both crates are pure: no I/O, clock, randomness or cryptography, native and `wasm32`.

## Conventions

- One JSON message per WebSocket **text** frame on `GET /v1/workspaces/{workspace_id}`, at most 2 MiB.
- Enums are externally tagged, `snake_case`: `{"command":{"op_id":"…","command":{"claim_task":{"task_id":"…"}}}}`.
  Variants without fields are strings: `"status"`, `"finish_restore"`.
- IDs are strings, 1–64 of `[A-Za-z0-9_-]`. Times are `i64` epoch ms from the **server** clock. `seq` is `i64`.
- Keys, signatures and nonces are base64url without padding.
- **Op IDs** are client generated, 16–48 characters (use a UUID). A created record's ID **is** the op ID of the
  command that created it, so clients know it before the ack. Reviews are `{op_id}-{index}`.
- Length **43 is reserved** for key fingerprints. A `create_workspace` or `join_workspace` op ID becomes a member ID and
  must not be 43 characters, so a person can never take an agent's principal. Check with `is_valid_member_id`.
- Raw text frame `ping` is answered `pong` by the runtime, without waking the object.
- All bounds are in `war_core::limits`.

## Identity and signatures (`war-identity`)

`war-core` owns the data types and the exact bytes. `war-identity` signs, verifies and hashes.

| Item | Bytes |
| --- | --- |
| Fingerprint (`PublicIdentity.id`) | base64url(SHA-256(`identity.fingerprint_bytes()`)), 43 characters |
| Challenge response (`AuthProof.signature`) | sign `challenge.signing_bytes(identity.id, purpose, authority)` |
| Invitation (`SignedInvitation.signature`) | sign `invitation.signing_bytes()` |
| Invitation link | the same, under `war-room/invitation-link/v1` with `link_from` as the last field |
| Agent setup (`SignedAgentPass.signature`) | sign `grant.signing_bytes()` under `war-room/agent-pass/v1` |

`signing_bytes(domain, fields)` prefixes each part with its u32 big-endian length, domain first. The challenge fields are, in
order: `"war-room/auth/v1"`, session ID, workspace ID, nonce, `expires_at` in decimal, identity ID, purpose, authority.

**Authority** is lowercase `host`, or `host:port` when the port is not the scheme default (`war.example.com`,
`127.0.0.1:8787`). Each side uses what it knows itself and never a value from a frame: the client `Endpoint::authority()`, the Worker
the URL of the upgrade request, kept with the socket. It is not on the wire. A mismatch fails as `unauthenticated`, so a
hostile server cannot relay another server's challenge.

`algorithm` is `"ed25519"` today. A future algorithm is a new variant; membership is bound to `member_id`,
so accounts survive a change of key or algorithm.

## Connecting

```text
S→C challenge { protocol, challenge { session_id, workspace_id, nonce, expires_at }, server_time }
C→S authenticate { proof, sync }
  | create_workspace { proof, op_id, workspace_name, member_name, device_label, restore, sync }
  | join_workspace   { proof, op_id, invitation, link_proof?, member_name, device_label, sync }
  | enroll_agent    { proof, pass, label, sync }
S→C welcome { session_id, workspace, member, identity, seq, server_time, presence }
S→C snapshot… | events…        (per `sync`)
```

- The server speaks first. The client checks `protocol` and `workspace_id`, then signs for the authority it dialed. The
  purpose is implied by the message, so a signature made to join cannot authenticate.
- The challenge is single use, 30 s, bound to one socket. Consume it before verifying. Failure closes with `4401`.
- `sync`: `"none"` (one-shot CLI: replies and acks only), `"snapshot"`, or `{"since": seq}`.
  `resync { sync }` changes it later and restarts delivery from there.
- Workspace creation needs no extra secret: the Worker checks the **proven** fingerprint against its allow-list.
- Create or join whose welcome was lost: retrying returns `workspace_exists` / `already_member`; then `authenticate`.

### Invitation links

A link is `warroom://join/<warinvite1 code>.<seed>`. The inviter's client makes a key for it, and registers an ordinary invitation
whose `recipient_id` is that key's fingerprint and whose `link_from` is the inviter's name. Only the link contains the
seed. It never reaches the server, a snapshot, an event or an export. The one who joins signs the challenge with their own
key (`proof`) and with the link's key (`link_proof`), and becomes a member with their own. The Worker requires `link_proof` exactly
when `link_from` is set. Links are for members only and last at most 24 hours. Expiry, revocation, single use and the
inviter's current authority work as for every invitation. A server without this feature refuses to register a link.

### One-time agent enrollment

A signed setup code is a bearer grant for one agent. It contains the operator's public key and
member ID, workspace ID, server authority, operation ID, issue time, capabilities and optional agent
expiry. The code expires after ten minutes. The Worker verifies the joining key's `enroll_agent`
challenge proof and the owner's signature, then checks that the owner is still an active human
in that workspace. It commits a normal `AuthorizeAgent` using the signed operation ID. Only the
first proven agent key may retry the same grant. Success, replay and rejection never expose
the code in activity, presence or a snapshot. An agent cannot authorize another agent.

## Commands, acks, events

- `command { op_id, command }` → `ack { event, duplicate }` or `error { reply_to: op_id, error }`.
- One committed command = one `Event` = one `seq` = one activity row. `changes` are **full-record upserts**, never
  deletes, so applying is "replace by ID".
- The issuing session gets its event in the `ack` only. Every other syncing session gets `events`. Each socket
  sees strictly ascending, contiguous `seq`.
- Retrying an op ID returns the original event with `duplicate: true`. The same op ID from another identity is `op_conflict`.
  Rejected commands are not recorded.
- Clients apply with `State::apply(&event)`: `Applied`, `Duplicate` (ignore), or `Gap` (send `resync { since: state.seq }`).
- Submission bodies are **not** in events or snapshots. Fetch with `query submission`.

### Snapshot contents

Pages share one `seq`; feed each to `State::load_page` and reveal the UI when it returns `true`.
Pages include workspace, members, identities, projects, pending invites and all non-closed tasks.
They include the 500 most recently updated closed tasks and retain older tasks referenced by strategy plans,
pull requests and briefing series. Clients receive submission metadata, reviews and questions for those tasks,
their own inbox receipts and up to 500 recent activity rows excluding runtime ticks.
Query a task on opening it and use `State::put` to load comments.

An event carries only the records it changed. If one brings a task that the client did not have, such as an old closed task
being reopened, its submissions, reviews and questions are missing too, and so are their inbox items: `query task`, follow
`older`, and `State::put` the reply.

### New records on protocol 1

An authentication proof can advertise `extensions: true`. This flag controls output
compatibility only. It does not confer access and does not change the identity proof.
Missing flags, including on pre-upgrade hibernated sockets, select the old projection.
Such clients retain their task, review, question, file and presence data. New-only events
carry the same operation ID and sequence as invisible bookkeeping. An old exporter fails
explicitly if it would miss a strategy or intelligence record.

`ops`, `strategy` and `intel` are command families, query names and public change kinds.
Their changes share the base command's transaction and sequence. A strategy task,
a briefing submission or a reservation can therefore include ordinary task changes too.
Snapshots and replay use the same public records. `objective_id` is an optional presence
field and is cleared on leaving an objective. Runtime heartbeats are silent in Activity.

The server stores sealed responses in a separate table. Reads, raw events, snapshots,
replay, acknowledgement retries and exports contain no unrevealed preference or finding.
The last required response publishes the collection and deletes the private rows in one
transaction. Backups do not transport active execution permissions or reservations.
Restored PR reports require fresh verification.

See [routing and execution](v2-ops.md), [strategy](v2-strategy.md) and
[engineering reports](v2-intel.md) for the command contracts.

## Links and attachments

`warroom://HOST[:PORT]/WORKSPACE/task/NUMBER` identifies a task. Append `/revision/VERSION` or
`/entry/ID` for a revision or a timeline record. Projects use `/project/ID` in place of
`/task/NUMBER`. Links contain no credential. Clients resolve them against known memberships.
Desktop links can prompt for an explicit switch. CLI links must match the selected scope.

1. Send authenticated `stage_file` frames with a unique `request_id`, the future operation ID as
   `file_id`, a zero-based `index` and standard padded Base64 `data`. Each raw part is 512 KiB,
   except the last. An empty file has one empty part. A `staged` reply publishes nothing.
2. Use the same operation ID for `attach_file` with `task_id` and an `attachment` containing
   `name`, `bytes` and lowercase hex `sha256`. Only the uploader can publish those parts. Both steps
   require discuss permission. The transaction checks completeness and integrity before exposing
   the bytes and a `comment_added` event. Its optional `attachment_name` lets Activity identify
   the file without fetching comment history. Older readers see the fallback comment text.
3. The comment ID is the file ID. Query `file_part` with `file_id` and `index` on the authenticated
   socket. Check the returned `attachment` against the comment and verify decoded `data` before use.
   Files never appear as anonymous URLs or inline bytes in snapshots.

## Authenticated update feed

Anyone can download the installers from GitHub. Only a signed-in human member can query releases
through the Worker. These reads do not advance the workspace sequence.

| Query | Result |
| --- | --- |
| `release { target }` | `release` with `target`, `version`, `bytes` and the detached OpenSSH `signature`, or `null` for an absent build |
| `release_part { target, version, index }` | `release_part` with one standard Base64 string. Index starts at zero. |

Targets are `macos-aarch64`, `macos-x86_64`, `linux-aarch64` and `linux-x86_64`. Version is
canonical decimal `X.Y.Z`. A bundle must be nonempty and at most 64 MiB.
Each part decodes to exactly 768 KiB except the last, which holds the remainder. Access is checked
again before delivery. The signature covers the complete bundle. The installed updater checks it against
its own release key before unpacking and comparing the target and version in `release.json`.

## Worker integration

```rust
// Every command, in one storage transaction:
if let Some(row) = activity_by_op_id(&op_id) { /* same identity → duplicate ack, else OpConflict */ }
let op = Op { op_id, identity_id: session.identity_id, seq: last_seq + 1, now };
let Decision { event, bodies } = decide(&store, &op, command)?;   // authorizes from the store, every time
// upsert event.changes, insert bodies, insert the activity row (UNIQUE op_id) with event.changes as JSON
// commit → ack → broadcast → close sockets of event.revoked_identities()
```

- `Store` is the read side: point lookups plus a few small lists. Implement it over SQLite, or load a `State`
  (it implements `Store`) and `apply` each event after commit.
- Core decides every claim. `tasks_claimed_by` and `reviews_claimed_by` return all stored claims of the member, lapsed ones
  included, which are never more than `CLAIMS_PER_MEMBER` (16) together. The Worker never settles, moves or releases claims itself.
- The largest revocation, 100 keys and 16 records whose text JSON escapes to six times its size, is a 1.7 MB event. It fits a
  2 MB SQLite row and one message, so it is always stored and sent whole.
- SQL that filters or counts by status must agree with `status_at`: with an active claim, a task that is not closed is
  `in_progress` even if it is stored as `in_review`; without one, a stored `in_progress` is `open`.
- `create_workspace(&store, &op, workspace_id, &identity, …)` and `join_workspace(&store, &op, workspace_id, &identity, …)`
  return the same `Decision`. `op.identity_id` is the proven key.
- **The Worker must, using `war-identity`:** verify the proof (fingerprint = key, and its own authority); for `create_invite` and
  `join_workspace`, verify the invitation signature, and for a link also `link_proof`; for `authorize_device`, `authorize_agent` and `replace_key`,
  check that the fingerprint matches the key. Core checks shape, authority and state, not cryptography.
- Call `authorize(&store, identity_id, now)` before answering queries, and before sending to a socket whose identity
  has `expires_at`. On `revoked`, close with `4403`.
- `export` requires `access.is_admin()`. An inbox query uses `access.inbox` with the principal and its current permissions.
- Never prune activity rows: they are the op-ID deduplication. Old `changes` JSON may be nulled; serve such gaps as a snapshot.
- Keep every frame bounded with the `war_protocol` helpers: `snapshot_pages(seq, changes, activity)`,
  `page_task_detail(detail, before)` for `task` and `task_history`, and `take_page(rows, query_limit(limit))` for
  `inbox`, `tasks`, `activity` and `export`. `members` returns pending invites only.
- Views (`inbox`, `list_tasks`, `search`, `status`, `task_detail`) run on a `State`, which may hold only the rows a
  query needs.

## Rules

**Principal.** A person is one principal across their devices (`member_id`); each agent key is its own (`identity_id`). Claims, review independence
and inbox acks are per principal. A `Target` is a member (any of their devices or agents) or one agent of that member; the
agent's owner can always act for it.

**Authority**

| | Admin (human) | Member (human) | Agent |
| --- | --- | --- | --- |
| Rename workspace, invites, roles, revoke others, export, restore | ✓ | | |
| Devices, agents, key replacement, revocation | any | own | |
| Create projects / edit projects | ✓ / any | ✓ / own | |
| Create, edit, assign, cancel tasks | ✓ | ✓ | `create` |
| Claim, submit, request reviews, complete, reopen | ✓ | ✓ | `work` |
| Claim and submit reviews | ✓ | ✓ | `review` |
| Ask, answer, comment | ✓ | ✓ | `discuss` |

An admin's agent is never an admin. Reads are workspace-wide for every active identity. At least one active admin with
an active device always remains. Revoking a member or key also releases its active claims. A member has at most 100 unrevoked
devices and agents (`KEYS_PER_MEMBER`). After 1,000 device and agent registrations in a workspace,
new registrations stop. Rotation remains available because the replacement immediately retires
the previous key. Retired fingerprints stay reserved.

**Tasks.** `open → in_progress → in_review → done`, or `cancelled`; `reopen` returns to `open`.
A task in review can be claimed for a further revision. It shows as `in_progress`, but the submitted work stays: if the claim is
released, lapses or is revoked, the task is `in_review` again, or `open` if changes were requested meanwhile.

- Claim: only the assignee, or anyone if unassigned. Exactly one active claim; a second gets `already_claimed`.
  `claim.id` is a fencing token: pass it to renew and submit. A lapsed or superseded claim gets `claim_lost`: claim again.
- Leases are 1 min – 24 h, default 30 min. Expiry is lazy: nothing is written when a lease lapses, so always
  display `task.status_at(now)` and `task.active_claim(now)`.
- A member and their agents hold at most 16 claims on tasks and reviews together (`CLAIMS_PER_MEMBER`), paused ones on blocked tasks
  included. One more is `limit_exceeded`. Lapsed claims do not count, but they stay stored: at the limit, the event
  of a new claim also clears one, as a further `task` or `review` after the claimed one.
- Submitting creates immutable revision `n+1`, releases the claim and moves the task to `in_review`. Without
  `claim_id`, an unclaimed task is claimed implicitly.
- Edit: creator, admin, or assignee. Assign: creator, admin, current assignee, or self-assign if unassigned.
  Reassigning drops the claim of anyone no longer included.
- Complete: creator, assignee, claim holder, last worker, or admin. Refused while someone else holds the claim (`already_claimed`), a blocking
  question is open (`blocked`), or the latest revision has a pending or changes-requested review (`reviews_pending`).
  `force` overrides, for a human creator or admin.

**Reviews.** Each requested reviewer is a separate, independently claimable slot on one revision. The author's principal
cannot review it, and one principal reviews a revision once. `changes_requested` on the latest revision reopens the task.
Reviews of older revisions are recorded but change nothing, and unclaimed ones leave the inbox.

- Open slots (`null`) are for anyone eligible, and there can be several.
- A named slot must have a reviewer of its own: active, allowed to review, not the author, not already reviewing or done with this
  revision, and not needed for another named slot. Naming a member means them or any of their agents, so an author can name
  themselves if one of their agents can review. Otherwise the request is refused as a whole: `invalid` for the author, else
  `conflict`. After a review, submit a new revision or ask somebody else.
- A reviewer with a named request sees and fills that request first. Other reviewers can still take open slots.

**Questions.** One answer each. A blocking question never changes the task status; while one is open the lease does not lapse,
and resolving the last one gives the holder at least a fresh default lease. Only participants (creator, assignee, claim holder,
worker, reviewers, admin) can block.

**Inbox.** The server derives the current list. `assigned`, `submission_received`, `review_requested` and
`question_asked` leave when handled. `review_completed` and `question_answered` leave when acknowledged
unless `include_acked` is set. Items carry `acked` and `blocking`. IDs are stable and versioned, so a
reassignment or new revision surfaces again.

A direct assignment, review request or question to an agent requires `work`, `review` or `discuss` respectively.
Member-wide requests appear only for agents with the corresponding permission. An active task claim
hides that assignment from other agents. A reviewer who holds or has finished a slot sees no alternative
slots for that revision. A submission, completed review or answer goes to the principal who initiated
the exchange and its human owner. Comments do not create inbox items.

`Query::Inbox` accepts an optional `after` cursor. Open blockers come first, then other items. Within
each group unacknowledged items precede acknowledged ones, then newer items precede older ones with ID
as a stable tie-breaker. The reply includes `items`, the next cursor or `null`, the workspace `seq` and an
optional server timestamp `refresh_at` for changes that can happen without an event. A cursor describes
the last sort position, so that item can disappear between pages. A client maintaining a live list must
rescan before inferring removals if the sequence changed or a deadline passed during paging.

## Recovery

Request `export` with `files: true` and page through records and bodies. If `seq` changes between
pages, start over. Download immutable attachments after the last page. `WorkspaceExport` uses
format 1 without attachments and format 2 with a `files` map from comment ID to ordered Base64
parts. Legacy export requests fail on workspaces with files so backups cannot silently omit them.

Use `war_client::files::Restore::prepare` before creating the destination. It checks each file
and rejects missing or extra data. Send `create_workspace` with `restore: true` and use your
old member ID as `op_id`. `Restore::apply` stages each file before its own metadata transaction
and ends with `finish_restore`. Restore is insert-only. Identical records are skipped, so a batch
can be resent. A different record
with an existing ID, or a second submission with the same task and version, is a `conflict`. An existing submission body is
never replaced. Workspace and invite records and the restoring admin's own member and key are skipped.
Claims are not restored, since another workspace granted those leases: the work is there, and holders claim it again.
Text sizes, IDs and the number of keys per member are checked as for new records.
Activity is kept in the export file but not replayed.

## Rotation

Humans: `replace_key { identity_id, replacement }` swaps the key atomically and closes the old key's connections.
An agent's key is replaced by its owner. The new key is a new principal: it takes over active claims, but work pinned to
the old key and its notifications stay with the owner. Reassign pinned work. The claim alone lets the new key ask blocking
questions, submit and complete.

**Pending invitations die with the key that signed them**, because the signature proves nothing once that key is revoked. They
still look pending in `Invite::is_pending`, but joining fails with `invite_unavailable` and asks for a new invitation. After an
administrator replaces a key, revoke and reissue their invitations. To mark such an invitation in a list, check its inviter:
`authorize(&state, &invite.signed.invitation.inviter.id, now).is_ok_and(|a| a.is_admin())`.
