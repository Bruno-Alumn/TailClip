<div align="center">

<img src="docs/media/logo.png" width="128" height="128" alt="TailClip app icon">

# TailClip

**Copy here, paste on any device.**

Text, images and files you copy show up on your other computers and your phone, over your own Tailscale network.

<a href="https://github.com/Bruno-Alumn/TailClip/releases/latest"><img src="https://img.shields.io/github/v/release/Bruno-Alumn/TailClip?style=flat-square&color=0b2a8a&label=release" alt="Latest release"></a>
<img src="https://img.shields.io/badge/macOS-12%2B-1f2937?style=flat-square&logo=apple&logoColor=white" alt="macOS 12 or later">
<img src="https://img.shields.io/badge/Windows-10_%7C_11-1f2937?style=flat-square&logo=windows&logoColor=white" alt="Windows 10 or 11">
<img src="https://img.shields.io/badge/Linux-Wayland-1f2937?style=flat-square&logo=linux&logoColor=white" alt="Linux with Wayland">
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
- On Android, the TailClip app puts text from your computers on the phone's clipboard while it sits in the background, saves images and files to `Download/TailClip`, and adds **TailClip** to the share menu and a **Send clipboard** tile to Quick Settings.

**On your own devices**

- Runs entirely on your machines over Tailscale. No third-party server sees what you copy.
- Passwords you copy from 1Password, KeePassXC and other password managers that mark them stay on the device you copied them on.
- The hub is a single Rust program that uses about 10 MB of memory.
- A web app for any device with a browser: send files from any phone, look through the last 30 clips, copy or delete them.

**Set up once**

- One command per device, printed for you by `tailclip pair` on the hub. Add a phone by scanning a QR code.
- Starts at login: a LaunchAgent on macOS, the Startup folder on Windows, a systemd user service on Linux.
- Reconnects by itself after sleep, a network change or a hub restart.
- One click updates everything: the hub offers each new release, and your Mac and Windows agents update themselves after it.

## Install

You need Tailscale on every device, and one Linux machine that stays on to be
the hub. The hub syncs that machine's own Wayland clipboard too.

1. On the hub machine, install Tailscale and `wl-clipboard`, then download the hub and install it:
   ```sh
   curl -fLo tailclip-rs https://github.com/Bruno-Alumn/TailClip/releases/latest/download/tailclip-rs-$(uname -m)-linux
   chmod +x tailclip-rs && ./tailclip-rs --install
   ```
   This puts the hub and the `tailclip` command in `~/.local/bin` and starts it as a systemd user service.
