# Desktop

`war-desktop` is a native macOS app on GPUI 0.3. It reads the same profiles and Keychain entries as the CLI, and shows
one workspace at a time.

```sh
cargo run -p war-desktop                                       # your real profile and Keychain
cargo run -p war-desktop --features demo -- --demo             # a made-up workspace in memory
cargo run -p war-desktop --features demo -- --demo tasks       # the same, opened somewhere else
```

The demo uses no network, Keychain or configuration, and releases do not contain it. Its scenes are `inbox`, `projects`,
`tasks`, `activity`, `reading`, `review`, `new-task`, `palette`, `settings`, `offline`, `empty`, `onboarding`, `splash`,
`many-tasks` and `long-reading`. In a demo build, the commands under ⌘K also play the next event, go offline and
reconnect.

## First launch

Create and Join sit directly below the setup heading. Choose **Join** to copy your public
identity or enter a workspace ID. If the login keychain is unavailable, restore access in
macOS and press **Retry**. The invitation field keeps what you entered.

Launch the installed app from Applications or run `war` from a normal login shell.
An isolated test home can hide both the saved workspace list and the default keychain.
Use the demo feature for isolated UI tests.

## The top line

Views on the left: **Inbox** with the number of things that wait, **Projects**, **Tasks**, **Activity**. On the right:
who is connected, the workspace, **Search** and **Settings**. The empty parts of the line move the window.

| Window | What gives way |
| --- | --- |
| from 1100 pt | Nothing. Up to five people |
| 880 to 1099 pt | Up to three people, tighter tabs, and the search field shrinks first |
| 820 to 879 pt | No people |
| 760 to 819 pt, the smallest | The workspace button says **Workspace** instead of its name, and Search has no ⌘K |

- The first tab starts at 100 pt, clear of the window's own buttons, and at 16 pt in full screen.
- A name of a workspace that is too long ends in "…". The tooltip shows all of it.
- Without a connection, an orange **Offline** button tries again. An orb appears only while the app connects.
- The portrait of somebody who works on a task opens that task.

**The workspace button** is always there, also for a single workspace. It lists the workspaces of this Mac, including
those that the CLI added since, and **Create or join another workspace**, **Invite someone** and **Settings**.

## Lists and documents

The list is on the left, the document of the selected row on the right. Drag the line between them, or double-click it
for the usual width. **Read** gives a text the whole window.

| View | Above the list |
| --- | --- |
| Inbox | A filter for text |
| Projects | A filter for text, **New project**, and **Show archived** if there are any |
| Tasks | A filter for text, **New task**, **My tasks**, **Show finished**, **Add filter** |
| Activity | Nothing. ⌘F and / open the search for everything |

- Escape clears a search in the text field. Outside it, Escape clears the active filters.
  Clearing a search scrolls the selected row into view, even in a list of 10,000 tasks.
- What others do never moves the selection, and never replaces a text that is being read or written.
- Activity without any task or project is one centered column of at most 850 pt. Its rows lead nowhere, so they do not
  react to the pointer.
- An empty view says what belongs there, and has the button that creates it.
- New tasks and projects, and edits of them, are a full page below the top line. Its title field has the focus. Escape
  or a click on a view closes the page and keeps the draft.

## Where things are

| To do this | Go to |
| --- | --- |
| Invite somebody, change a role, remove somebody | Settings, **Members** |
| Set up an agent, add or revoke a device | Settings, **Agents and devices** |
| Rename yourself, copy your identity, save a recovery file | Settings, **Account** |
| Rename the workspace, see its server and connection, forget it on this Mac | Settings, **Workspace** |
| Reduce motion, show or hide the menu bar item | Settings, **Preferences** |

⌘K finds each of these by name. Escape or any view leaves the settings.

An invitation is made for one identity and works once. If it names a server that this Mac does not normally use, nothing
is sent there before you confirm that you trust it. A pending invitation whose signing key was replaced is marked and
cannot be copied.

## Keys

