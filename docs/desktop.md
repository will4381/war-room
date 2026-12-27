# Desktop

`war-desktop` is a native macOS app on GPUI 0.3. It reads the same profiles and Keychain entries as the CLI, and shows
one workspace at a time.

```sh
cargo run -p war-desktop                                       # your real profile and Keychain
cargo run -p war-desktop --features preview                    # objective tree, in memory
cargo run -p war-desktop --features demo -- --demo tasks       # the same, opened somewhere else
```

The demo uses no network, Keychain or configuration, and releases do not contain it. Its scenes are `objectives`, `inbox`,
`tasks`, `activity`, `reading`, `review`, `new-task`, `palette`, `settings`, `offline`, `empty`, `onboarding`, `splash`,
`many-tasks`, `long-reading`, `operators`, `briefing` and `engineering`. In a demo build, the commands under ⌘K also play the next event, go offline and
reconnect.

## First launch

Open your invite link, or choose **Join** and paste it. Check the workspace and inviter,
enter your name and join. A link turns into a preview of the workspace as soon as it’s valid.
Choose **Use another link** if you picked the wrong one.

Launch the installed app from Applications or run `war` from a normal login shell.
An isolated test home can hide both the saved workspace list and the default keychain.
Use the demo feature for isolated UI tests.

## The top line

The app opens on **Objectives**. **Tasks** lists the work. **Needs you** shows outstanding
requests and their count. Choose **All messages** to search the inbox or **Updates** for team
reports and recent activity.
Search and the workspace switcher sit on the right. Open **Settings** from the workspace menu or with ⌘,.
Drag an empty part of the bar to move the window.

| Window | What gives way |
| --- | --- |
| from 1100 pt | Nothing. Up to five people |
| 945 to 1099 pt | Up to three people, tighter tabs, and the search field shrinks first |
| 820 to 944 pt | No people |
| 760 to 819 pt, the smallest | The workspace button says **Workspace** instead of its name, and Search has no ⌘K |

- The first tab starts at 100 pt, clear of the window's own buttons, and at 16 pt in full screen.
- A name of a workspace that is too long ends in "…". The tooltip shows all of it.
- Without a connection, an orange **Offline** button tries again. An orb appears only while the app connects.
- The portrait of somebody who works on a task opens that task.

**The workspace button** is always there, also for a single workspace. It lists the workspaces of this Mac, including
those that the CLI added since, and **Create or join another workspace** and **Settings**. Admins can also **Copy invite link**.
**Forget this workspace…** asks before dropping the local entry and its drafts. Your key and membership remain.

## Lists and documents

**Needs you** and **All messages** use the full window. Questions blocking work come first.
Each row shows the request, who sent it, when it arrived and the next action.
Select a message to open the task beside the list. Press Escape to return to the full inbox.
Comments stay in the task history.

The list sits to the left of the selected document. Drag anywhere along the split, including the gaps at
the ends of the line. Double-click to restore the usual width.

In **Tasks**, an empty square means open, moving bars mean in progress and an eye means in review.
The second line tells you what to do, what the task is waiting on or which objective it belongs to.

Open a task to see its status and linked objective. A request for you appears just under
the title. Answer questions and review work there. If a task is waiting, open its prerequisite.
Expand **History** for the full conversation, reviews and older revisions.

**Read** opens the document across the window. **Copy** copies Markdown. Open **…** to
change the objective or prerequisites, attach files, manage claims or **Show in tree**.
Choose **Add to objective…** on an existing task to keep its history and place it on the tree.

Select a pull request under the task description to see the reported commit, checks, reviews,
dependencies and who checked them. Select the repository link there to open GitHub. These are
reports from the team and can go out of date.

| View | Above the list |
| --- | --- |
| All messages | A filter for text |
| Tasks | A search field and **+** to create a task. Use **F** or **⌘K** for filters. Only active filters occupy a row. |
| Activity | Nothing. ⌘F and / open the search for everything |

- Escape clears a search in the text field. Outside it, Escape clears the active filters.
  Clearing a search scrolls the selected row into view, even in a list of 10,000 tasks.
- What others do never moves the selection, and never replaces a text that is being read or written.
- Activity without a task opens in one column.
- **+** beside task search opens a new task. Choose **Objective** to place it in the tree,
  then **Waits for** to connect prerequisites. Press Escape to keep a draft for this session.

### Reading and claims

An orange outline marks a question that blocks the work. Use **Answer**, **Approve**,
**Request changes** or **Mark complete** when available. To submit a new revision or ask
a new question, use an agent or the [CLI](cli.md).

**C** claims available work. On a task in review, an eligible review takes precedence.
Desktop claims last eight hours. Use **…** to see which claim is available, renew your own claim
or release it. **⇧C** also releases it. A different person's or agent's claim stays with them.

## Updates

