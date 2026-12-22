#!/bin/sh
# Builds, signs and notarizes TailClip for Mac on this Mac and attaches the disk image
# to the GitHub release for VERSION. Run it after pushing the tag and after the release
# workflow has published, with the tag checked out.
#
# Needs a "Developer ID Application" identity in the keychain and a notarytool keychain
# profile in NOTARY_PROFILE (xcrun notarytool store-credentials <name> --apple-id <id> --team-id <team>).
set -eu
cd "$(dirname "$0")/.."
die() { echo "release-macos: $*" >&2; exit 1; }

v=$(cat VERSION); tag="v$v"
# Build output that git doesn't ignore counts too: the build must be the tag's files only.
[ -z "$(git status --porcelain)" ] || { git status --short >&2; die "commit, stash or remove these first"; }
[ "$(git rev-parse HEAD)" = "$(git rev-parse "$tag^{commit}" 2>/dev/null)" ] || die "check out $tag first"
command -v gh >/dev/null 2>&1 || die "needs gh, the GitHub CLI"
gh release view "$tag" >/dev/null || die "no $tag release to attach to (gh says why, above); if it isn't published yet, wait for the release workflow"
: "${NOTARY_PROFILE:?set NOTARY_PROFILE to your notarytool keychain profile}"

(cd macos && make clean >/dev/null && make dmg)
dmg="macos/dist/TailClip-$v.dmg"
[ -f "$dmg" ] || die "no disk image at $dmg"

tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
cp "$dmg" "$tmp/TailClip-$v.dmg"
gh release download "$tag" -p SHA256SUMS -D "$tmp"
grep -v " TailClip-.*\.dmg$" "$tmp/SHA256SUMS" > "$tmp/sums" || true
(cd "$tmp" && shasum -a 256 "TailClip-$v.dmg" >> sums && mv sums SHA256SUMS && cat SHA256SUMS)
gh release upload "$tag" "$tmp/TailClip-$v.dmg" "$tmp/SHA256SUMS" --clobber
echo "Attached TailClip-$v.dmg to $tag."
