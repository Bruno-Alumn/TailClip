#!/usr/bin/env python3
"""TailClip macOS automatic clipboard & Finder file sync daemon.

Uses built-in macOS python3 + JXA (AppKit.NSPasteboard) — zero third-party packages.
Syncs Text, PNG/TIFF Images, and real Finder Files bidirectionally over Tailscale.
"""
from pathlib import Path
from urllib.parse import quote
import base64
import hashlib
import json
import mimetypes
import os
import socket
import subprocess
import sys
import threading
import time
import urllib.request

CONFIG_DIR = Path.home() / ".config" / "tailclip"
DOWNLOADS_DIR = Path.home() / "Downloads" / "TailClip"
CFG_FILE = CONFIG_DIR / "config.json"
DEVICE = socket.gethostname().removesuffix(".local")
PLATFORM = "macos"
MAX_AUTO_FILE_BYTES = 150 * 1024 * 1024

JXA_READ = r"""
ObjC.import('AppKit');
ObjC.import('Foundation');
var pb = $.NSPasteboard.generalPasteboard;
var cc = pb.changeCount;
var out = { changeCount: cc, kind: "none" };
var urls = pb.readObjectsForClassesOptions($([$.NSURL]), $({ NSPasteboardURLReadingFileURLsOnlyKey: true }));
if (urls && urls.count > 0) {
  var paths = [];
  for (var i = 0; i < Math.min(urls.count, 5); i++) {
    paths.push(ObjC.unwrap(urls.objectAtIndex(i).path));
  }
  out.kind = "files";
  out.paths = paths;
} else {
  var png = pb.dataForType($.NSPasteboardTypePNG);
  if (!png || png.isNil()) {
    var tiff = pb.dataForType($.NSPasteboardTypeTIFF);
    if (tiff && !tiff.isNil()) {
      var rep = $.NSBitmapImageRep.imageRepWithData(tiff);
      if (rep && !rep.isNil()) {
        png = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}));
      }
    }
  }
  if (png && !png.isNil()) {
    out.kind = "image";
    out.b64 = ObjC.unwrap(png.base64EncodedStringWithOptions(0));
  } else {
    var str = pb.stringForType($.NSPasteboardTypeString);
    if (str && !str.isNil()) {
      out.kind = "text";
      out.text = ObjC.unwrap(str);
    }
  }
}
JSON.stringify(out);
"""

JXA_CHANGE_COUNT = "ObjC.import('AppKit'); String($.NSPasteboard.generalPasteboard.changeCount);"

JXA_SET_FILE = r"""
ObjC.import('AppKit');
ObjC.import('Foundation');
function run(argv) {
  var pb = $.NSPasteboard.generalPasteboard;
  pb.clearContents;
  var url = $.NSURL.fileURLWithPath(argv[0]);
  pb.writeObjects($([url]));
  return String(pb.changeCount);
}
"""

JXA_SET_IMAGE = r"""
ObjC.import('AppKit');
ObjC.import('Foundation');
function run(argv) {
  var pb = $.NSPasteboard.generalPasteboard;
  pb.clearContents;
  var data = $.NSData.dataWithContentsOfFile(argv[0]);
  pb.setDataForType(data, $.NSPasteboardTypePNG);
  return String(pb.changeCount);
}
"""

state_lock = threading.Lock()
last_sha = ""
last_change_count = -1


def load_cfg() -> tuple[str, str]:
    d = json.loads(CFG_FILE.read_text())
    return d["url"].rstrip("/"), d["token"].strip()


def osascript_jxa(script: str, *args) -> str:
    r = subprocess.run(["osascript", "-l", "JavaScript", "-e", script, *args],
                       capture_output=True, text=True, timeout=10)
    return r.stdout.strip()


NOTIFY_SCRIPT = [
    "-e", "on run argv",
    "-e", "display notification (item 2 of argv) with title (item 1 of argv)",
    "-e", "end run",
]


