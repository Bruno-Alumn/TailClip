#!/bin/sh
# Updates TailClip on this Linux system from a package that calls itself 0.0.1 to the latest
# release on GitHub, with the program that the app's "Update and restart" runs as root:
#
#   scripts/linux-update-check.sh <TailClip-0.0.1-linux-...>
#
# It installs and removes TailClip, as root, so it only runs in CI: the release workflow runs it
# in a container of each kind of Linux that has a package.
set -eu
[ -n "${CI:-}" ] || { echo "linux-update-check: this replaces the TailClip that is installed, so it only runs in CI." >&2; exit 1; }
old=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
helper=/usr/lib/tailclip/install-update
die() { echo "::error::linux-update-check: $*"; exit 1; }

case "$old" in
*.deb)
    apt-get update -qq
    install() { DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "$1"; }
    installed() { dpkg-query -W -f '${Version}' tailclip; }
    remove() { apt-get remove -y -qq tailclip; } ;;
*.rpm)
    if command -v dnf >/dev/null; then
        install() { dnf install -y -q --setopt=install_weak_deps=False "$1"; }
        remove() { dnf remove -y -q tailclip; }
    else
        install() { zypper --non-interactive --quiet install --allow-unsigned-rpm --no-recommends "$1"; }
        remove() { zypper --non-interactive --quiet remove tailclip; }
    fi
    installed() { rpm -q --qf '%{VERSION}' tailclip; } ;;
*)
    pacman -Sy --noconfirm >/dev/null
    install() { pacman -U --noconfirm "$1"; }
    installed() { pacman -Q tailclip | sed 's/^[^ ]* //; s/-[^-]*$//'; }
    remove() { pacman -R --noconfirm tailclip; } ;;
esac

# Every library is there, and this system's are new enough.
starts() {
    missing=$(ldd /usr/bin/tailclip-app 2>&1 | grep 'not found' || true)
    [ -z "$missing" ] || die "version $(installed) can't start here: $missing"
}

install "$old" >/dev/null
[ "$(installed)" = 0.0.1 ] || die "the old package calls itself $(installed)"
starts

latest=$(curl -fsSLI --retry 3 -o /dev/null -w '%{url_effective}' https://github.com/Bruno-Alumn/TailClip/releases/latest)
v=${latest##*/v}
name=$(basename "$old" | sed "s/0\.0\.1/$v/")
mkdir -p /tmp/tailclip-new /tmp/tailclip-bad
curl -fsSL --retry 3 -o "/tmp/tailclip-new/$name" "https://github.com/Bruno-Alumn/TailClip/releases/download/v$v/$name"

# Not the file from the release: refused, whatever it is called.
{ cat "/tmp/tailclip-new/$name"; echo; } >"/tmp/tailclip-bad/$name"
! $helper "/tmp/tailclip-bad/$name" || die "a changed package was installed"
[ "$(installed)" = 0.0.1 ] || die "a changed package was installed as $(installed)"

begin=$(date +%s)
$helper "/tmp/tailclip-new/$name" || die "$helper ended with $?"
[ "$(installed)" = "$v" ] || die "version $(installed) is installed instead of $v"
starts
echo "linux-update-check: 0.0.1 became $v in $(($(date +%s) - begin)) s"

! $helper "/tmp/tailclip-new/$name" || die "version $v was installed over itself"
[ ! -e /run/tailclip-update ] && [ -z "$(ls -d /var/tmp/tailclip-update.* 2>/dev/null)" ] || die "the update left files behind"
remove >/dev/null
[ ! -e /usr/bin/tailclip-app ] && [ ! -e $helper ] || die "uninstalling left files behind"
