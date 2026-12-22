#!/bin/sh
# Checks that every place carrying TailClip's version agrees: VERSION, the hub's
# Cargo.toml and Cargo.lock, both self-updating agents and CHANGELOG.md.
# With an argument (a release tag without the "v"), also checks it matches.
set -eu
cd "$(dirname "$0")/.."

v=$(cat VERSION)
cargo=$(sed -n 's/^version = "\(.*\)"/\1/p' hub-rust/Cargo.toml | head -n1)
lock=$(grep -A1 '^name = "tailclip-rs"$' hub-rust/Cargo.lock | sed -n 's/^version = "\(.*\)"/\1/p')
mac=$(sed -n 's/^VERSION = "\(.*\)"/\1/p' clients/macos_agent.py)
win=$(sed -n 's/^\$AgentVersion = "\(.*\)"/\1/p' clients/windows_agent.ps1 | tr -d '\r')
want=${1:-$v}

bad=0
for pair in "VERSION:$v" "hub-rust/Cargo.toml:$cargo" "hub-rust/Cargo.lock:$lock" \
            "clients/macos_agent.py:$mac" "clients/windows_agent.ps1:$win"; do
  if [ "${pair#*:}" != "$want" ]; then
    echo "::error::${pair%%:*} says '${pair#*:}', expected '$want'"; bad=1
  fi
done
if ! grep -q "^## \[$want\]" CHANGELOG.md; then
  echo "::error::CHANGELOG.md has no '## [$want]' section"; bad=1
# The section becomes the release notes, and hubs show its bullet points with the update.
elif ! awk -v head="## [$want]" 'index($0, head) == 1 { on = 1; next } /^## \[/ { if (on) exit } on' CHANGELOG.md | grep '^- ' >/dev/null; then
  echo "::error::CHANGELOG.md's '## [$want]' section has no bullet points"; bad=1
fi
[ "$bad" = 0 ] && echo "All versions are $want."
exit $bad