def notify(title: str, body: str):
    # Title/body carry peer-controlled text (device names), so they are passed as
    # argv data and never spliced into AppleScript source.
    subprocess.Popen(["osascript", *NOTIFY_SCRIPT, title, body],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def push_text(hub: str, token: str, text: str):
    body = json.dumps({"text": text, "device": DEVICE, "platform": PLATFORM}).encode("utf-8")
    req = urllib.request.Request(
        f"{hub}/api/clip", data=body, method="POST",
        headers={"Content-Type": "application/json", "X-TailClip-Token": token,
                 "X-TailClip-Device": DEVICE, "X-TailClip-Platform": PLATFORM},
    )
    with urllib.request.urlopen(req, timeout=15) as r:
        r.read()


def push_binary(hub: str, token: str, data: bytes, filename: str, mime: str, kind: str):
    req = urllib.request.Request(
        f"{hub}/api/clip", data=data, method="POST",
        headers={"Content-Type": mime or "application/octet-stream", "X-TailClip-Token": token,
                 "X-TailClip-Device": DEVICE, "X-TailClip-Platform": PLATFORM,
                 "X-TailClip-Filename": quote(filename), "X-TailClip-Kind": kind},
    )
    with urllib.request.urlopen(req, timeout=120) as r:
        r.read()


def apply_remote(hub: str, token: str, item: dict):
    global last_sha, last_change_count
    if not item or item.get("device") == DEVICE:
        return
    sha = item.get("sha256", "")
    with state_lock:
        if sha and sha == last_sha:
            return
        last_sha = sha

    kind = item.get("kind")
    src = item.get("device", "Other device")

    if kind == "text":
        text = item.get("text", "")
        if text:
            p = subprocess.Popen(["pbcopy"], stdin=subprocess.PIPE)
            p.communicate(text.encode("utf-8"))
            with state_lock:
                try:
                    last_change_count = int(osascript_jxa(JXA_CHANGE_COUNT))
                except Exception:
                    pass
        return

    item_id = item.get("id")
    fname = item.get("filename") or f"clip-{item_id}.bin"
    req = urllib.request.Request(f"{hub}/api/files/{quote(item_id)}", headers={"X-TailClip-Token": token})
    DOWNLOADS_DIR.mkdir(parents=True, exist_ok=True)
    dest = DOWNLOADS_DIR / fname
    with urllib.request.urlopen(req, timeout=120) as r:
        data = r.read()
    dest.write_bytes(data)

    if kind == "image" and (item.get("mime") == "image/png" or fname.lower().endswith(".png")):
        cc = osascript_jxa(JXA_SET_IMAGE, str(dest))
        notify("TailClip · Image Ready", f"From {src} — press Cmd+V ({fname})")
    else:
        cc = osascript_jxa(JXA_SET_FILE, str(dest))
        notify("TailClip · File Ready", f"{fname} from {src} — press Cmd+V in Finder")
    with state_lock:
        try:
            last_change_count = int(cc)
        except Exception:
            pass


def sse_loop(hub: str, token: str):
    backoff = 1.0
    while True:
        try:
            url = f"{hub}/api/events?device={quote(DEVICE)}&platform={quote(PLATFORM)}"
            req = urllib.request.Request(url, headers={"X-TailClip-Token": token})
            with urllib.request.urlopen(req, timeout=60) as resp:
                backoff = 1.0
                ev = ""
                for raw in resp:
                    line = raw.decode("utf-8", "ignore").rstrip("\r\n")
                    if not line:
                        ev = ""
                        continue
                    if line.startswith(":"):
                        continue
                    if line.startswith("event:"):
                        ev = line[6:].strip()
                    elif line.startswith("data:") and ev == "clip":
                        try:
                            apply_remote(hub, token, json.loads(line[5:].strip()))
                        except Exception as e:
                            print(f"[TailClip-Mac] apply err: {e}", file=sys.stderr, flush=True)
        except Exception as e:
            print(f"[TailClip-Mac] SSE reconnect in {backoff:.0f}s: {e}", file=sys.stderr, flush=True)
            time.sleep(backoff)
            backoff = min(backoff * 1.8, 15.0)


def poll_loop(hub: str, token: str):
    global last_change_count, last_sha
    while True:
        try:
            cc_str = osascript_jxa(JXA_CHANGE_COUNT)
            cc = int(cc_str) if cc_str else -1
            with state_lock:
                changed = (cc != -1 and cc != last_change_count)
            if changed:
                raw_json = osascript_jxa(JXA_READ)
                data = json.loads(raw_json) if raw_json else {}
                with state_lock:
                    last_change_count = data.get("changeCount", cc)
                kind = data.get("kind")
                if kind == "files":
                    for p_str in data.get("paths", []):
                        p = Path(p_str)
                        if p.is_file() and 0 < p.stat().st_size <= MAX_AUTO_FILE_BYTES:
                            b = p.read_bytes()
                            sha = hashlib.sha256(b).hexdigest()
                            with state_lock:
                                if sha == last_sha:
                                    continue
                                last_sha = sha
                            mime = mimetypes.guess_type(p.name)[0] or "application/octet-stream"
                            push_binary(hub, token, b, p.name, mime, "image" if mime.startswith("image/") else "file")
                elif kind == "image" and data.get("b64"):
                    b = base64.b64decode(data["b64"])
                    if len(b) <= MAX_AUTO_FILE_BYTES:
                        sha = hashlib.sha256(b).hexdigest()
                        with state_lock:
                            if sha != last_sha:
                                last_sha = sha
                                push_binary(hub, token, b, "screenshot.png", "image/png", "image")
                elif kind == "text" and data.get("text"):
                    txt = data["text"]
                    sha = hashlib.sha256(txt.encode("utf-8")).hexdigest()
                    with state_lock:
                        if sha != last_sha:
                            last_sha = sha
                            push_text(hub, token, txt)
        except Exception as e:
            print(f"[TailClip-Mac] poll err: {e}", file=sys.stderr, flush=True)
        time.sleep(0.55)


def main():
    hub, token = load_cfg()
    DOWNLOADS_DIR.mkdir(parents=True, exist_ok=True)
    threading.Thread(target=sse_loop, args=(hub, token), daemon=True).start()
    print(f"[TailClip-Mac] Syncing {DEVICE} <-> {hub}", flush=True)
    poll_loop(hub, token)


if __name__ == "__main__":
    main()
