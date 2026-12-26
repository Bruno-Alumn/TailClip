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
import urllib.error
import urllib.request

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
    check_hub(Path(folder))
