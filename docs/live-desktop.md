# Live desktop test

Two complete desktop apps and two agents work together on one real local Worker. There is no demo backend.
Code: [live_test.rs](../crates/desktop/src/session/live_test.rs). The server and client themselves are covered by
[acceptance.md](acceptance.md).

## Running

```sh
scripts/worker.sh dev        # terminal 1: a local Worker without WAR_WORKSPACE_CREATORS; see docs/deployment.md
WAR_TEST_ENDPOINT=ws://127.0.0.1:18787 nice -n10 \
  cargo test --locked -j1 -p war-desktop --features live-test live_test -- --ignored --nocapture
```

`WAR_UI_SHOTS=<directory>` keeps the two pictures that Metal draws.

It is not part of any normal build or test run: it needs the `live-test` feature, `cfg(test)` and `--ignored`. Do not add
the `demo` feature, because `Session::enter` then opens the demo. The test notices that and fails.

## What it does

Will and Alex each have an `App`, a `Session`, a `Root` window, and an agent with its own key and `Client`.
Will founds the workspace and Alex joins through `Session::enter`, as the onboarding form does.

| Step | By |
| --- | --- |
| Create a task for Alex | Will's desktop |
| Claim it, submit research, ask Will's side for a review | Alex's agent |
| Claim the review | Will's agent. The author is refused |
| Ask a blocking question | Will's agent |
| Answer it | Alex's agent |
| Approve the revision | Will's agent |
| Complete the task | Alex's agent |
| Clear the inbox with the `x` key | both desktops |

After every step, both desktops must show, without asking for it:

- exactly the expected inbox rows, read from the accessibility tree of the last frame of the real window
- the status mark of the task, and the button that stands out (`Case::primary`)

At the end, both activity lists tell the same story, the research is still byte for byte what was submitted, and each session
has announced every event of the others once, in order and without a second snapshot.

## Safety

- `WAR_TEST_ENDPOINT` must be `ws://` with a literal loopback address and a port. Names, `localhost` too, are refused.
- Keys come from `PrivateIdentity::ephemeral`. The sessions have no `ConfigStore`, so no profile is written, and the Keychain is
  never opened.
- Each run founds a workspace with a random ID. Delete the Worker's local state directory to remove them.

## Not covered

- Letters in the Metal pictures. GPUI makes its Mac text system only on the main thread, and `cargo test` runs tests on others. The
  pictures show rows, icons and marks, and the test only checks that a live event changes them. The words are checked through
  the accessibility tree.
- `Session::open`, because it reads the key from the Keychain, and everything else in `main`: menus, menu bar item, wake from sleep.
- The detail pane, except that the revision can be read. Forms, reconnection and lapsing claims.
