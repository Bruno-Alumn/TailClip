# Security

TailClip moves everything you copy between your devices, so its security model
matters more than most small projects'.

## The apps (0.4 and later)

- **Group key.** The first device creates a 256-bit key; others join with an
  invite or QR code that carries it. It's stored in the Keychain on a Mac and
  in app-private storage on Windows, Linux and Android, out of backups.
- **Requests.** Devices send an HMAC derived from the key, never the key
  itself, and answer 401 to anything without it. They listen only on their
  Tailscale address; traffic travels inside Tailscale's WireGuard tunnels.
- **Leaving.** **Leave Group** in Settings forgets the key on that device. To
  shut a device out, create a new group and invite the others again. **Remove**
  only takes a device off this device's list: it still has the key, and is back
  on the list once it connects.
- **Linux firewall.** The Linux packages open port 8788 to 100.64.0.0/10 only.

## What protects your clipboard (the 0.3 hub)

- **Tailscale.** The hub listens only on the machine's Tailscale address and on
  `127.0.0.1`, never on your LAN or the internet. Traffic between devices travels
  inside Tailscale's WireGuard tunnels; TailClip's own HTTP is not encrypted on
  top of that, so keep the port off any other network (`deploy/open-firewall.sh`
  opens it to the Tailscale range only).
- **A shared token.** Every request carries a 256-bit token, compared in constant
  time. The hub creates it in `~/.config/tailclip/token` (readable only by your
  user). Each device keeps a copy: `~/.config/tailclip/config.json` on a Mac,
  `%APPDATA%\TailClip\config.json` on Windows, `~/.config/tailclip/agent.sh` in
  Termux, and an HttpOnly cookie in a browser. Anyone with the token can read and
  write your clipboard, so treat it like a password. There is one token for all
  devices: to revoke it, run `tailclip rotate-token` on the hub and pair
  your devices again.

- **Files never run as pages.** The hub serves stored files as downloads with
  `Content-Security-Policy: sandbox` and `nosniff`; only raster images are shown
  inline.
- **Password managers.** Agents skip clipboard contents marked as private
  (`org.nspasteboard.ConcealedType` and related types on macOS,
  `ExcludeClipboardContentFromMonitorProcessing` and `CanUploadToCloudClipboard`
  on Windows, `x-kde-passwordManagerHint` on Linux).

## The Android app

- The app talks to your other devices, and to a hub if you paired one, over
  plain HTTP like every other client, so it allows cleartext traffic. Use it only
  with Tailscale on: the WireGuard tunnel is what encrypts that traffic.
- It keeps the group key, and a hub's address and token, in app-private storage,
  excluded from cloud backups and device-to-device transfers, and never logs
  them. It pairs only from a code or link you scan or paste in the app; no other
  app can pair it.
- It skips clipboard contents Android marks as sensitive when sending. Received
  files go to `Download/TailClip`, where other apps with storage access can see
  them, like any download.
- Releases are signed with one key held by the owner. An APK signed with any
  other key can't update an installed TailClip.

## Updates

- The hub asks `api.github.com` for this repository's latest release every 6
  hours (`TAILCLIP_UPDATE_CHECK=0` turns that off). It installs one only when a
  signed-in user presses **Update hub** or runs `tailclip update`, unless
  `TAILCLIP_AUTO_UPDATE=1` is set.
- An update downloads the binary for the hub's platform and the release's
  `SHA256SUMS` over HTTPS, refuses a binary whose hash doesn't match, runs it
  with `--version` and refuses it unless it reports the expected version, keeps
  the old binary as `tailclip-rs.prev`, and only then swaps it in.
- The checksums come from the same release as the binary, so they protect
  against a damaged download, not against someone who controls this
  repository's releases. Releases are built by GitHub Actions from tagged
  commits.
- The apps fetch the `SHA256SUMS` of this repository's latest release from
  `github.com` every 6 hours. They download and install a newer one only when the
  user presses **Update**, or has switched on **Install updates automatically**.
  Downloads come only from this repository's releases, over HTTPS, and have to
  match the release's `SHA256SUMS`. On top of that:
  - Android's installer and the Mac app itself verify the signature, so only an
    app signed with the owner's key replaces the installed one. The Mac app also
    refuses a version older than its own.
  - The Windows installer and the Linux packages aren't signed. For them the
    checksums protect against a damaged download, as for the hub. On Linux root
    takes its own copy of the package, reads the checksums from GitHub itself and
    installs only a newer release, so other programs of the user can't put something
    else behind TailClip's password dialog.
- Agents update from your hub, not from the internet: they fetch their new file
  from the hub with the token, check it against the SHA-256 the hub announced,
  make sure it parses, keep the old file as `.bak`, and restart. Set
  `"auto_update": false` in an agent's `config.json` to turn that off.

## Known limits

- Each app stores the newest clip and recent images and files unencrypted in its
  own data folder, readable only by your user. The list of recent clips stays in
  memory. A hub stores the last 30 items,
  files included, in `~/.local/share/tailclip`. Password managers that don't mark
  what they copy as private aren't detected, so those passwords are stored too.
- Device names are chosen by each device and shown to the others; the agents
  treat them as text only.

## Reporting a vulnerability

Please report security issues privately to the repository owner through
GitHub's private vulnerability reporting (Security → Report a vulnerability),
not in a public issue. Include what you found, how to reproduce it, and the
impact you expect.

## Hygiene in this repository

- No secrets, tokens, keys, host names, addresses or personal paths are
  committed. CI runs gitleaks over every push (`.gitleaks.toml`), and
  `.githooks/pre-commit` refuses a commit that would add one -- enable it in
  a clone with `git config core.hooksPath .githooks`.
- Installer scripts carry `__HUB_URL__` and `__TOKEN__` placeholders; the hub
  fills them in only when it serves a script to an authenticated device.
