# Working in this repository

## Commits and pull requests

Every commit is the owner's and the owner's alone:

- Author and committer: `Bruno-Alumn <171815746+Bruno-Alumn@users.noreply.github.com>`.
- No `Co-Authored-By` or `Co-authored-by` lines, and no "Generated with" or
  other AI credit, in commit messages or pull request descriptions.
- Dates in UTC: commit with `TZ=UTC`.
- Merge by fast-forwarding `main` to the reviewed commit. GitHub's own squash
  merge writes the account's display name as the author and carries every
  co-author line it finds, so it is not used.

`.claude/settings.json` turns Claude Code's attribution off for every session
here, the `commit-msg` hook in `.githooks` strips any co-author line that gets
through and refuses another author, and CI's "Commit authors" check fails a
pull request or a push to `main` that breaks either rule. Enable the hooks per
clone with `git config core.hooksPath .githooks`.

## Layout

- `hub-rust/` is the hub that runs in production (Axum HTTP + SSE, plus the
  built-in Wayland agent on Linux). `src/assets.rs` compiles `web/`, `clients/`,
  `cli/tailclip` and the systemd unit into the binary; `src/update.rs` checks
  GitHub releases and swaps the binary; `src/setup.rs` handles `--install`,
  `--rollback` and `--version`. `hub-python/` is the older reference hub with
  the core API (no updates or QR pairing); keep the shared endpoints compatible.
- `clients/` holds the device agents and the installer templates the hub serves
  at `/install/*`. The protocol (headers, SSE events `hello`, `clip`, `peers`,
  `delete`, `clear`, `update`) is shared by every client: change it only in a way
  all of them keep working with. The Mac and Windows agents update themselves
  when their file's SHA-256 differs from the one in `hello`, so the hub must
  serve them byte for byte.
- `android/` is the Android app (Kotlin, Compose; package
  `io.github.brunoalumn.tailclip`, permanent). `Sync.kt` holds the foreground
  service and what happens to received clips, `Startup.kt` what brings it (and
  Tailscale) back after a reboot or a kill, `PeerNode.kt` the peer protocol, `Sending.kt` the share target and
  Quick Settings tile, `MainActivity.kt` the screens. Its version comes from
  `VERSION`. Release APKs are signed with the owner's key (`TAILCLIP_KEYSTORE*`
  environment variables); never commit a keystore.
- `macos/` is the Mac menu bar app (Swift, SwiftUI, SwiftPM + Makefile; bundle ID
  `io.github.brunoalumn.tailclip`). `Engine/` speaks the peer protocol
  (`docs/design/protocol.md`) and bridges to a 0.x hub; `Clipboard/` watches the
  pasteboard; `Mover.swift` offers to move an app opened from its disk image to Applications; `UI/` holds the menu panel, Settings and the welcome window.
  `make` builds and signs a universal `dist/TailClip.app` (version from `VERSION`);
  `scripts/release-macos.sh` notarizes and attaches the DMG to a release.
  `TailClip --snapshot <dir>` renders the screens to PNGs, light and dark; CI keeps them.
