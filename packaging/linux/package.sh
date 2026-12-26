#!/bin/sh
# Packages a built TailClip Linux app:
#   packaging/linux/package.sh deb  <binary> <version> <arch: amd64|arm64>
#   packaging/linux/package.sh arch <binary> <version> <arch: x86_64|aarch64>
#   packaging/linux/package.sh rpm  <binary> <version> <arch: x86_64|aarch64>
# Output goes to dist/. The deb needs dpkg-deb, the Arch package makepkg, and the rpm
# (Fedora, openSUSE) rpmbuild, which Debian and Ubuntu have in their "rpm" package.
#
# The dependency lists name libraries the app only loads when it opens a window, so ldd
# doesn't show them: Wayland's on Wayland, and the X11 ones (Xcursor, Xi, xkbcommon-x11)
# on X11, where the app can't start without them. curl fetches the update check, and
# Ubuntu's desktop doesn't come with it.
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
    install -d "$1/usr/lib/tailclip"
    sed "s/@VERSION@/$version/" "$here/install-update.sh" >"$1/usr/lib/tailclip/install-update"
    chmod 755 "$1/usr/lib/tailclip/install-update"
    install -Dm644 "$here/tailclip.policy" "$1/usr/share/polkit-1/actions/io.github.brunoalumn.tailclip.policy"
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
Depends: ca-certificates, curl, libc6 (>= 2.35), libfontconfig1, libxkbcommon0, libwayland-client0, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon-x11-0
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
    # xz: a tenth smaller than Ubuntu's zstd, and every Debian and Ubuntu reads it.
    dpkg-deb --root-owner-group -Zxz -z6 --build "$work/pkg" "$out" >/dev/null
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
depends=('curl' 'fontconfig' 'libxkbcommon' 'wayland' 'libx11' 'libxcb' 'libxcursor' 'libxi' 'libxkbcommon-x11')
optdepends=('tailscale: finding your other devices')
install=tailclip.install
options=('!strip' '!debug')
package() { cp -a "$work/files/." "\$pkgdir/"; }
PKG
    # makepkg packs for speed; this takes seconds longer and makes a sixth less to download.
    cat > "$work/makepkg.conf" <<'CONF'
. /etc/makepkg.conf
COMPRESSZST=(zstd -c -T0 -19 -)
CONF
    (cd "$work" && PKGDEST="$root/dist" makepkg --config "$work/makepkg.conf" --nodeps --noconfirm -f >/dev/null)
    mv "$root/dist/tailclip-$version-1-$arch.pkg.tar.zst" "$root/dist/TailClip-$version-linux-$arch.pkg.tar.zst"
    out="$root/dist/TailClip-$version-linux-$arch.pkg.tar.zst"
    ;;
rpm)
    stage "$work/files"
    lib() { echo "Requires: $1()(64bit)"; }
    # What the binary is linked to, glibc's version included, rpmbuild finds by itself.
    # Libraries by file name: Fedora and openSUSE call the packages differently.
    cat > "$work/tailclip.spec" <<SPEC
%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}
%global _binary_payload w6.xzdio
Name: tailclip
Version: $version
Release: 1
Summary: Copy on one device, paste on another, over Tailscale
License: LicenseRef-All-rights-reserved
URL: https://github.com/Bruno-Alumn/TailClip
Requires: curl
$(lib libxkbcommon.so.0)
$(lib libwayland-client.so.0)
$(lib libX11.so.6)
$(lib libX11-xcb.so.1)
$(lib libxcb.so.1)
$(lib libXcursor.so.1)
$(lib libXi.so.6)
$(lib libxkbcommon-x11.so.0)
Recommends: tailscale

%description
TailClip keeps the clipboard in sync across your computers and phone,
directly between your devices over your own Tailscale network.

%install
cp -a "$work/files/." "%{buildroot}/"

%files
/usr/bin/tailclip-app
/usr/share/applications/tailclip.desktop
%dir /usr/lib/tailclip
/usr/lib/tailclip/install-update
/usr/share/polkit-1/actions/io.github.brunoalumn.tailclip.policy
/usr/share/icons/hicolor/*/apps/tailclip.png
%dir /usr/share/licenses/tailclip
%license /usr/share/licenses/tailclip/LICENSE

%post
$(cat "$here/postinst.sh")

%postun
# Only when it is removed: an upgrade runs this too, after the new version's %%post script.
[ "\$1" = 0 ] || exit 0
$(cat "$here/postrm.sh")
SPEC
    rpmbuild -bb --quiet --target "$arch" --define "_topdir $work/rpm" --define "_rpmdir $work/out" "$work/tailclip.spec" >&2
    out="$root/dist/TailClip-$version-linux-$arch.rpm"
    mv "$work/out/$arch/tailclip-$version-1.$arch.rpm" "$out"
    ;;
*) echo "usage: $0 deb|arch|rpm <binary> <version> <arch>" >&2; exit 2 ;;
esac
echo "$out"
