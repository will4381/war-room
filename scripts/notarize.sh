#!/bin/bash
# Sends a Developer ID signed app to Apple's notary service and staples the ticket. See docs/distribution.md.
#
#   scripts/notarize.sh "dist/War Room.app" KEYCHAIN_PROFILE
set -euo pipefail
die() { echo "error: $*" >&2; exit 1; }

[ $# = 2 ] || die "usage: $0 APP KEYCHAIN_PROFILE"
app=$1 profile=$2
codesign --verify --deep --strict "$app"
details=$(codesign -dv "$app" 2>&1)
grep -Eq '^TeamIdentifier=[A-Z0-9]{10}$' <<<"$details" || die "$app has no Developer ID signature"

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
ditto -c -k --keepParent "$app" "$work/app.zip"
# `xcrun notarytool log ID --keychain-profile PROFILE` explains a refusal. Stapling fails unless Apple accepted it.
xcrun notarytool submit "$work/app.zip" --keychain-profile "$profile" --wait
xcrun stapler staple "$app"
xcrun stapler validate "$app"
spctl --assess --type execute --verbose=2 "$app"
