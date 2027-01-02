# TailClip peer protocol, version 1

Every TailClip app (Mac, Windows, Linux, Android) speaks this. There are three
implementations: Rust in `core/` (Windows, Linux, the `tailclipd` test daemon),
Swift in `macos/`, and Kotlin in `android/`. `scripts/protocol-check.sh` runs
the Swift and Kotlin ones against the Rust one; change this file first, then
all three.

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
- **Redirects:** never follow one. The key would go along, to wherever it points.
- **Sizes:** a device sends text of at most 8,000,000 bytes (UTF-8), and accepts
  request bodies up to 16 MiB, enough for that text with every byte escaped. It
  answers 413 above that. It checks the key, then the declared length, before it
  reads a body.
- **Connections:** one request each; the answer carries `Connection: close`. A
  kept connection can die while a device sleeps, and the next clip would go into
  it. Send small answers in one piece with `TCP_NODELAY` on, or their end waits
  a round trip for their start to be confirmed. A connection on which nothing
  moves for 30 s is closed. Shorter is too short for a network that was gone for 10 s: TCP can take several
  more to notice that it is back. Phones wait only 5 s for a request to start.
- **Connecting early:** as soon as something is copied, while it is still being read, a device may
  connect to the peers that are online, and then send the clip's request on that connection.
  - Not for a copy that won't be sent: first look whether it is private (see "Private content") or
    from an app that is turned off.
  - Use it only within 4 s, since phones hang up after 5 s of silence, and for one request like any other
    connection. If it fails before an answer came, for whatever reason, send the request again on a new
    one: a clip that arrives twice changes nothing. Not if no answer came in time and the peer counts as
    offline by then: it had its time. If there is nothing to send after all, close it.
  - One for each peer is enough, however often something is copied. If it isn't up yet when the clip
    is ready, wait for it. Once it has taken 300 ms, longer than usual even through a relay, make another one
    beside it, and use whichever is there first: the first packets of the early one may have been lost, and TCP
    repeats them only after a second or more. Close the other one. The
    next clip doesn't wait for one that another gets, but makes its own at once.
  - One that can't be made says nothing about the peer by itself: a clip still tries to connect again. But the
    time it waited for the early one counts, so that a peer that is gone is found out in 3 s, not in 6. Leave
    that last try 0.3 s at least: a peer that is back meanwhile answers a new call at once.
- **Packed bodies:** a device that can read them says `X-TailClip-Accept: deflate` on every
  request and every answer. To such a device, a body may be sent packed, with
  `X-TailClip-Encoding: deflate`: raw DEFLATE (RFC 1951, no zlib or gzip wrapper). The
  header is TailClip's own because HTTP libraries unpack `Content-Encoding` by themselves,
  and not all the same way. `X-TailClip-Accept` is a list with commas: skip words you don't know.
  - Whether the other device can is known from the last request or answer that came from it, and
    isn't saved. Without `X-TailClip-Accept` on that, or before there was one, send it plain. If a
    device turns a packed request body down with a 4xx other than 401 and 413, send it once more, plain.
  - Pack JSON of 2,000 bytes or more, if that makes it smaller. Pack an image or file only if a
    sample of it shrinks to under 80%: photos, films and ZIP files of them don't. Use a fast
    level: the others take several times as long to save a little more.
  - DEFLATE can have parts in it that are only stored, and whoever unpacks needn't know. On a fast network,
    packing takes longer than sending, so a file goes by the time that its sender waits, not by a fixed speed.
    Start with packing. Once 8 MB of packed bytes have left without a wait to speak of (buffers on the way can
    swallow that much, however slow the connection is), store what follows, from the next whole byte on. What
    is packed after that must not refer to anything before it, since the packer didn't see it all. Make sure
    that everything is out of the packer first: with some libraries, one call to flush it isn't enough.
    Look every 0.1 s whether storing gets through the file at least a quarter faster than it was packed
    before. If not, go back to packing, and try again only after twice as many bytes as the last time.
  - The limits count unpacked bytes: stop unpacking JSON at 16 MiB (413), and a blob at its clip's `size`.
    A request body that can't be unpacked is a 400. An answer to `/v1/hello` has more around its clip: read
    64 KiB beyond the 16 MiB, packed or not.
  - Limit the packed bytes as well, since blocks that unpack to nothing could go on for ever: those of a
    blob to the bytes that are still missing, an eighth more and 64 KiB; those of JSON as if it weren't packed.
    One that takes more is wrong, and what came of it is thrown away.
  - Whoever has more to pack than it can do at once sends the rest plain.
  - The declared length of a packed answer isn't known when it starts, so a packed blob is sent
    chunked. `Range` and `Content-Range` count the bytes of the file, not the packed ones: the
    answer to `bytes=<n>-` is what comes after the first `n` bytes, packed by itself.
