#!/bin/sh
# Single-instance launcher for the standalone Wayland agent (only needed when the Rust hub's
# built-in agent is not running on this machine, e.g. a second Linux desktop).
set -eu
LOCK="${XDG_RUNTIME_DIR:-/tmp}/tailclip-linux-agent.lock"
exec flock -n "$LOCK" python3 "$(dirname "$0")/linux_agent.py"
