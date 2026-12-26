# Deployment

One Cloudflare Worker, `war-room`, with one SQLite Durable Object class. `scripts/worker.sh` builds, runs and
deploys it. [`infra/alchemy.run.ts`](../infra/alchemy.run.ts) declares it with Alchemy 2.
Hosted routines optionally use one encrypted secret. Delivery and lease alarms live in
the existing workspace object. There is no extra service.

## Upgrading a workspace

Before enabling V2 dispatch, stop any 0.1.x `war agent wake` processes on **every** execution
host. Older foreground listeners launch from the inbox and know nothing about server reservations,
budgets or pause requests. Upgrading an executable does not stop a listener already in memory.
Interactive 0.1.x clients can still read and edit ordinary tasks.

Deploy the Worker first and verify one ordinary task on a previous client before distributing
new clients. Each workspace migrates on first use. Keep a current workspace export and
an identity recovery file before changing deployed versions. An older binary cannot read a
newer schema. Roll forward with a compatible Worker if a problem appears.

First test a single low-risk assignment with a simulated runner. Check its claim, submission and
terminal status, then pause the operator and confirm no new start. The [local acceptance suite](acceptance.md#v2-handoffs)
rehearses the handoffs without an installed service or provider credentials.

Local execution needs no Worker credential beyond the existing deployment configuration.
For [Grok Bot or another hosted routine](v2-webhooks.md), provide `WAR_WEBHOOKS` and the
same `ALCHEMY_STATE_PASSPHRASE` on every deployment. Use the secret store of your deployment
environment. Omitting `WAR_WEBHOOKS` removes the binding. Test on loopback with a disposable
sink before routing a real assignment. Never commit the URL, bearer token or passphrase.

| Command | Result |
| --- | --- |
| `scripts/worker.sh tools` | Installs the pinned tools. The other commands do this when needed. |
| `scripts/worker.sh build` | Release build into `crates/worker/build/` |
| `scripts/worker.sh dev` | Build, then run locally at `http://127.0.0.1:18787` |
| `scripts/worker.sh plan` | Build, then show what a production deploy would change |
| `scripts/worker.sh deploy` | Build, plan, ask, then deploy |

You need rustup, Node 22.19 or newer with npm, and network access on the first run.

## Local Worker

- URL: `http://127.0.0.1:18787`. WebSocket: `ws://127.0.0.1:18787/v1/workspaces/{workspace_id}`.
- It runs in `workerd`, listens on loopback only, and needs no Cloudflare account. The script removes Cloudflare
  credentials from its environment.
- It is ready when `GET /health` answers `200`. After a failed start the process keeps running, so poll with a time limit.
- Stop it with Ctrl-C or `SIGTERM`. Shutdown takes up to 10 seconds.
- It reloads when `scripts/worker.sh build` writes a new build.
- When no creator list is supplied, Alchemy sets a development marker that only allows unrestricted
  creation on loopback. An absent or invalid binding in production denies creation.

| Variable | Default | Meaning |
| --- | --- | --- |
| `WAR_DEV_PORT` | `18787` | Port. The script stops if it is taken. |
| `WAR_DEV_STATE` | `target/worker-dev` | Durable Object data. Delete it, or use an empty directory, for a clean start. |
| `WAR_SKIP_BUILD` | unset | Any value: run the existing build |
| `WAR_WORKSPACE_CREATORS` | unset | Passed to the Worker. Unset locally: anyone may create a workspace. |

An isolated end-to-end run:

```sh
WAR_DEV_PORT=18790 WAR_DEV_STATE="$(mktemp -d)" scripts/worker.sh dev
```

## Production

Set all four variables for the one command. The script stops if any is missing.

| Variable | Value |
| --- | --- |
| `WAR_EXPECTED_ACCOUNT_ID` | ID of the account you intend to deploy to, typed on purpose |
| `CLOUDFLARE_ACCOUNT_ID` | Account the credentials select. It must be the same ID. |
| `CLOUDFLARE_API_TOKEN` | Token for that account with **Workers Scripts: Edit** |
| `WAR_WORKSPACE_CREATORS` | `war identity` fingerprints that may create workspaces, separated by commas or spaces |

```sh
gh auth status                     # GitHub API access on the deployment Mac
scripts/worker.sh plan --detailed   # changes nothing on Cloudflare
scripts/worker.sh deploy            # shows the plan and asks; add --yes without a terminal
```

- Production plan and deploy run on macOS to verify the Developer ID signatures and stapled Apple tickets on the disk image and app. They automatically fetch the highest stable numeric version from the public
  [GitHub releases](https://github.com/will4381/war-room/releases). Both stop if GitHub cannot be reached,
  verification fails, or the version would go backwards. Set `WAR_RELEASE_TAG=vX.Y.Z` to require a particular
  latest version. See the [signing Mac instructions](distribution.md#release-from-a-tag) for publishing.
- For local dev on a Mac, run `scripts/github-release.sh pull` to stage the real release. To use local
  offline test bundles, run `scripts/stage-releases.sh PATH/TO/*.warroom` with signatures beside them.
  Restart dev to pick up changed files. `scripts/stage-releases.sh --check` reassembles and verifies all staged bytes.
- Check that the plan touches only the War Room Worker and preserves the workspace class, creator list
  and bindings `WORKSPACES`, `WAR_WORKSPACE_CREATORS` and `ASSETS`. Keep `runWorkerFirst: true`
  so direct HTTP requests never expose bundles. The Rust Worker reads assets inside authenticated queries.
- Confirm an unauthenticated request for `/releases/macos-aarch64/latest.json` returns 404 and a signed-in
  `war update --online --check` reports the expected version. Repeat for each staged target.
- The URL is `https://war-room.<account subdomain>.workers.dev`. Check `/health` after the deploy.

### Guards

- The account guard runs before Alchemy plans, deploys, destroys or checks drift, also when `alchemy` is called
  directly. It rejects a missing or different account ID, a stage other than `prod`, and an empty or malformed
  creator list.
- The script gives Alchemy an empty home directory (`target/tools/alchemy-home`), so it never reads or changes
  profiles in `~/.alchemy`.
- If a `war-room` Worker already exists and this stack does not own it, planning fails. `--adopt` takes it over. Use
  it only after checking what that Worker is.
- The build and `npm ci` run without the token. Only Alchemy receives it, and it is not written to disk.
- The creator list is a plain variable, visible in the Cloudflare dashboard.

### State

Alchemy records what it deployed in `infra/.alchemy/`, which git ignores. It is on this machine only. If it is lost,
the next plan recognizes the Worker by its ownership tags and shows `adopted`. Deploy from one machine at a time.

Workspaces live inside the Worker, so it is protected: Alchemy refuses to destroy it, replace it, or drop the
`Workspace` class. Deleting it on purpose means removing `RemovalPolicy.protect()` and deploying first.

## Build output

`crates/worker/build/index.js` (generated runtime) and `crates/worker/build/index_bg.wasm` are the complete Worker:
two modules, main module `index.js`. Alchemy uploads them unchanged. Other files in that directory are not uploaded.

| Pin | Where |
| --- | --- |
| Rust 1.100.1, `wasm32-unknown-unknown` | `rust-toolchain.toml` |
| `worker-build` 0.9.0, which pins wasm-bindgen, wasm-opt and esbuild | `scripts/worker.sh`, installed in `target/tools/` |
| Alchemy 2.0.0-beta.88, Effect 4.2.2 | `infra/package.json` and its lockfile, installed in `infra/node_modules/` |

- `worker-build` and the `worker` crate must have the same version. Cargo uses 2 jobs; set `CARGO_BUILD_JOBS` to change it.
- **Compatibility date `2026-11-24`** is the newest that the pinned local `workerd` accepts. Raise it together with Alchemy.
- **Durable Object migration:** Alchemy declares the class as a SQLite export instead of using a `v1` migration tag.
  To rename the class later, change `className` and keep the `WORKSPACES` binding; the data moves with it.
