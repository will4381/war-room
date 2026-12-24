#!/usr/bin/env bash
# Tests scripts/stage-releases.sh with throwaway bundles and keys, in a temporary directory. Uses no network.
set -euo pipefail
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT

# A copy of the scripts, so that fixture keys and feeds never touch the real ones.
root=$work/root
feed=$root/target/worker-releases
mkdir -p "$root/packaging" "$work/files"
cp -R "$repo/scripts" "$root/"
for key in key other; do ssh-keygen -q -t ed25519 -N '' -C test -f "$work/$key"; done
echo "release namespaces=\"war-room-release\" $(cut -d' ' -f1,2 "$work/key.pub")" >"$root/packaging/allowed_signers"
head -c 2000000 /dev/urandom >"$work/files/war" # does not compress, so the bundle has 3 chunks

fail() { echo "FAILED: $*" >&2; exit 1; }
stage() { "$root/scripts/stage-releases.sh" "$@"; }
sign() { ssh-keygen -q -Y sign -f "$1" -n war-room-release "$2" 2>/dev/null; } # KEY BUNDLE
bundle() { # DIR VERSION TARGET: writes a signed bundle and prints its path
  local out=$work/$1/war-room-$2-$3.warroom
  mkdir -p "$work/$1"
  printf '{"version":"%s","target":"%s"}\n' "$2" "$3" >"$work/files/release.json"
  tar -czf "$out" -C "$work/files" release.json war
  sign "$work/key" "$out"
  echo "$out"
}
refuses() { # REASON COMMAND...
  local reason=$1 out
  shift
  if out=$("$@" 2>&1); then fail "accepted: $*"; fi
  grep -qF -- "$reason" <<<"$out" || fail "expected '$reason', got: $out"
  echo "ok: refuses: $reason"
}

# A failed GitHub pull blocks deployment, even with a valid old feed. No network or build tools here.
printf '%s\n' '#!/bin/bash' '[[ $1 == pull && -z ${CLOUDFLARE_API_TOKEN-} ]] || exit 1' \
  'echo "release pull failed" >&2; exit 1' >"$root/scripts/github-release.sh"
account=00000000000000000000000000000000
plan() {
  env -i PATH=/usr/bin:/bin HOME="$work" WAR_EXPECTED_ACCOUNT_ID=$account CLOUDFLARE_ACCOUNT_ID=$account \
    CLOUDFLARE_API_TOKEN=none WAR_WORKSPACE_CREATORS=none "$root/scripts/worker.sh" plan
}
refuses "no release is staged" stage --check
mkdir -p "$feed"
refuses "release pull failed" plan
refuses "usage" stage

mac=$(bundle good 1.2.3 macos-aarch64)
linux=$(bundle good 1.2.4 linux-x86_64)
echo unrelated >"$work/good/notes.txt"
stage "$mac" "$linux" >/dev/null
refuses "release pull failed" plan
stage --check >/dev/null
latest=$feed/releases/macos-aarch64/latest.json
chunks=$feed/releases/macos-aarch64/1.2.3
jq -e --argjson bytes "$(($(wc -c <"$mac")))" --rawfile signature "$mac.sig" \
  '. == {target: "macos-aarch64", version: "1.2.3", $bytes, $signature}' "$latest" >/dev/null || fail "latest.json"
for i in 0 1 2; do base64 -d <"$chunks/$i.b64"; done | cmp - "$mac"
[[ $(($(wc -c <"$chunks/0.b64"))) == 1048576 && $(cat "$chunks"/*.b64 | tr -d 'A-Za-z0-9+/=' | wc -c) -eq 0 ]] ||
  fail "chunk encoding"
[[ $(find "$feed" -type f | wc -l) -eq 8 ]] || fail "unexpected files"
echo "ok: the feed has exactly the chosen bundles"

# Refused bundles, each next to a good one: the feed must stay as it is.
before=$(cd "$feed" && find . -type f -exec cksum {} + | sort)
arm=$(bundle good 1.2.3 linux-aarch64)
bad=$work/bad
mkdir "$bad"
copy() { cp "$mac" "$bad/$1"; cp "$mac.sig" "$bad/$1.sig"; echo "$bad/$1"; } # NAME
refuses "is not named" stage "$arm" "$(copy war-room-1.2.3-windows-x86_64.warroom)"
refuses "is not named" stage "$arm" "$(copy war-room-01.2.3-macos-aarch64.warroom)"
refuses "is not named" stage "$arm" "$work/good/notes.txt"
refuses "is not 1.2.3 for macos-x86_64" stage "$arm" "$(copy war-room-1.2.3-macos-x86_64.warroom)"
refuses "is not 1.2.9 for macos-aarch64" stage "$arm" "$(copy war-room-1.2.9-macos-aarch64.warroom)"
refuses "two bundles for macos-aarch64" stage "$mac" "$(bundle good 1.2.5 macos-aarch64)"
refuses "does not exist" stage "$arm" "$bad/war-room-9.9.9-macos-aarch64.warroom"
file=$(copy war-room-1.2.3-macos-aarch64.warroom)
echo x >>"$file"
refuses "is damaged" stage "$arm" "$file"
rm "$file.sig"
refuses "is not signed" stage "$arm" "$file"
sign "$work/other" "$file"
refuses "is damaged or is not signed by a key" stage "$arm" "$file"
echo trailing >>"$file.sig"
refuses "not an armored SSH signature" stage "$arm" "$file"
dd if=/dev/zero of="$file" bs=1 count=0 seek=67108865 2>/dev/null
refuses "is larger than 67108864 bytes" stage "$arm" "$file"
[[ $(cd "$feed" && find . -type f -exec cksum {} + | sort) == "$before" ]] || fail "a refused bundle changed the feed"
stage --check >/dev/null
echo "ok: refused bundles leave the feed unchanged"

# Damage after staging
touch "$feed/.DS_Store"
refuses "unrelated files" stage --check
rm "$feed/.DS_Store"
echo >>"$chunks/2.b64"
refuses "missing, changed" stage --check
rm "$chunks/1.b64"
refuses "is damaged" stage --check
refuses "release pull failed" plan

# Staging again replaces everything.
stage "$arm" >/dev/null
stage --check >/dev/null
[[ $(ls "$feed/releases") == linux-aarch64 ]] || fail "an earlier release is still staged"
echo "all staging checks passed"
