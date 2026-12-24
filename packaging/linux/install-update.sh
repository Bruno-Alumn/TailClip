#!/bin/sh
# Installs a newer TailClip as root, for the app's "Update and restart":
#   pkexec /usr/lib/tailclip/install-update <package from a TailClip release>
# Any program of the user can call this, with TailClip's name on the password dialog, and can
# change the package while the dialog is open. So nothing it says is taken on trust: root takes
# a copy, reads the checksum from TailClip's release on GitHub itself, and installs only a
# release that is newer than this one.
set -eu
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH
installed=@VERSION@ # Filled in by package.sh.
file=$1 name=${1##*/}
die() { echo "install-update: $*" >&2; exit 1; }

case "$name" in *[!A-Za-z0-9._-]*) die "not a package of TailClip" ;; esac
version=$(echo "$name" | sed -nE 's/^TailClip-([0-9]+\.[0-9]+\.[0-9]+)-linux-[a-z0-9_]+\.(deb|rpm|pkg\.tar\.zst)$/\1/p')
[ -n "$version" ] || die "not a package of TailClip: $name"
if [ "$version" = "$installed" ] || [ "$(printf '%s\n' "$installed" "$version" | sort -V | tail -n1)" != "$version" ]; then
    die "$version isn't newer than $installed"
fi
[ -f "$file" ] || die "no file $name"

dir=$(mktemp -d /var/tmp/tailclip-update.XXXXXX)
# Tells postinst.sh that the app restarts itself once this is done.
busy=/run/tailclip-update
trap 'rm -rf "$dir"; [ "$(cat $busy 2>/dev/null)" != $$ ] || rm -f $busy' EXIT
trap 'exit 1' HUP INT TERM
cp -- "$file" "$dir/$name"
curl -q -fsSL --proto '=https' --max-time 60 --max-filesize 1000000 -o "$dir/SHA256SUMS" \
    "https://github.com/Bruno-Alumn/TailClip/releases/download/v$version/SHA256SUMS" || die "couldn't read the release's checksums"
sha=$(while read -r sum of; do [ "${of#\*}" != "$name" ] || { echo "$sum"; break; }; done <"$dir/SHA256SUMS")
[ -n "$sha" ] || die "$name isn't in the release"
echo "$sha  $dir/$name" | sha256sum -c --quiet >&2 || die "$name isn't the one from the release"
# Only now: apt reads packages as a user of its own.
chmod 755 "$dir"
chmod 644 "$dir/$name"
echo $$ >"$busy"

case "$name" in
*.deb)
    # Another update may be running, as one often is right after login.
    DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=120 install -y --no-install-recommends "$dir/$name" ;;
*.rpm)
    # Packages from a release aren't signed; the checksum was compared above.
    if command -v dnf >/dev/null; then dnf install -y "$dir/$name"
    else zypper --non-interactive install --allow-unsigned-rpm "$dir/$name"; fi ;;
*) pacman -U --noconfirm "$dir/$name" ;;
esac >&2
