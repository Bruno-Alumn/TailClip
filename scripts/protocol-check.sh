#!/bin/sh
# Runs TailClip's three engines against each other: the Mac's (Swift) and Android's
# (Kotlin) each sync text, files and a missed clip with the Rust one (tailclipd).
# Everything stays on 127.0.0.1 with a throwaway group; Tailscale and an installed
# TailClip aren't touched. Without Xcode or the Android SDK, that engine is skipped.
set -eu
cd "$(dirname "$0")/.."

tmp=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null; rm -rf "$tmp"' EXIT INT TERM

# TAILCLIP_CHECK_DAEMON names a tailclipd to check against instead of building this tree's.
if [ -n "${TAILCLIP_CHECK_DAEMON:-}" ]; then
    daemon=$TAILCLIP_CHECK_DAEMON
else
    (cd core && cargo build --quiet --locked)
    daemon=${CARGO_TARGET_DIR:-core/target}/debug/tailclipd
fi
export TAILCLIP_CHECK_PEER=127.0.0.1:8788

# Starts a fresh daemon in a group of its own. No Tailscale, so it finds nobody else;
# it looks for peers it knows every second instead of every 30.
start() {
    [ -z "$pid" ] || { kill "$pid"; wait "$pid" 2>/dev/null || true; }
    if curl -s -o /dev/null --max-time 2 "http://$TAILCLIP_CHECK_PEER/v1/hello"; then
        echo "protocol-check: something already listens on $TAILCLIP_CHECK_PEER" >&2
        exit 1
    fi
    export TAILCLIP_P2P_DIR="$tmp/$1" TAILCLIP_TAILSCALE=false TAILCLIP_NAME=Rust TAILCLIP_DISCOVER_SECS=1
    "$daemon" init >/dev/null
    TAILCLIP_CHECK_KEY=$(cat "$TAILCLIP_P2P_DIR/group.key")
    export TAILCLIP_CHECK_KEY
    "$daemon" run 2>"$tmp/$1.log" &
    pid=$!
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        curl -s -o /dev/null "http://$TAILCLIP_CHECK_PEER/v1/hello" && return
        sleep 0.5
    done
    cat "$tmp/$1.log" >&2
    exit 1
}

checked=0
run() {
    echo "== $1 and Rust"
    if ! (cd "$2" && shift 2 && "$@") >"$tmp/out" 2>&1; then
        tail -n 40 "$tmp/out" >&2
        echo "-- tailclipd:" >&2
        tail -n 40 "$tmp"/*.log >&2
        exit 1
    fi
    # A test that doesn't get the daemon's address skips itself and passes. The daemon
    # lists the devices it met, indented: one has to be there.
    if ! "$daemon" status 2>/dev/null | grep '^  ' >/dev/null; then
        echo "protocol-check: the $1 test passed without talking to tailclipd" >&2
        tail -n 40 "$tmp/out" >&2
        exit 1
    fi
    echo "   ok"
    checked=$((checked + 1))
}

if [ "$(uname)" = Darwin ] && command -v swift >/dev/null; then
    start swift
    run Swift macos swift test --filter PeerCheckTests
fi
if [ -n "${ANDROID_HOME:-}" ] || [ -f android/local.properties ]; then
    start kotlin
    run Kotlin android ./gradlew --quiet testDebugUnitTest --rerun --tests '*PeerCheckTest'
fi
[ "$checked" -gt 0 ] || { echo "protocol-check: needs Xcode or the Android SDK" >&2; exit 1; }
