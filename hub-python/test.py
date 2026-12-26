"""Checks of the Python hub and the Linux agent that goes with it. Run by the hub's `cargo test`."""
from pathlib import Path
import importlib.util
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import types
import urllib.error
import urllib.request
from urllib.parse import quote

if sys.version_info < (3, 10):
    sys.exit(0)
sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
TOKEN = "test-token-0123456789abcdef"


def check_hub(tmp: Path):
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        at = f"127.0.0.1:{s.getsockname()[1]}"
    os.umask(0o022)
    env = {**os.environ, "TAILCLIP_HOST": "127.0.0.1", "TAILCLIP_PORT": at.split(":")[1],
           "TAILCLIP_CONFIG_DIR": str(tmp / "config"), "TAILCLIP_DATA_DIR": str(tmp / "data")}
    (tmp / "config").mkdir()
    (tmp / "config" / "token").write_text(TOKEN)
    hub = subprocess.Popen([sys.executable, str(HERE / "server.py")], env=env, stdout=subprocess.DEVNULL)

    def ask(method, path, headers, body=None):
        req = urllib.request.Request(f"http://{at}{path}", data=body, method=method, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=30) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as e:
            return e.code, None

    try:
        for _ in range(600):
            try:
                ask("GET", "/api/health", {})
                break
            except OSError:
                assert hub.poll() is None, "the hub ended"
                time.sleep(0.1)
        own = {"X-TailClip-Token": TOKEN}
        clip = {"Content-Type": "application/json"}
        assert ask("POST", "/api/clip", {**own, **clip}, b'{"text": "kept", "device": "peer"}')[0] == 200
        kept = ask("GET", "/api/history", own)[1]["items"][0]["id"]

        # Cookies don't tell ports apart, and all devices of a tailnet are one site to a browser.
        cookie = {"Cookie": f"tailclip_token={TOKEN}"}
        for origin in ("http://127.0.0.1:1", "http://nas.example.ts.net", "null"):
            for method, path in (("POST", "/api/clear"), ("POST", "/api/clip"), ("DELETE", f"/api/items/{kept}")):
                got = ask(method, path, {**cookie, "Origin": origin, "Content-Type": "text/plain"})[0]
                assert got == 401, f"{method} {path} from {origin}: {got}"
        assert ask("DELETE", f"/api/items/{kept}", {**cookie, "Origin": f"http://{at}"})[0] == 200
        assert ask("POST", "/api/clear", cookie)[0] == 200
        assert ask("POST", "/api/clear", {**own, "Origin": "http://127.0.0.1:1"})[0] == 200

        # A name that no header can hold, an accent as a Mac writes it, and a deleted picture.
        name = "Re\u0301sume\u0301.png"
        up = ask("POST", f"/api/clip?device={quote('Bruno’s laptop')}", {**own, "Content-Type": "image/png", "X-TailClip-Filename": quote(name)}, b"picture")[1]["item"]
        assert (up["device"], up["filename"]) == ("Bruno’s laptop", name), up
        with urllib.request.urlopen(urllib.request.Request(f"http://{at}/api/files/{up['id']}", headers=own), timeout=30) as r:
            assert r.headers["Cache-Control"] == "private, no-cache"
            assert ask("GET", f"/api/files/{up['id']}", {**own, "If-None-Match": r.headers["ETag"]})[0] == 304
        with urllib.request.urlopen(f"http://{at}/", timeout=30) as r:
            assert r.headers["X-Frame-Options"] == "DENY"
        assert ask("GET", "/api/info", {"X-TailClip-Token": "ü"})[0] == 401

        # A device that stopped reading and missed something is hung up on, or it would never hear of it.
        host, port = at.split(":")
        with socket.create_connection((host, int(port)), timeout=30) as events:
            events.sendall(f"GET /api/events?device=x HTTP/1.1\r\nHost: x\r\nX-TailClip-Token: {TOKEN}\r\n\r\n".encode())
            events.recv(1)
            for i in range(120):
                assert ask("POST", "/api/clip", {**own, **clip}, json.dumps({"text": f"{i} " + "x" * 200_000}).encode())[0] == 200
            while events.recv(1 << 20):
                pass

        assert (tmp / "data").stat().st_mode & 0o077 == 0, "others on this computer can read the clips"
    finally:
        hub.kill()
        hub.wait()


