"""Checks of the Python hub and the Linux agent that goes with it. Run by the hub's `cargo test`."""
from pathlib import Path
import importlib.util
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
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
    # Saved with one clip that makes no sense.
    (tmp / "data").mkdir()
    (tmp / "data" / "history.json").write_text(json.dumps([7, {"id": "old", "kind": "text", "text": "old", "sha256": "0"}]))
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
        assert [i["id"] for i in ask("GET", "/api/history", own)[1]["items"]] == ["old"]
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

        # A file that took its time is as new as the moment it got here.
        host, port = at.split(":")
        with socket.create_connection((host, int(port)), timeout=30) as slow:
            slow.sendall(f"POST /api/clip HTTP/1.1\r\nHost: x\r\nX-TailClip-Token: {TOKEN}\r\nX-TailClip-Filename: slow.bin\r\nConnection: close\r\nContent-Length: 2\r\n\r\n1".encode())
            for _ in range(600):
                if any((tmp / "data" / "files").glob("*slow.bin")):
                    break
                time.sleep(0.02)
            before = ask("POST", "/api/clip", {**own, **clip}, b'{"text": "meanwhile"}')[1]["item"]
            slow.sendall(b"2")
            while slow.recv(1 << 16):
                pass
        items = ask("GET", "/api/history", own)[1]["items"]
        assert items[0]["filename"] == "slow.bin" and items[0]["created_at"] > before["created_at"], items[:2]

        # A device that stopped reading and missed something is hung up on, or it would never hear of it.
        with socket.create_connection((host, int(port)), timeout=30) as events:
            events.sendall(f"GET /api/events?device=x HTTP/1.1\r\nHost: x\r\nX-TailClip-Token: {TOKEN}\r\n\r\n".encode())
            events.recv(1)
            for i in range(120):
                assert ask("POST", "/api/clip", {**own, **clip}, json.dumps({"text": f"{i} " + "x" * 200_000}).encode())[0] == 200
            got = b""
            while more := events.recv(1 << 20):
                got = (got + more)[-300_000:]
            assert b'"text": "119 ' in got, "the last thing it hears is the newest clip"

        # The history can't be saved, as on a full disk. The other devices get the clip all the same.
        (tmp / "data" / "history.json.tmp").mkdir()
        with urllib.request.urlopen(urllib.request.Request(f"http://{at}/api/events?device=y", headers=own), timeout=30) as events:
            events.readline()
            assert ask("POST", "/api/clip", {**own, **clip}, b'{"text": "no room"}')[0] == 200
            while b"no room" not in events.readline():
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

    # A desktop that reads markup shows the name as it is.
    ran, agent.NOTIFY = [], sys.executable
    agent.subprocess = types.SimpleNamespace(Popen=lambda args, **_: ran.append(args), DEVNULL=None)
    agent.notify("TailClip", "Q3 & <b>.pdf from Laptop")
    agent.subprocess = subprocess
    assert ran[0][-1] == "Q3 &amp; &lt;b&gt;.pdf from Laptop", ran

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

    # Copied while the hub is away: it goes out once the hub is back, and only what is left of it.
    def refuse(*_):
        raise urllib.error.URLError(ConnectionRefusedError())
    def back():
        agent.connected = True
        agent.resend(TOKEN)
        for t in threading.enumerate():
            if t is not threading.current_thread() and not isinstance(t, threading.Timer):
                t.join(20)
    agent.RETRY_AFTER = 1000
    push, agent.push_text = agent.push_text, refuse
    copy(text=b"meanwhile")
    back()
    assert agent.waiting
    agent.push_text = push
    back()
    back()
    assert sent[2:] == ["meanwhile"] and not agent.waiting, sent
    # Also if nobody says that it is back: only the sending failed.
    def unwell(*_):
        raise urllib.error.HTTPError("", 502, "", {}, None)
    agent.push_text, agent.RETRY_AFTER = unwell, 0.2
    copy(text=b"by itself")
    agent.push_text = push
    end = time.monotonic() + 20
    while sent[-1] != "by itself" and time.monotonic() < end:
        time.sleep(0.05)
    assert sent.pop() == "by itself", sent
    agent.RETRY_AFTER = 1000

    # A text that is copied while something older is on its way gets there after it.
    started, go_on, order = threading.Event(), threading.Event(), []
    def slow(token, data, *_):
        started.set()
        go_on.wait(20)
        order.append(data)
    picture, agent.push_binary = agent.push_binary, slow
    agent.push_text = lambda token, text: order.append(text)
    threads = [threading.Thread(target=copy, kwargs=k) for k in ({"png": b"large"}, {"text": b"after it"})]
    threads[0].start()
    assert started.wait(20)
    threads[1].start()
    time.sleep(0.3)
    go_on.set()
    for t in threads:
        t.join(20)
    assert order == [b"large", "after it"], order
    agent.push_text, agent.push_binary = push, picture
    # Something else is copied while a copy is on its way, and neither gets there. The first one is
    # copied again.
    started, go_on = threading.Event(), threading.Event()
    def in_vain(*_):
        started.set()
        go_on.wait(20)
        refuse()
    agent.push_text = in_vain
    threads = [threading.Thread(target=copy, kwargs={"text": text}) for text in (b"first", b"second")]
    threads[0].start()
    assert started.wait(20)
    threads[1].start()
    time.sleep(0.3)
    go_on.set()
    for t in threads:
        t.join(20)
    agent.push_text = push
    copy(text=b"first")
    assert sent.pop() == "first", sent
    # But not what the hub turns down, nor once a password is there.
    def too_large(*_):
        raise urllib.error.HTTPError("", 413, "", {}, None)
    agent.push_text = too_large
    copy(text=b"too much")
    assert not agent.waiting
    agent.push_text = refuse
    copy(text=b"soon gone")
    copy(text=b"hunter2", hint=b"secret")
    assert not agent.waiting

    # One file can't be read, and the hub goes away after the first of the others.
    with tempfile.TemporaryDirectory() as folder:
        files = [Path(folder) / n for n in ("one", "two", "unreadable", "three")]
        for f in files:
            f.write_text(f.name)
        files[2].chmod(0)
        def one_only(token, data, *_):
            if data not in (b"one", b"two"):
                refuse()
            sent.append(data)
        push, agent.push_binary = agent.push_binary, one_only
        sent.clear()
        board.clear()
        board["text/uri-list"] = "\r\n".join(f.as_uri() for f in files).encode()
        agent.check_local_clipboard(TOKEN)
        assert agent.waiting
        agent.push_binary = push
        back()
        back()
        expected = [b"one", b"two", b"three"] if os.getuid() else [b"one", b"two", b"unreadable", b"three"]
        assert sent == expected and not agent.waiting, sent


