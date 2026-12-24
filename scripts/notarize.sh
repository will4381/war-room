#!/bin/bash
# Notarize a signed app or DMG, staple the ticket and verify it with Gatekeeper.
#
#   scripts/notarize.sh "dist/War Room.app" KEYCHAIN_PROFILE
set -euo pipefail
die() { echo "error: $*" >&2; exit 1; }

[ $# = 2 ] || die "usage: $0 APP_OR_DMG KEYCHAIN_PROFILE"
item=$1 profile=$2
codesign --verify --deep --strict -R '=anchor apple generic and certificate leaf[field.1.2.840.113635.100.6.1.13] exists' "$item" ||
  die "$item has no Developer ID signature"

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
case "$item" in
  *.app)
    archive="$work/app.zip"
    ditto -c -k --keepParent "$item" "$archive"
    assess=(--type execute)
    ;;
  *.dmg)
    archive=$item
    hdiutil verify -quiet "$archive"
    assess=(--type open --context context:primary-signature)
    ;;
  *) die "expected a signed .app or .dmg" ;;
esac

# Report the submission ID immediately so an interrupted wait can be resumed.
id=$(xcrun notarytool submit "$archive" --keychain-profile "$profile" --output-format json |
  jq -er '.id | select(type == "string" and length > 0)')
echo "Apple submission for ${item##*/}: $id"
if ! xcrun notarytool wait "$id" --keychain-profile "$profile" --output-format json |
    jq -e '.status == "Accepted"' >/dev/null; then
  die "could not confirm Apple's acceptance. Check xcrun notarytool log $id --keychain-profile $profile"
fi
xcrun stapler staple "$item"
xcrun stapler validate "$item"
spctl --assess "${assess[@]}" --verbose=2 "$item"
