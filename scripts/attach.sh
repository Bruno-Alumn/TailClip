#!/bin/sh
# Attaches one built file to a GitHub release and lists it in the release's SHA256SUMS:
#   scripts/attach.sh <tag> <file>
# release-android.sh and release-macos.sh end with this. Both change SHA256SUMS, so each
# waits here until the other is done; the slow builds before it can run side by side.
set -eu
die() { echo "attach: $*" >&2; exit 1; }
[ $# = 2 ] && [ -f "$2" ] || die "usage: scripts/attach.sh <tag> <file>"
tag=$1 file=$2 name=$(basename "$2")

if [ -z "${TAILCLIP_ATTACH_LOCKED:-}" ]; then
    lock="${TMPDIR:-/tmp}/tailclip-attach.lock"
    status=0
    TAILCLIP_ATTACH_LOCKED=1 lockf -k -t 600 "$lock" "$0" "$tag" "$file" || status=$?
    [ "$status" != 75 ] || die "another release script held the lock for 10 minutes; run this again"
    exit "$status"
fi

tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
sum=$(shasum -a 256 "$file" | cut -d' ' -f1)
gh release download "$tag" -p SHA256SUMS -D "$tmp"
# Everything but this file's old line, if it was attached before. None is fine too.
awk -v name="$name" '$2 != name' "$tmp/SHA256SUMS" > "$tmp/sums"
[ -s "$tmp/sums" ] || die "the release's SHA256SUMS lists no other file; look at the release first"
echo "$sum  $name" >> "$tmp/sums"
mv "$tmp/sums" "$tmp/SHA256SUMS"
gh release upload "$tag" "$file" "$tmp/SHA256SUMS" --clobber

# What people will download, not what was sent: every file has to be listed.
mkdir "$tmp/after"
gh release download "$tag" -p SHA256SUMS -D "$tmp/after"
cat "$tmp/after/SHA256SUMS"
grep -qx "$sum  $name" "$tmp/after/SHA256SUMS" || die "SHA256SUMS doesn't list $name"
gh release view "$tag" --json assets --jq '.assets[].name' > "$tmp/names"
while read -r n; do
    [ "$n" = SHA256SUMS ] || awk -v name="$n" '$2 == name { found = 1 } END { exit !found }' "$tmp/after/SHA256SUMS" \
        || die "SHA256SUMS doesn't list $n"
done < "$tmp/names"
echo "Attached $name to $tag."
