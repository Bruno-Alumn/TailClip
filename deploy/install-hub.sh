#!/bin/sh
# Builds the TailClip hub and installs it for the current user on a Linux machine:
#   ~/.local/bin/tailclip-rs              the hub (with the built-in Wayland agent)
#   ~/.local/bin/tailclip                 the CLI (status, pair, send, open)
#   ~/.local/share/tailclip/app/          web/ and clients/, served by the hub
#   ~/.config/systemd/user/tailclip-hub.service
# Run it again after pulling changes to update in place.
set -eu
cd "$(dirname "$0")/.."

command -v cargo >/dev/null 2>&1 || { echo "install-hub: needs Rust; see https://rustup.rs" >&2; exit 1; }
command -v tailscale >/dev/null 2>&1 || echo "install-hub: tailscale not found; the hub will listen on 127.0.0.1 only" >&2
command -v wl-paste >/dev/null 2>&1 || echo "install-hub: wl-paste not found; install wl-clipboard (or set TAILCLIP_WL_PASTE/TAILCLIP_WL_COPY in a unit override) for clipboard sync on this machine" >&2

(cd hub-rust && cargo build --release)

bin="$HOME/.local/bin"; app="$HOME/.local/share/tailclip/app"; units="$HOME/.config/systemd/user"
mkdir -p "$bin" "$app" "$units"
install -m 755 hub-rust/target/release/tailclip-rs "$bin/tailclip-rs.new" && mv -f "$bin/tailclip-rs.new" "$bin/tailclip-rs"
install -m 755 cli/tailclip "$bin/tailclip"
rm -rf "$app/web" "$app/clients"
cp -R web clients "$app/"
cp deploy/tailclip-hub.service "$units/"

systemctl --user daemon-reload
systemctl --user enable tailclip-hub.service >/dev/null
systemctl --user restart tailclip-hub.service
echo "TailClip hub installed and running. Next: run 'tailclip pair' for the commands that connect your other devices."