2. Run `tailclip pair` on the hub. It prints one command for each kind of device, with your hub's address and token already filled in.
3. Run the matching command once on each device: in **Terminal** on a Mac, in **PowerShell** on Windows.
4. On Android, download [`tailclip-android.apk`](https://github.com/Bruno-Alumn/TailClip/releases/latest/download/tailclip-android.apk) on the phone and open it to install. Android asks once to let your browser install apps. Open TailClip, then on a computer open the web app, choose **Devices**, **Phone** and **Show token**, and scan the QR code with the app.
5. On an iPhone or any other phone, scan the same QR code with the camera to use the web app.

Release builds are for 64-bit Intel or AMD (`x86_64`) and ARM (`aarch64`)
Linux. Agents run on macOS 12 or later with Python 3, and on Windows 10 or 11
with the PowerShell that comes with it. If the hub uses firewalld,
`sudo deploy/open-firewall.sh` opens port 8787 to Tailscale addresses only. To
build the hub yourself, see **Build from source** under [Contribute](#contribute).

### Updates

When a new release is out, the web app puts a dot on **Devices** and shows an
**Update hub** button inside. The hub downloads the new version from this
repository's releases, checks it against the release's `SHA256SUMS`, makes
sure it starts, and restarts into it. Your Mac and Windows agents update
themselves from the hub the next time they connect, and open web apps reload.

`tailclip update` does the same from a terminal on the hub, and
`tailclip-rs --rollback` puts back the version an update replaced. Nothing
installs without you: the hub only checks and tells you, unless you set
`TAILCLIP_AUTO_UPDATE=1`.

> **A note about signing:** nothing in TailClip is signed. Release binaries are
> built by GitHub Actions from the tagged source, and the agents are plain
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
| **Share** › **TailClip** on Android | Sends a photo, link, text or file from any app |
| **Send clipboard** tile on Android | Sends what you just copied on the phone |
| `tailclip status` | Shows the hub's address and the connected devices |
| `tailclip send <file>` | Sends a file from the hub machine without copying it |
| `tailclip update` | Installs a new release of the hub, if there is one |
| `tailclip rotate-token` | Replaces the hub's token if it leaked; every device then pairs again |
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
<summary><strong>An update failed or the hub won't start after one</strong></summary>

<br>

The web app shows why an update failed next to the **Update hub** button, and
the hub keeps running the version it had. If the new version starts but
misbehaves, go back one version on the hub:

```sh
tailclip-rs --rollback && systemctl --user restart tailclip-hub
```

The hub's log is in `journalctl --user -u tailclip-hub`. An agent that stays
marked out of date under **Devices** can be updated by running its install
command again.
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

Android 10 and later let only the app you're using read the clipboard, so no
app can send what you copy by itself. Send it with the **Send clipboard** tile
in Quick Settings, the share menu, or the **Clipboard** button in the app.
Receiving works in the background.
</details>

<details>
<summary><strong>Clips stop reaching my Android phone after a while</strong></summary>

<br>

Android pauses apps to save battery. In TailClip's settings, allow it to run in
the background. On a Samsung phone, also open **Settings › Battery › Background
usage limits** and make sure TailClip isn't in **Sleeping apps**. Tailscale has
to stay on too. When the phone reconnects, it catches up with the newest clip.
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
Tailscale address and `127.0.0.1`. The install commands and agent updates come
from your hub too; only the optional Termux script fetches packages, from
Termux's repositories. The Android app keeps its hub token in its private
storage, out of backups and device transfers.

The hub and the Android app make one kind of request of their own: every 6
hours they ask GitHub's API for the latest TailClip release, sending nothing but
their version number. It
downloads a release only when you choose to update. Set
`TAILCLIP_UPDATE_CHECK=0` to turn the checks off; **Check for updates** under
**Devices** still works.

The hub keeps the last 30 items, files included, unencrypted in
`~/.local/share/tailclip` until newer ones replace them or you clear the
history. Passwords you copy from a password manager that marks them as private
(1Password, KeePassXC and most others) are skipped and never leave the device.
See [SECURITY.md](SECURITY.md) for how the token works.

### Permissions

| Permission | Why it's needed |
|:--|:--|
| **Notifications** (Mac, Android) | Tells you when an image or file has arrived and is ready to paste. |
| **Run in the background** (Android) | Keeps the connection to your hub open while the screen is off. Android shows a quiet notification while it does. |
| **Install unknown apps** (Android, once) | Lets your browser install `tailclip-android.apk`, which isn't on the Play Store. |
| **Termux:API** (Android, optional) | Lets the older Termux script read and set the clipboard for text sync. |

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

The hub builds with a current stable Rust. On Linux, `deploy/install-hub.sh`
builds it and installs it the same way a release does:

```sh
git clone https://github.com/Bruno-Alumn/TailClip.git
cd TailClip && deploy/install-hub.sh
```

The web app, agents and installers are compiled into the binary. Point
`TAILCLIP_WEB_ROOT` at a checkout to serve them from disk while you work on
them. The hub also builds on macOS, without the Wayland agent, which is useful
for development. `hub-python/server.py` is an older hub with the same core API
that needs only Python 3, kept as a reference.

The Android app is in `android/`, in Kotlin with Jetpack Compose. It needs JDK
17 or later and the Android SDK; `cd android && ./gradlew assembleDebug` builds
it. It takes its version from `VERSION`.

Releases are cut by pushing a `v` tag after updating `VERSION`, the hub's
`Cargo.toml`, both agents and `CHANGELOG.md`; `scripts/check-version.sh`
checks that they agree. The Android app is signed on the owner's machine and
attached with `scripts/release-android.sh`.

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
| `TAILCLIP_DATA_DIR` | `~/.local/share/tailclip` | History and stored files |
| `TAILCLIP_CONFIG_DIR` | `~/.config/tailclip` | The token |
| `TAILCLIP_DEVICE` | host name | Name the hub machine shows to others |
| `TAILCLIP_NO_AGENT` | unset | `1` turns off the built-in Wayland agent |
| `TAILCLIP_WL_PASTE`, `TAILCLIP_WL_COPY` | found on `PATH` | Paths to `wl-paste` and `wl-copy` |
| `TAILCLIP_UPDATE_CHECK` | `1` | `0` stops the 6-hourly release check |
| `TAILCLIP_AUTO_UPDATE` | unset | `1` installs new releases without asking |
| `TAILCLIP_WEB_ROOT` | unset | A checkout to serve the web app and agents from, for development |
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

The `hello` event tells each agent the SHA-256 of the agent file the hub
serves. When it differs from the agent's own file, the agent downloads the new
copy, checks the hash and that it parses, keeps the old one as `.bak`, and
restarts into it.

| Method | Endpoint | Purpose |
|:--|:--|:--|
| `GET` | `/api/health` | Liveness check, no token needed |
| `GET` | `/api/info` | Hub address and connected devices |
| `GET` | `/api/history` | Recent clips |
| `GET` | `/api/events` | Live stream: `hello`, `clip`, `peers`, `delete`, `clear`, `update` |
| `POST` | `/api/clip` | Send text (JSON) or a file or image (raw body) |
| `GET` | `/api/files/{id}` | Download a stored file or image |
| `DELETE` | `/api/items/{id}` | Delete one clip |
| `POST` | `/api/clear` | Delete all clips |
| `GET` | `/install/{name}` | Installer scripts with the hub's address and token filled in |
| `GET` | `/api/update` | Update status: this version, the latest release, its notes |
| `POST` | `/api/update/check` | Ask GitHub for the latest release now |
| `POST` | `/api/update/install` | Download, verify and switch to the latest release |
| `GET` | `/api/pair.svg` | QR code of the pairing link |
</details>

---

**All rights reserved:** © 2026 Bruno-Alumn. There is no open-source license:
the code may be read here, but not copied, modified or redistributed without
the owner's permission.

<sub>More Mac apps by Bruno-Alumn: [SolStream](https://github.com/Bruno-Alumn/SolStream) · [Tuckaway](https://github.com/Bruno-Alumn/Tuckaway) · [ThockBox](https://github.com/Bruno-Alumn/ThockBox)</sub>
