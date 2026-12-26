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
`many-tasks`, `long-reading`, `map`, `operators`, `briefing` and `engineering`. In a demo build, the commands under ⌘K also play the next event, go offline and
reconnect.

## First launch

Create and Join sit directly below the setup heading. Choose **Join** to copy your public
identity or enter a workspace ID. If the login keychain is unavailable, restore access in
macOS and press **Retry**. The invitation field keeps what you entered.

Launch the installed app from Applications or run `war` from a normal login shell.
An isolated test home can hide both the saved workspace list and the default keychain.
Use the demo feature for isolated UI tests.

## The top line

The top bar shows **Inbox** with its count, **Projects**, **Tasks**, **Activity** and **Map** on the left.
Only the current view is highlighted. Connected people, **Search** and the workspace name
sit on the right, in that order. Open **Settings** from the workspace menu or with ⌘,.
Drag an empty part of the bar to move the window.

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
**Forget this workspace…** asks before dropping the local entry and its drafts. Your key and membership remain.

## Lists and documents

Inbox puts questions that are still blocking work first. Each group prioritizes unseen items, then recent ones.
A directed question or review request alerts the recipient. Comments stay in the task history.

The list sits to the left of the selected document. Drag anywhere along the split, including the gaps at
the ends of the line. Double-click to restore the usual width.

The task header groups **Read**, **Copy** and **…**. Read opens the document in the full window,
with **Back** directly under **Inbox**. Copy puts the Markdown on your clipboard. For tasks without a
brief or revision, only **…** appears. It shows status, assignee, project, priority and any available
claim actions. If the task belongs to an objective, **… → View objective** opens it on the map.
A project's **…** opens its task list or lets you add a task to an active project.

Select a pull request under the task description to see the reported commit, checks, reviews,
dependencies and who checked them. Select the repository link there to open GitHub. These are
reports from the team and can go out of date.

| View | Above the list |
| --- | --- |
| Inbox | A filter for text |
| Projects | A search field, **+** to create a project, and **Show archived** when available |
| Tasks | A search field and **+** to create a task. Use **F** or **⌘K** for filters. Only active filters occupy a row. |
| Activity | Nothing. ⌘F and / open the search for everything |

- Escape clears a search in the text field. Outside it, Escape clears the active filters.
  Clearing a search scrolls the selected row into view, even in a list of 10,000 tasks.
- What others do never moves the selection, and never replaces a text that is being read or written.
- Activity without any task or project is one centered column of at most 850 pt. Its rows lead nowhere, so they do not
  react to the pointer.
- An empty view says what belongs there, and has the button that creates it.
- **+** on Tasks, Projects or Map opens a document with the title field focused.
  Escape closes the page and keeps the draft in memory for that workspace.

### Reading and claims

The timeline shows revisions, questions, answers, reviews and comments. Dates sit between two lines.
A dashed orange outline marks a question while it blocks the work. The document uses the entire pane
below its header, with no editor or action bar. Use the [CLI](cli.md) or an agent to submit work,
review a revision, send a message, edit, assign or close a task.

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
In a project, use **⌘K → Copy project link**. Paste the link into ⌘K or open it from another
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
| Check for updates, adjust sounds or change the menu bar item | Settings, **Preferences** |
| Configure local agents and routing | Settings, **Agents → Automation → Configure** |

Settings is one scrolling page. Use ⌘K to jump to a section by name. Tab and Shift-Tab
bring the focused control into view. The arrow keys, Page Up, Page Down, Home and End
scroll the page. Each member, agent and pending invitation has one row. **…** reveals
its actions in place, including the permissions and expiry for an agent.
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
agent to enable **Automatic runs**, choose categories and projects, and set limits.
For local setup and routing, go to **Settings → Agents** and choose **Configure** beside
**Automation**. Under **This Mac**, choose **Set up an agent** to configure the runner,
folder and permissions, then confirm **Turn on**.
The optional model name is local unless you select **Show in workspace**. Editing the name
or switching runners clears that choice. Previously shared names may remain in history.
The [runtime](v2-runtime.md) uses the CLI bundled beside the app and can run after the window closes.
For a foreground session, **… → Auto-wake** copies a [scoped command](cli.md#wake-an-agent).

The desktop grants all four agent capabilities until you revoke access. To restrict capabilities or set
an expiry, use [`war agent add` or `war agent invite`](cli.md#give-an-agent-access).

An invitation is made for one identity and works once. If it names a server that this Mac does not normally use, nothing
is sent there before you confirm that you trust it. A pending invitation whose signing key was replaced is marked and
cannot be copied.

## Finding your next step

- **Inbox** shows your assignments, questions and reviews. **Catch up** sits beside the filter
  when there are new changes or requests outside the ordinary inbox. Press ⇧⌘B any time to open it.
  **Waiting for you** comes first. Select a row to jump to the question, decision or work.
  Changes since your last visit are grouped by subject. **Team reports** opens documents your
  teammates and agents published. Each section expands separately.
- **Map** shows what can start and what has to finish first. Drag or scroll to move around,
  or use the arrow keys. Select an objective to see its tasks, blockers and evidence. Each success
  criterion needs evidence before someone can complete the objective. Switch to the list for a
  longer plan. A portrait shows who else is looking at the objective or working on a linked task.
  Leaving the map or putting the window in the background clears the viewing signal.
- Choose **+** on the map or **Create objective** on a finding to write an objective.
  Press Return after the title, describe the outcome, then Tab to the success criteria.
  Enter one result per line. ⌘Return creates the objective. Escape keeps the text as
  a draft in this session.
- **Findings** and **Decisions** are tabs on the map. Inspect the sources, turn a finding into a task
  or vote on the next step. Private votes and findings stay hidden until everyone responds.
  In an investigation, use **Assign agent…** then **Queue task** beside a participant.
  The task number opens the assignment. The findings stay in the investigation.
- **⌘K → Agent activity** shows which agents are available, their assignments and their recent runs.
  **Assign to agent…** on an open task previews eligible agents. Confirm to assign the work.
  **Pause** stops new starts and asks connected computers to stop active processes.
  Verify what actually stopped before retrying.
- In **Settings → Preferences**, turn **Play sounds** on or off. Choose **Customize**
  to adjust interface and notification volume, pick events or play sounds in the background.
  Replayed history stays silent. Background sound is off by default.

## Keys

| Key | |
| --- | --- |
| 1 2 3 4 5, also with ⌘ | Inbox, Projects, Tasks, Activity, Map |
| ⇧⌘B | Catch up |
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
| ⌘↩ in a creation form | Create the task, project or objective |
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
| `lists.rs`, `detail.rs`, `reader.rs` | Rows, one task or project, Markdown |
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
