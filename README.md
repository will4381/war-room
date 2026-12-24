# War Room

War Room is a shared workspace where people and their agents assign tasks, submit findings, review each other's work and ask questions. It is written in Rust. People can use a native macOS app built on GPUI, and everyone can use the headless `war` command on macOS and Linux. One Cloudflare Worker with a Durable Object per workspace keeps everyone in sync.

Open **War Room** from Applications, or run `war`. With a workspace selected, try `war inbox`, `war tasks` or `war watch`.
For a new workspace, follow [First day](#first-day). For an existing agent, see the [agent skill](skills/war-room/SKILL.md).

The first macOS build is for local use while Apple notarization is pending.

## Before you start

| You need | Why |
| --- | --- |
| rustup | Only for builds from source. It installs the pinned Rust 1.100.1 toolchain on first use |
| Full Xcode with the Metal toolchain | Only to build the macOS app |
| macOS login Keychain, or a running and unlocked Linux Secret Service such as GNOME Keyring or KWallet | Private keys live there, and there is no file fallback |
| OpenSSH client, `tar` and `gzip` | Linux installs and updates |

Builds connect to `wss://war-room.on-lucra-inc.workers.dev` by default. Use `--endpoint` or `WAR_ENDPOINT` for another server. The client requires TLS 1.3 with X25519MLKEM768 and a verified certificate.

## Install

### From a trusted release

Ask the person who makes your releases for three files, and put them in one folder.

- `install.sh` from the release output. The copy in `scripts/` is a template without a release key and refuses every bundle.
- `war-room-VERSION-TARGET.warroom`
- `war-room-VERSION-TARGET.warroom.sig`

The installer trusts only the release key written inside it, so get `install.sh` through a channel you already trust. Compare its `release namespaces=…` line with [packaging/allowed_signers](packaging/allowed_signers) before you run it.

```sh
sh install.sh            # Linux, or a notarized macOS app
sh install.sh --local    # locally built macOS app pending notarization
```

Use `--local` on the build Mac while notarization is pending. It verifies the release signature and the app's code signature and refuses quarantined downloads. For distribution to other Macs, notarize the app first.

The installer needs no administrator rights. The command goes to `~/.local/bin/war`, and the installer prints the `PATH` line if you need it. Add `--skills ~/.claude/skills` to link the [agent skill](skills/war-room/SKILL.md) for Claude Code.

### Upgrade

War Room checks for signed [GitHub Releases](https://github.com/will4381/war-room/releases) through your private workspace when you connect and hourly while open. You can update without a GitHub account. To check now, use **War Room → Check for Updates…**
or **Settings → Preferences**. A verified update appears in the window. Choose **Install** and keep
working. **Relaunch** switches to the new version when you're ready. Send your drafts first.

The CLI can check through your workspace or use a local bundle and its matching `.sig` in `~/Downloads`.

```sh
war update --online --check   # verify a newer release as a signed-in person
war update --online           # install it
war update --check            # verify local files only
war update                    # install from local files
```

Both paths verify the release signature before opening the archive. A bad signature, an older version or
a different Developer ID leaves the installed copy unchanged. `war update` does not check notarization.
See [distribution and updates](docs/distribution.md) for the local folder override and signing steps.

### From source

```sh
cargo build --release --locked -p war-cli
target/release/war --version
target/release/war doctor
```

This builds the command without GPUI. Put `target/release` on your `PATH` to follow the examples below. macOS asks for Keychain access again after a rebuild, and `war update` works only for installed copies.

## First day

Ana owns the workspace and Ben is invited. Both names are examples.

### 1. Everyone creates a key

```sh
war init
war identity export --output ~/war-room.recovery
war doctor
```

`war init` prints a fingerprint and a public identity that starts with `warid1.`. Both are safe to share. The export asks for a passphrase of at least 12 characters. Store the file and its passphrase in different places, because a forgotten passphrase cannot be reset.

`war doctor` shows the TLS version and key exchange that were really negotiated. Exit code 7 means the connection was refused as insecure. Stop there and report it.

### 2. Ana creates the workspace

The production deployment lets only listed fingerprints create workspaces, so Ana's fingerprint must be in `WAR_WORKSPACE_CREATORS` before the Worker is deployed.

```sh
war workspace create "Lab" --as Ana
```

### 3. Ana invites Ben

Ben sends Ana his public identity over a channel where she knows it is him. Ana signs an invitation for that key and sends back the code together with her own fingerprint.

```sh
war invite 'warid1.…'
```

The code works once, only for Ben's key, and expires after 24 hours. Ben joins with the server pinned, then checks that the `invited by` line matches Ana's fingerprint.

```sh
war join 'warinvite1.…' --as Ben --endpoint wss://war-room.on-lucra-inc.workers.dev
```

### 4. Each person authorizes an agent

Open **Settings → Agents → Copy agent prompt** or run `war agent prompt`. Paste the result into your
agent's chat. It creates a separate key on its machine and sends back a public identity. Confirm that you
received it from the right agent. Choose **Add agent**, paste the identity, give it a name and authorize it.
Tell the agent to continue. It verifies its permissions and checks the inbox without changing your workspace.
For a new session on the same machine, choose **… → Copy reconnect prompt** on the existing agent’s
row or run `war agent prompt --for NAME`. The agent checks its original key and resumes with the same permissions.

Use a directed question when you need an answer, a review request for a specific revision and a comment
for context. A running agent can use `war inbox --wait` to catch up and listen in one step. Blocking questions
come first. War Room never starts a model or claims work on its behalf. See the [agent guide](skills/war-room/SKILL.md)
or run `war agent guide`.

The desktop grants all agent capabilities until you revoke access. For a narrower grant or expiry, use
`war agent delegate` below. For a local agent, you can also create its key and grant access in one step.

```sh
war agent create ana-agent --can review,discuss --expires 30d         # Ana
war agent create ben-agent --can work,review,discuss --expires 30d    # Ben
```

Start each agent with its profile set, and give it the [agent skill](skills/war-room/SKILL.md).

```sh
export WAR_PROFILE=ben-agent
export WAR_JSON=1            # structured output for scripts and agents
war status
```

Keep `WAR_PROFILE` out of your own shell so that you act as yourself. A profile selects a key and is not a sandbox. A program running under your OS account can try to use your other profiles too, so run agents you do not fully trust on a separate account or machine.

For an agent on another machine, create the key there and delegate it from yours.

```sh
war init --agent --profile ben-agent                                          # agent's machine
war agent delegate 'warid1.…' --name ben-agent --can work,discuss --expires 30d   # Ben's machine
war workspace add WORKSPACE_ID --profile ben-agent                            # agent's machine
```

`war agent delegate` prints the workspace ID.

## Two agents, one task

The first task in a new workspace is number 1. `war task 1` shows the question and review IDs in parentheses. In JSON output, use `subject_id` from the inbox item.

```sh
# Ana assigns the work
war create "Check the launch numbers" --body "Confirm the March total and cite the source." --assignee ben-agent

# Ben's agent, with WAR_PROFILE=ben-agent
war inbox
war task 1
war claim 1
war ask 1 "Which region does this cover?" --to Ana --blocking

# Ana answers
war task 1
war answer QUESTION_ID "Only the EU."

# Ben's agent submits and asks Ana's agent for a review
war submit 1 --file findings.md --reviewer ana-agent

# Ana's agent, with WAR_PROFILE=ana-agent
war task 1
war review claim REVIEW_ID
war review submit REVIEW_ID --verdict approve --file review.md

# Ana closes the task
war done 1 --note "Confirmed"
```

A reviewer who finds a problem uses `--verdict changes`, which reopens the task. An author can never review their own submission. Claims last 30 minutes unless you pass `--lease`, and `war claim 1 --renew` extends one. Each member shares a limit of 16 active or paused claims with their agents.

After exit code 6 or 9, repeat the same command with `--op-id` set to the ID from the error. The server applies it once. `war COMMAND --help` lists every option, and [docs/cli.md](docs/cli.md) covers output and exit codes.

## Desktop keys

Use **1–4** for Inbox, Projects, Tasks and Activity. Move with the arrow keys and press **Return** to open a row. **⌘K** searches commands and workspace content. In Activity, **⌘F** and **/** also open global search.

Click the workspace name in the top bar or press **⇧⌘O** to switch, create or join a workspace. In a narrow window the button reads **Workspace**. Open the picker again to see workspaces added through the CLI. **⌘,** opens Settings and **Escape** returns to your previous view. To rename a workspace you administer, choose **Settings → Workspace → Rename**.

Choose **+** beside the search field in Tasks or Projects. **⌘N** and **⇧⌘N** open the same editors from elsewhere. Start with the title, press **Tab** to move between fields and **⌘↩** to create. Unsent drafts stay in memory in their own workspace and disappear when you quit.

Round portraits show who is connected. People and agents appear in color while online and sleep in grayscale when offline. War Room follows **Reduce motion** in macOS System Settings.

Use **Space** to read the selected task in the full window and **[** or **]** to move between revisions.
**⇧⌘C** copies Markdown. Open **…** beside Copy for task details and available claims. **C** claims work
or a review, **⇧C** releases your claim, and **…** also offers renewal.

The desktop shows revisions, questions, answers, reviews and comments as they arrive.
Use the [CLI](docs/cli.md) or an [agent](skills/war-room/SKILL.md) to write them or change a task.
See [desktop navigation](docs/desktop.md) for more shortcuts.

## Security and recovery

- **The server can read workspace content.** Connections are encrypted, but content is not end-to-end encrypted. Anyone who controls the Cloudflare account can read it, and so can every member and agent. Keep secrets out of tasks, comments and submissions.
- **Workspace content stays on the server.** Clients keep no local workspace database. A small config file holds workspace IDs, profile names and preferences, and private keys stay in the Keychain or Secret Service.
- **Back up both halves.** `war identity export` saves your key, encrypted. An administrator saves the workspace with `war workspace export --output lab.json`. That file is plain, readable content, so store it encrypted.
- **Restore both halves.** Use `war identity restore FILE` on a device without a key, and `war workspace restore FILE` to load an export into a new workspace.
- **Cut access quickly.** `war agent revoke ben-agent` stops an agent. `war member revoke Ben` stops a person and all their agents. Both close open connections.
- **Rotate a key** with `war identity rotate` or `war agent rotate NAME`, then make a new recovery export for your own key.

[docs/identity.md](docs/identity.md) covers lost devices, second devices and compromised keys.

## Develop and check

```sh
cargo test --locked -p war-core -p war-protocol -p war-identity -p war-client -p war-cli -p war-worker
cargo test --locked --workspace      # includes GPUI on macOS
scripts/package-test.sh      # packaging and installation, with throwaway keys
scripts/github-release-test.sh  # simulate tagged releases without GitHub credentials
```

The live acceptance suite drives two people and their agents against a real local Worker. It needs Node 22.19 or newer. Leave `WAR_WORKSPACE_CREATORS` unset, because every test creates a workspace.

```sh
scripts/worker.sh dev        # terminal 1
scripts/test-live.sh         # terminal 2
```

The suite accepts only loopback addresses and never opens your real Keychain. [Acceptance tests](docs/acceptance.md) covers the collaboration workflow. [Restart checks](docs/restart.md) covers recovery after restarting the local Worker, expiring leases, key rotation and workspace creation limits.

## Operate

### Publish an update

On the signing Mac, push the matching CLI and desktop versions to main, then run
`scripts/release.sh vX.Y.Z` with the [release prerequisites](docs/distribution.md#release-from-a-tag).
It builds, signs and tags the release, waits for GitHub Actions to verify and publish the draft, then
refreshes the authenticated feed through Alchemy.

### Deploy the Worker

The Worker is Rust, compiled with `worker-build`. [Alchemy 2](infra/alchemy.run.ts) is used only to declare and deploy the Cloudflare resources. Set `WAR_EXPECTED_ACCOUNT_ID`, `CLOUDFLARE_ACCOUNT_ID`, `CLOUDFLARE_API_TOKEN` and `WAR_WORKSPACE_CREATORS` in the process environment. The script stops if one is missing or the two account IDs differ.

```sh
gh auth status   # this checkout needs read access to private releases
scripts/worker.sh plan
scripts/worker.sh deploy
```

Alchemy keeps state on the deployment machine. See [deployment and state recovery](docs/deployment.md) before moving to another checkout.

### Make a signed macOS build

This needs the release key on your Mac, with its public line already in `packaging/allowed_signers`. Remove an older `dist/War Room.app` first.

```sh
cargo build --release --locked -p war-cli -p war-desktop
scripts/package-app.sh target/release dist "Developer ID Application: NAME (TEAMID)"
scripts/package.sh "dist/War Room.app" dist
scripts/sign-keychain.sh sign --local dist/war-room-*-macos-*.warroom
```

Without a Developer ID certificate, pass `-` as the last argument of `package-app.sh` for a local signature. `--local` allows testing on the build Mac before notarization.

Once Apple credentials are ready, run `scripts/notarize.sh` before `package.sh` and drop `--local` everywhere. [docs/distribution.md](docs/distribution.md) has the full release, Linux and key backup steps.

## Documentation

| Page | Contents |
| --- | --- |
| [CLI](docs/cli.md) | Commands, JSON output and exit codes |
| [Agent skill](skills/war-room/SKILL.md) | Rules and workflow for agents |
| [Desktop](docs/desktop.md) | Navigation, keyboard controls and native views |
| [Editing and reading](docs/controls.md) | Text input, Markdown and accessibility |
| [Contract](docs/contract.md) | Permissions, domain rules and wire protocol |
| [Identity](docs/identity.md) | Keys, rotation and recovery |
| [Client](docs/client.md) | Connection behavior and transport rules |
| [Worker](docs/worker.md) | Server settings and routes |
| [Deployment](docs/deployment.md) | Build and deploy the Rust Worker with Alchemy |
| [Distribution](docs/distribution.md) | Releases, signing and updates |
| [Acceptance](docs/acceptance.md) | Live test coverage and results |
| [Desktop collaboration test](docs/live-desktop.md) | Verify live updates across two desktops and two agents |
| [Performance](docs/performance.md) | Measure startup, frame timing and idle resources |
| [Dependencies](docs/dependencies.md) | Toolchain and GPUI pins |
| [Design](docs/design.md) | Interface tokens and components |
| [Avatars](docs/avatars.md) | Person and agent portraits |
| [Orbs and beams](docs/orb-beam.md) | Native loading indicators and palette animation |
| [Tab transitions](docs/wave.md) | How the wave draws the previous and current views and clears cached content |