- **A small file with its clip:** a device that takes files along says how large, in bytes, in the
  same list: `X-TailClip-Accept: deflate, file=1000000`. It says less on a network that is paid for
  by the byte, and leaves `file` out where it wouldn't fetch images and files by itself. To such a device,
  `POST /v1/clip` and `/v1/give` may carry the clip's image or file: the body is the JSON and right
  after it the file's bytes, neither of them packed, with `X-TailClip-File: <number of the file's bytes>`.
  - Only a file of at most that many bytes, and of at most 1,000,000, that this device didn't
    send or receive before: the other device may have it then.
  - The receiver keeps the bytes if there are as many as the clip's `size` says and their SHA-256 is
    right, before it takes the clip. Otherwise it goes on without them and fetches the file as usual. That
    goes for a file larger than it takes, too: it may have changed its mind. An `X-TailClip-File` that isn't
    a number (digits only), is more than the body has, or comes with `X-TailClip-Encoding` is a 400.
  - It keeps them only for a clip that it takes, and has them in place before the app hears of the clip.
  - If the connection breaks off, no answer comes in time, or it is a 4xx other than 401 and 413,
    send the clip once more without the file, before the peer counts as offline. If that was a
    connection made early, this is also its second try: there is no third with the file.
  - Wait 5 s for that answer, whatever the file's size: where it takes longer, the clip would only wait for
    its file.
  - If no answer came in time, what is left of the file may still be in front of the second try: give that
    10 s more to connect, however small the file is. For the next 10 minutes, that peer gets its clips without files.
- **Only to a Tailscale address:** addresses come from other devices, and the group's key goes along
  with every call. Call a peer only at an IPv4 address in 100.64.0.0/10 and a port, written the usual
  way (`100.64.0.1:8788`), never at a name or anywhere else; 127.0.0.0/8 is for tests. What comes
  with a `PeerInfo` and isn't such an address counts as `""`.
- **Only through Tailscale:** before a call to an address in 100.64.0.0/10, check
  that the system would send it from this device's own Tailscale address (connect
  a UDP socket and read its local address; that sends nothing). With Tailscale
  off, the call would go out over whatever network there is, and answers aren't
  authenticated. Never use a web proxy for a peer.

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
  name?: string,         file name, "image" and "file", see "Names of files"
  mime?: string,         "image" and "file"
  size: u64,             bytes of the text (UTF-8) or of the file
  sha256: string,        lowercase hex of the text (UTF-8) or of the file
  created_at: string,    RFC 3339, for display only, never for ordering
  html?: string,         the text with its formatting, see "Formatted text"
  to?: string,           PeerInfo.id of the only device it is for, see "For one device"
  items?: u32            how many files and folders were copied together, if the
                         file is a bundle, see "Several files and folders"
}

Hello { me: PeerInfo, clock: u64, newest: Clip|null, peers: [PeerInfo] }
PushReply { accepted: bool, newest: Clip|null }
```

## Ordering

Clips are ordered by `(stamp, origin)`; the greater pair is newer.
- **Making a clip:** each device keeps `clock`, the largest stamp it has
  seen. A new local clip gets `stamp = max(now in ms, clock + 1)`, and `clock`
  becomes that stamp. A clock at the largest number it can hold stays there.
- **What takes long to read:** a computer takes the stamp when something is copied, before
  it reads and packs it. If another device's clip is newer by the time it is ready, the
  copy isn't sent, and only shows up in the list of recent clips. What someone shares
  from a phone gets its stamp when it is sent.
- **Receiving a clip:** `clock = max(clock, clip.stamp)`.

A device keeps exactly one clip, the newest. The apps also list the last few clips
they sent or received, in memory only; that list never travels. A text that someone pins stays in it and is
saved, on that device alone. Copying one of them
again makes a new clip of it.

## Formatted text

A text can come with the same as HTML, in `html`, which a device puts on its clipboard next
to the text. Everything else goes by the text: `size`, `sha256`, and what counts as the same
clip. A version that doesn't know `html`, and a 0.x hub, leave it out.

