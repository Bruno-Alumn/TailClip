#!/usr/bin/env python3
"""Runs the real Windows or Linux app against a second device (tailclipd) and copies and
pastes through the system's clipboard, as a person would.

    python3 scripts/app-check.py <TailClip app> <tailclipd> [folder for screenshots]

Everything stays on this computer: the app gets the address 127.0.0.2 and the daemon
127.0.0.1, with a made-up Tailscale status, a throwaway group and folders of their own.
It REPLACES WHAT IS ON THE CLIPBOARD, so it only runs in CI, or with TAILCLIP_APP_CHECK=1.
Windows needs nothing else; Linux needs an X server with a window manager, and xclip.
"""
import base64
import hashlib
import hmac
import json
import os
import pathlib
import platform
import queue
import re
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
import uuid
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

WINDOWS = os.name == "nt"
DAEMON = "http://127.0.0.1:8788"
APP = "http://127.0.0.2:8788"
# What a password manager puts next to a password on Linux.
SECRET = "x-kde-passwordManagerHint"


def png(width, height, rgb):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    rows = (b"\0" + bytes(rgb) * width) * height
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def png_size(data):
    return struct.unpack(">II", data[16:24]) if data[:8] == b"\x89PNG\r\n\x1a\n" else None


def near_all(path, colors):
    """How many pixels of a PNG have each color, or nearly, in a single pass."""
    with open(path, "rb") as f:
        data = f.read()
    width, height, _, kind = struct.unpack(">IIBB", data[16:26])
    n, packed, at = {2: 3, 6: 4}[kind], b"", 8
    while at < len(data):
        size, = struct.unpack(">I", data[at:at + 4])
        if data[at + 4:at + 8] == b"IDAT":
            packed += data[at + 8:at + 8 + size]
        at += 12 + size
    raw, long, above = zlib.decompress(packed), width * n, bytes(width * n)
    counts = {name: 0 for name in colors}
    items = list(colors.items())
    for y in range(height):
        start = y * (long + 1)
        how, row = raw[start], bytearray(raw[start + 1:start + 1 + long])
        if how == 2:
            row = bytearray((a + b) & 255 for a, b in zip(row, above))
        elif how == 1:
            for i in range(n, long):
                row[i] = (row[i] + row[i - n]) & 255
        elif how == 3:
            for i in range(long):
                left = row[i - n] if i >= n else 0
                row[i] = (row[i] + ((left + above[i]) >> 1)) & 255
        elif how == 4:
            for i in range(long):
                left, up, corner = (row[i - n], above[i], above[i - n]) if i >= n else (0, above[i], 0)
                p = left + up - corner
                pa, pb, pc = abs(p - left), abs(p - up), abs(p - corner)
                guess = left if pa <= pb and pa <= pc else (up if pb <= pc else corner)
                row[i] = (row[i] + guess) & 255
        rs, gs, bs = row[0::n], row[1::n], row[2::n]
        for name, (tr, tg, tb) in items:
            counts[name] += sum(1 for r, g, b in zip(rs, gs, bs) if abs(r - tr) + abs(g - tg) + abs(b - tb) < 24)
        above = row
    return counts


class Failed(Exception):
    pass


def until(what, done, seconds=15):
    end = time.monotonic() + seconds
    last = None
    while time.monotonic() < end:
        last = done()
        if last:
            return last
        time.sleep(0.1)
    raise Failed(f"never happened: {what}")


# ------------------------------------------------------------------ the system's clipboard

