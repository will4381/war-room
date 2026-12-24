#!/usr/bin/env bash
# Stages signed release bundles in target/worker-releases, which the Worker serves to authenticated members.
#
#   scripts/stage-releases.sh BUNDLE...    replace the staged feed with exactly these bundles, one for each target
#   scripts/stage-releases.sh --verify BUNDLE...   perform all bundle checks without replacing the staged feed
#   scripts/stage-releases.sh --check      verify the staged feed; scripts/worker.sh plan and deploy do this first
#
# BUNDLE is war-room-VERSION-TARGET.warroom with its .sig next to it. Nothing is uploaded before a deploy.
#
#   releases/TARGET/latest.json          {"target":…,"version":…,"bytes":…,"signature":…}
#   releases/TARGET/VERSION/INDEX.b64    base64 of the next 768 KiB of the bundle; INDEX counts from 0
set -euo pipefail
umask 022
export LC_ALL=C

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
feed=$root/target/worker-releases
chunk=$((768 * 1024)) # a multiple of 3, so only the last chunk can have padding
max_bytes=$((64 * 1024 * 1024))
n='(0|[1-9][0-9]{0,8})'
bundle_name="^war-room-($n\.$n\.$n)-((macos|linux)-(aarch64|x86_64))\.warroom\$"
armor=$'^-----BEGIN SSH SIGNATURE-----\n[A-Za-z0-9+/=\n]+\n-----END SSH SIGNATURE-----$'

die() { echo "stage-releases.sh: $*" >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT

# stage OUT BUNDLE...: verifies every bundle and writes the feed for them.
stage() {
  local out=$1 bundle version target dir bytes i copy=$work/bundle
  shift
  for bundle in "$@"; do
    [[ ${bundle##*/} =~ $bundle_name ]] || die "$bundle is not named war-room-X.Y.Z-TARGET.warroom"
    version=${BASH_REMATCH[1]} target=${BASH_REMATCH[5]}
    [[ -f $bundle ]] || die "$bundle does not exist"
    [[ -f $bundle.sig ]] || die "$bundle is not signed: $bundle.sig is missing"
    dir=$out/releases/$target
    [[ ! -e $dir ]] || die "there are two bundles for $target"

    # Verify private copies, so that nothing can change between the check and its use.
    cp "$bundle" "$copy"
    cp "$bundle.sig" "$copy.sig"
    bytes=$(($(wc -c <"$copy")))
    ((bytes <= max_bytes)) || die "$bundle is larger than $max_bytes bytes"
    (($(wc -c <"$copy.sig") <= 4096)) && [[ $(<"$copy.sig") =~ $armor ]] ||
      die "$bundle.sig is not an armored SSH signature"
    ssh-keygen -Y verify -f "$root/packaging/allowed_signers" -I release -n war-room-release \
      -s "$copy.sig" <"$copy" >/dev/null 2>&1 ||
      die "$bundle is damaged or is not signed by a key in packaging/allowed_signers"
    # scripts/package.sh writes exactly this text.
    [[ $(tar -xzOf "$copy" release.json 2>/dev/null) == "{\"version\":\"$version\",\"target\":\"$target\"}" ]] ||
      die "the signed release in $bundle is not $version for $target"

    mkdir -p "$dir/$version"
    for ((i = 0; i * chunk < bytes; i++)); do
      dd if="$copy" bs="$chunk" skip="$i" count=1 2>/dev/null | base64 | tr -d '\n' >"$dir/$version/$i.b64"
    done
    jq -nc --arg target "$target" --arg version "$version" --argjson bytes "$bytes" \
      --rawfile signature "$copy.sig" '{$target, $version, $bytes, $signature}' >"$dir/latest.json"
    echo "staged: $target $version ($bytes bytes, $i chunks)"
  done
}

# Rebuilds the bundles from the feed alone, as a client does, and stages them again: the result must be identical.
check() {
  local latest dir version bundle i bundles=()
  mkdir "$work/rebuilt"
  for latest in "$feed"/releases/*/latest.json; do
    [[ -f $latest ]] || die "no release is staged; run scripts/stage-releases.sh BUNDLE... first"
    dir=${latest%/*}
    version=$(jq -r .version "$latest")
    bundle=war-room-$version-${dir##*/}.warroom
    [[ $bundle =~ $bundle_name ]] || die "$latest has a wrong version or target"
    bundle=$work/rebuilt/$bundle
    for ((i = 0; ; i++)); do
      [[ -f $dir/$version/$i.b64 ]] || break
      base64 -d <"$dir/$version/$i.b64"
    done >"$bundle"
    jq -j .signature "$latest" >"$bundle.sig"
    bundles+=("$bundle")
  done
  stage "$work/again" "${bundles[@]}"
  diff -r "$work/again" "$feed" >&2 && [[ -z $(find "$feed" ! -type f ! -type d) ]] ||
    die "$feed has missing, changed or unrelated files; stage the releases again"
}

case ${1-} in
  --verify) shift; (($#)) || die "missing bundles"; stage "$work/new" "$@" ;;
  --check) [[ $# == 1 ]] || die "--check takes no arguments"; check ;;
  '' | -*) die "usage: scripts/stage-releases.sh [--verify] BUNDLE... | --check" ;;
  *)
    stage "$work/new" "$@"
    # Interrupted here, the feed is missing or incomplete, and --check stops the deploy.
    rm -rf "${feed:?}"
    mkdir -p "${feed%/*}"
    mv "$work/new" "$feed"
    ;;
esac
