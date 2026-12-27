# war-client

Status: **implemented and tested**. No GPUI dependency, no local database and no polling.

```toml
war-client = { path = "../client" }
```

## Connect

```rust
use std::sync::Arc;
use war_client::*;
use war_identity::IdentityStore;

let config = ConfigStore::open()?.load()?;
let profile = config.profile(None)?;                       // or Some("name or ID")
let key = IdentityStore::open()?.load(&profile.identity.parse()?)?; // blocks: use spawn_blocking

let mut options = ConnectOptions::new(config.endpoint(Some(profile))?, &profile.workspace_id, Arc::new(key));
options.mode = Mode::Once;                                 // default: Mode::Live
options.timeout = Duration::from_secs(30);                 // default; connect, and each request

let client = Client::connect(options).await?;
```

| | Returns | First failure | Later failures |
| --- | --- | --- | --- |
| `Client::connect(options).await` | when `Ready` | returned as `Err` | reconnects |
| `Client::open(options)?` | at once | reconnects | reconnects |

Both must be **called** inside a Tokio runtime context. All other methods, and the future of `connect`, only use channels, so they
can be awaited from any executor. GPUI:

```rust
let client = { let _guard = runtime.enter(); Client::open(options)? };
let mut updates = client.updates();
cx.spawn(async move |cx| while let Some(update) = updates.next().await { /* cx.update(…) */ }).detach();
```

`Client` is `Clone + Send + Sync`. Dropping the last clone closes the connection. Before a CLI process exits, call `client.close().await`.

| `Mode` | For | Keeps |
| --- | --- | --- |
| `Once` | one CLI command | nothing: commands and queries only |
| `Live` (default) | desktop | complete `State`, presence, events |
| `Watch { since: Option<i64> }` | `war watch` and `war inbox --wait` | events and presence. `None` starts at the present |

`options.start` creates or joins a workspace. Later reconnections always authenticate.

```rust
Start::Authenticate                                        // default
Start::CreateWorkspace { op_id: new_id(), workspace_name, member_name, device_label, restore: false }
Start::JoinWorkspace { op_id: new_id(), invitation: Box::new(signed), link_key: None, member_name, device_label }
```

- For a new workspace, choose `workspace_id` yourself, for example `new_id()`.
- If the answer was lost, the client repeats the request and recognises its own earlier success.
- On `OutcomeUnknown`, connect again with `Start::Authenticate`. If that is `Unauthenticated`, nothing was created.
- Save the `Profile` after `connect` succeeded.
- `Invitation.endpoint` comes from the inviter. Show its host, and ask before connecting if it differs from `Config::endpoint`.

## Use

```rust
let ack = client.command(Command::ClaimTask { task_id, lease_ms: None }).await?;   // Ack { event, duplicate }
let ack = client.command_with_id(op_id, command).await?;   // same op_id = same operation, applied once
let QueryResult::Inbox { items, next, seq, .. } = client.query(Query::Inbox { include_acked: false, limit: None, after: None }).await? else { … };
client.set_presence(PresenceUpdate { status: PresenceStatus::Working, task_id }).await?;  // repeated on reconnect

client.state()        // Arc<State>, at one sequence. Do not hold it across awaits
client.presence()     // Vec<PresenceEntry>
client.welcome()      // Option<Arc<Welcome>>: own member and identity. Always Some after `connect`
client.server_now()   // for Task::status_at, active_claim, inbox(…)
client.tls()          // Option<TlsReport> of the live connection
client.status()       // tokio::sync::watch::Receiver<Status>
client.retry_now()    // skip the reconnection delay
client.export().await?            // WorkspaceExport, one consistent sequence
client.restore(export).await?     // into a workspace created with `restore: true`
```

- The created record's ID is `ack.event.op_id`.
- In `Live`, `state()` includes a command's event when `command` returns, except while a snapshot is loading. Then `Update::Reset` follows.
- Old closed tasks are not in a snapshot. When one is reopened, the client loads a new snapshot by itself, because the event lacks the
  submissions, reviews and questions: first `Event`, then `Reset`.