| Key | |
| --- | --- |
| 1 2 3 4, also with ⌘ | Inbox, Projects, Tasks, Activity |
| ↑ ↓, J K, ⌃N ⌃P, Page Up, Page Down | Move in the list, or scroll the document |
| Home End, ⌘↑ ⌘↓ | First, last |
| Return, → | Into the document. On a project: its tasks |
| Esc, ← | One step back |
| Space, ⌘↩ | Read |
| [ ] | The revision before, the one after |
| X, ⌫ | Mark as read |
| ⌘F, / | Filter this list. In Activity: search |
| F | Add a filter for tasks |
| N, ⌘N | New task |
| ⇧N, ⇧⌘N | New project |
| ⌘K, ⇧⌘P | Search and commands |
| ⇧⌘O | Workspaces |
| ⇧⌘C | Copy the text as Markdown |
| ⌘, | Settings |
| ⌘R | Reconnect |
| ⌥⌘← ⌥⌘→ | Width of the list |
| ⌘↩ | Send what you write |
| ⇧⌘A ⇧⌘R ⇧⌘M | In a review: approve, request changes, only comment |
| Tab, ⇧Tab | Next control, previous control |

The [README](../README.md#desktop-keys) lists the letters for work on a task. They come from the table in
[verbs.rs](../crates/desktop/src/verbs.rs). Letters and digits are never commands while you type.

## How it is built

| File | |
| --- | --- |
| `session.rs` | The connection to one workspace, drafts, and what every view shares. Outlives the window |
| `app.rs`, `onboarding.rs`, `mac.rs` | The window, the splash, the first run, the menu bar item |
| `room.rs` | The open workspace: top line, list, document, and the keys between them |
| `lists.rs`, `detail.rs`, `reader.rs` | Rows, one task or project, Markdown |
| `verbs.rs`, `compose.rs`, `input.rs` | What can be done to a task now, and everything that is written |
| `palette.rs`, `settings.rs` | Search and choices, settings |
| `keys.rs` | Actions, their keys, and the menus |
| `look.rs`, `portraits.rs`, `wave.rs` | What the views share, faces, the change of view |

- Sockets and signing run on Tokio threads, and the Keychain is read in the background. The UI thread only gets
  results.
- Nothing polls. The UI wakes for an event of the server, for a claim that lapses, and for input. Times are absolute, so
  they need no redraw. Only the portraits of connected people and agents move on their own, while they are on screen.
- A verb is offered if `war_core::decide` accepts it, which is the rule that the server applies.
- The splash is the white mark on black with a small loader. Words and buttons appear only if something is wrong.
- Lists and long documents draw only what is on screen.

See also: [editing and reading](controls.md), [design](design.md), [portraits](avatars.md), [orbs](orb-beam.md),
[the wave](wave.md), [performance](performance.md).

## Tests

```sh
cargo test -j1 -p war-desktop --features demo                               # everything
cargo test -j1 -p war-desktop --features demo tests::the_top_line           # one of them
WAR_UI_SHOTS=/some/dir cargo test -j1 -p war-desktop --features demo tests::every_screen   # keeps the pictures
```

`src/tests.rs` runs the whole app with real text and Metal, but without a window, and never opens the Keychain. It needs
a Mac with a GPU. `WAR_UI_SHOTS` must be an absolute path to a directory that exists. A plain `tests::` matches the tests
of every file.

| Test | Checks |
| --- | --- |
| `every_screen_is_drawn_…` | 28 screens at 1180 × 760, 960 × 640 and 760 × 480. Each one draws, and each control has a name |
| `what_opens_right_after_a_change_of_view…` | With full motion, right after a change of view, everything ends in its place |
| `the_top_line_fits_every_window` | Nothing overlaps or is cut, online and offline, with a long name and 109 things waiting |
| `another_workspace_is_two_steps_away` | A new workspace, and two saved ones whose server does not answer |
| `every_place_has_a_word_and_a_key` | Tab, a key and ⌘K reach every view and page. Escape leads back |
| `the_keyboard_is_enough_to_work` | Answer, review and claim without a mouse |
| `activity_…`, `a_filter_…`, `nothing_that_others_do_…` | The rules under "Lists and documents" |
| `an_admin_invites_…`, `a_strange_server_needs_consent` | The rules for invitations |
| `setup_tabs_stay_put_…` | The Create and Join tabs stay aligned, and Retry recovers after simulated Keychain failure |
| `clearing_a_search_…` | Clearing a search by keyboard and by both Clear controls keeps the chosen row visible |

To measure an element in a test, give it `.layout_probe("name")` and ask `layout_probe::bounds`. The `debug_bounds` of
GPUI finds nothing in an optimized build.

[Live desktop tests](live-desktop.md) run two desktops and two agents, and a switch between two workspaces, against a
real local Worker.

## Limits

- macOS only, and dark only.
- Keys are replaced in the CLI: `war identity rotate`, `war agent rotate NAME`.
- Text in a document cannot be selected with the mouse. **Copy** and ⇧⌘C copy all of it as Markdown.
- Drafts stay in memory, and are gone after the app quits.