Choose **Check for Updates…** in the app menu or open **Settings → Preferences**.
When a verified build is available, choose **Install** and then **Relaunch**.
War Room waits for pending sends and asks before discarding unsent text.
See [distribution](distribution.md) for private and local updates.

## Share a task or a file

In a brief, revision or conversation, `#12` opens task 12. Use `owner/repo#12` for GitHub.
A pasted pull request URL appears as **PR owner/repo#12**. Hover over any link to see its
destination. For local T3 threads, War Room shows the workstream name and leaves out the long
address. Code samples and **Copy as Markdown** keep the original text.

Use **… → Copy task link** or click the time on a comment, question, review or revision.
Paste the link into ⌘K or open it from another
app on a Mac with War Room installed. A link can only open a workspace you already use with
this identity. Switching to a different saved workspace takes a confirmation.

Drop one or more files onto an open task and confirm the task number, or choose **… → Attach files**.
Each file can be up to 16 MiB. Everyone with workspace access can download it. Files remain in
the timeline and backups. Check them for private data before attaching.

Choose **Preview** for PNG, JPEG, WebP, or small Markdown and text files. The app fetches bytes
only on request. **Save…** checks file integrity and needs an unused path. Nothing opens automatically.

## Where things are

| To do this | Go to |
| --- | --- |
| Invite somebody, change a role, remove somebody | Settings, **Members** |
| Copy setup instructions, add an agent or revoke access | Settings, **Agents** |
| Rename yourself, copy your identity, save a recovery file | Settings, **Account** |
| Rename the workspace, see its server and connection | Settings, **Workspace** |
| Check for updates, mute sounds or change the menu bar item | Settings, **Preferences** |
| See runs, pause agents or set up a local runner | Settings, **Agents → Activity** |

Settings is one scrolling page. Use ⌘K to jump to a section by name. Tab and Shift-Tab
bring the focused control into view. The arrow keys, Page Up, Page Down, Home and End
scroll the page. Each member, agent and pending invitation has one row. **…** reveals
member and agent actions. Choose **Revoke** to cancel a pending invitation.
Escape closes the open controls or form, then returns to the workspace.
Hover over an identity, workspace ID or connection summary to see all the details.
Copying an identity or workspace ID always puts the full value on the clipboard.
War Room follows macOS Reduce Motion. Manage individual device keys with the [CLI](cli.md).

To reuse keys on this Mac, choose **Agents → Add agent**, then a local agent or **Add all**.
The list skips human keys, registered keys and agents whose name is already in use by you.
**Use public key** still works when you have a specific `warid1.` identity.

For a remote agent, choose **Copy agent prompt** in **Agents**, the File menu or ⌘K.
Choose **Copy one-time prompt** to approve access and copy the private prompt. Paste it into the agent’s
private chat within ten minutes. A second key cannot redeem it. To reconnect a previously approved
agent, use **… → Copy prompt** on its row.

