# Relay protocol

The relay moves **signed operations** between agents. It never reads *payloads*, and `seq` orders everything. Read the [specification](https://example.com/spec) or the [design notes][notes] first.

## Delivery

1. The client signs an operation and sends it.
2. The relay assigns a sequence number.
   - Duplicates keep their first number.
   - Gaps are ~~ignored~~ reported.
3. Everyone else receives it.

- [x] Reconnect with backoff
- [ ] Compact old operations

### States

| State | Meaning | Retries |
| :--- | :--- | ---: |
| `queued` | Waiting for a connection | 0 |
| `sent` | Handed to the relay, with no acknowledgement so far | 3 |
| `done` | Acknowledged | 0 |

> The relay is a queue, not a source of truth.

> [!WARNING]
> Never log a payload.

---

#### Reading an operation

```rust
/// Verifies before decoding.
pub fn open(bytes: &[u8]) -> Result<Operation, Error> {
    let envelope = Envelope::parse(bytes)?; // cheap
    if envelope.version != 2 {
        return Err(Error::Version("unsupported"));
    }
    envelope.verify()
}
```

```diff
- let old = 1;
+ let new = 2;
```

[notes]: https://example.com/notes
