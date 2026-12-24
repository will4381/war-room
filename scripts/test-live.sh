#!/usr/bin/env bash
# Runs the end-to-end suite against a local Worker that is already running. See docs/acceptance.md.
#
#   WAR_TEST_ENDPOINT=ws://127.0.0.1:18787 scripts/test-live.sh [test name filter] [-- libtest options]
set -euo pipefail
cd "$(dirname "$0")/.."

export WAR_TEST_ENDPOINT="${WAR_TEST_ENDPOINT:-ws://127.0.0.1:18787}"

# The suite creates workspaces and revokes people. Never point it at a shared server.
if [[ ! "$WAR_TEST_ENDPOINT" =~ ^ws://(127\.0\.0\.1|\[::1\]):[0-9]+$ ]]; then
  echo "test-live: use ws://127.0.0.1:PORT or ws://[::1]:PORT for WAR_TEST_ENDPOINT" >&2
  exit 2
fi

health="http://${WAR_TEST_ENDPOINT#ws://}/health"
if ! curl --fail --silent --show-error --noproxy '*' --max-time 10 --output /dev/null "$health"; then
  echo "test-live: no Worker at $health. Start one first; see docs/acceptance.md." >&2
  exit 3
fi

filter=()
if [[ $# -gt 0 && "$1" != "--" ]]; then
  filter=("$1")
  shift
fi
[[ "${1:-}" == "--" ]] && shift

# The CLI test needs a `war` that keeps keys in a file. Run a private copy: another build in this checkout can
# replace target/debug/war at any time with one that opens the real Keychain.
bin="$(mktemp -d)"
trap 'rm -rf "$bin"' EXIT
cargo build --locked -j 1 -p war-cli --features insecure-loopback
cp "${CARGO_TARGET_DIR:-target}/debug/war" "$bin/war"
export WAR_TEST_BIN="$bin/war"

# One test at a time, so the latency numbers measure the Worker and not the other tests.
cargo test --locked -j 1 -p war-client --features insecure-loopback --test multiplayer \
  ${filter[@]+"${filter[@]}"} -- --ignored --nocapture --test-threads=1 "$@"
