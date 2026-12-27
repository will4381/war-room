# war-identity

Status: **implemented**, using the types and signing bytes of [contract.md](contract.md).

| Part | Targets | Contents |
| --- | --- | --- |
| Verification | native and `wasm32-unknown-unknown` | public identities, challenges, invitations |
| `IdentityStore`, `PrivateIdentity`, recovery | macOS and Linux | key generation, OS credential store, signing, backup |

On wasm the crate has no clock, no randomness, and none of the storage or password dependencies.

## Verification (Worker, client, CLI)

```rust
check_identity(&PublicIdentity)       -> Result<(), IdentityError>   // sound key, id == fingerprint
encode_identity(&PublicIdentity)      -> String                      // "warid1.ed25519.<key>"
decode_identity(&str)                 -> Result<PublicIdentity, IdentityError>   // computes the fingerprint

new_challenge(session_id: String, workspace_id: String, nonce: &[u8; 32], now: Millis) -> Challenge
verify_proof(&AuthProof, &Challenge, AuthPurpose, now: Millis, authority: &str)
                                      -> Result<(), IdentityError>

encode_invitation(&SignedInvitation)  -> String                      // "warinvite1.<base64url JSON>"
decode_invitation(&str)               -> Result<SignedInvitation, IdentityError>   // parses, does not verify
verify_invitation(&SignedInvitation, workspace_id: &str, recipient_id: &str, now: Millis)
                                      -> Result<(), IdentityError>
```

`IdentityError` converts into `war_core::DomainError` with a fitting `ErrorCode`.

- A fingerprint is `PublicIdentity.id`: 43 characters of `[A-Za-z0-9_-]`. It can **start with `-`**, which matters
  for command-line arguments. An identity code never does.
- Codes are not secret, except an agent setup code and an `InvitationLink`. Decoders ignore surrounding whitespace, and otherwise accept exactly one spelling.
- A valid signature proves *who* signed. *What they may do* is for `war-core` to decide.

### Worker checklist

| Message or command | Call |
| --- | --- |
| New socket | `new_challenge` with 32 bytes from `crypto.getRandomValues` |
| `authenticate`, `create_workspace`, `join_workspace` | delete the stored challenge, **then** `verify_proof` with the *stored* challenge, the purpose of that message, and the authority of this socket's own request URL |
| `join_workspace` | also `verify_invitation(&invitation, own_workspace_id, &proof.identity.id, now)`. For a link, `verify_proof` its `link_proof` against the same challenge, and use that identity's ID instead |
| `create_invite` | `verify_invitation(&signed, own_workspace_id, &signed.invitation.recipient_id, now)`, and `inviter.id` must be the session's identity |
| `authorize_device`, `authorize_agent`, `replace_key` | `check_identity` on the new identity |

Single use depends on deleting first: a failed attempt must use up the challenge too.

### Server authority

A proof is valid only for the server it was made for, so a hostile server cannot pass on another server's challenge and
use the answer. The signature covers `authority`: `host`, or `host:port` if the port is not the scheme's default. It is
not part of any message, and there is no way to sign or verify without it.

- Client: from the endpoint it dialled (`Endpoint::authority()`). Never from the challenge or another server message.
- Worker: from the URL of the request that opened the socket. Never from a message.
- Both sides must use the same spelling, that of a parsed URL: lower case, punycode, brackets around IPv6, no default port.
  Nothing is normalised here. `prove` and `verify_proof` return `MalformedAuthority` for empty or overlong text, a
  whole URL, credentials, upper case, spaces and non-ASCII. Any other difference is a `BadSignature`.

### Recipient of an invitation

```rust
let signed = decode_invitation(code)?;
let i = &signed.invitation;
verify_invitation(&signed, &i.workspace_id, &me.public().id, now)?;
```

The inviter's key is inside the invitation, so this shows only that the invitation is intact and meant for this key.
Show `i.endpoint` and `i.inviter.id` before joining, so that the recipient can compare them with what the
inviter told them.

## Keys (client, CLI, desktop)

```rust
let store = IdentityStore::open()?;                       // macOS login Keychain or Linux Secret Service
let name: ProfileName = "default".parse()?;               // 1-64 of [a-z0-9._-], starting with [a-z0-9]

store.create(&name, ActorKind::Human)?   -> PrivateIdentity   // Err(ProfileExists), nothing changed
store.create(&bot, ActorKind::Agent)?    -> PrivateIdentity   // every agent has a profile and key of its own
store.load(&name)?                       -> PrivateIdentity   // Err(ProfileNotFound)
store.list()?                            -> Vec<ProfileName>
store.delete(&name, &public)?                                 // `public` must be the key being destroyed

key.public()                             -> &PublicIdentity
key.kind()                               -> ActorKind         // local label, not a permission
key.prove(&challenge, workspace_id, purpose, authority)?
                                         -> AuthProof         // refuses another workspace's challenge
key.sign_invitation(invitation)?         -> SignedInvitation  // `inviter` must be this key

InvitationLink { invitation, key }.encode() -> String           // secret: whoever has it can join once
InvitationLink::decode(&str)?                                  // parses, does not verify
```

