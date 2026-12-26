#!/bin/sh
# Builds the TailClip hub from source and installs it for the current user on Linux:
#   ~/.local/bin/tailclip-rs              the hub, with the web app, agents and the
#                                         built-in Wayland agent compiled in
#   ~/.local/bin/tailclip                 the CLI (status, pair, send, open, update)
#   ~/.config/systemd/user/tailclip-hub.service
# Run it again after pulling changes to update in place. Without Rust, download a
# release binary instead and run `tailclip-rs --install` (see README, Install).
set -eu
cd "$(dirname "$0")/.."

command -v cargo >/dev/null 2>&1 || { echo "install-hub: needs Rust; see https://rustup.rs, or install a release binary" >&2; exit 1; }

cargo build --release --locked --manifest-path hub-rust/Cargo.toml
target="${CARGO_TARGET_DIR:-hub-rust/target}/release/tailclip-rs"
exec "$target" --install