- **Limits:** a text of at most 200,000 bytes, and 500,000 bytes of HTML. Beyond that,
  only the text is sent. Many apps make the HTML when it is asked for, so a device doesn't
  ask for that of a longer text.
- **What it is:** a whole page or a piece of one, as the app gave it. It is always UTF-8,
  whatever it says itself, so a computer puts `<meta charset="utf-8">` in front when its
  clipboard doesn't know that. Windows' "HTML Format" is unwrapped and wrapped again. What a
  Mac app only has as RTF is turned into HTML.

## For one device

A clip can be meant for one device only: it travels in `POST /v1/give` instead of
`/v1/clip`, straight to that device, with its ID in `to`. Phones send this way, from the
share sheet. Every device takes it.

- **The receiver** puts it on its clipboard like any other clip, whatever its stamp: it sets
  `stamp` to `max(stamp, clock + 1)`, and `clock` to that. It takes the same `id` only once.
- **It stays there.** The receiver never names it in a `Hello`, a `PushReply` or `/v1/newest`,
  which go on with the group's newest clip, and doesn't pass it to a 0.x hub. It writes neither
  the clip nor its text to disk.
- **The group goes on.** A clip that is newer than the group's newest is accepted as always. If the
  given one is newer still, the clipboard keeps that, and the other only joins the recent clips.
  The same goes for something copied here before the given one came, if it took long to read: the
  group gets it, and the clipboard stays.
- **The sender's** newest clip and clipboard stay what they were. The file is fetched from it like any other.
- Copied again from the list of recent clips, it is an ordinary clip, for everyone.
- A device older than 0.22 answers 404. Nothing is sent later: a device that doesn't answer
  doesn't get the clip, and the sender says so.

## Several files and folders

Several files copied at once, or a folder, travel as one clip of kind `file`: a ZIP
file, called a bundle here. `items` says how many files and folders were copied. A
version that doesn't know `items` ignores it and saves the ZIP. Every device sends
and unpacks bundles; phones send files, but no folders.

- **Name:** `Photos.zip` for one folder, `a.pdf and 2 more.zip` for several items.
  Apps show it without `.zip`.
- **Limits:** 150,000,000 bytes for the whole ZIP file, and 2,000 files and folders. If there is
  more, a computer sends only the first file, if it fits, and a phone sends the files
  one by one.
- **What can't be read** is left out, and the sending device says so.
- **Packing:** the same files give the same bytes on every device, so a copy can be
  told apart from the one before by its SHA-256.
  - Entries aren't compressed, have no extra fields or comments, and follow one
    another without gaps; so does the list at the end. Sizes and checksums are in the
    headers in front of the bytes.
  - Version 2.0, made by 3.20 (Unix), flags `0x0800` (names in UTF-8), time 0, date
    1980-01-01, mode 0644 for files and 0755 for folders.
  - macOS stores an "ü" as two characters; Macs send it as one (NFC), like the
    others. Names are otherwise sent as they are.
  - What was copied or shared comes in the order the system gives, and what is in a folder in
    the order of the names' UTF-8 bytes. A folder is an entry of its own, in front
    of what is in it.
  - A second item with the same name, whatever its case, becomes `a (2).txt`, at the top
    and inside folders.
  - Links inside folders, `.DS_Store`, `Thumbs.db` and `desktop.ini` are left out.
- **Unpacking:** turn down anything packed differently, and save the ZIP as it is
  instead. Clean each part of a name as for a single file, and turn down two entries
  that end up with one name, or one whose folder isn't listed before it. Never
  overwrite; give the item at the top a new name (`Photos (2)`), and use what an
  earlier unpacking left if it is still the same.
- **Through a 0.x hub** `items` gets lost. A ZIP file that starts with the 14 bytes every
  bundle starts with (`50 4b 03 04 14 00 00 08 00 00 00 00 21 00`) is unpacked too.
- `bundle.zip` next to this file is an example. The tests of all three engines use it.

## Names of files

