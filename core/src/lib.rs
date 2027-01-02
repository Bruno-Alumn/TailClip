//! TailClip's peer-to-peer engine for Windows and Linux (docs/design/protocol.md).
//!
//! Every device runs a node. Nodes on the same Tailscale tailnet that share a group key
//! find each other and keep one thing in sync: the newest clip. There is no hub; a
//! device that was away asks any online peer for the newest clip when it comes back.
//!
//! Wire protocol (HTTP/1.1 on the device's Tailscale address, port 8788):
//!   GET  /v1/hello   who you are, the peers you know, your newest clip
//!   POST /v1/clip    "here is a newer clip" (push)
//!   POST /v1/give    a clip for you alone
//!   GET  /v1/newest  the newest clip you have (catch-up)
//!   GET  /v1/blob    the bytes of an image or file you announced
//! Every request carries `X-TailClip-Key`, derived from the group key, and
//! `X-TailClip-Peer`, the caller's own PeerInfo, so peers learn about each other. Bodies travel
//! packed to a device that says it can unpack them (`packed.rs`).
//!
//! Ordering uses a hybrid logical clock (milliseconds since 1970, but never behind any
//! stamp this device has seen) plus the origin device's ID. With synced clocks the most
//! recent copy wins; a device whose clock is behind still orders after what it has seen.

pub mod bundle;
mod early;
mod packed;
mod save;

pub use save::Saver;

use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

pub const PORT: u16 = 8788;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The longest text a device sends, in UTF-8 bytes. Longer text stays where it was copied.
pub const MAX_TEXT: usize = 8_000_000;
/// The longest text that takes its formatting along, and the most HTML that may say. Apps make
/// the HTML when it is asked for, which holds up a spreadsheet with a hundred thousand cells.
pub const MAX_RICH_TEXT: usize = 200_000;
pub const MAX_HTML: usize = 500_000;
/// The largest file a device sends.
pub const MAX_FILE: u64 = 2_000_000_000;
/// The largest file that is fetched without being asked for.
pub const MAX_UNASKED: u64 = 150_000_000;
/// The largest request body a device accepts: `MAX_TEXT` with room for JSON's escapes.
pub const MAX_BODY: usize = 16 * 1024 * 1024;
/// How many images and files a device keeps for others to fetch.
pub const KEEP_BLOBS: usize = 20;
/// How many clips a device remembers, the newest included, so an older one can be copied again.
pub const KEEP_RECENT: usize = 50;
/// The most text those clips hold together. The newest clip stays, whatever its size.
pub const KEEP_RECENT_TEXT: usize = 4_000_000;
/// How many texts can be pinned, and how long each can be with its formatting.
pub const MAX_PINNED: usize = 50;
pub const MAX_PINNED_TEXT: usize = 100_000;
/// The time between looks around unless a device went missing within the last hour. One that
/// comes or returns says hello itself; the round only finds what that missed.
const CALM: Duration = Duration::from_secs(300);
/// When everyone is asked again after a start, sleep or a network change that left nobody online:
/// Tailscale can take a while to reach the first device.
const ALONE: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(10)];
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macos",
        "windows" => "windows",
        "android" => "android",
        _ => "linux",
    }
}

pub fn log(msg: impl AsRef<str>) {
    let line = format!("{} {}\n", chrono::Local::now().format("%H:%M:%S%.3f"), msg.as_ref());
    // `eprint!` panics once nobody reads the log any more (a terminal that was closed), and
    // in a release build a panic ends the app. Debug builds keep it: tests capture what it prints.
    if cfg!(debug_assertions) {
        eprint!("{line}");
    } else {
        use std::io::Write;
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
}

// ---------------------------------------------------------------------------- types

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Clip {
    pub id: String,
    /// Device ID of the device the clip was copied on.
    pub origin: String,
    pub origin_name: String,
    /// Hybrid logical clock stamp, see `Node::tick`.
    pub stamp: u64,
    /// "text", "image" or "file".
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The text with its formatting, if it has any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// File name, for "image" and "file".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    pub size: u64,
    pub sha256: String,
    pub created_at: String,
    /// Set if the file is a bundle: how many files and folders were copied together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<u32>,
    /// Set if the clip was given to one device only: that device's ID. It is never passed on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

impl Clip {
    fn blank() -> Self {
        Self {
            id: String::new(),
            origin: String::new(),
            origin_name: String::new(),
            stamp: 0,
            kind: String::new(),
            text: None,
            html: None,
            name: None,
            mime: None,
            size: 0,
            sha256: String::new(),
            created_at: String::new(),
            items: None,
            to: None,
        }
    }

    /// Text to send, see `Node::new_clip_since`.
    pub fn text(text: String) -> Self {
        Self { kind: "text".into(), size: text.len() as u64, sha256: sha256_hex(text.as_bytes()), text: Some(text), ..Self::blank() }
    }

    /// Text with its formatting. Without it if that is too long: the text is what matters.
    pub fn rich(text: String, html: Option<String>) -> Self {
        let html = html.filter(|h| !h.is_empty() && h.len() <= MAX_HTML && text.len() <= MAX_RICH_TEXT);
        Self { html, ..Self::text(text) }
    }

    /// An image or file to send.
    pub fn file(kind: &str, name: String, mime: String, sha256: String, size: u64) -> Self {
        Self { kind: kind.into(), name: Some(name), mime: Some(mime), size, sha256, ..Self::blank() }
    }

    /// Several files or a folder to send, packed by `bundle::pack`.
    pub fn bundle(b: &bundle::Packed) -> Self {
        Self { items: Some(b.items), ..Self::file("file", b.name.clone(), "application/zip".into(), b.sha256.clone(), b.size) }
    }

    /// An image or file's name to show. A bundle is called what was copied, not the ZIP file it
    /// travels as.
    pub fn title(&self) -> &str {
        let name = self.name.as_deref().unwrap_or_default();
        self.items.and_then(|_| name.strip_suffix(".zip")).unwrap_or(name)
    }

    /// Whether every one of these words is in the text or the file's name, whatever its case.
    /// Only looks at the start of a long text.
    pub fn has(&self, words: &str) -> bool {
        let inside = match &self.text {
            Some(text) => folded(&text.chars().take(10_000).collect::<String>()),
            None => folded(self.title()),
        };
        folded(words).split_whitespace().all(|w| inside.contains(w))
    }

    /// A file that is only fetched when someone asks for it.
    pub fn is_large(&self) -> bool {
        self.kind != "text" && self.size > MAX_UNASKED
    }

    /// Total order across devices: the later stamp wins, ties go to the higher origin ID.
    pub fn is_newer_than(&self, other: Option<&Clip>) -> bool {
        match other {
            None => true,
            Some(o) => self.is_after((o.stamp, &o.origin)),
        }
    }

    fn is_after(&self, (stamp, origin): (u64, &str)) -> bool {
        (self.stamp, self.origin.as_str()) > (stamp, origin)
    }

    /// A copy without what it says, for a device that has it or something newer.
    fn without_text(&self) -> Self {
        Self {
            id: self.id.clone(),
            origin: self.origin.clone(),
            origin_name: self.origin_name.clone(),
            stamp: self.stamp,
            kind: self.kind.clone(),
            text: None,
            html: None,
            name: self.name.clone(),
            mime: self.mime.clone(),
            size: self.size,
            sha256: self.sha256.clone(),
            created_at: self.created_at.clone(),
            items: self.items,
            to: self.to.clone(),
        }
    }

    /// A text that came without its text, see `without_text`. It is never taken.
    fn is_hollow(&self) -> bool {
        self.kind == "text" && self.text.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PeerInfo {
    pub id: String,
    pub name: String,
    pub platform: String,
    /// "100.x.y.z:8788"; empty when the device doesn't know its own address yet.
    #[serde(default)]
    pub addr: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub me: PeerInfo,
    pub clock: u64,
    pub newest: Option<Clip>,
    pub peers: Vec<PeerInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushReply {
    pub accepted: bool,
    /// The receiver's newest clip when it already had something newer.
    pub newest: Option<Clip>,
}

// ---------------------------------------------------------------------------- keys

/// The secret every device in a TailClip group shares. Created on the first device,
/// copied to others by pairing (a link or QR code).
#[derive(Clone)]
pub struct GroupKey([u8; 32]);

impl GroupKey {
    pub fn generate() -> Self {
        let mut k = [0u8; 32];
        getrandom::fill(&mut k).expect("no randomness available");
        Self(k)
    }

    pub fn from_b64(s: &str) -> Option<Self> {
        let v = B64.decode(s.trim()).ok()?;
        Some(Self(v.try_into().ok()?))
    }

    pub fn to_b64(&self) -> String {
        B64.encode(self.0)
    }

    /// What goes in `X-TailClip-Key`. Derived, so the group key itself never travels.
    pub fn request_token(&self) -> String {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&self.0).expect("any key size works");
        mac.update(b"tailclip-p2p-v1 request");
        hex::encode(mac.finalize().into_bytes())
    }
}

/// `tailclip://join?k=<group key>&p=<ip:port of the inviting device>`
pub fn invite_link(key: &GroupKey, addr: &str) -> String {
    format!("tailclip://join?k={}&p={}", key.to_b64(), addr)
}

pub fn parse_invite(link: &str) -> Option<(GroupKey, Option<String>)> {
    // A mail or a chat may have broken it into lines.
    let link: String = link.split_whitespace().collect();
    let q = link.strip_prefix("tailclip://join?")?;
    let mut key = None;
    let mut peer = None;
    for part in q.split('&') {
        match part.split_once('=') {
            Some(("k", v)) => key = GroupKey::from_b64(v),
            Some(("p", v)) if !v.is_empty() => peer = Some(v.to_string()),
            _ => {}
        }
    }
    Some((key?, peer))
}

// ---------------------------------------------------------------------------- storage

pub fn config_dir() -> PathBuf {
    if let Ok(d) = std::env::var("TAILCLIP_P2P_DIR") {
        return PathBuf::from(d);
    }
    if cfg!(windows) {
        PathBuf::from(std::env::var("APPDATA").unwrap_or_else(|_| ".".into())).join("TailClip").join("p2p")
    } else {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".config/tailclip/p2p")
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    id: String,
    #[serde(default)]
    clock: u64,
    #[serde(default, skip_serializing)]
    newest: Option<Clip>,
    #[serde(default)]
    peers: Vec<PeerInfo>,
    /// Images and files this device can hand out (SHA-256 and path), newest last.
    #[serde(default)]
    blobs: Vec<(String, String)>,
    /// How those files were when they had these contents, by SHA-256.
    #[serde(default)]
    read: BTreeMap<String, FileState>,
    /// IDs of the devices taken off the list, see `Node::remove`.
    #[serde(default)]
    removed: BTreeSet<String>,
    #[serde(default, skip_serializing)]
    pinned: Vec<Clip>,
}

impl Saved {
    /// Reads what can be read. One thing that is missing or makes no sense must not cost the
    /// device its ID, or someone their pinned texts. Also returns whether that was all of it.
    fn from_json(json: &[u8]) -> (Self, bool) {
        if let Ok(saved) = serde_json::from_slice::<Self>(json) {
            return (saved, true);
        }
        fn one<T: serde::de::DeserializeOwned>(v: serde_json::Value, all: &Cell<bool>) -> Option<T> {
            let there = !v.is_null();
            let read = serde_json::from_value(v).ok();
            all.set(all.get() && (read.is_some() || !there));
            read
        }
        fn each<T: serde::de::DeserializeOwned, All: FromIterator<T>>(v: serde_json::Value, all: &Cell<bool>) -> All {
            one::<Vec<_>>(v, all).into_iter().flatten().filter_map(|v| one(v, all)).collect()
        }
        let state = serde_json::from_slice::<HashMap<String, serde_json::Value>>(json);
        let all = &Cell::new(state.is_ok());
        let mut state = state.unwrap_or_default();
        let mut take = |field: &str| state.remove(field).unwrap_or_default();
        let saved = Self {
            id: one(take("id"), all).unwrap_or_default(),
            clock: one(take("clock"), all).unwrap_or_default(),
            newest: one(take("newest"), all),
            peers: each(take("peers"), all),
            blobs: each(take("blobs"), all),
            read: one::<HashMap<_, _>>(take("read"), all).into_iter().flatten().filter_map(|(sha, state)| Some((sha, one(state, all)?))).collect(),
            removed: each(take("removed"), all),
            pinned: each(take("pinned"), all),
        };
        (saved, all.get())
    }
}

fn load_newest(json: &[u8]) -> (Option<Clip>, bool) {
    match serde_json::from_slice::<Clip>(json) {
        Ok(clip) => (Some(clip), true),
        Err(_) => (None, false),
    }
}

fn load_pinned(json: &[u8]) -> (Vec<Clip>, bool) {
    if let Ok(clips) = serde_json::from_slice::<Vec<Clip>>(json) {
        return (clips, true);
    }
    match serde_json::from_slice::<Vec<serde_json::Value>>(json) {
        Ok(items) => {
            let mut clips = Vec::with_capacity(items.len());
            let mut all = true;
            for item in items {
                match serde_json::from_value::<Clip>(item) {
                    Ok(clip) => clips.push(clip),
                    Err(_) => all = false,
                }
            }
            (clips, all)
        }
        Err(_) => (Vec::new(), false),
    }
}

#[derive(PartialEq, Eq)]
enum DiskState {
    /// On-disk state is not known to match a clean snapshot (corrupt or failed write).
    Unknown,
    /// Known absent on disk.
    Absent,
    /// Known present on disk with these exact bytes (by SHA-256).
    Present([u8; 32]),
}

fn bytes_hash(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

/// Persists `state.json`, `newest.json`, and `pinned.json` independently so routine metadata
/// updates never rewrite large clip payloads, and legacy migration stays crash-safe.
struct SplitStore {
    state_path: PathBuf,
    newest_path: PathBuf,
    pinned_path: PathBuf,
    state_disk: DiskState,
    newest_disk: DiskState,
    pinned_disk: DiskState,
    /// The clips that those two files hold. None if that isn't known.
    newest_there: Option<Vec<ClipKey>>,
    pinned_there: Option<Vec<ClipKey>>,
}

/// Tells clips apart without looking at what is in them, which can be megabytes: a clip doesn't
/// change, and sent again it has another stamp.
type ClipKey = (u64, String, String, String);

fn clip_keys<'a>(clips: impl IntoIterator<Item = &'a Clip>) -> Vec<ClipKey> {
    clips.into_iter().map(|c| (c.stamp, c.origin.clone(), c.id.clone(), c.sha256.clone())).collect()
}

/// Clips to save, and what tells them apart.
type Changed = Option<(Vec<ClipKey>, Vec<Clip>)>;

impl SplitStore {
    fn sync(&mut self, node: &Node) -> std::io::Result<()> {
        let (saved, newest, pinned) = node.snapshot(self.newest_there.as_deref(), self.pinned_there.as_deref());
        let state_bytes = serde_json::to_vec(&saved).map_err(std::io::Error::other)?;

        // Write & sync newest.json and pinned.json BEFORE replacing state.json so a crash
        // mid-migration from a monolithic legacy state.json never loses data.
        if let Some((keys, newest)) = newest {
            self.newest_there = None;
            let bytes = newest.first().map(serde_json::to_vec).transpose().map_err(std::io::Error::other)?;
            Self::sync_optional(&self.newest_path, bytes.as_deref(), &mut self.newest_disk)?;
            self.newest_there = Some(keys);
        }
        if let Some((keys, pinned)) = pinned {
            self.pinned_there = None;
            let bytes = (!pinned.is_empty()).then(|| serde_json::to_vec(&pinned)).transpose().map_err(std::io::Error::other)?;
            Self::sync_optional(&self.pinned_path, bytes.as_deref(), &mut self.pinned_disk)?;
            self.pinned_there = Some(keys);
        }
        Self::sync_required(&self.state_path, &state_bytes, &mut self.state_disk)?;
        Ok(())
    }

    fn sync_optional(path: &Path, desired: Option<&[u8]>, disk: &mut DiskState) -> std::io::Result<()> {
        match desired {
            Some(bytes) => Self::sync_required(path, bytes, disk),
            None => {
                if *disk == DiskState::Absent {
                    return Ok(());
                }
                if let Err(e) = remove_over(path) {
                    *disk = DiskState::Unknown;
                    return Err(e);
                }
                *disk = DiskState::Absent;
                Ok(())
            }
        }
    }

    fn sync_required(path: &Path, bytes: &[u8], disk: &mut DiskState) -> std::io::Result<()> {
        let hash = bytes_hash(bytes);
        if *disk == DiskState::Present(hash) {
            return Ok(());
        }
        if let Err(e) = save_over(path, bytes) {
            *disk = DiskState::Unknown;
            return Err(e);
        }
        *disk = DiskState::Present(hash);
        Ok(())
    }
}

/// Reads a file with settings or state. None if there is none. Another program can hold on to it for
/// a moment, as virus scanners do on Windows; what is saved next would replace it.
pub fn read_saved(path: &Path) -> Option<std::io::Result<Vec<u8>>> {
    for _ in 0..10 {
        match fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
            read => return Some(read),
        }
    }
    Some(fs::read(path))
}

/// What a file is called that couldn't be read, or not all of it, once there is a new one. An
/// accident can happen more than once, and what an earlier one left may be all there is of it.
pub fn unreadable(path: &Path) -> [PathBuf; 5] {
    let kind = path.extension().map(|kind| format!(".{}", kind.to_string_lossy())).unwrap_or_default();
    ["", "-2", "-3", "-4", "-5"].map(|n| path.with_extension(format!("unreadable{n}{kind}")))
}

/// Deletes those.
pub fn forget_unreadable(path: &Path) {
    for kept in unreadable(path) {
        let _ = fs::remove_file(kept);
    }
}

/// Files that couldn't be kept yet, as another program holds on to them. Nothing is saved over those.
static NOT_KEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Keeps a file that can't be read, or not all of it, under the first such name that is free.
/// Returns where it is: where it was, if it can't be kept yet.
pub fn keep_unreadable(path: &Path) -> PathBuf {
    keep(path).ok().flatten().unwrap_or_else(|| path.into())
}

/// The same. None if there is no such file any more.
fn keep(path: &Path) -> std::io::Result<Option<PathBuf>> {
    let [names @ .., last] = unreadable(path);
    let kept = names.into_iter().find(|p| matches!(p.try_exists(), Ok(false))).unwrap_or(last);
    // One that nobody may read can still be moved.
    let done = fs::read(path).and_then(|b| private_write(&kept, &b)).or_else(|_| fs::rename(path, &kept));
    let mut not_kept = NOT_KEPT.lock().unwrap();
    not_kept.retain(|p| p != path);
    match done {
        Ok(()) => {
            log(format!("couldn't read all of {}, see {}", path.display(), kept.display()));
            Ok(Some(kept))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && matches!(path.try_exists(), Ok(false)) => Ok(None),
        Err(e) => {
            log(format!("couldn't read {}, nor keep it: {e}", path.display()));
            not_kept.push(path.into());
            Err(e)
        }
    }
}

/// As `private_write`, for a file that `read_saved` reads.
pub fn save_over(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let not_kept = NOT_KEPT.lock().unwrap().iter().any(|p| p == path);
    if not_kept {
        keep(path)?;
    }
    private_write(path, data)
}

/// Removes a file that `read_saved` reads, keeping it aside first if it was marked unreadable.
fn remove_over(path: &Path) -> std::io::Result<()> {
    let not_kept = NOT_KEPT.lock().unwrap().iter().any(|p| p == path);
    if not_kept {
        keep(path)?;
    }
    remove_file_retrying(path)
}

fn remove_file_retrying(path: &Path) -> std::io::Result<()> {
    let mut tries = if cfg!(windows) { 10 } else { 0 };
    loop {
        match fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) if tries > 0 => std::thread::sleep(Duration::from_millis(50)),
            done => return done,
        }
        tries -= 1;
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    // Never the file itself.
    path.with_extension(if path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("tmp")) { "new.tmp" } else { "tmp" })
}

/// Deletes `state.json`, `newest.json`, `pinned.json`, and any `.tmp` or `.unreadable*` siblings.
pub fn forget_state(dir: &Path) {
    let paths = [dir.join("state.json"), dir.join("newest.json"), dir.join("pinned.json")];
    {
        let mut not_kept = NOT_KEPT.lock().unwrap();
        not_kept.retain(|p| !paths.iter().any(|target| target == p));
    }
    for path in &paths {
        let _ = remove_file_retrying(path);
        let _ = fs::remove_file(tmp_path(path));
        forget_unreadable(path);
    }
}

/// Replaces a file in one step, readable only by this user from the moment it exists. What is in it
/// is on the disk before it takes the old one's place: after a power cut, there is one of the two.
pub fn private_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = tmp_path(path);
    let _ = fs::remove_file(&tmp);
    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let written = open.open(&tmp).and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()));
    let done = written.and_then(|()| replace(&tmp, path));
    // Half of a file helps nobody, and copied text can be in it.
    done.inspect_err(|_| drop(fs::remove_file(&tmp)))
}

/// Moves a file over another one. On Windows, that doesn't work while a virus scanner or a backup
/// looks at either.
fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = if cfg!(windows) { 10 } else { 0 };
    loop {
        match fs::rename(from, to) {
            Err(_) if tries > 0 => std::thread::sleep(Duration::from_millis(50)),
            done => return done,
        }
        tries -= 1;
    }
}

/// A file name from another device, made safe to save under: its last path component,
/// without what this system refuses in names.
pub fn safe_file_name(name: &str) -> String {
    safe_name(name, cfg!(windows))
}

fn safe_name(name: &str, windows: bool) -> String {
    let base = name.rsplit(|c| c == '/' || (windows && c == '\\')).next().unwrap_or("");
    let mut s: String =
        base.chars().map(|c| if c.is_control() || is_unseen(c) || (windows && r#"<>:"|?*"#.contains(c)) { '_' } else { c }).collect();
    if windows {
        s.truncate(s.trim_end_matches([' ', '.']).len());
    }
    // File systems stop at 255 bytes; leave room for " (2)" and keep the extension.
    if s.len() > 200 {
        let ext = s.rfind('.').map(|i| s[i..].to_string()).filter(|e| e.len() <= 20).unwrap_or_default();
        let mut end = 200 - ext.len();
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str(&ext);
        if windows {
            s.truncate(s.trim_end_matches([' ', '.']).len());
        }
    }
    // Only now: a long name can be one of these once it is cut.
    if windows {
        let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        // Windows takes these small digits for the others.
        let port = ["COM", "LPT"].iter().any(|p| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && n.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c))));
        if port || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
            s.insert(0, '_');
        }
    }
    if matches!(s.as_str(), "" | "." | "..") {
        s = "clip".into();
    }
    s
}

/// What can't be seen in a name, or turns the direction of the text around, so that "exe" stands
/// where "txt" would. Not the two that join and part letters: Persian and many emoji need them.
fn is_unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What there is of a file that didn't arrive whole: left by a try that ended, or by an app that
/// was closed in the middle of one. A download that is going on writes at least every 30 seconds.
fn leftover(dir: &Path, sha: &str) -> Option<PathBuf> {
    let ended = |name: &str, m: &fs::Metadata| name == format!("{sha}.part") || m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|age| age > Duration::from_secs(60)));
    fs::read_dir(dir).ok()?.flatten().filter_map(|e| {
        let (name, meta) = (e.file_name().into_string().ok()?, e.metadata().ok()?);
        (name.starts_with(sha) && name.ends_with(".part") && ended(&name, &meta)).then(|| (meta.len(), e.path()))
    }).max_by_key(|(size, _)| *size).map(|(_, path)| path)
}

/// Deletes all but the `KEEP_BLOBS` most recent files from an app's blob folder, and
/// downloads that nobody went on with. The clip named by `newest` always stays.
pub fn prune_blobs(dir: &Path, newest: Option<&str>) {
    prune_all_but(dir, newest.as_slice());
}

fn prune_all_but(dir: &Path, keep: &[&str]) {
    let mut kept = 0;
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, Ok(meta)) = (e.path(), e.metadata()) else { continue };
        let Ok(modified) = meta.modified() else { continue };
        if !meta.is_file() {
            continue;
        }
        if keep.iter().any(|k| path.file_name().is_some_and(|f| f == *k)) {
            kept += 1;
            continue;
        }
        if path.extension().is_some_and(|x| x == "part") {
            if modified.elapsed().is_ok_and(|age| age > WORTH_WAITING) {
                let _ = fs::remove_file(path);
            }
            continue;
        }
        files.push((modified, path));
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    for (_, path) in files.into_iter().skip(KEEP_BLOBS.saturating_sub(kept)) {
        let _ = fs::remove_file(path);
    }
}

/// The key of the group that this device is in. An error if there is one that can't be read: that
/// is no reason to begin a new group.
pub fn load_key() -> std::io::Result<Option<GroupKey>> {
    load_key_in(&config_dir())
}

fn load_key_in(dir: &Path) -> std::io::Result<Option<GroupKey>> {
    let Some(read) = read_saved(&dir.join("group.key")) else { return Ok(None) };
    let key = GroupKey::from_b64(&String::from_utf8_lossy(&read?));
    key.map(Some).ok_or_else(|| std::io::Error::other("it isn't a key"))
}

/// Puts this device into the group of `key`, also if it is in another one. One that couldn't be
/// read is kept.
pub fn save_key(key: &GroupKey) -> std::io::Result<()> {
    let dir = config_dir();
    if load_key_in(&dir).is_err() {
        set_key_aside(&dir)?;
    }
    write_key(&dir, key)
}

/// Deletes the group's key. Another program can hold on to it for a moment, as in `read_saved`.
pub fn delete_key(dir: &Path) -> std::io::Result<()> {
    let delete = || match fs::remove_file(dir.join("group.key")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        done => done,
    };
    for _ in 0..10 {
        if delete().is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    delete()
}

/// Puts this device into the group of `key`, unless it is in one: a key that can be read is never
/// replaced, also if it couldn't be a moment ago. Returns the key of the group it is in now.
pub fn enter_group(key: GroupKey) -> std::io::Result<GroupKey> {
    enter_group_in(&config_dir(), key)
}

fn enter_group_in(dir: &Path, key: GroupKey) -> std::io::Result<GroupKey> {
    let old = match load_key_in(dir) {
        Ok(old) => old,
        Err(_) => set_key_aside(dir)?,
    };
    match old {
        Some(old) => Ok(old),
        None => write_key(dir, &key).map(|()| key),
    }
}

/// Keeps a key that couldn't be read under another name. If what is kept is a whole key after all,
/// it goes back to where it was, and is returned.
fn set_key_aside(dir: &Path) -> std::io::Result<Option<GroupKey>> {
    let file = dir.join("group.key");
    let Some(kept) = keep(&file)? else { return Ok(None) };
    let Some(key) = fs::read_to_string(&kept).ok().and_then(|k| GroupKey::from_b64(&k)) else { return Ok(None) };
    replace(&kept, &file)?;
    Ok(Some(key))
}

fn write_key(dir: &Path, key: &GroupKey) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    private_write(&dir.join("group.key"), key.to_b64().as_bytes())
}

// ---------------------------------------------------------------------------- tailscale

#[derive(Debug, Clone)]
pub struct Tailnet {
    pub self_ip: Option<String>,
    pub self_name: Option<String>,
    /// Online devices that belong to the same Tailscale user, by IPv4 address.
    pub online: Vec<(String, String)>,
    /// Online devices of other users, and tagged ones, by IPv4 address. Nobody looks for
    /// TailClip there, but one that joined with an invite isn't offline either.
    pub others: Vec<String>,
}

/// Tailscale's tool, by its whole path. Never by its name alone: the system would then look in
/// folders where anyone can put a program of that name, such as the current one.
fn tailscale_bin() -> Option<PathBuf> {
    std::env::var_os("TAILCLIP_TAILSCALE").map(PathBuf::from).or_else(find_tailscale)
}

/// Whether Tailscale is on this computer, as far as one can see: it may only be turned off.
pub fn has_tailscale() -> bool {
    cfg!(target_os = "linux") && Path::new("/var/run/tailscale").exists() || find_tailscale().is_some()
}

/// Where Tailscale's tool is. The usual folders cost little to look at, so that it is found as soon
/// as it is installed. Windows is only asked for another one once a minute.
fn find_tailscale() -> Option<PathBuf> {
    static OF_SERVICE: Mutex<Option<(Instant, Option<PathBuf>)>> = Mutex::new(None);
    if let Some(p) = tailscale_in(&tailscale_folders(std::env::var_os("PATH").unwrap_or_default())) {
        return Some(p);
    }
    if cfg!(target_os = "macos") {
        return Some(PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale")).filter(|p| can_run(p));
    }
    let mut asked = OF_SERVICE.lock().unwrap();
    match &*asked {
        Some((_, Some(p))) if p.is_file() => return Some(p.clone()),
        Some((when, None)) if when.elapsed() < Duration::from_secs(60) => return None,
        _ => {}
    }
    let now = tailscale_of_service();
    *asked = Some((Instant::now(), now.clone()));
    now
}

fn tailscale_in(folders: &[PathBuf]) -> Option<PathBuf> {
    let name = if cfg!(windows) { "tailscale.exe" } else { "tailscale" };
    folders.iter().map(|f| f.join(name)).find(|p| can_run(p))
}

fn can_run(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    p.is_file()
}

/// The system's own folders come first. On Windows there are no others: `PATH` often has some there
/// that any program can write to, and the service knows of a Tailscale that is elsewhere.
fn tailscale_folders(path: std::ffi::OsString) -> Vec<PathBuf> {
    if cfg!(windows) {
        let programs = ["ProgramW6432", "ProgramFiles"].into_iter().filter_map(std::env::var_os).map(|f| PathBuf::from(f).join("Tailscale"));
        return programs.chain([r"C:\Program Files\Tailscale".into()]).filter(|f| f.is_absolute()).collect();
    }
    // The path of an app that the desktop starts can lack some of these. Fedora and Arch keep snaps elsewhere.
    let usual = ["/usr/bin", "/usr/sbin", "/usr/local/bin", "/run/current-system/sw/bin", "/snap/bin", "/var/lib/snapd/snap/bin"];
    usual.map(PathBuf::from).into_iter().chain(std::env::split_paths(&path).filter(|f| f.is_absolute())).collect()
}

/// On Windows, next to the program of Tailscale's service, wherever it was installed.
fn tailscale_of_service() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE).open_subkey(r"SYSTEM\CurrentControlSet\Services\Tailscale").ok()?;
        let runs: String = key.get_value("ImagePath").ok()?;
        tailscale_in(&[service_folder(&runs, |name| std::env::var(name).ok())?])
    }
    #[cfg(not(windows))]
    None
}