def check_linux_agent():
    spec = importlib.util.spec_from_file_location("agent", HERE.parent / "clients" / "linux_agent.py")
    agent = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(agent)
    board, sent = {}, []
    agent.wl_list_types = lambda: list(board)
    agent.wl_get = lambda mime: board.get(mime)
    agent.push_text = lambda token, text: sent.append(text)
    agent.push_binary = lambda token, data, *_: sent.append(data)
    hint = "x-kde-passwordManagerHint"

    def copy(**parts):
        board.clear()
        board.update({{"hint": hint, "text": "text/plain", "png": "image/png"}[k]: v for k, v in parts.items()})
        agent.check_local_clipboard(TOKEN)

    copy(text=b"hunter2", hint=b"secret")
    copy(text=b"hunter2", hint=None)
    copy(png=b"a code", hint=b"secret")
    assert not sent, f"a password went out: {sent}"

    # Copied after the look at the types, before the contents were read.
    def read(mime):
        if mime == "text/plain":
            board[hint] = b"secret"
        return board.get(mime)
    agent.wl_get = read
    copy(text=b"hunter2")
    assert not sent, f"a password went out: {sent}"
    agent.wl_get = lambda mime: board.get(mime)

    copy(text=b"hello", hint=b"public")
    copy(png=b"a picture")
    assert sent == ["hello", b"a picture"], sent

    # Copied while the hub is away: it goes out once the hub is back.
    def refuse(*_):
        raise urllib.error.URLError(ConnectionRefusedError())
    agent.RETRY_AFTER = 0.2
    push, agent.push_text = agent.push_text, refuse
    copy(text=b"meanwhile")
    assert agent.waiting
    assert agent.news("hello", {"latest": {"id": "b", "created_at": "2"}}, "1") == (None, "2"), "it would replace what was copied here"
    agent.push_text = push
    end = time.monotonic() + 20
    while sent[-1] != "meanwhile" and time.monotonic() < end:
        time.sleep(0.05)
    assert sent[2:] == ["meanwhile"], sent
    agent.retry.join()
    assert not agent.waiting
    # But not what the hub turns down.
    def too_large(*_):
        raise urllib.error.HTTPError("", 413, "", {}, None)
    agent.push_text, last = too_large, agent.retry
    copy(text=b"too much")
    assert agent.retry is last and not agent.waiting


def check_what_an_agent_missed():
    """The newest clip that came while it wasn't connected, but none from before it started."""
    for name in ("linux_agent", "macos_agent"):
        spec = importlib.util.spec_from_file_location(name, HERE.parent / "clients" / f"{name}.py")
        agent = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(agent)
        a, b, c = ({"id": i, "created_at": i} for i in "abc")
        assert agent.news("hello", {"latest": a}, None) == (None, "a")
        assert agent.news("clip", b, "a") == (b, "b")
        assert agent.news("hello", {"latest": b}, "b") == (None, "b")
        assert agent.news("hello", {"latest": c}, "b") == (c, "c")
        # What was newest has been deleted, or all of it.
        assert agent.news("hello", {"latest": a}, "b") == (None, "b")
        assert agent.news("hello", {"latest": None}, "b") == (None, "b")


def check_mac_agent():
    """What is copied while the hub is away goes out once it is back, whatever the Mac is called."""
    spec = importlib.util.spec_from_file_location("agent", HERE.parent / "clients" / "macos_agent.py")
    agent = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(agent)
    agent.DEVICE = "Bruno’s-MacBook"
    asked, now = [], [0.0]

    class Over(BaseException):
        pass

    def sleep(seconds):
        now[0] += seconds
        if now[0] > 30:
            raise Over

    def urlopen(req, timeout):
        req.full_url.encode("ascii")
        for v in req.headers.values():
            v.encode("latin-1")
        asked.append(now[0])
        if now[0] < 12:
            raise urllib.error.URLError(ConnectionRefusedError())
        return open(os.devnull, "rb")

    agent.time = types.SimpleNamespace(sleep=sleep, monotonic=lambda: now[0])
    agent.urllib = types.SimpleNamespace(error=urllib.error, request=types.SimpleNamespace(Request=urllib.request.Request, urlopen=urlopen))
    agent.log = lambda *_: None
    agent.change_count = lambda: 7
    agent.osascript_jxa = lambda *_: json.dumps(board)
    for board in ({"kind": "text", "text": "hello", "changeCount": "7"},
                  {"kind": "image", "b64": "aGVsbG8=", "changeCount": "7"}):
        asked.clear()
        now[0], agent.last_change_count, agent.last_sha = 0.0, 6, ""
        try:
            agent.poll_loop("http://hub", TOKEN)
        except Over:
            pass
        assert len(asked) == 4 and asked[-1] >= 12, asked


def check_folder_of_someone_else(tmp: Path):
    os.environ["TAILCLIP_DATA_DIR"] = str(tmp / "shared")
    spec = importlib.util.spec_from_file_location("server", HERE / "server.py")
    server = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(server)

    def refuse(*_):
        raise PermissionError("not the owner")
    chmod, server.os.chmod = os.chmod, refuse
    try:
        server.HubState(TOKEN)
    finally:
        os.chmod = chmod


with tempfile.TemporaryDirectory() as folder:
    check_folder_of_someone_else(Path(folder))
    check_linux_agent()
    check_what_an_agent_missed()
    check_mac_agent()
    check_hub(Path(folder))
