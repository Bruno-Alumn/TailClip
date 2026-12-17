#!/bin/sh
# Packages a built TailClip Linux app:
#   packaging/linux/package.sh deb  <binary> <version> <arch: amd64|arm64>
#   packaging/linux/package.sh arch <binary> <version> <arch: x86_64|aarch64>
# Output goes to dist/. The deb needs dpkg-deb; the Arch package needs makepkg.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
kind=$1 bin=$(cd "$(dirname "$2")" && pwd)/$(basename "$2") version=$3 arch=$4
mkdir -p "$root/dist"
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT

stage() {  # lays out the files under $1
    install -Dm755 "$bin" "$1/usr/bin/tailclip-app"
    install -Dm644 "$here/tailclip.desktop" "$1/usr/share/applications/tailclip.desktop"
    for s in 64 128 256 512; do
        install -Dm644 "$root/assets/icon/tailclip-$s.png" "$1/usr/share/icons/hicolor/${s}x${s}/apps/tailclip.png"
    done
    install -Dm644 "$root/LICENSE" "$1/usr/share/licenses/tailclip/LICENSE"
}

case "$kind" in
deb)
    stage "$work/pkg"
    mkdir -p "$work/pkg/DEBIAN"
    cat > "$work/pkg/DEBIAN/control" <<CTL
Package: tailclip
Version: $version
Architecture: $arch
Maintainer: Bruno-Alumn <171815746+Bruno-Alumn@users.noreply.github.com>
Depends: libc6, libfontconfig1, libxkbcommon0, libwayland-client0, libdbus-1-3
Recommends: tailscale
Section: utils
Priority: optional
Homepage: https://github.com/Bruno-Alumn/TailClip
Description: Copy on one device, paste on another, over Tailscale
 TailClip keeps the clipboard in sync across your computers and phone,
 directly between your devices over your own Tailscale network.
CTL
    install -m755 "$here/postinst.sh" "$work/pkg/DEBIAN/postinst"
    install -m755 "$here/postrm.sh" "$work/pkg/DEBIAN/postrm"
    out="$root/dist/TailClip-$version-linux-$arch.deb"
    dpkg-deb --root-owner-group --build "$work/pkg" "$out" >/dev/null
    ;;
arch)
    stage "$work/files"
    cat > "$work/tailclip.install" <<INS
post_install() { sh /usr/share/tailclip/postinst.sh; }
post_upgrade() { sh /usr/share/tailclip/postinst.sh; }
pre_remove() { sh /usr/share/tailclip/postrm.sh; }
INS
    install -Dm755 "$here/postinst.sh" "$work/files/usr/share/tailclip/postinst.sh"
    install -Dm755 "$here/postrm.sh" "$work/files/usr/share/tailclip/postrm.sh"
    cat > "$work/PKGBUILD" <<PKG
pkgname=tailclip
pkgver=$version
pkgrel=1
pkgdesc="Copy on one device, paste on another, over Tailscale"
arch=('$arch')
url="https://github.com/Bruno-Alumn/TailClip"
license=('LicenseRef-All-rights-reserved')
depends=('fontconfig' 'libxkbcommon' 'wayland' 'dbus')
optdepends=('tailscale: finding your other devices')
install=tailclip.install
options=('!strip' '!debug')
package() { cp -a "$work/files/." "\$pkgdir/"; }
PKG
    (cd "$work" && PKGDEST="$root/dist" makepkg --nodeps --noconfirm -f >/dev/null)
    mv "$root/dist/tailclip-$version-1-$arch.pkg.tar.zst" "$root/dist/TailClip-$version-linux-$arch.pkg.tar.zst"
    out="$root/dist/TailClip-$version-linux-$arch.pkg.tar.zst"
    ;;
*) echo "usage: $0 deb|arch <binary> <version> <arch>" >&2; exit 2 ;;
esac
echo "$out"
