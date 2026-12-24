// Deployment declaration only; the Worker itself is Rust (crates/worker).
// Run it through scripts/worker.sh. See docs/deployment.md.
import { globSync } from "node:fs";
import { fileURLToPath } from "node:url";
import * as Cloudflare from "@alchemy.run/cloudflare";
import * as Alchemy from "alchemy";
import { AlchemyContext } from "alchemy/AlchemyContext";
import * as RemovalPolicy from "alchemy/RemovalPolicy";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

const { WAR_EXPECTED_ACCOUNT_ID, WAR_WORKSPACE_CREATORS, WAR_DEV_PORT } = process.env;

// Signed releases, written by scripts/stage-releases.sh.
const releases = fileURLToPath(new URL("../target/worker-releases", import.meta.url));

const refuse = (message: string) => Effect.die(new Error(`Refusing to continue: ${message}`));

/** Every command except `alchemy dev` must name the account it is about to act on. */
const guard = Effect.gen(function* () {
  if ((yield* AlchemyContext).dev) return;
  const stage = yield* Alchemy.Stage;
  if (stage !== "prod") return yield* refuse(`stage is "${stage}", only "prod" exists`);

  if (!/^[0-9a-f]{32}$/.test(WAR_EXPECTED_ACCOUNT_ID ?? ""))
    return yield* refuse("WAR_EXPECTED_ACCOUNT_ID must name the target account (32 hex digits)");
  const { accountId } = yield* Cloudflare.CloudflareEnvironment.current;
  if (accountId !== WAR_EXPECTED_ACCOUNT_ID)
    return yield* refuse("the selected Cloudflare account is not WAR_EXPECTED_ACCOUNT_ID");

  // Only a local development server may accept unrestricted workspace creation.
  const creators = (WAR_WORKSPACE_CREATORS ?? "").split(/[\s,]+/).filter(Boolean);
  if (creators.length === 0 || !creators.every((id) => /^[A-Za-z0-9_-]{43}$/.test(id)))
    return yield* refuse("WAR_WORKSPACE_CREATORS must list 43-character `war identity` fingerprints");
});

// Part of the provider layer rather than the stack body, because `destroy` never runs the body.
const providers = Cloudflare.providers().pipe(
  Layer.tap((services) => guard.pipe(Effect.provide(services))),
);

export default Alchemy.Stack(
  "WarRoom",
  { providers, state: Alchemy.localState() },
  Effect.gen(function* () {
    const local = (yield* AlchemyContext).dev;
    // A deploy replaces all assets, so an empty directory would remove every published release.
    if (!local && globSync("releases/*/latest.json", { cwd: releases }).length === 0)
      return yield* refuse("no release is staged; run scripts/stage-releases.sh");
    const worker = yield* Cloudflare.Worker("Worker", {
      name: "war-room",
      main: fileURLToPath(new URL("../crates/worker/build/index.js", import.meta.url)),
      bundle: false,
      rules: [{ type: "CompiledWasm", globs: ["*.wasm"] }],
      // Newest date the pinned local workerd supports, so local runs match production.
      compatibility: { date: "2026-11-24", flags: [] },
      workersDev: { enabled: true, previewsEnabled: false },
      observability: { enabled: true },
      // Private: `runWorkerFirst: true` sends every request to the Worker. Without it, Cloudflare would serve these
      // files to anyone. Only the `ASSETS` binding, which this adds, can read them.
      assets: { directory: releases, runWorkerFirst: true, htmlHandling: "none" },
      env: {
        WORKSPACES: Cloudflare.DurableObject("WORKSPACES", { className: "Workspace" }),
        WAR_WORKSPACE_CREATORS: WAR_WORKSPACE_CREATORS ?? (local ? "local-development" : ""),
      },
      dev: { host: "127.0.0.1", port: Number(WAR_DEV_PORT ?? 18787), strictPort: true },
      // Workspaces live inside this Worker: refuse any plan that would delete them.
    }).pipe(RemovalPolicy.protect());
    return { url: worker.url };
  }),
);