- `desktop/` is the Windows and Linux tray app: Rust, `tailclip-core`, a Slint UI
  (`ui/app.slint`, Fluent style). `src/clip/` holds the event-driven clipboard
  code per platform (`win.rs`: Win32 clipboard listener; `linux/`: Wayland
  data-control, or X11 where there is none, which on GNOME means XWayland), `src/tray.rs` the tray (`tray-icon` with a flyout on Windows;
  a StatusNotifierItem through `ksni` on Linux, whose menu is the main UI because
  Wayland can't place a pop-up by the icon), `src/keys.rs` the shortcut on Linux, which the desktop
  keeps (XDG portal). Build on the target OS with
  `cargo build --release`. On Linux, "Open at login" installs the systemd user
  service `tailclip.service` (graphical-session.target) when the session has one.
- `core/` is the Rust engine for Windows and Linux plus `tailclipd`, a headless
  node for testing. Keep `core/`, `macos/` and `android/` in step with
  `docs/design/protocol.md`; the HMAC test vector and `docs/design/bundle.zip` (several
  files as one clip: `bundle.rs`, `FileBundle.swift`, `FileBundle.kt`) are shared.
- `web/` is the web app and PWA; `web/icons/` its icons. `assets/icon/` holds the
  master icon and the macOS/Windows icon files.

## Releases

1. Bump the version in `VERSION`, `hub-rust/Cargo.toml` (then build so
   `Cargo.lock` follows), `VERSION` in `clients/macos_agent.py` and
   `$AgentVersion` in `clients/windows_agent.ps1`, and add a `## [x.y.z]`
   section to `CHANGELOG.md`. `scripts/check-version.sh` checks all of them.
2. Commit, then tag `vX.Y.Z` on `main` and push the tag. `release.yml` builds
   static musl binaries for x86_64 and aarch64, writes `SHA256SUMS`, and
   publishes the release with that changelog section as its notes. Its bullet
   points are what hubs show when they offer the update. It also checks that
   the Android app builds and runs the hub and engine tests first. Running it by
   hand on a branch rehearses a release without publishing.
3. With the tag checked out on the owner's Mac, run
   `scripts/release-android.sh`. It signs the APK with the key in
   `~/.config/tailclip-android/` (password in the Keychain), attaches
   `tailclip-android.apk` to the release and adds it to `SHA256SUMS`. The key
   is never uploaded anywhere. `scripts/release-macos.sh` does the same for the Mac
   app. Both end with `scripts/attach.sh`, which takes turns, so they can run side by side.

## Installers

- **Mac:** `macos/` `make dmg` makes a notarized disk image with a link to
  Applications; `scripts/release-macos.sh` attaches it to a release.
- **Windows:** `packaging/windows/TailClip.iss` (Inno Setup 6), a per-user
  install into `%LOCALAPPDATA%\Programs\TailClip` with no admin prompt. Built
  by the release workflow on GitHub's Windows runners, x64 and ARM (`/DArch=arm64`):
  `TailClip-Setup-<v>-windows-x64.exe` and `…-arm64.exe`.
- **Linux:** `packaging/linux/package.sh` makes a `.deb` (amd64, arm64), an
  `.rpm` (x86_64, aarch64) and an Arch `.pkg.tar.zst` (x86_64). Their install scripts open TCP 8788 to
  100.64.0.0/10 in firewalld or ufw, and remove it again on uninstall.
- The desktop apps' update check picks the installer whose name ends with its
  platform's suffix (`installer_suffix()` in `desktop/src/update.rs`); keep the
  file names in step.

## Checks before committing

- `scripts/check-all.sh` runs everything below side by side, with the right compiler and JDK.
- `scripts/app-check.py` runs the real Windows or Linux app against `tailclipd` through the
  system's clipboard. CI runs it on Windows (x64 and ARM) and Linux, and keeps screenshots;
  the release workflow runs it on the app its Windows installer installed, and there
  `scripts/update-check.ps1` clicks "Update and restart" and waits for the new version.
  A rehearsal also runs `scripts/linux-update-check.sh` in Debian, Ubuntu, Fedora, openSUSE
  and Arch containers, where the app's update helper installs the latest release.
- `scripts/web-check.mjs` opens the web app in Chrome, light and dark, on a phone and on a
  computer, and reports low contrast, what sticks out of the page, controls without a name and
  errors. CI keeps its screenshots.
- `scripts/phone-check.py` runs the real Android app on an emulator against `tailclipd` on the same
  phone: pairing, clips both ways, and every screen, light, dark and with the largest letters.
  CI keeps its screenshots. Only on an emulator whose image allows `adb root`, never on a phone.
- `scripts/mac-move-check.sh` opens the Mac app from a disk image and lets it move to
  Applications. Only on CI: it replaces the TailClip that is installed.
- `cd hub-rust && cargo test`. On a Mac with a shimmed `cc`, add
  `CC=/usr/bin/cc CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=/usr/bin/cc`.
- After changing how the apps sync: `cargo test` in `core/`, `swift test` in
  `macos/`, `./gradlew testDebugUnitTest` in `android/`, then
  `scripts/protocol-check.sh`, which runs the Swift and Kotlin engines against
  the Rust one on 127.0.0.1. It needs JDK 17 or later for the Android half.
- Nothing personal in the tree: no Tailscale addresses or MagicDNS names, host
  names, home paths or tokens. `gitleaks git --config .gitleaks.toml` and the
  pre-commit hook catch tokens, not names; check those by eye.