class WindowsClipboard:
    """Through PowerShell and .NET: another program than TailClip, like any app."""

    def run(self, script, **values):
        env = dict(os.environ, **{f"V_{k}": str(v) for k, v in values.items()})
        head = ("$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.Encoding]::UTF8;"
                "Add-Type -AssemblyName System.Windows.Forms,System.Drawing;"
                "$C=[Windows.Forms.Clipboard]; $D=New-Object Windows.Forms.DataObject;")
        r = subprocess.run(["powershell", "-NoProfile", "-STA", "-Command", head + script],
                           env=env, capture_output=True, timeout=60)
        if r.returncode:
            # Without a message, the code is all there is: Windows ended it.
            raise Failed(f"PowerShell ({r.returncode & 0xffffffff:#x}): " + (r.stderr or r.stdout).decode("utf-8", "replace"))
        return r.stdout.decode("utf-8").rstrip("\r\n")

    PUT = "$C::SetDataObject($D,$true,20,100)"

    def text(self):
        return self.run("[Console]::Write($C::GetText())").replace("\r\n", "\n")

    def set_text(self, text):
        self.run("$D.SetText($env:V_text);" + self.PUT, text=text)

    def html(self):
        html = self.run("[Console]::Write($C::GetText('Html'))")
        try:  # Windows PowerShell can take the UTF-8 for the system's old charset.
            return html.encode("cp1252").decode()
        except UnicodeError:
            return html

    def set_html(self, text, html):
        """As browsers do: what was copied, marked in a small page, behind where that is."""
        page = ("<html><body><!--StartFragment-->", html, "<!--EndFragment--></body></html>")
        at = [105]
        for part in page:
            at.append(at[-1] + len(part.encode()))
        head = "Version:0.9\r\nStartHTML:%010d\r\nEndHTML:%010d\r\nStartFragment:%010d\r\nEndFragment:%010d\r\n" % (at[0], at[3], at[1], at[2])
        self.run("$D.SetText($env:V_text);$D.SetData('HTML Format',[IO.MemoryStream][Text.Encoding]::UTF8.GetBytes($env:V_html));" + self.PUT, text=text, html=head + "".join(page))

    def set_secret(self, text):
        self.run("$D.SetText($env:V_text);$D.SetData('ExcludeClipboardContentFromMonitorProcessing',$true);" + self.PUT, text=text)

    def set_cells(self, text, path):
        self.run("$D.SetText($env:V_text);$D.SetImage([Drawing.Image]::FromFile($env:V_path));" + self.PUT, text=text, path=path)

    def set_picture(self, path):
        self.run("$D.SetImage([Drawing.Image]::FromFile($env:V_path));" + self.PUT, path=path)

    def picture_size(self):
        out = self.run("$i=$C::GetImage(); if($i){[Console]::Write(\"$($i.Width) $($i.Height)\")}")
        return tuple(map(int, out.split())) if out else None

    def set_file(self, path):
        self.set_files([path])

    def set_files(self, paths):
        self.run("$l=New-Object Collections.Specialized.StringCollection; $env:V_paths.Split('|')|%{[void]$l.Add($_)}; $D.SetFileDropList($l);" + self.PUT, paths="|".join(paths))

    def files(self):
        return [f for f in self.run("[Console]::Write(($C::GetFileDropList() -join '|'))").split("|") if f]

    def screenshot(self, path):
        self.run("$b=[Windows.Forms.Screen]::PrimaryScreen.Bounds; $i=New-Object Drawing.Bitmap $b.Width,$b.Height;"
                 "[Drawing.Graphics]::FromImage($i).CopyFromScreen($b.Location,[Drawing.Point]::Empty,$b.Size);"
                 "$i.Save($env:V_path)", path=path)

    def press(self, *keys):
        """Presses keys one after another, each as "ctrl+alt+v"."""
        self.run("""
            $k=Add-Type -PassThru -Name K -Namespace W -MemberDefinition '[DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint up, UIntPtr extra);'
            foreach ($together in $env:V_keys.Split(' ')) {
                $c=@($together.Split('+')|%{[byte]$_})
                foreach ($x in $c) { $k::keybd_event($x,0,0,[UIntPtr]::Zero) }
                [array]::Reverse($c)
                foreach ($x in $c) { $k::keybd_event($x,0,2,[UIntPtr]::Zero) }
                Start-Sleep -Milliseconds 300
            }""", keys=self.codes(keys))

    def codes(self, keys):
        codes = {**{c: ord(c.upper()) for c in "abcdefghijklmnopqrstuvwxyz"}, "shift": 0x10, "ctrl": 0x11, "alt": 0x12, "Up": 0x26, "Down": 0x28, "Return": 0x0D, "BackSpace": 0x08, "Delete": 0x2E, "Escape": 0x1B}
        return " ".join("+".join(str(codes[k]) for k in together.split("+")) for together in keys)

    def typed_into_a_window(self, *keys):
        """What a text field in an app of its own has in it after these keys were pressed there."""
        return self.run("""
            $k=Add-Type -PassThru -Name K -Namespace W -MemberDefinition '[DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint up, UIntPtr extra);'
            function Pump($ms) { $end=[DateTime]::Now.AddMilliseconds($ms); while ([DateTime]::Now -lt $end) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 10 } }
            $f=New-Object Windows.Forms.Form; $f.Text='Letter'; $f.StartPosition='Manual'; $f.Location='40,40'; $t=New-Object Windows.Forms.TextBox; $t.Width=250; $f.Controls.Add($t)
            # A key that does nothing: Windows lets an app come to the front that was used last.
            $k::keybd_event(0x87,0,0,[UIntPtr]::Zero); $k::keybd_event(0x87,0,2,[UIntPtr]::Zero)
            $f.Show(); $f.Activate(); [void]$t.Focus(); Pump 1000
            if ([Windows.Forms.Form]::ActiveForm -ne $f) { throw "the window with the text field isn't in front" }
            foreach ($together in $env:V_keys.Split(' ')) {
                $c=@($together.Split('+')|%{[byte]$_})
                foreach ($x in $c) { $k::keybd_event($x,0,0,[UIntPtr]::Zero) }
                Pump 100
                [array]::Reverse($c)
                foreach ($x in $c) { $k::keybd_event($x,0,2,[UIntPtr]::Zero) }
                Pump 1500
            }
            [Console]::Write($t.Text); $f.Close()""", keys=self.codes(keys))

    def clear_the_screen(self):
        """Closes what Windows shows a new user, such as its privacy settings on GitHub's ARM
        computers: it covers everything, takes the keys, and hides the taskbar. Once it is gone, a
        window comes up every now and then that wants to install WSL, and OneDrive, which nobody is
        signed in to, brings a hidden window to the front for an instant. Both take the keys, and
        the panel closes: from here on, systray.exe runs in their place, which does nothing."""
        self.run("""
            $first=Get-Process WWAHost,UserOOBEBroker -ErrorAction SilentlyContinue
            if (-not $first) { return }
            $at='HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\OOBE'
            [void](New-Item $at -Force); Set-ItemProperty $at DisablePrivacyExperience 1 -Type DWord
            foreach ($name in 'wsl.exe','OneDrive.exe') {
                $at="HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Image File Execution Options\\$name"
                [void](New-Item $at -Force); Set-ItemProperty $at Debugger systray.exe
            }
            $first | Stop-Process -Force -ErrorAction SilentlyContinue
            Get-Process OneDrive -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
            Start-Sleep 5""")
        self.press("Escape")  # The start menu opens then.

    def opens_at_login(self, value=None):
        """What Windows starts at login under TailClip's name, "" for nothing. A `value` replaces it."""
        return self.run("""
            $at='HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Run'
            if (-not (Test-Path $at)) { [void](New-Item $at) }
            [Console]::Write((Get-ItemProperty $at).TailClip)
            if ($env:V_value) { Set-ItemProperty $at TailClip $env:V_value }
            elseif ($env:V_change) { Remove-ItemProperty $at TailClip -ErrorAction SilentlyContinue }""",
                        value=value or "", change="" if value is None else "yes")

    def note_what_is_in_front(self, path):
        """Writes to `path` each window that comes to the front, and when: that one takes the keys.
        Windows tells of each, also of one that is gone again at once."""
        with open(path, "w") as f:
            return subprocess.Popen(["powershell", "-NoProfile", "-Command", """
                Add-Type -ReferencedAssemblies System.Windows.Forms -TypeDefinition '
                    using System; using System.Diagnostics; using System.Runtime.InteropServices; using System.Text;
                    public static class Front {
                        delegate void Told(IntPtr hook, uint what, IntPtr w, int obj, int child, uint thread, uint ms);
                        [DllImport("user32.dll")] static extern IntPtr SetWinEventHook(uint from, uint to, IntPtr module, Told told, uint pid, uint thread, uint flags);
                        [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint pid);
                        [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr w);
                        [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr w, StringBuilder s, int max);
                        [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr w, StringBuilder s, int max);
                        static Told told = Note;
                        static void Note(IntPtr hook, uint what, IntPtr w, int obj, int child, uint thread, uint ms) {
                            uint pid; GetWindowThreadProcessId(w, out pid);
                            StringBuilder title = new StringBuilder(100), kind = new StringBuilder(100);
                            GetWindowText(w, title, 100); GetClassName(w, kind, 100);
                            string name = "?"; try { name = Process.GetProcessById((int)pid).ProcessName; } catch { }
                            var late = Math.Max(0, unchecked(Environment.TickCount - (int)ms));  // The two clocks can differ by a moment.
                            Console.WriteLine("{0:HH:mm:ss.fff} {1} ({2}, thread {3}) \\"{4}\\" {5}{6}", DateTime.Now.AddMilliseconds(-late), name, pid, thread, title, kind, IsWindowVisible(w) ? "" : ", hidden");
                        }
                        public static void Watch() {
                            SetWinEventHook(3, 3, IntPtr.Zero, told, 0, 0, 0);  // EVENT_SYSTEM_FOREGROUND, of every process.
                            System.Windows.Forms.Application.Run();
                        }
                    }'
                [Front]::Watch()"""], stdout=f, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)

    def apps_are_light(self, value):
        """Sets Windows' light (1) or dark (0) mode for apps, or takes it away. Returns what it was."""
        return self.run("""
            $at='HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize'
            if (-not (Test-Path $at)) { [void](New-Item $at -Force) }
            [Console]::Write((Get-ItemProperty $at).AppsUseLightTheme)
            if ($env:V_value) { Set-ItemProperty $at AppsUseLightTheme ([int]$env:V_value) -Type DWord }
            else { Remove-ItemProperty $at AppsUseLightTheme -ErrorAction SilentlyContinue }""", value=value)

    def click(self, app, name, tab="", tray=False):
        """Clicks the button called `name` in a window of the process `app`, as a screen reader
        would. Before that, it picks the tab called `tab`, or clicks on the app's tray icon.
        Without a name, that is all.
        Returns False if Windows shows no tray icons."""
        return self.run("""
            Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
            $A=[Windows.Automation.AutomationElement]
            function Find($name) {
                $mine=New-Object Windows.Automation.PropertyCondition $A::ProcessIdProperty,([int]$env:V_app)
                # Not the label next to a switch, which has the same name.
                $text=New-Object Windows.Automation.PropertyCondition $A::ControlTypeProperty,([Windows.Automation.ControlType]::Text)
                $like=New-Object Windows.Automation.AndCondition (New-Object Windows.Automation.PropertyCondition $A::NameProperty,$name),(New-Object Windows.Automation.NotCondition $text)
                foreach ($w in $A::RootElement.FindAll('Children',$mine)) { $e=$w.FindFirst('Descendants',$like); if ($e) { return $e } }
            }
            function Wait($name) {
                foreach ($i in 1..50) { $e=Find $name; if ($e) { return $e }; Start-Sleep -Milliseconds 200 }
                throw "the app's windows have no $name"
            }
            if ($env:V_tray) {
                Add-Type -Name U -Namespace W -MemberDefinition '
                    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr p, IntPtr after, string c, IntPtr t);
                    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr w, out uint p);
                    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr w, uint m, IntPtr a, IntPtr b);
                    [StructLayout(LayoutKind.Sequential)] public struct Icon { public int size; public IntPtr window; public uint id; public Guid guid; }
                    [DllImport("shell32.dll")] public static extern int Shell_NotifyIconGetRect(ref Icon i, out Guid rect);'
                $i=New-Object 'W.U+Icon'
                $none=[IntPtr]::Zero; $w=$none; $p=[uint32]0
                do { $w=[W.U]::FindWindowEx($none,$w,'tray_icon_app',$none); [void][W.U]::GetWindowThreadProcessId($w,[ref]$p) } until ($w -eq $none -or $p -eq $env:V_app)
                if ($w -eq $none) { throw 'the app has no tray icon' }
                $i.size=[Runtime.InteropServices.Marshal]::SizeOf($i); $i.window=$w; $at=[Guid]::Empty
                # tray-icon keeps to itself which number it gave the icon: a low one.
                if (-not (1..16|?{ $i.id=$_; [W.U]::Shell_NotifyIconGetRect([ref]$i,[ref]$at) -eq 0 })) { [Console]::Write('no taskbar'); return }
                # What Explorer sends when the mouse button goes up over the icon (WM_LBUTTONUP).
                [void][W.U]::PostMessage($w,6002,[IntPtr]1,[IntPtr]0x202)
            }
            if ($env:V_tab) { (Wait $env:V_tab).GetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern).Select() }
            if (-not $env:V_name) { return }
            $e=Wait $env:V_name; $switch=$null
            if ($e.TryGetCurrentPattern([Windows.Automation.TogglePattern]::Pattern,[ref]$switch)) { $switch.Toggle() }
            else { $e.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke() }""",
                 app=app, name=name, tab=tab, tray="yes" if tray else "") != "no taskbar"


# What a Linux desktop in dark mode tells apps that ask, and nothing else of its portal.
DARK_PORTAL = """
from gi.repository import Gio, GLib
info = Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.freedesktop.portal.Settings">'
    '<method name="ReadOne"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>'
    '<signal name="SettingChanged"><arg type="s"/><arg type="s"/><arg type="v"/></signal></interface></node>').interfaces[0]
def call(bus, sender, path, interface, method, args, answer):
    if args.unpack() == ("org.freedesktop.appearance", "color-scheme"):
        answer.return_value(GLib.Variant("(v)", (GLib.Variant("u", 1),)))
    else:
        answer.return_dbus_error("org.freedesktop.portal.Error.NotFound", "not set")
Gio.bus_own_name(Gio.BusType.SESSION, "org.freedesktop.portal.Desktop", Gio.BusNameOwnerFlags.NONE,
    lambda bus, name: bus.register_object("/org/freedesktop/portal/desktop", info, call, None, None),
    lambda bus, name: print("ready", flush=True), lambda bus, name: print("no name", flush=True))
GLib.MainLoop().run()
"""