For acceptance tests that must not touch a Keychain:

```rust
PrivateIdentity::ephemeral(kind: ActorKind) -> Result<PrivateIdentity, StoreError>
IdentityStore::with_backend(backend: Arc<keyring_core::CredentialStore>, lock_file: impl AsRef<Path>) -> IdentityStore
```

`ephemeral` uses the same secure generator as `create`. The key exists only in that value: it cannot be saved or
exported, and no seed can be supplied. `with_backend(keyring_core::mock::Store::new()?, path)` tests the store itself.

- **Calls block**, and the OS can show an unlock or permission prompt. In async code use `spawn_blocking`.
- `PrivateIdentity` is wiped on drop and cannot be cloned, serialized or printed. Share it as `Arc<PrivateIdentity>`.
- If a stored key is damaged or cannot be read, `create` fails. It never replaces it.
- Item: service `war-room.identity`, account = profile name. A lock file without content serialises War Room processes:
  `~/Library/Application Support/war-room/identity.lock`, or `~/.local/state/war-room/identity.lock` on Linux.

## Rotation, replacement, revocation

Rotate your own key:

1. `let r = store.begin_rotation(&name)?` generates `r.next` and saves it beside `r.current`, which stays in use.
2. Connect with `r.current` and send `replace_key { identity_id: r.current.public().id, replacement: r.next.public() }`.
3. On the ack: `store.commit_rotation(&name, r.next.public())?`. It destroys the old key, and is safe to repeat.
4. Make a new recovery code. Codes made before the rotation hold the replaced key.

If anything is interrupted, call `begin_rotation` again: it returns the same two keys. If the outcome is unknown,
authenticate with `next`. If that works, commit. If it is refused, authenticate with `current` and repeat step 2 with the
same op ID. Call `cancel_rotation` only after `current` was accepted, because it destroys `next`. While a rotation
is unfinished, `delete` and `export_recovery` return `RotationPending`.

| Situation | Steps |
| --- | --- |
| Agent key | Agent's machine: step 1, print `encode_identity(next)`. Owner: `replace_key`. Agent's machine: step 3. |
| Second device | New device: `create`. Existing device or admin: `authorize_device`. |
| Lost device or key | New device: `create`. Another own device or an admin: `replace_key` with the lost key's ID. |
| Compromised key | Owner or admin: `revoke_identity`. Then `delete` it locally. |

## Recovery codes

```rust
store.export_recovery(&name, password)?          -> String           // "warrecovery1.…", 132 characters
store.import_recovery(&name, &code, password)?   -> PrivateIdentity  // Err(ProfileExists), nothing changed
```

- Argon2id (64 MiB, 3 passes, 4 lanes) and XChaCha20-Poly1305, with a fresh salt and nonce for each code. The prefix fixes
  every parameter, so nothing in a code can change the memory or time used.
- A new password needs at least 12 characters (`recovery::MIN_PASSWORD_CHARS`). A forgotten one cannot be reset.
- `WrongPasswordOrDamaged` cannot say which of the two it was.
- A code is as powerful as the key, once decrypted. Restoring it on two devices gives them one key, which can only be
  revoked together: for a second device, prefer `authorize_device`.
- The caller owns the password and should wipe it (`zeroize`).

## Limitations

- **The server binding is only as good as the caller's authority.** This crate rejects malformed text but cannot tell where
  a value came from. A caller that takes it from an invitation, a challenge or any other message undoes the protection.
  The authority does not include the scheme, so it does not tell `ws` from `wss` on the same explicit port.
- `replace_key` and `authorize_*` do not prove that the new key's owner agreed. Someone can register a public key
  that they do not hold, which gives them no access, but blocks that key from joining the workspace separately.
- macOS ties Keychain items to the program that made them. The CLI and the app ask for permission to use each other's
  items, and unsigned development builds ask again after each rebuild. Signed releases should need this once (not tested).
- Linux needs a running Secret Service, such as GNOME Keyring or KWallet. Without one, `open` fails; there is no
  fallback to a file.
- Memory is wiped where this crate controls it. Copies made by the OS, D-Bus or the keyring libraries are not.
- Passwords are used byte for byte, without Unicode normalisation.
- Argon2 takes about 4 s in unoptimised builds. `[profile.dev.package.argon2]` and `[profile.dev.package.blake2]` with
  `opt-level = 3` in the root `Cargo.toml` fix that.

## Tests

`cargo test -p war-identity` uses only in-memory stores. One test uses the real OS store with a throwaway profile
and removes it again; it runs only on request:

```sh
cargo test -p war-identity --test store -- --ignored
```
