# TailClip peer protocol, version 1

Every TailClip app (Mac, Windows, Linux, Android) speaks this. There are three
implementations: Rust in `core/` (Windows, Linux, the `tailclipd` test daemon),
Swift in `macos/`, and Kotlin in `android/`. `scripts/protocol-check.sh` runs
them against each other; change this file first, then all three.

## Transport

- HTTP/1.1 on TCP port **8788**, on the device's **Tailscale IPv4 address
  only** (100.64.0.0/10 on the Tailscale interface). Never on the LAN or a
  mobile carrier's network, which can use the same range.
- Every request carries:
  - `X-TailClip-Key`: lowercase hex of HMAC-SHA256(group key,
    `"tailclip-p2p-v1 request"`). The group key itself never travels after
    pairing. Compare in constant time; answer 401 on a mismatch.
  - `X-TailClip-Peer`: the caller's `PeerInfo` as JSON, base64url without
    padding. The receiver records the caller, using the address the
    connection came from instead of the one claimed.
- Requests and replies are JSON (`Content-Type: application/json`) except
  `/v1/blob`.

## Types

```text
PeerInfo { id, name, platform: "macos"|"windows"|"linux"|"android", addr: "ip:8788" or "", version }

Clip {
  id: string,            random, unique
  origin: string,        PeerInfo.id of the device it was copied on
  origin_name: string,
  stamp: u64,            hybrid logical clock, see below
  kind: "text"|"image"|"file",
  text?: string,         kind "text" only
  name?: string,         file name, "image" and "file"
  mime?: string,         "image" and "file"
  size: u64,             bytes of the text (UTF-8) or of the file
  sha256: string,        lowercase hex of the text (UTF-8) or of the file
  created_at: string     RFC 3339, for display only, never for ordering
}

Hello { me: PeerInfo, clock: u64, newest: Clip|null, peers: [PeerInfo] }
PushReply { accepted: bool, newest: Clip|null }
```

## Ordering

Clips are ordered by `(stamp, origin)`; the greater pair is newer.
- **Making a clip:** each device keeps `clock`, the largest stamp it has
  seen. A new local clip gets `stamp = max(now in ms, clock + 1)`, and `clock`
  becomes that stamp.
- **Receiving a clip:** `clock = max(clock, clip.stamp)`.

A device keeps exactly one clip, the newest.

## Endpoints

| Request | Answer |
|:--|:--|
| `GET /v1/hello` | `Hello`. The receiver also learns the caller. |
| `POST /v1/clip` with a `Clip` | `PushReply`. If the clip is newer, the receiver keeps it and applies it (`accepted: true`); otherwise it answers with its newer clip. |
| `GET /v1/newest` | The receiver's newest `Clip`, or `null`. |
| `GET /v1/blob/<sha256>` | The bytes of an image or file the receiver has, or 404. `Content-Type` is the clip's mime type. |

## Behavior

- **Discovery:**
  - Computers read `tailscale status --json` and try port 8788 on online
    devices of the same Tailscale user.
  - Everyone merges the `peers` list of every `Hello` (gossip).
  - Android can't read Tailscale's status and relies on gossip and its invite.
- **Sending:** after a local copy, `POST /v1/clip` to every known peer in
  parallel, with 3 s timeouts.
- **Catching up:** `GET /v1/hello` to known peers on start, when the network
  or the Tailscale address changes, and (phones) when the screen turns on.
- **Images and files:** the clip announces them; receivers fetch
  `/v1/blob/<sha256>` from the origin, or from any peer that has it.
  - Automatic downloads stop at 150 MB, and phones on mobile data at 25 MB.
  - A device serves only blobs it holds: its newest clip's, and the ones it
    sent or received recently.
- **Private content:** clips marked secret by password managers are never
  sent:
  - macOS: `org.nspasteboard.ConcealedType` and related types;
  - Windows: `ExcludeClipboardContentFromMonitorProcessing`;
  - Linux: `x-kde-passwordManagerHint`;
  - Android: `EXTRA_IS_SENSITIVE`.

## Pairing

The first device creates a 32-byte random group key. An invite is
`tailclip://join?k=<key, base64url without padding>&p=<inviting device's ip:8788>`,
shown as a QR code (phones scan it) or copied as text (computers paste it).