class X11Clipboard:
    def get(self, target):
        r = subprocess.run(["xclip", "-selection", "clipboard", "-o", "-t", target], capture_output=True, timeout=10)
        return r.stdout if r.returncode == 0 else b""

    def put(self, target, data):
        # xclip stays in the background as the clipboard's owner and would keep a pipe open.
        subprocess.run(["xclip", "-selection", "clipboard", "-i", "-t", target], input=data, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)

    def text(self):
        return self.get("UTF8_STRING").decode("utf-8", "replace")

    def set_text(self, text):
        self.put("UTF8_STRING", text.encode())

    def html(self):
        return self.get("text/html").decode("utf-8", "replace")

    set_secret = set_cells = set_html = None  # xclip offers one format at a time.

    def set_picture(self, path):
        with open(path, "rb") as f:
            self.put("image/png", f.read())

    def picture_size(self):
        return png_size(self.get("image/png"))

    def set_file(self, path):
        self.set_files([path])

    def set_files(self, paths):
        self.put("text/uri-list", "".join(f"file://{urllib.request.pathname2url(p)}\r\n" for p in paths).encode())

    def files(self):
        lines = self.get("text/uri-list").decode("utf-8", "replace").splitlines()
        return [urllib.request.url2pathname(line[len("file://"):]) for line in lines if line.startswith("file://")]

    def screenshot(self, path):
        if shutil.which("import"):
            subprocess.run(["import", "-window", "root", "PNG24:" + path], timeout=20)


class Hub:
    """As much of a 0.x hub as the app needs."""
    def __init__(self):
        self.listeners = listeners = []

        class Answers(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(self):
                self.send_response(200 if self.path.startswith("/api/events") else 404)
                self.end_headers()
                if not self.path.startswith("/api/events"):
                    return
                events = queue.Queue()
                listeners.append(events)
                try:
                    while (event := events.get()) is not None:
                        self.wfile.write(event)
                        self.wfile.flush()
                except OSError:
                    pass  # The app has gone.

            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length") or 0))
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b'{"ok": true}')

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Answers)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_port}"

    def says(self, text, device="Old PC"):
        item = {"id": uuid.uuid4().hex, "kind": "text", "text": text, "sha256": hashlib.sha256(text.encode()).hexdigest(), "device": device}
        for events in self.listeners:
            events.put(f"event: clip\ndata: {json.dumps(item)}\n\n".encode())

    def stop(self):
        for events in self.listeners:
            events.put(None)
        self.server.shutdown()


# ------------------------------------------------------------------ the two devices

