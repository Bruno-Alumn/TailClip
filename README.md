<div align="center">

<img src="docs/media/logo.png" width="128" height="128" alt="TailClip app icon">

# TailClip

**Copy here, paste on any device.**

Text, images and files you copy show up on your other computers and your phone, over your own Tailscale network.

<a href="https://github.com/Bruno-Alumn/TailClip/releases/latest"><img src="https://img.shields.io/github/v/release/Bruno-Alumn/TailClip?style=flat-square&color=0b2a8a&label=release" alt="Latest release"></a>
<img src="https://img.shields.io/badge/macOS-14%2B-1f2937?style=flat-square&logo=apple&logoColor=white" alt="macOS 14 or later">
<img src="https://img.shields.io/badge/Windows-10_%7C_11-1f2937?style=flat-square&logo=windows&logoColor=white" alt="Windows 10 or 11">
<img src="https://img.shields.io/badge/Linux-Wayland_%7C_X11-1f2937?style=flat-square&logo=linux&logoColor=white" alt="Linux with Wayland or X11">
<a href="LICENSE"><img src="https://img.shields.io/badge/license-All_rights_reserved-6b7280?style=flat-square" alt="All rights reserved"></a>

[Features](#features) · [Install](#install) · [Using TailClip](#using-tailclip) · [Troubleshooting](#troubleshooting) · [Privacy](#privacy) · [Contribute](#contribute)

</div>

---

TailClip keeps one clipboard across your Mac, Windows PC, Linux machine and
Android phone. Copy a link on the laptop and press <kbd>Ctrl</kbd><kbd>V</kbd>
on the PC; copy a file in Finder and paste the file itself in Explorer.
Your devices find each other over your own Tailscale network and send what you
copy straight to one another, so there's no cloud service, no account and no
server to keep running.

<p align="center">
  <img src="docs/media/mac-menu.png" width="320" alt="TailClip's menu bar panel on a Mac: two devices online, the latest clip (a note copied on a Galaxy S24 Ultra) with a Copy button, and Pause Syncing, Add a Device, Settings and Quit below it.">
</p>

## Features

**Copy on one device, paste on another**

- Text, screenshots and copied images reach your other devices' clipboards in a second or two. Text keeps its bold, links and tables.
- Copy a file in Finder, Explorer or your Linux file manager and paste the real file on another computer. Files up to 150 MB arrive by themselves; larger ones, up to 2 GB, wait for a click on **Download**. Copy several files or a whole folder, and all of it arrives. Share several photos from your phone and paste them all at once.
- Every file you receive is also saved in `Downloads/TailClip`.
- A notification tells you when an image or file has arrived.
- If a device goes to sleep right after you copy a file there, the file arrives on your others as soon as that device is back. One that was cut off halfway goes on where it stopped.
- On Android, the TailClip app puts text from your computers on the phone's clipboard while it sits in the background, saves images and files to `Download/TailClip`, and adds **TailClip** to the share menu and a **Send clipboard** tile to Quick Settings.
- Share from Android to one device only: each of your devices has its own icon in the share menu.
- Each app lists your last 50 clips, so you can copy an older one again, and finds one when you type a few letters of it. On a computer, a keyboard shortcut of your choice opens them from any app.
- Pin a text you paste often, and it stays at the top of that list, also after a restart.
- Take a single clip off that list, such as a code or something private.
- Cells from a spreadsheet arrive as text you can edit, not as a picture.
- Copy a web address on one device and open it on another with one click.

**On your own devices**

- Runs entirely on your machines over Tailscale. No third-party server sees what you copy.
- Passwords you copy from 1Password, KeePassXC and other password managers that mark them stay on the device you copied them on.
- No hub or server: devices sync directly, and any device that comes back online catches up with the newest clip from the others.
- Light on your computer: about 25 MB of memory and close to no CPU while idle. The apps react to clipboard changes instead of checking constantly.

**Set up once**

- An app for each device: in the menu bar on a Mac, the notification area on Windows, the system tray on Linux, and a phone app on Android.
- Add a device by scanning a QR code with the phone, or pasting an invite on a computer. No commands to type.
- Starts at login and reconnects by itself after sleep or a network change.
- Each app tells you when a new version is out and updates itself with one click.

## Install

You need [Tailscale](https://tailscale.com/download) on every device, signed in
to the same account. Download the installers from the
[latest release](https://github.com/Bruno-Alumn/TailClip/releases/latest).

| Device | Download | Then |
|:--|:--|:--|
| Mac (macOS 14 or later, Apple silicon or Intel) | `TailClip-<version>.dmg` | Drag TailClip to Applications and open it. Opened right there, it offers to move itself. |
| Windows 10 or 11 | `TailClip-Setup-<version>-windows-x64.exe` (or `arm64` for a PC with an ARM processor) | Run it. It installs for your account, with no admin prompt. |
| Linux, Arch or EndeavourOS | `TailClip-<version>-linux-x86_64.pkg.tar.zst` | Open it with your package manager. |
| Linux, Fedora or openSUSE | `TailClip-<version>-linux-x86_64.rpm` (or `aarch64`) | Open it with Software, or your package manager. |
| Linux, Debian 12 or Ubuntu 22.04 and later | `TailClip-<version>-linux-amd64.deb` (or `arm64`) | Open it with Software, or your package manager. |
| Android | `tailclip-android.apk` | Open it on the phone. Android asks once to let your browser install apps. |

1. **First device:** open TailClip and choose **This is my first device**.
2. **Other computers:** on the first one, open **Add a Device**, choose **Copy Invite**, and send the invite to the new computer however you like. Paste it into TailClip there under **Join my other devices**.
3. **Phone:** open TailClip, tap **Scan QR code**, and scan the code under **Add a Device** on any computer.

On a Mac, TailClip asks once for clipboard access; choose **Always Allow** so
it can send what you copy. The Linux packages let other devices on your
tailnet reach TailClip through firewalld or ufw, and nothing else. The Linux
app works on GNOME, KDE Plasma, Hyprland and Sway, and on X11 desktops such as
Xfce, Cinnamon and MATE. Its menu is in the system tray. GNOME shows one only
with the AppIndicator extension, which Ubuntu includes; without it, open TailClip
again from your apps to bring up its window.

### Updates

Each app checks this repository's releases every 6 hours and shows when a
newer version is out. **Update and Restart** downloads it, checks it against the
release's checksums and installs it; your devices, settings and pairing stay.
Android asks once to let TailClip install apps, and Linux asks for your password.
With **Install updates automatically** in Settings, a Mac, a Windows PC or a phone
with Android 12 or later does it by itself while you aren't using it.
Where the app can't replace itself, it links to the installer instead: a Mac app
outside a folder you can change, or a Linux system built from images, such as
Fedora Silverblue. Versions before 0.7 have to be updated by hand once.

> **About signing:** the Mac app is signed with a Developer ID and notarized by
> Apple, and the Android app is signed with one key held by the owner, so only
> updates from the same source install over it. The Windows setup isn't
> signed, so SmartScreen may warn the first time; choose **More info** and
> **Run anyway**. All builds come from the tagged source, built by GitHub
> Actions except the Mac and Android ones, which are signed on the owner's Mac.

<details>
<summary><strong>Older devices and the hub</strong></summary>

<br>

TailClip 0.3 and earlier synced through a hub on one Linux machine, with
scripts on the Mac and Windows and a web app. The hub still works, and the new
apps can bridge to it while you move devices over: paste the hub's pairing
link (from `tailclip pair` on the hub) into **Settings › Devices › Older
devices**. The apps take clips from the hub and pass them to your other
devices, and the other way round. Once every device runs the app, you can stop
the hub with `systemctl --user disable --now tailclip-hub`.

To install the hub on a Linux machine that stays on:

```sh
curl -fLo tailclip-rs https://github.com/Bruno-Alumn/TailClip/releases/latest/download/tailclip-rs-$(uname -m)-linux
chmod +x tailclip-rs && ./tailclip-rs --install
```

The hub updates itself from releases (`tailclip update`, or **Update hub** in
its web app), and `tailclip-rs --rollback` puts back the version an update
replaced.
</details>

## Using TailClip

1. **Copy something.** Text, a screenshot or a file, the way you always do.
2. **Paste it on another device.** It's already on that device's clipboard. Files are also in `Downloads/TailClip`.
3. **Open TailClip for everything else.** Its icon shows the latest clip with a Copy button, lets you pause syncing, and has **Add a Device** and **Settings**.

| Action | What it does |
|:--|:--|
| <kbd>⌘</kbd><kbd>C</kbd> or <kbd>Ctrl</kbd><kbd>C</kbd> | Sends what you copied to every other device |
| Copy a file in Finder or Explorer | Puts the file itself on the other computers' clipboards |
| **Share** › **TailClip** on Android | Sends a photo, link, text or file from any app to all your devices |
| **Share** › one of your devices on Android | Sends it to that device only, and leaves the others' clipboards alone |
| Select text on Android, then **TailClip** in the menu over it | Sends the text without copying it first (the entry may be under **⋮**) |
| **Send clipboard** on Android | Sends the phone's clipboard to your other devices: a Quick Settings tile, a button in TailClip's notification, and in the menu when you hold the app's icon |
| **Settings › General › Open recent clips with** (Mac) or **Open TailClip with** (Windows) | Sets a keyboard shortcut: choose an older clip with the arrow keys or type to find it, press Return, and paste. Shift+Return leaves out its formatting |
| **Settings › General › Open TailClip with a shortcut** (Linux) | The same on KDE Plasma, GNOME 48 or later and Hyprland, which keep the keys. KDE and GNOME ask which ones, and you change them in their settings. On Hyprland, add `bind = CTRL ALT, V, global, tailclip:panel` to its configuration. On other desktops, have the shortcut settings run `tailclip-app --panel` |
| **Settings › General › Paste the clip you choose** (Mac and Windows) | Off by default. The clip you choose with that shortcut goes straight into the app you are in. macOS asks you to allow TailClip under Accessibility first |
| **Settings › Apps** (Mac) or **Settings › General › Send copies from** (Windows) | Turn an app off, and what you copy in it stays on that computer. An app is listed once you have copied something in it. Two ways around it stay open: Universal Clipboard takes the copy to your other Mac, which sends it, and picked again from Windows' clipboard history (Win+V) it counts as copied in the app you are in |
| **Pin** under the latest clip, or the pin on an older one (hold it on Android) | Keeps a text at the top of the list on this device, until you unpin it |
| The **✕** on an older clip, <kbd>⌘</kbd><kbd>⌫</kbd> (Mac) or <kbd>Delete</kbd> (Windows, Linux); hold it on Android | Takes that clip off the list on this device, and deletes TailClip's own copy of its file |
| **Pause Syncing** | Stops sending and receiving until you turn it back on |
| **Settings › Devices** | Shows your devices, who's online, and the code for adding another. **Remove** takes an old device off the list |

## Troubleshooting

<details>
<summary><strong>A device doesn't show up under Devices</strong></summary>

<br>

- **Tailscale:** both devices need it on, signed in to the same account.
- **Group:** the device has to be in your group: add it again with an invite or QR code from **Add a Device**.
- **Linux:** if the Linux computer runs a firewall and you didn't install the package, other devices can't reach it.
- **Android:** let TailClip run in the background (see the next entries).

If nothing helps, [open an issue](https://github.com/Bruno-Alumn/TailClip/issues/new).
</details>

<details>
<summary><strong>The hub (0.3 and earlier) won't start after an update</strong></summary>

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
<summary><strong>My Android phone doesn't send what I copy</strong></summary>

<br>

Android 10 and later let only the app you're using read the clipboard, so no
app can send what you copy by itself. Select the text and choose **TailClip** in
the menu over it, or use **Send clipboard** in Quick Settings or in TailClip's
notification, the share menu, or the **Clipboard** button in the app.
Receiving works in the background.
</details>

<details>
<summary><strong>Clips stop reaching my Android phone after a while</strong></summary>

<br>

Android pauses apps to save battery. In TailClip's settings, allow it to run in
the background. On a Samsung phone, also open **Settings › Battery › Background
usage limits** and make sure TailClip isn't in **Sleeping apps**. Tailscale has
to stay on too: TailClip turns it on again if the phone closed it, and while it's
off, TailClip's notification has a button for it. When the phone reconnects, it
catches up with the newest clip.

To have both running after a restart, open **Start with your phone** in
TailClip's settings. The surest step is Android's **Always-on VPN** for
Tailscale. On Oppo, OnePlus and Realme phones, also turn on **Auto launch** and
**Allow background activity** for TailClip and Tailscale, under **Battery usage**
in each app's info. After a restart, syncing begins once you've unlocked the
phone for the first time.
</details>

<details>
<summary><strong>A large file didn't arrive</strong></summary>

<br>

The apps send files up to 2 GB; several files copied together, or a folder, up to
150 MB. A file over 150 MB is downloaded only when you ask for it: open TailClip
and choose **Download** (**Save** on Android). On mobile data, the Android app waits
with files over 25 MB until you tap them or turn on **Download large files on mobile
data**. While a large file is on its way, the app shows how much of it is here.
If the device that has the file went offline, the others fetch it, or the rest of
it, as soon as it's back, for up to a day, as long as you don't copy something newer.
</details>

## Privacy

TailClip has no accounts, analytics or telemetry, and what you copy never
leaves your own devices.

The apps talk only to your own devices, on their Tailscale addresses: a short
message when you copy something, and a download for images and files. They
listen only on the Tailscale address, never on your local network. Your
devices share one group key, kept in the Keychain on a Mac and in each app's
private storage elsewhere, out of backups. Every request between devices
carries a key derived from it, so devices outside your group get nothing.

Each app makes one kind of request of its own: every 6 hours it fetches the
latest TailClip release's list of files from GitHub, sending nothing but its
version number.
Nothing downloads until you choose to update, or switch on automatic updates.

Each device stores only the newest clip, plus recent images and files so other
devices can fetch them, in the app's own data folder; files you receive are
also saved in `Downloads/TailClip`. The list of recent clips is kept in memory
and never stored, except the texts you pin. Passwords you copy from a password manager that marks them as private
(1Password, KeePassXC and most others) are skipped and never leave the device.
See [SECURITY.md](SECURITY.md) for more on the group key.

### Permissions

| Permission | Why it's needed |
|:--|:--|
| **Clipboard access** (Mac, Always Allow) | Lets TailClip read what you copy, so it can send it. Receiving works without it. |
| **Notifications** (Mac, Android) | Tells you when an image or file has arrived and is ready to paste. |
| **Run in the background** (Android) | Keeps TailClip connected while the screen is off. Android shows a quiet notification while it does. |
| **Install unknown apps** (Android, once) | Lets your browser install `tailclip-android.apk`, which isn't on the Play Store. |
| **Administrator password** (Linux, at install) | Lets the package open TailClip's port to your tailnet in the firewall. |

On Windows the app needs no extra permissions.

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

The apps build with their platform's tools: `macos/` with `make` (Xcode),
`desktop/` with `cargo build --release` on Windows or Linux, and `android/`
with `./gradlew assembleDebug`. `packaging/` and `scripts/` make the installers
and releases; see [CLAUDE.md](CLAUDE.md).

For the hub, the web app, agents and installers are compiled into the binary. Point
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
<summary><strong>Hub configuration</strong></summary>

<br>

The hub reads these environment variables. On Linux, set them in a systemd
override with `systemctl --user edit tailclip-hub`.

| Variable | Default | What it sets |
|:--|:--|:--|
| `TAILCLIP_PORT` | `8787` | Port the hub listens on |
| `TAILCLIP_HOST` | from `tailscale ip -4` | Address to listen on besides `127.0.0.1` |
| `TAILCLIP_MAX_HISTORY` | `30` | Items the hub keeps (with at most 32 MB of text) |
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

Every app speaks the same small HTTP protocol on port 8788, on its device's
Tailscale address; [docs/design/protocol.md](docs/design/protocol.md) describes
it.

- **Finding devices:** computers ask Tailscale which of your devices are
  online. Phones, which can't, learn the others from the devices they talk to.
- **Copying:** a copy is pushed to every device at once. Images and files are
  announced first and fetched by their SHA-256 hash.
- **Order:** clips are ordered by a hybrid logical clock (the time, but never
  behind anything the device has seen), so the latest copy wins even when
  clocks disagree.
- **Catching up:** a device that comes back online asks the others for the
  newest clip.
- **Clipboard:** the Mac app checks the pasteboard's change count; the Windows
  and Linux apps get clipboard events from the system, so they don't poll.

</details>

---

**All rights reserved:** © 2026 Bruno-Alumn. There is no open-source license:
the code may be read here, but not copied, modified or redistributed without
the owner's permission.

<sub>More Mac apps by Bruno-Alumn: [SolStream](https://github.com/Bruno-Alumn/SolStream) · [Tuckaway](https://github.com/Bruno-Alumn/Tuckaway) · [ThockBox](https://github.com/Bruno-Alumn/ThockBox)</sub>