/// The folder of the program that a service runs: `"D:\Tools\Tailscale\tailscaled.exe" -x`, also
/// with variables in it, as in `%ProgramFiles%`.
#[cfg(any(windows, test))]
fn service_folder(runs: &str, variable: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let program = runs.trim().trim_start_matches('"');
    let end = program.to_ascii_lowercase().find(r"\tailscaled.exe")?;
    let (mut path, mut rest) = (String::new(), &program[..end]);
    // A variable is between two percent signs. One that stands for nothing else stays.
    while let Some((before, after)) = rest.split_once('%') {
        path += before;
        match after.split_once('%').and_then(|(name, left)| Some((variable(name)?, left))) {
            Some((value, left)) => (path, rest) = (path + &value, left),
            None => (path, rest) = (path + "%", after),
        }
    }
    path += rest;
    // The rest of a path in a drive's root has to keep its backslash.
    let folder = format!(r"{path}\");
    // From a drive's root, or it would depend on the current folder.
    let from_root = folder.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && folder[1..].starts_with(r":\");
    from_root.then(|| folder.into())
}

/// Tailscale's status from its daemon's own socket, which every user on Linux may read. The
/// command line tool asks the same question, but starting it costs far more than the answer.
#[cfg(target_os = "linux")]
fn ask_daemon(socket: &Path) -> Option<Vec<u8>> {
    use std::io::{Read, Write};
    let mut s = std::os::unix::net::UnixStream::connect(socket).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    s.write_all(b"GET /localapi/v0/status HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\r\n").ok()?;
    let mut answer = Vec::new();
    s.take(32 * 1024 * 1024).read_to_end(&mut answer).ok()?;
    let body = answer.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    answer.starts_with(b"HTTP/1.0 200 ").then(|| answer.split_off(body))
}

/// Asks the local Tailscale daemon which of this user's devices are online.
/// Works on macOS, Windows and Linux; Android apps have no access to it.
pub fn tailnet() -> Option<Tailnet> {
    ask_tailscale().ok().flatten()
}

/// Tailscale's tool was asked and said nothing for too long, as on a computer that is very busy.
/// That doesn't mean that Tailscale is off.
#[derive(Debug, PartialEq)]
struct NoAnswer;

/// As `tailnet`: None if Tailscale isn't there.
fn ask_tailscale() -> Result<Option<Tailnet>, NoAnswer> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("TAILCLIP_TAILSCALE").is_none() {
        if let Some(net) = ask_daemon(Path::new("/var/run/tailscale/tailscaled.sock")).and_then(|b| read_status(&b)) {
            return Ok(Some(net));
        }
    }
    let Some(tool) = tailscale_bin() else { return Ok(None) };
    let mut cmd = Command::new(tool);
    cmd.args(["status", "--json"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    Ok(output_within(&mut cmd, Duration::from_secs(10))?.and_then(|out| read_status(&out)))
}

/// What a command prints, if it succeeds within the limit. One that hangs is ended.
fn output_within(cmd: &mut Command, limit: Duration) -> Result<Option<Vec<u8>>, NoAnswer> {
    use std::io::Read;
    use std::process::Stdio;
    let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return Ok(None) };
    let Some(mut out) = child.stdout.take() else { return Ok(None) };
    let (done, printed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let _ = done.send(out.read_to_end(&mut all).map(|_| all));
    });
    let started = Instant::now();
    let all = printed.recv_timeout(limit);
    // It is about to end, or hangs after it has said everything.
    while all.is_ok() && matches!(child.try_wait(), Ok(None)) && started.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(5));
    }
    let hangs = matches!(child.try_wait(), Ok(None));
    if hangs {
        let _ = child.kill();
    }
    let succeeded = child.wait().is_ok_and(|s| s.success());
    Ok(all.map_err(|_| NoAnswer)?.ok().filter(|_| succeeded || hangs))
}

fn read_status(json: &[u8]) -> Option<Tailnet> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let me = v.get("Self")?;
    let my_user = me.get("UserID").and_then(|u| u.as_i64());
    let v4 = |n: &serde_json::Value| {
        n.get("TailscaleIPs")?
            .as_array()?
            .iter()
            .filter_map(|ip| ip.as_str())
            .find(|ip| ip.contains('.'))
            .map(str::to_string)
    };
    let (mut online, mut others) = (Vec::new(), Vec::new());
    if let Some(peers) = v.get("Peer").and_then(|p| p.as_object()) {
        for p in peers.values() {
            let is_online = p.get("Online").and_then(|o| o.as_bool()).unwrap_or(false);
            let same_user = my_user.is_some() && p.get("UserID").and_then(|u| u.as_i64()) == my_user;
            let (true, Some(ip)) = (is_online, v4(p)) else { continue };
            if same_user {
                let name = p.get("HostName").and_then(|h| h.as_str()).unwrap_or("").to_string();
                online.push((ip, name));
            } else {
                others.push(ip);
            }
        }
    }
    Some(Tailnet {
        self_ip: v4(me),
        self_name: me.get("HostName").and_then(|h| h.as_str()).map(str::to_string),
        online,
        others,
    })
}

// ---------------------------------------------------------------------------- node

#[derive(Debug, Clone)]
pub struct Peer {
    pub info: PeerInfo,
    pub online: bool,
    /// When it stopped answering, if it did since we started.
    pub lost: Option<Instant>,
}

pub struct State {
    pub clock: u64,
    /// What was copied, received or given to this device last.
    pub newest: Option<Clip>,
    /// The group's newest clip, while `newest` is one that was given to this device only.
    behind: Option<Clip>,
    /// The clips before the newest one, latest first. In memory only, never on disk.
    older: Vec<Clip>,
    /// Texts that stay in the list until they are taken off, see `Node::pin`. These are on disk.
    pinned: Vec<Clip>,
    pub peers: HashMap<String, Peer>,
    /// IDs of the devices taken off the list, see `Node::remove`.
    removed: HashSet<String>,
    /// When a device was heard from last, by its ID.
    heard: HashMap<String, Instant>,
    /// Addresses that answered nothing or weren't TailClip, so discovery doesn't retry them every round.
    pub not_tailclip: HashMap<String, Instant>,
}

impl State {
    /// The newest clip that every device has: the one to compare and hand over.
    fn shared(&self) -> Option<&Clip> {
        self.newest.as_ref().filter(|c| c.to.is_none()).or(self.behind.as_ref())
    }

    /// What a list shows: the newest clip, the pinned ones, then the others.
    fn listed(&self) -> impl Iterator<Item = &Clip> {
        let newest = self.newest.as_ref().map(|c| &c.sha256);
        let pinned = self.pinned.iter().filter(move |c| Some(&c.sha256) != newest);
        self.newest.iter().chain(pinned).chain(self.older.iter().filter(|c| !self.is_pinned(&c.sha256)))
    }

    fn can_remove(&self, sha: &str) -> bool {
        !self.is_pinned(sha) && self.older.iter().any(|c| c.sha256 == sha)
    }

    fn is_pinned(&self, sha: &str) -> bool {
        self.pinned.iter().any(|c| c.sha256 == sha)
    }

    fn recent(&self, c: &Clip) -> Recent {
        Recent {
            sha256: c.sha256.clone(),
            kind: c.kind.clone(),
            line: one_line(c),
            origin_name: c.origin_name.clone(),
            created_at: c.created_at.clone(),
            pinned: self.is_pinned(&c.sha256),
            can_pin: can_pin(c),
        }
    }

    /// Makes `clip` the newest. The one before joins the recent clips, where each content is
    /// listed once.
    fn put(&mut self, clip: Clip) {
        let length = |c: &Clip| [&c.text, &c.html].into_iter().flatten().map(String::len).sum();
        let mut room = KEEP_RECENT_TEXT.saturating_sub(length(&clip));
        self.older.retain(|c| c.sha256 != clip.sha256);
        self.behind = if clip.to.is_some() { self.shared().cloned() } else { None };
        if let Some(before) = self.newest.take().filter(|c| c.sha256 != clip.sha256) {
            self.older.insert(0, before);
        }
        self.older.truncate(KEEP_RECENT - 1);
        // Once a text doesn't fit any more, it goes and so does every older one.
        let mut full = false;
        self.older.retain(|c| {
            if c.text.is_some() {
                full |= length(c) > room;
                if full {
                    return false;
                }
                room -= length(c);
            }
            true
        });
        self.newest = Some(clip);
    }
}

/// What a list of recent clips shows of one: never the whole text, which can be megabytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Recent {
    /// Tells `Node::recent_clip` which one it is.
    pub sha256: String,
    pub kind: String,
    /// The start of the text on one line, or the file's name.
    pub line: String,
    pub origin_name: String,
    pub created_at: String,
    /// See `Node::pin`.
    pub pinned: bool,
    pub can_pin: bool,
}

/// A text that isn't too long to be kept on disk and read each time the app starts.
pub fn can_pin(c: &Clip) -> bool {
    c.kind == "text" && [&c.text, &c.html].into_iter().flatten().map(String::len).sum::<usize>() <= MAX_PINNED_TEXT
}

/// What happened, for the app to show or act on (put the text on the clipboard).
// A clip in a box would change what every app matches on, to save bytes in a rare event.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Event {
    Received(Clip),
    PeersChanged,
    /// More of a file has arrived, see `Node::arriving`.
    Arriving,
}

/// An image or file this device has.
struct Held {
    sha: String,
    path: PathBuf,
    /// How the file was when it was last read, and whether it was still this one. None if an
    /// older version didn't write it down.
    read: Option<(FileState, bool)>,
    /// It was copied here for the first time, and hasn't been sent yet.
    new: bool,
}

/// A file's size, and when it was changed last, in nanoseconds.
type FileState = (u64, u64);

fn file_state(path: &Path) -> Option<FileState> {
    state_in(fs::metadata(path))
}

fn state_in(metadata: std::io::Result<fs::Metadata>) -> Option<FileState> {
    let m = metadata.ok()?;
    // 0 for all from before 1970.
    let changed = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    Some((m.len(), changed.as_nanos() as u64))
}

pub struct Node {
    pub me: Mutex<PeerInfo>,
    pub key: GroupKey,
    pub token: String,
    pub state: Mutex<State>,
    pub events: tokio::sync::broadcast::Sender<Event>,
    /// Images and files this device can hand out, newest last.
    blobs: Mutex<Vec<Held>>,
    agent: ureq::Agent,
    /// Where state.json, newest.json, and pinned.json live.
    dir: PathBuf,
    /// Writes state.json, newest.json, and pinned.json.
    saver: Arc<Saver>,
    /// See `leave`.
    left: AtomicBool,
    this: Weak<Node>,
    /// The devices that something is on its way to or from.
    awaited: Mutex<Vec<Weak<Mutex<Silence>>>>,
    /// What the devices can take, by ID, as they said last.
    others: Mutex<HashMap<String, packed::Accepts>>,
    /// See `take_files`.
    takes: Mutex<(u64, PathBuf)>,
    /// Devices, by ID, that a file didn't reach in time along with its clip, and when.
    slow: Mutex<HashMap<String, Instant>>,
    /// Says how many files may still be packed for others, see `PACKING`.
    packing: Arc<tokio::sync::Semaphore>,
    /// See `get_ready`.
    early: Arc<early::Early>,
    look: tokio::sync::Notify,
    /// Something else listens on TailClip's port at this device's address.
    port_taken: AtomicBool,
    /// Tailscale has said whether it is on.
    asked: AtomicBool,
    /// It said nothing when it was asked last.
    silent: AtomicBool,
    /// Goes up when a device comes back or a newer clip takes over, for whoever waits for a file.
    stirs: tokio::sync::watch::Sender<u64>,
    /// How many images and files are being fetched right now.
    fetching: std::sync::atomic::AtomicUsize,
    /// The images and files that are being fetched or waited for, by SHA-256, and whether that was
    /// called off, see `Coming`.
    coming: Mutex<Vec<(String, Arc<AtomicBool>)>>,
    /// How much of the large files that are on their way is here, in percent, by SHA-256.
    arriving: Mutex<HashMap<String, u8>>,
    /// If not all that was saved could be read: where the old file is.
    pub unreadable: Option<PathBuf>,
}

/// See `Node::hold`.
fn hold_in(blobs: &mut Vec<Held>, sha: &str, path: &Path, read: Option<FileState>, copied: bool) {
    let known = blobs.iter().find(|b| b.sha == sha).map(|b| b.new);
    blobs.retain(|b| b.sha != sha);
    blobs.push(Held { sha: sha.into(), path: path.into(), read: read.map(|then| (then, true)), new: known.unwrap_or(copied) });
    let extra = blobs.len().saturating_sub(KEEP_BLOBS);
    blobs.drain(..extra);
}

/// An image or file that is being fetched or waited for, for as long as this lives. Once its clip is
/// taken off the list, it is `off`: what is here of it goes, and nobody gets it.
struct Coming<'a> {
    node: &'a Node,
    off: Arc<AtomicBool>,
}

impl<'a> Coming<'a> {
    fn new(node: &'a Node, sha: &str) -> Self {
        let off = Arc::new(AtomicBool::new(false));
        node.coming.lock().unwrap().push((sha.into(), Arc::clone(&off)));
        Self { node, off }
    }
}

impl Drop for Coming<'_> {
    fn drop(&mut self) {
        self.node.coming.lock().unwrap().retain(|(_, off)| !Arc::ptr_eq(off, &self.off));
    }
}

/// A file that came along with a clip which may still be turned down. Then it goes again.
struct Staged {
    part: PathBuf,
    to: PathBuf,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.part);
    }
}

/// How long a clip's file may take to be handed over along with it, until the answer starts.
const WITH_FILE: Duration = Duration::from_secs(5);
/// How long a device gets no files along with its clips after one took too long.
const SLOW_FOR: Duration = Duration::from_secs(600);

/// How many files are packed for others at once. Each takes a thread for as long as the other
/// device takes to read it; any more are sent as they are.
const PACKING: usize = 8;

const HAS_LEFT: &str = "this device has left the group";

/// How long a device has to take a call.
const CONNECT: Duration = Duration::from_secs(3);

/// How long it has to answer once a clip was handed over. Whether it is there at all shows sooner,
/// see `Awaited`.
const ANSWER: Duration = Duration::from_secs(15);

/// How much longer it has to take the call after that: what is left of the file may still be in front of it.
const LEFT_OVER: Duration = Duration::from_secs(10);

/// How long a device may say nothing while a clip goes to it or a file comes from it, before it
/// is asked whether it is still there.
const QUIET: Duration = Duration::from_secs(2);

/// How long it has to answer that. A slow connection that is full of what is on its way takes some
/// seconds even for this, and drops packets.
const ASIDE: Duration = Duration::from_secs(8);

/// How much longer a clip of so many bytes may take on a slow connection. That counts them as they are
/// without packing, or a long text wouldn't outlast a pause that it would otherwise.
pub(crate) fn on_its_way(bytes: usize) -> Duration {
    Duration::from_secs(bytes as u64 / 100_000)
}

/// How long a file is worth waiting for when no device that is on has it.
const WORTH_WAITING: Duration = Duration::from_secs(24 * 3600);

/// When to try again for a file.
const PATIENTLY: [Duration; 6] = [Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(900), WORTH_WAITING];

/// Waits for a device that a clip goes to or a file comes from. If nothing comes from it for a
/// while, a hello on the side tells whether it is only slow. If it doesn't answer that either, it is
/// shown as offline, until it answers the next one, or something comes after all. What is on its way
/// keeps its time.
struct Awaited(Arc<Mutex<Silence>>);

struct Silence {
    node: Arc<Node>,
    device: PeerInfo,
    ask_at: Instant,
    /// How long it has to answer.
    patience: Duration,
    asking: bool,
    /// Whoever waits for a file is told once this is over: the device was offline until something
    /// came from it, or a file has arrived from it.
    tells: bool,
    over: bool,
}

impl Awaited {
    fn new(node: Arc<Node>, device: PeerInfo) -> Self {
        let silence = Arc::new(Mutex::new(Silence { node: Arc::clone(&node), device, ask_at: Instant::now() + QUIET, patience: ASIDE, asking: false, tells: false, over: false }));
        let mut all = node.awaited.lock().unwrap();
        all.push(Arc::downgrade(&silence));
        // One thread looks after all of them: most have their answer long before anyone is asked.
        // Without it, it is found out later, as the transfer ends.
        let this = Arc::downgrade(&node);
        if all.len() == 1 && std::thread::Builder::new().spawn(move || Self::watch(this)).is_err() {
            all.clear();
        }
        Self(silence)
    }

    /// Asks each device that has been silent for too long, until none is waited for.
    fn watch(node: Weak<Node>) {
        while let Some(node) = node.upgrade() {
            // Whoever is waited for from now on has at least as long.
            let mut next = Instant::now() + QUIET;
            let mut all = node.awaited.lock().unwrap();
            all.retain(|silence| {
                let Some(silence) = silence.upgrade() else { return false };
                let mut now = silence.lock().unwrap();
                if !now.asking && now.ask_at <= Instant::now() {
                    let ours = Arc::clone(&silence);
                    now.asking = std::thread::Builder::new().spawn(move || Self::ask(&ours)).is_ok();
                } else if !now.asking {
                    next = next.min(now.ask_at);
                }
                true
            });
            if all.is_empty() {
                return;
            }
            drop(all);
            drop(node);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    }

    fn ask(silence: &Mutex<Silence>) {
        let (node, id, addr, at, patience) = {
            let now = silence.lock().unwrap();
            (Arc::clone(&now.node), now.device.id.clone(), now.device.addr.clone(), now.ask_at, now.patience)
        };
        let asked = Instant::now();
        // Liveness probes only check reachability, so ask the peer to omit clip bodies.
        let my_id = node.me().id;
        let have = if !my_id.is_empty() && my_id.len() <= 200 && my_id.bytes().all(|b| b.is_ascii_graphic()) {
            format!("{}-{my_id}", i64::MAX)
        } else {
            format!("{}-probe", i64::MAX)
        };
        let answers = matches!(node.get(&addr, Some(&id), "/v1/hello", Some(have), patience), Ok(_) | Err(CallError::Refused(_)));
        let mut now = silence.lock().unwrap();
        now.asking = false;
        if answers {
            // It may well take longer the next time.
            now.patience = ASIDE.max(asked.elapsed() * 2);
        }
        // Nothing came meanwhile.
        if now.ask_at == at && !now.over {
            now.ask_at = Instant::now() + QUIET;
            if answers {
                if node.is_back(&now.device.id, false) {
                    node.stir();
                }
            } else {
                node.mark_offline(&now.device.id, asked);
            }
        }
    }

    /// Something came from it.
    fn heard(&self) {
        let mut now = self.0.lock().unwrap();
        now.ask_at = Instant::now() + QUIET;
        now.tells |= now.node.is_back(&now.device.id, true);
    }

    /// Whether the file is here that was fetched. Any other can be asked for then, also one that timed
    /// out while this one came. Without it, the device has to say hello first, as if it were still
    /// away: two files that never get here would call for each other without a pause otherwise.
    fn fetched(&self, all: bool) {
        let mut now = self.0.lock().unwrap();
        if now.tells && !all {
            now.node.mark_offline(&now.device.id, Instant::now());
        }
        now.tells = all;
    }
}

impl Drop for Awaited {
    fn drop(&mut self) {
        let mut now = self.0.lock().unwrap();
        now.over = true;
        // Not before: a file that always breaks off would be asked for without a pause.
        if now.tells && now.node.is_online(&now.device.id) {
            now.node.stir();
        }
    }
}

/// Why a call to another device failed.
enum CallError {
    /// It didn't answer.
    Gone(String),
    /// It doesn't share our key: it isn't there for us.
    Stranger,
    /// It answered, but turned this request down.
    Refused(ureq::http::StatusCode),
    /// It ended the connection without an answer.
    Cut(String),
    /// It is there, but what was sent or its answer took too long.
    Late(String),
    /// It hung up on us partway, or its answer makes no sense.
    Broken(String),
}

impl CallError {
    fn is_offline(&self) -> bool {
        matches!(self, Self::Gone(_) | Self::Stranger | Self::Cut(_) | Self::Late(_))
    }

    fn text(self) -> String {
        match self {
            Self::Gone(e) | Self::Cut(e) | Self::Late(e) | Self::Broken(e) => e,
            Self::Stranger => "not in this group (wrong key)".into(),
            Self::Refused(status) => format!("answered {status}"),
        }
    }
}

impl Node {
    pub fn open(key: GroupKey, name: String) -> Arc<Self> {
        Self::open_in(config_dir(), key, name)
    }

    /// Opens a node that keeps its state in `dir`.
    pub fn open_in(dir: PathBuf, key: GroupKey, name: String) -> Arc<Self> {
        let _ = fs::create_dir_all(&dir);
        let state_path = dir.join("state.json");
        let newest_path = dir.join("newest.json");
        let pinned_path = dir.join("pinned.json");

        let (mut saved, state_ok, state_disk) = match read_saved(&state_path) {
            None => (Saved::default(), true, DiskState::Absent),
            Some(Ok(bytes)) => {
                let (saved, ok) = Saved::from_json(&bytes);
                let disk = if ok { DiskState::Present(bytes_hash(&bytes)) } else { DiskState::Unknown };
                (saved, ok, disk)
            }
            Some(Err(_)) => (Saved::default(), false, DiskState::Unknown),
        };

        // Load newest.json if present; fall back to legacy state.json only when newest.json does not exist.
        let (newest_ok, newest_disk) = match read_saved(&newest_path) {
            None => (true, DiskState::Absent),
            Some(Ok(bytes)) => {
                let (newest, ok) = load_newest(&bytes);
                // Of a damaged file, what an older version left in state.json is better than nothing.
                if ok {
                    saved.newest = newest;
                }
                let disk = if ok { DiskState::Present(bytes_hash(&bytes)) } else { DiskState::Unknown };
                (ok, disk)
            }
            Some(Err(_)) => (false, DiskState::Unknown),
        };

        // Load pinned.json if present; fall back to legacy state.json only when pinned.json does not exist.
        let (pinned_ok, pinned_disk) = match read_saved(&pinned_path) {
            None => (true, DiskState::Absent),
            Some(Ok(bytes)) => {
                let (pinned, ok) = load_pinned(&bytes);
                if ok || !pinned.is_empty() {
                    saved.pinned = pinned;
                }
                let disk = if ok { DiskState::Present(bytes_hash(&bytes)) } else { DiskState::Unknown };
                (ok, disk)
            }
            Some(Err(_)) => (false, DiskState::Unknown),
        };

        let bad_state = (!state_ok).then(|| keep_unreadable(&state_path));
        let bad_pinned = (!pinned_ok).then(|| keep_unreadable(&pinned_path));
        let bad_newest = (!newest_ok).then(|| keep_unreadable(&newest_path));
        let unreadable = bad_state.or(bad_pinned).or(bad_newest);

        let id = Some(saved.id).filter(|id| !id.is_empty()).unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let mut peers = HashMap::new();
        for p in saved.peers {
            peers.insert(p.id.clone(), Peer { info: p, online: false, lost: None });
        }
        let blobs = saved.blobs.into_iter().map(|(sha, p)| Held { read: saved.read.get(&sha).map(|r| (*r, true)), sha, path: p.into(), new: false }).filter(|b| b.path.is_file()).collect();
        // Short waits for a device that isn't there, longer ones for long text on a slow link.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT))
            .timeout_send_request(Some(Duration::from_secs(3)))
            .timeout_recv_response(Some(Duration::from_secs(5)))
            .timeout_send_body(Some(Duration::from_secs(60)))
            .timeout_recv_body(Some(Duration::from_secs(60)))
            // A new connection each time. A kept one can lead to a device that has gone since,
            // and clips are too far apart to gain from it.
            .max_idle_connections(0)
            // Straight to the device. A proxy from HTTP_PROXY or HTTPS_PROXY is for the web:
            // it can't reach a tailnet, and has no business seeing what was copied.
            .proxy(None)
            // Nor does the key go wherever an answer points.
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();
        let label = state_path.display().to_string();
        let mut store = SplitStore { state_path, newest_path, pinned_path, state_disk, newest_disk, pinned_disk, newest_there: None, pinned_there: None };
        let node = Arc::new_cyclic(|this: &Weak<Self>| Self {
            me: Mutex::new(PeerInfo { id, name, platform: platform().into(), addr: String::new(), version: VERSION.into() }),
            token: key.request_token(),
            key,
            state: Mutex::new(State {
                clock: saved.clock.max(saved.newest.as_ref().map_or(0, |c| c.stamp)),
                removed: saved.removed.into_iter().collect(),
                pinned: saved.pinned,
                newest: saved.newest,
                behind: None,
                older: Vec::new(),
                peers,
                heard: HashMap::new(),
                not_tailclip: HashMap::new(),
            }),
            events: tokio::sync::broadcast::channel(64).0,
            blobs: Mutex::new(blobs),
            arriving: Default::default(),
            agent,
            dir,
            saver: Saver::with_writer(label, {
                let this = this.clone();
                move || this.upgrade().map(|node| store.sync(&node))
            }),
            left: AtomicBool::new(false),
            this: this.clone(),
            awaited: Default::default(),
            others: Default::default(),
            takes: Default::default(),
            slow: Default::default(),
            packing: Arc::new(tokio::sync::Semaphore::new(PACKING)),
            early: Default::default(),
            look: tokio::sync::Notify::new(),
            port_taken: Default::default(),
            asked: Default::default(),
            silent: Default::default(),
            stirs: tokio::sync::watch::channel(0).0,
            fetching: Default::default(),
            coming: Default::default(),
            unreadable,
        });
        node.save_soon();
        node
    }

    pub fn me(&self) -> PeerInfo {
        self.me.lock().unwrap().clone()
    }

    /// The newest clip, from any device.
    pub fn newest(&self) -> Option<Clip> {
        self.state.lock().unwrap().newest.clone()
    }

    /// The newest clip, the pinned ones, and what else was copied or received lately.
    pub fn recent(&self) -> Vec<Recent> {
        let st = self.state.lock().unwrap();
        st.listed().map(|c| st.recent(c)).collect()
    }

    /// The recent clips with these words in them, see `Clip::has`.
    pub fn find(&self, words: &str) -> Vec<Recent> {
        let st = self.state.lock().unwrap();
        st.listed().filter(|c| c.has(words)).map(|c| st.recent(c)).collect()
    }

    /// One of the recent clips, by its SHA-256.
    pub fn recent_clip(&self, sha: &str) -> Option<Clip> {
        let st = self.state.lock().unwrap();
        let clip = st.listed().find(|c| c.sha256 == sha).cloned();
        clip
    }

    /// Keeps one of the recent texts in the list, above the others and after a restart, on this
    /// device only. Or lets it go: then it is a recent clip like any other. Returns false if it can't be pinned.
    pub fn pin(&self, sha: &str, on: bool) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.is_pinned(sha) == on {
            return true;
        }
        if on {
            let Some(clip) = st.listed().find(|c| c.sha256 == sha && can_pin(c)).cloned() else { return false };
            if st.pinned.len() >= MAX_PINNED {
                return false;
            }
            st.pinned.push(clip);
        } else {
            let at = st.pinned.iter().position(|c| c.sha256 == sha);
            let clip = at.map(|i| st.pinned.remove(i)).into_iter();
            let listed = st.newest.iter().chain(&st.older).any(|c| c.sha256 == sha);
            st.older.splice(0..0, clip.filter(|_| !listed));
            st.older.truncate(KEEP_RECENT - 1);
        }
        drop(st);
        self.save_soon();
        true
    }

    /// Forgets the recent clips, except the newest one and what is pinned. The other devices no
    /// longer get the images and files that go, and this app's own copies in `dir`, the folder it
    /// gives `fetch_blob`, are deleted a moment later. The user's files stay where they are.
    pub fn clear_recent(&self, dir: &Path) {
        // In one step: copied or received again a moment later, it is a new one.
        let (kept, gone, ended): (Vec<String>, HashSet<String>, usize) = {
            let mut st = self.state.lock().unwrap();
            st.older = Vec::new();
            let kept: Vec<String> = st.newest.iter().chain(&st.behind).map(|c| c.sha256.clone()).collect();
            let coming = self.coming.lock().unwrap();
            let ended = coming.iter().filter(|(s, _)| !kept.contains(s)).map(|(_, off)| off.store(true, Ordering::SeqCst)).count();
            drop(coming);
            let gone = self.blobs.lock().unwrap().extract_if(.., |b| !kept.contains(&b.sha)).map(|b| b.sha).collect();
            (kept, gone, ended)
        };
        if ended > 0 {
            self.stir();
        }
        self.save_soon();
        let (Some(node), dir, now) = (self.this.upgrade(), dir.to_path_buf(), std::time::SystemTime::now()) else { return };
        let _ = std::thread::Builder::new().spawn(move || node.sweep(&dir, |sha| !kept.iter().any(|k| k == sha), &gone, now));
    }

