# Security

TailClip moves everything you copy between your devices, so its security model
matters more than most small projects'.

## What protects your clipboard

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
  devices: to revoke one, delete the token file, restart the hub and pair the
  others again.

## Known limits

- Clipboard history (the last 30 items, files included) is stored unencrypted on
  the hub in `~/.local/share/tailclip`. That includes anything you copy from a
  password manager.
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
