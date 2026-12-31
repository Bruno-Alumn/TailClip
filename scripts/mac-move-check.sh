#!/bin/sh
# Opens a built TailClip from a disk image and checks that it goes on from Applications:
#   scripts/mac-move-check.sh <TailClip, the built program>
# Only for CI: it replaces the TailClip in /Applications.
set -eu
[ "${CI:-}" = true ] || { echo "only for CI: this replaces the TailClip in /Applications"; exit 1; }
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
app=$work/image/TailClip.app
installed=/Applications/TailClip.app/Contents/MacOS/TailClip

# It takes about a minute. After five, this says what it waits for: CI drops the log of a job that hangs.
(
    sleep 300
    echo "still not done after 5 minutes:"
    ps -axo pid,ppid,etime,stat,command | grep -E "[T]ailClip|[h]diutil|[d]iskimages|[c]odesign" || true
    for p in $(pgrep -x TailClip) $(pgrep -x hdiutil) $(pgrep -x codesign); do
        sample "$p" 1 -mayDie 2>/dev/null | awk '/Thread_/ { n++ } n == 1' | sed 's/^[ +!:|]*//' | tail -45
    done
    pkill -9 -x hdiutil; pkill -9 -x TailClip; kill -9 $$
) &
watch=$!
trap 'pkill -P "$watch" 2>/dev/null; kill "$watch" 2>/dev/null || true' EXIT

image() {  # makes and opens one with this version
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp "$1" "$app/Contents/MacOS/TailClip"
    cp "$root/macos/Resources/Info.plist" "$app/Contents/"
    cp "$root"/macos/Resources/AppIcon.icns "$root"/macos/Resources/MenuIconTemplate*.png "$app/Contents/Resources/"
    /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $2" "$app/Contents/Info.plist"
    codesign --force --sign - "$app"
    echo "TailClip $2: makes and opens its disk image"
    hdiutil create -quiet -volname TailClip -srcfolder "$work/image" -ov "$work/$2.dmg"
    hdiutil attach -quiet -nobrowse -readonly "$work/$2.dmg"
    ran=$(pgrep -f "$installed" || true)
    echo "TailClip $2: moves"
    /Volumes/TailClip/TailClip.app/Contents/MacOS/TailClip --move || {
        echo "TailClip $2 couldn't move"
        # What the one that is in the way is doing.
        for p in $ran; do
            ps -o pid,etime,command -p "$p"
            # Its main thread, the end of it: what it waits for.
            sample "$p" 1 -mayDie 2>/dev/null | awk '/Thread_/ { n++ } n == 1' | sed 's/^[ +!:|]*//' | tail -45
            sleep 10; ps -o pid,etime,stat -p "$p" || echo "it has quit by now"
        done
        exit 1
    }
    hdiutil detach -quiet /Volumes/TailClip || hdiutil detach -quiet /Volumes/TailClip -force
}

runs() {  # waits until the one in Applications runs, in this version, and only once
    for _ in $(seq 60); do
        now=$(pgrep -f "$installed" || true)
        if [ -n "$now" ] && [ "$now" != "$ran" ]; then
            there=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" /Applications/TailClip.app/Contents/Info.plist)
            [ "$there" = "$1" ] && [ "$(echo "$now" | wc -l)" -eq 1 ] && { echo "TailClip $1 runs from Applications"; return; }
        fi
        sleep 0.5
    done
    echo "TailClip $1 doesn't run from Applications"; pgrep -fl TailClip || true; ls -la /Applications/TailClip.app/Contents || true
    exit 1
}

rm -rf /Applications/TailClip.app
image "$1" 1.0.0; runs 1.0.0   # moved
image "$1" 1.1.0; runs 1.1.0   # replaces the one that is there and runs
pkill -f "$installed"; sleep 1
image "$1" 1.0.0; runs 1.1.0   # a newer one is there: opened, not replaced
pkill -f "$installed"
rm -rf "$work" /Applications/TailClip.app