    /// Whether this clip can be taken off the list: not the newest one, which the other devices may
    /// still ask for, nor a pinned one.
    pub fn can_remove(&self, sha: &str) -> bool {
        self.state.lock().unwrap().can_remove(sha)
    }

    /// Forgets one of the recent clips, as `clear_recent` does with all of them. On this device only.
    /// If its image or file is on its way, that ends. Returns false if it can't be removed.
    pub fn remove_recent(&self, sha: &str, dir: &Path) -> bool {
        // In one step: copied or received again a moment later, it is a new one.
        let (gone, ended): (Option<HashSet<String>>, usize) = {
            let mut st = self.state.lock().unwrap();
            if !st.can_remove(sha) {
                return false;
            }
            st.older.retain(|c| c.sha256 != sha);
            let coming = self.coming.lock().unwrap();
            let ended = coming.iter().filter(|(s, _)| s == sha).map(|(_, off)| off.store(true, Ordering::SeqCst)).count();
            drop(coming);
            // The group's newest clip, behind one that was for this device alone, stays: the others may ask for it.
            let over = st.behind.as_ref().is_none_or(|c| c.sha256 != sha);
            (over.then(|| self.blobs.lock().unwrap().extract_if(.., |b| b.sha == sha).map(|b| b.sha).collect()), ended)
        };
        if ended > 0 {
            // For who waits for a device that has it.
            self.stir();
        }
        let Some(gone) = gone else { return true };
        if !gone.is_empty() {
            self.save_soon();
        }
        if let (Some(node), dir, sha, now) = (self.this.upgrade(), dir.to_path_buf(), sha.to_string(), std::time::SystemTime::now()) {
            let _ = std::thread::Builder::new().spawn(move || node.sweep(&dir, |s| s == sha, &gone, now));
        }
        true
    }

