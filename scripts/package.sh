#!/bin/bash
# Writes an unsigned release bundle and the matching install.sh. See docs/distribution.md.
#
#   scripts/package.sh "dist/War Room.app" OUT_DIR      macOS, after notarization if there is any
#   scripts/package.sh BIN_DIR OUT_DIR                  headless Linux, on Linux
set -euo pipefail
umask 022
root=$(cd "$(dirname "$0")/.." && pwd)
die() { echo "error: $*" >&2; exit 1; }

[ $# = 2 ] || die "usage: $0 APP|BIN_DIR OUT_DIR"
source=${1%/} out=$2
skill="$root/skills/war-room/SKILL.md"
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
mkdir -p "$out" "$work/files"

case "$(uname -s)" in
  Darwin)
    [[ $source == *.app ]] || die "on macOS, give the app from scripts/package-app.sh"
    codesign --verify --deep --strict "$source"
    war="$source/Contents/MacOS/war"
    os=macos arch=$(lipo -archs "$war")
    ditto "$source" "$work/files/War Room.app"
    ;;
  Linux)
    [[ $source != *.app ]] || die "package the app on macOS"
    war="$source/war"
    os=linux arch=$(uname -m)
    [ -f "$skill" ] || die "missing $skill"
    install -m 755 "$war" "$work/files/war"
    install -d "$work/files/skills/war-room"
    install -m 644 "$skill" "$work/files/skills/war-room/SKILL.md"
    ;;
  *) die "unsupported system" ;;
esac
[ "$arch" != arm64 ] || arch=aarch64
version=$("$war" --version)
version=${version#war }
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "war --version must print 'war X.Y.Z', not '$version'"

# This string exists only in builds with the insecure-loopback test feature.
! grep -aq WAR_DEV_KEYSTORE "$war" || die "$war has test features; build it without --features"
# A program without the current keys could never install another update.
grep -v -e '^#' -e '^[[:space:]]*$' "$root/packaging/allowed_signers" >"$work/signers" ||
  die "packaging/allowed_signers has no release key"
while IFS= read -r key; do
  grep -aqF -- "$key" "$war" || die "$war was built without the keys in packaging/allowed_signers"
done <"$work/signers"

printf '{"version":"%s","target":"%s"}\n' "$version" "$os-$arch" >"$work/files/release.json"
[ -z "$(find "$work/files" ! -type f ! -type d)" ] || die "the bundle must have only files and directories"
chmod -R u+rwX,go+rX,go-w "$work/files"

# No local user name, extended attributes or AppleDouble files.
owner=(--numeric-owner --owner=0 --group=0)
[ $os = linux ] || owner=(--uid 0 --gid 0 --uname '' --gname '')
name="war-room-$version-$os-$arch.warroom"
(cd "$work/files" && COPYFILE_DISABLE=1 tar "${owner[@]}" --no-xattrs -czf "$work/$name" -- *)
awk -v signers="$work/signers" '/^@SIGNERS@$/ { while ((getline line < signers) > 0) print line; next } 1' \
  "$root/scripts/install.sh" >"$work/install.sh"
chmod 755 "$work/install.sh"
# A signature from an earlier run does not match the new bundle.
rm -f "${out:?}/${name:?}.sig"
mv "$work/$name" "$work/install.sh" "$out/"
echo "$out/$name"
