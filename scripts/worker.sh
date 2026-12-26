#!/usr/bin/env bash
# Build, run and deploy the Cloudflare Worker. See docs/deployment.md.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tools=$root/target/tools
out=$root/crates/worker/build # the worker-build default; it writes its own .gitignore
worker_build_version=0.9.0 # keep equal to the `worker` crate version
# rust-toolchain.toml selects the compiler from here, and relative paths resolve from here.
cd "$root"

export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
export ALCHEMY_TELEMETRY_DISABLED=1
# An empty home: Alchemy can neither read nor change the profiles in ~/.alchemy.
export ALCHEMY_HOME=$tools/alchemy-home

die() { echo "worker.sh: $*" >&2; exit 1; }

install_tools() {
  if [[ $("$tools/bin/worker-build" --version 2>/dev/null) != *"$worker_build_version" ]]; then
    cargo install worker-build --version "$worker_build_version" --locked --force --root "$tools"
  fi
  if ! cmp -s infra/package-lock.json "$tools/infra.lock" || [[ ! -d infra/node_modules ]]; then
    npm ci --prefix infra --no-audit --no-fund
    cp infra/package-lock.json "$tools/infra.lock"
  fi
}

build() {
  install_tools
  # worker-build caches wasm-bindgen, wasm-opt and esbuild under $HOME; keep them in target/tools.
  (
    cd "$root/crates/worker"
    export CARGO_HOME=${CARGO_HOME:-$HOME/.cargo} RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
    export HOME=$tools/home
    "$tools/bin/worker-build" --release --locked
  )
  [[ -s $out/index.js && -s $out/index_bg.wasm ]] || die "worker-build did not write $out"
  grep -Eq '\bWorkspace\b' "$out/index.js" || die "the bundle does not export the Workspace class"
}

alchemy() {
  cd "$root/infra"
  exec ./node_modules/.bin/alchemy "$@"
}

# Production credentials come from the process environment only, never from a profile.
production() {
  for name in WAR_EXPECTED_ACCOUNT_ID CLOUDFLARE_ACCOUNT_ID CLOUDFLARE_API_TOKEN WAR_WORKSPACE_CREATORS; do
    [[ -n ${!name:-} ]] || die "$name is not set; see docs/deployment.md"
  done
  [[ $WAR_EXPECTED_ACCOUNT_ID == "$CLOUDFLARE_ACCOUNT_ID" ]] || die "CLOUDFLARE_ACCOUNT_ID is not WAR_EXPECTED_ACCOUNT_ID"
  unset CLOUDFLARE_API_BASE_URL CLOUDFLARE_API_KEY CLOUDFLARE_EMAIL ALCHEMY_DIR
  # Each deploy replaces all assets. Fetch the complete signed release, including on a fresh checkout.
  # A failed download or verification must stop deployment even if an old feed is still staged.
  (unset CLOUDFLARE_API_TOKEN WAR_WEBHOOKS ALCHEMY_STATE_PASSPHRASE; scripts/github-release.sh pull ${WAR_RELEASE_TAG:+"$WAR_RELEASE_TAG"})
  unset GH_TOKEN GITHUB_TOKEN
  (unset CLOUDFLARE_API_TOKEN WAR_WEBHOOKS ALCHEMY_STATE_PASSPHRASE; build; scripts/stage-releases.sh --check)
  alchemy "$@" --stage prod
}

command=${1:-}
shift || true
[[ $command == plan || $command == deploy ]] ||
  unset CLOUDFLARE_API_TOKEN CLOUDFLARE_API_KEY CLOUDFLARE_EMAIL CLOUDFLARE_ACCOUNT_ID
case $command in
  tools) unset WAR_WEBHOOKS ALCHEMY_STATE_PASSPHRASE; install_tools ;;
  build) unset WAR_WEBHOOKS ALCHEMY_STATE_PASSPHRASE; build ;;
  dev)
    if [[ -n ${WAR_WEBHOOKS:-} && -z ${ALCHEMY_STATE_PASSPHRASE:-} ]]; then
      die "WAR_WEBHOOKS requires ALCHEMY_STATE_PASSPHRASE for local state"
    fi
    # Alchemy keeps running after a failed start, so catch a taken port here.
    ! nc -z 127.0.0.1 "${WAR_DEV_PORT:-18787}" 2>/dev/null || die "port ${WAR_DEV_PORT:-18787} is in use; set WAR_DEV_PORT"
    # Not `|| build`: that would switch off `set -e` inside it and run a stale build.
    if [[ -z ${WAR_SKIP_BUILD:-} ]]; then
      (unset WAR_WEBHOOKS ALCHEMY_STATE_PASSPHRASE; build)
    fi
    state=${WAR_DEV_STATE:-target/worker-dev}
    mkdir -p "$state"
    ALCHEMY_DIR=$(cd "$state" && pwd)
    export ALCHEMY_DIR
    mkdir -p target/worker-releases # empty, and so serves nothing, until scripts/stage-releases.sh
    alchemy dev --stage local "$@"
    ;;
  plan) production plan "$@" ;;
  deploy) production deploy "$@" ;;
  *) die "usage: scripts/worker.sh tools|build|dev|plan|deploy" ;;
esac
