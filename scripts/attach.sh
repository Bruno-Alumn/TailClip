#!/bin/sh
# Attaches one built file to a GitHub release and lists it in the release's SHA256SUMS:
#   scripts/attach.sh <tag> <file>
# release-android.sh and release-macos.sh end with this. Both change SHA256SUMS, so each
# waits here until the other is done; the slow builds before it can run side by side.
#
# Safe to run again after a failure. SHA256SUMS is made anew each time from the checksums
# GitHub keeps of the release's files, so it lists all of them even if it had gone missing.
set -eu
die() { echo "attach: $*" >&2; exit 1; }
[ $# = 2 ] && [ -f "$2" ] || die "usage: scripts/attach.sh <tag> <file>"
tag=$1 file=$(cd "$(dirname "$2")" && pwd)/$(basename "$2") name=$(basename "$2")
self=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")

if [ -z "${TAILCLIP_ATTACH_LOCKED:-}" ]; then
    lock="${TMPDIR:-/tmp}/tailclip-attach.lock"
    status=0
    TAILCLIP_ATTACH_LOCKED=1 lockf -k -t 600 "$lock" "$self" "$tag" "$file" || status=$?
    [ "$status" != 75 ] || die "another release script held the lock for 10 minutes; run this again"
    exit "$status"
fi

sum_of() { shasum -a 256 "$1" | cut -d' ' -f1; }

# The release's files as "<sha256>  <name>". No checksum if one isn't completely there.
# shellcheck disable=SC2016
assets() {
    gh release view "$tag" --json assets --jq \
        '.assets[] | "\(if .state == "uploaded" then (.digest // "" | ltrimstr("sha256:")) else "" end)  \(.name)"'
}

has() { assets > "$tmp/has" && grep -qxF "$1  $2" "$tmp/has"; }

# Uploads a file until the release has exactly it. Replacing one deletes the old one
# first, so an upload that breaks off leaves none: that is why this doesn't give up at once.
upload() {
    want=$(sum_of "$1")
    for wait in 0 5 15 30; do
        sleep "$wait"
        if has "$want" "$(basename "$1")"; then return 0; fi
        gh release upload "$tag" "$1" --clobber || true
        if has "$want" "$(basename "$1")"; then return 0; fi
    done
    return 1
}

tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
sum=$(sum_of "$file")
upload "$file" || die "couldn't get $name onto the release; SHA256SUMS wasn't touched. To try again:
  '$self' '$tag' '$file'"

assets > "$tmp/all" || die "couldn't list the release's files; SHA256SUMS wasn't touched. To try again:
  '$self' '$tag' '$file'"
awk '$NF != "SHA256SUMS"' "$tmp/all" > "$tmp/new"
if grep -Evq '^[0-9a-f]{64}  [^ ]+$' "$tmp/new"; then
    grep -Ev '^[0-9a-f]{64}  [^ ]+$' "$tmp/new" >&2
    die "GitHub has no checksum for the files above: their upload broke off, or is still running. Attach them again, then run this again. SHA256SUMS wasn't touched"
fi
grep -qxF "$sum  $name" "$tmp/new" || die "$name changed on the release meanwhile; run this again"

# What was listed before has to agree, except for this file.
if grep -q '  SHA256SUMS$' "$tmp/all"; then
    gh release download "$tag" -p SHA256SUMS -D "$tmp" || die "couldn't read SHA256SUMS, and didn't touch it. Run this again"
    while read -r old n; do
        [ "$n" != "$name" ] || continue
        now=$(awk -v name="$n" '$2 == name { print $1 }' "$tmp/new")
        [ -n "$now" ] || die "$n is listed but isn't on the release any more. $name is attached; attach $n again, then run this again"
        [ "$now" = "$old" ] || die "$n isn't the file SHA256SUMS lists. If it was attached again, run the script that did so again first; if not, find out who changed it"
    done < "$tmp/SHA256SUMS"
else
    echo "attach: the release has no SHA256SUMS; making it anew from its files" >&2
fi

# Kept in dist/ until the release has it, whatever happens here.
keep=$(dirname "$self")/../dist/release-$tag
mkdir -p "$keep"; keep=$(cd "$keep" && pwd)
cp "$tmp/new" "$keep/SHA256SUMS"
upload "$keep/SHA256SUMS" || die "$name is attached, but SHA256SUMS couldn't be uploaded, and the release may have none now.
Hubs can't update until it does. The list is in $keep/SHA256SUMS. To finish:
  gh release upload '$tag' '$keep/SHA256SUMS' --clobber"
cat "$keep/SHA256SUMS"
rm -rf "$keep"
echo "Attached $name to $tag."
