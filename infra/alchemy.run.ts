// Deployment declaration only; the Worker itself is Rust (crates/worker).
// Run it through scripts/worker.sh. See docs/deployment.md.
import { globSync } from "node:fs";
import { fileURLToPath } from "node:url";
import * as Cloudflare from "@alchemy.run/cloudflare";
import * as Alchemy from "alchemy";
import { AlchemyContext } from "alchemy/AlchemyContext";
import * as RemovalPolicy from "alchemy/RemovalPolicy";
import { passphraseEncryption } from "alchemy/State/PassphraseEncryption";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Redacted from "effect/Redacted";

const { WAR_EXPECTED_ACCOUNT_ID, WAR_WORKSPACE_CREATORS, WAR_DEV_PORT } = process.env;
// Optional: which hosted agents may be woken, where, and with what token. See docs/v2-webhooks.md.
const WAR_WEBHOOKS = process.env.WAR_WEBHOOKS?.trim() ?? "";
const encrypted = Boolean(process.env.ALCHEMY_STATE_PASSPHRASE?.trim());

// Signed releases, written by scripts/stage-releases.sh.
const releases = fileURLToPath(new URL("../target/worker-releases", import.meta.url));

const refuse = (message: string) => Effect.die(new Error(`Refusing to continue: ${message}`));

/** Why the Worker would ignore this secret, if it would. Never quotes it. The Worker checks more. */
const webhookProblem = (secret: string): string | undefined => {
  if (Buffer.byteLength(secret) > 5 * 1024) return "WAR_WEBHOOKS is longer than 5 KB";
  let bindings: unknown;
  try {
    bindings = JSON.parse(secret);
  } catch {
    return "WAR_WEBHOOKS is not JSON";
  }
  const fields = "agent,alias,member,token,url,workspace";
  const complete = (binding: unknown) =>
    typeof binding === "object" &&
    binding !== null &&
    Object.keys(binding).sort().join() === fields &&
    Object.values(binding).every((value) => typeof value === "string") &&
    (binding as { url: string }).url.startsWith("https://");
  if (!Array.isArray(bindings) || !bindings.every(complete))
    return `WAR_WEBHOOKS must be a list of objects with ${fields} and an https:// URL`;
};

/** Every command except `alchemy dev` must name the account it is about to act on. */
const guard = Effect.gen(function* () {
  // Local state can contain the same bindings as production.
  if (WAR_WEBHOOKS && !encrypted)
    return yield* refuse("WAR_WEBHOOKS needs ALCHEMY_STATE_PASSPHRASE, or its tokens would be stored as plain text");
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

  if (WAR_WEBHOOKS) {
    const problem = webhookProblem(WAR_WEBHOOKS);
    if (problem) return yield* refuse(problem);
  }
});

// Part of the provider layer rather than the stack body, because `destroy` never runs the body.
const providers = Cloudflare.providers().pipe(
  Layer.tap((services) => guard.pipe(Effect.provide(services))),
);

// Alchemy's state holds a copy of every secret.
const state = encrypted
  ? Alchemy.localState().pipe(Layer.provide(passphraseEncryption()))
  : Alchemy.localState();

export default Alchemy.Stack(
  "WarRoom",
  { providers, state },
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
        ...(WAR_WEBHOOKS ? { WAR_WEBHOOKS: Redacted.make(WAR_WEBHOOKS) } : {}),
      },
      dev: { host: "127.0.0.1", port: Number(WAR_DEV_PORT ?? 18787), strictPort: true },
      // Workspaces live inside this Worker: refuse any plan that would delete them.
    }).pipe(RemovalPolicy.protect());
    return { url: worker.url };
  }),
);
