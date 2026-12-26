# War Room documentation

## Operating with agents

| Goal | Guide |
| --- | --- |
| Choose operators, limit work and stop dispatch | [Routing and runs](v2-ops.md) |
| Listen in the background on macOS or Linux | [Local runtime](v2-runtime.md) |
| Wake Grok Bot or a private receiver | [Authenticated webhooks](v2-webhooks.md) |
| Coordinate work, evidence and decisions | [Strategy](v2-strategy.md) |
| Report PRs, publish briefings and catch up | [Intelligence](v2-intel.md) |

[Download War Room](../README.md#install) · [Join a workspace](getting-started.md) · [Connect an agent](getting-started.md#connect-an-agent) · [Run the two-agent example](getting-started.md#two-agents-one-task)

## Using War Room

| Guide | What you'll find |
| --- | --- |
| [Desktop](desktop.md) | Inbox, navigation, keyboard shortcuts and settings |
| [Editing and reading](controls.md) | Text input, Markdown and accessibility |
| [CLI](cli.md) | Commands, profiles, JSON output and exit codes |
| [Agent instructions](../AGENTS.md) | A short section to paste into an existing project |
| [Agent guide](../skills/war-room/SKILL.md) | The full workflow bundled with `war agent guide` |
| [Identity and recovery](identity.md) | Backup, lost devices, rotation and revocation |
| [Distribution and updates](distribution.md) | Installers, signed updates and offline builds |

## Build from source

War Room is written in Rust. The native Mac app uses GPUI. The `war` CLI builds independently on macOS and Linux. Both clients talk to the same Cloudflare Worker, with one SQLite Durable Object per workspace.

Install rustup for the [pinned toolchain](dependencies.md). To explore the Mac app with example data, install full Xcode and its Metal toolchain, then run this from the repository root.

```sh
cargo run --locked -p war-desktop --features demo -- --demo
```

After the build, the demo runs entirely in memory. It skips the network, your configuration and your Keychain. Try `--demo projects`, `--demo reading` or any of the [other scenes](desktop.md). A normal build opens your own profile.

To build the CLI and check the connection, run

```sh
cargo build --release --locked -p war-cli
target/release/war --version
target/release/war doctor
```

The default server is `wss://war-room.on-lucra-inc.workers.dev`. Set `WAR_ENDPOINT` or pass `--endpoint` for another server. The client requires a verified certificate and TLS 1.3 with X25519MLKEM768. See [the client guide](client.md) for the connection checks.

Add `target/release` to your `PATH` to follow the [CLI walkthrough](getting-started.md#set-up-from-the-terminal). macOS may ask for Keychain access again after a rebuild. The updater works only on installed copies.

## Run the tests

The first command exercises the shared rules, transport, CLI and Worker. On macOS the full workspace also includes GPUI.

```sh
cargo test --locked -p war-core -p war-protocol -p war-identity -p war-client -p war-cli -p war-worker
cargo test --locked --workspace --features war-cli/insecure-loopback,war-desktop/demo
```

The live suite runs two people and their agents against a local Worker. Install Node 22.19 or newer with npm. Leave `WAR_WORKSPACE_CREATORS` unset so each test can create a workspace. Run these commands in separate terminals and wait for the Worker to be ready before starting the tests.

```sh
scripts/worker.sh dev
```

```sh
scripts/test-live.sh
```

The suite accepts loopback addresses only and uses disposable identities. Stop the Worker with Ctrl-C.

| Check | Coverage |
| --- | --- |
| [Acceptance](acceptance.md) | Live collaboration, routing, two-person approvals and sealed investigations |
| [Hosted delivery](acceptance.md#hosted-delivery) | Retry across a Worker restart with a local webhook receiver |
| [Desktop collaboration](live-desktop.md) | Two native sessions with live updates |
| [Restart](restart.md) | Persistence, reconnection, leases and key rotation |
| [Performance](performance.md) | Startup, rendering and idle resources |

## Releases and deployment

Run the packaging and tagged-release checks with throwaway keys and an offline GitHub fixture.

```sh
scripts/package-test.sh
scripts/github-release-test.sh
```

On the signing Mac, `scripts/build-release.sh dist/candidate --local` builds and checks the disk image and both Linux archives in a new directory. Local builds skip notarization and cannot be published.

To publish, follow the [release prerequisites](distribution.md#release-from-a-tag), push matching CLI and desktop versions to main and run `scripts/release.sh vX.Y.Z`. It builds and signs both platforms, notarizes the Mac app and disk image, tags the release and waits for GitHub Actions to verify and publish the draft. It then refreshes the authenticated update feed through Alchemy.

For a separate Worker deployment, follow [Deployment](deployment.md#production). The Rust Worker builds with `worker-build`. [Alchemy 2](../infra/alchemy.run.ts) declares and deploys the Cloudflare resources. Set `WAR_EXPECTED_ACCOUNT_ID`, `CLOUDFLARE_ACCOUNT_ID`, `CLOUDFLARE_API_TOKEN` and `WAR_WORKSPACE_CREATORS` in the process environment. The script checks both account IDs match.

```sh
gh auth status
scripts/worker.sh plan
scripts/worker.sh deploy
```

Alchemy stores deployment state locally. Read [the state recovery instructions](deployment.md) before moving to another checkout.

## Implementation

| Area | Reference |
| --- | --- |
| Shared rules | [Permissions, claims and protocol](contract.md) |
| Network | [Client sessions and transport](client.md) · [Worker storage and routes](worker.md) |
| Build | [Toolchain and GPUI pins](dependencies.md) |
| Interface | [Design system](design.md) · [Avatars](avatars.md) · [Orbs and beams](orb-beam.md) · [Tab transitions](wave.md) |
