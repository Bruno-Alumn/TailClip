<div align="center">

<img src="docs/media/logo.png" width="128" height="128" alt="TailClip app icon">

# TailClip

**Copy here, paste on any device.**

Text, images and files you copy show up on your other computers and your phone, over your own Tailscale network.

<img src="https://img.shields.io/badge/macOS-12%2B-1f2937?style=flat-square&logo=apple&logoColor=white" alt="macOS 12 or later">
<img src="https://img.shields.io/badge/Windows-10_%7C_11-1f2937?style=flat-square&logo=windows&logoColor=white" alt="Windows 10 or 11">
<img src="https://img.shields.io/badge/Linux-Wayland-1f2937?style=flat-square&logo=linux&logoColor=white" alt="Linux with Wayland">
<img src="https://img.shields.io/badge/Android-web_app-1f2937?style=flat-square&logo=android&logoColor=white" alt="Android through the web app">
<a href="LICENSE"><img src="https://img.shields.io/badge/license-All_rights_reserved-6b7280?style=flat-square" alt="All rights reserved"></a>

[Features](#features) · [Install](#install) · [Using TailClip](#using-tailclip) · [Troubleshooting](#troubleshooting) · [Privacy](#privacy) · [Contribute](#contribute)

</div>

---

TailClip keeps one clipboard across your Mac, Windows PC, Linux machine and
Android phone. Copy a link on the laptop and press <kbd>Ctrl</kbd><kbd>V</kbd>
on the PC; copy a file in Finder and paste the file itself in Explorer.
Everything goes through a small hub on one of your own machines, so there's no
cloud service and no account.

<p align="center">
  <img src="docs/media/web-app.png" width="520" alt="The TailClip web app: a box to type in or drop files on, a note copied on a MacBook shown as the latest clip with a Copy button, and earlier clips below it from a Pixel phone, a Windows PC and a ThinkPad, each with one button to copy or download it.">
</p>

## Features

**Copy on one device, paste on another**

- Text, screenshots and copied images reach your other devices' clipboards in a second or two.
- Copy files in Finder, Explorer or your Linux file manager and paste the real files on another computer: up to 5 at a time, 150 MB each.
- Every file you receive is also saved in `Downloads/TailClip`.
- On a Mac or Linux desktop, a notification tells you when an image or file is ready to paste.

**On your own devices**

- Runs entirely on your machines over Tailscale. No third-party server sees what you copy.
- The hub is a single Rust program that uses about 10 MB of memory.
- A web app for any device with a browser: send files from your phone, look through the last 30 clips, copy or delete them. Add it to Android's home screen and it opens like an app.

**Set up once**

- One command per device, printed for you by `tailclip pair` on the hub.
- Starts at login: a LaunchAgent on macOS, the Startup folder on Windows, a systemd user service on Linux.
- Reconnects by itself after sleep, a network change or a hub restart.

## Install

You need Tailscale on every device, and one Linux machine that stays on to be
the hub. The hub syncs that machine's own Wayland clipboard too.

1. On the hub machine, install Rust, Tailscale and `wl-clipboard`, then run:
   ```sh
   git clone https://github.com/Bruno-Alumn/TailClip.git
   cd TailClip && deploy/install-hub.sh
   ```
2. Run `tailclip pair` on the hub. It prints one command for each kind of device, with your hub's address and token already filled in.
3. Run the matching command once on each device: in **Terminal** on a Mac, in **PowerShell** on Windows.
4. On Android, open the pairing link in Chrome and choose **Add to Home Screen**.

Agents run on macOS 12 or later with Python 3, and on Windows 10 or 11 with the
PowerShell that comes with it. If the hub uses firewalld,
`sudo deploy/open-firewall.sh` opens port 8787 to Tailscale addresses only. To
update the hub, pull and run `deploy/install-hub.sh` again.

> **A note about signing:** nothing in TailClip is signed. The agents are plain
> Python and PowerShell scripts you can read before running them, in `clients/`.
> On Windows the agent runs with `-ExecutionPolicy Bypass` from a launcher in
> your Startup folder.

## Using TailClip

1. **Copy something.** Text, a screenshot or a file, the way you always do.
2. **Paste it on another device.** It's already on that device's clipboard. Files are also in `Downloads/TailClip`.
3. **Open the web app for everything else.** `tailclip open` on the hub, or the pairing link on any other device, shows recent clips and takes text and files to send. **Devices** lists what's connected and has the commands for adding another one.

| Action | What it does |
|:--|:--|
| <kbd>⌘</kbd><kbd>C</kbd> or <kbd>Ctrl</kbd><kbd>C</kbd> | Sends what you copied to every other device |
| Copy files in Finder or Explorer | Uploads them and puts them on the other computers' clipboards as files |
| Drop files on the web app | Sends them from a phone or any browser |
| `tailclip status` | Shows the hub's address and the connected devices |
| `tailclip send <file>` | Sends a file from the hub machine without copying it |
| **Devices › Clear history…** in the web app | Deletes every stored clip and file from the hub |

## Troubleshooting

<details>
<summary><strong>A device doesn't show up in the web app</strong></summary>

<br>

Each agent connects to the hub when it starts. Check that it is running and look at its log:

- **Mac:** `launchctl list | grep tailclip`, log in `/tmp/tailclip-agent.log`.
- **Windows:** the agent takes about a minute after login to connect. Errors go to `%LOCALAPPDATA%\TailClip\agent.log`.
- **Hub:** `systemctl --user status tailclip-hub`.

Make sure Tailscale is connected on both ends. If nothing helps,
[open an issue](https://github.com/Bruno-Alumn/TailClip/issues/new) with the log.
</details>

<details>
<summary><strong>Images in the web app have Save but no Copy</strong></summary>

<br>

Browsers only let a page put images on the clipboard over HTTPS, and the hub
serves plain HTTP inside your tailnet. Text copies either way. Putting the hub
behind `tailscale serve` gives it an HTTPS address, and the Copy button appears.
</details>

<details>
<summary><strong>My Android phone doesn't send what I copy</strong></summary>

<br>

Android 10 and later stop apps in the background from reading the clipboard, so
the optional Termux script only sees what you copy while Termux is open.
Receiving works in the background. To send from the phone, use the web app.
</details>

<details>
<summary><strong>A large file didn't arrive</strong></summary>

<br>

Agents send copied files up to 150 MB each, and the hub accepts uploads up to
250 MB. Raise the hub's limit with `TAILCLIP_MAX_UPLOAD_MB`, or send bigger
files another way.
</details>

## Privacy

TailClip has no accounts, analytics or telemetry, and what you copy never
leaves your own devices.

Each agent talks only to your hub: one long-lived connection that announces new
clips, plus one upload or download per item. The hub listens only on its
Tailscale address and `127.0.0.1`. The install commands download the agents
from your hub too; only the Android script fetches packages, from Termux's
repositories.

The hub keeps the last 30 items, files included, unencrypted in
`~/.local/share/tailclip` until newer ones replace them or you clear the
history. TailClip doesn't skip passwords you copy from a password manager yet,
so those are stored too. See [SECURITY.md](SECURITY.md) for how the token works.

### Permissions

| Permission | Why it's needed |
|:--|:--|
| **Notifications** (Mac) | Tells you when an image or file has arrived and is ready to paste. |
| **Termux:API** (Android, optional) | Lets the Termux script read and set the clipboard for text sync. |

On Windows and Linux the agents need no extra permissions.

## Contribute

- **Found something broken?** [Open an issue](https://github.com/Bruno-Alumn/TailClip/issues/new)
  with what you did, what happened, and which devices were involved.
- **Found a security problem?** Report it privately as described in
  [SECURITY.md](SECURITY.md).

TailClip isn't open source, so pull requests can't be merged as they are, but
bug reports and ideas are always welcome.

Much of TailClip was built with AI coding agents, then compiled, tested and
exercised on real hardware before merging.

<details>
<summary><strong>Build from source</strong></summary>

<br>

The hub builds with a current stable Rust:

```sh
cd hub-rust
cargo build --release
cargo test
```

It also builds on macOS, without the Wayland agent, which is useful for
development. `hub-python/server.py` is an older hub with the same API that
needs only Python 3, kept as a reference.

Enable the repository's hooks in a clone with
`git config core.hooksPath .githooks`; see [CLAUDE.md](CLAUDE.md) for the
commit rules.
</details>

<details>
<summary><strong>Configuration</strong></summary>

<br>

The hub reads these environment variables. On Linux, set them in a systemd
override with `systemctl --user edit tailclip-hub`.

| Variable | Default | What it sets |
|:--|:--|:--|
| `TAILCLIP_PORT` | `8787` | Port the hub listens on |
| `TAILCLIP_HOST` | from `tailscale ip -4` | Address to listen on besides `127.0.0.1` |
| `TAILCLIP_MAX_HISTORY` | `30` | Items the hub keeps |
| `TAILCLIP_MAX_UPLOAD_MB` | `250` | Largest upload the hub accepts |
| `TAILCLIP_APP_DIR` | `~/.local/share/tailclip/app` | Where `web/` and `clients/` are served from |
| `TAILCLIP_DATA_DIR` | `~/.local/share/tailclip` | History and stored files |
| `TAILCLIP_CONFIG_DIR` | `~/.config/tailclip` | The token |
| `TAILCLIP_DEVICE` | host name | Name the hub machine shows to others |
| `TAILCLIP_NO_AGENT` | unset | `1` turns off the built-in Wayland agent |
| `TAILCLIP_WL_PASTE`, `TAILCLIP_WL_COPY` | found on `PATH` | Paths to `wl-paste` and `wl-copy` |
</details>

<details>
<summary><strong>How it works</strong></summary>

<br>

The hub is an HTTP server with a server-sent events stream. Agents push what you
copy to `POST /api/clip` and listen on `GET /api/events`; when a clip arrives,
each other agent writes it to its own clipboard, downloading files first. Every
item carries a SHA-256 hash. Agents remember the last hash they sent or
received, and the hub ignores a clip identical to the newest one, so a paste
never bounces back.

The macOS agent checks the pasteboard's change count about twice a second, the
Windows agent checks the clipboard's sequence number about three times a second,
and the Linux agent reacts to clipboard events from `wl-paste --watch`. Requests
carry the token in an `X-TailClip-Token` header, a `?token=` parameter or, for
the web app, an HttpOnly cookie.

| Method | Endpoint | Purpose |
|:--|:--|:--|
| `GET` | `/api/health` | Liveness check, no token needed |
| `GET` | `/api/info` | Hub address and connected devices |
| `GET` | `/api/history` | Recent clips |
| `GET` | `/api/events` | Live stream: `hello`, `clip`, `peers`, `delete`, `clear` |
| `POST` | `/api/clip` | Send text (JSON) or a file or image (raw body) |
| `GET` | `/api/files/{id}` | Download a stored file or image |
| `DELETE` | `/api/items/{id}` | Delete one clip |
| `POST` | `/api/clear` | Delete all clips |
| `GET` | `/install/{name}` | Installer scripts with the hub's address and token filled in |
</details>

---

**All rights reserved:** © 2026 Bruno-Alumn. There is no open-source license:
the code may be read here, but not copied, modified or redistributed without
the owner's permission.

<sub>More Mac apps by Bruno-Alumn: [SolStream](https://github.com/Bruno-Alumn/SolStream) · [Tuckaway](https://github.com/Bruno-Alumn/Tuckaway) · [ThockBox](https://github.com/Bruno-Alumn/ThockBox)</sub>