A name is another device's word, and is made safe before anything is saved under it: only what
follows the last "/" (on Windows, also "\"), at most 200 bytes with its extension kept, and "clip"
instead of nothing, "." or "..". "_" replaces control characters, what can't be seen, and what turns the
direction of the text around: U+00AD, U+061C, U+180E, U+200B, U+200E, U+200F, U+2028 to U+202E,
U+2060 to U+206F and U+FEFF. U+200C and U+200D stay, since Persian and many emoji need them.
Windows also gets "_" for what it doesn't allow in a name, and in front of those it keeps for itself.

## Endpoints

| Request | Answer |
|:--|:--|
| `GET /v1/hello` | `Hello`. The receiver also learns the caller. |
| `POST /v1/clip` with a `Clip` | `PushReply`. If the clip is newer, the receiver keeps it and applies it (`accepted: true`); otherwise it answers with its newer clip. |
| `POST /v1/give` with a `Clip` | `PushReply`, always with `accepted: true` and `newest: null`. For this device only, see "For one device". |
| `GET /v1/newest` | The receiver's newest `Clip`, or `null`. |
| `GET /v1/blob/<sha256>` | The bytes of an image or file the receiver has, or 404. `Content-Type` is the clip's mime type. With `Range: bytes=<n>-`, only what comes after the first `n` bytes: 206 and `Content-Range: bytes <n>-<last>/<size>`, or 416 if there aren't that many. |

## Behavior

- **Discovery:**
  - Computers read `tailscale status --json` and try port 8788 on online
    devices of the same Tailscale user.
  - Everyone merges the `peers` list of every `Hello` (gossip).
  - One address is one device. A device that is heard from replaces any other that was known at its
    address. Gossip that puts another device at a known address is old news: ignore it.
  - Android can't read Tailscale's status and relies on gossip and its invite. It
    asks the inviting device at every catch-up until that has answered.
  - A round looks for peers that are away. A device that comes back says hello
    itself, so rounds only find what that missed: every 30 to 60 s while a peer
    went offline within the last hour (or none is known yet), otherwise every 5
    minutes.
  - A known peer that is offline is tried in every round. Addresses where nothing
    answered as TailClip are left alone for 5 minutes.
  - A peer with this device's own address is an earlier identity of this device:
    drop it, and don't take it back from gossip.
  - A computer that greets a device and gets its own ID back, from another address, was set up from a copy of that
    one's disk, or that one from its. It takes a new ID, keeps it, and says hello to everyone again. Otherwise the two
    never hear of each other, and the others take them for one device that keeps moving. If both do so at once, no harm is done.
    Android keeps an app's ID out of backups and transfers.
  - The user can take an offline peer off a device's list. That device remembers
    the ID, doesn't take the peer back from gossip, and forgets the ID once it hears
    from the peer itself. The other devices aren't told.
- **Sending:** after a local copy, `POST /v1/clip` to every known peer in
  parallel, with 3 s to connect, whatever the length of the clip. Wait 15 s for the answer, and a second
  longer for every 100 kB: a long text on a slow connection is still on its way after it has been
  handed over. Count the JSON as it is without packing. Otherwise a text that packs well wouldn't outlast
  a pause that it would outlast plain.
  - An app that tells the user whether a device has it, as on a phone, needn't let them wait that long for a no:
    one that is shown as offline counts as one that doesn't have it, though the clip may still get there.
- **Offline:** a peer is offline when it doesn't answer, or answers 401. One
  that answers but turns a clip down is still online.
  - A hello has 3 s to connect and 5 s for its answer.
  - A clip that is sent and a blob that is fetched have more time than that. If nothing has come from the peer for
    2 s meanwhile, ask it `GET /v1/hello` on a connection of its
    own, only to see whether it is there: any answer but a 401 says so. Hang up once the answer starts, or name
    a clip in `X-TailClip-Have` that is newer than any: a long text in it would be in front of what is on its way. Give that 8 s, or twice as long as its
    last such answer took if that is more: on a connection of 10 kB/s that is full of a clip, a hello takes more
    than 7 s. Ask again 2 s after each answer. For a clip, this begins once the peer has taken the call:
    connecting has a limit of its own, and most copies also go to some device that is away.
  - If it doesn't answer, it counts as offline at once, about 10 s after it went silent, but what is on its way
    keeps its time. An answer to the next hello makes it online again, and so does whatever else comes from it but
    a 401. That says nothing else about it: its name or address may have changed since the transfer began, and if it was
    taken off the list, it stays off. Bytes that were handed over to the system are no sign of the peer.
- **Catching up:** `GET /v1/hello` to every known peer on start, after sleep,
  when the network or the Tailscale address changes, when the user opens the
  app, and when the screen turns on (phones).
  - Right after a start, sleep or such a change, Tailscale may not reach anyone yet. A computer that knows
    others and finds none of them there asks again after 5 s, and after another 10 s.
  - When only its screen turned on, a phone asks the computers first, and the other phones only if no
    computer answered within a second, if a computer's answer broke off, or if it still waits for a file
    from one of them. Each screen would otherwise wake every other phone. A computer whose newest clip is
    older than the phone's, or that has none while the phone does, doesn't count as an answer. A device that
    was away says hello itself when it is back.
- **Handing over:** the caller of `/v1/hello` compares the answer's `newest`
  with its own.
  - The peer's is newer: take it.
  - The peer's is older: it missed something, so `POST` it our newest clip.
  - The peer's is `null`: it has only just joined. Send nothing; it would paste
    an old clip. It takes its first clip from its own hello, without pasting.
- **Images and files:** the clip announces them; receivers fetch
  `/v1/blob/<sha256>` from the origin first, then from other online peers, then
  from the rest.
  - If nobody has it yet, try again after 5 s, 15 s, 1, 5 and 15 minutes, then
    after a day, and whenever a device comes back in between. Stop once a newer
    clip arrives, unless someone asked for this one. The same file sent again is a new clip,
    but not a reason to stop: whoever waits for these bytes gets them. A device that can't be reached for the file counts as
    offline, so that its next hello is noticed as its return.
  - A file that has arrived is a reason to ask that device for any other one that is waited for: that may have timed out
    beside it. A device that is back only because an answer to such a request came from it is no reason before that. If
    the file didn't get here whole, count the device as offline again, so that its next hello is the reason: files
    that break off at the same place each time, or are wrong, would be asked for without a pause otherwise.
  - What arrived before a connection broke is kept for a day. The next try, from
    whichever device, asks for the rest with `Range`. A device older than 0.16 answers
    200 with the whole file: start over. A broken connection also makes the other device
    count as offline.
  - Keep the bytes only if the SHA-256 of the whole file matches; if it doesn't, throw
    away what was kept too. Ask for and serve only names
    that are 64 lowercase hex digits.
  - Automatic downloads stop at 150,000,000 bytes, and phones on mobile data at 25 MB.
  - A device serves only blobs it holds: its newest clip's, and the ones it
    sent or received recently (20 on computers, 5 on phones), also after a
    restart. A file that was edited since it was copied is a 404: nobody could use the bytes. So is
    one that the user has cleared from the list: the device's own copy goes with it, but neither the
    file that was copied nor what is in Downloads. Clearing changes nothing on the other devices.
    The newest clip's file stays, and so does one that was sent to a single device.
  - `name` comes from another device: save under its last path component only,
    without characters the system refuses.
  - A PNG goes on a computer's clipboard as a picture and as the file it was saved as, since
    file managers only paste files. Not one called `Screenshot 2026-12-25 at 08.09.10.png`,
    which is what the apps call a picture that was copied without being a file: some apps would
    paste the file as an attachment or a path.
- **Large files:** one file can have up to 2,000,000,000 bytes. One of more than
  150,000,000 is announced like any other, but fetched only when someone asks for it: the app
  says that it is there and has a button. Asked for, it is fetched to the end, also after a
  newer clip, and tried again like the others.
- **Private content:** clips marked secret by password managers are never
  sent:
  - macOS: `org.nspasteboard.ConcealedType` and related types;
  - Windows: `ExcludeClipboardContentFromMonitorProcessing`;
  - Linux: `x-kde-passwordManagerHint`;
  - Android: `EXTRA_IS_SENSITIVE`.

## Not sending what the other device has

A `Hello` names the newest clip, and most of the time the caller has that already. So:

- The caller of `/v1/hello` adds `X-TailClip-Have: <stamp>-<origin>`, for the clip it would name
  as `newest` in a `Hello` of its own. Without a clip, it leaves the header out, and also if
  the origin isn't printable ASCII or is longer than 200 characters. The stamp ends at the first `-`; an origin may have more.
- If the answering device's newest clip isn't newer than that, it leaves `text` and `html` out of
  `newest`, and nothing else. By the ordering, the caller doesn't take such a clip.
- A `PushReply` leaves them out the same way if its `newest` isn't newer than the clip that was sent.
- Never take or store a clip of kind `text` that comes without `text`.
- A device that doesn't know the header sends everything, as before 0.28.

## Pairing

The first device creates a 32-byte random group key. An invite is
`tailclip://join?k=<key, base64url without padding>&p=<inviting device's ip:8788>`,
shown as a QR code (phones scan it) or copied as text (computers paste it).
