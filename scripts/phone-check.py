#!/usr/bin/env python3
"""Runs the real Android app on an emulator, against `tailclipd` on the same phone: pairs them,
sends clips both ways, and looks at every screen, light and dark, with normal and with the
largest letters, for what a person would notice: text that is hard to read or lies over other
text, buttons too small for a finger or without a name.

    python3 scripts/phone-check.py <app.apk> <tailclipd> [folder for screenshots]

`tailclipd` has to run on the phone: build it for <arch>-unknown-linux-musl, with rust-lld as the linker.
Only ever an emulator, emulator-5554 or $TAILCLIP_EMULATOR, with an image that allows `adb root`
(not one with the Play Store). The app's data on it is deleted.
"""
import base64
import collections
import contextlib
import hashlib
import json
import os
import re
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
import zlib

EMULATOR = os.environ.get("TAILCLIP_EMULATOR", "emulator-5554")
ADB = shutil.which("adb") or os.path.join(os.environ.get("ANDROID_HOME", ""), "platform-tools", "adb")
APP = "io.github.brunoalumn.tailclip"
THERE = "/data/local/tmp/tailclip-check"
PHONE, DESK = "100.64.0.2", "100.64.0.3"
CI = bool(os.environ.get("CI"))

# Stands in for Tailscale: `tailclipd` asks it who is there.
STATUS = json.dumps({"Self": {"UserID": 1, "HostName": "Desk", "TailscaleIPs": [DESK]},
                     "Peer": {"a": {"UserID": 1, "HostName": "Phone", "Online": True, "TailscaleIPs": [PHONE]}}})


NETWORK = f"""
[ -f {THERE}/network.pid ] && kill $(cat {THERE}/network.pid) 2>/dev/null
ip link del tun0 2>/dev/null
ip rule del lookup 88 2>/dev/null
nohup unshare -n sleep 86400 >/dev/null 2>&1 &
echo $! >{THERE}/network.pid
# Until it has its own.
until [ "$(readlink /proc/$!/ns/net)" != "$(readlink /proc/$$/ns/net)" ]; do sleep 0.1; done
set -e
ip link add tun0 type veth peer name desk0
ip link set desk0 netns $!
ip addr add {PHONE}/32 dev tun0
ip link set tun0 up
ip route add {DESK} dev tun0 src {PHONE} table 88
ip rule add to {DESK} lookup 88 prio 5000
echo 'ip link set lo up; ip addr add {DESK}/32 dev desk0; ip link set desk0 up; ip route add {PHONE} dev desk0' >{THERE}/there
nsenter -t $! -n sh {THERE}/there
"""
DESK_RUNS = f"""#!/system/bin/sh
export TAILCLIP_P2P_DIR={THERE}/data TAILCLIP_TAILSCALE={THERE}/tailscale TAILCLIP_NAME=Desk TAILCLIP_DISCOVER_SECS=1
exec nsenter -t $(cat {THERE}/network.pid) -n {THERE}/tailclipd "$@"
"""


class Failed(Exception):
    pass


def until(what, done, seconds=60):  # Enough for a busy computer; only a failure takes that long.
    end = time.time() + seconds
    while True:
        r = done()
        if r:
            return r
        if time.time() > end:
            raise Failed(f"never happened: {what}")
        time.sleep(0.3)


def adb(*args, check=True, timeout=60):
    r = subprocess.run([ADB, "-s", EMULATOR, *args], capture_output=True, timeout=timeout)
    if check and r.returncode:
        raise Failed(f"adb {' '.join(args)[:80]}: {(r.stderr or r.stdout).decode(errors='replace').strip()}")
    return r.stdout


def shell(command, check=True, timeout=60):
    return adb("shell", command, check=check, timeout=timeout).decode(errors="replace").replace("\r\n", "\n").strip()


def png(width, height, rgb_rows):
    chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(b"".join(b"\0" + r for r in rgb_rows), 3)) + chunk(b"IEND", b"")