    /// Deletes the copies in `dir` that are `over`, by their SHA-256: those that are `gone` from the
    /// list since `then`, and what else has been there for a while. What isn't held yet but was written
    /// a moment ago is about to be, or is still on its way.
    fn sweep(&self, dir: &Path, over: impl Fn(&str) -> bool, gone: &HashSet<String>, then: std::time::SystemTime) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let (Ok(name), Ok(meta)) = (e.file_name().into_string(), e.metadata()) else { continue };
            let sha = name.split('.').next().unwrap_or("");
            if !meta.is_file() || !is_sha256(sha) || !over(sha) {
                continue;
            }
            let settled = if gone.contains(&name) || name.ends_with(&format!("{sha}.part")) { Duration::ZERO } else { Duration::from_secs(60) };
            // Copied or received once more meanwhile, it stays.
            let held = self.blobs.lock().unwrap();
            if !held.iter().any(|b| b.sha == sha) && meta.modified().is_ok_and(|t| t + settled <= then) {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    /// The next event, for an app's event loop; None once the node is gone. A loop that
    /// fell behind goes on from the newest clip.
    pub async fn next_event(&self, rx: &mut tokio::sync::broadcast::Receiver<Event>) -> Option<Event> {
        use tokio::sync::broadcast::error::RecvError;
        match rx.recv().await {
            Ok(e) => Some(e),
            Err(RecvError::Closed) => None,
            Err(RecvError::Lagged(_)) => Some(self.newest().map_or(Event::PeersChanged, Event::Received)),
        }
    }

    /// Neither the app's windows, nor the clipboard, nor the other devices wait for the disk.
    fn save_soon(&self) {
        self.saver.soon(self.this.upgrade());
    }

    /// Writes what isn't on disk yet, and waits for it. Whatever changes gets there by itself a
    /// moment later; this is for an app that is about to end.
    pub fn flush(&self) {
        self.saver.flush();
    }

    /// What belongs on the disk now: metadata, and the group's newest clip and the pinned ones if they
    /// aren't those that are there already.
    fn snapshot(&self, newest_there: Option<&[ClipKey]>, pinned_there: Option<&[ClipKey]>) -> (Saved, Changed, Changed) {
        let id = self.me().id;
        let (blobs, read) = {
            let held = self.blobs.lock().unwrap();
            let blobs = held.iter().filter_map(|b| Some((b.sha.clone(), b.path.to_str()?.to_string()))).collect();
            let read = held.iter().filter_map(|b| b.read.filter(|r| r.1).map(|r| (b.sha.clone(), r.0))).collect();
            (blobs, read)
        };
        let st = self.state.lock().unwrap();
        let mut peers: Vec<PeerInfo> = st.peers.values().map(|p| p.info.clone()).collect();
        peers.sort_by(|a, b| a.id.cmp(&b.id));
        let saved = Saved {
            id,
            clock: st.clock,
            newest: None,
            peers,
            blobs,
            read,
            removed: st.removed.iter().cloned().collect(),
            pinned: Vec::new(),
        };
        let changed = |clips: &[&Clip], there: Option<&[ClipKey]>| {
            let keys = clip_keys(clips.iter().copied());
            (there != Some(&keys[..])).then(|| (keys, clips.iter().copied().cloned().collect()))
        };
        let newest = changed(&st.shared().into_iter().collect::<Vec<_>>(), newest_there);
        let pinned = changed(&st.pinned.iter().collect::<Vec<_>>(), pinned_there);
        (saved, newest, pinned)
    }

    /// Stops saving and deletes `state.json`, `newest.json`, `pinned.json`, and any `.tmp` or
    /// `.unreadable*` siblings in this node's folder.
    pub fn forget_all(&self) {
        self.left.store(true, Ordering::SeqCst);
        for (_, off) in self.coming.lock().unwrap().iter() {
            off.store(true, Ordering::SeqCst);
        }
        self.stir();
        // Waits for what is being written.
        self.saver.stop();
        forget_state(&self.dir);
    }

    /// This device leaves the group, and the app deletes what is on the disk after this. What is
    /// still on its way must not bring any of it back: nothing is written from now on.
    pub fn leave(&self) {
        self.forget_all();
    }

    fn has_left(&self) -> bool {
        self.left.load(Ordering::SeqCst)
    }

    /// Where an image or file is that another device asks for, unless it was edited since it was
    /// copied: that device would fetch all of it, again and again, to find that it isn't the one.
    /// A file that was only saved again is offered once it has been read, which can take longer
    /// than anyone waits for an answer.
    fn offered(self: &Arc<Self>, sha: &str) -> Option<PathBuf> {
        let mut blobs = self.blobs.lock().unwrap();
        let held = blobs.iter_mut().find(|b| b.sha == sha)?;
        let now = file_state(&held.path)?;
        match held.read {
            None => return Some(held.path.clone()),
            Some((then, right)) if then == now => return right.then(|| held.path.clone()),
            _ => held.read = Some((now, false)),
        }
        let (node, path, sha) = (self.clone(), held.path.clone(), sha.to_string());
        std::thread::spawn(move || {
            if sha256_file(&path).is_ok_and(|(s, _)| s == sha) {
                if let Some(b) = node.blobs.lock().unwrap().iter_mut().find(|b| b.sha == sha && b.path == path && b.read == Some((now, false))) {
                    b.read = Some((now, true));
                }
            }
        });
        None
    }

    /// Makes an image or file available to other devices, in place of the oldest one.
    fn keep_blob(&self, sha: &str, path: &Path) {
        self.hold(sha, path, file_state(path), false);
    }

    /// The same for one that was copied here, and may have been edited since it was read.
    fn keep_copied(&self, sha: &str, path: &Path) {
        self.hold(sha, path, state_when_read(path, sha).or_else(|| file_state(path)), true);
    }

    /// `read` is how the file was when it was read.
    fn hold(&self, sha: &str, path: &Path, read: Option<FileState>, copied: bool) {
        hold_in(&mut self.blobs.lock().unwrap(), sha, path, read, copied);
    }

    /// An image or file that is here already was copied or received once more: it counts as new.
    fn used_again(&self, sha: &str) {
        let mut blobs = self.blobs.lock().unwrap();
        if let Some(i) = blobs.iter().position(|b| b.sha == sha) {
            blobs[i..].rotate_left(1);
        }
    }

    /// A clip as it is sent, with its file if that is small and the others can't have it yet: it
    /// wasn't sent or received before.
    fn outgoing(&self, clip: &Clip) -> packed::Outgoing {
        let mut blobs = self.blobs.lock().unwrap();
        let mut held = blobs.iter_mut().find(|b| b.sha == clip.sha256);
        let new = held.as_mut().is_some_and(|b| std::mem::take(&mut b.new));
        // An empty one isn't worth it, and one that was changed since would be turned down.
        let small = held.filter(|b| new && clip.kind != "text" && (1..=packed::MAX_ALONG).contains(&clip.size) && b.read.is_some_and(|(then, right)| right && file_state(&b.path) == Some(then)));
        packed::Outgoing::new(clip_json(clip), small.map(|b| (b.path.clone(), clip.size)))
    }

    /// The largest image or file that may come along with its clip, which saves asking for it,
    /// and the folder it goes to: the one this app gives `fetch_blob`, which then finds it
    /// there. At most 1 MB, and 0 where files aren't wanted, as until this is called.
    pub fn take_files(&self, most: u64, dir: &Path) {
        *self.takes.lock().unwrap() = (most.min(packed::MAX_ALONG), dir.into());
    }

    /// What this device can take, for `packed::ACCEPT`.
    fn accepts(&self) -> String {
        match self.takes.lock().unwrap().0 {
            0 => packed::DEFLATE.into(),
            most => format!("{}, file={most}", packed::DEFLATE),
        }
    }

    /// Something was copied, and is about to be read and sent: connects to the devices that are
    /// online, so that `push_all` needn't wait for that. Returns at once, and may be called for
    /// every change of the clipboard, but not for one that is private or won't be sent. What isn't
    /// used is closed within seconds.
    pub fn get_ready(&self) {
        let me = self.me().addr;
        let online: Vec<String> = self.state.lock().unwrap().peers.values().filter(|p| p.online && !p.info.addr.is_empty()).map(|p| p.info.addr.clone()).collect();
        for addr in online {
            let me = me.clone();
            self.early.open(addr, move |addr| connect(addr, &me, CONNECT));
        }
    }

    /// A clip's image or file is in another place now, where other devices get it from. Unless it
    /// was removed meanwhile: then they don't.
    pub fn moved(&self, sha: &str, to: &Path) {
        let now = file_state(to);
        {
            let mut blobs = self.blobs.lock().unwrap();
            if !blobs.iter().any(|b| b.sha == sha) {
                return;
            }
            hold_in(&mut blobs, sha, to, now, false);
        }
        self.save_soon();
    }

    /// The version this node reports to peers (the app's, not the library's).
    pub fn set_version(&self, v: &str) {
        self.me.lock().unwrap().version = v.to_string();
    }

    /// Sets this device's own address. Whatever once ran here under another identity is no peer.
    pub fn set_addr(&self, addr: String) {
        self.me.lock().unwrap().addr.clone_from(&addr);
        let mut st = self.state.lock().unwrap();
        let known = st.peers.len();
        st.peers.retain(|_, p| addr.is_empty() || p.info.addr != addr);
        let gone = st.peers.len() < known;
        drop(st);
        if gone {
            self.save_soon();
            let _ = self.events.send(Event::PeersChanged);
        }
    }

    pub fn rename(&self, name: &str) {
        self.me.lock().unwrap().name = name.to_string();
        self.save_soon();
    }

    pub fn hello(&self) -> Hello {
        self.hello_to(None)
    }

    /// The same for a device whose newest clip has this stamp and origin.
    fn hello_to(&self, has: Option<(u64, &str)>) -> Hello {
        let st = self.state.lock().unwrap();
        Hello {
            me: self.me(),
            clock: st.clock,
            newest: st.shared().map(|c| if has.is_none_or(|has| c.is_after(has)) { c.clone() } else { c.without_text() }),
            peers: st.peers.values().map(|p| p.info.clone()).collect(),
        }
    }

    /// Accepts a clip if it's newer than the group's newest here. Returns whether it was.
    pub fn accept(&self, clip: Clip, how: &str) -> bool {
        self.accept_with(clip, how, None)
    }

    fn accept_with(&self, clip: Clip, how: &str, file: Option<Staged>) -> bool {
        let clip = Clip { to: None, ..clip };
        let mut st = self.state.lock().unwrap();
        st.clock = st.clock.max(clip.stamp);
        if clip.is_hollow() || !clip.is_newer_than(st.shared()) {
            return false;
        }
        // It has to be there once the app hears of the clip.
        if let Some(file) = file {
            self.settle(&clip, &file);
        }
        // A device that never held a clip takes a caught-up one as its starting point.
        let first_ever = st.shared().is_none();
        // Something was given to this device since: that stays on the clipboard.
        if let Some(given) = st.newest.clone().filter(|n| n.to.is_some() && !clip.is_newer_than(Some(n))) {
            st.put(clip);
            st.put(given);
            drop(st);
            self.save_soon();
            let _ = self.events.send(Event::PeersChanged);
            return true;
        }
        st.put(clip.clone());
        drop(st);
        self.stir();
        let said = format!("{how}: {} from {} (t={})", described(&clip), clip.origin_name, clip.stamp);
        // The clipboard first: someone may be waiting to paste. The log and the disk can follow.
        if !(first_ever && how.starts_with("caught up")) {
            let _ = self.events.send(Event::Received(clip));
        }
        log(said);
        self.save_soon();
        true
    }

    /// Writes the file that came along with a clip next to where it belongs, if it is the right
    /// one, wanted, and not here yet. `settle` puts it there once the clip is taken.
    fn stage(&self, clip: &Clip, bytes: &[u8]) -> Option<Staged> {
        let (most, dir) = self.takes.lock().unwrap().clone();
        let size = bytes.len() as u64;
        if self.has_left() || clip.kind == "text" || size > most || size != clip.size || sha256_hex(bytes) != clip.sha256 || self.local_blob(clip, &dir).is_some() {
            return None;
        }
        fs::create_dir_all(&dir).ok()?;
        let staged = Staged { part: dir.join(format!("{}.{}.part", clip.sha256, uuid::Uuid::new_v4().simple())), to: dir.join(&clip.sha256) };
        fs::write(&staged.part, bytes).ok()?;
        Some(staged)
    }

    fn settle(&self, clip: &Clip, file: &Staged) {
        if fs::rename(&file.part, &file.to).is_ok() {
            self.keep_blob(&clip.sha256, &file.to);
        }
    }

    /// Clears out `dir` after a file has come, but for that one, those of the newest clips, and
    /// what was copied or received last: a file sent again is older than its last clip. Two places
    /// go by age, for one that was written a moment ago and isn't among those yet.
    pub fn prune(&self, dir: &Path, sha: &str) {
        let mut keep: Vec<String> = {
            let st = self.state.lock().unwrap();
            st.newest.iter().chain(&st.behind).map(|c| c.sha256.clone()).chain([sha.into()]).collect()
        };
        for b in self.blobs.lock().unwrap().iter().rev() {
            if keep.len() < KEEP_BLOBS - 2 && !keep.contains(&b.sha) {
                keep.push(b.sha.clone());
            }
        }
        prune_all_but(dir, &keep.iter().map(String::as_str).collect::<Vec<_>>());
    }

    /// Takes a clip that another device gave to this one only.
    pub fn accept_given(&self, clip: Clip) {
        self.accept_given_with(clip, None);
    }

    /// Returns whether it was news.
    fn accept_given_with(&self, clip: Clip, file: Option<Staged>) -> bool {
        let mut st = self.state.lock().unwrap();
        // The sender didn't hear that it had arrived, and tried again.
        if clip.is_hollow() || st.newest.iter().chain(&st.older).any(|c| c.id == clip.id) {
            return false;
        }
        if let Some(file) = file {
            self.settle(&clip, &file);
        }
        st.clock = clip.stamp.max(st.clock.saturating_add(1));
        let clip = Clip { stamp: st.clock, to: Some(self.me().id), ..clip };
        st.put(clip.clone());
        drop(st);
        self.stir();
        let said = format!("given: {} from {}", described(&clip), clip.origin_name);
        let _ = self.events.send(Event::Received(clip));
        log(said);
        self.save_soon();
        true
    }

    /// Takes a device that is away off the list. The others in the group may still name it; it
    /// comes back only by being heard from itself.
    pub fn remove(&self, id: &str) {
        let mut st = self.state.lock().unwrap();
        if st.peers.get(id).is_none_or(|p| p.online) {
            return;
        }
        st.peers.remove(id);
        st.removed.insert(id.to_string());
        drop(st);
        self.others.lock().unwrap().remove(id);
        self.slow.lock().unwrap().remove(id);
        self.save_soon();
        let _ = self.events.send(Event::PeersChanged);
    }

    /// Records a device we heard from (a request carried its PeerInfo, or gossip named it).
    pub fn learn(&self, mut info: PeerInfo, seen: bool) {
        // One that can't be called must not take the place of one that can.
        if !is_peer_address(&info.addr) {
            info.addr.clear();
        }
        let me = self.me();
        if info.id == me.id || info.id.is_empty() || (!info.addr.is_empty() && info.addr == me.addr) {
            return;
        }
        let mut st = self.state.lock().unwrap();
        if seen {
            st.heard.insert(info.id.clone(), Instant::now());
            st.removed.remove(&info.id);
        } else if st.removed.contains(&info.id) {
            return;
        }
        // One address is one device: a device seen at an address replaces older identities
        // there, and gossip that puts another identity at a known address is ignored: old
        // news, from before one of them moved.
        let known = st.peers.len();
        if !info.addr.is_empty() {
            if seen {
                st.peers.retain(|id, p| *id == info.id || p.info.addr != info.addr);
            } else if st.peers.values().any(|p| p.info.id != info.id && p.info.addr == info.addr) {
                return;
            }
        }
        let replaced = st.peers.len() < known;
        let mut found = None;
        let back = seen && !st.peers.get(&info.id).is_some_and(|p| p.online);
        // What the app shows, and what is kept on disk: who is online right now isn't.
        let (shown, stored) = match st.peers.get_mut(&info.id) {
            Some(p) => {
                let was = (p.info.clone(), p.online);
                if !info.addr.is_empty() {
                    p.info.addr = info.addr.clone();
                }
                p.info.name = info.name;
                p.info.platform = info.platform;
                if !info.version.is_empty() {
                    p.info.version = info.version;
                }
                p.online |= seen;
                (was.1 != p.online, was.0 != p.info)
            }
            None => {
                found = seen.then(|| format!("found {} ({}) at {}", info.name, info.platform, info.addr));
                st.peers.insert(info.id.clone(), Peer { info, online: seen, lost: None });
                (true, true)
            }
        };
        drop(st);
        if back {
            self.stir();
        }
        if let Some(found) = found {
            log(found);
        }
        if stored || replaced {
            self.save_soon();
        }
        if shown || stored || replaced {
            let _ = self.events.send(Event::PeersChanged);
        }
    }

    /// A device is there, as something shows that is about nothing else: what is known of it may have
    /// changed since that began, and it may have been taken off the list. `heard`: a call to it that
    /// was made before this and fails is old news, see `mark_offline`. Returns whether it was offline.
    fn is_back(&self, id: &str, heard: bool) -> bool {
        let mut st = self.state.lock().unwrap();
        let Some(p) = st.peers.get_mut(id) else { return false };
        let was = std::mem::replace(&mut p.online, true);
        if heard {
            st.heard.insert(id.into(), Instant::now());
        }
        drop(st);
        if !was {
            let _ = self.events.send(Event::PeersChanged);
        }
        !was
    }

    fn is_online(&self, id: &str) -> bool {
        self.state.lock().unwrap().peers.get(id).is_some_and(|p| p.online)
    }

    fn stir(&self) {
        self.stirs.send_modify(|n| *n += 1);
    }

    /// A call to a device that was made at `asked` has failed. If the device was heard from since,
    /// that is old news: it has come back while the call waited for it.
    fn mark_offline(&self, id: &str, asked: Instant) {
        let mut st = self.state.lock().unwrap();
        if st.heard.get(id).is_some_and(|heard| *heard > asked) {
            return;
        }
        let Some(p) = st.peers.get_mut(id) else { return };
        if !std::mem::replace(&mut p.online, false) {
            return;
        }
        p.lost = Some(Instant::now());
        let name = p.info.name.clone();
        drop(st);
        log(format!("lost {name}"));
        let _ = self.events.send(Event::PeersChanged);
    }

    fn peer_header(&self) -> String {
        B64.encode(serde_json::to_vec(&self.me()).unwrap_or_default())
    }

    /// Notes what the device with `id` can take, from the last it said.
    fn heard(&self, id: &str, accept: Option<&str>) {
        if id.is_empty() {
            return;
        }
        let can = packed::Accepts::read(accept);
        let mut others = self.others.lock().unwrap();
        if others.get(id) != Some(&can) {
            others.insert(id.into(), can);
        }
    }

    /// Hands a clip to another device, first on the connection that was made `early`, if any.
    /// Without one, the device has the time `limit` to take the first call. `awaited` begins once it has.
    fn post(&self, p: &PeerInfo, path: &str, clip: &packed::Outgoing, mut early: Option<std::net::TcpStream>, mut limit: Duration, awaited: &mut Option<Awaited>) -> Result<ureq::http::Response<ureq::Body>, CallError> {
        let addr = &p.addr;
        let mut can = self.others.lock().unwrap().get(&p.id).copied().unwrap_or_default();
        if self.slow.lock().unwrap().get(&p.id).is_some_and(|since| since.elapsed() < SLOW_FOR) {
            can.file = 0;
        }
        let mut form = clip.best(can);
        let mut before = Duration::ZERO;
        loop {
            if self.has_left() {
                return Err(CallError::Gone(HAS_LEFT.into()));
            }
            let was_early = early.is_some();
            let made = early.take().or_else(|| connect(addr, &self.me().addr, limit + before));
            let made = made.ok_or_else(|| CallError::Gone("it can't be reached".into()))?;
            // While it was made.
            if self.has_left() {
                return Err(CallError::Gone(HAS_LEFT.into()));
            }
            if awaited.is_none() {
                *awaited = self.this.upgrade().map(|node| Awaited::new(node, p.clone()));
            }
            let done = self.post_once(p, path, form, made, clip.time());
            limit = CONNECT;
            match &done {
                // An older version is there now, or it can't read this after all.
                Err(CallError::Refused(status)) if (form.packed || form.file > 0) && status.is_client_error() && *status != 413 => form = clip.plain(),
                Err(CallError::Cut(_) | CallError::Broken(_)) if form.file > 0 => form = clip.plain(),
                // The clip itself may well get there. What is left of this try is still in front of it.
                Err(CallError::Late(_)) if form.file > 0 => {
                    self.slow.lock().unwrap().insert(p.id.clone(), Instant::now());
                    before = LEFT_OVER;
                    form = clip.plain();
                }
                // It had its time, and doesn't answer anything else either.
                Err(CallError::Late(_)) if was_early && !self.is_online(&p.id) => return done,
                // It says nothing about the device, and a clip that arrives twice changes nothing.
                Err(CallError::Gone(_) | CallError::Cut(_) | CallError::Late(_) | CallError::Broken(_)) if was_early => {}
                _ => return done,
            }
        }
    }

    /// Hands one form of a clip over on `made`. It may take so much `longer` than usual to get there.
    fn post_once(&self, p: &PeerInfo, path: &str, form: packed::Form, made: std::net::TcpStream, longer: Duration) -> Result<ureq::http::Response<ureq::Body>, CallError> {
        let packed::Form { body, packed, file } = form;
        // A file that takes long is better fetched: the clip waits for all of it here.
        let by = (file > 0).then(|| Instant::now() + WITH_FILE);
        let mut req = early::on(made, &self.agent, by)
            .post(format!("http://{}{path}", p.addr))
            .header("X-TailClip-Key", &self.token)
            .header("X-TailClip-Peer", &self.peer_header())
            .header(packed::ACCEPT, self.accepts())
            .content_type("application/json");
        if packed {
            req = req.header(packed::ENCODING, packed::DEFLATE);
        }
        if file > 0 {
            req = req.header(packed::FILE, file.to_string());
        }
        let res = req
            .config()
            // A long text on a slow connection is still on its way after it has been handed over.
            .timeout_send_body(Some(Duration::from_secs(60) + longer))
            .timeout_recv_response(Some(ANSWER + longer))
            .build()
            .send(body);
        self.answered(Some(&p.id), res)
    }

    /// Asks another device for something, and says which clip we have. It has the time `limit` to take the call.
    fn get(&self, addr: &str, peer_id: Option<&str>, path: &str, have: Option<String>, limit: Duration) -> Result<ureq::http::Response<ureq::Body>, CallError> {
        if self.has_left() {
            return Err(CallError::Gone(HAS_LEFT.into()));
        }
        if !may_call(addr, &self.me().addr) {
            return Err(CallError::Gone("Tailscale isn't carrying calls to it".into()));
        }
        let mut req = self
            .agent
            .get(format!("http://{addr}{path}"))
            .header("X-TailClip-Key", &self.token)
            .header("X-TailClip-Peer", &self.peer_header())
            .header(packed::ACCEPT, self.accepts());
        if let Some(have) = have {
            req = req.header("X-TailClip-Have", have);
        }
        let res = req.config().timeout_connect(Some(limit)).timeout_recv_response(Some(limit.max(Duration::from_secs(5)))).build().call();
        self.answered(peer_id, res)
    }

    /// What came of a call.
    fn answered(&self, peer_id: Option<&str>, res: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<ureq::http::Response<ureq::Body>, CallError> {
        use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
        let res = res.map_err(|e| match &e {
            // Hung up on us partway, as a device does with a clip it finds too long.
            ureq::Error::Io(io) if matches!(io.kind(), BrokenPipe | ConnectionReset | ConnectionAborted) => CallError::Broken(e.to_string()),
            ureq::Error::Io(io) if io.kind() == UnexpectedEof => CallError::Cut(e.to_string()),
            ureq::Error::Timeout(what) if !matches!(what, ureq::Timeout::Resolve | ureq::Timeout::Connect) => CallError::Late(e.to_string()),
            _ => CallError::Gone(e.to_string()),
        })?;
        if res.status() == 401 {
            return Err(CallError::Stranger);
        }
        if let Some(id) = peer_id {
            self.heard(id, header(&res, packed::ACCEPT));
        }
        if !res.status().is_success() {
            return Err(CallError::Refused(res.status()));
        }
        Ok(res)
    }

    /// Our newest clip as `X-TailClip-Have` names it: the other device needn't send what it says.
    fn have(&self) -> Option<String> {
        let st = self.state.lock().unwrap();
        // The origin is another device's word, and not everything can be in a header, or fits.
        st.shared().filter(|c| c.origin.len() <= 200 && c.origin.bytes().all(|b| b.is_ascii_graphic())).map(|c| format!("{}-{}", c.stamp, c.origin))
    }

    /// Says hello to an address. On success, learns the peer and the peers it knows, and
    /// whichever of the two has the older clip gets the newer one.
    pub fn greet(&self, addr: &str) -> Result<PeerInfo, String> {
        let mut res = self.get(addr, None, "/v1/hello", self.have(), CONNECT).map_err(CallError::text)?;
        let accept = header(&res, packed::ACCEPT).map(str::to_string);
        let h: Hello = read_reply(&mut res)?;
        let mut info = h.me.clone();
        if !is_peer_address(&info.addr) {
            info.addr = addr.to_string();
        }
        if self.parts_from(&info) {
            return self.greet(addr);
        }
        self.heard(&info.id, accept.as_deref());
        self.learn(info.clone(), true);
        for p in h.peers {
            if p.id != self.me().id {
                self.learn(p, false);
            }
        }
        if let Some(c) = h.newest.clone() {
            self.accept(c, &format!("caught up from {}", info.name));
        }
        let mine = {
            let mut st = self.state.lock().unwrap();
            st.clock = st.clock.max(h.clock);
            st.shared().cloned()
        };
        // It was away when we sent our newest clip. A device without any clip has only just
        // joined: it takes its first one as a starting point, from its own hello.
        if let (Some(mine), Some(theirs)) = (mine, h.newest) {
            if mine.is_newer_than(Some(&theirs)) {
                let _ = self.push(&info, &packed::Outgoing::new(clip_json(&mine), None), None, CONNECT);
            }
        }
        Ok(info)
    }

    /// Whether a device that answered had our ID: one of the two was set up from a copy of the other's
    /// disk. They would never hear of each other, and the others would take them for one device that
    /// keeps moving. So this one has a new ID now, and is to say hello again.
    fn parts_from(&self, other: &PeerInfo) -> bool {
        let mut me = self.me.lock().unwrap();
        if other.id != me.id || me.addr.is_empty() || other.addr == me.addr {
            return false;
        }
        me.id = uuid::Uuid::new_v4().simple().to_string();
        drop(me);
        log(format!("{} has the ID of this device, which takes a new one", other.name));
        self.save_soon();
        self.look_now();
        true
    }

    /// Sends a clip to one device, see `post`, and notes if that isn't there.
    fn send(&self, p: &PeerInfo, path: &str, clip: &packed::Outgoing, early: Option<std::net::TcpStream>, connect: Duration) -> Result<ureq::http::Response<ureq::Body>, CallError> {
        let (asked, mut awaited) = (Instant::now(), None);
        let done = self.post(p, path, clip, early, connect, &mut awaited);
        if done.as_ref().is_err_and(CallError::is_offline) {
            drop(awaited);
            self.mark_offline(&p.id, asked);
        } else if let (Some(awaited), Ok(_) | Err(CallError::Refused(_))) = (awaited, &done) {
            awaited.heard();
        }
        done
    }

    /// Sends a clip to one peer, see `send`. Returns whether it was news there.
    fn push(&self, p: &PeerInfo, clip: &packed::Outgoing, early: Option<std::net::TcpStream>, connect: Duration) -> Result<bool, CallError> {
        let mut res = self.send(p, "/v1/clip", clip, early, connect)?;
        let reply = read_reply::<PushReply>(&mut res).map_err(CallError::Broken)?;
        if self.is_back(&p.id, true) {
            self.stir();
        }
        if let Some(newer) = reply.newest {
            self.accept(newer, &format!("{} had newer", p.name));
        }
        Ok(reply.accepted)
    }

    /// Asks a device that couldn't be reached with a clip, but was heard from meanwhile. It counts as
    /// online, so no round will look for it, and it may not have heard of that clip.
    fn ask_again(&self, p: &PeerInfo) {
        if !self.is_online(&p.id) {
            return;
        }
        let asked = Instant::now();
        if self.greet(&p.addr).is_err() {
            self.mark_offline(&p.id, asked);
        }
    }

    /// Gives a clip to one device, which keeps it to itself. This device's own newest stays what it is.
    pub fn give(&self, to: &str, clip: Clip) -> Result<(), String> {
        let peer = self.state.lock().unwrap().peers.get(to).map(|p| p.info.clone()).ok_or("not in this group")?;
        let clip = Clip { stamp: self.stamp_now(), to: Some(peer.id.clone()), ..self.signed(clip) };
        self.send(&peer, "/v1/give", &self.outgoing(&clip), None, CONNECT).map(drop).map_err(CallError::text)
    }

    /// The stamp of something that is copied right now, for `new_clip_since`: reading and
    /// packing it can take a while.
    pub fn stamp_now(&self) -> u64 {
        let mut st = self.state.lock().unwrap();
        st.clock = tick(st.clock);
        st.clock
    }

    /// Makes `clip` the newest one, as copied here at `stamp`, and returns it to be sent. None if
    /// another device's clip has come after that: then it is only listed among the recent ones.
    /// If what came since was for this device only, the others still get this one, but it isn't
    /// the newest here. `file` is where its image or file is.
    pub fn new_clip_since(&self, stamp: u64, clip: Clip, file: Option<&Path>) -> Option<Clip> {
        if let Some(file) = file {
            self.keep_copied(&clip.sha256, file);
        }
        let clip = self.signed(Clip { stamp, ..clip });
        let mut st = self.state.lock().unwrap();
        let Some(newer) = st.newest.clone().filter(|n| !clip.is_newer_than(Some(n))) else { return Some(self.add_copied(st, clip)) };
        let group = st.shared().cloned();
        let news = clip.is_newer_than(group.as_ref());
        let given = newer.to.is_some();
        st.put(clip.clone());
        st.put(newer);
        // Between the two, `clip` was the newest, and passed for the group's.
        if given && !news {
            st.behind = group;
        }
        drop(st);
        news.then(|| {
            self.save_soon();
            clip
        })
    }

    /// Creates a clip from text copied on this device.
    pub fn new_text_clip(&self, text: String) -> Clip {
        self.copied_here(Clip::text(text))
    }

    /// Creates a clip for an image or file copied on this device and keeps the file servable.
    pub fn new_file_clip(&self, kind: &str, path: &Path, name: String, mime: String) -> std::io::Result<Clip> {
        let (sha, size) = sha256_file(path)?;
        Ok(self.new_hashed_file_clip(kind, path, name, mime, sha, size))
    }

    /// The same for a file whose SHA-256 and size are known already.
    pub fn new_hashed_file_clip(&self, kind: &str, path: &Path, name: String, mime: String, sha: String, size: u64) -> Clip {
        self.keep_copied(&sha, path);
        self.copied_here(Clip::file(kind, name, mime, sha, size))
    }

    /// Makes the newest clip out of a recent one, as if it had been copied here again now.
    /// An image or file has to be on this device already, see `fetch_blob`.
    pub fn new_clip_again(&self, clip: Clip) -> Clip {
        self.copied_here(clip)
    }

    /// The same, unless the clip was taken off the list meanwhile.
    pub fn listed_clip_again(&self, clip: Clip) -> Option<Clip> {
        let st = self.state.lock().unwrap();
        if !st.listed().any(|c| c.sha256 == clip.sha256) {
            return None;
        }
        let stamp = tick(st.clock);
        Some(self.add_copied(st, Clip { stamp, ..clip }))
    }

    /// Makes `clip` one copied on this device now, and the newest.
    fn copied_here(&self, clip: Clip) -> Clip {
        let st = self.state.lock().unwrap();
        let stamp = tick(st.clock);
        self.add_copied(st, Clip { stamp, ..clip })
    }

    /// A clip as one of this device.
    fn signed(&self, clip: Clip) -> Clip {
        let me = self.me();
        Clip { id: uuid::Uuid::new_v4().simple().to_string(), origin: me.id, origin_name: me.name, created_at: chrono::Utc::now().to_rfc3339(), to: None, ..clip }
    }

    fn add_copied(&self, mut st: std::sync::MutexGuard<State>, clip: Clip) -> Clip {
        let clip = self.signed(clip);
        st.clock = st.clock.max(clip.stamp);
        st.put(clip.clone());
        drop(st);
        self.stir();
        self.save_soon();
        clip
    }

    /// Where a clip's image or file is on this device, if it is still what it was: a file
    /// copied here may have been changed or deleted since.
    pub fn local_blob(&self, clip: &Clip, dir: &Path) -> Option<PathBuf> {
        self.local_unless(&Coming::new(self, &clip.sha256).off, clip, dir)
    }

    fn local_unless(&self, off: &AtomicBool, clip: &Clip, dir: &Path) -> Option<PathBuf> {
        // It becomes the name of a file, and it is another device's word.
        if !is_sha256(&clip.sha256) {
            return None;
        }
        let state = |p: &Path| file_state(p).filter(|now| now.0 == clip.size && p.is_file());
        let known = self.blobs.lock().unwrap().iter().find(|b| b.sha == clip.sha256).map(|b| (b.path.clone(), b.read));
        // Nothing was written to it since it was last read, so it needn't be read again.
        if let Some((p, Some((then, true)))) = &known {
            if state(p) == Some(*then) {
                return Some(p.clone());
            }
        }
        let known = known.map(|(p, _)| p);
        for p in known.iter().chain(&Some(dir.join(&clip.sha256))) {
            let Some(now) = state(p).filter(|_| sha256_file(p).is_ok_and(|(sha, _)| sha == clip.sha256)) else { continue };
            // Reading a large one takes a while. In one step: removed meanwhile, it isn't held again.
            let _coming = self.coming.lock().unwrap();
            if off.load(Ordering::SeqCst) {
                return None;
            }
            let mut blobs = self.blobs.lock().unwrap();
            // Left from a clip that was removed just before this one came, it may have been deleted by now.
            if state(p) != Some(now) {
                continue;
            }
            if let Some(b) = blobs.iter_mut().find(|b| b.sha == clip.sha256 && b.path == *p) {
                b.read = Some((now, true));
            } else {
                hold_in(&mut blobs, &clip.sha256, p, Some(now), false);
            }
            return Some(p.clone());
        }
        // Reading takes a while: it may have been copied again or fetched meanwhile.
        self.blobs.lock().unwrap().retain(|b| b.sha != clip.sha256 || Some(&b.path) != known.as_ref());
        None
    }

    /// Fetches an announced image or file into `dir/<sha256>`: from its origin first, then any peer.
    pub fn fetch_blob(&self, clip: &Clip, dir: &Path) -> Option<PathBuf> {
        self.fetch_unless(&Coming::new(self, &clip.sha256).off, clip, &[], dir).map(|(p, _)| p)
    }

    /// The same for a clip that someone chose in the list: nothing is fetched if it was taken off
    /// the list, also if that was just before this. `known` is where its file or files were copied
    /// from or saved to: once this app's own copy has made way for newer ones, they may still be there.
    pub fn fetch_listed(&self, clip: &Clip, known: &[PathBuf], dir: &Path) -> Option<PathBuf> {
        self.fetch_listed_result(clip, known, dir).map(|(p, _)| p)
    }

    /// Like `fetch_listed`, also reporting whether `known` itself matched and was re-held.
    pub fn fetch_listed_result(&self, clip: &Clip, known: &[PathBuf], dir: &Path) -> Option<(PathBuf, bool)> {
        let coming = Coming::new(self, &clip.sha256);
        self.recent_clip(&clip.sha256)?;
        self.fetch_unless(&coming.off, clip, known, dir)
    }

    fn fetch_unless(&self, off: &AtomicBool, clip: &Clip, known: &[PathBuf], dir: &Path) -> Option<(PathBuf, bool)> {
        if self.has_left() || !is_sha256(&clip.sha256) {
            return None;
        }
        let dest = dir.join(&clip.sha256);
        if let Some(p) = self.local_unless(off, clip, dir) {
            self.used_again(&clip.sha256);
            return if off.load(Ordering::SeqCst) { None } else { Some((p, false)) };
        }
        if let Some(p) = self.hold_again(off, clip, known, dir) {
            self.save_soon();
            if p.parent() == Some(dir) {
                self.prune(dir, &clip.sha256);
            }
            return Some((p, true));
        }
        if off.load(Ordering::SeqCst) {
            return None;
        }
        let sources: Vec<PeerInfo> = {
            let st = self.state.lock().unwrap();
            let mut all: Vec<&Peer> = st.peers.values().filter(|p| !p.info.addr.is_empty()).collect();
            all.sort_by_key(|p| (p.info.id != clip.origin, !p.online));
            all.into_iter().map(|p| p.info.clone()).collect()
        };
        let _ = fs::create_dir_all(dir);
        // What an earlier try left behind, under a name of its own meanwhile: the same file may
        // be on its way for two reasons at once.
        let left = dir.join(format!("{}.part", clip.sha256));
        let part = dir.join(format!("{}.{}.part", clip.sha256, uuid::Uuid::new_v4().simple()));
        if let Some(p) = leftover(dir, &clip.sha256) {
            // Not left over any more, though nothing is written to it before a device answers.
            let _ = fs::File::options().append(true).open(&p).and_then(|f| f.set_modified(std::time::SystemTime::now()));
            let _ = fs::rename(p, &part);
        }
        let me = self.me().addr;
        let found = sources.into_iter().filter(|p| may_call(&p.addr, &me)).any(|p| self.fetch_from(&p, clip, &part, off));
        if self.arriving.lock().unwrap().remove(&clip.sha256).is_some() {
            let _ = self.events.send(Event::Arriving);
        }
        let size = |p: &Path| p.metadata().map_or(0, |m| m.len());
        if self.has_left() {
            let _ = fs::remove_file(&part);
            return None;
        }
        // In one step: whoever calls it off finds it among those that are held, or it never gets there.
        let coming = self.coming.lock().unwrap();
        if off.load(Ordering::SeqCst) {
            let _ = fs::remove_file(&part);
            return None;
        }
        let kept = found && fs::rename(&part, &dest).is_ok();
        if kept {
            self.keep_blob(&clip.sha256, &dest);
        }
        drop(coming);
        if kept {
            self.save_soon();
            self.prune(dir, &clip.sha256);
            return Some((dest, false));
        }
        if size(&part) <= size(&left) || fs::rename(&part, &left).is_err() {
            let _ = fs::remove_file(&part);
        }
        None
    }

    /// Makes a clip's file available once more from where it was copied from or saved to, if it is
    /// still the same there. What was copied together is packed again.
    fn hold_again(&self, off: &AtomicBool, clip: &Clip, known: &[PathBuf], dir: &Path) -> Option<PathBuf> {
        let wanted = || !off.load(Ordering::SeqCst) && !self.has_left();
        let made = if clip.items.is_some() { Some(bundle::pack_aside(known, dir).ok()??) } else { None };
        let (sha, file, read) = match &made {
            Some(m) => (m.sha256.clone(), dir.join(&m.sha256), None),
            None => {
                let path = known.first()?;
                if !fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == clip.size) {
                    return None;
                }
                let (sha, _, before) = sha256_file_state_while(path, wanted).ok()?;
                (sha, path.clone(), before)
            }
        };
        // In one step: removed meanwhile, it isn't held again.
        let coming = self.coming.lock().unwrap();
        let unchanged = made.is_some() || (read.is_some() && file_state(&file) == read);
        let held = sha == clip.sha256 && unchanged && wanted() && made.as_ref().is_none_or(|m| fs::rename(&m.path, &file).is_ok());
        if held {
            self.hold(&sha, &file, if made.is_some() { file_state(&file) } else { read }, false);
        } else if let Some(m) = made {
            let _ = fs::remove_file(m.path);
        }
        drop(coming);
        held.then_some(file)
    }

    /// Fetches what is missing of a clip's file into `part`. Returns whether it is all there, and
    /// the right one.
    fn fetch_from(&self, from: &PeerInfo, clip: &Clip, part: &Path, off: &AtomicBool) -> bool {
        if self.has_left() || off.load(Ordering::SeqCst) {
            return false;
        }
        let Some(awaited) = self.this.upgrade().map(|node| Awaited::new(node, from.clone())) else { return false };
        let all = self.fetch_awaited(from, clip, part, off, &awaited);
        awaited.fetched(all);
        all
    }

    fn fetch_awaited(&self, PeerInfo { id, addr, .. }: &PeerInfo, clip: &Clip, part: &Path, off: &AtomicBool, awaited: &Awaited) -> bool {
        let mut here = part.metadata().map_or(0, |m| m.len());
        if here >= clip.size {
            here = 0;
        }
        let mut req = self
            .agent
            .get(format!("http://{addr}/v1/blob/{}", clip.sha256))
            .config()
            // A large file on a slow link may take its time, as long as it keeps coming. A
            // device that falls asleep partway makes room for the next one that has it.
            .timeout_recv_body(None)
            .timeout_per_read(Some(Duration::from_secs(30)))
            .build()
            .header("X-TailClip-Key", &self.token)
            .header("X-TailClip-Peer", &self.peer_header())
            .header(packed::ACCEPT, self.accepts());
        if here > 0 {
            req = req.header("Range", format!("bytes={here}-"));
        }
        let asked = Instant::now();
        let Ok(mut res) = req.call() else {
            // So that its next hello counts as coming back.
            self.mark_offline(id, asked);
            return false;
        };
        if res.status() != 401 {
            awaited.heard();
            self.heard(id, header(&res, packed::ACCEPT));
        }
        let rest = header(&res, "content-range").is_some_and(|v| v.starts_with(&format!("bytes {here}-")));
        let out = match res.status().as_u16() {
            206 if here > 0 && rest => fs::OpenOptions::new().append(true).open(part),
            // The whole file: nothing was here, or that device is older than 0.16.
            200 => {
                here = 0;
                fs::File::create(part)
            }
            416 => {
                let _ = fs::remove_file(part);
                return false;
            }
            _ => return false,
        };
        let Ok(mut out) = out else { return false };
        let packed = match header(&res, packed::ENCODING) {
            None => false,
            Some(packed::DEFLATE) => true,
            Some(_) => return false,
        };
        // Read once, on its way to the disk. Only what an earlier try left has to be read there.
        let mut hasher = (here == 0).then(Sha256::new);
        let body = res.body_mut().with_config().limit(u64::MAX).reader();
        let mut reader: Box<dyn std::io::Read> = if packed { Box::new(packed::unpacker(packed::NoMore::than(clip.size - here, body))) } else { Box::new(body) };
        let mut buf = vec![0u8; 1 << 16];
        loop {
            match reader.read(&mut buf) {
                // The app only ends once nothing is being fetched any more.
                Ok(_) if self.has_left() || off.load(Ordering::SeqCst) => return false,
                Ok(0) => break,
                Ok(n) => {
                    awaited.heard();
                    // More than was announced, or, most likely, a full disk.
                    if here + n as u64 > clip.size || std::io::Write::write_all(&mut out, &buf[..n]).is_err() {
                        drop(out);
                        let _ = fs::remove_file(part);
                        return false;
                    }
                    if let Some(h) = &mut hasher {
                        h.update(&buf[..n]);
                    }
                    here += n as u64;
                    self.has_arrived(clip, here);
                }
                // Not cut off, but wrong: nor can what came before be trusted.
                Err(e) if packed && e.kind() == std::io::ErrorKind::InvalidInput => {
                    drop(out);
                    let _ = fs::remove_file(part);
                    return false;
                }
                Err(_) => {
                    self.mark_offline(id, Instant::now());
                    break;
                }
            }
        }
        drop(out);
        if here < clip.size {
            return false;
        }
        let sha = hasher.map(|h| hex::encode(h.finalize())).or_else(|| Some(sha256_file(part).ok()?.0));
        let right = sha.is_some_and(|sha| sha == clip.sha256);
        if !right {
            let _ = fs::remove_file(part);
        }
        right
    }

    /// Below this, a file is here before anyone could read how far it is.
    const LARGE: u64 = 5_000_000;

    fn has_arrived(&self, clip: &Clip, bytes: u64) {
        if clip.size < Self::LARGE {
            return;
        }
        let now = (bytes.min(clip.size) * 100 / clip.size) as u8;
        let mut arriving = self.arriving.lock().unwrap();
        if arriving.get(&clip.sha256) != Some(&now) {
            arriving.insert(clip.sha256.clone(), now);
            let _ = self.events.send(Event::Arriving);
        }
    }

    /// How much of a clip's file has arrived, in percent, while a large one is on its way.
    pub fn arriving(&self, clip_sha: &str) -> Option<u8> {
        self.arriving.lock().unwrap().get(clip_sha).copied()
    }

    /// Fetches an announced image or file, trying again after each of `waits`: the device
    /// that has it may be asleep or still reconnecting. Also tries as soon as a device comes
    /// back. Stops once something else is the newest clip, and no sooner if the same file is sent again.
    pub async fn fetch_blob_retrying(self: &Arc<Self>, clip: &Clip, dir: &Path, waits: &[Duration]) -> Option<PathBuf> {
        let over = || {
            let st = self.state.lock().unwrap();
            !st.newest.iter().chain(&st.behind).any(|n| n.sha256 == clip.sha256)
        };
        self.fetch_until(clip, dir, waits, over).await
    }

    async fn fetch_until(self: &Arc<Self>, clip: &Clip, dir: &Path, waits: &[Duration], over: impl Fn() -> bool) -> Option<PathBuf> {
        let mut stirs = self.stirs.subscribe();
        let coming = Coming::new(self, &clip.sha256);
        if self.has_left() || coming.off.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(path) = self.try_fetch(&coming, clip, dir).await {
            return Some(path);
        }
        for wait in waits {
            let end = tokio::time::Instant::now() + *wait;
            loop {
                let stirred = tokio::time::timeout_at(end, stirs.changed()).await.is_ok();
                if over() || self.has_left() || coming.off.load(Ordering::SeqCst) {
                    return None;
                }
                if let Some(path) = self.try_fetch(&coming, clip, dir).await {
                    return Some(path);
                }
                if !stirred {
                    break;
                }
            }
        }
        None
    }

    /// The same for an app: tries again for a while, then waits up to a day for a device that
    /// has it to come back.
    pub async fn fetch_blob_patiently(self: &Arc<Self>, clip: &Clip, dir: &Path) -> Option<PathBuf> {
        self.fetch_blob_retrying(clip, dir, &PATIENTLY).await
    }

    /// The same for a file that someone asked for: a newer clip doesn't end it.
    pub async fn fetch_blob_asked_for(self: &Arc<Self>, clip: &Clip, dir: &Path) -> Option<PathBuf> {
        self.fetch_until(clip, dir, &PATIENTLY, || false).await
    }

    async fn try_fetch(self: &Arc<Self>, coming: &Coming<'_>, clip: &Clip, dir: &Path) -> Option<PathBuf> {
        let (node, off, clip, dir) = (Arc::clone(self), Arc::clone(&coming.off), clip.clone(), dir.to_path_buf());
        self.fetching.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let got = tokio::task::spawn_blocking(move || node.fetch_unless(&off, &clip, &[], &dir)).await;
        self.fetching.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        got.ok().flatten().map(|(p, _)| p)
    }

    /// Whether an image or file is being fetched right now, not only waited for.
    pub fn is_fetching(&self) -> bool {
        self.fetching.load(std::sync::atomic::Ordering::SeqCst) > 0
    }

    /// Sends a clip to every known peer at once. Returns (name, result, milliseconds) per peer.
    pub fn push_all(self: &Arc<Self>, clip: &Clip) -> Vec<(String, Result<bool, String>, u128)> {
        let targets: Vec<PeerInfo> = {
            let st = self.state.lock().unwrap();
            st.peers.values().filter(|p| !p.info.addr.is_empty()).map(|p| p.info.clone()).collect()
        };
        let clip = Arc::new(self.outgoing(clip));
        let handles: Vec<_> = targets
            .into_iter()
            .map(|p| {
                let node = Arc::clone(self);
                let clip = Arc::clone(&clip);
                std::thread::spawn(move || {
                    let t = Instant::now();
                    let me = node.me().addr;
                    let early = node.early.take(&p.addr, move |addr| connect(addr, &me, CONNECT.saturating_sub(t.elapsed())));
                    // However long a device was waited for in vain by then, a clip gets the same time for
                    // it. Always a little: one that is back since then answers a new call at once.
                    let left = CONNECT.saturating_sub(t.elapsed()).max(Duration::from_millis(300));
                    let r = node.push(&p, &clip, early, left);
                    let took = t.elapsed().as_millis();
                    if r.as_ref().is_err_and(CallError::is_offline) {
                        node.ask_again(&p);
                    }
                    (p.name, r.map_err(CallError::text), took)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    }

    /// One discovery round: ask Tailscale who's online and greet the ones we don't know yet,
    /// plus any peers gossip told us about.
    pub fn discover(self: &Arc<Self>) {
        let asked = Instant::now();
        self.discover_with(tailnet(), asked)
    }

    /// A discovery round using a Tailscale status the caller already read, at `asked`. A device that
    /// was heard from since is there, whatever that says.
    pub fn discover_with(self: &Arc<Self>, net: Option<Tailnet>, asked: Instant) {
        let mut candidates: Vec<String> = Vec::new();
        if let Some(net) = net {
            if let Some(ip) = &net.self_ip {
                self.set_addr(format!("{ip}:{PORT}"));
            }
            candidates = self.to_greet(&net);
            let st = self.state.lock().unwrap();
            // Devices Tailscale reports offline are offline for us too, except phones: they
            // doze without telling Tailscale and still answer.
            let gone: Vec<String> = st
                .peers
                .values()
                .filter(|p| p.online && !p.info.addr.is_empty() && p.info.platform != "android")
                .filter(|p| !net.online.iter().map(|(ip, _)| ip).chain(&net.others).any(|ip| p.info.addr.starts_with(&format!("{ip}:"))))
                .map(|p| p.info.id.clone())
                .collect();
            drop(st);
            for id in gone {
                self.mark_offline(&id, asked);
            }
        } else {
            // No Tailscale CLI (Android): retry the peers we know that aren't online.
            let st = self.state.lock().unwrap();
            for p in st.peers.values() {
                if !p.online && !p.info.addr.is_empty() {
                    candidates.push(p.info.addr.clone());
                }
            }
        }
        for addr in self.greet_all(candidates) {
            self.state.lock().unwrap().not_tailclip.insert(addr, Instant::now());
        }
    }

    /// The addresses to say hello to in a round, going by who Tailscale says is there.
    fn to_greet(&self, net: &Tailnet) -> Vec<String> {
        let st = self.state.lock().unwrap();
        // A device of ours that was away is tried every round; others only now and then.
        let try_it = |addr: &String| match st.peers.values().find(|p| p.info.addr == *addr) {
            Some(p) => !p.online,
            None => st.not_tailclip.get(addr).is_none_or(|t| t.elapsed() > Duration::from_secs(300)),
        };
        // Of what belongs to others, only a device that joined with an invite.
        let known = |addr: &String| st.peers.values().any(|p| p.info.addr == *addr);
        let theirs = net.others.iter().map(|ip| format!("{ip}:{PORT}")).filter(known);
        net.online.iter().map(|(ip, _)| format!("{ip}:{PORT}")).chain(theirs).filter(try_it).collect()
    }

    /// Whether there is someone to look for: a device that went missing within the last hour,
    /// or the first one.
    fn is_looking(&self) -> bool {
        let st = self.state.lock().unwrap();
        st.peers.is_empty() || st.peers.values().any(|p| !p.online && p.lost.is_some_and(|t| t.elapsed() < Duration::from_secs(3600)))
    }

    /// Whether this device reaches others and has no address where they reach it: Tailscale is there,
    /// but didn't say so when it was asked.
    fn is_unreachable(&self) -> bool {
        self.me().addr.is_empty() && self.state.lock().unwrap().peers.values().any(|p| p.online)
    }

    /// Whether other devices are known and none of them is there.
    fn is_alone(&self) -> bool {
        let st = self.state.lock().unwrap();
        !st.peers.is_empty() && st.peers.values().all(|p| !p.online)
    }

    /// Whether it isn't known yet if Tailscale is on, as in the first moments.
    pub fn is_starting(&self) -> bool {
        !self.asked.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether Tailscale didn't answer when it was asked last. That doesn't mean that it is off.
    pub fn is_unanswered(&self) -> bool {
        self.silent.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether nothing can reach this device because something else listens in its place: another
    /// program, or TailClip for another user of the computer.
    pub fn port_taken(&self) -> bool {
        self.port_taken.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Asks everyone for news now, for someone who opens the app to see who is there.
    pub fn look_now(&self) {
        self.look.notify_one();
    }

    /// Asks every known peer for news and hands over ours: after sleep or a network change,
    /// what we last heard about who is online means nothing.
    pub fn catch_up(self: &Arc<Self>) {
        let all: Vec<(String, String)> = {
            let st = self.state.lock().unwrap();
            st.peers.values().filter(|p| !p.info.addr.is_empty()).map(|p| (p.info.id.clone(), p.info.addr.clone())).collect()
        };
        let asked = Instant::now();
        let silent = self.greet_all(all.iter().map(|(_, addr)| addr.clone()).collect());
        for (id, _) in all.iter().filter(|(_, addr)| silent.contains(addr)) {
            self.mark_offline(id, asked);
        }
    }

    /// Greets addresses at the same time. Returns the ones that didn't answer.
    fn greet_all(self: &Arc<Self>, addrs: Vec<String>) -> Vec<String> {
        let calls: Vec<_> = addrs
            .into_iter()
            .map(|addr| {
                let node = Arc::clone(self);
                std::thread::spawn(move || node.greet(&addr).is_err().then_some(addr))
            })
            .collect();
        calls.into_iter().filter_map(|c| c.join().ok().flatten()).collect()
    }
}

/// A text to look for words in, whatever their case. Turkish has an i with a dot and one without,
/// both large and small, and few type the one that is there. A Greek s looks different at the end of a word.
fn folded(s: &str) -> String {
    s.to_lowercase().replace("i\u{307}", "i").replace('ı', "i").replace('ς', "σ")
}

fn clip_json(c: &Clip) -> Vec<u8> {
    serde_json::to_vec(c).unwrap_or_default()
}

fn header<'a, T>(res: &'a ureq::http::Response<T>, name: &str) -> Option<&'a str> {
    res.headers().get(name)?.to_str().ok()
}

/// Reads a JSON reply, which can carry a clip as large as one we would accept.
fn read_reply<T: serde::de::DeserializeOwned>(res: &mut ureq::http::Response<ureq::Body>) -> Result<T, String> {
    let packed = header(res, packed::ENCODING).map(str::to_string);
    // A clip as long as they get, and what a hello has around it.
    let most = MAX_BODY + 65_536;
    let body = res.body_mut().with_config().limit(most as u64);
    let json = match packed.as_deref() {
        None => body.read_to_vec().map_err(|e| e.to_string())?,
        Some(packed::DEFLATE) => packed::unpack(body.reader(), most).map_err(|e| e.to_string())?.ok_or("the answer is too long")?,
        Some(other) => return Err(format!("the answer is packed as {other}")),
    };
    serde_json::from_slice(&json).map_err(|e| e.to_string())
}

/// Next hybrid-logical-clock stamp: now in milliseconds, or one past the last stamp seen
/// if that is later (another device's clock is ahead, or two copies in the same millisecond).
pub fn tick(last: u64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    now.max(last.saturating_add(1))
}

pub fn preview(c: &Clip) -> String {
    let mut rest = c.text.as_deref().unwrap_or_default().chars();
    let start: String = rest.by_ref().take(40).map(|c| if c == '\n' { ' ' } else { c }).collect();
    if rest.next().is_some() { start + "…" } else { start }
}

/// The start of a clip on one line, for lists and menus; the name of an image or file.
pub fn one_line(c: &Clip) -> String {
    let Some(text) = &c.text else { return Some(c.title().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| "File".into()) };
    let start: String = text.chars().take(2000).collect();
    let line = start.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() { "Blank text".into() } else { line.chars().take(200).collect() }
}

/// The web address a clip consists of, if it's that and nothing else, for a button that opens
/// it. Only http and https: the text may come from anywhere, and other kinds start programs.
pub fn link(c: &Clip) -> Option<&str> {
    let text = c.text.as_deref().filter(|t| t.len() <= 8192)?.trim();
    let (scheme, rest) = text.split_once("://")?;
    let odd = |c: char| c.is_whitespace() || c.is_control() || "\"<>\\`".contains(c);
    let host = rest.starts_with(|c: char| c.is_alphanumeric() || c == '[');
    ((scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")) && host && !rest.contains(odd)).then_some(text)
}

/// A connection to another device, made within `limit`. `me` is the address of this one.
fn connect(addr: &str, me: &str, limit: Duration) -> Option<std::net::TcpStream> {
    let to = addr.parse().ok().filter(|_| may_call(addr, me))?;
    let s = std::net::TcpStream::connect_timeout(&to, limit).ok()?;
    s.set_nodelay(true).ok()?;
    Some(s)
}

/// The address this computer would send from to reach `to`. Asking sends nothing.
fn sent_from(to: std::net::SocketAddr) -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind(if to.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).ok()?;
    s.connect(to).ok()?;
    // An address of all zeros is no answer; it counts as not knowing.
    Some(s.local_addr().ok()?.ip()).filter(|ip| !ip.is_unspecified())
}

/// The addresses this computer would send from to reach Tailscale and the internet. They
/// change when Tailscale connects or the network does.
fn routes() -> [Option<std::net::IpAddr>; 2] {
    ["100.100.100.100:9", "192.0.2.1:9"].map(|to| sent_from(to.parse().ok()?))
}

/// Tailscale's addresses: 100.64.0.0/10, which a mobile carrier may hand out too, and
/// fd7a:115c:a1e0::/48.
fn in_tailscale_range(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64,
        std::net::IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// Whether `addr` can be another device's: an IPv4 address of Tailscale's, or this computer itself
/// in tests, and a port, written the one usual way. Addresses come from other devices, and the
/// group's key goes along with every call: never to a name, or to a device outside Tailscale.
fn is_peer_address(addr: &str) -> bool {
    addr.parse::<std::net::SocketAddrV4>()
        .is_ok_and(|to| to.port() != 0 && to.to_string() == addr && (to.ip().is_loopback() || in_tailscale_range((*to.ip()).into())))
}

/// Whether another device may be called at `addr`. `me` is the address of this one.
fn may_call(addr: &str, me: &str) -> bool {
    is_peer_address(addr) && stays_inside(addr, me, sent_from)
}

/// Whether a call to `addr` stays inside Tailscale, given our own address there ("" if not
/// known yet) and the one the system would send it from. With Tailscale off, or to a device
/// that has left the tailnet, a call to a Tailscale address goes out over whatever network
/// there is: whoever answers there would get the clip, and could answer with one. Inside
/// Tailscale a call always leaves from this device's own Tailscale address.
fn stays_inside(addr: &str, me: &str, sent_from: impl FnOnce(std::net::SocketAddr) -> Option<std::net::IpAddr>) -> bool {
    let Ok(to) = addr.parse::<std::net::SocketAddr>() else { return true };
    if !in_tailscale_range(to.ip()) {
        return true; // Tests talk on 127.0.0.1.
    }
    // Where nothing can be sent at all, nothing leaks either.
    let Some(from) = sent_from(to) else { return true };
    match me.parse::<std::net::SocketAddr>() {
        Ok(me) if me.is_ipv4() == to.is_ipv4() => from == me.ip(),
        _ => in_tailscale_range(from),
    }
}

/// The same rule for a 0.x hub, which may also be on the home network: whether `host`, found
/// at `to`, may be called. A name of Tailscale's (`*.ts.net`) that leads somewhere else is
/// not that hub. `me` is this device's own address, "" while Tailscale is off.
pub fn hub_stays_inside(host: &str, to: std::net::SocketAddr, me: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (in_tailscale_range(to.ip()) || !host.ends_with(".ts.net")) && stays_inside(&to.to_string(), me, sent_from)
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub fn decode_peer_header(v: &str) -> Option<PeerInfo> {
    serde_json::from_slice(&B64.decode(v).ok()?).ok()
}

/// Lowercase hex SHA-256, as clips carry it.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// What a clip is, for the log: never what it says. A log can be kept for good.
fn described(c: &Clip) -> String {
    format!("{}, {} bytes", c.kind, c.size)
}

/// What kind of file a name suggests, by its extension.
pub fn mime_for(name: &str) -> &'static str {
    match Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "heic" | "heif" => "image/heic",
        "avif" => "image/avif",
        "tif" | "tiff" => "image/tiff",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// The SHA-256 and size of a file, read piece by piece.
pub fn sha256_file(path: &Path) -> std::io::Result<(String, u64)> {
    sha256_file_while(path, || true)
}

/// The files whose SHA-256 was taken last, and how they were then: one may be edited before a
/// clip is made of it, and isn't that clip's file any more.
static READ: Mutex<VecDeque<(PathBuf, String, FileState)>> = Mutex::new(VecDeque::new());

fn state_when_read(path: &Path, sha: &str) -> Option<FileState> {
    READ.lock().unwrap().iter().find(|r| r.0 == path && r.1 == sha).map(|r| r.2)
}

/// The same, but gives up with an error once `wanted` says no: a large file takes a while. Also
/// if the file was changed meanwhile: the result would be of something that never was.
pub fn sha256_file_while(path: &Path, wanted: impl Fn() -> bool) -> std::io::Result<(String, u64)> {
    let (sha, size, _) = sha256_file_state_while(path, wanted)?;
    Ok((sha, size))
}

fn sha256_file_state_while(path: &Path, wanted: impl Fn() -> bool) -> std::io::Result<(String, u64, Option<FileState>)> {
    let mut f = fs::File::open(path)?;
    // Of this very file: the same one fetched twice takes its place under this name.
    let before = state_in(f.metadata());
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let n = std::io::Read::read(&mut f, &mut buf)?;
        if n == 0 {
            if state_in(f.metadata()) != before {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let sha = hex::encode(hasher.finalize());
            let mut read = READ.lock().unwrap();
            read.retain(|r| r.0 != path);
            // None where files have no times.
            read.extend(before.map(|then| (path.into(), sha.clone(), then)));
            if read.len() > 32 {
                read.pop_front();
            }
            return Ok((sha, size, before));
        }
        size += n as u64;
        hasher.update(&buf[..n]);
        if !wanted() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
    }
}

// ---------------------------------------------------------------------------- server

pub mod server {
    use super::*;
    use axum::{
        body::Body,
        extract::{DefaultBodyLimit, Request, State as AxState},
        http::{header, HeaderMap, StatusCode},
        middleware::{self, Next},
        response::{IntoResponse, Response},
        routing::{get, post},
        Json, Router,
    };
    use std::future::Future;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite};

    /// How long a connection may stand still. A large file on a slow link takes minutes, so
    /// only a pause counts, not the total time. Once a network is back after 10 s, TCP can take
    /// several more to notice.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// Hands out connections that end once their other side goes silent: a device that fell
    /// asleep or lost its network partway, or something that connects and says nothing.
    /// Each would otherwise stay open, with its task and socket, for as long as the app runs.
    struct Patient(tokio::net::TcpListener, Duration);

    impl axum::serve::Listener for Patient {
        type Io = Watched<tokio::net::TcpStream>;
        type Addr = SocketAddr;

        async fn accept(&mut self) -> (Self::Io, SocketAddr) {
            let (io, from) = axum::serve::Listener::accept(&mut self.0).await;
            (Watched::new(io, self.1), from)
        }

        fn local_addr(&self) -> std::io::Result<SocketAddr> {
            self.0.local_addr()
        }
    }

    /// A connection that fails with `TimedOut` once nothing has moved on it for `patience`.
    pub(super) struct Watched<S> {
        io: S,
        patience: Duration,
        /// When bytes last went in or out.
        moved: tokio::time::Instant,
        alarm: Pin<Box<tokio::time::Sleep>>,
    }

    impl<S> Watched<S> {
        pub(super) fn new(io: S, patience: Duration) -> Self {
            Self { io, patience, moved: tokio::time::Instant::now(), alarm: Box::pin(tokio::time::sleep(patience)) }
        }

        /// Notes that bytes moved, or ends a wait that has lasted too long.
        fn watch<T>(&mut self, cx: &mut Context<'_>, io: Poll<std::io::Result<T>>) -> Poll<std::io::Result<T>> {
            if io.is_ready() {
                self.moved = tokio::time::Instant::now();
                return io;
            }
            while self.alarm.as_mut().poll(cx).is_ready() {
                if self.moved.elapsed() >= self.patience {
                    return Poll::Ready(Err(std::io::ErrorKind::TimedOut.into()));
                }
                let next = self.moved + self.patience;
                self.alarm.as_mut().reset(next);
            }
            Poll::Pending
        }
    }

    impl<S: AsyncRead + Unpin> AsyncRead for Watched<S> {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> Poll<std::io::Result<()>> {
            let io = Pin::new(&mut self.io).poll_read(cx, buf);
            self.watch(cx, io)
        }
    }

    impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<S> {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            let io = Pin::new(&mut self.io).poll_write(cx, buf);
            self.watch(cx, io)
        }

        fn poll_write_vectored(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[std::io::IoSlice<'_>]) -> Poll<std::io::Result<usize>> {
            let io = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
            self.watch(cx, io)
        }

        fn is_write_vectored(&self) -> bool {
            self.io.is_write_vectored()
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.io).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.io).poll_shutdown(cx)
        }
    }

    /// Closing a connection with something still unread on it can take the answer down with it
    /// (on Windows nearly always): the caller sees a broken connection instead of "wrong key".
    /// A body up to this long is read to its end, and thrown away, before turning it down.
    const POLITE: u64 = 64 * 1024;
    /// Payloads at least this large are packed and unpacked off the async runtime so large clips
    /// don't hold up other requests (such as `/v1/hello` liveness probes).
    const OFFLOAD_PACK: usize = 64 * 1024;

    /// Turns away anything without the group's key, or longer than a device accepts, without
    /// keeping any of its body.
    async fn authed(AxState(node): AxState<Arc<Node>>, req: Request, next: Next) -> Response {
        let ok = req.headers().get("x-tailclip-key").and_then(|v| v.to_str().ok()).is_some_and(|t| ct_eq(t, &node.token));
        let length = req.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
        let accepts = node.accepts();
        let mut res = if !ok {
            if length.is_some_and(|n| n <= POLITE) {
                use futures_util::StreamExt;
                let mut body = req.into_body().into_data_stream();
                while let Some(Ok(_)) = body.next().await {}
            }
            StatusCode::UNAUTHORIZED.into_response()
        } else if length.is_some_and(|n| n > MAX_BODY as u64) {
            StatusCode::PAYLOAD_TOO_LARGE.into_response()
        } else {
            let accept = req.headers().get(packed::ACCEPT).and_then(|v| v.to_str().ok()).map(str::to_string);
            let from = req.extensions().get::<axum::extract::ConnectInfo<SocketAddr>>().map(|c| c.0);
            if let Some(info) = named(req.headers(), from) {
                node.heard(&info.id, accept.as_deref());
            }
            match unpacked(req).await {
                Ok(req) => next.run(req).await,
                Err(status) => status.into_response(),
            }
        };
        // Callers that keep connections (macOS and Android do) would send the next clip into
        // one that died while this computer slept.
        res.headers_mut().insert(header::CONNECTION, header::HeaderValue::from_static("close"));
        if let Ok(accepts) = accepts.parse() {
            res.headers_mut().insert(packed::ACCEPT, accepts);
        }
        res
    }

    /// The file that came after a clip.
    #[derive(Clone)]
    struct Along(axum::body::Bytes);

    /// The request with its body unpacked, if it came packed, and a file after it set aside, or
    /// how to turn it down. What reads the body needn't know.
    async fn unpacked(req: Request) -> Result<Request, StatusCode> {
        let (encoding, file) = (req.headers().get(packed::ENCODING).cloned(), req.headers().get(packed::FILE).cloned());
        if encoding.is_none() && file.is_none() {
            return Ok(req);
        }
        let (mut parts, body) = req.into_parts();
        let mut body = axum::body::to_bytes(body, MAX_BODY).await.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        parts.headers.remove(header::CONTENT_LENGTH);
        if let Some(file) = file {
            let size = file.to_str().ok().filter(|n| n.bytes().all(|b| b.is_ascii_digit())).and_then(|n| n.parse().ok());
            let start = size.and_then(|n| body.len().checked_sub(n)).filter(|_| encoding.is_none()).ok_or(StatusCode::BAD_REQUEST)?;
            parts.extensions.insert(Along(body.split_off(start)));
            return Ok(Request::from_parts(parts, Body::from(body)));
        }
        if encoding.is_none_or(|e| e != packed::DEFLATE) {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let decoded = if body.len() >= OFFLOAD_PACK {
            tokio::task::spawn_blocking(move || packed::unpack(&body[..], MAX_BODY))
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        } else {
            packed::unpack(&body[..], MAX_BODY)
        };
        let plain = decoded.map_err(|_| StatusCode::BAD_REQUEST)?.ok_or(StatusCode::PAYLOAD_TOO_LARGE)?;
        parts.headers.remove(packed::ENCODING);
        Ok(Request::from_parts(parts, Body::from(plain)))
    }

    /// JSON, packed if whoever asks can unpack it.
    async fn json(h: &HeaderMap, answer: &impl Serialize) -> Response {
        let Ok(plain) = serde_json::to_vec(answer) else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
        let pack = |plain: Vec<u8>| match packed::pack(&plain) {
            Some(p) => (p, true),
            None => (plain, false),
        };
        let (body, is_packed) = if !unpacks(h) {
            (plain, false)
        } else if plain.len() >= OFFLOAD_PACK {
            let Ok(done) = tokio::task::spawn_blocking(move || pack(plain)).await else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            done
        } else {
            pack(plain)
        };
        let mut res = ([(header::CONTENT_TYPE, "application/json")], Body::from(body)).into_response();
        if is_packed {
            res.headers_mut().insert(packed::ENCODING, header::HeaderValue::from_static(packed::DEFLATE));
        }
        res
    }

    fn unpacks(h: &HeaderMap) -> bool {
        packed::Accepts::read(h.get(packed::ACCEPT).and_then(|v| v.to_str().ok())).deflate
    }

    /// Who a request says it is from, at the address it came from rather than the one it claims.
    /// None without an address to answer to.
    fn named(h: &HeaderMap, remote: Option<SocketAddr>) -> Option<PeerInfo> {
        let mut info = decode_peer_header(h.get("x-tailclip-peer")?.to_str().ok()?)?;
        if let Some(r) = remote.filter(|r| !r.ip().is_loopback()) {
            info.addr = format!("{}:{PORT}", r.ip());
        }
        Some(info).filter(|i| !i.addr.is_empty())
    }

    fn caller(node: &Node, h: &HeaderMap, remote: Option<SocketAddr>) {
        if let Some(info) = named(h, remote) {
            node.learn(info, true);
        }
    }

    async fn hello(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        h: HeaderMap,
    ) -> Response {
        caller(&node, &h, Some(remote));
        // "<stamp>-<origin>": the caller's own newest clip.
        let has = h.get("x-tailclip-have").and_then(|v| v.to_str().ok()?.split_once('-')).and_then(|(stamp, origin)| Some((stamp.parse().ok()?, origin)));
        json(&h, &node.hello_to(has)).await
    }

    async fn newest(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        h: HeaderMap,
    ) -> Response {
        caller(&node, &h, Some(remote));
        json(&h, &node.hello().newest).await
    }

    async fn clip(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        h: HeaderMap,
        along: Option<axum::Extension<Along>>,
        Json(c): Json<Clip>,
    ) -> Response {
        caller(&node, &h, Some(remote));
        let (stamp, origin) = (c.stamp, c.origin.clone());
        let accepted = match along {
            None => node.accept(c, "received"),
            Some(file) => with_file(&node, file.0, c, |node, c, file| node.accept_with(c, "received", file)).await,
        };
        let newest = if accepted { None } else { node.hello_to(Some((stamp, &origin))).newest };
        json(&h, &PushReply { accepted, newest }).await
    }

    /// Has `take` take a clip and the file that came along, away from what answers others: that
    /// goes to the disk first.
    async fn with_file(node: &Arc<Node>, file: Along, clip: Clip, take: impl FnOnce(&Node, Clip, Option<Staged>) -> bool + Send + 'static) -> bool {
        let node = Arc::clone(node);
        let taken = tokio::task::spawn_blocking(move || {
            let (staged, sha) = (node.stage(&clip, &file.0), clip.sha256.clone());
            let came = staged.is_some();
            let taken = take(&node, clip, staged);
            if came && taken {
                let dir = node.takes.lock().unwrap().1.clone();
                node.prune(&dir, &sha);
            }
            taken
        });
        taken.await.unwrap_or_default()
    }

    /// A clip for this device only.
    async fn give(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        h: HeaderMap,
        along: Option<axum::Extension<Along>>,
        Json(c): Json<Clip>,
    ) -> Response {
        caller(&node, &h, Some(remote));
        match along {
            None => node.accept_given(c),
            Some(file) => {
                with_file(&node, file.0, c, Node::accept_given_with).await;
            }
        }
        Json(PushReply { accepted: true, newest: None }).into_response()
    }

    async fn blob(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        axum::extract::Path(sha): axum::extract::Path<String>,
        h: HeaderMap,
    ) -> Response {
        caller(&node, &h, Some(remote));
        let Some(path) = node.offered(&sha) else { return StatusCode::NOT_FOUND.into_response() };
        let Ok(mut file) = tokio::fs::File::open(&path).await else { return StatusCode::NOT_FOUND.into_response() };
        let Ok(meta) = file.metadata().await else { return StatusCode::NOT_FOUND.into_response() };
        // The type is another device's word, and not everything can be in a header.
        let mime = node.state.lock().unwrap().newest.as_ref().filter(|c| c.sha256 == sha).and_then(|c| c.mime.as_deref()).map(|m| m.chars().filter(|c| !c.is_control()).collect());
        let mime = mime.filter(|m: &String| !m.is_empty()).unwrap_or_else(|| "application/octet-stream".into());
        // "bytes=1000-": the device has the first 1000 from an earlier try.
        let (size, from) = (meta.len(), h.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("bytes=")?.strip_suffix('-')?.parse::<u64>().ok()).unwrap_or(0));
        if from > 0 && (from >= size || file.seek(std::io::SeekFrom::Start(from)).await.is_err()) {
            return (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{size}"))]).into_response();
        }
        let mut answer = if let Some(pieces) = if unpacks(&h) { packed_pieces(&node, &path, from, size).await } else { None } {
            // How long it gets isn't known before it is all packed.
            ([(header::CONTENT_TYPE, mime.as_str()), (header::HeaderName::from_static(packed::ENCODING), packed::DEFLATE)], pieces).into_response()
        } else {
            ([(header::CONTENT_TYPE, mime), (header::CONTENT_LENGTH, (size - from).to_string())], plain_pieces(file)).into_response()
        };
        if from > 0 {
            *answer.status_mut() = StatusCode::PARTIAL_CONTENT;
            answer.headers_mut().insert(header::CONTENT_RANGE, format!("bytes {from}-{}/{size}", size - 1).parse().unwrap());
        }
        answer
    }

    /// The rest of a file, piece by piece: it can be 2 GB, and several devices may ask at once.
    fn plain_pieces(file: tokio::fs::File) -> Body {
        let pieces = futures_util::stream::unfold(file, |mut file| async move {
            // Each one is a trip to a thread that may wait for the disk and back.
            let mut buf = vec![0u8; 1 << 18];
            match file.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(buf), file))
                }
                Err(e) => Some((Err(e), file)),
            }
        });
        Body::from_stream(pieces)
    }

    /// What comes after the first `from` of a file's `size` bytes, packed as it goes out. None if
    /// that wouldn't make it much shorter.
    async fn packed_pieces(node: &Node, path: &Path, from: u64, size: u64) -> Option<Body> {
        let turn = Arc::clone(&node.packing).try_acquire_owned().ok()?;
        let path = path.to_path_buf();
        let file = tokio::task::spawn_blocking(move || {
            let mut file = fs::File::open(path).ok()?;
            (packed::shrinks(&mut file, from, size).ok()? && std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(from)).is_ok()).then_some(file)
        });
        let file = file.await.ok()??;
        // Packing waits while a few pieces are on their way, and ends when the device hangs up.
        let (pieces, sent) = tokio::sync::mpsc::channel(4);
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            if let Err(e) = packed::pack_file(std::io::Read::take(file, size - from), Pieces(pieces.clone())) {
                let _ = pieces.blocking_send(Err(e));
            }
        });
        Some(Body::from_stream(futures_util::stream::unfold(sent, |mut sent| async move { Some((sent.recv().await?, sent)) })))
    }