- Snapshots contain no comments. `query(Query::Task { task })` returns them and, in `Live`, merges them into the state. Query an open
  task again after `Update::Reset`.
- Dropping the future of a command does not undo it. It may still commit.
- At most 128 unfinished requests; more fail with `Unreachable`.

### Updates

`client.updates().next().await` returns `Option<Update>`; `None` is the end.

| `Update` | Meaning |
| --- | --- |
| `Status(Status)` | see below |
| `Event(Arc<Event>)` | one committed command, own ones included. `state()` already has it |
| `Reset { seq }` | `Live`: the state was replaced, read it again. `Watch`: events up to `seq` cannot be delivered |
| `Presence { session_id, entry }` | `entry: None` means it left |

The first `updates()` call also returns what happened since the start. In `Live`, a subscriber that falls more than 1024 updates behind gets
one `Reset`. In `Watch`, a slow subscriber slows down the connection instead and nothing is dropped, so read every subscription.

| `Status` | |
| --- | --- |
| `Connecting { error }` | connecting, signing in or loading. `error` ended the previous attempt |
| `Ready` | signed in. In `Live`, the state is complete: reveal the UI. `Watch` does not wait for older events |
| `Offline { error, retry_in }` | waiting. `state()` stays readable, commands wait for the connection |
| `Closed { error }` | final. `None`: closed by this side |

A lost connection never shows a partial state: a new snapshot replaces the old state in one step.

### Downloading a release

`war_client::release::latest(&client)` asks for the current platform's manifest. A signed-in person
can use `release::download(&client, current)` to fetch only a newer version. It returns `None` for
an absent, equal or older version. `release::fetch` takes a manifest you already have. Both operations
use the existing connection and check part lengths while writing to a private temporary directory.

Treat the file as untrusted. Pass `Download::path()` as `WAR_UPDATE_BUNDLE` to the installed
`war update --check`, then `war update` on request. Keep the `Download` alive until the process
exits. Dropping it removes both files. On cancellation or failure, a subsequent attempt starts over.

### Errors

`Error` is `Clone + PartialEq`. `error.code() -> Option<ErrorCode>` is the server's own code, always kept.

| `Error` | CLI exit | Reconnects by itself |
| --- | --- | --- |
| `Server(DomainError)` | by code | only `rate_limited`, `internal`, `unknown` |
| `Unreachable` | 6 | yes |
| `Upgrade(status)` | 6 | `408`, `429`, `5xx`. A redirect is final |
| `Insecure`, `Certificate` | 7 | yes, because captive portals cause them; every attempt is checked again |
| `OutcomeUnknown { op_id }` | 9 | retry with the same `op_id` |
| `Endpoint`, `Config` | 8 | no |
| `Protocol` | 1 | yes |
| `Closed` | 1 | no |

`error.is_retryable()` is the `retryable` field of the CLI. `Error::Unreachable` on a command means that it was **not** sent.

## Doctor

```rust
let report: DoctorReport = doctor(&endpoint).await;        // serde::Serialize
```

`endpoint`, `remote_address`, `connect_ms`, `handshake_ms`, `tls { protocol, key_exchange, cipher_suite, certificate_verified, resumed,
early_data, alpn }`, `secure`, `error`. The values are read from the finished handshake, not from the configuration. It sends no HTTP and no
credentials. `secure` is `true` only for verified TLS 1.3 with X25519MLKEM768.

## Profiles and preferences

One JSON file for the CLI and the desktop app: `$WAR_CONFIG_DIR/config.json`, else `~/Library/Application Support/war-room/` on macOS, else
`$XDG_CONFIG_HOME/war-room/` or `~/.config/war-room/`. Mode `0600`.

