#!/usr/bin/env python3
"""TailClip Linux (Wayland / Hyprland) automatic clipboard & file sync daemon.

Watches Wayland clipboard changes (text, PNG images, and Finder/file-manager
text/uri-list files) and syncs bidirectionally in real time over Tailscale SSE.
Zero third-party Python packages required.
"""
from pathlib import Path
from email.utils import parsedate_to_datetime
from urllib.parse import quote, unquote, urlparse
import hashlib
import html
import itertools
import json
import mimetypes
import os
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid

CONFIG_DIR = Path(os.environ.get("TAILCLIP_CONFIG_DIR", Path.home() / ".config" / "tailclip"))
DOWNLOADS_DIR = Path(os.environ.get("TAILCLIP_DOWNLOAD_DIR", Path.home() / "Downloads" / "TailClip"))
HUB_URL = os.environ.get("TAILCLIP_URL", "http://127.0.0.1:8787").rstrip("/")
TOKEN_FILE = CONFIG_DIR / "token"
DEVICE = os.environ.get("TAILCLIP_DEVICE", socket.gethostname())
PLATFORM = "linux"
MAX_AUTO_FILE_BYTES = 150 * 1024 * 1024  # 150 MB auto-sync ceiling

WL_PASTE = os.environ.get("TAILCLIP_WL_PASTE") or shutil.which("wl-paste") or "wl-paste"
WL_COPY = os.environ.get("TAILCLIP_WL_COPY") or shutil.which("wl-copy") or "wl-copy"
NOTIFY = os.environ.get("TAILCLIP_NOTIFY") or shutil.which("notify-send")

state_lock = threading.Lock()
last_sha = ""
# When something was copied here last, also what stays here, and what of it has been sent.
copied_at = 0.0
sent = set()
# That couldn't be sent yet: the hub is away.
waiting = False
# Whether the hub is telling what others copy. Without that, it may have something newer.
connected = False
# How often that was tried, and seconds until the second time. Each pause is twice the last.
tries = 0
RETRY_AFTER = 5
# One at a time: what is copied while a large file is on its way has to get there after it.
push_lock = threading.Lock()
suppress_until = 0.0
active_copy_proc = None


def read_token() -> str:
    env_tok = os.environ.get("TAILCLIP_TOKEN", "").strip()
    if env_tok:
        return env_tok
    return TOKEN_FILE.read_text().strip()