def check_what_an_agent_missed():
    """The newest clip that came while it wasn't connected, but none from before it started."""
    for name in ("linux_agent", "macos_agent"):
        spec = importlib.util.spec_from_file_location(name, HERE.parent / "clients" / f"{name}.py")
        agent = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(agent)
        a, b, c = ({"id": i, "created_at": i} for i in "abc")
        now = "Sat, 26 Dec 2026 12:00:00 GMT"
        assert agent.when_copied(now) == ""
        agent.copied_at = time.time() - 60
        assert agent.when_copied(now) in ("2026-12-26T11:59:00", "2026-12-26T11:58:59")
        # Something was copied here meanwhile, a password for one: the newer of the two counts.
        assert agent.news("hello", {"latest": b}, "a", "c") == (None, "b")
        assert agent.news("hello", {"latest": c}, "a", "b") == (c, "c")
        # Also right after the start, if what was copied here waits for the hub.
        agent.waiting = True
        assert agent.news("hello", {"latest": b}, None, "c") == (None, "b")
        assert agent.news("hello", {"latest": c}, None, "b") == (c, "c")
        agent.waiting = False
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

    def urlopen(req, timeout):
        req.full_url.encode("ascii")
        for v in req.headers.values():
            v.encode("latin-1")
        asked.append(now[0])
        if full:
            raise urllib.error.HTTPError("", 500, "", {}, None)
        # The first ones get through while the hub is going away.
        if back > now[0] and len(asked) > get_through:
            raise urllib.error.URLError(ConnectionRefusedError())
        return open(os.devnull, "rb")

    def sleep(seconds):
        now[0] += seconds
        if now[0] > 30:
            raise Over
        if says_so and now[0] - seconds < back <= now[0]:
            agent.resend()

    agent.time = types.SimpleNamespace(sleep=sleep, time=lambda: now[0])
    agent.urllib = types.SimpleNamespace(error=urllib.error, request=types.SimpleNamespace(Request=urllib.request.Request, urlopen=urlopen))
    agent.log = lambda *_: None
    agent.change_count = lambda: 7
    agent.osascript_jxa = lambda *_: json.dumps(board)

    def look():
        asked.clear()
        now[0], agent.last_change_count, agent.copied_count, agent.last_sha = 0.0, 6, 6, ""
        try:
            agent.poll_loop("http://hub", TOKEN)
        except Over:
            pass

    # Nobody says that the hub is back: only the sending failed. It is tried again, but not all the time.
    full, get_through, back, says_so, agent.connected = False, 0, 12, False, True
    board = {"kind": "text", "text": "hello", "changeCount": "7"}
    look()
    assert 2 < len(asked) < 5 and asked[-1] >= back and not agent.waiting, asked
    says_so, agent.connected = True, False
    for back in (0, 12):
        for board in ({"kind": "text", "text": "hello", "changeCount": "7"}, {"kind": "image", "b64": "aGVsbG8=", "changeCount": "7"}):
            look()
            assert len(asked) == (2 if back else 1) and asked[-1] >= back and not agent.waiting, asked
            assert agent.copied_at < 1, "it was copied before the hub was back"
    with tempfile.TemporaryDirectory() as folder:
        files = [Path(folder) / n for n in ("one", "two", "unreadable", "three")]
        for f in files:
            f.write_text(f.name)
        files[2].chmod(0)
        board, get_through = {"kind": "files", "paths": [str(f) for f in files], "changeCount": "7"}, 2
        look()
        # One and two, then three in vain, and three again. As root, nothing is unreadable.
        assert len(asked) == (4 if os.getuid() else 5) and not agent.waiting, asked
        # The hub's disk is full. That takes a while to change.
        full, says_so, agent.connected = True, False, True
        look()
        assert 2 < len(asked) < 5 and agent.waiting, asked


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
