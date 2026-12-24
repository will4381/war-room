#!/bin/bash
# Signs release bundles with the release key: the last step of a release. See docs/distribution.md.
#
#   scripts/release-sign.sh [--local] KEY BUNDLE...
#
# --local accepts macOS apps that Apple did not notarize. Without it, every macOS app must be notarized and stapled.
# KEY is the private key file, or the public key file if ssh-agent or a security key holds the private key.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
die() { echo "error: $*" >&2; exit 1; }

notarized=true
if [ "${1-}" = --local ]; then notarized=false && shift; fi
[ $# -ge 2 ] || die "usage: $0 [--local] KEY BUNDLE..."
key=$1
shift
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT

# Check every bundle before signing any: a signature cannot be taken back.
for bundle in "$@"; do
  [ -f "$bundle" ] || die "$bundle does not exist"
  [ ! -e "$bundle.sig" ] || die "$bundle is already signed"
  case "$bundle" in
    *-macos-*.warroom)
      [ "$(uname -s)" = Darwin ] || die "sign macOS bundles on macOS, where notarization can be checked"
      files=$(mktemp -d "$work/XXXXXX")
      tar -xzf "$bundle" -C "$files"
      codesign --verify --deep --strict "$files/War Room.app"
      if $notarized; then
        xcrun stapler validate -q "$files/War Room.app" || die "$bundle is not notarized; use scripts/notarize.sh or --local"
        spctl --assess --type execute "$files/War Room.app" || die "Gatekeeper does not accept $bundle"
      fi
      ;;
    *-linux-*.warroom) tar -tzf "$bundle" >/dev/null ;;
    *) die "$bundle is not a release bundle" ;;
  esac
done
for bundle in "$@"; do
  # Sign a link in the work directory, so that a signature appears next to the bundle only after it is verified.
  ln -s "$(cd "$(dirname "$bundle")" && pwd)/$(basename "$bundle")" "$work/bundle"
  ssh-keygen -Y sign -f "$key" -n war-room-release "$work/bundle"
  # Exactly the check that users run.
  ssh-keygen -Y verify -f "$root/packaging/allowed_signers" -I release -n war-room-release \
    -s "$work/bundle.sig" <"$bundle" || die "this key is not in packaging/allowed_signers"
  mv "$work/bundle.sig" "$bundle.sig"
  unlink "$work/bundle"
done