Agent access and automatic execution are separate. In **⌘K → Agent activity**, expand your
agent to enable **Automatic runs**, choose categories and set limits. **Manage objectives**
separately lets the agent start and manage goals it is responsible for. Votes and follow-up
approvals still belong to people.
To run agents in the background, open **Settings → Agents → Activity**. Choose
**Set up on this Mac**, select a trusted folder and runner, then confirm **Turn on**.
By default, assign work directly to an agent. If you already have custom routing rules
or budgets, **Agent rules** keeps them available. The [CLI](v2-ops.md) supports the full policy editor.
The optional model name is local unless you select **Show in workspace**. Editing the name
or switching runners clears that choice. Previously shared names may remain in history.
The [runtime](v2-runtime.md) uses the CLI bundled beside the app and can run after the window closes.
For a foreground session, **… → Auto-wake** copies a [scoped command](cli.md#wake-an-agent).

The desktop grants all four agent capabilities until you revoke access. To restrict capabilities or set
an expiry, use [`war agent add` or `war agent invite`](cli.md#give-an-agent-access).

In **Settings → Members**, choose **Copy invite link** and share it privately. One person
can use it within 24 hours to join as a member. Revoke unused links in the same place.
For an invitation tied to a specific identity, use the [CLI](getting-started.md#create-and-invite).
War Room asks before connecting to an unfamiliar server.

## Following an objective

1. Choose **Create objective** or **+** beside the objective name. Name the outcome.
   Under **Done when**, enter one result per line. Press ⌘Return to create it.
2. Read from **Now** on the left to the goal on the right. Hover over a box to highlight
   its connections. The selected step keeps a brighter outline. Drag to pan, or use
   the arrow keys and Return to open the selected step. Choose **Create task** for
   the first step, or **Add existing** to use a task already in the workspace.
3. Select a task to see what it needs. **Add next task** creates a step that waits for it.
   **Add task** starts a separate branch. To change a connection, select the task,
   then **… → Edit prerequisites**. Choose **Remove** beside a prerequisite to unlink it.
4. Open a branch to see its steps. Use the back arrow to go up. Drag or scroll to move,
   or use the arrow keys and Return. **Details** shows the outcome and its evidence.
5. Confirm each result with evidence. When all requirements are met, complete the objective.

Select the objective name to switch goals. **…** lists all objectives, findings and
decisions. The people looking at an objective appear beside its name. Opening a
task from the tree gives you a back arrow above the task list.

## Keeping up with the team

- **Needs you** (3 or ⇧⌘B) puts blocking questions first. Select a request to see the work
  before you answer, review or decide. Use **Updates** for recent changes and team reports.
- Inspect a finding and turn it into work, or choose an option on a decision. Private
  votes and findings stay hidden until everyone responds. Under an investigation,
  **Assign agent…** lets you preview and queue one participant’s task.
- **⌘K → Agent activity** opens a full-width list. Current runs come first, followed by the
  agents in your workspace and recent runs. Select a run to open its task or an agent to see
  its settings. Moving bars mean a computer has confirmed it started work. A successful run
  still needs any review or approval required by the task.
  **Assign agent** on an open task previews eligible agents. Confirm to assign the work.
  **Pause** stops new starts and asks connected computers to stop active processes.
  Verify what actually stopped before retrying.
- **Settings → Preferences → Play sounds** turns sound on or off. Replayed history stays silent.

## Keys

| Key | |
| --- | --- |
| 1 2 3 4, also with ⌘ | Objectives, Tasks, Needs you, Activity |
| ⇧⌘B | Needs you |
| ↑ ↓, J K, ⌃N ⌃P, Page Up, Page Down | Move in the list, or scroll the document |
| Home End, ⌘↑ ⌘↓ | First, last |
| Return, → | Open the selection |
| Esc, ← | One step back |
| Space, ⌘↩ | Read |
| [ ] | The revision before, the one after |
| X, ⌫ | Mark as read |
| ⌘F, / | Filter this list. In Activity: search |
| F | Add a filter for tasks |
| N, ⌘N | New task |
| ⇧N, ⇧⌘N | New objective |
| ⌘K, ⇧⌘P | Search and commands |
| ⇧⌘O | Workspaces |
| ⇧⌘C | Copy the text as Markdown |
| ⌘, | Settings |
| ⌘R | Reconnect |
| ⌥⌘← ⌥⌘→ | Width of the list |
| ⌘↩ in a creation form | Create the task or objective |
| C, ⇧C | Claim work or a review, release your claim |
| Tab, ⇧Tab | Next control, previous control |

The [README](../README.md#desktop-keys) lists the letters for work on a task. They come from the table in
[verbs.rs](../crates/desktop/src/verbs.rs). Letters and digits are never commands while you type.

## How it is built

| File | |
| --- | --- |
| `session.rs` | The connection to one workspace, drafts, and what every view shares. Outlives the window |
| `app.rs`, `onboarding.rs`, `mac.rs` | The window, the splash, the first run, the menu bar item |
| `room.rs` | The open workspace: top line, list, document, and the keys between them |
| `lists.rs`, `detail.rs`, `reader.rs` | Rows, the next step on a task, Markdown |
| `verbs.rs`, `compose.rs`, `input.rs` | Claim availability, creation forms and text fields |
| `palette.rs`, `settings.rs` | Search and choices, settings |
| `keys.rs` | Actions, their keys, and the menus |
| `strategy.rs`, `operators.rs` | Objective network, decisions, dispatch and host setup |
| `room/briefing.rs`, `detail/intelligence.rs` | Catch-up, briefings and reported pull requests |
| `audio.rs`, `session/feedback.rs` | Interaction sounds, live notifications and preferences |
| `look.rs`, `portraits.rs`, `wave.rs` | What the views share, faces, the change of view |

- Sockets and signing run on Tokio threads, and the Keychain is read in the background. The UI thread only gets
  results.
- Workspace events arrive over the socket. An installed app also checks for updates hourly. Times are absolute, so
  they need no redraw. Only the portraits of connected people and agents move on their own, while they are on screen.
- The desktop checks claims with `war_core::decide` and restricts renewal and release to your own claims.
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
| `only_the_current_view_…` | The top line shows the selected view. Document buttons keep their surfaces at rest, on hover and while pressed. |
| `the_task_list_starts_…` | The search field and plus button are both 28 pt tall, and mouse and keyboard can create a task. |
| `old_writing_shortcuts_…` | Retired shortcuts leave the document unchanged and never open an editor. |
| `documents_only_show_…` | Reader, copy, properties and available claims at three window widths |
| `the_inset_rule_can_still_be_dragged…` | The split has clear ends and a full-height drag target, and the footer has no rule |
| `another_workspace_is_two_steps_away` | A new workspace, and two saved ones whose server does not answer |
| `every_place_has_a_word_and_a_key` | Tab, a key and ⌘K reach every view and page. Escape leads back |
| `the_keyboard_can_claim_…`, `review_details_are_read_only_…` | Claim, renew and release work and reviews |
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
