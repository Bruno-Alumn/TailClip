#!/usr/bin/env python3
"""TailClip Hub — Private cross-platform Universal Clipboard & File Sync over Tailscale.

Zero third-party dependencies (pure Python 3 standard library).
Supports text, PNG/JPEG images, and arbitrary file transfers with real-time
Server-Sent Events (SSE) push, SHA-256 deduplication, per-device origin filtering,
token authentication, and built-in Web/Android PWA + one-line OS installers.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, quote, unquote, urlparse
import datetime
import hashlib
import hmac
import json
import mimetypes
import os
import queue
import re
import secrets
import shutil
import socket
import subprocess
import sys
import threading
import time
import unicodedata
import uuid

APP_DIR = Path(os.environ.get("TAILCLIP_APP_DIR") or Path(__file__).resolve().parent.parent)
WEB_DIR = APP_DIR / "web"
CLIENTS_DIR = APP_DIR / "clients"

CONFIG_DIR = Path(os.environ.get("TAILCLIP_CONFIG_DIR", Path.home() / ".config" / "tailclip"))
DATA_DIR = Path(os.environ.get("TAILCLIP_DATA_DIR", Path.home() / ".local" / "share" / "tailclip"))
FILES_DIR = DATA_DIR / "files"
HISTORY_FILE = DATA_DIR / "history.json"
TOKEN_FILE = CONFIG_DIR / "token"

PORT = int(os.environ.get("TAILCLIP_PORT", "8787"))
MAX_HISTORY = int(os.environ.get("TAILCLIP_MAX_HISTORY", "30"))
MAX_UPLOAD_BYTES = int(os.environ.get("TAILCLIP_MAX_UPLOAD_MB", "250")) * 1024 * 1024


def ensure_token() -> str:
    CONFIG_DIR.mkdir(parents=True, exist_ok=True)
    if TOKEN_FILE.exists():
        tok = TOKEN_FILE.read_text().strip()
        if len(tok) >= 16:
            return tok
    tok = secrets.token_urlsafe(32)
    TOKEN_FILE.write_text(tok + "\n")
    os.chmod(TOKEN_FILE, 0o600)
    return tok


def detect_tailscale_ip() -> str:
    env_ip = os.environ.get("TAILCLIP_HOST", "").strip()
    if env_ip:
        return env_ip
    try:
        out = subprocess.check_output(["tailscale", "ip", "-4"], text=True, timeout=3).strip()
        if out:
            return out.splitlines()[0].strip()
    except Exception:
        pass
    return "127.0.0.1"


def safe_filename(name: str) -> str:
    name = Path(name or "file.bin").name
    # Letters of any script with the marks on them, which some systems write as characters of their own.
    cleaned = "".join(" " if unicodedata.category(c) == "Zs"
                      else c if c.isalnum() or c in "\u200c\u200d" or " " < c <= "~" and c not in '<>:"/\\|?*'
                      or unicodedata.category(c)[0] in "MPS" and ord(c) > 127
                      else "_" for c in name).strip(" .")
    return shorten_name(cleaned) or "file.bin"


# Longest file name the hub keeps, in bytes. File systems allow 255 bytes per name, the
# hub stores files with an id in front, and a receiver may add " (2)".
MAX_NAME_BYTES = 180


def shorten_name(name: str) -> str:
    """Cuts a long name to MAX_NAME_BYTES and keeps its extension. Counted in bytes, not
    letters: a name in Chinese or Russian takes two or three bytes per letter."""
    if len(name.encode("utf-8")) <= MAX_NAME_BYTES:
        return name
    dot = name.rfind(".")
    ext = name[dot:] if dot > 0 and len(name[dot:].encode("utf-8")) <= 16 else ""
    stem = name[:len(name) - len(ext)].encode("utf-8")[:MAX_NAME_BYTES - len(ext.encode("utf-8"))]
    return stem.decode("utf-8", "ignore").rstrip(" .") + ext


def content_disposition(disp: str, fname: str) -> str:
    """Header values have to be ASCII, so a name with other letters goes in twice: an
    ASCII stand-in, and the real name percent-encoded (RFC 6266), which browsers prefer. So
    does one with a sign that some browsers read differently there, such as "%"."""
    stand_in = "".join(c if c.isascii() and (c.isalnum() or c in "._- ()+,") else "_" for c in fname)
    if stand_in == fname:
        return f'{disp}; filename="{fname}"'
    return f"{disp}; filename=\"{stand_in}\"; filename*=UTF-8''{quote(fname, safe='')}"


class HubState:
    def __init__(self, token: str):
        self.token = token
        self.lock = threading.RLock()
        self.items: list[dict] = []
        # Files being written that no item points at yet; pruning leaves them alone.
        self.pending: set[str] = set()
        self.subscribers: dict[str, tuple[queue.Queue, dict]] = {}
        FILES_DIR.mkdir(parents=True, exist_ok=True)
        # What was copied is nobody else's business on a shared computer.
        try:
            os.chmod(DATA_DIR, 0o700)
        except OSError:
            pass  # Someone else's folder, or a disk without permissions.
        self._load()

    def _load(self):
        if not HISTORY_FILE.exists():
            return
        try:
            data = json.loads(HISTORY_FILE.read_text())
            if isinstance(data, list):
                valid = []
                for it in data:
                    # One that makes no sense must not cost the others.
                    if not isinstance(it, dict) or not isinstance(it.get("file_id") or "", str):
                        continue
                    if it.get("file_id"):
                        if not (FILES_DIR / it["file_id"]).exists():
                            continue
                    valid.append(it)
                self.items = valid[:MAX_HISTORY]
        except Exception:
            self.items = []

    def _save(self):
        tmp = HISTORY_FILE.with_suffix(".json.tmp")
        try:
            tmp.write_text(json.dumps(self.items, indent=2))
            os.replace(tmp, HISTORY_FILE)
        except OSError as exc:
            # The disk is full. The other devices can have the clip all the same.
            print(f"couldn't save the history: {exc}", file=sys.stderr)

    def _prune_files(self):
        keep = {it["file_id"] for it in self.items if it.get("file_id")}
        for p in FILES_DIR.iterdir():
            if p.is_file() and p.name not in keep and p.name not in self.pending:
                try:
                    p.unlink()
                except OSError:
                    pass

    def begin_file(self, file_id: str):
        """Marks an upload that is still arriving, so a clip added meanwhile doesn't
        prune its half-written file."""
        with self.lock:
            self.pending.add(file_id)

    def abandon_file(self, file_id: str):
        """Removes what an upload wrote, unless add_item has taken the file over."""
        with self.lock:
            if file_id in self.pending:
                self.pending.discard(file_id)
                (FILES_DIR / file_id).unlink(missing_ok=True)

    def add_item(self, item: dict) -> tuple[dict, bool]:
        """Add item unless identical to the current top item. Returns (item, is_new)."""
        with self.lock:
            self.pending.discard(item.get("file_id"))
            if self.items and self.items[0].get("sha256") == item.get("sha256") and self.items[0].get("kind") == item.get("kind"):
                # Duplicate of current clipboard head -> avoid echo loop
                if item.get("file_id") and item["file_id"] != self.items[0].get("file_id"):
                    try:
                        (FILES_DIR / item["file_id"]).unlink(missing_ok=True)
                    except OSError:
                        pass
                return self.items[0], False

            self.items.insert(0, item)
            if len(self.items) > MAX_HISTORY:
                self.items = self.items[:MAX_HISTORY]
            self._save()
            self._prune_files()
            self._broadcast("clip", item)
            return item, True

    def delete_item(self, item_id: str) -> bool:
        with self.lock:
            before = len(self.items)
            self.items = [it for it in self.items if it.get("id") != item_id]
            if len(self.items) == before:
                return False
            self._save()
            self._prune_files()
            self._broadcast("delete", {"id": item_id})
            return True

    def clear(self):
        with self.lock:
            self.items = []
            self._save()
            self._prune_files()
            self._broadcast("clear", {})

    def subscribe(self, device_name: str, platform: str) -> tuple[str, queue.Queue]:
        sub_id = uuid.uuid4().hex[:12]
        q: queue.Queue = queue.Queue(maxsize=64)
        info = {
            "id": sub_id,
            "device": device_name or "Unknown",
            "platform": platform or "web",
            "connected_at": int(time.time()),
        }
        with self.lock:
            self.subscribers[sub_id] = (q, info)
            self._broadcast("peers", self.peers_locked())
        return sub_id, q

    def unsubscribe(self, sub_id: str):
        with self.lock:
            if sub_id in self.subscribers:
                del self.subscribers[sub_id]
                self._broadcast("peers", self.peers_locked())

    def is_subscribed(self, sub_id: str) -> bool:
        with self.lock:
            return sub_id in self.subscribers

    def peers_locked(self) -> list[dict]:
        seen: dict[tuple[str, str], dict] = {}
        for _, info in self.subscribers.values():
            key = (info["device"], info["platform"])
            seen[key] = {"device": info["device"], "platform": info["platform"], "connected_at": info["connected_at"]}
        return sorted(seen.values(), key=lambda x: (x["platform"], x["device"]))

    def peers(self) -> list[dict]:
        with self.lock:
            return self.peers_locked()

    def latest(self) -> dict | None:
        with self.lock:
            return self.items[0] if self.items else None

    def get_item(self, item_id: str) -> dict | None:
        with self.lock:
            for it in self.items:
                if it.get("id") == item_id:
                    return it
            return None

    def _broadcast(self, event: str, payload):
        msg = f"event: {event}\ndata: {json.dumps(payload)}\n\n".encode("utf-8")
        dead = []
        for sid, (q, _) in self.subscribers.items():
            try:
                q.put_nowait(msg)
            except queue.Full:
                dead.append(sid)
        for sid in dead:
            self.subscribers.pop(sid, None)


STATE: HubState
TAILSCALE_IP: str


class TailClipHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        # Finds out about a device that is gone without a word, and lets go of its connection.
        self.connection.setsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1)

    def log_message(self, fmt, *args):
        # Quiet normal polling/SSE logs; log errors to stderr
        pass

    def _extract_token(self, qs: dict) -> str:
        hdr = self.headers.get("X-TailClip-Token", "").strip()
        if hdr:
            return hdr
        auth = self.headers.get("Authorization", "").strip()
        if auth.lower().startswith("bearer "):
            return auth[7:].strip()
        if "token" in qs and qs["token"]:
            return qs["token"][0].strip()
        # The browser adds the cookie by itself, also for a page from another port of this
        # computer or from another device of the tailnet. Such a page may not clear the list or send.
        origin = self.headers.get("Origin")
        if origin is not None and origin.partition("://")[2].lower() != self.headers.get("Host", "").lower():
            return ""
        cookie = self.headers.get("Cookie", "")
        for part in cookie.split(";"):
            k, _, v = part.strip().partition("=")
            if k == "tailclip_token" and v:
                return unquote(v)
        return ""

    def _authed(self, qs: dict) -> bool:
        tok = self._extract_token(qs)
        return bool(tok) and hmac.compare_digest(tok.encode(), STATE.token.encode())

    def _send_json(self, code: int, obj, extra_headers: dict | None = None):
        body = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if extra_headers:
            for k, v in extra_headers.items():
                self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def _send_bytes(self, code: int, data: bytes, content_type: str, extra_headers: dict | None = None):
        self.send_response(code)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        if extra_headers:
            for k, v in extra_headers.items():
                self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)

    def _base_url(self) -> str:
        # It ends up in scripts that people run, and the header can say anything.
        host = self.headers.get("Host") or ""
        if not re.fullmatch(r"[A-Za-z0-9.\-:\[\]_]{1,255}", host):
            host = f"{TAILSCALE_IP}:{PORT}"
        return f"http://{host}"

    def do_GET(self):
        parsed = urlparse(self.path)
        path = parsed.path
        qs = parse_qs(parsed.query)

        # App icons (public, fixed names only)
        icons = {"favicon.ico": "image/x-icon", "favicon-32.png": "image/png", "apple-touch-icon.png": "image/png",
                 "icon-192.png": "image/png", "icon-512.png": "image/png", "icon-maskable-512.png": "image/png"}
        name = "favicon.ico" if path == "/favicon.ico" else path[len("/icons/"):] if path.startswith("/icons/") else ""
        if name in icons and (WEB_DIR / "icons" / name).is_file():
            return self._send_bytes(200, (WEB_DIR / "icons" / name).read_bytes(), icons[name],
                                    {"Cache-Control": "public, max-age=86400"})

        # PWA manifest (safe static asset)
        if path == "/manifest.json":
            data = (WEB_DIR / "manifest.json").read_bytes()
            return self._send_bytes(200, data, "application/manifest+json")

        # Web UI entry: if ?token= matches, set HttpOnly cookie and redirect cleanly
        if path in ("/", "/index.html"):
            if "token" in qs and hmac.compare_digest(qs["token"][0].strip().encode(), STATE.token.encode()):
                self.send_response(302)
                self.send_header(
                    "Set-Cookie",
                    f"tailclip_token={quote(STATE.token)}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000",
                )
                self.send_header("Location", "/")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            html = (WEB_DIR / "index.html").read_bytes()
            return self._send_bytes(200, html, "text/html; charset=utf-8",
                                    {"Cache-Control": "no-store", "X-Frame-Options": "DENY"})

        if path == "/api/health":
            return self._send_json(200, {"ok": True, "host": TAILSCALE_IP, "port": PORT})

        if not self._authed(qs):
            return self._send_json(401, {"error": "Unauthorized"})

        if path == "/api/info":
            return self._send_json(200, {
                "host": TAILSCALE_IP,
                "port": PORT,
                "url": f"http://{TAILSCALE_IP}:{PORT}",
                "pair_url": f"http://{TAILSCALE_IP}:{PORT}/?token={quote(STATE.token)}",
                "hostname": socket.gethostname(),
                "peers": STATE.peers(),
                "max_upload_mb": MAX_UPLOAD_BYTES // (1024 * 1024),
            })

        if path == "/api/latest":
            return self._send_json(200, {"item": STATE.latest()})

        if path == "/api/history":
            with STATE.lock:
                items = list(STATE.items)
            return self._send_json(200, {"items": items, "peers": STATE.peers()})

        if path == "/api/events":
            device = (qs.get("device") or [self.headers.get("X-TailClip-Device", "Web")])[0][:64]
            platform = (qs.get("platform") or [self.headers.get("X-TailClip-Platform", "web")])[0][:32]
            sub_id, q = STATE.subscribe(device, platform)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream; charset=utf-8")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "keep-alive")
            self.send_header("X-Accel-Buffering", "no")
            self.end_headers()
            try:
                init_payload = {"peers": STATE.peers(), "keeps": MAX_HISTORY}
                # The web app has a list already, and only wants to know if it is still right.
                if "ids" in qs:
                    with STATE.lock:
                        init_payload["ids"] = [it["id"] for it in STATE.items]
                else:
                    init_payload["latest"] = STATE.latest()
                known = STATE.latest()
                self.wfile.write(f"event: hello\ndata: {json.dumps(init_payload)}\n\n".encode("utf-8"))
                self.wfile.flush()
                while STATE.is_subscribed(sub_id):
                    try:
                        msg = q.get(timeout=20)
                        if msg.startswith(b"event: clip\n"):
                            known = json.loads(msg.split(b"data: ", 1)[1])
                        self.wfile.write(msg)
                        self.wfile.flush()
                    except queue.Empty:
                        self.wfile.write(b": keepalive\n\n")
                        self.wfile.flush()
                # Dropped, it has missed something since it stopped reading. When it connects again,
                # it hears what there is. Most don't take the newest clip from that, so they get it
                # now, unless what they had last is as new: what came after it can be deleted by now.
                newest = STATE.latest()
                if newest and newest["created_at"] > (known or {}).get("created_at", ""):
                    self.wfile.write(f"event: clip\ndata: {json.dumps(newest)}\n\n".encode("utf-8"))
                    self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, OSError):
                pass
            finally:
                STATE.unsubscribe(sub_id)
                self.close_connection = True
            return

        if path.startswith("/api/files/"):
            item_id = path.split("/api/files/", 1)[1].split("/", 1)[0]
            item = STATE.get_item(item_id)
            if not item or not item.get("file_id"):
                return self._send_json(404, {"error": "File not found"})
            fpath = FILES_DIR / item["file_id"]
            if not fpath.is_file():
                return self._send_json(404, {"error": "File missing on disk"})
            mime = item.get("mime") or "application/octet-stream"
            fname = safe_filename(item.get("filename") or "file.bin")
            size = fpath.stat().st_size
            etag = f'"{item.get("sha256")}"'
            if etag in [t.strip() for t in self.headers.get("If-None-Match", "").split(",")]:
                self.send_response(304)
                self.send_header("Cache-Control", "private, no-cache")
                self.send_header("ETag", etag)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(size))
            # Files come from any device, so never let the browser run one as a page on
            # the hub's origin: only raster images go inline, and everything is sandboxed.
            inline_ok = mime in ("image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "image/bmp")
            disp = "inline" if inline_ok and qs.get("inline") == ["1"] else "attachment"
            self.send_header("Content-Disposition", content_disposition(disp, fname))
            # Asked for again each time, so that it is gone with its clip.
            self.send_header("Cache-Control", "private, no-cache")
            self.send_header("ETag", etag)
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Security-Policy", "sandbox; default-src 'none'")
            self.end_headers()
            with fpath.open("rb") as f:
                shutil.copyfileobj(f, self.wfile, length=256 * 1024)
            return

        # Served client scripts & one-line installers (token embedded only for authenticated requests)
        if path == "/install/macos.sh":
            script = (CLIENTS_DIR / "install_macos.sh").read_text()
            script = script.replace("__HUB_URL__", self._base_url()).replace("__TOKEN__", STATE.token)
            return self._send_bytes(200, script.encode("utf-8"), "text/plain; charset=utf-8")

        if path == "/install/macos_agent.py":
            data = (CLIENTS_DIR / "macos_agent.py").read_bytes()
            return self._send_bytes(200, data, "text/x-python; charset=utf-8")

        if path == "/install/windows.ps1":
            script = (CLIENTS_DIR / "install_windows.ps1").read_text()
            script = script.replace("__HUB_URL__", self._base_url()).replace("__TOKEN__", STATE.token)
            return self._send_bytes(200, script.encode("utf-8"), "text/plain; charset=utf-8")

        if path == "/install/windows_agent.ps1":
            data = (CLIENTS_DIR / "windows_agent.ps1").read_bytes()
            return self._send_bytes(200, data, "text/plain; charset=utf-8")

        if path == "/install/android-termux.sh":
            script = (CLIENTS_DIR / "android_termux.sh").read_text()
            script = script.replace("__HUB_URL__", self._base_url()).replace("__TOKEN__", STATE.token)
            return self._send_bytes(200, script.encode("utf-8"), "text/plain; charset=utf-8")

        return self._send_json(404, {"error": "Not found"})

    def do_POST(self):
        parsed = urlparse(self.path)
        path = parsed.path
        qs = parse_qs(parsed.query)

        # Browser login endpoint (sets HttpOnly cookie)
        if path == "/api/login":
            length = int(self.headers.get("Content-Length") or 0)
            raw = self.rfile.read(min(length, 4096))
            try:
                body = json.loads(raw.decode("utf-8"))
            except Exception:
                return self._send_json(400, {"error": "Invalid JSON"})
            tok = str(body.get("token", "")).strip()
            if not hmac.compare_digest(tok.encode(), STATE.token.encode()):
                return self._send_json(401, {"error": "Invalid token"})
            return self._send_json(
                200,
                {"ok": True},
                {
                    "Set-Cookie": f"tailclip_token={quote(STATE.token)}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000"
                },
            )

        if not self._authed(qs):
            return self._send_json(401, {"error": "Unauthorized"})

        if path == "/api/clear":
            STATE.clear()
            return self._send_json(200, {"ok": True})

        if path == "/api/clip":
            length = int(self.headers.get("Content-Length") or 0)
            if length <= 0:
                return self._send_json(400, {"error": "Empty body"})
            if length > MAX_UPLOAD_BYTES:
                return self._send_json(413, {"error": "Payload exceeds limit"})

            ctype = (self.headers.get("Content-Type") or "application/octet-stream").split(";")[0].strip().lower()
            origin = (self.headers.get("X-TailClip-Device") or (qs.get("device") or ["Unknown"])[0])[:64]
            platform = (self.headers.get("X-TailClip-Platform") or (qs.get("platform") or ["unknown"])[0])[:32]
            item_id = uuid.uuid4().hex[:12]

            raw_fname = unquote(self.headers.get("X-TailClip-Filename") or (qs.get("filename") or [""])[0])
            # JSON without a file name is a text clip. With one, it is a file that happens
            # to be JSON (every client names the files it sends) and is stored like any other.
            if ctype == "application/json" and not raw_fname:
                raw = self.rfile.read(length)
                try:
                    payload = json.loads(raw.decode("utf-8"))
                except Exception:
                    return self._send_json(400, {"error": "Invalid JSON"})
                text = str(payload.get("text", ""))
                if not text:
                    return self._send_json(400, {"error": "Empty text"})
                origin = str(payload.get("device") or origin)[:64]
                platform = str(payload.get("platform") or platform)[:32]
                digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
                item = {
                    "id": item_id,
                    "kind": "text",
                    "text": text,
                    "preview": text[:280],
                    "size": len(text.encode("utf-8")),
                    "sha256": digest,
                    "device": origin,
                    "platform": platform,
                    "created_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                }
                saved, is_new = STATE.add_item(item)
                return self._send_json(200, {"ok": True, "duplicate": not is_new, "item": saved})

            # Binary upload: image or arbitrary file (streamed directly to disk)
            kind = (self.headers.get("X-TailClip-Kind") or (qs.get("kind") or [""])[0]).lower()
            if not raw_fname:
                ext = mimetypes.guess_extension(ctype) or ".bin"
                if ext == ".jpe":
                    ext = ".jpg"
                raw_fname = f"clip-{item_id}{ext}"
            fname = safe_filename(raw_fname)
            if not kind:
                kind = "image" if ctype.startswith("image/") else "file"

            file_id = f"{item_id}-{fname}"
            dest = FILES_DIR / file_id
            h = hashlib.sha256()
            remaining = length
            # Until the item is added, other clips must not prune this file, and an
            # upload that fails or is cut off leaves nothing behind.
            STATE.begin_file(file_id)
            try:
                try:
                    with dest.open("wb") as out:
                        while remaining > 0:
                            chunk = self.rfile.read(min(remaining, 256 * 1024))
                            if not chunk:
                                break
                            out.write(chunk)
                            h.update(chunk)
                            remaining -= len(chunk)
                except Exception as exc:
                    return self._send_json(500, {"error": str(exc)})
                if remaining > 0:
                    # The sender went away part-way: half a file is not a clip.
                    self.close_connection = True
                    return

                actual_size = dest.stat().st_size
                mime = ctype if ctype != "application/octet-stream" else (mimetypes.guess_type(fname)[0] or "application/octet-stream")
                item = {
                    "id": item_id,
                    "kind": kind,
                    "filename": fname,
                    "file_id": file_id,
                    "mime": mime,
                    "size": actual_size,
                    "sha256": h.hexdigest(),
                    "device": origin,
                    "platform": platform,
                    "created_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                }
                saved, is_new = STATE.add_item(item)
            finally:
                STATE.abandon_file(file_id)
            return self._send_json(200, {"ok": True, "duplicate": not is_new, "item": saved})

        return self._send_json(404, {"error": "Not found"})

    def do_DELETE(self):
        parsed = urlparse(self.path)
        qs = parse_qs(parsed.query)
        if not self._authed(qs):
            return self._send_json(401, {"error": "Unauthorized"})
        if parsed.path.startswith("/api/items/"):
            item_id = parsed.path.split("/api/items/", 1)[1]
            ok = STATE.delete_item(item_id)
            return self._send_json(200 if ok else 404, {"ok": ok})
        return self._send_json(404, {"error": "Not found"})


class DualBindRunner:
    """Binds strictly to the Tailscale IPv4 address AND 127.0.0.1 (never public/LAN)."""

    def __init__(self, ts_ip: str, port: int):
        self.servers: list[ThreadingHTTPServer] = []
        hosts = [ts_ip] if ts_ip == "127.0.0.1" else [ts_ip, "127.0.0.1"]
        for host in hosts:
            srv = ThreadingHTTPServer((host, port), TailClipHandler)
            srv.daemon_threads = True
            self.servers.append(srv)

    def serve_forever(self):
        threads = []
        for srv in self.servers[1:]:
            t = threading.Thread(target=srv.serve_forever, daemon=True)
            t.start()
            threads.append(t)
        self.servers[0].serve_forever()


def main():
    global STATE, TAILSCALE_IP
    os.umask(0o077)
    token = ensure_token()
    TAILSCALE_IP = detect_tailscale_ip()
    STATE = HubState(token)

    print(f"[TailClip] Listening on http://{TAILSCALE_IP}:{PORT} (and 127.0.0.1:{PORT})", flush=True)
    print("[TailClip] Run `tailclip pair` for the pairing link (it carries the token, so it isn't logged).", flush=True)
    runner = DualBindRunner(TAILSCALE_IP, PORT)
    try:
        runner.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