    struct Pieces(tokio::sync::mpsc::Sender<std::io::Result<Vec<u8>>>);

    impl std::io::Write for Pieces {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.blocking_send(Ok(buf.to_vec())).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[derive(Deserialize)]
    struct SendReq {
        text: Option<String>,
        /// The text with its formatting.
        html: Option<String>,
        /// An image or file on this computer, instead of text.
        path: Option<PathBuf>,
        /// Several of them, or folders, to go together.
        #[serde(default)]
        paths: Vec<PathBuf>,
        /// The name of the only device a text or a file is for.
        to: Option<String>,
    }

    /// Local control for the CLI and tests: copy text or a file "on this device".
    async fn local_send(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        Json(r): Json<SendReq>,
    ) -> Response {
        if !remote.ip().is_loopback() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if let Some(name) = r.to {
            let peer = node.state.lock().unwrap().peers.values().find(|p| p.info.name == name).map(|p| p.info.id.clone());
            let clip = match (r.text, r.path) {
                (Some(text), _) => Some(Clip::rich(text, r.html)),
                (None, Some(path)) => sha256_file(&path).ok().map(|(sha, size)| {
                    node.keep_copied(&sha, &path);
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
                    let mime = mime_for(&name);
                    let kind = if mime.starts_with("image/") { "image" } else { "file" };
                    Clip::file(kind, name, mime.into(), sha, size)
                }),
                (None, None) => None,
            };
            let (Some(peer), Some(clip)) = (peer, clip) else { return StatusCode::BAD_REQUEST.into_response() };
            return match tokio::task::spawn_blocking(move || node.give(&peer, clip)).await {
                Ok(Ok(())) => Json(serde_json::json!({"ok": true})).into_response(),
                Ok(Err(e)) => (StatusCode::BAD_GATEWAY, e).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            };
        }
        let copied = node.stamp_now();
        let clip = match (r.text, r.path) {
            (Some(text), _) => node.copied_here(Clip::rich(text, r.html)),
            _ if !r.paths.is_empty() => match bundle::pack(&r.paths, &config_dir().join("blobs")) {
                Ok(Some(b)) => match node.new_clip_since(copied, Clip::bundle(&b), Some(&b.path)) {
                    Some(c) => c,
                    None => return (StatusCode::CONFLICT, "another device copied something meanwhile").into_response(),
                },
                Ok(None) => return (StatusCode::BAD_REQUEST, "nothing to send, or too much").into_response(),
                Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
            },
            (None, Some(path)) => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
                let mime = mime_for(&name);
                let kind = if mime.starts_with("image/") { "image" } else { "file" };
                match node.new_file_clip(kind, &path, name, mime.into()) {
                    Ok(c) => c,
                    Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
                }
            }
            (None, None) => return StatusCode::BAD_REQUEST.into_response(),
        };
        let n = Arc::clone(&node);
        let c = clip.clone();
        let results = tokio::task::spawn_blocking(move || n.push_all(&c)).await.unwrap_or_default();
        let out: Vec<serde_json::Value> = results
            .into_iter()
            .map(|(name, r, ms)| match r {
                Ok(acc) => serde_json::json!({"peer": name, "ok": true, "accepted": acc, "ms": ms}),
                Err(e) => serde_json::json!({"peer": name, "ok": false, "error": e, "ms": ms}),
            })
            .collect();
        Json(serde_json::json!({"clip": clip, "results": out})).into_response()
    }

    async fn local_status(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
    ) -> Response {
        if !remote.ip().is_loopback() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let st = node.state.lock().unwrap();
        let peers: Vec<serde_json::Value> = st
            .peers
            .values()
            .map(|p| serde_json::json!({"name": p.info.name, "platform": p.info.platform, "addr": p.info.addr, "online": p.online, "version": p.info.version}))
            .collect();
        Json(serde_json::json!({"me": node.me(), "clock": st.clock, "newest": st.newest, "peers": peers})).into_response()
    }

    pub fn router(node: Arc<Node>) -> Router {
        Router::new()
            .route("/v1/hello", get(hello))
            .route("/v1/newest", get(newest))
            .route("/v1/clip", post(clip))
            .route("/v1/give", post(give))
            .route("/v1/blob/{sha}", get(blob))
            .route("/local/send", post(local_send))
            .route("/local/status", get(local_status))
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .layer(middleware::from_fn_with_state(Arc::clone(&node), authed))
            .with_state(node)
    }

    /// Answers other devices on a listener until the task is dropped.
    pub async fn answer(node: Arc<Node>, listener: tokio::net::TcpListener) {
        answer_patiently(node, listener, PATIENCE).await
    }

    pub(super) async fn answer_patiently(node: Arc<Node>, listener: tokio::net::TcpListener, patience: Duration) {
        use axum::serve::ListenerExt;
        // Without this, the end of a reply waits for the other side to confirm its start.
        let listener = Patient(listener, patience).tap_io(|s| {
            let _ = s.io.set_nodelay(true);
        });
        let _ = axum::serve(listener, router(node).into_make_service_with_connect_info::<SocketAddr>()).await;
    }

    /// Runs a node: listens on the Tailscale address (moving when it changes, or waiting
    /// while Tailscale is off) and looks for a missing device every `every`. With `local`,
    /// also listens on 127.0.0.1 for the `tailclipd` CLI. Never returns.
    pub async fn run(node: Arc<Node>, every: Duration, local: bool) {
        run_asking(node, every, local, ask_tailscale).await
    }

    pub(super) async fn run_asking(node: Arc<Node>, every: Duration, local: bool, ask: fn() -> Result<Option<Tailnet>, NoAnswer>) {
        if local {
            let n = Arc::clone(&node);
            tokio::spawn(async move { listen(n, "127.0.0.1".into(), false).await });
        }
        let mut bound: Option<String> = None;
        let mut task: Option<tokio::task::JoinHandle<()>> = None;
        let (mut ask_all, mut again) = (false, false);
        let mut waits = ALONE.into_iter();
        loop {
            let (seen, asked) = (routes(), Instant::now());
            let answer = tokio::task::spawn_blocking(ask).await.unwrap_or(Err(NoAnswer));
            let ip = match &answer {
                Ok(net) => net.as_ref().and_then(|n| n.self_ip.clone()),
                // It is still where it was, as far as anyone knows, and the others can reach it there.
                Err(NoAnswer) => bound.clone(),
            };
            let no_answer = answer.is_err();
            let net = answer.ok().flatten();
            let moved = ip != bound;
            if moved {
                if let Some(t) = task.take() {
                    t.abort();
                }
                node.set_addr(ip.as_ref().map(|i| format!("{i}:{PORT}")).unwrap_or_default());
                if let Some(ip) = &ip {
                    let n = Arc::clone(&node);
                    let ip = ip.clone();
                    task = Some(tokio::spawn(async move { listen(n, ip, true).await }));
                } else {
                    log("Tailscale is off; waiting for it");
                }
                bound = ip;
            }
            let first = !no_answer && !node.asked.swap(true, std::sync::atomic::Ordering::Relaxed);
            let turned = node.silent.swap(no_answer, std::sync::atomic::Ordering::Relaxed) != no_answer;
            if moved || first || turned {
                let _ = node.events.send(Event::PeersChanged);
            }
            if moved || ask_all {
                waits = ALONE.into_iter();
            }
            let n = Arc::clone(&node);
            let _ = tokio::task::spawn_blocking(move || {
                if moved || ask_all || again && n.is_alone() {
                    n.catch_up();
                }
                n.discover_with(net, asked)
            })
            .await;
            let soon = waits.next().filter(|_| node.is_alone());
            again = soon.is_some();
            // Nobody can reach this computer until Tailscale's tool has named its address.
            let soon = soon.or((no_answer && bound.is_none()).then_some(every));
            ask_all = rest(&node, every, soon, seen).await;
        }
    }

    /// Waits for the next round, which comes after `soon`, or `every` while a device is missing. Ends
    /// early, with true, when everyone should be asked: the computer has been asleep (the time
    /// of day then jumps while this timer stands still), the network changed, or `look_now`.
    pub(super) async fn rest(node: &Node, every: Duration, soon: Option<Duration>, seen: [Option<std::net::IpAddr>; 2]) -> bool {
        const STEP: Duration = Duration::from_secs(5);
        let mut rested = Duration::ZERO;
        loop {
            let pause = soon.unwrap_or(if node.is_looking() || node.is_unreachable() { every } else { every.max(CALM) });
            if rested >= pause {
                return false;
            }
            let step = STEP.min(pause - rested);
            let before = std::time::SystemTime::now();
            tokio::select! {
                _ = tokio::time::sleep(step) => {}
                // Not right after a round, however often the app is opened.
                _ = node.look.notified(), if !rested.is_zero() => return true,
            }
            if before.elapsed().is_ok_and(|e| e > step + Duration::from_secs(20)) {
                log("back from sleep");
                return true;
            }
            if routes() != seen {
                log("the network changed");
                // Routes and addresses arrive one after another.
                tokio::time::sleep(Duration::from_secs(1)).await;
                return true;
            }
            rested += step;
        }
    }

    async fn listen(node: Arc<Node>, host: String, track_port: bool) {
        let Ok(addr) = format!("{host}:{PORT}").parse::<SocketAddr>() else { return };
        listen_on(node, addr, track_port).await
    }