```rust
let store = ConfigStore::open()?;
store.update(|config| {                                    // lock, read, change, atomic replace
    let profile = Profile::new(name, workspace_id, keychain_name, None);
    config.active = Some(profile.id.clone());
    config.insert(profile)
})?;
```

- `Profile { id, name, workspace_id, identity, endpoint }`. `id` is unique and stable. `identity` is the **name** of a Keychain entry.
- `Preferences { endpoint, extra }`. `extra` preserves application-specific values, including older motion preferences.
- Never store a private key, passphrase or recovery code here.
- `Config::endpoint(profile)` uses, in order: `WAR_ENDPOINT`, the profile, the preferences, `DEFAULT_ENDPOINT`. A `--endpoint` argument goes
  before all of them: `Endpoint::parse(text)?`.
- `DEFAULT_ENDPOINT` is the production server, or `WAR_DEFAULT_ENDPOINT` at build time.
- `Endpoint` accepts `wss://host[:port]`, or `https://` for the same. Its errors never repeat the input.

## Transport rules

1. TCP, then TLS 1.3 with **only** X25519MLKEM768 offered (Rustls, AWS-LC).
2. The certificate chain and host name are verified against the Mozilla roots compiled into the binary.
3. The negotiated version, group, handshake kind and ALPN are read back and checked. On any difference the connection is dropped.
4. Only then is the first HTTP byte sent: the WebSocket upgrade. Anything but `101` is an error; redirects are not followed.
5. Credentials follow only after the server's challenge names the expected workspace. The signature also covers `Endpoint::authority()`,
   the host that TLS verified, so another host cannot forward a challenge and use the answer. The Worker must compare it with
   its own request host: lower case, with the port only if it is not the default.

Session resumption and early data are off. There is no setting that weakens any of this.

`insecure-loopback` is a Cargo feature, off by default, for tests against `scripts/worker.sh dev`. It also accepts `ws://` to `localhost`, `127.0.0.0/8` or
`[::1]`, and checks that the resolved address is loopback. The Worker's local development policy allows workspace creation
only on a literal loopback IP, so run the live tests against `127.0.0.1` or `[::1]`. Never enable this feature in a release.

## Limits

- Private certificate authorities and TLS-inspecting proxies are refused. HTTP proxies are not supported.
- 10 s to connect, 10 s to sign in, 2 MiB per message (`war_protocol::MAX_MESSAGE_BYTES`).
- Reconnection waits 0.25–0.5 s, doubling to 15–30 s, with jitter. A connection that lasted 30 s resets it.
- After 25 s of silence (5 s with an unanswered request) the client sends one `ping` frame; without an answer in 10 s it reconnects.
- New certificate roots arrive with a new release, because they are compiled in.

## Tests

```sh
cargo test -p war-client --lib                                 # no network, Keychain or Worker needed
cargo test -p war-client --lib --features insecure-loopback
```

They run real TCP and Rustls on loopback, and a server that uses the real `war-core` rules and `war-identity` checks.

| Area | Shown |
| --- | --- |
| TLS | the ClientHello offers only X25519MLKEM768; doctor reports the negotiated values; no resumption |
| Downgrade | classical TLS 1.3 and any TLS 1.2 are refused, and the server decrypted **0** application bytes. The same with a deliberately weakened client configuration, where only the check after the handshake can catch it |
| Certificates | unknown issuer and wrong host name are refused with 0 application bytes. Redirects are not followed |
| Sign-in | create, invite, join, revocation, refusal codes, a challenge forwarded by another host, a lost answer to a creation |
| Commands | a lost acknowledgement is applied once; deadlines; a connection that stops responding |
| State | sequence gaps, catch-up, interrupted snapshots, a server restored to an earlier point, old tasks that are reopened |
| Watch | 1500 missed events with a slow reader and a disconnection: none lost, repeated or swapped, and connecting is not delayed |

The full suite against a local Worker is in [acceptance.md](acceptance.md).
