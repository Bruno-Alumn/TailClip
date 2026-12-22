#!/bin/sh
# Signs the Android app on this Mac and attaches it to the GitHub release for VERSION.
# Run it after pushing the tag and after the release workflow has published.
#
# The signing key never leaves this machine: ~/.config/tailclip-android/release.jks,
# with its password in the macOS Keychain item "TailClip Android signing key"
# (or set TAILCLIP_KEYSTORE and TAILCLIP_KEYSTORE_PASSWORD). Keep a backup of both:
# phones only accept updates signed with the key TailClip was installed with.
set -eu
cd "$(dirname "$0")/.."
die() { echo "release-android: $*" >&2; exit 1; }

v=$(cat VERSION); tag="v$v"
# Build output that git doesn't ignore counts too: the build must be the tag's files only.
[ -z "$(git status --porcelain)" ] || { git status --short >&2; die "commit, stash or remove these first"; }
[ "$(git rev-parse HEAD)" = "$(git rev-parse "$tag^{commit}" 2>/dev/null)" ] || die "check out $tag first"
command -v gh >/dev/null 2>&1 || die "needs gh, the GitHub CLI"
gh release view "$tag" >/dev/null || die "no $tag release to attach to (gh says why, above); if it isn't published yet, wait for the release workflow"

keystore=${TAILCLIP_KEYSTORE:-$HOME/.config/tailclip-android/release.jks}
[ -f "$keystore" ] || die "no signing key at $keystore"
pw=${TAILCLIP_KEYSTORE_PASSWORD:-$(security find-generic-password -a tailclip-android -s "TailClip Android signing key" -w)}
if [ -z "${JAVA_HOME:-}" ] && [ -d /opt/homebrew/opt/openjdk@21 ]; then export JAVA_HOME=/opt/homebrew/opt/openjdk@21; fi
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
tools=$(ls -d "$sdk"/build-tools/* | tail -n1)

# No configuration cache: it would store the key's password on disk.
(cd android && TAILCLIP_KEYSTORE="$keystore" TAILCLIP_KEYSTORE_PASSWORD="$pw" TAILCLIP_KEY_PASSWORD="$pw" \
  TAILCLIP_KEY_ALIAS=tailclip ./gradlew -q --no-configuration-cache clean assembleRelease)

apk=android/app/build/outputs/apk/release/app-release.apk
[ -f "$apk" ] || die "the build produced no signed APK"
"$tools/aapt2" dump badging "$apk" | grep -q "versionName='$v'" || die "the APK isn't version $v"
"$tools/apksigner" verify "$apk" || die "the APK's signature doesn't verify"

tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
cp "$apk" "$tmp/tailclip-android.apk"
gh release download "$tag" -p SHA256SUMS -D "$tmp"
grep -v ' tailclip-android.apk$' "$tmp/SHA256SUMS" > "$tmp/sums" || true
(cd "$tmp" && shasum -a 256 tailclip-android.apk >> sums && mv sums SHA256SUMS && cat SHA256SUMS)
gh release upload "$tag" "$tmp/tailclip-android.apk" "$tmp/SHA256SUMS" --clobber
echo "Attached tailclip-android.apk to $tag."
