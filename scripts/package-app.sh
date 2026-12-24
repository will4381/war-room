#!/bin/bash
# Builds and signs "War Room.app" from compiled programs. macOS only. See docs/distribution.md.
#
#   scripts/package-app.sh BIN_DIR OUT_DIR "Developer ID Application: NAME (TEAMID)"
#   scripts/package-app.sh BIN_DIR OUT_DIR -      local signature: no Apple account, cannot be notarized
set -euo pipefail
umask 022
root=$(cd "$(dirname "$0")/.." && pwd)
die() { echo "error: $*" >&2; exit 1; }

[ $# = 3 ] || die "usage: $0 BIN_DIR OUT_DIR SIGNING_IDENTITY|-"
bin=$1 out=$2 identity=$3
app="$out/War Room.app"
contents="$app/Contents"
icon="$root/assets/AppIcon.icns"
skill="$root/skills/war-room/SKILL.md"
licenses=(
  "$root/assets/fonts/OFL-RelativeGrotesque.txt"
  "$root/assets/fonts/OFL-RelativeMono.txt"
  "$root/assets/avatars/LICENSE-open-bot-avatar.txt"
  "$root/assets/effects/LICENSE-libraries-dev.txt"
)

for file in "$bin/war" "$bin/war-desktop" "$icon" "$skill" "${licenses[@]}"; do
  [ -f "$file" ] || die "missing $file"
done
[ "$(head -c 4 "$icon")" = icns ] || die "$icon is not an ICNS file"
[ ! -e "$app" ] || die "$app exists; remove it first"
arch=$(lipo -archs "$bin/war")
[ "$arch" = "$(lipo -archs "$bin/war-desktop")" ] || die "war and war-desktop have different architectures"
version=$("$bin/war" --version)
version=${version#war }
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "war --version must print 'war X.Y.Z', not '$version'"
# What the linker recorded, so that Finder refuses to open the app on a system where it cannot start.
minimum=$(for file in war war-desktop; do xcrun vtool -show-build "$bin/$file"; done |
  awk '$1 == "minos" { print $2 }' | sort -V | tail -1)
[ -n "$minimum" ] || die "cannot read the minimum macOS version"

mkdir -p "$contents/MacOS" "$contents/Resources/skills/war-room"
install -m 755 "$bin/war" "$bin/war-desktop" "$contents/MacOS/"
install -m 644 "$icon" "$contents/Resources/AppIcon.icns"
install -m 644 "${licenses[@]}" "$contents/Resources/"
install -m 644 "$skill" "$contents/Resources/skills/war-room/SKILL.md"
install -m 644 "$root/packaging/Info.plist" "$contents/Info.plist"
for key in CFBundleShortVersionString CFBundleVersion; do
  plutil -insert "$key" -string "$version" "$contents/Info.plist"
done
plutil -insert LSMinimumSystemVersion -string "$minimum" "$contents/Info.plist"

id=$(plutil -extract CFBundleIdentifier raw "$contents/Info.plist")
options=(--force --sign "$identity")
if [ "$identity" = - ]; then
  echo "note: local signature; this app cannot be notarized, and macOS asks again for Keychain access after updates" >&2
else
  [[ $identity =~ ^Developer\ ID\ Application:\ .*\(([A-Z0-9]{10})\)$ ]] ||
    die "the identity must be the full name: Developer ID Application: NAME (TEAMID)"
  # Both programs state the same requirement, and both satisfy it. macOS uses it to decide who may read a Keychain
  # item, and `war update` uses it to recognize the next release. Do not change it after the first release.
  options+=(--options runtime --timestamp --requirements "=designated => anchor apple generic \
and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
and certificate leaf[subject.OU] = \"${BASH_REMATCH[1]}\" \
and (identifier \"$id\" or identifier \"$id.cli\")")
fi
# Inner code first. Signing the app also signs its main program, war-desktop.
codesign "${options[@]}" --identifier "$id.cli" "$contents/MacOS/war"
codesign "${options[@]}" --identifier "$id" "$app"
codesign --verify --deep --strict "$app"
echo "$app: $version, $arch, macOS $minimum or later"
