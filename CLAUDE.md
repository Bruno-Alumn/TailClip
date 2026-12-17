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
  built-in Wayland agent on Linux). `hub-python/` is the older reference hub with
  the same API; keep the two compatible.
- `clients/` holds the device agents and the installer templates the hub serves
  at `/install/*`. The protocol (headers, SSE events `hello`, `clip`, `peers`,
  `delete`, `clear`) is shared by every client: change it only in a way all of
  them keep working with.
- `web/` is the web app and PWA; `web/icons/` its icons. `assets/icon/` holds the
  master icon and the macOS/Windows icon files.

## Checks before committing

- `cd hub-rust && cargo test`. On a Mac with a shimmed `cc`, add
  `CC=/usr/bin/cc CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=/usr/bin/cc`.
- Nothing personal in the tree: no Tailscale addresses or MagicDNS names, host
  names, home paths or tokens. `gitleaks git --config .gitleaks.toml` and the
  pre-commit hook catch tokens, not names; check those by eye.