def notify(title: str, body: str):
    try:
        if NOTIFY and os.path.exists(NOTIFY):
            # A desktop may read the text as markup, where "&" begins a sign.
            subprocess.Popen([NOTIFY, "-a", "TailClip", "-t", "3500", "--", title, html.escape(body, quote=False)],
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except Exception:
        pass


def wl_list_types() -> list[str]:
    try:
        r = subprocess.run([WL_PASTE, "--list-types"], capture_output=True, text=True, timeout=1.5)
        if r.returncode == 0:
            return [line.strip() for line in r.stdout.splitlines() if line.strip()]
    except Exception:
        pass
    return []


def wl_get(mime: str) -> bytes | None:
    try:
        r = subprocess.run([WL_PASTE, "--no-newline", "--type", mime], capture_output=True, timeout=3.0)
        if r.returncode == 0 and r.stdout:
            return r.stdout
    except Exception:
        pass
    return None


def wl_set(mime: str, data: bytes):
    global active_copy_proc
    # wl-copy stays alive serving the clipboard until replaced; clean up old handle.
    if active_copy_proc is not None and active_copy_proc.poll() is None:
        try:
            active_copy_proc.terminate()
        except Exception:
            pass
    p = subprocess.Popen([WL_COPY, "--type", mime], stdin=subprocess.PIPE,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        p.stdin.write(data)
        p.stdin.close()
    except Exception:
        pass
    active_copy_proc = p


def offer(of: float, sha: str, push):
    """Sends what was copied at `of`, unless something else was copied since, or it is what was
    sent or received last. If the hub can't be reached, it waits: `resend` is called once the hub
    is back, and a few times meanwhile if only the sending fails."""
    global last_sha, waiting
    with state_lock:
        if of != copied_at or sha == last_sha or sha in sent:
            return
        last_sha = sha
    try:
        with push_lock:
            if last_sha != sha:
                return
            push()
        with state_lock:
            sent.add(sha)
    except Exception as e:
        with state_lock:
            # Unless another device's clip has come since.
            if last_sha == sha:
                last_sha, waiting = "", is_away(e)
        raise


def is_away(e: Exception) -> bool:
    """Whether the hub couldn't be reached, or isn't well. Another answer turns the clip down."""
    return isinstance(e, OSError) and not (isinstance(e, urllib.error.HTTPError) and e.code < 500)


def push_text(token: str, text: str):
    body = json.dumps({"text": text, "device": DEVICE, "platform": PLATFORM}).encode("utf-8")
    req = urllib.request.Request(
        f"{HUB_URL}/api/clip",
        data=body,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "X-TailClip-Token": token,
        },
    )
    with urllib.request.urlopen(req, timeout=15) as resp:
        resp.read()


def push_binary(token: str, data: bytes, filename: str, mime: str, kind: str):
    req = urllib.request.Request(
        # A header can't hold every name.
        f"{HUB_URL}/api/clip?device={quote(DEVICE)}",
        data=data,
        method="POST",
        headers={
            "Content-Type": mime or "application/octet-stream",
            "X-TailClip-Token": token,
            "X-TailClip-Platform": PLATFORM,
            "X-TailClip-Filename": quote(filename),
            "X-TailClip-Kind": kind,
        },
    )
    with urllib.request.urlopen(req, timeout=120) as resp:
        resp.read()


def upload_file_path(token: str, fpath: Path, of: float):
    if not fpath.is_file():
        return
    size = fpath.stat().st_size
    if size <= 0 or size > MAX_AUTO_FILE_BYTES:
        return
    try:
        data = fpath.read_bytes()
    except OSError as e:
        print(f"[TailClip-Linux] can't read a file that was copied: {e}", file=sys.stderr, flush=True)
        return
    sha = hashlib.sha256(data).hexdigest()
    mime = mimetypes.guess_type(fpath.name)[0] or "application/octet-stream"
    kind = "image" if mime.startswith("image/") else "file"
    offer(of, sha, lambda: push_binary(token, data, fpath.name, mime, kind))


def is_secret() -> bool:
    """Password managers (KeePassXC, KDE apps) mark secrets so clipboard tools skip them."""
    if "x-kde-passwordManagerHint" not in wl_list_types():
        return False
    hint = wl_get("x-kde-passwordManagerHint")
    return hint is None or hint.startswith(b"secret")


def not_sent(token: str, what: str, e: Exception):
    global tries
    print(f"[TailClip-Linux] {what} push err: {e}", file=sys.stderr, flush=True)
    if waiting and tries < 7:
        t = threading.Timer(RETRY_AFTER * 2 ** tries, resend, [token, copied_at])
        tries += 1
        t.daemon = True
        t.start()


def resend(token: str, of: float = 0):
    """Sends what couldn't be sent, if it is still on the clipboard, and was copied at `of`."""
    if waiting and connected and of in (0, copied_at):
        threading.Thread(target=check_local_clipboard, args=(token, True), daemon=True).start()


def check_local_clipboard(token: str, again: bool = False):
    """`again` if nothing was copied since the last look."""
    global copied_at, waiting, tries
    with state_lock:
        if time.monotonic() < suppress_until:
            return

    types = wl_list_types()
    if not types:
        return
    with state_lock:
        waiting = False
        if not again:
            copied_at, tries = time.time(), 0
            sent.clear()
        of = copied_at
    if is_secret():
        return

    # 1. Copied file(s) from Finder / file manager (text/uri-list)
    if "text/uri-list" in types:
        raw = wl_get("text/uri-list")
        if raw:
            lines = [ln.strip() for ln in raw.decode("utf-8", "ignore").splitlines()
                     if ln.strip() and not ln.strip().startswith("#")]
            for uri in lines[:5]:
                if uri.startswith("file://"):
                    p = Path(unquote(urlparse(uri).path))
                    if p.is_file():
                        try:
                            upload_file_path(token, p, of)
                        except Exception as e:
                            not_sent(token, "file", e)
                            if is_away(e):
                                break
            return

    # 2. Copied image (screenshots / browser image copy)
    if "image/png" in types:
        raw = wl_get("image/png")
        # Asked again once it is read: it may have been copied since the first look.
        if raw and len(raw) <= MAX_AUTO_FILE_BYTES and not is_secret():
            sha = hashlib.sha256(raw).hexdigest()
            try:
                offer(of, sha, lambda: push_binary(token, raw, "screenshot.png", "image/png", "image"))
            except Exception as e:
                not_sent(token, "image", e)
            return

    # 3. Copied plain text
    for t in ("text/plain;charset=utf-8", "text/plain", "UTF8_STRING"):
        if t in types:
            raw = wl_get(t)
            if raw and not is_secret():
                text = raw.decode("utf-8", "ignore")
                if not text:
                    return
                sha = hashlib.sha256(text.encode("utf-8")).hexdigest()
                try:
                    offer(of, sha, lambda: push_text(token, text))
                except Exception as e:
                    not_sent(token, "text", e)
            return


def save_received(fname: str, data: bytes) -> Path:
    """Puts a received file in Downloads/TailClip, whole or not at all, and never over another
    one of the same name: "a.pdf", then "a (2).pdf". The same file received again is reused."""
    DOWNLOADS_DIR.mkdir(parents=True, exist_ok=True)
    name = Path(Path(fname).name or "clip")
    for old in DOWNLOADS_DIR.glob("." + "[0-9a-f]" * 32 + ".part"):
        # Left by a save that was cut off.
        try:
            if time.time() - old.stat().st_mtime > 3600:
                old.unlink()
        except OSError:
            pass
    part = DOWNLOADS_DIR / f".{uuid.uuid4().hex}.part"
    try:
        part.write_bytes(data)
        for n in itertools.count(1):
            dest = DOWNLOADS_DIR / (name.name if n == 1 else f"{name.stem} ({n}){name.suffix}")
            try:
                # Unlike a rename, a link fails if the name is taken.
                os.link(part, dest)
                return dest
            except OSError:
                pass
            try:
                # Not every file system has links. Only one can create the name, and then replaces
                # what it created. Without a folder, this fails as well.
                open(dest, "xb").close()
            except FileExistsError:
                try:
                    if dest.is_file() and dest.stat().st_size == len(data) and dest.read_bytes() == data:
                        return dest
                except OSError:
                    pass  # Whatever can't be read is another file.
                continue
            try:
                os.replace(part, dest)
            except OSError:
                dest.unlink(missing_ok=True)
                raise
            return dest
    finally:
        part.unlink(missing_ok=True)


def apply_remote_item(token: str, item: dict):
    global last_sha, suppress_until, waiting
    if not item or item.get("device") == DEVICE:
        return
    sha = item.get("sha256", "")
    with state_lock:
        if sha and sha == last_sha:
            return
        last_sha, waiting = sha, False
        suppress_until = time.monotonic() + 1.8

    kind = item.get("kind")
    src = item.get("device", "Other device")

    if kind == "text":
        text = item.get("text", "")
        if text:
            wl_set("text/plain;charset=utf-8", text.encode("utf-8"))
        return

    # Download image or file from hub
    item_id = item.get("id")
    fname = item.get("filename") or f"clip-{item_id}.bin"
    req = urllib.request.Request(
        f"{HUB_URL}/api/files/{quote(item_id)}",
        headers={"X-TailClip-Token": token},
    )
    with urllib.request.urlopen(req, timeout=120) as resp:
        data = resp.read()
    dest = save_received(fname, data)

    with state_lock:
        suppress_until = time.monotonic() + 2.0

    if kind == "image" and (item.get("mime") == "image/png" or fname.lower().endswith(".png")):
        wl_set("image/png", data)
        notify("TailClip · Image Ready", f"From {src} — press Cmd+V to paste ({dest.name})")
    else:
        uri = dest.as_uri() + "\r\n"
        wl_set("text/uri-list", uri.encode("utf-8"))
        notify("TailClip · File Ready", f"{dest.name} from {src} — press Cmd+V or check ~/Downloads/TailClip")


def when_copied(hub_says: str) -> str:
    """When something was last copied here, to the second and by the hub's clock, which `hub_says`
    in its answer. Empty if nothing was."""
    try:
        now = parsedate_to_datetime(hub_says).timestamp()
    except (TypeError, ValueError):
        now = time.time()
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(now - (time.time() - copied_at))) if copied_at else ""


