# Live desktop tests

The [desktop tests](../crates/desktop/src/session/live_test.rs) run a review, a shared objective with a sealed vote and a workspace
switch against the Rust Worker in local `workerd`. The [acceptance suite](acceptance.md) also exercises the CLI,
protocol and server directly.

The map test opens two independent GPUI windows without a display. Will selects an objective and Alex
sees the portrait appear, then disappear when Will leaves. This doesn't advance the event sequence.
Alex's briefing shows a pending choice without Will's private reason. Both clients receive both votes
after agreement, with no resnapshot.

## Running

```sh
# First terminal
unset WAR_WORKSPACE_CREATORS
scripts/worker.sh dev

# Second terminal
unset WAR_ENDPOINT
WAR_TEST_ENDPOINT=ws://127.0.0.1:18787 nice -n10 \
  cargo test --locked -j1 -p war-desktop --features live-test live_test -- --ignored --nocapture --test-threads=1
```

`WAR_UI_SHOTS=<directory>` keeps the pictures that Metal draws. On macOS the test constructs
the Apple text backend directly, so these frames include the same glyphs and fonts as the app.

Run these tests separately with `live-test` and `--ignored`. Omit `demo` because that feature redirects
`Session::enter` to an in-memory fixture.

`the_keyboard_switches_between_two_workspaces` is one desktop on two workspaces of the same Worker. The second one is
added to the shared file while the app runs, as the CLI does. ⇧⌘O leads there and back through `Session::open`. Tasks,
drafts and late answers stay in the workspace that they belong to, and no draft reaches the file.
A link to an attachment in the second workspace stays on the first until the user accepts the switch.
The app must then find the linked row, even though the initial snapshot omits comments. Do not set
`WAR_ENDPOINT`: the test refuses to run with it.

The rest of this page is about `both_desktops_show_the_work_of_both_agents_as_it_happens`.

## What it does

Will and Alex each have an `App`, a `Session`, a `Root` window, and an agent with its own key and `Client`.
Will founds the workspace and Alex joins through `Session::enter`, as the onboarding form does.
Each person opens agent setup from ⌘K and approves a one-time prompt. The test checks its workspace
and server. Each agent then redeems the prompt with its own key and the desktop observes the grant.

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
- the task status and whether the person can claim the task or its review (`Case::offer`)

At the end, both activity lists tell the same story, the research is still byte for byte what was submitted, and each session
has replicated both inbox receipts silently and announced every visible change from others once, in order and without a second snapshot.

Will then attaches a small Markdown file to the completed task. Alex opens the link to the file
in the timeline, checks that the attachment is visible in the accessibility tree and downloads
the same bytes through a separate session. This exercises the app’s link handler and file transfer
without invoking the system file picker or macOS Launch Services.

## Local run

On December 26, 2026, all three tests passed against the compiled Worker under local Alchemy.
Two independent desktop sessions shared objective selection, kept the first vote private and
received the joint result. The review and workspace switching checks also passed.

## Safety

- `WAR_TEST_ENDPOINT` must be `ws://` with a literal loopback address and a port. Names, `localhost` too, are refused.
- Keys come from `PrivateIdentity::ephemeral`, and test builds have no other `load_key`, so the Keychain is never opened.
  The sessions have no `ConfigStore`, or one in a new temporary directory.
- Each run founds a workspace with a random ID. Delete the Worker's local state directory to remove them.

## Not covered

- Automated comparison of individual glyphs. The test checks that the picture changes and verifies text through the
  accessibility tree. Inspect the saved pictures to judge layout.
- Reading a key from the Keychain, and everything else in `main`: menus, menu bar item, wake from sleep.
- Most of the detail pane, invitation forms, reconnection and lease expiry.
