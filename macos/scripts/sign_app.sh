#!/bin/sh
# Signs TailClip.app with the hardened runtime. Uses $TAILCLIP_SIGN_ID, or the first
# "Developer ID Application" identity in the keychain, or ad hoc ("-") without one.
set -eu
APP=$1
ID=${TAILCLIP_SIGN_ID:-$(security find-identity -v -p codesigning 2>/dev/null | awk '/"Developer ID Application/ {print $2; exit}')}
ID=${ID:--}
if [ "$ID" = "-" ]; then
    codesign --force --sign - "$APP"
    echo "note: ad hoc signed (no Developer ID identity found)"
else
    codesign --force --options runtime --timestamp --sign "$ID" "$APP"
fi
codesign --verify --strict "$APP"