# Red beside green, with a note to turn it so that red is up: this is how cameras save a photo that was taken upright.
UPRIGHT = base64.b64decode(
    "/9j/4AAQSkZJRgABAgAAAQABAAD/4QAiRXhpZgAATU0AKgAAAAgAAQESAAMAAAABAAYAAAAAAAD/wAARCAAQACADAREAAhEBAxEB/9sAQwADAgIDAgIDAwMDBAMDBAUIBQUEBAUKBwcGCAwKDAwLCg"
    "sLDQ4SEA0OEQ4LCxAWEBETFBUVFQwPFxgWFBgSFBUU/9sAQwEDBAQFBAUJBQUJFA0LDRQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU/8QAHwAAAQUBAQEB"
    "AQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1"
    "hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAA"
    "AAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2"
    "hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwD5/r8kP9CwoA97r86P8LAo"
    "A8Er9FP90woA97r86P8ACwKAP//Z")


class Picture:
    """What is on the screen."""
    def __init__(self):
        for _ in range(5):
            raw = adb("exec-out", "screencap")
            if len(raw) > 8:
                self.width, self.height = struct.unpack("<II", raw[:8])
                size = self.width * self.height * 4
                # adb sometimes hands over only a part, and says nothing.
                if size and len(raw) - size == 16:  # What is in front, from Android 9.
                    self.pixels = memoryview(raw)[16:]
                    return
            time.sleep(0.5)
        raise Failed("no whole picture of the screen")

    def save(self, path):
        row = self.width * 4
        with open(path, "wb") as f:
            f.write(png(self.width, self.height, (self.pixels[y * row:y * row + row] for y in range(self.height))))

    def rows_with(self, rgb, box=None):
        """Where there is this colour, or nearly, from the top (optionally within a bounding box)."""
        left, top, right, bottom = box if box else (0, 0, self.width, self.height)
        left, top = max(0, left), max(0, top)
        right, bottom = min(self.width, right), min(self.height, bottom)
        rows = []
        for y in range(top, bottom):
            seen = set(self.pixels[(y * self.width + left) * 4:(y * self.width + right) * 4].cast("I").tolist())
            if any(sum(abs((c >> s & 255) - v) for s, v in zip((0, 8, 16), rgb)) < 30 for c in seen):
                rows.append(y)
        return rows

    def contrast(self, box):
        """Between the colour there is most of in this box and the one that differs most from it."""
        left, top, right, bottom = box
        seen = collections.Counter()
        for y in range(top, bottom):
            seen.update(self.pixels[(y * self.width + left) * 4:(y * self.width + right) * 4].cast("I").tolist())
        light = {}
        for c in seen:
            r, g, b = (v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in ((c >> s & 255) / 255 for s in (0, 8, 16)))
            light[c] = 0.2126 * r + 0.7152 * g + 0.0722 * b
        behind = light[seen.most_common(1)[0][0]]
        # A stroke has at least a few pixels of its full colour.
        return max((max(light[c], behind) + 0.05) / (min(light[c], behind) + 0.05) for c, n in seen.items() if n >= 4)


class Node:
    def __init__(self, e, parent=None):
        self.parent = parent
        self.text, self.name, self.kind = e.get("text", ""), e.get("content-desc", ""), e.get("class", "").split(".")[-1]
        self.clickable, self.scrolls = (e.get(k) == "true" for k in ("clickable", "scrollable"))
        self.enabled = e.get("enabled") != "false"  # The outermost one doesn't say.
        self.box = tuple(map(int, re.findall(r"-?\d+", e.get("bounds", "[0,0][0,0]"))))
        self.id = e.get("resource-id", "")
        self.of_the_app = e.get("package") == APP
        self.children = [Node(c, self) for c in e.findall("node")]

    def all(self):
        yield self
        for c in self.children:
            yield from c.all()

    def says(self):
        return " ".join(filter(None, (t for n in self.all() for t in (n.text, n.name))))

    def middle(self):
        left, top, right, bottom = self.box
        return (left + right) // 2, (top + bottom) // 2

    def is_disabled(self):
        n = self
        while n:
            if not n.enabled:
                return True
            n = n.parent
        return False

    def cut_off(self):
        """Partly scrolled away: it touches an end of what scrolls."""
        n = self.parent
        while n:
            if n.scrolls:
                return self.box[1] <= n.box[1] or self.box[3] >= n.box[3]
            n = n.parent
        return False