    /// Listens on an address once it is there, however long that takes: a moment after
    /// Tailscale connects, or hours when Tailscale is switched off and still names its address.
    /// Giving up would leave a device that sends and never receives. `run` drops this task
    /// when the address changes.
    /// `track_port` is for the address the other devices call: only there does it matter that
    /// another program has the port.
    pub(super) async fn listen_on(node: Arc<Node>, addr: SocketAddr, track_port: bool) {
        let mut said = false;
        let note_port = |taken: bool| {
            if track_port && node.port_taken.swap(taken, std::sync::atomic::Ordering::Relaxed) != taken {
                let _ = node.events.send(Event::PeersChanged);
            }
        };
        loop {
            match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => {
                    note_port(false);
                    log(format!("listening on {addr}"));
                    return answer(node, l).await;
                }
                Err(e) => {
                    note_port(e.kind() == std::io::ErrorKind::AddrInUse);
                    // Said once, however long it goes on.
                    if !std::mem::replace(&mut said, true) {
                        log(format!("can't listen on {addr} yet: {e}"));
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(stamp: u64, origin: &str) -> Clip {
        Clip {
            id: format!("{stamp}{origin}"),
            origin: origin.into(),
            origin_name: origin.into(),
            stamp,
            kind: "text".into(),
            text: Some("x".into()),
            html: None,
            name: None,
            mime: None,
            size: 1,
            sha256: String::new(),
            created_at: String::new(),
            items: None,
            to: None,
        }
    }

    #[test]
    fn newer_is_stamp_then_origin() {
        assert!(clip(2, "a").is_newer_than(Some(&clip(1, "z"))));
        assert!(!clip(1, "z").is_newer_than(Some(&clip(2, "a"))));
        assert!(clip(2, "b").is_newer_than(Some(&clip(2, "a"))));
        assert!(!clip(2, "a").is_newer_than(Some(&clip(2, "a"))));
        assert!(clip(1, "a").is_newer_than(None));
    }

    #[test]
    fn request_token_matches_the_spec() {
        // HMAC-SHA256(key = bytes 0..32, "tailclip-p2p-v1 request"); the same vector is in
        // macos/Tests/TailClipTests/ProtocolTests.swift.
        let key = GroupKey((0u8..32).collect::<Vec<_>>().try_into().unwrap());
        assert_eq!(key.request_token(), "641d4c068f0248a04b8c7afd2fff0447a06cd9304daebc8b8cbd9b011a964b90");
    }

    #[test]
    fn tick_never_goes_back() {
        let far_future = u64::MAX / 2;
        assert_eq!(tick(far_future), far_future + 1);
        let a = tick(0);
        assert!(tick(a) > a);
        assert_eq!(tick(u64::MAX), u64::MAX);
    }

    #[test]
    fn file_names_from_peers_stay_in_their_folder() {
        for windows in [false, true] {
            assert_eq!(safe_name("report.pdf", windows), "report.pdf");
            assert_eq!(safe_name("../../.ssh/authorized_keys", windows), "authorized_keys");
            assert_eq!(safe_name("/etc/passwd", windows), "passwd");
            assert_eq!(safe_name("Müller – 請求書.pdf", windows), "Müller – 請求書.pdf");
            // Joined by, and parted by, a character that can't be seen.
            for name in ["👨\u{200d}👩\u{200d}👧 trip.png", "می\u{200c}خواهم.txt"] {
                assert_eq!(safe_name(name, windows), name);
            }
            assert_eq!(safe_name("invoice\u{202e}fdp.exe", windows), "invoice_fdp.exe");
            assert_eq!(safe_name("a\u{200b}b\u{2066}c\u{feff}d\u{0}.txt", windows), "a_b_c_d_.txt");
            for bad in ["", "..", ".", "dir/", "../.."] {
                assert_eq!(safe_name(bad, windows), "clip", "{bad:?}");
            }
            let long = safe_name(&format!("{}.pdf", "é".repeat(300)), windows);
            assert!(long.len() <= 200 && long.ends_with(".pdf"));
        }
        // Fine on a Mac, refused by Windows.
        assert_eq!(safe_name("Notes 12:30?.txt", true), "Notes 12_30_.txt");
        assert_eq!(safe_name("Notes 12:30?.txt", false), "Notes 12:30?.txt");
        assert_eq!(safe_name(r"..\..\evil.exe", true), "evil.exe");
        assert_eq!(safe_name("aux.txt", true), "_aux.txt");
        assert_eq!(safe_name("com1", true), "_com1");
        assert_eq!(safe_name("LPT².txt", true), "_LPT².txt");
        assert_eq!(safe_name("conin$", true), "_conin$");
        assert_eq!(safe_name("com10.txt", true), "com10.txt");
        assert_eq!(safe_name("command.txt", true), "command.txt");
        assert_eq!(safe_name("trailing. ", true), "trailing");
    }

    #[test]
    fn previews_are_short_and_on_one_line() {
        let text = |t: &str| Clip { text: Some(t.into()), ..clip(1, "a") };
        assert_eq!(preview(&text("two\nlines")), "two lines");
        assert_eq!(preview(&text(&"é".repeat(40))), "é".repeat(40));
        assert_eq!(preview(&text(&"é".repeat(41))), "é".repeat(40) + "…");
        assert_eq!(preview(&Clip { text: None, ..clip(1, "a") }), "");
        assert_eq!(one_line(&text(" \n two\t lines \n")), "two lines");
        assert_eq!(one_line(&text(&"é".repeat(8_000))), "é".repeat(200));
        assert_eq!(one_line(&text(&" ".repeat(8_000))), "Blank text");
        assert_eq!(one_line(&Clip { text: None, name: Some("a.png".into()), ..clip(1, "a") }), "a.png");
        assert_eq!(one_line(&Clip { text: None, ..clip(1, "a") }), "File");
    }

    /// The Mac and Android tests go through the same lists.
    #[test]
    fn only_a_web_address_alone_is_a_link() {
        let text = |t: &str| Clip { text: Some(t.into()), ..clip(1, "a") };
        for t in ["https://example.com", "http://example.com:8080/a?b=c&d=%20#e", "HTTPS://Example.com/", "https://münchen.example/straße", "https://[2001:db8::1]/", "https://example.com/a|b"] {
            assert_eq!(link(&text(t)), Some(t));
            assert_eq!(link(&text(&format!(" {t}\r\n"))), Some(t));
        }
        for t in [
            "", " ", "https://", "https:///etc", "https://?a", "example.com", "www.example.com", "see https://example.com", "https://example.com and more",
            "https://example.com\nhttps://example.org", "ftp://example.com", "file:///etc/passwd", "javascript://example.com/%0aalert(1)", "ms-settings://x",
            "https://example.com/\" --flag", "https://example.com/\"--flag", "https://example.com/<b>", "https://example.com\\x", "https://example.com/\u{0}",
        ] {
            assert_eq!(link(&text(t)), None, "{t}");
        }
        assert_eq!(link(&text(&format!("https://example.com/{}", "a".repeat(9_000)))), None);
        assert_eq!(link(&Clip { text: None, name: Some("https://example.com".into()), ..clip(1, "a") }), None);
    }

    /// A node with nobody around, in a folder of its own.
    fn alone() -> (Arc<Node>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        (Node::open_in(dir.clone(), GroupKey::generate(), "A".into()), dir)
    }

    #[test]
    fn recent_clips_are_the_last_fifty_each_once() {
        let (node, dir) = alone();
        let lines = || node.recent().into_iter().map(|c| c.line).collect::<Vec<_>>();
        assert!(node.recent().is_empty());
        for i in 1..=52 {
            node.new_text_clip(format!("copy {i}"));
        }
        assert_eq!(lines(), (3..=52).rev().map(|i| format!("copy {i}")).collect::<Vec<_>>());

        // The same thing again moves to the top, from here or from another device.
        node.new_text_clip("copy 5".into());
        assert_eq!(lines()[..3], ["copy 5", "copy 52", "copy 51"]);
        let theirs = Clip { stamp: u64::MAX / 2, text: Some("copy 11".into()), sha256: sha256_hex(b"copy 11"), ..clip(1, "b") };
        assert!(node.accept(theirs.clone(), "received"));
        assert_eq!(lines()[..3], ["copy 11", "copy 5", "copy 52"]);
        assert_eq!(node.recent()[0].origin_name, "b");
        // An older clip that arrives late was turned down, so it isn't one of them.
        assert!(!node.accept(Clip { stamp: 1, text: Some("late".into()), sha256: sha256_hex(b"late"), ..theirs }, "received"));
        assert_eq!(lines().len(), KEEP_RECENT);

        // Copied again, it's the newest everywhere, and this device's.
        let again = node.new_clip_again(node.recent_clip(&sha256_hex(b"copy 7")).unwrap());
        assert_eq!((again.text.as_deref(), &again.origin), (Some("copy 7"), &node.me().id));
        assert!(again.stamp > u64::MAX / 2);
        assert_eq!(node.newest(), Some(again));
        assert_eq!(lines()[..2], ["copy 7", "copy 11"]);
        assert_eq!(lines().len(), KEEP_RECENT);

        // Never on disk, and down to the newest when cleared.
        node.flush();
        let state = fs::read_to_string(dir.join("state.json")).unwrap();
        let newest = fs::read_to_string(dir.join("newest.json")).unwrap();
        assert!(!state.contains("copy 7") && !state.contains("copy 11"), "{state}");
        assert!(newest.contains("copy 7") && !newest.contains("copy 11"), "{newest}");
        node.clear_recent(&dir);
        assert_eq!(lines(), ["copy 7"]);
        assert_eq!(node.recent_clip(&sha256_hex(b"copy 11")), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn what_was_cleared_is_gone_for_the_others_too() {
        let (node, dir) = alone();
        let blobs = dir.join("blobs");
        fs::create_dir_all(&blobs).unwrap();
        let theirs = |stamp, data: &[u8]| {
            fs::write(blobs.join(sha256_hex(data)), data).unwrap();
            let clip = Clip { id: sha256_hex(data), origin: "b".into(), stamp, ..Clip::file("file", "f".into(), "x/y".into(), sha256_hex(data), data.len() as u64) };
            assert!(node.accept(clip.clone(), "received") && node.fetch_blob(&clip, &blobs).is_some());
            clip.sha256
        };
        let old = theirs(1, b"old");
        // The user's own file, and one from before a restart: that isn't in the list.
        let mine = dir.join("mine.txt");
        fs::write(&mine, "mine").unwrap();
        let copied = node.new_file_clip("file", &mine, "mine.txt".into(), "text/plain".into()).unwrap();
        let (before, coming) = (blobs.join(sha256_hex(b"before")), blobs.join(sha256_hex(b"coming")));
        fs::write(&before, "before").unwrap();
        fs::File::options().write(true).open(&before).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(120)).unwrap();
        // Written, and about to be sent.
        fs::write(&coming, "coming").unwrap();
        // Half of a file that nobody waits for, and one that still arrives.
        let part = |name: String| {
            fs::write(blobs.join(&name), "half").unwrap();
            blobs.join(name)
        };
        let (left, arriving) = (part(format!("{old}.part")), part(format!("{}.0123.part", "ab".repeat(32))));
        // For the group, and one for this device only that came since: both are still in use.
        let shared = theirs(copied.stamp + 1, b"shared");
        let given = Clip { stamp: copied.stamp + 2, ..Clip::file("file", "g".into(), "x/y".into(), sha256_hex(b"given"), 5) };
        fs::write(blobs.join(&given.sha256), "given").unwrap();
        node.accept_given(given.clone());
        assert!(node.fetch_blob(&given, &blobs).is_some());
        assert!([&old, &copied.sha256, &shared, &given.sha256].iter().all(|sha| node.offered(sha).is_some()));

        node.clear_recent(&blobs);
        assert_eq!([&old, &copied.sha256, &shared, &given.sha256].map(|sha| node.offered(sha).is_some()), [false, false, true, true]);
        let end = Instant::now() + Duration::from_secs(20);
        while (blobs.join(&old).exists() || before.exists() || left.exists()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut stay = [coming, arriving, blobs.join(&shared), blobs.join(&given.sha256)];
        let mut there: Vec<_> = fs::read_dir(&blobs).unwrap().map(|e| e.unwrap().path()).collect();
        stay.sort();
        there.sort();
        assert_eq!(there, stay);
        assert_eq!(fs::read(&mine).unwrap(), b"mine", "the user's own file");
        // Nor after a restart.
        node.flush();
        let again = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        assert!(again.offered(&copied.sha256).is_none() && again.offered(&shared).is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn one_recent_clip_can_be_removed() {
        let (node, dir) = alone();
        let blobs = dir.join("blobs");
        fs::create_dir_all(&blobs).unwrap();
        let lines = || node.recent().iter().map(|c| c.line.clone()).collect::<Vec<_>>();
        let file = |stamp, data: &str| {
            let sha = sha256_hex(data.as_bytes());
            fs::write(blobs.join(&sha), data).unwrap();
            Clip { id: data.into(), origin: "b".into(), stamp, ..Clip::file("file", data.into(), "x/y".into(), sha, data.len() as u64) }
        };
        let (secret, other) = (file(1, "secret.pdf"), file(2, "other.pdf"));
        for c in [&secret, &other] {
            assert!(node.accept(c.clone(), "received") && node.fetch_blob(c, &blobs).is_some());
        }
        // The user's own file is only forgotten.
        let mine = dir.join("mine.txt");
        fs::write(&mine, "mine").unwrap();
        let mine_sha = node.new_file_clip("file", &mine, "mine.txt".into(), "text/plain".into()).unwrap().sha256;
        for text in ["password", "address", "newest"] {
            node.new_text_clip(text.into());
        }
        let sha = |s: &str| sha256_hex(s.as_bytes());
        assert!(node.pin(&sha("address"), true));

        for (stays, why) in [(sha("newest"), "the newest"), (sha("address"), "pinned"), (sha("nothing"), "not there")] {
            assert!(!node.can_remove(&stays) && !node.remove_recent(&stays, &blobs), "{why}");
        }
        for gone in [&sha("password"), &secret.sha256, &mine_sha] {
            assert!(node.can_remove(gone) && node.remove_recent(gone, &blobs));
            assert!(!node.remove_recent(gone, &blobs), "it is gone already");
        }
        assert_eq!(lines(), ["newest", "address", "other.pdf"]);
        assert!(node.find("password").is_empty());
        assert_eq!([&secret.sha256, &mine_sha, &other.sha256].map(|s| node.offered(s).is_some()), [false, false, true]);
        let end = Instant::now() + Duration::from_secs(20);
        while blobs.join(&secret.sha256).exists() {
            assert!(Instant::now() < end, "its copy is still there");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(blobs.join(&other.sha256).exists() && mine.exists());
        // Unpinned, it can go. Copied or received again, a clip is back.
        assert!(node.pin(&sha("address"), false) && node.remove_recent(&sha("address"), &blobs));
        node.new_text_clip("password".into());
        assert_eq!(lines(), ["password", "newest", "other.pdf"]);

        // The group's newest leaves the list, but the others can still have it.
        let shared = file(u64::MAX / 2, "shared");
        assert!(node.accept(shared.clone(), "received") && node.fetch_blob(&shared, &blobs).is_some());
        node.accept_given(Clip { id: "g".into(), origin: "b".into(), stamp: 1, ..Clip::text("for me".into()) });
        assert!(node.remove_recent(&shared.sha256, &blobs));
        assert_eq!(lines()[..2], ["for me", "password"]);
        assert!(node.hello().newest.unwrap().sha256 == shared.sha256 && node.offered(&shared.sha256).is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_clip_that_is_removed_while_its_file_is_read_is_not_offered_again() {
        let (node, dir) = alone();
        let blobs = dir.join("blobs");
        fs::create_dir_all(&blobs).unwrap();
        // It takes a while to read, but no space.
        let (large, size) = (dir.join("large"), 400_000_000);
        fs::File::create(&large).unwrap().set_len(size).unwrap();
        let sha = sha256_file(&large).unwrap().0;
        let copy = blobs.join(&sha);
        fs::rename(&large, &copy).unwrap();
        fs::File::options().append(true).open(&copy).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(120)).unwrap();
        let clip = Clip { id: "l".into(), origin: "b".into(), stamp: 1, ..Clip::file("file", "l".into(), "x/y".into(), sha.clone(), size) };
        assert!(node.accept(clip.clone(), "received"));
        node.new_text_clip("newer".into());
        let reading = std::thread::spawn({
            let (node, clip, blobs) = (Arc::clone(&node), clip.clone(), blobs.clone());
            move || node.fetch_blob(&clip, &blobs)
        });
        let end = Instant::now() + Duration::from_secs(20);
        while node.coming.lock().unwrap().is_empty() {
            assert!(Instant::now() < end && !reading.is_finished());
            std::thread::yield_now();
        }
        assert!(node.remove_recent(&sha, &blobs));
        assert_eq!(reading.join().unwrap(), None);
        assert!(node.offered(&sha).is_none());
        // Nor where it was moved to just then.
        let saved = dir.join("saved");
        fs::write(&saved, "saved").unwrap();
        node.moved(&sha, &saved);
        assert!(node.offered(&sha).is_none());
        while copy.exists() {
            assert!(Instant::now() < end, "its copy is still there");
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_clip_that_was_removed_just_before_is_not_made_fetched_or_sent_again() {
        let (node, dir) = alone();
        let blobs = dir.join("blobs");
        let known = [dir.join("a.txt"), dir.join("b.txt")];
        known.iter().for_each(|f| fs::write(f, "packed").unwrap());
        let made = bundle::pack(&known, &blobs).unwrap().unwrap();
        fs::remove_file(&made.path).unwrap();
        let (sha, copy) = (made.sha256, made.path);
        let together = Clip { id: "p".into(), origin: "b".into(), stamp: 1, items: Some(2), ..Clip::file("file", made.name, "application/zip".into(), sha.clone(), made.size) };
        let alone = Clip { id: "a".into(), origin: "b".into(), stamp: 2, ..Clip::file("file", "a.txt".into(), "text/plain".into(), sha256_hex(b"packed"), 6) };
        let nothing_is_left = || fs::read_dir(&blobs).unwrap().next().is_none();
        for clip in [&together, &alone] {
            assert!(node.accept(clip.clone(), "received"));
        }
        let newer = node.new_text_clip("newer".into());
        // They are in the list: other devices get them from where they were copied from.
        for (clip, file) in [(&together, &copy), (&alone, &known[0])] {
            assert_eq!(node.fetch_listed(clip, &known, &blobs).as_ref(), Some(file));
            assert_eq!(node.offered(&clip.sha256).as_ref(), Some(file));
            assert_eq!(node.fetch_listed(clip, &[], &blobs).as_ref(), Some(file), "it is held");

            assert!(node.remove_recent(&clip.sha256, &blobs));
            let end = Instant::now() + Duration::from_secs(20);
            while copy.exists() {
                assert!(Instant::now() < end, "its copy is still there");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(node.fetch_listed(clip, &known, &blobs), None);
            // Nor if it was removed while it was read or packed.
            assert_eq!(node.hold_again(&AtomicBool::new(true), clip, &known, &blobs), None);
            assert!(node.offered(&clip.sha256).is_none() && nothing_is_left());
            assert_eq!(node.listed_clip_again(clip.clone()), None);
        }
        assert!(known.iter().all(|f| f.exists()), "what was copied stays where it is");
        fs::write(&copy, "packed").unwrap();
        assert_eq!(node.fetch_listed(&together, &[], &blobs), None);
        assert!(node.offered(&sha).is_none());
        assert_eq!(node.newest().unwrap().id, newer.id);
        fs::remove_file(&copy).unwrap();

        // Received once more, it is as good as new.
        assert!(node.accept(Clip { id: "q".into(), stamp: newer.stamp + 1, ..together.clone() }, "received"));
        node.new_text_clip("newer still".into());
        assert_eq!(node.fetch_listed(&together, &known, &blobs).as_ref(), Some(&copy));
        let sent = node.listed_clip_again(together).unwrap();
        assert!(sent.sha256 == sha && sent.origin == node.me().id && node.newest().unwrap().id == sent.id);
        assert_eq!(node.offered(&sha), Some(copy));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_older_file_is_found_where_it_was_copied_from() {
        let (node, dir) = alone();
        let blobs = dir.join("blobs");
        let copied = |name: &str| {
            fs::write(dir.join(name), name).unwrap();
            node.new_file_clip("file", &dir.join(name), name.into(), "x/y".into()).unwrap()
        };
        let (photos, notes) = ([dir.join("Photos")], [dir.join("notes")]);
        fs::create_dir(&photos[0]).unwrap();
        fs::write(photos[0].join("sea.png"), "sea").unwrap();
        let alone = copied("notes");
        let made = bundle::pack(&photos, &blobs).unwrap().unwrap();
        let copy = made.path.clone();
        let together = node.copied_here(Clip { items: Some(1), ..Clip::file("file", made.name, "application/zip".into(), made.sha256.clone(), made.size) });
        node.keep_copied(&made.sha256, &copy);
        let many_others = || {
            (0..KEEP_BLOBS).for_each(|i| drop(copied(&i.to_string())));
            let _ = fs::remove_file(&copy);
        };
        many_others();
        for (clip, known, file) in [(&alone, &notes, &notes[0]), (&together, &photos, &copy)] {
            assert_eq!(node.offered(&clip.sha256), None);
            assert_eq!(node.fetch_listed(clip, &[], &blobs), None);
            assert_eq!(node.fetch_listed(clip, known, &blobs).as_ref(), Some(file));
            assert_eq!(node.offered(&clip.sha256).as_ref(), Some(file), "the others can get it again");
        }
        // Not if it has changed since.
        many_others();
        fs::write(&notes[0], "other").unwrap();
        fs::write(photos[0].join("sea.png"), "other").unwrap();
        for (clip, known) in [(&alone, &notes), (&together, &photos)] {
            assert_eq!(node.fetch_listed(clip, known, &blobs), None);
            assert_eq!(node.offered(&clip.sha256), None);
        }
        assert!(fs::read_dir(&blobs).unwrap().next().is_none(), "nothing that was packed stays");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_given_clip_stays_here_and_the_group_goes_on() {
        let (node, dir) = alone();
        let mut events = node.events.subscribe();
        let ids = |n: &Node| n.recent().iter().map(|c| c.line.clone()).collect::<Vec<_>>();
        let text = |stamp, s: &str| Clip { id: s.into(), origin: "b".into(), stamp, ..Clip::text(s.into()) };
        assert!(node.accept(text(10, "for all"), "received"));
        // From a device whose clock is behind: it was meant for this one, so it counts all the same.
        node.accept_given(text(5, "for me"));
        node.accept_given(text(5, "for me"));
        let given = node.newest().unwrap();
        assert_eq!((given.id.as_str(), given.stamp, given.to.as_deref()), ("for me", 11, Some(node.me().id.as_str())));
        assert_eq!(ids(&node), ["for me", "for all"]);
        // Nobody else hears of it, and it isn't on the disk.
        node.flush();
        assert_eq!(node.hello().newest.unwrap().id, "for all");
        let state_disk = fs::read_to_string(dir.join("state.json")).unwrap();
        let newest_disk = fs::read_to_string(dir.join("newest.json")).unwrap();
        assert!(!state_disk.contains("for all") && !state_disk.contains("for me"));
        assert!(newest_disk.contains("for all") && !newest_disk.contains("for me"));

        // One from before it is news to the group, but not for the clipboard.
        assert!(!node.accept(text(9, "old"), "received"));
        assert!(node.accept(text(11, "a"), "received"), "newer than the group's, if not than the given one");
        assert_eq!(node.hello().newest.unwrap().id, "a");
        // The next one takes over, and a copy of the given one is for everyone.
        assert!(node.accept(text(12, "next"), "received"));
        assert_eq!((node.newest().unwrap().id, node.state.lock().unwrap().behind.clone()), ("next".into(), None));
        let again = node.new_clip_again(given);
        assert_eq!((again.to.clone(), node.hello().newest), (None, Some(again)));
        let mut received = vec![];
        while let Ok(e) = events.try_recv() {
            if let Event::Received(c) = e {
                received.push(c.id);
            }
        }
        assert_eq!(received, ["for all", "for me", "next"], "each once, and not the one that came too late");
    }

    #[test]
    fn a_copy_that_took_long_goes_to_the_group_unless_the_group_has_a_newer_one() {
        let (node, _) = alone();
        let text = |stamp, s: &str| Clip { id: s.into(), origin: "b".into(), stamp, ..Clip::text(s.into()) };
        node.accept(text(10, "before"), "received");
        let copied = node.stamp_now();
        // While it was read, a phone gave this device something. The others don't know of that.
        node.accept_given(text(1, "given"));
        let sent = node.new_clip_since(copied, Clip::text("slow".into()), None).expect("news for the others");
        assert_eq!(node.newest().unwrap().id, "given", "the clipboard keeps what came last");
        assert_eq!(node.hello().newest, Some(sent));

        // Here the group has gone on too.
        let copied = node.stamp_now();
        node.accept(text(copied + 1, "from b"), "received");
        node.accept_given(text(1, "given too"));
        assert_eq!(node.new_clip_since(copied, Clip::text("slower".into()), None), None);
        assert_eq!((node.newest().unwrap().id, node.hello().newest.unwrap().id), ("given too".into(), "from b".into()));
        assert_eq!(node.recent().iter().map(|c| c.line.as_str()).collect::<Vec<_>>(), ["given too", "slower", "from b", "given", "slow", "before"]);
    }

    #[test]
    fn a_clip_is_found_by_its_words() {
        let (node, dir) = alone();
        node.new_hashed_file_clip("file", &dir.join("f"), "Übersicht 2026.pdf".into(), String::new(), "ab".repeat(32), 1);
        node.new_text_clip("Dear Sam,\n\nthe second OPTION works for us.".into());
        node.new_text_clip(format!("{}needle", "x".repeat(10_000)));
        let find = |words: &str| node.find(words).into_iter().map(|c| c.line).collect::<Vec<_>>();
        assert_eq!(find("option sam"), ["Dear Sam, the second OPTION works for us."]);
        assert_eq!(find("option bob"), [""; 0]);
        assert_eq!(find("ÜBERSICHT .pdf"), ["Übersicht 2026.pdf"]);
        assert_eq!(find("needle"), [""; 0], "too far into a long text");
        assert_eq!(find(" ").len(), 3);
        // "İstanbul", and an s in the middle of a word that a Greek keyboard has as one at its end.
        for (text, words) in [("İSTANBUL Isparta", "istanbul ısparta"), ("I\u{307}stanbul", "istanbul"), ("istanbul", "İST"), ("Isparta", "ıs"), ("οδος", "ΟΔΟΣ"), ("ΟΔΟΣ", "οδοσ"), ("οδοσήμανση", "ΟΔΟΣ"), ("Straße", "STRAẞE"), ("👍🏽 नमस्ते", "👍 नमस")] {
            assert!(node.new_text_clip(text.into()).has(words), "{words}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn text_takes_its_formatting_along() {
        let (node, dir) = alone();
        let copy = |text: &str, html: &str| node.copied_here(Clip::rich(text.into(), Some(html.into())));
        let c = copy("bold", "<b>bold</b>");
        assert_eq!(c.html.as_deref(), Some("<b>bold</b>"));
        // The same text is the same clip, formatted or not.
        assert_eq!(c.sha256, Clip::text("bold".into()).sha256);
        assert_eq!(copy("plain", "").html, None);
        assert_eq!(node.new_clip_again(node.recent_clip(&c.sha256).unwrap()).html, c.html);
        // Too much of it: the text alone, which is what matters.
        assert_eq!(copy("short", &"x".repeat(MAX_HTML + 1)).html, None);
        assert_eq!(copy(&"x".repeat(MAX_RICH_TEXT + 1), "<b>x</b>").html, None);
        // A device that doesn't know about it, or has none, leaves it out.
        assert!(!String::from_utf8(clip_json(&Clip::text("x".into()))).unwrap().contains("html"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn what_took_long_to_pack_is_as_old_as_its_copy() {
        let (node, dir) = alone();
        let copied = node.stamp_now();
        assert!(node.accept(clip(node.stamp_now(), "phone"), "received"), "copied there meanwhile");
        assert_eq!(node.new_clip_since(copied, Clip::text("old".into()), None), None);
        assert_eq!(node.newest().unwrap().origin, "phone");
        assert_eq!(node.recent()[1].line, "old", "not lost");
        // Another device's clock may be far ahead of this one's.
        assert!(node.accept(clip(tick(0) + 3_600_000, "phone"), "received"));
        let copied = node.stamp_now();
        let c = node.new_clip_since(copied, Clip::text("new".into()), None).unwrap();
        assert_eq!((c.stamp, node.newest()), (copied, Some(c)));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pinned_text_stays_in_the_list_and_after_a_restart() {
        let (node, dir) = alone();
        let lines = |n: &Node| n.recent().iter().map(|c| format!("{}{}", if c.pinned { "*" } else { "" }, c.line)).collect::<Vec<_>>();
        let sha = |s: &str| sha256_hex(s.as_bytes());
        for text in ["address", "one", "reply", "two"] {
            node.new_clip_again(Clip::text(text.into()));
        }
        assert!(node.pin(&sha("address"), true) && node.pin(&sha("reply"), true) && node.pin(&sha("reply"), true));
        assert_eq!(lines(&node), ["two", "*address", "*reply", "one"]);
        // Copied again it is the newest, and back in its place after the next copy.
        node.new_clip_again(node.recent_clip(&sha("reply")).unwrap());
        assert_eq!(lines(&node), ["*reply", "*address", "two", "one"]);
        node.new_clip_again(Clip::text("three".into()));
        assert_eq!(lines(&node), ["three", "*address", "*reply", "two", "one"]);
        assert_eq!(node.find("re").len(), 3);
        node.clear_recent(&std::env::temp_dir().join("tailclip-test-none"));
        for i in 0..60 {
            node.new_clip_again(Clip::text(format!("later {i}")));
        }
        assert_eq!(lines(&node)[..3], ["later 59", "*address", "*reply"]);

        node.flush();
        let again = Node::open_in(dir.clone(), node.key.clone(), "a".into());
        assert_eq!(lines(&again), ["later 59", "*address", "*reply"]);
        assert!(again.pin(&sha("address"), false));
        assert_eq!(lines(&again), ["later 59", "*reply", "address"], "it goes back among the others");

        // Only texts, not too long, and not too many.
        assert!(!again.pin("no such clip", true));
        again.new_clip_again(Clip::text("x".repeat(MAX_PINNED_TEXT + 1)));
        assert!(!again.recent()[0].can_pin && !again.pin(&again.recent()[0].sha256, true));
        for i in 0..MAX_PINNED {
            again.new_clip_again(Clip::text(format!("p{i}")));
            assert_eq!(again.pin(&sha(&format!("p{i}")), true), i < MAX_PINNED - 1);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn recent_texts_hold_four_megabytes_at_most() {
        let (node, dir) = alone();
        let sizes = || {
            let st = node.state.lock().unwrap();
            st.newest.iter().chain(&st.older).map(|c| c.size).collect::<Vec<_>>()
        };
        let copy = |size: usize| node.new_text_clip("x".repeat(size));
        node.new_hashed_file_clip("file", &dir.join("f"), "f".into(), String::new(), "ab".repeat(32), 100_000_000);
        copy(1_000_000);
        copy(2_000_000);
        copy(1_000_001);
        // The oldest text goes; a file's own size is not in memory and doesn't count.
        assert_eq!(sizes(), [1_000_001, 2_000_000, 100_000_000]);
        copy(8_000_000);
        assert_eq!(sizes(), [8_000_000, 100_000_000], "the newest stays, whatever its size");
        copy(10);
        assert_eq!(sizes(), [10, 100_000_000], "and is too much once it isn't the newest");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_from_before_1970_can_be_copied() {
        let (node, dir) = alone();
        let file = dir.join("old.txt");
        fs::write(&file, "old").unwrap();
        fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::UNIX_EPOCH - Duration::from_secs(86_400)).unwrap();
        let clip = node.new_file_clip("file", &file, "old.txt".into(), "text/plain".into()).unwrap();
        assert_eq!(node.local_blob(&clip, &dir), Some(file.clone()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn files_come_along_only_once_the_app_says_so() {
        let (node, dir) = alone();
        let took = |n: &Node| {
            let clip = Clip { stamp: n.state.lock().unwrap().clock + 1, ..Clip::file("file", "f".into(), String::new(), sha256_hex(b"f"), 1) };
            n.stage(&clip, b"f").is_some()
        };
        assert_eq!((node.accepts().as_str(), took(&node)), ("deflate", false));
        node.take_files(u64::MAX, &dir.join("files"));
        assert_eq!((node.accepts().as_str(), took(&node)), ("deflate, file=1000000", true));
        node.take_files(0, &dir);
        assert_eq!((node.accepts().as_str(), took(&node)), ("deflate", false));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_that_changed_since_is_not_handed_out_as_the_copy() {
        let (node, dir) = alone();
        let (file, blobs) = (dir.join("notes.txt"), dir.join("blobs"));
        fs::write(&file, "first").unwrap();
        let clip = node.new_file_clip("file", &file, "notes.txt".into(), "text/plain".into()).unwrap();
        let listed = |n: &Node| n.blobs.lock().unwrap().iter().any(|b| b.sha == clip.sha256);
        assert_eq!(node.fetch_blob(&clip, &blobs), Some(file.clone()));
        assert_eq!(node.offered(&clip.sha256), Some(file.clone()));
        // Whatever the clock of the disk says.
        let saved = |text: &str, later: u64| {
            fs::write(&file, text).unwrap();
            fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::SystemTime::now() + Duration::from_secs(later)).unwrap();
        };
        saved("edits", 5);
        assert_eq!(node.offered(&clip.sha256), None);
        saved("first", 10);
        // It has to be read for that, which nobody waits for.
        let mut there = false;
        for _ in 0..200 {
            there = node.offered(&clip.sha256).is_some();
            if there {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(there, "as it was");
        node.save_soon();
        node.flush();
        saved("other", 15);
        let again = Node::open_in(dir.clone(), node.key.clone(), "a".into());
        assert_eq!(again.offered(&clip.sha256), None, "edited while the app wasn't running");
        fs::write(&file, "other").unwrap();
        assert_eq!(node.fetch_blob(&clip, &blobs), None);
        assert!(!listed(&node), "nor offered to others");
        // One that is in the blob folder is found there, whatever the list says.
        fs::create_dir_all(&blobs).unwrap();
        fs::write(blobs.join(&clip.sha256), "first").unwrap();
        assert_eq!(node.fetch_blob(&clip, &blobs), Some(blobs.join(&clip.sha256)));
        assert!(listed(&node));
        let _ = fs::remove_dir_all(dir);
    }

    /// Connecting has a limit of its own, and most copies also go to some device that is away.
    #[test]
    fn a_device_is_only_asked_on_the_side_once_it_has_taken_the_clip() {
        let (node, dir) = alone();
        // On a Mac, nothing answers there, not even with a no.
        node.learn(PeerInfo { id: "b".into(), name: "B".into(), platform: "linux".into(), addr: "127.0.0.2:9".into(), version: String::new() }, true);
        let clip = node.new_text_clip("short".into());
        let sending = std::thread::spawn({
            let node = Arc::clone(&node);
            move || node.push_all(&clip)
        });
        while !sending.is_finished() {
            assert!(node.awaited.lock().unwrap().is_empty());
            std::thread::sleep(Duration::from_millis(10));
        }
        // One that takes it and says nothing is, by one thread for all, which ends after them.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        node.learn(PeerInfo { id: "b".into(), name: "B".into(), platform: "linux".into(), addr, version: String::new() }, true);
        let sending = std::thread::spawn({
            let (node, clip) = (Arc::clone(&node), node.newest().unwrap());
            move || node.push_all(&clip)
        });
        let (clip, _) = listener.accept().unwrap();
        let since = Instant::now();
        let (hello, _) = listener.accept().unwrap();
        assert!(since.elapsed() > QUIET / 2, "{:?}", since.elapsed());
        drop((clip, hello));
        drop(listener);
        sending.join().unwrap();
        while !node.awaited.lock().unwrap().is_empty() {
            assert!(since.elapsed() < Duration::from_secs(40), "still looked after");
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_made_while_an_older_one_is_read_is_still_handed_out() {
        let (node, dir) = alone();
        let (edited, copy) = (dir.join("edited.mov"), dir.join("copy.mov"));
        let size = 1_000_000_000;
        fs::File::create(&edited).unwrap().set_len(size).unwrap();
        fs::write(&copy, "x").unwrap();
        let clip = Clip::file("file", "film.mov".into(), String::new(), sha256_hex(b"film"), size);
        node.hold(&clip.sha256, &edited, Some((size, 1)), true);
        // Reading a file that was edited since takes a while.
        let reading = std::thread::spawn({
            let (node, clip, dir) = (Arc::clone(&node), clip.clone(), dir.join("blobs"));
            move || node.local_blob(&clip, &dir)
        });
        std::thread::sleep(Duration::from_millis(50));
        node.keep_copied(&clip.sha256, &copy);
        reading.join().unwrap();
        assert_eq!(node.offered(&clip.sha256), Some(copy));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_nobody_wrote_to_is_not_read_again() {
        let (node, dir) = alone();
        let file = dir.join("film.mov");
        fs::write(&file, "first").unwrap();
        let clip = node.new_file_clip("file", &file, "film.mov".into(), "video/mp4".into()).unwrap();
        let then = fs::metadata(&file).unwrap().modified().unwrap();
        let again = |n: &Node, text: &str, later: u64| {
            fs::write(&file, text).unwrap();
            fs::File::options().write(true).open(&file).unwrap().set_modified(then + Duration::from_secs(later)).unwrap();
            n.local_blob(&clip, &dir).is_some()
        };
        // Reading it is the only way to tell, and there is no reason to: its time and size say it is the same.
        assert!(again(&node, "other", 0));
        node.flush();
        let after = Node::open_in(dir.clone(), node.key.clone(), "a".into());
        assert!(again(&after, "other", 0), "nor after a restart");
        assert!(again(&after, "first", 5), "saved again as it was");
        assert!(again(&after, "other", 5), "and that was noted");
        assert!(!again(&after, "other", 10));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn what_is_copied_gets_to_the_disk_by_itself() {
        let (node, dir) = alone();
        let (newest, key) = (dir.join("newest.json"), node.key.clone());
        let end = Instant::now() + Duration::from_secs(10);
        node.new_text_clip("a copy".into());
        while !fs::read_to_string(&newest).is_ok_and(|s| s.contains("a copy")) {
            assert!(Instant::now() < end, "never written");
            std::thread::sleep(Duration::from_millis(2));
        }
        // Many at once, and then nobody holds the node any more: the last one counts.
        for i in 0..200 {
            node.new_text_clip(format!("copy {i}"));
        }
        let this = Arc::downgrade(&node);
        drop(node);
        while this.strong_count() > 0 {
            assert!(Instant::now() < end, "still writing");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(Node::open_in(dir.clone(), key, "a".into()).newest().and_then(|c| c.text).as_deref(), Some("copy 199"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_hub_on_tailscale_is_only_called_through_it() {
        let to = |a: &str| a.parse::<std::net::SocketAddr>().unwrap();
        // On the home network, by address or name, and on this computer.
        assert!(hub_stays_inside("192.168.1.5", to("192.168.1.5:8787"), ""));
        assert!(hub_stays_inside("server.local", to("10.0.0.5:8787"), "100.64.0.1:8788"));
        assert!(hub_stays_inside("localhost", to("127.0.0.1:8787"), ""));
        // A Tailscale name that leads elsewhere, as another network's DNS could make it.
        assert!(!hub_stays_inside("hub.tail1234.ts.net", to("192.168.1.5:8787"), ""));
        assert!(!hub_stays_inside("HUB.tail1234.TS.net.", to("203.0.113.5:8787"), "100.64.0.1:8788"));
        // Tailscale's own ranges, and their neighbours.
        for (ip, tailscale) in [
            ("100.64.0.1", true),
            ("100.127.255.255", true),
            ("100.63.0.1", false),
            ("100.128.0.1", false),
            ("fd7a:115c:a1e0::1", true),
            ("fd7a:115c:a1e1::1", false),
        ] {
            assert_eq!(in_tailscale_range(ip.parse().unwrap()), tailscale, "{ip}");
        }
        // Over IPv6 our own address isn't known, so the range has to do.
        let from = |ip: &str| { let ip = ip.parse().unwrap(); move |_| Some(ip) };
        assert!(stays_inside("[fd7a:115c:a1e0::2]:8787", "100.64.0.1:8788", from("fd7a:115c:a1e0::1")));
        assert!(!stays_inside("[fd7a:115c:a1e0::2]:8787", "100.64.0.1:8788", from("2001:db8::1")));
    }

    #[cfg(unix)]
    #[test]
    fn a_tool_that_hangs_is_given_up_on() {
        let sh = |script: &str, limit| output_within(Command::new("/bin/sh").args(["-c", script]), Duration::from_millis(limit));
        let t = Instant::now();
        assert_eq!(sh("exec sleep 300", 300), Err(NoAnswer));
        assert!(t.elapsed() < Duration::from_secs(120));
        assert_eq!(sh("echo hello", 120_000), Ok(Some(b"hello\n".to_vec())));
        assert_eq!(sh("echo hello; exit 1", 120_000), Ok(None));
        let t = Instant::now();
        assert_eq!(sh("echo hello; exec sleep 300 >&-", 2_000), Ok(Some(b"hello\n".to_vec())), "it hangs after that");
        assert!(t.elapsed() < Duration::from_secs(120));
        // More than a pipe holds.
        assert_eq!(sh("head -c 300000 /dev/zero", 120_000).unwrap().map(|b| b.len()), Some(300_000));
        assert_eq!(output_within(&mut Command::new("/nowhere/tailscale"), Duration::from_secs(120)), Ok(None));
    }

    #[test]
    fn a_file_is_replaced_in_one_step_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("tailclip-write-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("folder.json")).unwrap();
        let file = dir.join("state.json");
        for text in ["one", "two"] {
            private_write(&file, text.as_bytes()).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
        assert!(private_write(&dir.join("folder.json"), b"three").is_err());
        // One that has the name of what it is written to first, or no kind.
        for name in ["own.tmp", "plain"] {
            let file = dir.join(name);
            for text in ["one", "two"] {
                private_write(&file, text.as_bytes()).unwrap();
                assert_eq!(fs::read_to_string(&file).unwrap(), text);
            }
            fs::remove_file(file).unwrap();
        }
        assert_eq!(unreadable(Path::new("a/plain"))[..2], ["a/plain.unreadable", "a/plain.unreadable-2"].map(PathBuf::from));
        assert_eq!(unreadable(Path::new("a/state.json"))[..2], ["a/state.unreadable.json", "a/state.unreadable-2.json"].map(PathBuf::from));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "nothing is left of what couldn't be saved");
        // Another program is done with it a moment later.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let held = fs::OpenOptions::new().read(true).share_mode(1).open(&file).unwrap();
            fs::write(dir.join("new"), "").unwrap();
            assert!(fs::rename(dir.join("new"), &file).is_err(), "it is held");
            std::thread::scope(|s| {
                s.spawn(move || {
                    std::thread::sleep(Duration::from_millis(200));
                    drop(held);
                });
                private_write(&file, b"four").unwrap();
            });
            assert_eq!(fs::read_to_string(&file).unwrap(), "four");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_key_that_cannot_be_read_is_not_lost() {
        let dir = std::env::temp_dir().join(format!("tailclip-key-{}", uuid::Uuid::new_v4()));
        let file = dir.join("group.key");
        let load = || load_key_in(&dir).map(|k| k.map(|k| k.to_b64())).map_err(drop);
        let [one, two] = [GroupKey::generate(), GroupKey::generate()];
        let [is_one, is_two] = [one.to_b64(), two.to_b64()];
        let enter = |key: &GroupKey| enter_group_in(&dir, key.clone()).unwrap().to_b64();
        let files = || fs::read_dir(&dir).unwrap().count();
        assert_eq!(load(), Ok(None));
        assert_eq!(enter(&one), is_one);
        assert_eq!(load(), Ok(Some(is_one.clone())));
        assert_eq!(enter(&two), is_one, "it is in a group");
        assert_eq!((load(), files()), (Ok(Some(is_one.clone())), 1));

        fs::write(&file, "half of a k").unwrap();
        assert_eq!(load(), Err(()));
        assert_eq!(enter(&two), is_two);
        assert_eq!(load(), Ok(Some(is_two.clone())));
        assert_eq!(fs::read_to_string(&unreadable(&file)[0]).unwrap(), "half of a k");
        forget_unreadable(&file);

        // It can be read again just as it is put aside.
        assert_eq!(set_key_aside(&dir).unwrap().map(|k| k.to_b64()), Some(is_two.clone()));
        assert_eq!((load(), files()), (Ok(Some(is_two.clone())), 1));

        // With no name left, one that is gone isn't taken for the last that was kept.
        for kept in unreadable(&file) {
            fs::write(kept, &is_one).unwrap();
        }
        delete_key(&dir).unwrap();
        assert!(set_key_aside(&dir).unwrap().is_none());
        assert_eq!((load(), files()), (Ok(None), 5));
        forget_unreadable(&file);
        assert_eq!(enter(&two), is_two);

        // Or while this waits for it, or never: that depends on when the other program is done.
        #[cfg(unix)]
        for done in [0, 100, 300, 450, 500, 550, 700] {
            use std::os::unix::fs::PermissionsExt;
            let may = |mode| fs::set_permissions(&file, fs::Permissions::from_mode(mode));
            may(0o000).unwrap();
            let now = std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(done));
                    let _ = may(0o600);
                });
                enter(&one)
            });
            assert_eq!(load(), Ok(Some(now.clone())), "after {done} ms");
            if now != is_two {
                let kept = &unreadable(&file)[0];
                fs::set_permissions(kept, fs::Permissions::from_mode(0o600)).unwrap();
                assert_eq!(fs::read_to_string(kept).unwrap(), is_two, "after {done} ms");
                fs::rename(kept, &file).unwrap();
            }
            assert_eq!((load(), files()), (Ok(Some(is_two.clone())), 1), "after {done} ms");
        }

        delete_key(&dir).unwrap();
        delete_key(&dir).unwrap();
        assert_eq!(load(), Ok(None));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tailscale_is_found_wherever_it_was_installed() {
        let runs = |v: &str| service_folder(v, |name| (name == "SystemDrive").then(|| "D:".to_string()));
        assert_eq!(runs(r#""D:\Meine Größe\Tailscale\tailscaled.exe""#), Some(r"D:\Meine Größe\Tailscale\".into()));
        assert_eq!(runs(r"D:\Tailscale\Tailscaled.exe --port 1"), Some(r"D:\Tailscale\".into()));
        assert_eq!(runs(r"D:\tailscaled.exe"), Some(r"D:\".into()));
        assert_eq!(runs(r#""%SystemDrive%\Tools\tailscaled.exe""#), Some(r"D:\Tools\".into()));
        assert_eq!(runs(r"D:\100%\a%SystemDrive%b\tailscaled.exe --log=%x% 5%"), Some(r"D:\100%\aD:b\".into()));
        // One without its second percent sign is no variable.
        assert_eq!(runs(r"D:\100%SystemDrive\tailscaled.exe"), Some(r"D:\100%SystemDrive\".into()));
        assert_eq!(runs(r"D:\5%%SystemDrive%\tailscaled.exe"), Some(r"D:\5%D:\".into()));
        for not in [r"C:\other.exe", "", r"%Nothing%\tailscaled.exe", r"Tools\tailscaled.exe", r"\tailscaled.exe", r"\\pc\share\tailscaled.exe"] {
            assert_eq!(runs(not), None, "{not}");
        }

        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let tool = dir.join("b").join(if cfg!(windows) { "tailscale.exe" } else { "tailscale" });
        // A folder of that name isn't it.
        fs::create_dir_all(dir.join("a").join(tool.file_name().unwrap())).unwrap();
        fs::create_dir_all(dir.join("b")).unwrap();
        let folders = ["none", "a", "b"].map(|f| dir.join(f));
        assert_eq!(tailscale_in(&folders), None);
        fs::write(&tool, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(tailscale_in(&folders), None, "it can't be run");
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(tailscale_in(&folders), Some(tool));
        let _ = fs::remove_dir_all(dir);
    }

    /// Someone else's program of that name isn't run.
    #[test]
    fn tailscale_is_only_looked_for_where_it_belongs() {
        let mine = std::env::temp_dir().join("tools");
        let path = std::env::join_paths(["".into(), ".".into(), "bin".into(), mine.clone()]).unwrap();
        let folders = tailscale_folders(path);
        assert!(!folders.is_empty() && folders.iter().all(|f| f.is_absolute()), "{folders:?}");
        // On Windows, not in PATH at all. Elsewhere, only after the system's folders.
        let at = folders.iter().position(|f| *f == mine);
        assert_eq!(at, if cfg!(windows) { None } else { Some(folders.len() - 1) });
        assert!(find_tailscale().is_none_or(|p| p.is_absolute()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_tailscale_that_says_nothing_is_not_off() {
        use std::sync::atomic::AtomicUsize;
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let running = tokio::spawn(server::run_asking(Arc::clone(&node), Duration::from_millis(10), false, || match ASKED.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(Some(Tailnet { self_ip: Some("127.0.0.99".into()), self_name: None, online: vec![], others: vec![] })),
            _ if OFF.load(Ordering::SeqCst) => Ok(None),
            _ => Err(NoAnswer),
        }));
        let until = async |done: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !done() && started.elapsed() < Duration::from_secs(120) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(done());
        };
        until(&|| ASKED.load(Ordering::SeqCst) > 3).await;
        assert_eq!(node.me().addr, "127.0.0.99:8788", "it can be reached as before");
        assert!(!node.is_starting() && node.is_unanswered());
        OFF.store(true, Ordering::SeqCst);
        until(&|| node.me().addr.is_empty()).await;
        until(&|| !node.is_unanswered()).await;
        running.abort();
        let _ = fs::remove_dir_all(dir);
    }

    /// Nobody can reach a computer whose address isn't known yet.
    #[tokio::test(start_paused = true)]
    async fn a_tailscale_that_has_not_said_anything_yet_is_asked_again_soon() {
        use std::sync::atomic::AtomicUsize;
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        node.learn(PeerInfo { id: "b".into(), name: "B".into(), platform: "linux".into(), addr: "127.0.0.1:1".into(), version: String::new() }, false);
        let running = tokio::spawn(server::run_asking(Arc::clone(&node), Duration::from_secs(60), false, || {
            ASKED.fetch_add(1, Ordering::SeqCst);
            Err(NoAnswer)
        }));
        assert!(node.is_starting());
        let mut events = node.events.subscribe();
        tokio::time::sleep(Duration::from_secs(290)).await;
        assert!(node.is_starting() && node.is_unanswered() && events.try_recv().is_ok(), "the app is told that there is no answer");
        running.abort();
        assert!(ASKED.load(Ordering::SeqCst) > 5, "at 0, 5 and 15 s, and then every minute");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn rounds_are_rare_unless_someone_just_left() {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let every = Duration::from_secs(60);
        let rested = async || {
            let t = tokio::time::Instant::now();
            assert!(!server::rest(&node, every, None, routes()).await);
            t.elapsed().as_secs()
        };
        let b = PeerInfo { id: "b".into(), name: "B".into(), platform: "linux".into(), addr: "100.64.0.2:8788".into(), version: String::new() };
        assert_eq!(rested().await, 60, "nobody known yet");
        node.learn(b.clone(), true);
        assert_eq!(rested().await, 60, "B can't reach this computer");
        node.set_addr("100.64.0.1:8788".into());
        assert_eq!(rested().await, CALM.as_secs());
        node.mark_offline(&b.id, Instant::now());
        assert_eq!(rested().await, 60, "B is missing");
        node.state.lock().unwrap().peers.get_mut("b").unwrap().lost = Instant::now().checked_sub(Duration::from_secs(3700));
        assert_eq!(rested().await, CALM.as_secs(), "B isn't coming back soon");

        node.learn(b, true);
        node.look_now();
        let t = tokio::time::Instant::now();
        assert!(server::rest(&node, every, None, routes()).await, "the app was opened");
        assert_eq!(t.elapsed().as_secs(), 5);
        assert!(server::rest(&node, every, None, [None, Some([192, 0, 2, 77].into())]).await, "the network changed");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_ends_a_connection_and_slowness_does_not() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let patience = Duration::from_secs(15);
        let timed_out = |e: std::io::Error| e.kind() == std::io::ErrorKind::TimedOut;

        // Connected, and then nothing.
        let (_theirs, ours) = tokio::io::duplex(1024);
        let mut ours = server::Watched::new(ours, patience);
        let started = tokio::time::Instant::now();
        assert!(ours.read(&mut [0u8; 16]).await.is_err_and(timed_out));
        assert_eq!(started.elapsed(), patience);

        // A byte every ten seconds for five minutes: slow, but never still.
        let (mut theirs, ours) = tokio::io::duplex(1024);
        let mut ours = server::Watched::new(ours, patience);
        tokio::spawn(async move {
            for _ in 0..30 {
                tokio::time::sleep(Duration::from_secs(10)).await;
                theirs.write_all(b"x").await.unwrap();
            }
        });
        let mut all = Vec::new();
        ours.read_to_end(&mut all).await.unwrap();
        assert_eq!(all.len(), 30);

        // A file sent to a device that reads a little every ten seconds, then stops for good
        // without hanging up, as a phone out of range does.
        let (mut theirs, ours) = tokio::io::duplex(1024);
        let mut ours = server::Watched::new(ours, patience);
        let started = tokio::time::Instant::now();
        let reader = tokio::spawn(async move {
            for _ in 0..6 {
                tokio::time::sleep(Duration::from_secs(10)).await;
                theirs.read_exact(&mut [0u8; 100]).await.unwrap();
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
            drop(theirs);
        });
        assert!(ours.write_all(&vec![7u8; 1 << 20]).await.is_err_and(timed_out));
        assert_eq!(started.elapsed(), Duration::from_secs(60) + patience, "counted from the last byte that went out");
        reader.abort();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_that_goes_silent_is_hung_up_on() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // A real server with little patience, so this takes seconds and not a minute.
        tokio::spawn(server::answer_patiently(Arc::clone(&node), listener, Duration::from_secs(1)));
        let key = format!("X-TailClip-Key: {}", node.token);

        // Nothing at all, half a request, and a clip whose sender stops partway.
        let clip = format!("POST /v1/clip HTTP/1.1\r\nHost: a\r\n{key}\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{{\"id\":");
        let silent = ["".to_string(), "GET /v1/hello HTTP/1.1\r\nHost: a\r\n".to_string(), clip].map(|start| {
            tokio::spawn(async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                s.write_all(start.as_bytes()).await.unwrap();
                let hung_up = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut Vec::new())).await;
                assert!(hung_up.is_ok(), "still open after {start:?}");
            })
        });
        for s in silent {
            s.await.unwrap();
        }
        assert_eq!(node.newest(), None);

        // A file for a device that asks and then stops reading: not all of it is sent.
        const SIZE: usize = 24 << 20;
        let path = dir.join("big");
        fs::write(&path, vec![7u8; SIZE]).unwrap();
        let sha = "ab".repeat(32);
        node.new_hashed_file_clip("file", &path, "big".into(), "application/octet-stream".into(), sha.clone(), SIZE as u64);
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(format!("GET /v1/blob/{sha} HTTP/1.1\r\nHost: a\r\n{key}\r\n\r\n").as_bytes()).await.unwrap();
        let mut got = vec![0u8; 4096];
        let n = s.read(&mut got).await.unwrap();
        got.truncate(n);
        assert!(got.starts_with(b"HTTP/1.1 200 OK\r\n"));
        tokio::time::sleep(Duration::from_secs(3)).await;
        // What was on its way, or an error where the rest was dropped.
        let _ = s.read_to_end(&mut got).await;
        assert!(got.len() < SIZE, "all of it was kept for a device that had stopped reading");

        // One that talks is answered as ever.
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(format!("GET /v1/newest HTTP/1.1\r\nHost: a\r\n{key}\r\n\r\n").as_bytes()).await.unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.contains("\"sha256\":\"abab"), "{answer}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_removed_device_comes_back_only_by_itself() {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let key = GroupKey::generate();
        let node = Node::open_in(dir.clone(), key.clone(), "A".into());
        let b = PeerInfo { id: "b".into(), name: "B".into(), platform: "linux".into(), addr: "100.64.0.2:8788".into(), version: "1".into() };
        let known = |n: &Node| n.state.lock().unwrap().peers.contains_key("b");
        node.learn(b.clone(), true);
        node.remove("b");
        assert!(known(&node), "it is online");
        node.mark_offline("b", Instant::now());
        node.remove("b");
        node.learn(b.clone(), false);
        assert!(!known(&node), "another device still names it");

        // The same after a restart.
        node.flush();
        let node = Node::open_in(dir.clone(), key.clone(), "A".into());
        node.learn(b.clone(), false);
        assert!(!known(&node));
        node.learn(b.clone(), true);
        assert!(known(&node), "it said hello");
        node.flush();
        let node = Node::open_in(dir.clone(), key, "A".into());
        assert!(known(&node) && node.state.lock().unwrap().removed.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn listening_starts_whenever_the_address_comes_up() {
        // Taken, as an address is refused while Tailscale is switched off but still names it.
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = taken.local_addr().unwrap();
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let listening = tokio::spawn(server::listen_on(Arc::clone(&node), addr, true));
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert!(node.port_taken());
        assert!(!listening.is_finished(), "gave up");
        assert!(tokio::net::TcpStream::connect(addr).await.is_ok_and(|s| s.peer_addr().is_ok()), "the other one still has it");
        drop(taken);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(!listening.is_finished() && !node.port_taken());
        assert!(tokio::net::TcpStream::connect(addr).await.is_ok(), "nobody listens an hour later");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_disk_is_written_only_when_what_it_holds_changes() {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let b = PeerInfo { id: "b".into(), name: "B".into(), platform: "linux".into(), addr: "100.64.0.2:8788".into(), version: "1".into() };
        node.learn(b.clone(), true);
        node.flush();
        let state = dir.join("state.json");
        assert!(fs::read_to_string(&state).unwrap().contains(r#""name":"B""#));

        // Away and back: the app hears of both, and the file, which doesn't say who is online, stays.
        fs::remove_file(&state).unwrap();
        let mut events = node.events.subscribe();
        node.mark_offline("b", Instant::now());
        node.learn(b.clone(), true);
        assert!(node.state.lock().unwrap().peers["b"].online);
        assert!(matches!((events.try_recv(), events.try_recv()), (Ok(Event::PeersChanged), Ok(Event::PeersChanged))));
        node.flush();
        assert!(!state.exists(), "written again with nothing new in it");

        node.learn(PeerInfo { name: "B, renamed".into(), ..b.clone() }, true);
        node.flush();
        assert!(fs::read_to_string(&state).unwrap().contains(r#""name":"B, renamed""#));
        // Another identity at B's address goes, and stays gone after a restart.
        node.learn(PeerInfo { id: "c".into(), name: "C".into(), ..b.clone() }, true);
        node.flush();
        let saved = fs::read_to_string(&state).unwrap();
        assert!(saved.contains(r#""name":"C""#) && !saved.contains("renamed"), "{saved}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_device_tailscale_calls_offline_is_taken_for_offline() {
        let net = read_status(
            br#"{"Self":{"UserID":1,"HostName":"here","TailscaleIPs":["100.64.0.1"]},"Peer":{
            "a":{"UserID":1,"HostName":"mine","TailscaleIPs":["100.64.0.2"],"Online":true},
            "b":{"UserID":1,"HostName":"mine, off","TailscaleIPs":["100.64.0.3"],"Online":false},
            "c":{"UserID":2,"HostName":"tagged server","TailscaleIPs":["100.64.0.4"],"Online":true},
            "e":{"UserID":2,"HostName":"another","TailscaleIPs":["100.64.0.7"],"Online":true},
            "d":{"UserID":2,"HostName":"tagged, off","TailscaleIPs":["100.64.0.5"],"Online":false}}}"#,
        )
        .unwrap();
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let asked = Instant::now();
        // All five joined by invite and were online a moment ago. Nobody is greeted here: the
        // only address a round would try, 100.64.0.2, is known and online already.
        for (id, last) in [("a", 2), ("b", 3), ("c", 4), ("d", 5), ("gone from the tailnet", 6)] {
            let addr = format!("100.64.0.{last}:{PORT}");
            node.learn(PeerInfo { id: id.into(), name: id.into(), platform: "linux".into(), addr, version: String::new() }, true);
        }
        let online = || {
            let mut online: Vec<String> = node.state.lock().unwrap().peers.values().filter(|p| p.online).map(|p| p.info.id.clone()).collect();
            online.sort();
            online
        };
        node.discover_with(Some(net.clone()), asked);
        assert_eq!(online().len(), 5, "they were heard from after Tailscale was asked");
        node.discover_with(Some(net.clone()), Instant::now());
        assert_eq!(online(), ["a", "c"], "c belongs to someone else on the tailnet, and is there");
        // It didn't answer once, and still is.
        node.mark_offline("c", Instant::now());
        assert_eq!(node.to_greet(&net), ["100.64.0.4:8788"], "nor is any other device of theirs asked");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clips_are_only_copied_to_be_saved_if_they_changed() {
        let dir = std::env::temp_dir().join(format!("tailclip-changed-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let keys = |changed: &Changed| changed.as_ref().map(|(keys, clips)| { assert_eq!(*keys, clip_keys(clips)); keys.clone() });
        let (_, none, no_pins) = node.snapshot(None, None);
        assert_eq!((keys(&none), keys(&no_pins)), (Some(vec![]), Some(vec![])), "what is there isn't known");
        let first = node.new_text_clip("first".into());
        assert!(node.pin(&first.sha256, true));
        let (_, newest, pinned) = node.snapshot(keys(&none).as_deref(), keys(&no_pins).as_deref());
        let (newest, pinned) = (keys(&newest), keys(&pinned));
        assert!(newest.is_some() && pinned.is_some());
        let (_, same, same_pins) = node.snapshot(newest.as_deref(), pinned.as_deref());
        assert!(same.is_none() && same_pins.is_none());
        // The same text again is another clip, and the pin is still the one it was.
        node.new_text_clip("first".into());
        assert!(node.snapshot(newest.as_deref(), None).1.is_some());
        // Something given to this device only doesn't go there.
        let (_, latest, _) = node.snapshot(None, None);
        node.accept_given(Clip { id: "given".into(), origin: "z".into(), ..Clip::text("for you".into()) });
        assert!(node.snapshot(keys(&latest).as_deref(), None).1.is_none());
        let _ = fs::remove_dir_all(dir);
    }

    /// A write that fails is made up for, though the clip is the same by then.
    #[test]
    fn a_clip_that_could_not_be_saved_is_saved_later() {
        let dir = std::env::temp_dir().join(format!("tailclip-later-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        node.flush();
        // A folder in the place of the file.
        fs::create_dir_all(dir.join("newest.json/x")).unwrap();
        node.new_text_clip("kept".into());
        node.flush();
        assert!(dir.join("newest.json").is_dir());
        fs::remove_dir_all(dir.join("newest.json")).unwrap();
        node.flush();
        let saved: Clip = serde_json::from_slice(&fs::read(dir.join("newest.json")).unwrap()).unwrap();
        assert_eq!(saved.text.as_deref(), Some("kept"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_checksum_names_a_file() {
        let dir = std::env::temp_dir().join(format!("tailclip-name-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let secret = dir.join("secret");
        fs::write(&secret, "secret").unwrap();
        let mut clip = Clip { size: 6, kind: "file".into(), text: None, ..Clip::text("secret".into()) };
        for name in [secret.to_str().unwrap(), "../secret", "secret", ""] {
            clip.sha256 = name.into();
            assert_eq!(node.local_blob(&clip, &dir.join("blobs")), None, "{name}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// The same addresses are in TailnetTests.swift and PeerNodeTest.kt.
    #[test]
    fn only_a_tailscale_address_and_a_port_is_another_devices() {
        for good in ["100.64.0.1:8788", "100.127.255.254:1", "100.100.1.2:65535", "127.0.0.1:8788", "127.0.0.2:9"] {
            assert!(is_peer_address(good), "{good}");
        }
        for bad in [
            "", ":", "100.64.0.1", "100.64.0.1:", "100.64.0.1:0", "100.64.0.1:65536", "100.64.0.1:+80", "100.64.0.1:-7", "100.64.0.1:08788", "100.64.0.1:8788 ",
            " 100.64.0.1:8788", "100.64.0.1:8788\n", "100.64.0.1:٨٧٨٨", "100.64.0.+1:8788", "100.64.0.01:8788", "100.64.1:8788", "100.64.0.1.1:8788", "100.64.0.256:8788",
            "100.64.0.1:8788@example.com", "100.64.0.1:8788/x", "100.64.0.1:8788?x", "100.64.0.1:8788#x", "100.64.0.1:80:80", "a@100.64.0.1:8788",
            "example.com:8788", "phone.tail1234.ts.net:8788", "localhost:8788", "192.168.1.9:8788", "10.0.0.5:8788", "8.8.8.8:80", "0.0.0.0:8788", "169.254.169.254:80",
            "100.63.255.255:8788", "100.128.0.1:8788", "[::1]:8788", "[fd7a:115c:a1e0::2]:8788", "1681915905:8788", "0x64.64.0.1:8788",
        ] {
            assert!(!is_peer_address(bad), "{bad:?}");
            assert!(!may_call(bad, ""), "{bad:?}");
        }
    }

    #[test]
    fn nothing_is_sent_to_a_tailscale_address_over_another_network() {
        let from = |ip: [u8; 4]| move |_| Some(std::net::IpAddr::from(ip));
        let (peer, me) = ("100.64.0.2:8788", "100.64.0.1:8788");
        // Tailscale is up: the call leaves from this device's Tailscale address.
        assert!(stays_inside(peer, me, from([100, 64, 0, 1])));
        // Tailscale is off, or the device left the tailnet: it would leave by Wi-Fi, or by a
        // mobile network, which can use the same range.
        for other in [[192, 168, 1, 20], [10, 0, 0, 5], [100, 128, 0, 1], [100, 100, 1, 1]] {
            assert!(!stays_inside(peer, me, from(other)), "{other:?}");
        }
        // Our own address isn't known yet: the range has to do.
        assert!(stays_inside(peer, "", from([100, 64, 0, 1])));
        assert!(!stays_inside(peer, "", from([192, 168, 1, 20])));
        // No network at all: the call fails by itself.
        assert!(stays_inside(peer, me, |_| None));
        // Tests on this computer, which never ask.
        assert!(stays_inside("127.0.0.1:8788", me, |_| unreachable!()));
        assert!(stays_inside("192.168.1.9:8788", me, |_| unreachable!()));
        assert!(stays_inside("not an address", me, |_| unreachable!()));
        // The system's own answer, for an address that is always there.
        assert_eq!(sent_from("127.0.0.1:9".parse().unwrap()), Some(std::net::IpAddr::from([127, 0, 0, 1])));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_daemon_is_asked_without_the_command_line_tool() {
        use std::io::{Read, Write};
        let path = std::env::temp_dir().join(format!("tailclip-test-{}.sock", uuid::Uuid::new_v4()));
        let daemon = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let answers = std::thread::spawn(move || {
            for status in ["200 OK", "403 Forbidden"] {
                let (mut s, _) = daemon.accept().unwrap();
                let mut asked = vec![0; 1024];
                let n = s.read(&mut asked).unwrap();
                assert!(asked[..n].starts_with(b"GET /localapi/v0/status HTTP/1.0\r\n"));
                write!(s, "HTTP/1.0 {status}\r\nContent-Type: application/json\r\n\r\n").unwrap();
                s.write_all(br#"{"Self":{"UserID":1,"HostName":"here","TailscaleIPs":["fd7a::1","100.64.0.1"]},"Peer":{
                    "a":{"UserID":1,"HostName":"phone","TailscaleIPs":["100.64.0.2"],"Online":true},
                    "b":{"UserID":1,"HostName":"off","TailscaleIPs":["100.64.0.3"],"Online":false},
                    "c":{"UserID":2,"HostName":"someone else's","TailscaleIPs":["100.64.0.4"],"Online":true}}}"#).unwrap();
            }
        });
        let net = ask_daemon(&path).and_then(|b| read_status(&b)).unwrap();
        assert_eq!((net.self_ip.as_deref(), net.self_name.as_deref()), (Some("100.64.0.1"), Some("here")));
        assert_eq!(net.online, [("100.64.0.2".to_string(), "phone".to_string())]);
        assert!(ask_daemon(&path).is_none(), "refused: the command line tool gets its turn");
        answers.join().unwrap();
        let _ = fs::remove_file(&path);
        assert!(ask_daemon(&path).is_none());
    }

    #[test]
    fn invite_round_trips() {
        let k = GroupKey::generate();
        let link = invite_link(&k, "100.1.2.3:8788");
        let (k2, peer) = parse_invite(&link).unwrap();
        assert_eq!(k2.to_b64(), k.to_b64());
        assert_eq!(peer.as_deref(), Some("100.1.2.3:8788"));
        assert_eq!(k.request_token(), k2.request_token());
        assert_ne!(k.request_token(), GroupKey::generate().request_token());
        assert!(parse_invite("tailclip://join?p=1.2.3.4:1").is_none());
        // As a mail or a chat may break it.
        let broken: String = link.char_indices().map(|(i, c)| if i % 30 == 29 { format!("{c}\r\n ") } else { c.to_string() }).collect();
        let (k2, peer) = parse_invite(&broken).unwrap();
        assert_eq!((k2.to_b64(), peer.as_deref()), (k.to_b64(), Some("100.1.2.3:8788")));
    }

    #[test]
    fn mime_for_detects_image_extensions_only() {
        assert_eq!(mime_for("upright.jpg"), "image/jpeg");
        assert_eq!(mime_for("PHOTO.JPEG"), "image/jpeg");
        assert_eq!(mime_for("holiday & sea.png"), "image/png");
        assert_eq!(mime_for("anim.gif"), "image/gif");
        assert_eq!(mime_for("pic.webp"), "image/webp");
        assert_eq!(mime_for("old.bmp"), "image/bmp");
        assert_eq!(mime_for("report.pdf"), "application/pdf");
        // Extensionless files literally named like an extension are plain files.
        assert_eq!(mime_for("png"), "application/octet-stream");
        assert_eq!(mime_for("jpg"), "application/octet-stream");
    }

    #[test]
    fn clearing_the_list_stops_an_in_flight_fetch() {
        let dir = std::env::temp_dir().join(format!("tailclip-clear-{}", uuid::Uuid::new_v4()));
        let blobs = dir.join("blobs");
        fs::create_dir_all(&blobs).unwrap();
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "here".into());
        let data = vec![b'x'; 1024];
        let src = dir.join("old.bin");
        fs::write(&src, &data).unwrap();
        let clip = node.new_file_clip("file", &src, "old.bin".into(), "application/octet-stream".into()).unwrap();
        let _ = node.copied_here(Clip::text("newer".into()));
        // Drop the blob from memory so a fetch would need to re-hold it.
        node.blobs.lock().unwrap().clear();
        let coming = Coming::new(&node, &clip.sha256);
        assert!(!coming.off.load(Ordering::SeqCst));
        node.clear_recent(&blobs);
        assert!(coming.off.load(Ordering::SeqCst), "clearing the list cancels in-flight fetches for cleared clips");
        drop(coming);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_peer_prunes_its_capabilities_and_slow_state() {
        let (node, dir) = alone();
        let b = PeerInfo { id: "b".into(), name: "B".into(), platform: "linux".into(), addr: "100.64.0.2:8788".into(), version: "1".into() };
        node.learn(b, true);
        node.heard("b", Some("deflate, file=1000000"));
        node.slow.lock().unwrap().insert("b".into(), Instant::now());
        assert!(node.others.lock().unwrap().contains_key("b"));
        assert!(node.slow.lock().unwrap().contains_key("b"));
        // Online peers are not removed.
        node.remove("b");
        assert!(node.others.lock().unwrap().contains_key("b"));
        assert!(node.slow.lock().unwrap().contains_key("b"));
        // Offline peers are removed along with their capability and slow entries.
        node.mark_offline("b", Instant::now());
        node.remove("b");
        assert!(!node.others.lock().unwrap().contains_key("b"));
        assert!(!node.slow.lock().unwrap().contains_key("b"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_monolithic_state_migrates_into_split_files() {
        let dir = std::env::temp_dir().join(format!("tailclip-migrate-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let key = GroupKey::generate();
        let peer = PeerInfo { id: "peer-1".into(), name: "Phone".into(), platform: "android".into(), addr: "100.64.0.2:8788".into(), version: "0.32.0".into() };
        let newest = Clip { id: "n1".into(), origin: "peer-1".into(), origin_name: "Phone".into(), stamp: 123_456, ..Clip::text("from 0.32".into()) };
        let pin1 = Clip { id: "p1".into(), origin: "legacy-id".into(), origin_name: "A".into(), stamp: 100, ..Clip::text("pin one".into()) };
        let pin2 = Clip { id: "p2".into(), origin: "legacy-id".into(), origin_name: "A".into(), stamp: 101, ..Clip::text("pin two".into()) };
        let legacy = serde_json::json!({
            "id": "legacy-id",
            "clock": 123_456u64,
            "newest": newest,
            "peers": [peer],
            "blobs": [],
            "read": {},
            "removed": ["gone-peer"],
            "pinned": [pin1, pin2],
        });
        fs::write(dir.join("state.json"), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(!dir.join("newest.json").exists() && !dir.join("pinned.json").exists());

        let node = Node::open_in(dir.clone(), key.clone(), "A".into());
        node.flush();
        assert_eq!(node.unreadable, None);
        assert_eq!(node.me().id, "legacy-id");
        assert_eq!(node.state.lock().unwrap().clock, 123_456);
        assert!(node.state.lock().unwrap().peers.contains_key("peer-1"));
        assert!(node.state.lock().unwrap().removed.contains("gone-peer"));
        assert_eq!(node.newest().as_ref().and_then(|c| c.text.as_deref()), Some("from 0.32"));
        let pinned: Vec<String> = node.recent().into_iter().filter(|r| r.pinned).map(|r| r.line).collect();
        assert_eq!(pinned, ["pin one", "pin two"]);

        // Split files are on disk, and state.json no longer embeds newest or pinned.
        let state_raw = fs::read_to_string(dir.join("state.json")).unwrap();
        assert!(!state_raw.contains("from 0.32") && !state_raw.contains("pin one"), "{state_raw}");
        let state_val: serde_json::Value = serde_json::from_str(&state_raw).unwrap();
        assert!(state_val.get("newest").is_none() && state_val.get("pinned").is_none());
        let disk_newest: Clip = serde_json::from_slice(&fs::read(dir.join("newest.json")).unwrap()).unwrap();
        assert_eq!(disk_newest.text.as_deref(), Some("from 0.32"));
        let disk_pinned: Vec<Clip> = serde_json::from_slice(&fs::read(dir.join("pinned.json")).unwrap()).unwrap();
        assert_eq!(disk_pinned.len(), 2);

        // Simulate a crash mid-migration: newest.json already written with newer data, pinned.json
        // missing, and state.json still legacy monolithic.
        let after_split = Clip { id: "n2".into(), origin: "peer-1".into(), origin_name: "Phone".into(), stamp: 200_000, ..Clip::text("after split".into()) };
        fs::write(dir.join("state.json"), serde_json::to_vec(&legacy).unwrap()).unwrap();
        fs::write(dir.join("newest.json"), serde_json::to_vec(&after_split).unwrap()).unwrap();
        fs::remove_file(dir.join("pinned.json")).unwrap();
        let resumed = Node::open_in(dir.clone(), key.clone(), "A".into());
        resumed.flush();
        assert_eq!(resumed.unreadable, None);
        assert_eq!(resumed.newest().as_ref().and_then(|c| c.text.as_deref()), Some("after split"));
        let resumed_pinned: Vec<String> = resumed.recent().into_iter().filter(|r| r.pinned).map(|r| r.line).collect();
        assert_eq!(resumed_pinned, ["pin one", "pin two"]);
        assert!(dir.join("pinned.json").exists());

        // Both damaged, with the older version's state.json still there: what that has is kept.
        fs::write(dir.join("state.json"), serde_json::to_vec(&legacy).unwrap()).unwrap();
        fs::write(dir.join("newest.json"), "{half").unwrap();
        fs::write(dir.join("pinned.json"), "[{half").unwrap();
        let damaged = Node::open_in(dir.clone(), key.clone(), "A".into());
        damaged.flush();
        assert!(damaged.unreadable.is_some());
        assert_eq!(damaged.newest().map(|c| c.id), legacy["newest"]["id"].as_str().map(str::to_string));
        assert_eq!(damaged.recent().iter().filter(|r| r.pinned).count(), 2);
        assert_eq!(fs::read(&unreadable(&dir.join("newest.json"))[0]).unwrap(), b"{half");
        assert_eq!(fs::read(&unreadable(&dir.join("pinned.json"))[0]).unwrap(), b"[{half");

        // Unpinning all clips removes pinned.json.
        assert!(resumed.pin(&sha256_hex(b"pin one"), false));
        assert!(resumed.pin(&sha256_hex(b"pin two"), false));
        resumed.flush();
        assert!(!dir.join("pinned.json").exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_newest_is_quarantined_without_losing_state_or_pinned() {
        let dir = std::env::temp_dir().join(format!("tailclip-corrupt-newest-{}", uuid::Uuid::new_v4()));
        let key = GroupKey::generate();
        let node = Node::open_in(dir.clone(), key.clone(), "A".into());
        let id = node.me().id;
        node.learn(PeerInfo { id: "peer-1".into(), name: "Peer".into(), platform: "linux".into(), addr: "100.64.0.2:8788".into(), version: "1".into() }, true);
        let pinned_clip = node.new_text_clip("keep me".into());
        assert!(node.pin(&pinned_clip.sha256, true));
        node.new_text_clip("latest".into());
        node.flush();

        let newest_file = dir.join("newest.json");
        fs::write(&newest_file, b"{corrupt json").unwrap();

        let again = Node::open_in(dir.clone(), key.clone(), "A".into());
        again.flush();
        assert_eq!(again.unreadable, Some(unreadable(&newest_file)[0].clone()));
        assert_eq!(fs::read(&unreadable(&newest_file)[0]).unwrap(), b"{corrupt json");
        assert_eq!(again.me().id, id);
        assert!(again.state.lock().unwrap().peers.contains_key("peer-1"));
        assert_eq!(again.newest(), None);
        let pinned: Vec<String> = again.recent().into_iter().filter(|r| r.pinned).map(|r| r.line).collect();
        assert_eq!(pinned, ["keep me"]);
        assert!(!newest_file.exists(), "corrupt newest.json should be removed once quarantined");

        // Subsequent restart reports no corruption and preserves state and pinned.
        let after = Node::open_in(dir.clone(), key, "A".into());
        assert_eq!(after.unreadable, None);
        assert_eq!(after.me().id, id);
        assert!(after.state.lock().unwrap().peers.contains_key("peer-1"));
        assert_eq!(after.recent().into_iter().filter(|r| r.pinned).count(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn metadata_updates_do_not_rewrite_newest_or_pinned() {
        let dir = std::env::temp_dir().join(format!("tailclip-write-amp-{}", uuid::Uuid::new_v4()));
        let blobs = dir.join("blobs");
        fs::create_dir_all(&blobs).unwrap();
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());

        let pinned_clip = node.new_text_clip("pinned text".into());
        assert!(node.pin(&pinned_clip.sha256, true));
        let old_file = dir.join("old.txt");
        let keep_file = dir.join("keep.txt");
        fs::write(&old_file, "old payload").unwrap();
        fs::write(&keep_file, "keep payload").unwrap();
        let old_clip = node.new_file_clip("file", &old_file, "old.txt".into(), "text/plain".into()).unwrap();
        let keep_clip = node.new_file_clip("file", &keep_file, "keep.txt".into(), "text/plain".into()).unwrap();
        node.new_text_clip("newest text".into());
        node.flush();

        let state_file = dir.join("state.json");
        let newest_file = dir.join("newest.json");
        let pinned_file = dir.join("pinned.json");
        assert!(state_file.exists() && newest_file.exists() && pinned_file.exists());

        // Backdate mtimes so any accidental rewrite produces a clearly different timestamp.
        let past = std::time::SystemTime::now() - Duration::from_secs(60);
        for f in [&newest_file, &pinned_file] {
            fs::File::options().write(true).open(f).unwrap().set_modified(past).unwrap();
        }

        #[cfg(unix)]
        let stamp = |p: &Path| {
            use std::os::unix::fs::MetadataExt;
            let m = fs::metadata(p).unwrap();
            (m.modified().unwrap(), m.ino())
        };
        #[cfg(not(unix))]
        let stamp = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();

        let newest_before = stamp(&newest_file);
        let pinned_before = stamp(&pinned_file);

        node.learn(PeerInfo { id: "p1".into(), name: "Peer One".into(), platform: "linux".into(), addr: "100.64.0.9:8788".into(), version: "1".into() }, true);
        node.flush();
        assert!(fs::read_to_string(&state_file).unwrap().contains("Peer One"));
        assert_eq!(stamp(&newest_file), newest_before, "learn() must not rewrite newest.json");
        assert_eq!(stamp(&pinned_file), pinned_before, "learn() must not rewrite pinned.json");

        node.rename("Renamed Device");
        node.flush();
        assert_eq!(stamp(&newest_file), newest_before, "rename() must not rewrite newest.json");
        assert_eq!(stamp(&pinned_file), pinned_before, "rename() must not rewrite pinned.json");

        assert!(node.remove_recent(&old_clip.sha256, &blobs));
        node.flush();
        assert!(!fs::read_to_string(&state_file).unwrap().contains(&old_clip.sha256));
        assert_eq!(stamp(&newest_file), newest_before, "remove_recent() must not rewrite newest.json");
        assert_eq!(stamp(&pinned_file), pinned_before, "remove_recent() must not rewrite pinned.json");

        let moved_file = dir.join("moved.txt");
        fs::rename(&keep_file, &moved_file).unwrap();
        node.moved(&keep_clip.sha256, &moved_file);
        node.flush();
        assert!(fs::read_to_string(&state_file).unwrap().contains("moved.txt"));
        assert_eq!(stamp(&newest_file), newest_before, "moved() must not rewrite newest.json");
        assert_eq!(stamp(&pinned_file), pinned_before, "moved() must not rewrite pinned.json");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn forget_all_deletes_all_state_files_and_stops_saving() {
        let dir = std::env::temp_dir().join(format!("tailclip-forget-all-{}", uuid::Uuid::new_v4()));
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        let pin = node.new_text_clip("pin me".into());
        assert!(node.pin(&pin.sha256, true));
        node.new_text_clip("newest".into());
        node.flush();

        let state_file = dir.join("state.json");
        let newest_file = dir.join("newest.json");
        let pinned_file = dir.join("pinned.json");
        assert!(state_file.exists() && newest_file.exists() && pinned_file.exists());

        // Create leftover .tmp and .unreadable siblings for all three files.
        for f in [&state_file, &newest_file, &pinned_file] {
            fs::write(tmp_path(f), b"tmp").unwrap();
            fs::write(&unreadable(f)[0], b"bad").unwrap();
        }

        node.forget_all();
        for f in [&state_file, &newest_file, &pinned_file] {
            assert!(!f.exists(), "{} should be removed", f.display());
            assert!(!tmp_path(f).exists(), "tmp for {} should be removed", f.display());
            assert!(unreadable(f).iter().all(|u| !u.exists()), "unreadable for {} should be removed", f.display());
        }

        // Subsequent mutations must not recreate any state files.
        let again = node.new_text_clip("after forget".into());
        node.pin(&again.sha256, true);
        node.flush();
        assert!(!state_file.exists() && !newest_file.exists() && !pinned_file.exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_invite_rejects_wrong_schemes_and_bad_keys() {
        let key = GroupKey::generate();
        let k = key.to_b64();
        assert!(parse_invite(&format!("tailclip://join?k={k}&p=100.64.0.1:8788")).is_some());
        assert!(parse_invite(&format!("https://example.com/?k={k}&p=100.64.0.1:8788")).is_none());
        assert!(parse_invite(&format!("http://100.64.0.1:8787/?k={k}")).is_none());
        assert!(parse_invite(&format!("tailclip://other?k={k}")).is_none());
        let short = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 31]);
        let long = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 33]);
        assert!(parse_invite(&format!("tailclip://join?k={short}")).is_none());
        assert!(parse_invite(&format!("tailclip://join?k={long}")).is_none());
        let (parsed, peer) = parse_invite(&format!("tailclip://join?k={k}&p=")).unwrap();
        assert_eq!(parsed.to_b64(), k);
        assert_eq!(peer, None);
    }

    #[test]
    fn ct_eq_checks_all_boundaries() {
        assert!(ct_eq("", ""));
        assert!(ct_eq("abcdef", "abcdef"));
        assert!(!ct_eq("", "a"));
        assert!(!ct_eq("a", "ab"));
        assert!(!ct_eq("abcdef", "bbcdef"));
        assert!(!ct_eq("abcdef", "abcdee"));
        assert!(!ct_eq("abcdef", "ABCDEF"));
        assert!(!ct_eq("café", "cafe"));
    }

    #[test]
    fn safe_name_windows_trims_trailing_dots_after_truncation() {
        let tricky = format!("{}. {}", "a".repeat(199), "b".repeat(50));
        let cleaned = safe_name(&tricky, true);
        assert!(cleaned.len() <= 200);
        assert!(!cleaned.ends_with('.') && !cleaned.ends_with(' '), "{cleaned:?}");
        let spaces = format!("{}   {}", "a".repeat(198), "b".repeat(50));
        let cleaned_spaces = safe_name(&spaces, true);
        assert!(!cleaned_spaces.ends_with(' '), "{cleaned_spaces:?}");
        // What is left may be a name Windows keeps for itself.
        assert_eq!(safe_name(&format!("CON{}x", " ".repeat(198)), true), "_CON");
        let cut = safe_name(&format!("nul{}x.txt", " ".repeat(300)), true);
        assert!(cut.starts_with("_nul ") && cut.ends_with(" .txt"), "{cut:?}");
    }

    #[test]
    fn split_store_partial_migration_preserves_legacy_state_until_complete() {
        let dir = std::env::temp_dir().join(format!("tailclip-partial-mig-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let legacy_newest = Clip { id: "n1".into(), origin: "a".into(), origin_name: "A".into(), stamp: 5, ..Clip::text("newest body".into()) };
        let legacy_pinned = Clip { id: "p1".into(), origin: "a".into(), origin_name: "A".into(), stamp: 3, ..Clip::text("pinned body".into()) };
        let legacy_json = serde_json::json!({
            "id": "dev-1",
            "clock": 5,
            "newest": legacy_newest,
            "pinned": [legacy_pinned],
            "peers": [],
            "blobs": [],
            "read": {},
            "removed": []
        });
        let state_file = dir.join("state.json");
        let newest_file = dir.join("newest.json");
        let pinned_file = dir.join("pinned.json");
        let pinned_tmp = tmp_path(&pinned_file);
        fs::write(&state_file, serde_json::to_vec(&legacy_json).unwrap()).unwrap();

        // Block pinned.tmp so migration succeeds for newest.json but fails for pinned.json.
        fs::create_dir_all(&pinned_tmp).unwrap();
        let node = Node::open_in(dir.clone(), GroupKey::generate(), "A".into());
        node.flush();
        assert!(newest_file.exists(), "newest.json written first");
        assert!(!pinned_file.exists(), "pinned.json blocked");
        assert!(fs::read_to_string(&state_file).unwrap().contains("pinned body"), "legacy state.json preserved");

        #[cfg(unix)]
        let newest_ino = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&newest_file).unwrap().ino()
        };

        // Unblock pinned.tmp and retry flush: pinned.json and slim state.json finish without rewriting newest.json.
        fs::remove_dir(&pinned_tmp).unwrap();
        node.flush();
        assert!(pinned_file.exists());
        assert!(!fs::read_to_string(&state_file).unwrap().contains("pinned body"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&newest_file).unwrap().ino(), newest_ino, "newest.json not rewritten on retry");
        }
        let _ = fs::remove_dir_all(dir);
    }
}