class Check:
    def __init__(self, app, daemon, shots):
        self.app_path, self.daemon_path, self.shots = os.path.abspath(app), os.path.abspath(daemon), shots
        self.dir = tempfile.mkdtemp(prefix="tailclip-app-check-")
        self.clip = WindowsClipboard() if WINDOWS else X11Clipboard()
        self.running = []
        self.taskbar = True
        self.token = ""
        self.at_login = None

    def path(self, *parts):
        p = os.path.join(self.dir, *parts)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        return p

    def tailscale(self):
        """A stand-in for `tailscale status --json`, as the app's computer would see it."""
        status = {"Self": {"UserID": 1, "HostName": "App", "TailscaleIPs": ["127.0.0.2"]},
                  "Peer": {"a": {"UserID": 1, "HostName": "Daemon", "Online": True, "TailscaleIPs": ["127.0.0.1"]}}}
        with open(self.path("status.json"), "w") as f:
            json.dump(status, f)
        fake = self.path("tailscale.cmd" if WINDOWS else "tailscale")
        with open(fake, "w") as f:
            f.write('@type "%~dp0status.json"\n' if WINDOWS else '#!/bin/sh\ncat "$(dirname "$0")/status.json"\n')
        os.chmod(fake, 0o755)
        return fake

    def daemon(self, *args):
        env = dict(os.environ, TAILCLIP_P2P_DIR=self.path("daemon", ""), TAILCLIP_TAILSCALE="false",
                   TAILCLIP_NAME="Daemon", TAILCLIP_DISCOVER_SECS="1")
        return [self.daemon_path, *args], env

    def start(self):
        if WINDOWS:
            self.at_login = self.clip.opens_at_login()
        if WINDOWS and os.environ.get("CI"):
            self.clip.clear_the_screen()
        if WINDOWS:
            self.running.append(self.clip.note_what_is_in_front(self.path("in front.log")))
        cmd, env = self.daemon("init")
        invite = subprocess.run(cmd, env=env, capture_output=True, text=True, check=True).stdout.strip()
        self.daemon_log = open(self.path("daemon.log"), "w+")
        self.start_daemon()

        self.app_env = dict(os.environ, TAILCLIP_P2P_DIR=self.path("app", ""), TAILCLIP_TAILSCALE=self.tailscale(),
                            APPDATA=self.path("roaming", ""), LOCALAPPDATA=self.path("local", ""),
                            XDG_CONFIG_HOME=self.path("config", ""), XDG_CACHE_HOME=self.path("cache", ""),
                            XDG_RUNTIME_DIR=self.path("run", ""))
        os.chmod(self.app_env["XDG_RUNTIME_DIR"], 0o700)
        if not WINDOWS:  # Notes what the app opens instead of opening it.
            with open(self.path("bin", "xdg-open"), "w") as f:
                f.write(f'#!/bin/sh\nprintf %s "$1" > "{self.path("opened")}"\n')
            os.chmod(self.path("bin", "xdg-open"), 0o755)
            self.app_env["PATH"] = self.path("bin", "") + os.pathsep + self.app_env["PATH"]
        if WINDOWS:  # Ctrl+Alt+V opens the panel.
            with open(self.path("roaming", "TailClip", "app.json"), "w") as f:
                f.write('{"shortcut": 1}')
        self.app_env.pop("WAYLAND_DISPLAY", None)
        self.app_log = open(self.path("app.log"), "w+")
        started = time.monotonic()
        self.start_app("--join", invite)
        until("the devices find each other", lambda: any(p["online"] for p in self.status()["peers"]), 30)
        print(f"   connected {time.monotonic() - started:.1f} s after starting the app")
        if WINDOWS:
            # GitHub's ARM computers are still logging in while this runs: Windows would start a second
            # TailClip, without the settings of this check, and in the moment between two starts it
            # would take the place of the first.
            self.is_opened_at_login(self.clip.opens_at_login(""))

    def is_opened_at_login(self, entry):
        """An app that joins a group is from then on."""
        first, program, rest = (entry.split('"', 2) + ["", ""])[:3]
        if first or rest != " --background" or not os.path.exists(program) or not os.path.samefile(program, self.app_path):
            raise Failed(f"at login, Windows would start: {entry or 'nothing'}")

    def start_daemon(self):
        cmd, env = self.daemon("run")
        self.other = subprocess.Popen(cmd, env=env, stderr=self.daemon_log, stdout=self.daemon_log)
        self.running.append(self.other)
        until("the daemon answers", lambda: self.call(DAEMON, "/v1/hello") is not None)

    def start_app(self, *args):
        self.app = subprocess.Popen([self.app_path, *args], env=self.app_env, stderr=self.app_log, stdout=self.app_log)
        self.running.append(self.app)

    def key(self):
        if not self.token:
            with open(os.path.join(self.dir, "daemon", "group.key")) as f:
                raw = f.read().strip()
            key = base64.urlsafe_b64decode(raw + "=" * (-len(raw) % 4))
            self.token = hmac.new(key, b"tailclip-p2p-v1 request", hashlib.sha256).hexdigest()
        return self.token

    def call(self, base, path, body=None, raw=False, me=None):
        req = urllib.request.Request(base + path, headers={"X-TailClip-Key": self.key()})
        if me:
            req.add_header("X-TailClip-Peer", base64.urlsafe_b64encode(json.dumps(me).encode()).decode().rstrip("="))
        if body is not None:
            req.data = json.dumps(body).encode()
            req.add_header("Content-Type", "application/json")
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(req, timeout=10) as r:
                data = r.read()
        except OSError:
            return None
        return data if raw else json.loads(data or b"null") if data[:1] in b"{[n" else data

    def status(self):
        return self.call(DAEMON, "/local/status") or {"peers": [], "newest": None}

    def newest(self):
        return self.status()["newest"] or {}

    def send(self, **body):
        sent = self.call(DAEMON, "/local/send", body)
        if not sent or not any(r["ok"] for r in sent["results"]):
            raise Failed(f"the app didn't take the clip: {sent}")
        return sent["clip"]

    def copied_here(self, what, **like):
        return until(what, lambda: (lambda n: all(n.get(k) == v for k, v in like.items()) and n)(self.newest()))

    def screenshot(self, name):
        if self.shots:
            os.makedirs(self.shots, exist_ok=True)
            try:
                self.clip.screenshot(os.path.join(os.path.abspath(self.shots), name + ".png"))
            except (Failed, OSError, subprocess.SubprocessError) as e:
                print(f"   no screenshot: {e}")

    def stop(self):
        for p in reversed(self.running):
            p.kill()
            p.wait()
        if self.at_login is not None:
            try:
                self.clip.opens_at_login(self.at_login)
            except (Failed, OSError, subprocess.SubprocessError) as e:  # What failed before says more.
                print(f"::warning::app-check: what Windows starts at login wasn't put back ({self.at_login or 'nothing'}): {e}")

    # -------------------------------------------------------------- what is checked

    def text_arrives(self):
        text = "from the daemon, ünïcode ✓ 🐾\nsecond line"
        self.send(text=text)
        until("the text is on the clipboard", lambda: self.clip.text() == text)

    def text_leaves(self):
        text = "from the app, ünïcode ✓ 🐾"
        self.clip.set_text(text)
        self.copied_here("the daemon has the text", kind="text", text=text)

    def copy_right_after_a_clip(self):
        """What is copied just as a clip arrives is newer than it, and has to win everywhere."""
        for i in range(3):
            self.send(text=f"arriving {i}")
            self.clip.set_text(f"copied here {i}")
            self.copied_here("the copy made here is the newest", text=f"copied here {i}")
        time.sleep(1)
        if self.clip.text() != "copied here 2":
            raise Failed(f"the clipboard went back to {self.clip.text()!r}")

    def copied_in_an_app_that_hangs(self, target, data):
        """TailClip hears of this copy, and can't read it until the app goes on. Returns the app."""
        self.app.send_signal(signal.SIGSTOP)  # Or it could be quicker.
        self.clip.put(target, data)
        owner = int(subprocess.run(["pgrep", "-n", "-x", "xclip"], capture_output=True, check=True).stdout)
        os.kill(owner, signal.SIGSTOP)
        self.app.send_signal(signal.SIGCONT)
        time.sleep(0.5)
        return owner

    def older_clip(self, text, since):
        """Gives the app a clip that was copied on the daemon `since` then, and took until now."""
        me, data = self.call(DAEMON, "/v1/hello")["me"], text.encode()
        clip = {"id": uuid.uuid4().hex, "origin": me["id"], "origin_name": me["name"], "stamp": since, "kind": "text", "text": text,
                "size": len(data), "sha256": hashlib.sha256(data).hexdigest(), "created_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
        if not (self.call(APP, "/v1/clip", clip, me=me) or {}).get("accepted"):
            raise Failed("the app didn't take the clip")

    def now(self):
        """A stamp after everything that was copied so far."""
        time.sleep(0.05)
        return max(int(time.time() * 1000), self.call(APP, "/v1/hello")["clock"] + 1)

    def stays(self, what, there):
        until(what, there)
        time.sleep(1)
        if not there():
            raise Failed(f"not for long: {what}")

    def clip_arrives_before_a_copy_is_read(self):
        """Of the two, what is newer ends up on the clipboard, also if TailClip hasn't read it yet."""
        before = self.now()
        app = self.copied_in_an_app_that_hangs("UTF8_STRING", b"copied here just now")
        self.older_clip("copied there before", before)
        time.sleep(0.5)
        os.kill(app, signal.SIGCONT)
        self.copied_here("the copy made here is the newest", text="copied here just now")
        self.stays("it is on the clipboard", lambda: self.clip.text() == "copied here just now")

        app = self.copied_in_an_app_that_hangs("UTF8_STRING", b"copied here before")
        self.send(text="copied there just now")
        time.sleep(0.5)
        os.kill(app, signal.SIGCONT)
        self.stays("what came last is on the clipboard", lambda: self.clip.text() == "copied there just now")

        # An app that is gone before anyone could read its copy has left nothing on the clipboard.
        before = self.now()
        app = self.copied_in_an_app_that_hangs("UTF8_STRING", b"never seen")
        self.older_clip("instead of nothing", before)
        os.kill(app, signal.SIGKILL)
        until("nobody waits for that app", lambda: self.clip.text() == "instead of nothing", 5)
        self.stays("the clip is on the clipboard", lambda: self.clip.text() == "instead of nothing")

        # A password stays here, and on the clipboard. The clip is in the list.
        before = self.now()
        app = self.copied_in_an_app_that_hangs(SECRET, b"secret")
        self.older_clip("older than the password", before)
        time.sleep(0.5)
        os.kill(app, signal.SIGCONT)
        self.stays("the password is on the clipboard", lambda: self.clip.get(SECRET) == b"secret")
        if self.call(APP, "/v1/newest")["text"] != "older than the password":
            raise Failed("the clip isn't the newest in the app")
        self.send(text="newer than the password")
        self.stays("the next clip is on the clipboard", lambda: self.clip.text() == "newer than the password")

    def clip_arrives_right_after_a_password(self):
        """TailClip hasn't looked at the password yet when the clip is there."""
        for i in range(5):
            self.clip.put(SECRET, b"secret")
            until("the password is there", lambda: self.clip.get(SECRET) == b"secret")  # xclip returns before that.
            self.send(text=f"copied after password {i}")
            until("the clip is on the clipboard", lambda: self.clip.text() == f"copied after password {i}", 3)

    def file_arrives_while_a_copy_fails(self):
        """A large file that was copied here first goes away while it is read. That has nothing to do
        with the newer file that is on its way by then."""
        slow, wanted = self.path("goes away.mov"), self.path("wanted.bin")
        with open(slow, "wb") as f:
            f.write(b"goes away")
            f.truncate(1_900_000_000)
        with open(wanted, "wb") as f:
            f.write(os.urandom(100_000_000))
        fds = f"/proc/{self.app.pid}/fd"
        reads = lambda: any(os.path.realpath(os.path.join(fds, n)) == slow for n in os.listdir(fds))
        self.clip.set_file(slow)
        until("the app reads the large file", reads, 5)
        sending = threading.Thread(target=self.send, kwargs={"path": wanted})
        sending.start()
        until("the app knows of the newer one", lambda: (self.call(APP, "/v1/newest") or {}).get("name") == "wanted.bin", 5)
        self.other.send_signal(signal.SIGSTOP)
        try:
            if not reads():
                print("   this computer is too quick for it")
            os.truncate(slow, 10)
            until("the copy has failed", lambda: not reads(), 40)
            time.sleep(0.3)
        finally:
            self.other.send_signal(signal.SIGCONT)
        sending.join()
        until("the file is on the clipboard", lambda: [os.path.basename(f)[:6] for f in self.clip.files()] == ["wanted"], 30)
        os.remove(slow)

    def clips_from_a_hub(self):
        """A 0.x hub says what others copied, but not when."""
        hub, file = Hub(), next(f for n in ("tailclip", "TailClip") if os.path.exists(f := self.path("config", n, "app.json")))
        self.restart_with(file, hub_url=hub.url, hub_token="a" * 32)
        until("the app listens to the hub", lambda: hub.listeners)

        for i in range(3):  # Both arrive before the app has read what was copied before them.
            app = self.copied_in_an_app_that_hangs("UTF8_STRING", b"copied before")
            hub.says(f"first {i}")
            time.sleep(0.2)
            hub.says(f"second {i}")
            time.sleep(0.2)
            os.kill(app, signal.SIGCONT)
            self.stays("the later one is on the clipboard", lambda: self.clip.text() == f"second {i}")

        app = self.copied_in_an_app_that_hangs("UTF8_STRING", b"copied first")
        hub.says("arrives second")
        time.sleep(0.5)
        self.clip.set_text("copied last")
        os.kill(app, signal.SIGCONT)
        self.stays("what was copied last is on the clipboard", lambda: self.clip.text() == "copied last")

        before = self.now()
        app = self.copied_in_an_app_that_hangs(SECRET, b"secret")
        self.older_clip("older than the password", before)
        time.sleep(0.1)
        hub.says("older than the password", device="Daemon")  # It had it from the daemon as well.
        time.sleep(0.2)
        os.kill(app, signal.SIGCONT)
        self.stays("the password is on the clipboard", lambda: self.clip.get(SECRET) == b"secret")

        self.clip.set_text("copied here")
        self.copied_here("the daemon has it", text="copied here")
        self.clip.put(SECRET, b"secret")
        time.sleep(0.5)
        hub.says("copied here", device="Daemon")  # Which has passed it on.
        self.stays("the password is still on the clipboard", lambda: self.clip.get(SECRET) == b"secret")
        hub.says("the next one")
        until("the next one is on the clipboard", lambda: self.clip.text() == "the next one")
        self.restart_with(file, hub_url=None, hub_token=None)
        hub.stop()

    def restart_with(self, file, **settings):
        self.app.kill()
        self.app.wait()
        with open(file, encoding="utf-8") as f:
            before = json.load(f)
        with open(file, "w", encoding="utf-8") as f:
            json.dump({**before, **settings}, f)
        self.start_app()
        until("the app answers", lambda: self.call(APP, "/v1/hello"))
        until("the devices find each other", lambda: any(p["online"] for p in self.status()["peers"]), 30)

    def clip_arrives_while_a_file_is_hashed(self):
        """A large file isn't the newest clip until then."""
        path = self.path("takes a while.mov")
        with open(path, "wb") as f:
            f.write(b"takes a while")
            f.truncate(1_900_000_000)
        before = self.now()
        self.clip.set_file(path)
        time.sleep(0.2)
        if not self.newest().get("name"):  # Or this computer is too quick for it.
            self.older_clip("copied before the file", before)
        until("the file is the newest", lambda: self.newest().get("name") == os.path.basename(path), 90)
        self.stays("the file is on the clipboard", lambda: self.clip.files() == [path])
        os.truncate(path, 1_800_000_000)
        self.clip.set_file(path)
        time.sleep(0.2)
        self.send(text="copied after the file")
        self.stays("the newer clip is on the clipboard", lambda: self.clip.text() == "copied after the file")
        os.remove(path)

    def file_arrives_before_a_copy_is_read(self):
        """The file was copied first, and its device was away for a while."""
        clip = self.cut_off("slow to come.bin")
        self.other.kill()
        self.other.wait()
        self.start_app()
        until("the app answers", lambda: self.call(APP, "/v1/hello"))
        time.sleep(2)  # It has asked for the file by then.
        app = self.copied_in_an_app_that_hangs("UTF8_STRING", b"copied after the file")
        self.daemon_is_back()
        # It goes on the clipboard right after it was saved. TailClip gives up on the app after 10 s.
        downloads, end = pathlib.Path.home() / "Downloads" / "TailClip", time.monotonic() + 8
        while not any(hashlib.sha256(f.read_bytes()).hexdigest() == clip["sha256"] for f in downloads.glob("slow to come*")) and time.monotonic() < end:
            time.sleep(0.1)
        time.sleep(0.5)
        os.kill(app, signal.SIGCONT)
        self.copied_here("the copy made here is the newest", text="copied after the file")
        self.stays("it is on the clipboard", lambda: self.clip.text() == "copied after the file")
        until("the devices find each other", lambda: any(p["online"] for p in self.status()["peers"]), 30)

    def received_text_is_not_sent_back(self):
        clip = self.send(text="only once")
        until("the text is on the clipboard", lambda: self.clip.text() == "only once")
        time.sleep(1)
        if self.newest().get("id") != clip["id"]:
            raise Failed("the app sent back what it had just received")

    def formatted_text_arrives(self):
        self.send(text="a bold €", html="a <b>bold</b> €")
        until("the text is on the clipboard", lambda: self.clip.text() == "a bold €")
        try:
            until("its formatting is too", lambda: "a <b>bold</b> €" in self.clip.html())
        except Failed as e:
            raise Failed(f"{e}, but {self.clip.html()!r}")

    def formatted_text_leaves(self):
        self.clip.set_html("a red €", "a <i>red</i> €")
        self.copied_here("the text", kind="text", text="a red €")
        html = self.newest().get("html")
        if html != "<html><body>a <i>red</i> €</body></html>":
            raise Failed(f"its formatting arrived as {html!r}")

    def clip_for_this_computer_only(self):
        """It goes on the clipboard, and what the app tells the others stays as it was."""
        before = self.send(text="for all devices")
        until("the text is on the clipboard", lambda: self.clip.text() == "for all devices")
        name = next(p["name"] for p in self.status()["peers"] if p["online"])
        self.call(DAEMON, "/local/send", {"text": "for this one only", "to": name})
        until("the given text is on the clipboard", lambda: self.clip.text() == "for this one only")
        time.sleep(1)
        told = self.call(APP, "/v1/newest")
        if told["id"] != before["id"] or self.newest()["id"] != before["id"]:
            raise Failed(f"the app passed it on: {told}")

    def picture_arrives(self):
        path = self.path("from daemon.png")
        with open(path, "wb") as f:
            f.write(png(64, 48, (200, 30, 90)))
        self.send(path=path)
        until("the picture is on the clipboard", lambda: self.clip.picture_size() == (64, 48))
        # File managers paste files only.
        there = lambda: [f for f in self.clip.files() if os.path.basename(f) == "from daemon.png" and f != path]
        with open(until("the picture can be pasted as a file", there)[0], "rb") as a, open(path, "rb") as b:
            if a.read() != b.read():
                raise Failed("the picture's file arrived damaged")
        # A screenshot never was a file, and some apps would paste it as an attachment or a path.
        shot = self.path("Screenshot 2026-12-25 at 08.09.10.png")
        with open(shot, "wb") as f:
            f.write(png(70, 50, (30, 90, 200)))
        self.send(path=shot)
        until("the screenshot is on the clipboard", lambda: self.clip.picture_size() == (70, 50))
        if self.clip.files():
            raise Failed("the screenshot is a file on the clipboard")

    def picture_leaves(self):
        path = self.path("from app.png")
        with open(path, "wb") as f:
            f.write(png(80, 60, (20, 130, 90)))
        self.clip.set_picture(path)
        clip = self.copied_here("the daemon has the picture", kind="image", origin_name=self.name())
        if png_size(self.call(APP, f"/v1/blob/{clip['sha256']}", raw=True) or b"") != (80, 60):
            raise Failed("the app doesn't hand out the picture it announced")

    def file_arrives(self):
        path = self.path("notes für dich.txt")
        with open(path, "wb") as f:
            f.write(os.urandom(3_000_000))
        self.send(path=path)

        def there():
            got = (self.clip.files() or [""])[0]
            return os.path.isfile(got) and got != path and got
        got = until("the file is on the clipboard", there)
        with open(path, "rb") as a, open(got, "rb") as b:
            if a.read() != b.read():
                raise Failed("the file arrived damaged")
        if os.path.basename(got) != os.path.basename(path):
            raise Failed(f"the file is called {got}")
        time.sleep(1)
        self.screenshot("file arrived")
        # GitHub's ARM PCs are still at Windows' first screens, and their tray takes no icons.
        if WINDOWS and platform.machine() == "AMD64":
            with open(self.path("app.log"), encoding="utf-8", errors="replace") as f:
                if "no notification" in f.read():
                    raise Failed("Windows showed no notification")

    def click_on_a_notification_shows_the_file(self):
        path = self.path("tickets.pdf")
        with open(path, "wb") as f:
            f.write(os.urandom(1000))
        subprocess.run(["dunstctl", "close-all"], check=True)
        self.send(path=path)

        def shown():
            count = subprocess.run(["dunstctl", "count", "displayed"], capture_output=True, text=True, check=True).stdout
            return int(count or 0) > 0
        until("a notification appears", shown)
        self.screenshot("notification")
        subprocess.run(["dunstctl", "action"], check=True)

        def opened():
            if os.path.exists(self.path("opened")):
                with open(self.path("opened"), encoding="utf-8") as f:
                    return f.read()
        folder = until("the click opens something", opened)
        if not os.path.exists(os.path.join(folder, "tickets.pdf")):
            raise Failed(f"the click opened {folder}")

    def file_leaves(self):
        path = self.path("report 1.bin")
        data = os.urandom(200_000)
        with open(path, "wb") as f:
            f.write(data)
        self.clip.set_file(path)
        clip = self.copied_here("the daemon has the file", kind="file", name="report 1.bin")
        if self.call(APP, f"/v1/blob/{clip['sha256']}", raw=True) != data:
            raise Failed("the app doesn't hand out the file it announced")

    def several(self, folder):
        """Two files and a folder with a file of 200 kB in a folder of its own."""
        data = os.urandom(200_000)
        paths = [self.path(folder, "notes für dich.txt"), self.path(folder, "Photos"), self.path(folder, "b.bin")]
        with open(paths[0], "wb") as f:
            f.write(folder.encode())
        with open(self.path(folder, "Photos", "Tag 1", "eins.bin"), "wb") as f:
            f.write(data)
        with open(paths[2], "wb") as f:
            f.write(b"")
        return paths, data

    def folder_holds(self, folder, data):
        inside = os.path.join(folder, "Tag 1", "eins.bin")
        if not os.path.isfile(inside):
            raise Failed(f"{folder} came without what was in it")
        with open(inside, "rb") as f:
            if f.read() != data:
                raise Failed("a file in the folder arrived damaged")

    def several_files_leave(self):
        paths, data = self.several("leaving")
        self.clip.set_files(paths)
        self.copied_here("the daemon has all of it", kind="file", items=3, name="notes für dich.txt and 2 more.zip")
        there = os.path.join(self.dir, "daemon", "files")
        until("the daemon has unpacked it", lambda: os.path.isfile(os.path.join(there, "b.bin")))
        self.folder_holds(os.path.join(there, "Photos"), data)

    def several_files_arrive(self):
        paths, data = self.several("arriving")
        clip, got = self.arrives_together(paths)
        # An earlier check left a file of the first one's name, which has to stay.
        with open(got[0], "rb") as f:
            if f.read() != b"arriving" or not re.fullmatch(r"notes für dich \(\d+\)\.txt", os.path.basename(got[0])):
                raise Failed(f"the first file is {got[0]}")
        self.folder_holds(got[1], data)
        time.sleep(1.5)
        if self.newest().get("id") != clip["id"]:
            raise Failed("the app sent back what it had just received")
        # From here on it's a copy like any other.
        self.clip.set_files(got[1:2])
        self.copied_here("a folder alone leaves too", kind="file", items=1, name=os.path.basename(got[1]) + ".zip")

    def arrives_together(self, paths):
        """The clip and where its files are. The check before may have left as many on the clipboard."""
        before = self.clip.files()
        clip = self.send(paths=paths)
        return clip, until("all of it is on the clipboard", lambda: (lambda f: len(f) == len(paths) and f != before and f[0] not in paths and f)(self.clip.files()))

    def edited_files_leave(self):
        """Received, changed and copied again: the others want the change."""
        paths, _ = self.several("editing")
        _, got = self.arrives_together(paths)
        with open(os.path.join(got[1], "Tag 1", "eins.bin"), "ab") as f:
            f.write(b"one more line")
        self.clip.set_files(got)
        self.copied_here("the daemon has the change", kind="file", items=3, origin_name=self.name())

    def cut_off_file_arrives_after_a_restart(self):
        """The app ended when it had half of a file."""
        clip = self.cut_off("cut off.bin")
        with open(self.path("cut off.bin"), "rb") as f:
            whole = f.read()
        blobs = self.path("local", "TailClip", "blobs") if WINDOWS else self.path("cache", "tailclip", "blobs")
        os.makedirs(blobs, exist_ok=True)
        half = os.path.join(blobs, clip["sha256"] + ".part")
        with open(half, "wb") as f:
            f.write(whole[:len(whole) // 2])
        self.start_app()
        until("the file is on the clipboard", lambda: [os.path.basename(f) for f in self.clip.files()] == ["cut off.bin"], 30)
        with open(self.clip.files()[0], "rb") as f:
            if f.read() != whole:
                raise Failed("the file arrived damaged")
        if os.path.exists(half):
            raise Failed("the half of the file is still there")
        # Back to where the other checks begin.
        until("the devices find each other", lambda: any(p["online"] for p in self.status()["peers"]), 30)

    def late_file_arrives_with_its_device(self):
        """The device that has a file went to sleep right after the copy."""
        self.cut_off("late.bin")
        self.other.kill()
        self.other.wait()
        self.start_app()
        # The app has tried after 5 and 15 seconds by then. The next time would be a minute later.
        time.sleep(24)
        if [os.path.basename(f) for f in self.clip.files()] == ["late.bin"]:
            raise Failed("the file came from nowhere")
        self.daemon_is_back()
        until("the file is on the clipboard", lambda: [os.path.basename(f) for f in self.clip.files()] == ["late.bin"], 10)
        until("the devices find each other", lambda: any(p["online"] for p in self.status()["peers"]), 30)

    def daemon_is_back(self):
        self.start_daemon()
        # What a device says when it is back. The daemon has no Tailscale address to say it from.
        me = dict(self.call(DAEMON, "/v1/hello")["me"], addr=DAEMON.removeprefix("http://"))
        if not self.call(APP, "/v1/hello", me=me):
            raise Failed("the app didn't answer the hello")

    def cut_off(self, name):
        """Leaves the app ended, knowing of a file that it doesn't have."""
        self.app.kill()
        self.app.wait()
        path = self.path(name)
        with open(path, "wb") as f:
            f.write(os.urandom(500_000))
        self.call(DAEMON, "/local/send", {"path": path})
        clip = self.copied_here("the daemon's own clip", name=name)
        def daemon_saved():
            try:
                with open(self.path("daemon", "state.json"), encoding="utf-8") as f:
                    st = json.load(f)
                with open(self.path("daemon", "newest.json"), encoding="utf-8") as f:
                    nw = json.load(f)
                return (
                    isinstance(nw, dict) and nw.get("sha256") == clip["sha256"]
                    and any(isinstance(b, list) and b and b[0] == clip["sha256"] for b in st.get("blobs", []))
                )
            except (OSError, ValueError):
                return False
        until("the daemon saved its clip", daemon_saved)
        file = self.path("app", "state.json")
        with open(file, encoding="utf-8") as f:
            state = json.load(f)
        state.pop("newest", None)
        with open(file, "w", encoding="utf-8") as f:
            json.dump(dict(state, clock=clip["stamp"]), f)
        with open(self.path("app", "newest.json"), "w", encoding="utf-8") as f:
            json.dump(clip, f)
        return clip

    def large_file_waits(self):
        """A file too large to come unasked is announced both ways, and fetched by nobody."""
        path = self.path("large.mov")
        with open(path, "wb") as f:
            f.write(b"theirs")
            f.truncate(150_000_001)
        self.send(path=path)
        here = lambda: [os.path.basename(f) for f in self.clip.files()] == ["large.mov"]
        time.sleep(3)
        if here():
            raise Failed("the large file was fetched without being asked for")
        self.screenshot("large file waits")
        can_click = WINDOWS or shutil.which("gdbus")
        if WINDOWS:
            # GitHub's ARM computers stop at the first question of a new Windows, before the taskbar.
            can_click = self.taskbar = self.clip.click(self.app.pid, "Download", tray=True)
            if not can_click:
                print("::warning::app-check: Windows shows no tray icons here, so Download wasn't clicked")
            self.screenshot("large file is asked for")
        elif can_click:
            self.click_in_the_tray_menu("Download “large.mov, 151 MB”")
        if can_click:
            until("the file that was asked for is on the clipboard", here, 60)
            if os.path.getsize(self.clip.files()[0]) != 150_000_001:
                raise Failed("the large file arrived cut off")
            if WINDOWS:
                self.clip.press("Escape")  # The panel stays open, for the next click.
        path = self.path("my large.mov")
        with open(path, "wb") as f:
            f.write(b"mine")
            f.truncate(150_000_001)
        self.clip.set_file(path)
        self.copied_here("the daemon knows of the large file", kind="file", name="my large.mov", size=150_000_001)

    def click_in_the_tray_menu(self, label):
        """As the desktop does it: over D-Bus, with the item's number."""
        menu = ["gdbus", "call", "--session", "--dest", f"org.kde.StatusNotifierItem-{self.app.pid}-1", "--object-path", "/MenuBar", "--method"]

        def item():
            r = subprocess.run([*menu, "com.canonical.dbusmenu.GetLayout", "--", "0", "-1", "[]"], capture_output=True, text=True)
            found = re.search(r"\((\d+), \{[^{}]*'label': <'" + re.escape(label) + "'>", r.stdout)
            self.menu = r.stdout or r.stderr
            return found and found.group(1)
        try:
            number = until(f"the tray menu has “{label}”", item, 5)
        except Failed as e:
            raise Failed(f"{e}; it is {self.menu}") from None
        subprocess.run([*menu, "com.canonical.dbusmenu.Event", "--", number, "clicked", "<0>", "0"], check=True, capture_output=True)

    def pictures_show_in_the_list(self):
        """Each in its row: one that arrived, one that was copied here, and one that was a file here."""
        colors = {"arrived": (240, 120, 10), "copied": (60, 200, 80), "a file": (150, 30, 200)}
        for name, rgb in colors.items():
            with open(self.path(name + ".png"), "wb") as f:
                f.write(png(300, 200, rgb))
        self.send(path=self.path("arrived.png"))
        until("the picture is on the clipboard", lambda: self.clip.picture_size() == (300, 200))
        self.clip.set_picture(self.path("copied.png"))
        self.copied_here("the daemon has the copied picture", kind="image", origin_name=self.name())
        self.clip.set_file(self.path("a file.png"))
        self.copied_here("the daemon has the picture that is a file", kind="image", name="a file.png")
        self.send(text="what came after the pictures")
        until("the text is on the clipboard", lambda: self.clip.text() == "what came after the pictures")
        if WINDOWS and not self.taskbar:
            return
        had_shots = self.shots
        self.shots = self.shots or self.dir
        shot = os.path.join(self.shots, "panel with pictures.png")
        try:
            if os.path.exists(shot):
                os.remove(shot)
            self.panel_takes("panel with pictures", "Down", "Escape")
            if not os.path.exists(shot):
                print("::warning::app-check: no screenshot, so nobody looked at the pictures")
                return
            # 30 by 30 logical pixels (scaled at HiDPI), without the corners and the edge.
            there = near_all(shot, colors)
            counts = list(there.values())
            if not all(700 <= n <= 5000 for n in counts) or max(counts) > min(counts) * 1.4:
                raise Failed(f"so many pixels have the pictures' colors: {there}")
        finally:
            self.shots = had_shots

    def older_clip_is_chosen_with_the_keyboard(self):
        """The panel opens without a click, and the arrow keys and Enter copy the clip before the latest."""
        for text in ("the budget", "an older clip", "the latest clip"):
            self.send(text=text, html=f"<b>{text}</b>")
            until(f"“{text}” is on the clipboard", lambda: self.clip.text() == text)
        if WINDOWS and not self.taskbar:
            print("::warning::app-check: what covers the screen takes the keys, so they weren't pressed")
            return
        def one_more():
            self.send(text="one more clip")
            until("the clip in between is on the clipboard", lambda: self.clip.text() == "one more clip")
            time.sleep(1)
        # The clip that was reached stays chosen, though the rows move down before Enter.
        self.panel_takes("panel opened with keys", "Down", "Return", meanwhile=one_more)
        until("the older clip is on the clipboard", lambda: self.clip.text() == "an older clip")
        self.copied_here("the daemon has the older clip again", kind="text", text="an older clip", html="<b>an older clip</b>")
        # Found by typing, and without its formatting.
        self.panel_takes("panel with a search", *"budgx", "BackSpace", "shift+Return", before_the_last="panel found a clip")
        until("the clip that was found is on the clipboard", lambda: self.clip.text() == "the budget")
        if "<b>" in self.clip.html() or "html" in self.copied_here("the daemon has it too", kind="text", text="the budget"):
            raise Failed("the formatting is still there")

    def arrows_go_through_the_panel(self):
        """Above the recent clips is “Clear”, and below them the menu: the arrow keys go there and back."""
        for text in ("first stop", "second stop", "third stop"):
            self.send(text=text)
            until(f"“{text}” is on the clipboard", lambda: self.clip.text() == text)
        if WINDOWS and not self.taskbar:
            return
        self.panel_takes("panel before the arrows", "Down", "Up", "Down", "Return")
        until("the first row is on the clipboard, reached again from “Clear”", lambda: self.clip.text() == "second stop")
        # Only these three are in the list then. Down from the last one is the menu, and up from there the last one.
        self.panel_takes("panel before the menu", *"stop", "Down", "Down", "Down", "Down", "Up", "Return", before_the_last="panel back from the menu")
        until("the last row is on the clipboard, reached again from the menu", lambda: self.clip.text() == "first stop")
        # Up from the top is the end of the menu, and down from there the top again.
        self.panel_takes("panel before going around", "Up", "Down", "Down", "Return")
        until("the first row is on the clipboard, reached by way of the end", lambda: self.clip.text() == "second stop")

    def older_clip_is_removed(self):
        """Delete takes the chosen clip off the list, and the next one is chosen."""
        for text in ("what came before", "a secret", "something harmless"):
            self.send(text=text)
            until(f"“{text}” is on the clipboard", lambda: self.clip.text() == text)
        if WINDOWS and not self.taskbar:
            return
        self.panel_takes("panel before removing", "Down", "Delete", "Return", before_the_last="panel without the removed clip")
        until("the one below it is on the clipboard", lambda: self.clip.text() == "what came before")

    def pinned_text_stays_at_the_top(self):
        for text in ("my address", "what came after"):
            self.send(text=text)
            until(f"“{text}” is on the clipboard", lambda: self.clip.text() == text)
        if WINDOWS and not self.taskbar:
            return
        self.panel_takes("panel before pinning", "Down", "ctrl+p", "Escape", before_the_last="panel with a pinned text")
        for text in ("newer", "newest"):
            self.send(text=text)
            until(f"“{text}” is on the clipboard", lambda: self.clip.text() == text)
        self.panel_takes("panel with a pinned text and newer ones", "Down", "Return")
        until("the pinned text is on the clipboard", lambda: self.clip.text() == "my address")

    def chosen_clip_is_pasted(self):
        """With that setting on, into the text field where the keys were pressed that opened the panel."""
        if not self.taskbar:
            print("::warning::app-check: what covers the screen takes the keys, so nothing was pasted")
            return
        self.clip.click(self.app.pid, "Settings…", tray=True)
        self.clip.click(self.app.pid, "Paste the clip you choose", tab="General")
        self.screenshot("settings")
        for text in ("dear all", "the latest one"):
            self.send(text=text)
            until(f"“{text}” is on the clipboard", lambda: self.clip.text() == text)
        got = self.clip.typed_into_a_window("ctrl+alt+v", "Return", "ctrl+alt+v", "Down", "shift+Return")
        if got != "the latest onedear all":
            raise Failed(f"the text field has “{got}” in it")

    def panel_takes(self, name, *keys, before_the_last=None, meanwhile=None):
        """Opens the panel without a click and presses keys in it. `meanwhile` happens before the last one."""
        if WINDOWS:
            self.clip.press("ctrl+alt+v")
            press = self.clip.press
        else:
            subprocess.run([self.app_path, "--panel"], env=self.app_env, timeout=20, check=True)
            press = lambda *keys: subprocess.run(["xdotool", "key", "--delay", "300", *keys], check=True, timeout=20)
        time.sleep(2)
        self.screenshot(name)
        press(*keys[:-1])
        if meanwhile:
            meanwhile()
        if before_the_last:
            self.screenshot(before_the_last)
        press(keys[-1])

    def password_stays(self):
        before = self.newest().get("id")
        self.clip.set_secret("a password")
        time.sleep(2)
        if self.newest().get("id") != before:
            raise Failed("something marked as private was sent")

    def app_that_was_turned_off_keeps_its_copies(self):
        if not self.taskbar:
            print("::warning::app-check: the settings can't be opened here, so no app was turned off")
            return
        self.clip.set_text("from an app that sends")
        self.copied_here("the daemon has the text", text="from an app that sends")
        me = self.clip.run("[Console]::Write((Get-Process -Id $PID).MainModule.FileVersionInfo.FileDescription.Trim())")
        self.clip.click(self.app.pid, "Settings…", tray=True)
        self.clip.click(self.app.pid, me, tab="General")
        self.screenshot("app turned off")
        self.clip.set_text("this stays here")
        time.sleep(3)
        if self.newest().get("text") != "from an app that sends":
            raise Failed("it was sent nevertheless")
        self.clip.click(self.app.pid, me, tab="General")
        self.clip.set_text("and this doesn't")
        self.copied_here("the daemon has the text again", text="and this doesn't")

    def cells_are_text(self):
        path = self.path("cells.png")
        with open(path, "wb") as f:
            f.write(png(90, 20, (255, 255, 255)))
        self.clip.set_cells("Total\t42", path)
        self.copied_here("cells copied with a picture arrive as text", kind="text", text="Total\t42")

    def long_text(self):
        text = "0123456789abcdef" * 200_000  # 3.2 MB
        self.send(text=text)
        until("a long text is on the clipboard", lambda: self.clip.text() == text, 30)

    def second_start_shows_the_window(self):
        again = subprocess.run([self.app_path], env=self.app_env, timeout=20)
        if again.returncode or self.app.poll() is not None:
            raise Failed("starting the app again didn't leave the first one running")
        time.sleep(3)
        self.screenshot("settings")

    def leaves_the_group(self):
        """Nothing of it stays, and the app isn't opened at login any more, until it joins again."""
        def settings():
            subprocess.run([self.app_path], env=self.app_env, timeout=20, check=True)
        settings()
        self.clip.click(self.app.pid, "Open at login", tab="General")
        until("the app opens at login again", self.clip.opens_at_login)
        self.is_opened_at_login(self.clip.opens_at_login())
        self.clip.click(self.app.pid, "Leave group…", tab="Devices")
        self.clip.click(self.app.pid, "Leave group")
        until("the app has ended", lambda: self.app.poll() is not None, 10)
        if self.app.returncode:
            raise Failed(f"it ended with {self.app.returncode}")
        if self.clip.opens_at_login():
            raise Failed("the app still opens at login")
        if os.path.exists(self.path("app", "group.key")):
            raise Failed("the group's key is still there")
        # A key that can't be read isn't one that isn't there: the app waits for it.
        key = self.path("app", "group.key")
        def key_is(text):
            with open(key, "w") as f:
                f.write(text)
        half = "half of a k"
        with open(self.path("daemon", "group.key")) as f:
            whole = f.read()
        key_is(half)
        self.start_app()
        time.sleep(3)
        self.screenshot("welcome without its key")
        key_is(whole)
        until("the app is back in its group", lambda: self.call(APP, "/v1/hello"), 40)
        until("the app opens at login again", self.clip.opens_at_login)
        # Nor does someone in a hurry replace one that can be read again.
        self.app.kill()
        self.app.wait()
        key_is(half)
        self.start_app()
        time.sleep(3)
        key_is(whole)
        self.clip.click(self.app.pid, "This is my first device")
        until("the app is back in its group at once", lambda: self.call(APP, "/v1/hello"), 10)
        with open(key) as f:
            if f.read() != whole:
                raise Failed("the group's key was replaced")
        time.sleep(1)
        self.screenshot("welcome back in the group")
        # Whoever doesn't want it opened at login isn't asked again by the next group.
        self.clip.opens_at_login("")
        settings()
        self.clip.click(self.app.pid, "Leave group…", tab="Devices")
        self.clip.click(self.app.pid, "Leave group")
        until("the app has ended again", lambda: self.app.poll() is not None, 10)
        key_is(whole)
        self.start_app()
        until("the app is in a group again", lambda: self.call(APP, "/v1/hello"))
        time.sleep(1)
        if self.clip.opens_at_login():
            raise Failed("the app opens at login, though that was off")
        until("the devices find each other", lambda: any(p["online"] for p in self.status()["peers"]), 30)

    def dark_mode(self):
        """The same screens on a dark desktop, to look at."""
        if WINDOWS:
            before = self.clip.apps_are_light(0)
        else:
            portal = subprocess.Popen(["/usr/bin/python3", "-c", DARK_PORTAL], stdout=subprocess.PIPE, text=True)
            self.running.append(portal)
            if portal.stdout.readline().strip() != "ready":
                raise Failed("the stand-in for the desktop's portal didn't start")
        try:
            self.app.kill()
            self.app.wait()
            self.start_app()
            until("it answers again", lambda: self.call(APP, "/v1/hello"))
            until("the devices find each other", lambda: any(p["online"] for p in self.status()["peers"]), 30)
            picture = self.path("dark.png")
            with open(picture, "wb") as f:
                f.write(png(320, 200, (40, 120, 200)))
            self.send(path=picture)
            for text in ("https://example.com/a/page", "Bring the blue folder on Friday, please"):
                self.send(text=text)
                until(f"“{text}” is on the clipboard", lambda: self.clip.text() == text)
            if self.taskbar if WINDOWS else shutil.which("xdotool"):
                self.panel_takes("dark panel", "Down", "Escape", before_the_last="dark panel with a clip chosen")
            subprocess.run([self.app_path], env=self.app_env, timeout=20, check=True)
            time.sleep(3)
            self.screenshot("dark settings")
            if WINDOWS:
                for tab in ("Devices", "General"):
                    self.clip.click(self.app.pid, "", tab=tab)
                    time.sleep(1)
                    self.screenshot(f"dark settings, {tab}")
        finally:
            if WINDOWS:
                self.clip.apps_are_light(before)

    def removed_device_comes_back_by_itself(self):
        """The other device goes away, is taken off the list, and turns up again."""
        def known():
            with open(self.path("app", "state.json"), encoding="utf-8") as f:
                return [p["name"] for p in json.load(f)["peers"]]
        if known() != ["Daemon"]:
            raise Failed(f"the app knows {known()}")
        self.other.kill()
        self.other.wait()
        self.clip.set_text("nobody is there to take this")  # Which is how the app notices.
        self.clip.click(self.app.pid, "Remove Daemon", tab="Devices")
        until("it is off the list", lambda: known() == [])
        self.screenshot("device removed")
        self.daemon_is_back()
        until("it is on the list again", lambda: known() == ["Daemon"])
        until("the devices find each other", lambda: any(p["online"] for p in self.status()["peers"]), 30)

    def quits_during_a_download(self):
        """What is being fetched can take minutes: the app doesn't stay for it, unseen."""
        path = self.path("endless.mov")
        with open(path, "wb") as f:
            f.write(b"endless")
            f.truncate(1_900_000_000)
        clip = self.send(path=path)
        self.click_in_the_tray_menu("Download “endless.mov, 1.9 GB”")
        parts = lambda: [p for p in pathlib.Path(self.path("cache", "tailclip", "blobs")).glob(clip["sha256"] + ".*part") if p.stat().st_size]
        until("some of it is here", parts)
        self.other.send_signal(signal.SIGSTOP)  # Nothing more comes, and the connection stays.
        time.sleep(1)
        self.click_in_the_tray_menu("Quit TailClip")
        until("the app has ended", lambda: self.app.poll() is not None, 10)
        if self.app.returncode:
            raise Failed(f"it ended with {self.app.returncode}")
        self.start_app()
        until("it answers again", lambda: self.call(APP, "/v1/hello"))

    def rests(self):
        """Nothing is copied: the app should cost next to nothing. Reported, and a limit far
        above what is normal, for a loop that never ends."""
        used = self.cpu_seconds()
        time.sleep(15)
        used = self.cpu_seconds() - used
        print(f"   {used:.2f} s of processor time in 15 s, {self.memory_mb():.0f} MB")
        if used > 3:
            raise Failed("the app is busy while nothing happens")

    def name(self):
        return self.status()["peers"][0]["name"]

    def process(self, windows, linux):
        if WINDOWS:
            r = subprocess.run(["powershell", "-NoProfile", "-Command", f"[Console]::Write((Get-Process -Id {self.app.pid}).{windows})"],
                               capture_output=True, text=True, check=True)
            return float(r.stdout.replace(",", "."))
        return linux()

    def cpu_seconds(self):
        def linux():
            with open(f"/proc/{self.app.pid}/stat") as f:
                fields = f.read().rsplit(")", 1)[1].split()
            return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
        return self.process("TotalProcessorTime.TotalSeconds", linux)

    def memory_mb(self):
        def linux():
            with open(f"/proc/{self.app.pid}/status") as f:
                return int(re.search(r"VmRSS:\s+(\d+)", f.read()).group(1)) * 1024
        return self.process("WorkingSet64", linux) / 1e6

    def run(self):
        checks = [self.text_arrives, self.text_leaves, self.copy_right_after_a_clip, self.received_text_is_not_sent_back, self.formatted_text_arrives, self.clip_for_this_computer_only,
                  self.picture_arrives, self.picture_leaves, self.file_arrives, self.file_leaves, self.several_files_leave,
                  self.several_files_arrive, self.edited_files_leave, self.cut_off_file_arrives_after_a_restart,
                  self.late_file_arrives_with_its_device, self.large_file_waits, self.long_text]
        if WINDOWS or shutil.which("xdotool"):
            # A pinned text comes first in the list, so that one is last.
            checks += [self.pictures_show_in_the_list, self.older_clip_is_chosen_with_the_keyboard, self.arrows_go_through_the_panel, self.older_clip_is_removed, *([self.chosen_clip_is_pasted] if WINDOWS else []), self.pinned_text_stays_at_the_top]
        if self.clip.set_secret:
            checks += [self.password_stays, self.app_that_was_turned_off_keeps_its_copies, self.cells_are_text, self.formatted_text_leaves]
        if not WINDOWS and shutil.which("dunstctl"):  # A notification service that takes orders.
            checks += [self.click_on_a_notification_shows_the_file]
        checks += [self.second_start_shows_the_window]
        if WINDOWS:
            checks += [self.removed_device_comes_back_by_itself]
        checks += [self.rests]
        if WINDOWS or os.path.exists("/usr/lib/python3/dist-packages/gi"):
            checks += [self.dark_mode]
        if WINDOWS:
            checks += [self.leaves_the_group]
        if not WINDOWS and shutil.which("gdbus"):
            checks += [self.quits_during_a_download]
        if not WINDOWS:  # An app can be stopped there at any point.
            checks[3:3] = [self.clip_arrives_before_a_copy_is_read, self.clip_arrives_right_after_a_password, self.file_arrives_while_a_copy_fails, self.clips_from_a_hub,
                           self.clip_arrives_while_a_file_is_hashed, self.file_arrives_before_a_copy_is_read]
        if os.environ.get("TAILCLIP_CHECKS"):
            checks = [getattr(self, name) for name in os.environ["TAILCLIP_CHECKS"].split()]
        bad = 0
        try:
            print("== connects", flush=True)
            self.start()
            for check in checks:
                print("== " + check.__name__.replace("_", " "), flush=True)
                started = time.monotonic()
                try:
                    check()
                    print(f"   ok, {time.monotonic() - started:.1f} s", flush=True)
                except Exception as e:  # The other checks still say something.
                    bad += 1
                    print(f"::error::app-check: {check.__name__}: {type(e).__name__}: {e}", flush=True)
                    self.screenshot("failed-" + check.__name__)
                if self.app.poll() is not None:
                    raise Failed(f"the app ended with code {self.app.returncode}")
        except Exception as e:
            bad += 1
            print(f"::error::app-check: {type(e).__name__}: {e}")
            self.screenshot("failed")
        finally:
            self.stop()
            if bad:
                for name in ("daemon.log", "app.log", "in front.log"):
                    if os.path.exists(self.path(name)):
                        with open(self.path(name), errors="replace") as f:
                            print(f"-- {name}\n{f.read()[-4000:]}")
            shutil.rmtree(self.dir, ignore_errors=True)
        return bad


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    if not (os.environ.get("CI") or os.environ.get("TAILCLIP_APP_CHECK")):
        sys.exit("app-check: this replaces what is on your clipboard. Set TAILCLIP_APP_CHECK=1 to run it anyway.")
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    failed = Check(sys.argv[1], sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else None).run()
    print("app-check: " + (f"{failed} failed" if failed else "all ok"))
    sys.exit(1 if failed else 0)
