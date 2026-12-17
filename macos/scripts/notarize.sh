#!/bin/sh
# Notarizes a Developer ID build with Apple and staples the ticket to it.
#   scripts/notarize.sh <app or dmg>
# Uses the notarytool keychain profile in $NOTARY_PROFILE (create one with
# `xcrun notarytool store-credentials <name> --apple-id <id> --team-id <team>`).
set -eu
TARGET=$1
PROFILE=${NOTARY_PROFILE:?set NOTARY_PROFILE to your notarytool keychain profile}
case "$TARGET" in
    *.app)
        work=$(mktemp -d)
        trap 'rm -rf "$work"' EXIT
        upload="$work/$(basename "$TARGET" .app).zip"
        ditto -c -k --keepParent "$TARGET" "$upload"
        ;;
    *) upload=$TARGET ;;
esac
result=$(xcrun notarytool submit "$upload" --keychain-profile "$PROFILE" --wait --timeout 1h) || true
echo "$result" | grep -E "id:|status:" | head -3
echo "$result" | grep -q "status: Accepted" || { echo "error: notarization wasn't accepted (xcrun notarytool log <id> --keychain-profile $PROFILE)" >&2; exit 1; }
xcrun stapler staple -q "$TARGET"
case "$TARGET" in
    *.app) spctl --assess --type execute "$TARGET" ;;
    *) spctl --assess --type open --context context:primary-signature "$TARGET" ;;
esac
echo "notarized and stapled: $TARGET"