class Check:
    def __init__(self, apk, daemon, shots):
        self.apk, self.daemon_path, self.shots = apk, daemon, shots
        self.bad = 0
        self.dir = tempfile.mkdtemp(prefix="tailclip-phone-check-")
        self.running = None
        self.mode, self.letters = "light", 1.0

    # ------------------------------------------------------------------ the phone

    def screen(self):
        """What is on the screen, as a screen reader would find it."""
        for _ in range(8):
            shell(f"rm -f {THERE}/ui.xml; uiautomator dump {THERE}/ui.xml", check=False)
            xml = adb("exec-out", f"cat {THERE}/ui.xml", check=False)
            if xml.startswith(b"<?xml"):
                top = Node(ET.fromstring(xml))
                wait = next((n for n in top.all() if n.id == "android:id/aerr_wait"), None)
                if not wait:
                    return top
                if "tailclip" in top.says().lower():
                    raise Failed(top.says())
                # Something else of a slow emulator's, from before start() turned such messages off.
                x, y = wait.middle()
                shell(f"input tap {x} {y}")
            time.sleep(0.5)  # Something moves.
        raise Failed("the screen can't be read")

    def find(self, says, clickable=False, exact=True):
        for n in self.screen().all():
            if (says in (n.text, n.name) if exact else says in n.text or says in n.name):
                while clickable and n and not n.clickable:
                    n = n.parent
                if n:
                    return n
        return None

    def shows(self, says, seconds=60, exact=True):
        return until(f"“{says}” is on the screen", lambda: self.find(says, exact=exact), seconds)

    def tap(self, says, long=False, exact=True):
        n = until(f"“{says}” can be tapped", lambda: self.find(says, clickable=True, exact=exact))
        if n.box[3] > self.size[1] * 0.93:  # Where a swipe goes home.
            self.swipe()
            n = until(f"“{says}” can be tapped", lambda: self.find(says, clickable=True, exact=exact))
        x, y = n.middle()
        shell(f"input swipe {x} {y} {x} {y} 900" if long else f"input tap {x} {y}")

    def type(self, text):
        shell("input text " + shlex.quote(text.replace(" ", "%s")))
        until("what was typed is in the field", lambda: any(n.kind == "EditText" and n.text == text for n in self.screen().all()))

    def clear(self):
        """Empties the field that is being typed in."""
        shell("input keyevent 123 " + "67 " * 60)  # To its end, and Backspace.
        until("the field is empty", lambda: any(n.kind == "EditText" and len(n.text) == 0 or n.text in ("Type or paste to send…", "tailclip://join?…") for n in self.screen().all()))

    def swipe(self, up=True):
        x, a, b = self.size[0] // 2, self.size[1] * 8 // 10, self.size[1] * 25 // 100
        # Not so fast that it goes on by itself, past something that would never be seen.
        shell(f"input swipe {x} {a if up else b} {x} {b if up else a} 700")
        time.sleep(0.6)

    def scroll_to(self, says, up=True):
        for _ in range(20):
            if (n := self.find(says)) and not n.cut_off():
                return
            self.swipe(up)
        raise Failed(f"“{says}” is nowhere on this screen")

    def open(self):
        shell(f"am start -W -n {APP}/.MainActivity")

    def looks(self, mode, letters):
        shell(f"cmd uimode night {'yes' if mode == 'dark' else 'no'}; settings put system font_scale {letters}")
        self.mode, self.letters = mode, letters
        time.sleep(1.5)

    # ------------------------------------------------------------------ the other device

    def put(self, name, content):
        here = os.path.join(self.dir, "file")
        with open(here, "wb") as f:
            f.write(content if isinstance(content, bytes) else content.encode())
        adb("push", here, f"{THERE}/{name}")

    def desk(self, *args):
        return shell(f"cd {THERE} && ./desk " + " ".join(map(shlex.quote, args)))

    def start_desk(self):
        self.running = subprocess.Popen([ADB, "-s", EMULATOR, "shell", f"cd {THERE} && exec ./desk run >>desk.log 2>&1"], stdin=subprocess.DEVNULL)
        until("the other device runs", lambda: "listening on " + DESK in shell(f"tail -n 5 {THERE}/desk.log", check=False))

    def stop_desk(self):
        shell("pkill -x tailclipd", check=False)
        if self.running:
            self.running.wait(10)

    def desk_has(self, what):
        until(f"the other device has {what}", lambda: what in shell(f"cat {THERE}/desk.log"))

    # ------------------------------------------------------------------ what is wrong

    def say(self, what):
        self.bad += 1
        print(f"{'::error::' if CI else ''}phone-check: {what}", flush=True)

    def look(self, name, but_not=None):
        """Reports what is wrong here. Returns what is where, and does nothing else if that is `but_not`."""
        time.sleep(0.4)
        root = until(f"the app shows {name}", lambda: (r := self.screen()) and any(n.of_the_app and n.text.strip() for n in r.all()) and r)
        picture = Picture()
        here = [(n.text, n.box) for n in root.all() if n.of_the_app]
        if here == but_not:
            return here
        where = f"{name}, {self.mode}" + (", large letters" if self.letters > 1 else "")
        if self.shots:
            picture.save(os.path.join(self.shots, f"phone {where}.png"))
        finger = 48 * self.dots
        texts = []
        for n in root.all():
            left, top, right, bottom = n.box
            if not n.of_the_app or right <= left or bottom <= top:
                continue
            says = n.says().strip()
            called = f"“{says[:40]}”" if says else n.kind
            # What is outside the screen isn't in the box any more.
            if n.text.strip() and (left <= 0 or right >= picture.width):
                self.say(f"{where}: {called} goes on beyond the edge of the screen")
            if n.clickable and not says and not n.cut_off():
                self.say(f"{where}: a {n.kind} at {n.box} has no name for a screen reader")
            if n.clickable and not n.cut_off() and min(right - left, bottom - top) < finger - 1:
                self.say(f"{where}: {called} is {(right - left) / self.dots:.0f} × {(bottom - top) / self.dots:.0f} dp, too small for a finger")
            if n.text.strip() and not n.cut_off():
                texts.append(n)
                if not n.is_disabled() and (contrast := picture.contrast((left, max(top, 0), right, min(bottom, picture.height)))) < 4.5:
                    self.say(f"{where}: {called} has a contrast of {contrast:.2f}")
        for i, a in enumerate(texts):
            for b in texts[i + 1:]:
                if a not in b.all() and b not in a.all() and min(a.box[2], b.box[2]) - max(a.box[0], b.box[0]) > 2 and min(a.box[3], b.box[3]) - max(a.box[1], b.box[1]) > 2:
                    self.say(f"{where}: “{a.text[:30]}” and “{b.text[:30]}” lie over each other")
        return here

    # ------------------------------------------------------------------ the checks

    def everywhere(self, look):
        for mode, letters in (("dark", 1.0), ("dark", 2.0), ("light", 1.0)):
            self.looks(mode, letters)
            look()

    def pairs(self):
        self.open()
        self.shows("Connect your devices")
        self.everywhere(lambda: self.look("pairing"))
        self.tap("Or paste the invite", exact=False)
        self.type("https://example.com")
        self.tap("Pair")
        self.shows("That isn’t a TailClip pairing code", exact=False)
        self.look("pairing with a wrong link")
        self.clear()
        self.type(self.desk("invite"))
        self.tap("Pair")
        self.shows("1 device")

    def text_arrives(self):
        self.shows("Nothing here yet")
        self.everywhere(lambda: self.look("nothing yet"))
        self.desk("send", "Bring the blue folder on Friday, please.")
        self.shows("Bring the blue folder on Friday, please.")
        # On the clipboard, too: that is where the keyboard's paste comes from.
        self.tap("Type or paste to send…")
        shell("input keyevent 279")
        until("it can be pasted", lambda: any(n.kind == "EditText" and "blue folder" in n.text for n in self.screen().all()))
        self.clear()

    def text_leaves(self):
        self.type("from the phone")
        self.tap("Send")
        self.desk_has('newest is now "from the phone"')
        self.shows("Sent to your devices")

    def share_leaves(self):
        shell(f"am start -W -a android.intent.action.SEND -t text/plain --es android.intent.extra.TEXT 'shared from an app' -n {APP}/.ShareActivity")
        self.desk_has('newest is now "shared from an app"')
        self.open()

    def files_arrive(self):
        """A picture and a file with a long name, whole, in the folder that other apps can open."""
        rows = [bytes((60 + x // 2, 130, 90 + y // 2, 255)[c] for x in range(240) for c in range(4)) for y in range(240)]
        files = {"holiday & sea.png": png(240, 240, rows), "upright.jpg": UPRIGHT, "The quarterly numbers, final version with comments from everyone (2).pdf": os.urandom(300_000)}
        for name, content in files.items():
            self.put(name, content)
            self.desk("send-file", f"{THERE}/{name}")
            saved = f"/sdcard/Download/TailClip/{name}"
            until(f"{name} is whole in Downloads", lambda: shell(f"sha256sum {shlex.quote(saved)}", check=False).startswith(hashlib.sha256(content).hexdigest()))

        shell("input keyevent 111")  # Close the keyboard if it stayed open from typing.
        self.scroll_to("upright.jpg")

        def upright():
            row = self.find("upright.jpg", clickable=True)
            if not row:
                return False
            picture = Picture()
            red, green = (picture.rows_with(rgb, row.box) for rgb in ((220, 20, 20), (20, 200, 20)))
            return red and green and max(red) < min(green)
        until("the photo that was taken upright is shown upright", upright)
        self.scroll_to("Type or paste to send…", up=False)

    def comes_back(self):
        """The other device goes away, copies something meanwhile, and turns up again."""
        self.stop_desk()
        self.tap("Type or paste to send…")
        self.type("while you were away")
        self.tap("Send")
        self.shows("None of your devices answered", exact=False)
        shell("input keyevent 111")
        self.shows("No devices online")
        self.look("nobody online")
        self.tap("Settings")
        self.shows("This phone")
        self.scroll_to("Remove Desk")
        self.look("settings, nobody online")
        self.scroll_to("This phone", up=False)
        self.tap("Back")
        self.start_desk()
        self.desk_has('"while you were away"')
        self.shows("1 device")

    def every_screen(self):
        self.tap("Show settings")
        self.shows("This phone")
        self.tap("Back")
        def arrives(text):
            self.desk("send", text)
            self.shows(text.strip()[:40], exact=False)
        for text in ("https://example.com/a/rather/long/path/to/a/page?with=a&query=that-goes-on-and-on", "Something private", "A text that stays", "Gate B22, 14:35"):
            arrives(text)
        self.tap("A text that stays", long=True)
        self.shows("Remove from the list")
        self.look("the menu of a clip")
        self.tap("Pin")
        self.shows("Unpin")
        self.tap("Something private", long=True)
        self.tap("Remove from the list")
        until("the clip is off the list", lambda: not self.find("Something private"))
        self.shows("A text that stays")
        arrives("A longer text that is cut off somewhere sensible. " * 20)
        time.sleep(4)  # The message goes away.
        self.everywhere(self.home_and_settings)

    def home_and_settings(self):
        self.look("clips")
        self.swipe()
        self.look("clips, further down")
        self.swipe(up=False)
        self.swipe(up=False)
        self.tap("Settings")
        self.shows("This phone")
        before = None
        for part in range(1, 20):
            now = self.look(f"settings {part}", but_not=before)
            if now == before:
                break
            before = now
            self.swipe()
        else:
            raise Failed("Settings never ends")
        self.scroll_to("Leave", up=False)
        self.tap("Leave")
        self.shows("Leave your TailClip group?")
        self.look("leaving")
        self.tap("Cancel")
        self.shows("Back")  # The question is gone, and won't take the key.
        shell("input keyevent 4")
        self.shows("Latest")

    def is_ours(self):
        """Nothing is changed on any other device."""
        if not EMULATOR.startswith("emulator-"):
            sys.exit(f"phone-check: {EMULATOR} is not an emulator")
        adb("root", check=False)
        # Its connection ends for a moment then.
        try:
            until("adb runs as root", lambda: adb("shell", "id -u", check=False).strip() == b"0")
        except Failed:
            sys.exit("phone-check: this emulator's image doesn't allow `adb root`")

    def start(self):
        self.stop_desk()
        shell(f"[ -f {THERE}/network.pid ] && kill $(cat {THERE}/network.pid)", check=False)
        shell(f"rm -rf {THERE}; mkdir -p {THERE}")
        # The app takes the address of an interface with "tun" in front, and only calls where it
        # would call from there. So the other device gets a network of its own, at the end of a cable.
        self.put("network", NETWORK)
        shell(f"sh {THERE}/network")
        # A freshly started emulator is slow, and would say so on top of the app. Android reads this
        # setting when its configuration changes, as it does in the next line.
        shell("settings put global hide_error_dialogs 1")
        shell("cmd overlay enable com.android.internal.systemui.navbar.gestural")
        self.put("tailscale", f"#!/system/bin/sh\necho {shlex.quote(STATUS)}\n")
        self.put("desk", DESK_RUNS)
        adb("push", self.daemon_path, f"{THERE}/tailclipd")
        shell(f"cd {THERE} && chmod 755 tailclipd tailscale desk && ./desk init >/dev/null")
        for what in ("window_animation_scale", "transition_animation_scale", "animator_duration_scale"):
            shell(f"settings put global {what} 0")
        adb("uninstall", APP, check=False)
        shell("rm -rf /sdcard/Download/TailClip")
        adb("install", "-g", self.apk, timeout=180)
        shell(f"dumpsys deviceidle whitelist +{APP}; logcat -b all -c")
        self.dots = int(re.findall(r"\d+", shell("wm density"))[-1]) / 160
        self.size = tuple(map(int, re.findall(r"\d+", shell("wm size"))[-2:]))
        self.start_desk()

    def run(self):
        self.is_ours()
        if self.shots:
            os.makedirs(self.shots, exist_ok=True)
        try:
            self.start()
            checks = (self.pairs, self.text_arrives, self.text_leaves, self.share_leaves, self.files_arrive, self.comes_back, self.every_screen)
            for check in checks:
                print(f"== {check.__name__.replace('_', ' ')}", flush=True)
                began = time.time()
                check()
                print(f"   {time.time() - began:.1f} s", flush=True)
        except (Failed, subprocess.SubprocessError) as e:
            self.say(str(e))
            with contextlib.suppress(Exception):
                if self.shots:
                    Picture().save(os.path.join(self.shots, "failed.png"))
            with contextlib.suppress(Exception):
                print("\n".join(n.text for n in self.screen().all() if n.text))
            with contextlib.suppress(Exception):
                print(shell(f"tail -n 30 {THERE}/desk.log; logcat -d -t 60 | grep -i tailclip", check=False))
        finally:
            with contextlib.suppress(Exception):
                crash = shell("logcat -d -b crash")
                if APP in crash:
                    self.say(f"the app crashed: {crash[:3000]}")
            with contextlib.suppress(Exception):
                stuck = [line for line in shell("logcat -d -b events -s am_anr").splitlines() if APP in line]
                if stuck:
                    self.say(f"the app stopped answering: {stuck[0][:500]}")
            with contextlib.suppress(Exception):
                self.looks("light", 1.0)
                self.stop_desk()
                shell(f"kill $(cat {THERE}/network.pid); ip rule del lookup 88; rm -rf {THERE}")
            shutil.rmtree(self.dir, ignore_errors=True)
        print("phone-check: " + (f"{self.bad} wrong" if self.bad else "all ok"))
        return self.bad


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    sys.exit(1 if Check(sys.argv[1], sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else None).run() else 0)
