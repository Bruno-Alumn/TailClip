#!/usr/bin/env python3
"""Checks that the agents in clients/ keep every file they receive, also several of one name.

The Windows one is only checked where PowerShell (pwsh) is installed. Nothing is written outside a
temporary folder."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import importlib.util
import os
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent

POWERSHELL = r"""
$ErrorActionPreference = "Stop"
$DownloadsDir = $env:CHECK_DIR
$ast = [System.Management.Automation.Language.Parser]::ParseFile($env:CHECK_AGENT, [ref]$null, [ref]$null)
foreach ($f in $ast.FindAll({ $args[0] -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $true)) {
    if ($f.Name -in "Save-Received", "Get-Sha256Hex") { . ([scriptblock]::Create($f.Extent.Text)) }
}
foreach ($text in "one", "two", "two", "one", "three") {
    Split-Path -Leaf (Save-Received "screenshot.png" ([System.Text.Encoding]::ASCII.GetBytes($text)))
}
$DownloadsDir = "$DownloadsDir-outside/in"
Save-Received "../a" ([byte[]]@(1))
Split-Path -Leaf (Save-Received ".." ([byte[]]@(1)))
"""


def in_order(save):
    return [save(t) for t in ("one", "two", "two", "one", "three")]


NAMES = ["screenshot.png", "screenshot (2).png", "screenshot (2).png", "screenshot.png", "screenshot (3).png"]


def check(folder: Path, names: list):
    assert names == NAMES, names
    found = {p.name: p.read_text() for p in folder.iterdir()}
    assert found == {"screenshot.png": "one", "screenshot (2).png": "two", "screenshot (3).png": "three"}, found


def python_agent(name: str, tmp: Path):
    spec = importlib.util.spec_from_file_location(name, ROOT / "clients" / f"{name}.py")
    agent = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(agent)

    agent.DOWNLOADS_DIR = tmp / name
    check(agent.DOWNLOADS_DIR, in_order(lambda t: agent.save_received("screenshot.png", t.encode()).name))

    # Also twenty at once, on a file system with links and on one without.
    link = os.link

    def no_link(*_):
        raise PermissionError("no links here")

    def many(folder: str):
        agent.DOWNLOADS_DIR = tmp / folder
        with ThreadPoolExecutor(20) as pool:
            saved = list(pool.map(lambda i: agent.save_received("../a", str(i).encode()), range(20)))
        assert [p.read_text() for p in saved] == [str(i) for i in range(20)]
        assert len(list(agent.DOWNLOADS_DIR.iterdir())) == 20 and not (tmp / "a").exists()

    many(f"{name}-many")

    # What can't be read is another file, and what was cut off long ago goes.
    if os.getuid() != 0:
        locked = agent.DOWNLOADS_DIR / "locked"
        locked.write_bytes(b"1")
        locked.chmod(0)
        assert agent.save_received("locked", b"2").name == "locked (2)"
    old = agent.DOWNLOADS_DIR / f".{'0a' * 16}.part"
    old.touch()
    agent.save_received("b", b"")
    assert old.exists()
    os.utime(old, (1, 1))
    agent.save_received("b", b"")
    assert not old.exists()
    agent.DOWNLOADS_DIR = tmp / f"{name}-no-links"
    os.link = no_link
    try:
        check(agent.DOWNLOADS_DIR, in_order(lambda t: agent.save_received("screenshot.png", t.encode()).name))
        many(f"{name}-many-no-links")
    finally:
        os.link = link


def windows_agent(tmp: Path):
    folder = tmp / "windows"
    env = {**os.environ, "CHECK_DIR": str(folder), "CHECK_AGENT": str(ROOT / "clients" / "windows_agent.ps1")}
    out = subprocess.run(["pwsh", "-NoProfile", "-Command", POWERSHELL], env=env, check=True, stdout=subprocess.PIPE, text=True).stdout
    *names, outside, unnamed = out.splitlines()
    assert unnamed == "clip", unnamed
    check(folder, names)
    assert Path(outside) == tmp / "windows-outside" / "in" / "a" and Path(outside).exists(), outside


with tempfile.TemporaryDirectory() as d:
    for agent in ("linux_agent", "macos_agent"):
        python_agent(agent, Path(d))
        print(f"ok: {agent}.py")
    if shutil.which("pwsh"):
        windows_agent(Path(d))
        print("ok: windows_agent.ps1")
    else:
        print("skipped: windows_agent.ps1 (pwsh isn't installed)")
