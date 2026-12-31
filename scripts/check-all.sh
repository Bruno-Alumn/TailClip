#!/bin/sh
# Runs every check this computer can, side by side, and says what failed. On a Mac: the hub,
# the engine, the Mac app, the Android app, the three engines against each other, the Windows
# code as far as it type-checks, versions, scripts and secrets. A tool that isn't installed is
# named as skipped. What needs Windows or Linux itself runs in CI (scripts/app-check.py).
set -u
cd "$(dirname "$0")/.." || exit 1

# A `cc` earlier in the PATH that isn't a compiler breaks every Rust build.
if [ "$(uname)" = Darwin ]; then
    export CC=/usr/bin/cc CXX=/usr/bin/c++
    export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=/usr/bin/cc CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER=/usr/bin/cc
    [ -n "${JAVA_HOME:-}" ] || for j in /opt/homebrew/opt/openjdk@21 "/Applications/Android Studio.app/Contents/jbr/Contents/Home"; do
        [ -x "$j/bin/java" ] && export JAVA_HOME="$j" && break
    done
    [ -n "${ANDROID_HOME:-}" ] || [ ! -d "$HOME/Library/Android/sdk" ] || export ANDROID_HOME="$HOME/Library/Android/sdk"
fi
[ -d "$HOME/.cargo/bin" ] && PATH="$HOME/.cargo/bin:$PATH"

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
trap 'kill 0' INT TERM

has() { command -v "$1" >/dev/null 2>&1; }
# check <name> <command>: runs it in the background, with its output kept for a failure.
check() {
    (
        begin=$(date +%s)
        if sh -ec "$2" >"$logs/$1.log" 2>&1; then r=ok; else r=FAILED; fi
        echo "$r" >"$logs/$1.result"
        printf '%-10s %-24s %4s s\n' "$r" "$1" "$(($(date +%s) - begin))"
    ) &
}
skip() { printf '%-10s %-24s %s\n' skipped "$1" "$2"; }

check versions 'scripts/check-version.sh'
check whitespace 'git diff --check "$(git merge-base HEAD origin/main 2>/dev/null || echo HEAD)"'
check scripts 'python3 -c "
import ast
for f in (\"hub-python/server.py\", \"clients/linux_agent.py\", \"clients/macos_agent.py\", \"cli/tailclip\", \"scripts/app-check.py\", \"scripts/agents-check.py\"): ast.parse(open(f).read(), f)"
    for f in deploy/*.sh clients/*.sh scripts/*.sh packaging/linux/*.sh .githooks/*; do sh -n "$f"; done'
check installers 'scripts/installer-check.sh'
check agents 'PYTHONDONTWRITEBYTECODE=1 scripts/agents-check.py'
if has shellcheck; then check shellcheck 'shellcheck -S warning scripts/*.sh packaging/linux/*.sh'; else skip shellcheck "not installed"; fi
if has gitleaks; then check secrets 'gitleaks git --config .gitleaks.toml --redact --log-opts="origin/main..HEAD"'; else skip secrets "gitleaks isn't installed"; fi
if has cargo; then
    if has node && { [ -n "${CHROME:-}" ] || [ -x "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" ]; }; then
        check hub '(cd hub-rust && cargo test --locked && cargo build --locked) && node scripts/web-check.mjs hub-rust/target/debug/tailclip-rs'
    else
        check hub 'cd hub-rust && cargo test --locked'
        skip web "needs Node and Chrome"
    fi
    # One after another: they share a target folder and would only wait for each other.
    check engine 'cd core && cargo test --locked && cargo clippy --locked --all-targets -- -D warnings'
    if rustup target list --installed 2>/dev/null | grep -q x86_64-pc-windows-msvc; then
        # The app and the engine it uses, with their tests; only compiled, since nothing here can run them.
        check windows-types 'export CARGO_TARGET_DIR=$PWD/desktop/target/windows
            for d in core desktop; do (cd $d && cargo clippy --locked --all-targets --target x86_64-pc-windows-msvc -- -D warnings) || exit 1; done'
    else
        skip windows-types "rustup target add x86_64-pc-windows-msvc"
    fi
else
    skip rust "cargo isn't installed"
fi
if [ "$(uname)" = Darwin ] && has swift; then
    # Each in a build folder of its own, or one would wait for the other.
    check mac 'cd macos && swift test'
    check mac-release 'cd macos && swift build -c release --scratch-path .build/release-check'
else
    skip mac "needs a Mac with Xcode"
fi
if [ -n "${ANDROID_HOME:-}" ] || [ -f android/local.properties ]; then
    check android 'cd android && ./gradlew --quiet assembleRelease testDebugUnitTest'
else
    skip android "needs the Android SDK"
fi
wait
# Alone: it uses the same build folders as the checks above, and a port of its own.
check sync 'scripts/protocol-check.sh'
wait

bad=0
for r in "$logs"/*.result; do
    [ "$(cat "$r")" = ok ] && continue
    bad=1
    name=$(basename "$r" .result)
    echo "-- $name"
    # Which test failed can be far above the end.
    grep -E 'error:|FAILED|panicked at' "$logs/$name.log" | head -n 20
    tail -n 40 "$logs/$name.log"
done
[ "$bad" = 0 ] && echo "Every check passed."
exit "$bad"
