# Changelog

Every release of TailClip, newest first. Each version's section becomes the notes on
its GitHub release, and the hub shows its bullet points when it offers the update.

## [0.4.1] - 2026-12-18

### Changed
- Linux: the tray icon is a monochrome glyph like the Mac's menu bar icon, white or black to follow the desktop's dark or light mode. Clicking it opens the same panel as on Mac and Windows; on Hyprland the panel floats right under the icon. Right-click shows a short menu.

### Fixed
- Linux: windows now carry the app ID "tailclip", so docks and window rules recognize them.

## [0.4.0] - 2026-12-17

### Added
- TailClip for Mac: a menu bar app, 1.4 MB and signed and notarized. It shows the latest clip and needs about 0.1% of a CPU core while idle, where the Python agent needed about 14%. It syncs peer to peer over Tailscale, and can also pass clips to and from a 0.x hub while other devices still use one.
- TailClip for Windows: a notification-area app with a flyout (latest clip, pause, add a device, settings), event-driven clipboard syncing of text, images and files, and the same hub bridge. It uses 23 MB of memory and no CPU while idle.
- TailClip for Linux (Wayland): a tray app with the latest clip, pause, add a device and settings in its tray menu. It watches the clipboard in-process through the data-control protocol, with no wl-paste processes, using 23 MB of memory and almost no CPU while idle.
- Installers: a drag-to-Applications disk image for Mac, a per-user setup program for Windows (no admin prompt), and Debian and Arch packages for Linux that open TailClip's port to your tailnet in the firewall. Each app's update check links to its own installer.
- No hub needed: the new apps find each other over Tailscale and sync directly. The Android app joins by scanning a code from any of them. A 0.x hub still works alongside, for devices you haven't moved yet.

## [0.3.0] - 2026-12-17

### Added
- An Android app. Text from your computers lands on the phone's clipboard while the app sits in the background; images and files are saved to Download/TailClip, with a notification.
- Share a photo, link, text or file to TailClip from any Android app.
- A Send clipboard tile in Android's Quick Settings sends what you just copied.
- Pair the app by scanning the QR code under Devices, Phone in the web app.
- The app checks GitHub for new versions and links to the download.

### Changed
- The Phone tab in the web app points Android users to the app.
- Devices marks an Android app that's older than the hub as out of date.

## [0.2.2] - 2026-12-17

### Added
- `tailclip rotate-token` replaces the hub's token, for when it may have leaked. Devices paired with the old token stop syncing until you pair them again.

## [0.2.1] - 2026-12-17

### Fixed
- The hub no longer writes the pairing link, which includes your token, to its log. Run `tailclip pair` to see it.
- The hub's token folder, history and stored files are readable only by your user.
- `TAILCLIP_NOTIFY_SEND` works as another name for `TAILCLIP_NOTIFY`.

## [0.2.0] - 2026-12-17

### Added
- The hub checks GitHub for new releases every 6 hours and offers them in the Devices panel. **Update hub** downloads the build for your machine, checks it against the release's SHA256SUMS, swaps it in and restarts. `tailclip update` does the same from a terminal.
- Mac and Windows agents update themselves from the hub after it updates, so one click updates every device.
- Release builds: static Linux binaries for x86_64 and ARM64. Installing the hub no longer needs Rust: download one file and run `tailclip-rs --install`.
- Scan a QR code to pair a phone.
- The Devices panel shows each device's agent version and marks ones that are out of date.
- `tailclip-rs --rollback` puts back the version an update replaced.

### Changed
- The web app, agents and installers are built into the hub binary, so an update replaces everything at once.
- Passwords copied from a password manager that marks them as private (1Password, KeePassXC and most others) stay on the device they were copied on.
- Received files never overwrite a different file with the same name in `Downloads/TailClip`; the new one is saved as "name (2)".
- Copied images without a file name are named after the time they were copied, like "Screenshot 2026-12-17 at 14.05.09.png".
- Clearer notifications on macOS and Linux.

### Fixed
- The Mac agent re-read the whole clipboard twice a second and could send the same image twice.
- The Mac agent sent whatever was on the clipboard when it started, which could replace a newer clip from another device.
- A file sent through TailClip could run as a web page on the hub when opened in a browser. Files now always download, except images.
- Only one Windows agent runs at a time.

## [0.1.0] - 2026-12-17

First release: the hub with its built-in Wayland agent, the Mac, Windows and Android clients, and the web app.