def news(event: str, data: dict, seen, copied: str = ""):
    """The clip to take from an event, and when the newest one so far was made. After a while
    without the hub, that is the newest of what was missed, unless something was `copied` here
    after it. Not when this agent has only just started and nothing here waits for the hub."""
    clip = (data if event == "clip" else data.get("latest")) or {}
    made = clip.get("created_at") or ""
    since = copied if seen is None and waiting else seen
    missed = since is not None and made > since and made >= copied
    return clip if event == "clip" or missed else None, max(seen or "", made)


def sse_loop(token: str):
    global connected
    backoff, seen = 1.0, None
    while True:
        try:
            url = f"{HUB_URL}/api/events?device={quote(DEVICE)}&platform={quote(PLATFORM)}"
            req = urllib.request.Request(url, headers={"X-TailClip-Token": token})
            with urllib.request.urlopen(req, timeout=60) as resp:
                event_name = ""
                for raw_line in resp:
                    line = raw_line.decode("utf-8", "ignore").rstrip("\r\n")
                    if not line:
                        event_name = ""
                        continue
                    if line.startswith(":"):
                        continue
                    backoff = 1.0
                    if line.startswith("event:"):
                        event_name = line[6:].strip()
                    elif line.startswith("data:") and event_name in ("clip", "hello"):
                        data = json.loads(line[5:].strip())
                        try:
                            item, seen = news(event_name, data, seen, when_copied(resp.headers["Date"]) if event_name == "hello" else "")
                            apply_remote_item(token, item)
                        except Exception as e:
                            print(f"[TailClip-Linux] apply err: {e}", file=sys.stderr, flush=True)
                        if event_name == "hello":
                            connected = True
                            resend(token)
            raise ConnectionError("the hub hung up")
        except Exception as e:
            connected = False
            print(f"[TailClip-Linux] SSE reconnect in {backoff:.0f}s: {e}", file=sys.stderr, flush=True)
            time.sleep(backoff)
            backoff = min(backoff * 1.8, 15.0)


def watch_loop(token: str):
    """Event-driven wl-paste --watch loop (0% idle CPU)."""
    while True:
        try:
            proc = subprocess.Popen(
                [WL_PASTE, "--watch", "echo", "CHANGED"],
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
            )
            assert proc.stdout is not None
            for _ in proc.stdout:
                check_local_clipboard(token)
            proc.wait()
        except Exception as e:
            print(f"[TailClip-Linux] watch err: {e}", file=sys.stderr, flush=True)
        time.sleep(1.5)


def main():
    token = read_token()
    DOWNLOADS_DIR.mkdir(parents=True, exist_ok=True)
    t_sse = threading.Thread(target=sse_loop, args=(token,), daemon=True)
    t_sse.start()
    print(f"[TailClip-Linux] Watching Wayland clipboard for {DEVICE} -> {HUB_URL}", flush=True)
    watch_loop(token)


if __name__ == "__main__":
    main()
