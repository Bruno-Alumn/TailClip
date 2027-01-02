//! tailclip-rs: the TailClip hub (HTTP + SSE) with a built-in Wayland clipboard agent.
//!
//! Replaces hub-python/server.py plus clients/linux_agent.py with one process, API-compatible
//! with the macOS, Windows, Android (PWA/Termux) and web clients. About 10 MB of RAM in use.

use axum::{
    body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{delete, get, post},
    serve::{Listener, ListenerExt},
    Json, Router,
};
use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

mod assets;
mod setup;
mod text_or_picture;
mod thumb;
mod update;

use setup::sync_cli_beside_binary;
use update::VERSION;

fn home_dir() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn config_dir() -> PathBuf {
    env::var("TAILCLIP_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home_dir().join(".config/tailclip"))
}

fn data_dir() -> PathBuf {
    env::var("TAILCLIP_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home_dir().join(".local/share/tailclip"))
}

fn downloads_dir() -> PathBuf {
    env::var("TAILCLIP_DOWNLOAD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home_dir().join("Downloads/TailClip"))
}

fn which_or(bin: &str, fallback: &str) -> String {
    if let Ok(path) = env::var("PATH") {
        for dir in path.split(':') {
            let cand = Path::new(dir).join(bin);
            if cand.is_file() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    fallback.to_string()
}

fn hostname_str() -> String {
    let mut buf = [0u8; 128];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc == 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        if let Ok(s) = std::str::from_utf8(&buf[..len]) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    "linux".to_string()
}

fn ensure_token() -> String {
    let cfg = config_dir();
    let _ = fs::create_dir_all(&cfg);
    // The token is the only secret: keep its folder private to this user.
    let _ = fs::set_permissions(&cfg, fs::Permissions::from_mode(0o700));
    let tfile = cfg.join("token");
    if let Ok(existing) = fs::read_to_string(&tfile) {
        let tok = existing.trim().to_string();
        if tok.len() >= 16 {
            return tok;
        }
    }
    let tok = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let _ = fs::write(&tfile, format!("{}\n", tok));
    let _ = fs::set_permissions(&tfile, fs::Permissions::from_mode(0o600));
    tok
}

/// The address to listen on besides 127.0.0.1: `TAILCLIP_HOST`, or the one Tailscale
/// reports. `None` while Tailscale has no address, as on a machine that came up
/// before its network did.
fn tailscale_ip() -> Option<String> {
    if let Ok(h) = env::var("TAILCLIP_HOST") {
        let h = h.trim();
        if !h.is_empty() {
            return Some(h.to_string());
        }
    }
    let out = Command::new("tailscale").args(["ip", "-4"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let ip = text.lines().next()?.trim();
    (!ip.is_empty()).then(|| ip.to_string())
}

fn safe_filename(name: &str) -> String {
    let base = Path::new(if name.is_empty() { "file.bin" } else { name })
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin");
    // Letters of any script with the marks on them, which some systems write as characters of their
    // own. Not what is invisible, or turns the direction of the text around, but for the two that
    // join and part letters.
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '\u{200c}' | '\u{200d}' => c,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' => '_',
            '\u{e000}'..='\u{f8ff}' | '\u{feff}' | '\u{fff0}'..='\u{ffff}' | '\u{e0000}'..='\u{10ffff}' => '_',
            // What Windows doesn't allow in a name.
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ if c.is_control() => '_',
            _ if c.is_whitespace() => ' ',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == ' ' || c == '.');
    let out = shorten_name(trimmed);
    if out.is_empty() {
        "file.bin".into()
    } else {
        out
    }
}

/// Longest file name the hub keeps, in bytes. File systems allow 255 bytes per name,
/// the hub stores files with an id in front, and a receiver may add " (2)".
const MAX_NAME_BYTES: usize = 180;

/// Cuts a long name down to `MAX_NAME_BYTES`, keeping its extension, which decides how
/// the file opens on the other device. Counted in bytes, not letters: a name in
/// Chinese or Russian takes two or three bytes per letter.
fn shorten_name(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && name.len() - i <= 16 => name.split_at(i),
        _ => (name, ""),
    };
    let mut end = MAX_NAME_BYTES - ext.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let stem = stem[..end].trim_end_matches([' ', '.']);
    format!("{stem}{ext}")
}

/// `Content-Disposition` for a download. Header values have to be ASCII, so a name
/// with other letters goes in twice: an ASCII stand-in, and the real name
/// percent-encoded (RFC 6266), which browsers use when it is there. So does one with
/// a sign that some browsers read differently there, such as "%".
fn content_disposition(disp: &str, fname: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._- ()+,".contains(c);
    if fname.chars().all(plain) {
        return format!("{disp}; filename=\"{fname}\"");
    }
    let ascii: String = fname
        .chars()
        .map(|c| if plain(c) { c } else { '_' })
        .collect();
    format!(
        "{disp}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        urlencoding::encode(fname)
    )
}

/// Where to save a received file in `dir` without overwriting a different file of the
/// same name: "report.pdf", then "report (2).pdf", "report (3).pdf"... A file that
/// already holds the same bytes as `file` is reused: then this also says true.
fn unique_dest(dir: &Path, fname: &str, file: &Path) -> (PathBuf, bool) {
    let size = fs::metadata(file).map(|m| m.len()).ok();
    let p = Path::new(fname);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p.extension().and_then(|s| s.to_str());
    for n in 1..1000 {
        let name = match (n, ext) {
            (1, _) => fname.to_string(),
            (_, Some(e)) => format!("{stem} ({n}).{e}"),
            (_, None) => format!("{stem} ({n})"),
        };
        let cand = dir.join(&name);
        match fs::metadata(&cand) {
            // A link that leads nowhere is something that is there, too.
            Err(_) if fs::symlink_metadata(&cand).is_err() => return (cand, false),
            Err(_) => {}
            Ok(m) if Some(m.len()) == size => {
                if same_bytes(&cand, file).unwrap_or(false) {
                    return (cand, true);
                }
            }
            Ok(_) => {}
        }
    }
    (dir.join(format!("{}-{fname}", Uuid::new_v4().simple())), false)
}

/// Removes what `save_received` left in `dir` when the computer or the hub ended in the middle of it.
fn remove_old_parts(dir: &Path) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let ours = name.to_str().and_then(|n| n.strip_prefix('.')?.strip_suffix(".part")).is_some_and(|id| Uuid::parse_str(id).is_ok());
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age.as_secs() > 3600));
        if ours && old {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Copies a received file into `dir`: whole or not at all, and never over another one, also if two
/// of the same name come at once.
fn save_received(dir: &Path, fname: &str, file: &Path) -> std::io::Result<PathBuf> {
    let there = |p: &Path| fs::symlink_metadata(p).is_ok();
    if let (dest, true) = unique_dest(dir, fname, file) {
        return Ok(dest);
    }
    remove_old_parts(dir);
    let part = dir.join(format!(".{}.part", Uuid::new_v4().simple()));
    let saved = copy_file(file, &part).and_then(|()| loop {
        let (dest, same) = unique_dest(dir, fname, file);
        if same {
            return Ok(dest);
        }
        // Unlike a rename, a link fails if there is a file of that name by now.
        match fs::hard_link(&part, &dest) {
            Ok(()) => return Ok(dest),
            Err(_) if there(&dest) => {}
            // Not every file system has links.
            // Only one can create the name, and then replaces what it created.
            Err(_) => match fs::File::create_new(&dest) {
                Ok(_) => {
                    let moved = fs::rename(&part, &dest);
                    if moved.is_err() {
                        let _ = fs::remove_file(&dest);
                    }
                    return moved.map(|()| dest);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            },
        }
    });
    let _ = fs::remove_file(&part);
    saved
}

/// Compares two files piece by piece: they can be larger than the memory.
fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut x, mut y) = (Vec::new(), Vec::new());
    loop {
        x.clear();
        y.clear();
        Read::by_ref(&mut a).take(1 << 16).read_to_end(&mut x)?;
        Read::by_ref(&mut b).take(1 << 16).read_to_end(&mut y)?;
        if x != y {
            return Ok(false);
        }
        if x.is_empty() {
            return Ok(true);
        }
    }
}

/// Copies a file without reading it into memory. Linux does it in the kernel, and on
/// file systems that can share the blocks nothing is copied at all.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::io::copy(&mut fs::File::open(from)?, &mut fs::File::create(to)?).map(|_| ())
}

/// Name for an image copied without a file, like a screenshot.
fn screenshot_name() -> String {
    chrono::Local::now()
        .format("Screenshot %Y-%m-%d at %H.%M.%S.png")
        .to_string()
}

/// PID of the `wl-paste --watch` process, so an in-place restart can stop it: exec skips
/// `kill_on_drop`, and the watcher would otherwise outlive the old hub.
static WATCHER_PID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

fn stop_clipboard_watcher() {
    let pid = WATCHER_PID.swap(0, std::sync::atomic::Ordering::SeqCst);
    if pid <= 0 {
        return;
    }
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    // Reap it here: after exec nothing would, and it would linger as a zombie.
    for _ in 0..40 {
        let mut status = 0;
        if unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

// ============================================================================
// Hub State & SSE Types
// ============================================================================
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClipItem {
    id: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mime: Option<String>,
    size: u64,
    sha256: String,
    device: String,
    platform: String,
    created_at: String,
}

#[derive(Debug, Clone, Serialize)]
struct PeerInfo {
    device: String,
    platform: String,
    connected_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Debug, Clone)]
struct SseBroadcast {
    event: String,
    /// Shared by everyone connected: a text clip can be megabytes long.
    data: Arc<str>,
}

/// The most text the history holds in all. Without a limit, 30 long texts (up to 16 MB
/// each) would stay in memory and be written to disk again on every copy.
const MAX_HISTORY_TEXT: usize = 32 * 1024 * 1024;

/// Drops the oldest clips over the history's limits. The newest always stays.
fn trim_history(items: &mut Vec<Arc<ClipItem>>, max_items: usize, max_text: usize) {
    items.truncate(max_items);
    let mut text = 0;
    let mut first = true;
    items.retain(|it| {
        let len = it.text.as_ref().map_or(0, |t| t.len());
        text += len;
        std::mem::take(&mut first) || len == 0 || text <= max_text
    });
}

/// For writing clips out, which goes through plain references.
fn refs(items: &[Arc<ClipItem>]) -> Vec<&ClipItem> {
    items.iter().map(|i| &**i).collect()
}

struct InnerState {
    items: Vec<Arc<ClipItem>>,
    /// Goes up with every change to `items`, so `save` knows whether the file has it.
    changes: u64,
    peers: HashMap<String, PeerInfo>,
    /// Files being written that no item points at yet (see `PendingFile`).
    pending: HashSet<String>,
}

/// A file on its way into `files_dir`: an upload still arriving, or a copy still being
/// made. Pruning removes every file no item points at, so without this a clip added
/// in the meantime would delete the half-written file and leave an item without one.
/// `add_item` takes the file over. Dropped before that (the upload failed or the
/// sender went away), it removes what was written.
struct PendingFile<'a> {
    state: &'a AppState,
    file_id: String,
}

impl<'a> PendingFile<'a> {
    fn new(state: &'a AppState, file_id: &str) -> Self {
        let mut g = state.inner.lock().unwrap();
        g.pending.insert(file_id.to_string());
        Self {
            state,
            file_id: file_id.to_string(),
        }
    }
}

impl Drop for PendingFile<'_> {
    fn drop(&mut self) {
        let mut g = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.pending.remove(&self.file_id) {
            let _ = fs::remove_file(self.state.files_dir.join(&self.file_id));
        }
    }
}

struct AppState {
    token: String,
    /// Changes once, if Tailscale only gets its address after the hub has started.
    ts_ip: Mutex<String>,
    port: u16,
    max_history: usize,
    max_upload_bytes: usize,
    files_dir: PathBuf,
    history_file: PathBuf,
    inner: Mutex<InnerState>,
    /// The `InnerState::changes` that `history_file` has. Locked while writing it, and
    /// taken before `inner`.
    saved: Mutex<u64>,
    /// Small pictures for the web app's list by `file_id`, `None` where there can't be one.
    thumbs: Mutex<HashMap<String, Option<Arc<thumb::Thumb>>>>,
    /// Making one takes the memory of the whole picture, so it is one at a time. While it
    /// lasts, this file has the picture's `file_id`: should the hub not survive it, the
    /// next start leaves that picture alone.
    making_thumb: Mutex<PathBuf>,
    tx: broadcast::Sender<SseBroadcast>,
    updater: update::Updater,
}

impl AppState {
    fn new(token: String, ts_ip: String, port: u16) -> Arc<Self> {
        let max_history = env::var("TAILCLIP_MAX_HISTORY")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(30);
        let max_upload_mb: usize = env::var("TAILCLIP_MAX_UPLOAD_MB")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(250);
        Self::open(token, ts_ip, port, data_dir(), max_history, max_upload_mb)
    }

    fn open(
        token: String,
        ts_ip: String,
        port: u16,
        ddir: PathBuf,
        max_history: usize,
        max_upload_mb: usize,
    ) -> Arc<Self> {
        let files_dir = ddir.join("files");
        let history_file = ddir.join("history.json");
        let _ = fs::create_dir_all(&files_dir);
        // Clip history and files are as private as the clipboard itself.
        for dir in [&ddir, &files_dir] {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }

        let mut items = Vec::new();
        if let Ok(raw) = fs::read_to_string(&history_file) {
            if let Ok(parsed) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) {
                // One that makes no sense must not cost the others.
                for it in parsed.into_iter().filter_map(|it| serde_json::from_value::<ClipItem>(it).ok()) {
                    if let Some(ref fid) = it.file_id {
                        if !files_dir.join(fid).is_file() {
                            continue;
                        }
                    }
                    items.push(Arc::new(it));
                }
                trim_history(&mut items, max_history, MAX_HISTORY_TEXT);
            }
        }

        let making_thumb = ddir.join("making-thumb");
        let mut thumbs = HashMap::new();
        if let Ok(fid) = fs::read_to_string(&making_thumb) {
            thumbs.insert(fid, None);
            let _ = fs::remove_file(&making_thumb);
        }

        let (tx, _) = broadcast::channel(64);
        Arc::new(Self {
            token,
            ts_ip: Mutex::new(ts_ip),
            port,
            max_history,
            max_upload_bytes: max_upload_mb * 1024 * 1024,
            files_dir,
            history_file,
            inner: Mutex::new(InnerState {
                items,
                changes: 0,
                peers: HashMap::new(),
                pending: HashSet::new(),
            }),
            saved: Mutex::new(0),
            thumbs: Mutex::new(thumbs),
            making_thumb: Mutex::new(making_thumb),
            tx,
            updater: update::Updater::new(),
        })
    }

    fn ts_ip(&self) -> String {
        self.ts_ip.lock().unwrap().clone()
    }

    /// Writes the history to its file and removes the files nothing points at any more.
    /// The clips have gone out to the other devices by then: with long texts in the
    /// history this takes a while. Blocking. Changes made while another call is writing
    /// are written together.
    fn save(&self) {
        let mut saved = self.saved.lock().unwrap_or_else(|e| e.into_inner());
        let (items, changes) = {
            let g = self.inner.lock().unwrap();
            (g.items.clone(), g.changes)
        };
        if *saved == changes {
            return;
        }
        let tmp = self.history_file.with_extension("json.tmp");
        let write = || -> std::io::Result<()> {
            let mut out = std::io::BufWriter::with_capacity(1 << 16, fs::File::create(&tmp)?);
            serde_json::to_writer(&mut out, &refs(&items))?;
            out.flush()?;
            fs::rename(&tmp, &self.history_file)
        };
        if write().is_ok() {
            *saved = changes;
        }
        self.prune_files_locked(&self.inner.lock().unwrap());
    }

    /// `save` for a request: off the async workers, and finished even if the client goes away.
    async fn save_soon(self: &Arc<Self>) {
        let state = Arc::clone(self);
        let _ = tokio::task::spawn_blocking(move || state.save()).await;
    }

    fn prune_files_locked(&self, inner: &InnerState) {
        let keep: HashSet<&str> = inner
            .items
            .iter()
            .filter_map(|i| i.file_id.as_deref())
            .collect();
        self.thumbs.lock().unwrap().retain(|name, _| keep.contains(name.as_str()));
        if let Ok(entries) = fs::read_dir(&self.files_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_file() {
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        if !keep.contains(name) && !inner.pending.contains(name) {
                            let _ = fs::remove_file(&p);
                        }
                    }
                }
            }
        }
    }

    fn peers_locked(peers: &HashMap<String, PeerInfo>) -> Vec<PeerInfo> {
        let mut seen: HashMap<(String, String), PeerInfo> = HashMap::new();
        for p in peers.values() {
            seen.insert((p.device.clone(), p.platform.clone()), p.clone());
        }
        let mut out: Vec<PeerInfo> = seen.into_values().collect();
        out.sort_by(|a, b| {
            a.platform
                .cmp(&b.platform)
                .then_with(|| a.device.cmp(&b.device))
        });
        out
    }

    fn broadcast(&self, event: &str, payload: &impl Serialize) {
        if let Ok(data) = serde_json::to_string(payload) {
            let _ = self.tx.send(SseBroadcast {
                event: event.to_string(),
                data: data.into(),
            });
        }
    }

    /// Adds a clip, sends it to everyone connected and saves the history. Blocking.
    fn add_item(&self, item: ClipItem) -> (Arc<ClipItem>, bool) {
        let added = self.insert(item);
        self.save();
        added
    }

    /// `add_item` without the saving, which the caller has to see to.
    fn insert(&self, item: ClipItem) -> (Arc<ClipItem>, bool) {
        let mut g = self.inner.lock().unwrap();
        // From here the item owns its file (or, for a duplicate, it is removed below).
        if let Some(ref fid) = item.file_id {
            g.pending.remove(fid);
        }
        if let Some(head) = g.items.first() {
            if head.sha256 == item.sha256 && head.kind == item.kind {
                if let Some(ref fid) = item.file_id {
                    if head.file_id.as_deref() != Some(fid.as_str()) {
                        let _ = fs::remove_file(self.files_dir.join(fid));
                    }
                }
                return (head.clone(), false);
            }
        }
        let item = Arc::new(item);
        g.items.insert(0, Arc::clone(&item));
        trim_history(&mut g.items, self.max_history, MAX_HISTORY_TEXT);
        g.changes += 1;
        self.broadcast("clip", &*item);
        (item, true)
    }

    /// The caller has to save, here and in `clear`.
    fn delete_item(&self, id: &str) -> bool {
        let mut g = self.inner.lock().unwrap();
        let before = g.items.len();
        g.items.retain(|it| it.id != id);
        if g.items.len() == before {
            return false;
        }
        g.changes += 1;
        self.broadcast("delete", &json!({ "id": id }));
        true
    }

    fn clear(&self) {
        let mut g = self.inner.lock().unwrap();
        g.items.clear();
        g.changes += 1;
        self.broadcast("clear", &json!({}));
    }
}

// ============================================================================
// HTTP Auth & Helpers
// ============================================================================
fn extract_token(headers: &HeaderMap, qs: &HashMap<String, String>) -> String {
    if let Some(v) = headers.get("x-tailclip-token").and_then(|v| v.to_str().ok()) {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Some(v) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let s = v.trim();
        if s.len() > 7 && s[..7].eq_ignore_ascii_case("bearer ") {
            return s[7..].trim().to_string();
        }
    }
    if let Some(t) = qs.get("token") {
        let t = t.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    // The browser adds the cookie by itself, also for a page from another port of this
    // computer or from another device of the tailnet. Such a page may not clear the list or send.
    if from_another_page(headers) {
        return String::new();
    }
    if let Some(cookie) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie.split(';') {
            if let Some((k, v)) = part.trim().split_once('=') {
                if k == "tailclip_token" && !v.is_empty() {
                    return urlencoding::decode(v)
                        .map(|s| s.into_owned())
                        .unwrap_or_else(|_| v.to_string());
                }
            }
        }
    }
    String::new()
}

/// Whether a browser says that the page behind a request isn't one of this hub's.
fn from_another_page(headers: &HeaderMap) -> bool {
    let text = |name| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    headers.contains_key(header::ORIGIN)
        && !text(header::ORIGIN).split_once("://").is_some_and(|(_, at)| at.eq_ignore_ascii_case(text(header::HOST)))
}

fn is_authed(state: &AppState, headers: &HeaderMap, qs: &HashMap<String, String>) -> bool {
    let tok = extract_token(headers, qs);
    !tok.is_empty() && ct_eq(&tok, &state.token)
}

/// Whether this is a name or an address, with a port or without. It ends up in scripts that people
/// run, and a `Host` header can say anything.
fn is_host(s: &str) -> bool {
    !s.is_empty() && s.len() <= 255 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b))
}

fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        if is_host(host) {
            return format!("http://{}", host);
        }
    }
    format!("http://{}:{}", state.ts_ip(), state.port)
}

fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Unauthorized" }))).into_response()
}

// ============================================================================
// HTTP Routes
// ============================================================================
/// A file of the web app. It is sent in full only to a browser that doesn't have this
/// version of it yet.
fn asset_response(headers: &HeaderMap, path: &str, ctype: &'static str, cache: &'static str) -> Response {
    let Some(asset) = assets::web(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let common = [
        (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
        (header::ETAG, HeaderValue::from_str(&asset.etag).expect("quoted hex")),
        (header::VARY, HeaderValue::from_static("accept-encoding")),
    ];
    if has_already(headers, &asset.etag) {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    match asset.gzip.filter(|_| takes_gzip(headers)) {
        Some(small) => (common, [(header::CONTENT_TYPE, ctype), (header::CONTENT_ENCODING, "gzip")], small).into_response(),
        None => (common, [(header::CONTENT_TYPE, ctype)], asset.data).into_response(),
    }
}

/// Whether the browser says it still has what `etag` names.
fn has_already(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
}

fn takes_gzip(headers: &HeaderMap) -> bool {
    headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).is_some_and(|v| {
        v.split(',').any(|e| {
            let mut parts = e.split(';').map(str::trim);
            parts.next().is_some_and(|n| n.eq_ignore_ascii_case("gzip"))
                && !parts.any(|q| q.strip_prefix("q=").and_then(|q| q.parse().ok()) == Some(0.0))
        })
    })
}

async fn handle_manifest(headers: HeaderMap) -> Response {
    asset_response(&headers, "web/manifest.json", "application/manifest+json", "no-cache")
}

/// App icons for the web UI, PWA and browser tab. Public like the manifest; fixed names only.
async fn handle_icon(AxumPath(name): AxumPath<String>, headers: HeaderMap) -> Response {
    let ctype = match name.as_str() {
        "favicon.ico" => "image/x-icon",
        "favicon-32.png" | "apple-touch-icon.png" | "icon-192.png" | "icon-512.png"
        | "icon-maskable-512.png" => "image/png",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    asset_response(&headers, &format!("web/icons/{name}"), ctype, "public, max-age=86400")
}

async fn handle_favicon(headers: HeaderMap) -> Response {
    handle_icon(AxumPath("favicon.ico".to_string()), headers).await
}

async fn handle_index(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if let Some(tok) = qs.get("token") {
        if ct_eq(tok.trim(), &state.token) {
            let cookie = format!(
                "tailclip_token={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000",
                urlencoding::encode(&state.token)
            );
            return (
                StatusCode::FOUND,
                [
                    (header::SET_COOKIE, cookie),
                    (header::CACHE_CONTROL, "no-store".to_string()),
                    (header::LOCATION, "/".to_string()),
                ],
                Body::empty(),
            )
                .into_response();
        }
    }
    let mut page = asset_response(&headers, "web/index.html", "text/html; charset=utf-8", "no-cache");
    // A page from another port of this computer, or another device of the tailnet, could show it
    // inside its own, signed in, and lead clicks to "Clear history".
    page.headers_mut().insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    page
}

async fn handle_health(State(state): State<Arc<AppState>>) -> Response {
    Json(json!({ "ok": true, "host": state.ts_ip(), "port": state.port, "version": VERSION }))
        .into_response()
}

async fn handle_login(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let tok = body.get("token").and_then(|v| v.as_str()).unwrap_or("").trim();
    if !ct_eq(tok, &state.token) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Invalid token" }))).into_response();
    }
    let cookie = format!(
        "tailclip_token={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000",
        urlencoding::encode(&state.token)
    );
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn handle_info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let peers = {
        let g = state.inner.lock().unwrap();
        AppState::peers_locked(&g.peers)
    };
    let ts_ip = state.ts_ip();
    // Not to be kept by the browser: the pairing link has the token in it.
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({
        "host": ts_ip,
        "port": state.port,
        "url": format!("http://{}:{}", ts_ip, state.port),
        "pair_url": format!("http://{}:{}/?token={}", ts_ip, state.port, urlencoding::encode(&state.token)),
        "hostname": hostname_str(),
        "peers": peers,
        "max_upload_mb": state.max_upload_bytes / (1024 * 1024),
        "version": VERSION,
        "update": state.updater.status(),
    })))
        .into_response()
}

async fn handle_latest(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let latest = state.inner.lock().unwrap().items.first().cloned();
    ([(header::CACHE_CONTROL, "no-store")], Json(json!({ "item": latest.as_deref() }))).into_response()
}

async fn handle_history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let (items, peers) = {
        let g = state.inner.lock().unwrap();
        (g.items.clone(), AppState::peers_locked(&g.peers))
    };
    #[derive(Serialize)]
    struct History<'a> {
        items: Vec<&'a ClipItem>,
        peers: Vec<PeerInfo>,
    }
    let gzip = takes_gzip(&headers);
    // Off the async workers: with long texts this is megabytes to write out and pack.
    let body = tokio::task::spawn_blocking(move || {
        let json = serde_json::to_vec(&History { items: refs(&items), peers }).unwrap_or_default();
        if gzip { assets::gzip(&json, 1) } else { json }
    })
    .await;
    let Ok(body) = body else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut resp = (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
            (header::VARY, "accept-encoding"),
        ],
        body,
    )
        .into_response();
    if gzip {
        resp.headers_mut().insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    resp
}

struct PeerGuard {
    state: Arc<AppState>,
    sub_id: String,
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let mut g = self.state.inner.lock().unwrap();
        if g.peers.remove(&self.sub_id).is_some() {
            let peers = AppState::peers_locked(&g.peers);
            self.state.broadcast("peers", &peers);
        }
    }
}

async fn handle_events(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let device: String = qs
        .get("device")
        .cloned()
        .or_else(|| {
            headers
                .get("x-tailclip-device")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "Web".into())
        .chars()
        .take(64)
        .collect();
    let platform: String = qs
        .get("platform")
        .cloned()
        .or_else(|| {
            headers
                .get("x-tailclip-platform")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "web".into())
        .chars()
        .take(32)
        .collect();
    let version: Option<String> = qs
        .get("version")
        .cloned()
        .or_else(|| {
            headers
                .get("x-tailclip-version")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
        .map(|v| v.chars().take(24).collect());

    let sub_id = Uuid::new_v4().simple().to_string()[..12].to_string();
    let rx = state.tx.subscribe();
    let (init_payload, known) = {
        let mut g = state.inner.lock().unwrap();
        g.peers.insert(
            sub_id.clone(),
            PeerInfo {
                device,
                platform,
                connected_at: Utc::now().timestamp(),
                version,
            },
        );
        let peers = AppState::peers_locked(&g.peers);
        state.broadcast("peers", &peers);
        let mut hello = json!({
            "peers": peers,
            "version": VERSION,
            "agents": assets::agent_hashes(),
            "update": state.updater.status(),
            "keeps": state.max_history,
        });
        // The web app has a list already, and only wants to know if it is still right.
        if qs.contains_key("ids") {
            hello["ids"] = g.items.iter().map(|i| i.id.as_str()).collect();
        } else {
            hello["latest"] = json!(g.items.first().map(|i| &**i));
        }
        let known: Arc<str> = json!({ "created_at": g.items.first().map(|i| &i.created_at) }).to_string().into();
        (hello.to_string(), known)
    };

    let guard = PeerGuard {
        state: Arc::clone(&state),
        sub_id,
    };

    let hello = futures_util::stream::once(async move {
        Ok::<Event, Infallible>(Event::default().event("hello").data(init_payload))
    });

    // A device that stopped reading for so long that it has missed something is hung up on. When it
    // connects again, it hears what there is. Most don't take the newest clip from that, so they get
    // it now, unless what they had last, which is `known`, is as new: what came after it can be
    // deleted by now.
    let updates = futures_util::stream::unfold(Some((rx, guard, known)), |on| async {
        let (mut rx, guard, known) = on?;
        match rx.recv().await {
            Ok(msg) => {
                let known = if msg.event == "clip" { Arc::clone(&msg.data) } else { known };
                Some((Ok::<Event, Infallible>(Event::default().event(msg.event).data(msg.data)), Some((rx, guard, known))))
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let newest = guard.state.inner.lock().unwrap().items.first().cloned()?;
                let known = serde_json::from_str::<Value>(&known).ok().and_then(|k| Some(k["created_at"].as_str()?.to_string()));
                let data = serde_json::to_string(&*newest).ok().filter(|_| known.is_none_or(|k| newest.created_at > k))?;
                Some((Ok(Event::default().event("clip").data(data)), None))
            }
            Err(broadcast::error::RecvError::Closed) => None,
        }
    });

    let stream = hello.chain(updates);
    let mut resp = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)).text("keepalive"))
        .into_response();
    resp.headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

async fn handle_get_file(
    State(state): State<Arc<AppState>>,
    AxumPath(item_id): AxumPath<String>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let item = {
        let g = state.inner.lock().unwrap();
        g.items.iter().find(|it| it.id == item_id).cloned()
    };
    let Some(item) = item else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "File not found" }))).into_response();
    };
    let Some(fid) = item.file_id.clone() else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "File not found" }))).into_response();
    };
    let fpath = state.files_dir.join(&fid);
    // What an id names never changes, but it can be deleted: a browser has to ask each time.
    let cache = "private, no-cache";
    if qs.contains_key("thumb") && item.kind == "image" {
        let etag = format!("\"{}-small\"", item.sha256);
        if has_already(&headers, &etag) {
            return (StatusCode::NOT_MODIFIED, [(header::CACHE_CONTROL, cache)]).into_response();
        }
        let (st, name) = (Arc::clone(&state), fid.clone());
        if let Ok(Some(small)) = tokio::task::spawn_blocking(move || thumb_of(&st, &name)).await {
            return (
                [
                    (header::CONTENT_TYPE, small.mime),
                    (header::ETAG, etag.as_str()),
                    (header::CACHE_CONTROL, cache),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'"),
                ],
                small.data.clone(),
            )
                .into_response();
        }
    }
    let etag = HeaderValue::from_str(&format!("\"{}\"", item.sha256)).ok();
    if etag.as_ref().and_then(|t| t.to_str().ok()).is_some_and(|t| has_already(&headers, t)) {
        return (StatusCode::NOT_MODIFIED, [(header::CACHE_CONTROL, cache)]).into_response();
    }
    let Ok(file) = tokio::fs::File::open(&fpath).await else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "File missing on disk" })))
            .into_response();
    };
    let size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let mime = item
        .mime
        .clone()
        .filter(|m| HeaderValue::from_str(m).is_ok())
        .unwrap_or_else(|| "application/octet-stream".into());
    let fname = safe_filename(item.filename.as_deref().unwrap_or("file.bin"));
    // Files come from any device on the tailnet, so the browser must never run them as
    // a page on the hub's origin: only raster images are shown inline, and every
    // response is sandboxed and must not be sniffed as another type.
    let inline_ok = matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif" | "image/bmp"
    );
    let disp = if inline_ok && qs.get("inline").map(|s| s.as_str()) == Some("1") {
        "inline"
    } else {
        "attachment"
    };

    let stream = ReaderStream::with_capacity(file, 256 * 1024);
    let mut resp = Response::builder();
    if let Some(etag) = etag {
        resp = resp.header(header::ETAG, etag);
    }
    resp.status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, size.to_string())
        .header(header::CONTENT_DISPOSITION, content_disposition(disp, &fname))
        .header(header::CACHE_CONTROL, cache)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// The small version of a picture, made the first time a list asks for it. Blocking.
fn thumb_of(state: &AppState, fid: &str) -> Option<Arc<thumb::Thumb>> {
    let ready = || state.thumbs.lock().unwrap().get(fid).cloned();
    if let Some(thumb) = ready() {
        return thumb;
    }
    let making = state.making_thumb.lock().unwrap_or_else(|e| e.into_inner());
    // Another request may have made it while this one waited.
    if let Some(thumb) = ready() {
        return thumb;
    }
    let _ = fs::write(&*making, fid);
    let made = thumb::make(&state.files_dir.join(fid)).map(Arc::new);
    let _ = fs::remove_file(&*making);
    state.thumbs.lock().unwrap().insert(fid.to_string(), made.clone());
    made
}

async fn handle_install_script(
    State(state): State<Arc<AppState>>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let (fname, ctype, substitute) = match name.as_str() {
        "macos.sh" => ("install_macos.sh", "text/plain; charset=utf-8", true),
        "macos_agent.py" => ("macos_agent.py", "text/x-python; charset=utf-8", false),
        "windows.ps1" => ("install_windows.ps1", "text/plain; charset=utf-8", true),
        "windows_agent.ps1" => ("windows_agent.ps1", "text/plain; charset=utf-8", false),
        "android-termux.sh" => ("android_termux.sh", "text/plain; charset=utf-8", true),
        _ => return (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response(),
    };
    let Some(raw) = assets::get(&format!("clients/{fname}")) else {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "Script missing" }))).into_response();
    };
    // Agents are served byte for byte: they compare their own file's hash with the one
    // the hub advertises, so any change here would make them update forever.
    let body = if substitute {
        String::from_utf8_lossy(&raw)
            .replace("__HUB_URL__", &base_url(&state, &headers))
            .replace("__TOKEN__", &state.token)
            .into_bytes()
    } else {
        raw.into_owned()
    };
    (
        [
            (header::CONTENT_TYPE, ctype),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

async fn handle_clear(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    state.clear();
    state.save_soon().await;
    Json(json!({ "ok": true })).into_response()
}

async fn handle_delete_item(
    State(state): State<Arc<AppState>>,
    AxumPath(item_id): AxumPath<String>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let ok = state.delete_item(&item_id);
    state.save_soon().await;
    (
        if ok { StatusCode::OK } else { StatusCode::NOT_FOUND },
        Json(json!({ "ok": ok })),
    )
        .into_response()
}

// ============================================================================
// Updates and pairing
// ============================================================================
async fn handle_update_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    Json(state.updater.status()).into_response()
}

async fn handle_update_check(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let st = Arc::clone(&state);
    let status = tokio::task::spawn_blocking(move || {
        st.updater.check(&|s| st.broadcast("update", s))
    })
    .await;
    match status {
        Ok(s) => Json(s).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn handle_update_install(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    let status = state.updater.status();
    if status.state == "installing" || status.state == "restarting" {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "An update is already in progress.", "update": status })),
        )
            .into_response();
    }
    if !status.available || !status.can_install {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "There's no update this hub can install.", "update": status })),
        )
            .into_response();
    }
    start_install(Arc::clone(&state));
    (StatusCode::ACCEPTED, Json(state.updater.status())).into_response()
}

/// Installs the pending update in the background and restarts into it. Progress reaches
/// web apps as `update` events.
fn start_install(state: Arc<AppState>) {
    tokio::spawn(async move {
        let st = Arc::clone(&state);
        let res = tokio::task::spawn_blocking(move || {
            st.updater.install(&|s| st.broadcast("update", s))
        })
        .await;
        if let Ok(Ok(exe)) = res {
            println!("[TailClip-RS] Updated; restarting into {}", exe.display());
            // Give open event streams a moment to deliver the "restarting" state.
            tokio::time::sleep(Duration::from_millis(700)).await;
            stop_clipboard_watcher();
            restart(&state, || update::exec_into(&exe)).await;
        }
    });
}

/// Saves what is still on its way to the disk, then runs `exec`, which replaces this
/// process along with every write that isn't finished.
async fn restart(state: &Arc<AppState>, exec: impl FnOnce()) {
    state.save_soon().await;
    exec();
}

/// Checks for a release shortly after start and then every few hours.
fn start_update_checks(state: Arc<AppState>) {
    if !update::auto_check_enabled() {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        loop {
            let st = Arc::clone(&state);
            let status = tokio::task::spawn_blocking(move || {
                st.updater.check(&|s| st.broadcast("update", s))
            })
            .await;
            if let Ok(s) = status {
                if s.available && s.can_install && update::auto_install_enabled() {
                    start_install(Arc::clone(&state));
                }
            }
            tokio::time::sleep(update::check_interval()).await;
        }
    });
}

/// QR code of the pairing link, for adding a phone with its camera.
async fn handle_pair_qr(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }
    // Same link as the pairing text: the Tailscale address, even when this page was
    // opened on the hub itself through 127.0.0.1.
    let ts_ip = state.ts_ip();
    let base = if ts_ip == "127.0.0.1" {
        base_url(&state, &headers)
    } else {
        format!("http://{}:{}", ts_ip, state.port)
    };
    let url = format!("{}/?token={}", base, urlencoding::encode(&state.token));
    let Ok(code) = qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M)
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(200, 200)
        .quiet_zone(true)
        .dark_color(qrcode::render::svg::Color("#000000"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build();
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        svg,
    )
        .into_response()
}

async fn handle_post_clip(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(qs): Query<HashMap<String, String>>,
    body: Body,
) -> Response {
    if !is_authed(&state, &headers, &qs) {
        return unauthorized();
    }

    let ctype = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .trim()
        .to_lowercase();

    let mut origin: String = headers
        .get("x-tailclip-device")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or_else(|| qs.get("device").cloned())
        .unwrap_or_else(|| "Unknown".into())
        .chars()
        .take(64)
        .collect();

    let mut platform: String = headers
        .get("x-tailclip-platform")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or_else(|| qs.get("platform").cloned())
        .unwrap_or_else(|| "unknown".into())
        .chars()
        .take(32)
        .collect();

    let item_id = Uuid::new_v4().simple().to_string()[..12].to_string();

    let raw_fname = headers
        .get("x-tailclip-filename")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or_else(|| qs.get("filename").cloned())
        .unwrap_or_default();

    // JSON without a file name is a text clip. With one, it is a file that happens to
    // be JSON (every client names the files it sends) and is stored like any other.
    if ctype == "application/json" && raw_fname.is_empty() {
        let Ok(bytes) = axum::body::to_bytes(body, 16 * 1024 * 1024).await else {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Failed reading body" })))
                .into_response();
        };
        let Ok(payload) = serde_json::from_slice::<Value>(&bytes) else {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Invalid JSON" })))
                .into_response();
        };
        let text = payload
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if text.is_empty() {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Empty text" })))
                .into_response();
        }
        if let Some(d) = payload.get("device").and_then(|v| v.as_str()) {
            if !d.is_empty() {
                origin = d.chars().take(64).collect();
            }
        }
        if let Some(p) = payload.get("platform").and_then(|v| v.as_str()) {
            if !p.is_empty() {
                platform = p.chars().take(32).collect();
            }
        }
        let digest = hex::encode(Sha256::digest(text.as_bytes()));
        let preview: String = text.chars().take(280).collect();
        let size = text.len() as u64;
        let item = ClipItem {
            id: item_id,
            kind: "text".into(),
            text: Some(text),
            preview: Some(preview),
            filename: None,
            file_id: None,
            mime: None,
            size,
            sha256: digest,
            device: origin,
            platform,
            created_at: Utc::now().to_rfc3339(),
        };
        let (saved, is_new) = state.insert(item);
        state.save_soon().await;
        return Json(json!({ "ok": true, "duplicate": !is_new, "item": &*saved })).into_response();
    }

    // Stream binary upload directly to disk with incremental SHA-256
    let decoded_fname = urlencoding::decode(&raw_fname)
        .map(|s| s.into_owned())
        .unwrap_or(raw_fname);

    let fname = if decoded_fname.is_empty() {
        // The list is alphabetical: the first for text is "asm", for JPEG "jfif".
        let ext = match ctype.as_str() {
            "text/plain" => "txt",
            "text/html" => "html",
            "image/jpeg" => "jpg",
            _ => mime_guess::get_mime_extensions_str(&ctype)
                .and_then(|exts| exts.first().copied())
                .unwrap_or("bin"),
        };
        safe_filename(&format!("clip-{}.{}", item_id, ext))
    } else {
        safe_filename(&decoded_fname)
    };

    let mut kind = headers
        .get("x-tailclip-kind")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_lowercase())
        .or_else(|| qs.get("kind").map(|s| s.to_lowercase()))
        .unwrap_or_default();
    if kind.is_empty() {
        kind = if ctype.starts_with("image/") {
            "image".into()
        } else {
            "file".into()
        };
    }

    let file_id = format!("{}-{}", item_id, fname);
    let dest = state.files_dir.join(&file_id);
    // Until the item is added, this keeps the file from being pruned by other clips
    // and removes it on every way out of here, including a sender that goes away.
    let _pending = PendingFile::new(&state, &file_id);
    let Ok(mut out) = tokio::fs::File::create(&dest).await else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Cannot create file" })),
        )
            .into_response();
    };

    let mut hasher = Sha256::new();
    let mut total: usize = 0;
    let mut stream = body.into_data_stream();
    loop {
        // A sender that dropped off the network would keep its half of a file here for good.
        let next = tokio::time::timeout(Duration::from_secs(120), stream.next()).await;
        let chunk = match next {
            Ok(Some(chunk)) => chunk.map_err(|_| ()),
            Ok(None) => break,
            Err(_) => Err(()),
        };
        match chunk {
            Ok(data) => {
                total += data.len();
                if total > state.max_upload_bytes {
                    return (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        Json(json!({ "error": "Payload exceeds limit" })),
                    )
                        .into_response();
                }
                hasher.update(&data);
                if out.write_all(&data).await.is_err() {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": "Write failed" })),
                    )
                        .into_response();
                }
            }
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Stream interrupted" })),
                )
                    .into_response();
            }
        }
    }
    if total == 0 {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "Empty body" }))).into_response();
    }
    // The last write may still be on its way to the file; a failure shows up here.
    if out.flush().await.is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Write failed" })),
        )
            .into_response();
    }

    let mime = if ctype != "application/octet-stream" {
        ctype
    } else {
        mime_guess::from_path(&fname)
            .first_or_octet_stream()
            .essence_str()
            .to_string()
    };

    let item = ClipItem {
        id: item_id,
        kind,
        text: None,
        preview: None,
        filename: Some(fname),
        file_id: Some(file_id),
        mime: Some(mime),
        size: total as u64,
        sha256: hex::encode(hasher.finalize()),
        device: origin,
        platform,
        created_at: Utc::now().to_rfc3339(),
    };
    let (saved, is_new) = state.insert(item);
    state.save_soon().await;
    Json(json!({ "ok": true, "duplicate": !is_new, "item": &*saved })).into_response()
}

// ============================================================================
// Built-in Linux Wayland Clipboard Sync Agent (Zero-overhead in-process!)
// ============================================================================
/// What the agent knows about this computer's clipboard. Locked while a received clip is
/// put on it, and while something copied here becomes a clip, so neither can overtake the
/// other. When both locks are needed, this one is taken before `AppState::inner`.
#[derive(Default)]
struct AgentSyncState {
    /// SHA-256 of what is on the clipboard: put there by the agent, or copied here and sent.
    last_sha: String,
    /// Goes up with every clip put on the clipboard. What was read before is then outdated.
    writes: u64,
    /// Discovered Wayland display socket name; passed via child `.env(...)` instead of mutating `environ`.
    wayland_display: Option<String>,
}

fn wl_list_types(wl_paste: &str, display: Option<&str>) -> Vec<String> {
    let mut cmd = Command::new(wl_paste);
    if let Some(d) = display {
        cmd.env("WAYLAND_DISPLAY", d);
    }
    cmd.arg("--list-types")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn wl_get(wl_paste: &str, display: Option<&str>, mime: &str) -> Option<Vec<u8>> {
    let mut cmd = Command::new(wl_paste);
    if let Some(d) = display {
        cmd.env("WAYLAND_DISPLAY", d);
    }
    let out = cmd
        .args(["--no-newline", "--type", mime])
        .output()
        .ok()?;
    if out.status.success() && !out.stdout.is_empty() {
        Some(out.stdout)
    } else {
        None
    }
}

/// Runs `wl-copy` and waits until the clipboard has the data: it goes to the background
/// once the compositor has confirmed that.
fn wl_set(wl_copy: &str, display: Option<&str>, mime: &str, data: &[u8]) {
    let mut cmd = Command::new(wl_copy);
    if let Some(d) = display {
        cmd.env("WAYLAND_DISPLAY", d);
    }
    let Ok(mut child) = cmd
        .args(["--type", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let stdin = child.stdin.take();
    std::thread::scope(|s| {
        // On a thread: writing more than a pipe holds waits for as long as nobody reads.
        s.spawn(move || {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(data);
            }
        });
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // Stuck: don't hold up the clipboard for it. This ends the writing too.
        let _ = child.kill();
        let _ = child.wait();
    });
}

/// Puts a received clip on the clipboard, unless a newer clip exists by now: that one is
/// there already (copied here) or about to be (received). Returns whether it did.
fn put_received(
    state: &AppState,
    sync: &Mutex<AgentSyncState>,
    wl_copy: &str,
    item: (&str, &str),
    mime: &str,
    data: &[u8],
) -> bool {
    let (id, sha) = item;
    let mut g = sync.lock().unwrap_or_else(|e| e.into_inner());
    if state.inner.lock().unwrap().items.iter().position(|i| i.id == id).is_some_and(|n| n > 0) {
        return false;
    }
    g.last_sha = sha.to_string();
    g.writes += 1;
    let display = g.wayland_display.clone();
    wl_set(wl_copy, display.as_deref(), mime, data);
    true
}

fn send_notify(notify_bin: &str, title: &str, body: &str) {
    {
        if let Ok(mut child) = Command::new(notify_bin)
            .args(["-a", "TailClip", "-t", "3500", "--", title, body])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

/// Waits for the next `clip` event. If this receiver fell behind and the channel
/// dropped messages (`Lagged`), it resumes from the hub's current head item instead
/// of giving up, so a burst of events can never end the subscriber loop.
/// Returns `None` only when the channel is closed.
async fn next_clip(
    rx: &mut broadcast::Receiver<SseBroadcast>,
    head: &impl Fn() -> Option<Arc<ClipItem>>,
) -> Option<Arc<ClipItem>> {
    loop {
        match rx.recv().await {
            Ok(msg) => {
                if msg.event != "clip" {
                    continue;
                }
                if let Ok(item) = serde_json::from_str::<ClipItem>(&msg.data) {
                    return Some(Arc::new(item));
                }
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                eprintln!("[TailClip-RS] Agent lagged, skipped {skipped} events; resyncing to latest");
                if let Some(item) = head() {
                    return Some(item);
                }
            }
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
}

/// Writes a remote item to the local Wayland clipboard (and ~/Downloads/TailClip for files).
/// Blocking: call from `spawn_blocking`.
fn apply_remote_item(
    state: &AppState,
    sync: &Mutex<AgentSyncState>,
    wl_copy: &str,
    notify_bin: &str,
    dl_dir: &Path,
    item: &ClipItem,
) {
    if !item.sha256.is_empty() && sync.lock().unwrap().last_sha == item.sha256 {
        return;
    }
    let clip = (item.id.as_str(), item.sha256.as_str());
    if item.kind == "text" {
        if let Some(txt) = &item.text {
            put_received(state, sync, wl_copy, clip, "text/plain;charset=utf-8", txt.as_bytes());
        }
        return;
    }
    let Some(fid) = &item.file_id else {
        return;
    };
    let stored = state.files_dir.join(fid);
    let fname = item
        .filename
        .clone()
        .unwrap_or_else(|| format!("clip-{}.bin", item.id));
    let is_png = item.kind == "image"
        && (item.mime.as_deref() == Some("image/png") || fname.to_lowercase().ends_with(".png"));
    // The folder may have been deleted since the start.
    let _ = fs::create_dir_all(dl_dir);
    let dest = save_received(dl_dir, &fname, &stored);
    if let Err(e) = &dest {
        eprintln!("couldn't save {fname} in {}: {e}", dl_dir.display());
        // A picture can still be pasted. Of any other file there is nothing to paste then.
        if !is_png {
            send_notify(
                notify_bin,
                &format!("{fname} from {}", item.device),
                "Couldn't save it to Downloads/TailClip.",
            );
            return;
        }
    }
    if is_png {
        let Ok(data) = fs::read(&stored) else {
            return;
        };
        if put_received(state, sync, wl_copy, clip, "image/png", &data) {
            send_notify(
                notify_bin,
                &format!("Image from {}", item.device),
                "It's on your clipboard. Press Ctrl+V to paste.",
            );
        }
    } else if let Ok(dest) = dest {
        let uri = format!(
            "file://{}\r\n",
            urlencoding::encode(&dest.to_string_lossy()).replace("%2F", "/")
        );
        let pasteable = put_received(state, sync, wl_copy, clip, "text/uri-list", uri.as_bytes());
        let saved = dest.file_name().and_then(|n| n.to_str()).unwrap_or(&fname).to_string();
        send_notify(
            notify_bin,
            &format!("{} from {}", saved, item.device),
            if pasteable {
                "Saved to Downloads/TailClip. Paste it in your file manager with Ctrl+V."
            } else {
                "Saved to Downloads/TailClip."
            },
        );
    }
}

/// The Wayland display to use: the one named in `WAYLAND_DISPLAY`, or else the first one
/// in the session's runtime folder that answers. The hub can start before the desktop
/// does, and the desktop can come back under another name after a crash or a new login,
/// leaving its old socket behind. `None` on a machine without a desktop.
fn wayland_display(runtime_dir: &Path, given: &str) -> Option<String> {
    let answers = |name: &str| std::os::unix::net::UnixStream::connect(runtime_dir.join(name)).is_ok();
    if !given.is_empty() && answers(given) {
        return Some(given.to_string());
    }
    let mut names: Vec<String> = fs::read_dir(runtime_dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
        .collect();
    names.sort();
    names.into_iter().find(|n| answers(n))
}

const WATCH_RETRY: Duration = Duration::from_secs(2);

/// How long to wait before starting `wl-paste --watch` again. Where it can't work (it isn't
/// installed, or the desktop doesn't let programs watch the clipboard) it ends at once
/// every time, so the wait grows to a minute.
fn next_retry(last: Duration, ran: Duration) -> Duration {
    if ran < Duration::from_secs(5) {
        (last * 2).min(Duration::from_secs(60))
    } else {
        WATCH_RETRY
    }
}

fn start_embedded_agent(state: Arc<AppState>) {
    let device = env::var("TAILCLIP_DEVICE").unwrap_or_else(|_| hostname_str());
    // Override with TAILCLIP_WL_PASTE / TAILCLIP_WL_COPY / TAILCLIP_NOTIFY when the tools
    // are not on the service's PATH (e.g. installed through Nix).
    let wl_paste = env::var("TAILCLIP_WL_PASTE").unwrap_or_else(|_| which_or("wl-paste", "wl-paste"));
    let wl_copy = env::var("TAILCLIP_WL_COPY").unwrap_or_else(|_| which_or("wl-copy", "wl-copy"));
    let notify_bin = env::var("TAILCLIP_NOTIFY")
        .or_else(|_| env::var("TAILCLIP_NOTIFY_SEND"))
        .unwrap_or_else(|_| which_or("notify-send", "notify-send"));
    let dl_dir = downloads_dir();
    let _ = fs::create_dir_all(&dl_dir);

    let sync_state = Arc::new(Mutex::new(AgentSyncState {
        last_sha: String::new(),
        writes: 0,
        wayland_display: env::var("WAYLAND_DISPLAY").ok().filter(|s| !s.is_empty()),
    }));

    // Register local host in peers map
    {
        let mut g = state.inner.lock().unwrap();
        g.peers.insert(
            "local-linux".into(),
            PeerInfo {
                device: device.clone(),
                platform: "linux".into(),
                connected_at: Utc::now().timestamp(),
                version: Some(VERSION.into()),
            },
        );
    }

    // 1. Remote -> Local clipboard task (subscribes directly to in-process broadcast channel!)
    let st_rx = Arc::clone(&state);
    let sync_rx = Arc::clone(&sync_state);
    let dev_rx = device.clone();
    let wl_copy_rx = wl_copy.clone();
    let notify_rx = notify_bin.clone();
    let dl_rx = dl_dir.clone();
    tokio::spawn(async move {
        let mut rx = st_rx.tx.subscribe();
        let head_state = Arc::clone(&st_rx);
        let head = move || head_state.inner.lock().unwrap().items.first().cloned();
        // Only returns None once the hub's broadcast channel is closed (shutdown).
        while let Some(item) = next_clip(&mut rx, &head).await {
            if item.device == dev_rx {
                continue;
            }
            let st = Arc::clone(&st_rx);
            let sync = Arc::clone(&sync_rx);
            let wl_copy = wl_copy_rx.clone();
            let notify = notify_rx.clone();
            let dl = dl_rx.clone();
            // Disk I/O and wl-copy writes block, so keep them off the async workers.
            let _ = tokio::task::spawn_blocking(move || {
                apply_remote_item(&st, &sync, &wl_copy, &notify, &dl, &item);
            })
            .await;
        }
    });

    // 2. Local Wayland clipboard -> Hub task (event-driven `wl-paste --watch`, 0% idle CPU)
    tokio::spawn(async move {
        let max_auto: u64 = 150 * 1024 * 1024;
        let mut retry = WATCH_RETRY;
        loop {
            let rt = env::var("XDG_RUNTIME_DIR")
                .unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
            let given = sync_state
                .lock()
                .unwrap()
                .wayland_display
                .clone()
                .unwrap_or_default();
            // Without a desktop there is no clipboard to watch: look again, start nothing.
            let Some(display) = wayland_display(Path::new(&rt), &given) else {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            };
            sync_state.lock().unwrap().wayland_display = Some(display.clone());

            let mut cmd = tokio::process::Command::new(&wl_paste);
            cmd.env("WAYLAND_DISPLAY", &display)
                .args(["--watch", "echo", "CHANGED"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            #[cfg(target_os = "linux")]
            unsafe {
                cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
            let started = Instant::now();
            let child = cmd.spawn();

            match child {
                Ok(mut proc) => {
                    if let Some(pid) = proc.id() {
                        WATCHER_PID.store(pid as i32, std::sync::atomic::Ordering::SeqCst);
                    }
                    if let Some(stdout) = proc.stdout.take() {
                        let mut lines = BufReader::new(stdout).lines();
                        while let Ok(Some(_)) = lines.next_line().await {
                            let st_c = Arc::clone(&state);
                            let sync_c = Arc::clone(&sync_state);
                            let wlp = wl_paste.clone();
                            let dev = device.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                ingest_local_clipboard(&st_c, &sync_c, &wlp, &dev, max_auto);
                            })
                            .await;
                        }
                    }
                    let _ = proc.wait().await;
                }
                Err(_) => {}
            }
            retry = next_retry(retry, started.elapsed());
            tokio::time::sleep(retry).await;
        }
    });
}

const TEXT_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];

/// The copied text, if there is any.
fn wl_get_text(wl_paste: &str, display: Option<&str>, types: &[String]) -> Option<String> {
    let mime = TEXT_TYPES.into_iter().find(|m| types.iter().any(|t| t == m))?;
    let raw = wl_get(wl_paste, display, mime)?;
    Some(String::from_utf8_lossy(&raw).into_owned()).filter(|t| !t.is_empty())
}

/// Password managers (KeePassXC, KDE apps) mark secrets so clipboard tools skip them.
fn is_secret(wl_paste: &str, display: Option<&str>, types: &[String]) -> bool {
    types.iter().any(|t| t == "x-kde-passwordManagerHint")
        && wl_get(wl_paste, display, "x-kde-passwordManagerHint").is_none_or(|v| v.starts_with(b"secret"))
}

fn ingest_local_clipboard(
    state: &AppState,
    sync: &Mutex<AgentSyncState>,
    wl_paste: &str,
    device: &str,
    max_auto: u64,
) {
    // Reading can take a while. A clip received meanwhile replaced what was read, and
    // announces itself as the next change: then nothing here is worth sending any more.
    let (seen, display) = {
        let g = sync.lock().unwrap();
        (g.writes, g.wayland_display.clone())
    };
    let disp = display.as_deref();
    let types = wl_list_types(wl_paste, disp);
    if types.is_empty() {
        return;
    }
    if is_secret(wl_paste, disp, &types) {
        return;
    }

    // 1. Copied file(s) (text/uri-list)
    if types.iter().any(|t| t == "text/uri-list") {
        if let Some(raw) = wl_get(wl_paste, disp, "text/uri-list") {
            let text = String::from_utf8_lossy(&raw);
            for line in text
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .take(5)
            {
                if let Some(rest) = line.strip_prefix("file://") {
                    let path_str = urlencoding::decode(rest)
                        .map(|s| s.into_owned())
                        .unwrap_or_else(|_| rest.to_string());
                    let p = Path::new(&path_str);
                    if let Ok(meta) = fs::metadata(p) {
                        if meta.is_file() && meta.len() > 0 && meta.len() <= max_auto {
                            if let Ok(mut f) = fs::File::open(p) {
                                let mut hasher = Sha256::new();
                                let mut buf = [0u8; 65536];
                                while let Ok(n) = f.read(&mut buf) {
                                    if n == 0 {
                                        break;
                                    }
                                    hasher.update(&buf[..n]);
                                }
                                let sha = hex::encode(hasher.finalize());
                                {
                                    let g = sync.lock().unwrap();
                                    if g.writes != seen {
                                        return;
                                    }
                                    if g.last_sha == sha {
                                        continue;
                                    }
                                }
                                let fname = safe_filename(
                                    p.file_name().and_then(|n| n.to_str()).unwrap_or("file.bin"),
                                );
                                let item_id = Uuid::new_v4().simple().to_string()[..12].to_string();
                                let file_id = format!("{}-{}", item_id, fname);
                                let dest = state.files_dir.join(&file_id);
                                // Not pruned by a clip that arrives during the copy.
                                let _pending = PendingFile::new(state, &file_id);
                                if fs::copy(p, &dest).is_ok() {
                                    // Held until the clip is in the history: nothing received overtakes it.
                                    let mut g = sync.lock().unwrap();
                                    if g.writes != seen || g.last_sha == sha {
                                        let _ = fs::remove_file(&dest);
                                        if g.writes != seen {
                                            return;
                                        }
                                        continue;
                                    }
                                    g.last_sha = sha.clone();
                                    let mime = mime_guess::from_path(&fname)
                                        .first_or_octet_stream()
                                        .essence_str()
                                        .to_string();
                                    let kind = if mime.starts_with("image/") {
                                        "image"
                                    } else {
                                        "file"
                                    };
                                    state.add_item(ClipItem {
                                        id: item_id,
                                        kind: kind.into(),
                                        text: None,
                                        preview: None,
                                        filename: Some(fname),
                                        file_id: Some(file_id),
                                        mime: Some(mime),
                                        size: meta.len(),
                                        sha256: sha,
                                        device: device.into(),
                                        platform: "linux".into(),
                                        created_at: Utc::now().to_rfc3339(),
                                    });
                                } else {
                                    let _ = fs::remove_file(&dest);
                                }
                            }
                        }
                    }
                }
            }
            return;
        }
    }

    // 2. Copied PNG screenshot/image, unless it is only a picture of the copied text
    let text = wl_get_text(wl_paste, disp, &types);
    if types.iter().any(|t| t == "image/png") && !text.as_deref().is_some_and(text_or_picture::text_wins) {
        if let Some(raw) = wl_get(wl_paste, disp, "image/png") {
            // Asked again once it is read: it may have been copied since the first look.
            if (raw.len() as u64) <= max_auto && !is_secret(wl_paste, disp, &wl_list_types(wl_paste, disp)) {
                let sha = hex::encode(Sha256::digest(&raw));
                {
                    let g = sync.lock().unwrap();
                    if g.writes != seen || g.last_sha == sha {
                        return;
                    }
                }
                let item_id = Uuid::new_v4().simple().to_string()[..12].to_string();
                let shot = screenshot_name();
                let file_id = format!("{}-{}", item_id, safe_filename(&shot));
                let dest = state.files_dir.join(&file_id);
                let _pending = PendingFile::new(state, &file_id);
                if fs::write(&dest, &raw).is_ok() {
                    let mut g = sync.lock().unwrap();
                    if g.writes != seen || g.last_sha == sha {
                        let _ = fs::remove_file(&dest);
                        return;
                    }
                    g.last_sha = sha.clone();
                    state.add_item(ClipItem {
                        id: item_id,
                        kind: "image".into(),
                        text: None,
                        preview: None,
                        filename: Some(shot),
                        file_id: Some(file_id),
                        mime: Some("image/png".into()),
                        size: raw.len() as u64,
                        sha256: sha,
                        device: device.into(),
                        platform: "linux".into(),
                        created_at: Utc::now().to_rfc3339(),
                    });
                } else {
                    let _ = fs::remove_file(&dest);
                }
            }
            return;
        }
    }

    // 3. Plain text
    let Some(text) = text else {
        return;
    };
    if is_secret(wl_paste, disp, &wl_list_types(wl_paste, disp)) {
        return;
    }
    let sha = hex::encode(Sha256::digest(text.as_bytes()));
    let mut g = sync.lock().unwrap();
    if g.writes != seen || g.last_sha == sha {
        return;
    }
    g.last_sha = sha.clone();
    let item_id = Uuid::new_v4().simple().to_string()[..12].to_string();
    let preview: String = text.chars().take(280).collect();
    let size = text.len() as u64;
    state.add_item(ClipItem {
        id: item_id,
        kind: "text".into(),
        text: Some(text),
        preview: Some(preview),
        filename: None,
        file_id: None,
        mime: None,
        size,
        sha256: sha,
        device: device.into(),
        platform: "linux".into(),
        created_at: Utc::now().to_rfc3339(),
    });
}

fn acquire_lock(path: &Path) -> Option<fs::File> {
    let f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .ok()?;
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Some(f)
    } else {
        None
    }
}

fn close_inherited_fds() {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
    }
}

/// Sends every event at once. By default the system holds a small one back while an
/// earlier one is still on its way, which for a phone is one trip through its network.
fn prompt(listener: TcpListener) -> impl Listener<Io = tokio::net::TcpStream, Addr = SocketAddr> {
    listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
        // Finds out about a device that is gone without a word, and lets go of its connection.
        let alive = socket2::TcpKeepalive::new().with_time(Duration::from_secs(120)).with_interval(Duration::from_secs(30));
        let _ = socket2::SockRef::from(&*stream).set_tcp_keepalive(&alive);
    })
}

/// For a hub that started before Tailscale had an address (the machine booted faster
/// than its network, say): without this it would listen on 127.0.0.1 alone until
/// someone restarted it. Asks `find` for the address every `every`, and listens there
/// as soon as that works.
fn listen_when_tailscale_is_up(
    state: Arc<AppState>,
    app: Router,
    find: impl Fn() -> Option<String> + Send + Sync + 'static,
    every: Duration,
) -> tokio::task::JoinHandle<()> {
    let find = Arc::new(find);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let f = Arc::clone(&find);
            // `tailscale ip` is a child process: keep it off the async workers.
            let Ok(Some(ip)) = tokio::task::spawn_blocking(move || f()).await else {
                continue;
            };
            let Ok(addr) = format!("{}:{}", ip, state.port).parse::<SocketAddr>() else {
                continue;
            };
            // Fails while the address isn't on the interface yet; the next round retries.
            if let Ok(listener) = TcpListener::bind(addr).await {
                *state.ts_ip.lock().unwrap() = ip;
                println!("[TailClip-RS] Tailscale is up: now also on http://{addr}");
                let _ = axum::serve(prompt(listener), app).await;
                return;
            }
        }
    })
}

fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(handle_index))
        .route("/index.html", get(handle_index))
        .route("/manifest.json", get(handle_manifest))
        .route("/favicon.ico", get(handle_favicon))
        .route("/icons/{name}", get(handle_icon))
        .route("/api/health", get(handle_health))
        .route("/api/login", post(handle_login))
        .route("/api/info", get(handle_info))
        .route("/api/latest", get(handle_latest))
        .route("/api/history", get(handle_history))
        .route("/api/events", get(handle_events))
        .route("/api/files/{id}", get(handle_get_file))
        .route("/api/clear", post(handle_clear))
        .route("/api/clip", post(handle_post_clip))
        .route("/api/items/{id}", delete(handle_delete_item))
        .route("/install/{name}", get(handle_install_script))
        .route("/api/update", get(handle_update_status))
        .route("/api/update/check", post(handle_update_check))
        .route("/api/update/install", post(handle_update_install))
        .route("/api/pair.svg", get(handle_pair_qr))
        .with_state(state)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if let Some(code) = setup::run(&args) {
        std::process::exit(code);
    }
    // Close any inherited non-stdio FDs BEFORE constructing Tokio's epoll/waker FDs!
    close_inherited_fds();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Failed to build Tokio runtime");
    rt.block_on(async_main());
}

async fn async_main() {
    let rt_dir = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let _lock = match acquire_lock(&PathBuf::from(rt_dir).join("tailclip-rs.lock")) {
        Some(f) => f,
        None => {
            eprintln!("[TailClip-RS] Already running.");
            return;
        }
    };

    let port: u16 = env::var("TAILCLIP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8787);
    let token = ensure_token();
    let found = tailscale_ip();
    let ts_ip = found.clone().unwrap_or_else(|| "127.0.0.1".into());
    let state = AppState::new(token, ts_ip.clone(), port);
    sync_cli_beside_binary();
    start_update_checks(Arc::clone(&state));

    // Embedded Wayland clipboard agent (Linux only; replaces clients/linux_agent.py)
    if cfg!(target_os = "linux") && env::var("TAILCLIP_NO_AGENT").unwrap_or_default() != "1" {
        start_embedded_agent(Arc::clone(&state));
    }

    let app = router(Arc::clone(&state));

    println!(
        "[TailClip-RS] Unified Hub + Wayland Agent on http://{}:{} (and 127.0.0.1:{})",
        ts_ip, port, port
    );
    // The pairing link carries the token, so it never goes to the log (journald keeps
    // logs readable to the user's other tools); `tailclip pair` prints it on request.
    println!("[TailClip-RS] {VERSION}: run `tailclip pair` for the pairing link");

    let hosts: Vec<String> = if ts_ip == "127.0.0.1" {
        vec!["127.0.0.1".into()]
    } else {
        vec![ts_ip, "127.0.0.1".into()]
    };

    let mut handles = Vec::new();
    // Stays false while other devices can't reach the hub. `TAILCLIP_HOST=127.0.0.1`
    // asks for exactly that, so there is nothing to wait for then.
    let mut on_tailnet = found.as_deref() == Some("127.0.0.1");
    for host in hosts {
        let Ok(addr) = format!("{}:{}", host, port).parse::<SocketAddr>() else {
            eprintln!("[TailClip-RS] Can't listen on {host}: it isn't an IPv4 address");
            continue;
        };
        match TcpListener::bind(addr).await {
            Ok(listener) => {
                on_tailnet |= host != "127.0.0.1";
                let router = app.clone();
                handles.push(tokio::spawn(async move {
                    let _ = axum::serve(prompt(listener), router).await;
                }));
            }
            Err(e) => eprintln!("[TailClip-RS] Failed to bind {}: {}", addr, e),
        }
    }
    if !on_tailnet {
        println!("[TailClip-RS] Other devices can't reach the hub yet: waiting for Tailscale");
        handles.push(listen_when_tailscale_is_up(
            Arc::clone(&state),
            app.clone(),
            tailscale_ip,
            Duration::from_secs(30),
        ));
    }

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        _ = async {
            if let Some(ref mut s) = sigterm {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {},
    }
    state.save_soon().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpStream;

    #[test]
    fn test_only_a_host_gets_into_the_install_scripts() {
        for good in ["100.64.0.1:8787", "hub.tail1234.ts.net", "my_hub:8787", "[fd7a:115c:a1e0::1]:8787"] {
            assert!(is_host(good), "{good}");
        }
        for bad in ["", "a b", "a\"; id; \"", "$(id)", "`id`", "a'b", "a/b", "a@b", "a\\b", "a;b", "a&b", "a|b", "hüb"] {
            assert!(!is_host(bad), "{bad}");
        }
        assert!(!is_host(&"a".repeat(256)));
    }

    #[test]
    fn test_safe_filename_sanitizes_traversal() {
        assert_eq!(safe_filename("../../etc/passwd"), "passwd");
        assert_eq!(safe_filename("hello world (1).png"), "hello world (1).png");
        for name in ["Q3, final & signed.pdf", "Sam's 50% [draft] #2 = ok!.txt", "a;b@c~$d^{e}`.txt"] {
            assert_eq!(safe_filename(name), name);
        }
        assert_eq!(safe_filename("a:b*c?\"d\"<e>|f\\g.txt"), "a_b_c__d__e__f_g.txt");
        assert_eq!(safe_filename("..."), "file.bin");
        assert_eq!(safe_filename(""), "file.bin");
        // Marks on letters are characters of their own on a Mac, and in many scripts everywhere.
        for name in ["Re\u{301}sume\u{301}.pdf", "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}.txt", "\u{e44}\u{e17}\u{e22}\u{e49}.txt", "\u{1f468}\u{200d}\u{1f4bb}.png"] {
            assert_eq!(safe_filename(name), name);
        }
        assert_eq!(safe_filename("at 8.09\u{202f}PM.png"), "at 8.09 PM.png");
        assert_eq!(safe_filename("a\u{202e}gpj.exe"), "a_gpj.exe", "it would read as a picture");
    }

    #[test]
    fn test_long_names_are_cut_in_bytes_and_keep_their_extension() {
        // 120 letters of three bytes each: far over what a file system takes.
        let name = safe_filename(&format!("{}.pdf", "報告書".repeat(40)));
        assert!(name.len() <= MAX_NAME_BYTES, "{} bytes", name.len());
        assert_eq!(name, format!("{}報.pdf", "報告書".repeat(19)));
        let name = safe_filename(&format!("{}.tar.gz", "a".repeat(300)));
        assert_eq!(name, format!("{}.gz", "a".repeat(177)));
        // Nothing that looks like an extension: cut where it fits, without a trailing dot.
        assert_eq!(safe_filename(&"b".repeat(300)), "b".repeat(180));
        let cut_at_dot = format!("{}.{}", "c".repeat(179), "d".repeat(100));
        assert_eq!(safe_filename(&cut_at_dot), "c".repeat(179));
        // Names that fit are left alone.
        let fits = format!("{}.png", "d".repeat(176));
        assert_eq!(safe_filename(&fits), fits);
    }

    #[test]
    fn test_content_disposition_is_always_ascii() {
        assert_eq!(
            content_disposition("attachment", "report (2).pdf"),
            "attachment; filename=\"report (2).pdf\""
        );
        assert_eq!(
            content_disposition("attachment", "Sam's 50%25; a.pdf"),
            "attachment; filename=\"Sam_s 50_25_ a.pdf\"; filename*=UTF-8''Sam%27s%2050%2525%3B%20a.pdf"
        );
        let v = content_disposition("inline", "résumé 日本.png");
        assert_eq!(
            v,
            "inline; filename=\"r_sum_ __.png\"; filename*=UTF-8''r%C3%A9sum%C3%A9%20%E6%97%A5%E6%9C%AC.png"
        );
        assert!(HeaderValue::from_str(&v).is_ok());
    }

    fn clip(id: &str) -> ClipItem {
        ClipItem {
            id: id.into(),
            kind: "text".into(),
            text: Some(id.into()),
            preview: None,
            filename: None,
            file_id: None,
            mime: None,
            size: 0,
            sha256: id.into(),
            device: "peer".into(),
            platform: "test".into(),
            created_at: String::new(),
        }
    }

    fn send(tx: &broadcast::Sender<SseBroadcast>, event: &str, item: &ClipItem) {
        tx.send(SseBroadcast {
            event: event.into(),
            data: serde_json::to_string(item).unwrap().into(),
        })
        .unwrap();
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    const TOKEN: &str = "test-token-0123456789abcdef";

    /// A hub on a free port of 127.0.0.1, with its data in a fresh temporary folder.
    struct TestHub {
        addr: SocketAddr,
        state: Arc<AppState>,
        dir: PathBuf,
    }

    impl Drop for TestHub {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    async fn test_hub() -> TestHub {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", Uuid::new_v4().simple()));
        let state = AppState::open(TOKEN.into(), "127.0.0.1".into(), 0, dir.clone(), 30, 1);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(Arc::clone(&state));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        TestHub { addr, state, dir }
    }

    impl TestHub {
        fn stored_files(&self) -> Vec<String> {
            fs::read_dir(&self.state.files_dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        }

        /// Sends the first part of an upload and returns once the hub has written it.
        async fn start_upload(&self, name: &str, total: usize, first: &[u8]) -> TcpStream {
            let mut s = TcpStream::connect(self.addr).await.unwrap();
            let head = format!(
                "POST /api/clip HTTP/1.1\r\nHost: test\r\nConnection: close\r\nX-TailClip-Token: {TOKEN}\r\n\
                 Content-Type: application/octet-stream\r\nX-TailClip-Filename: {name}\r\nContent-Length: {total}\r\n\r\n"
            );
            s.write_all(head.as_bytes()).await.unwrap();
            s.write_all(first).await.unwrap();
            for _ in 0..400 {
                let written = self.stored_files().first().map(|f| {
                    fs::metadata(self.state.files_dir.join(f)).map(|m| m.len()).unwrap_or(0)
                });
                if written == Some(first.len() as u64) {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the hub never wrote the first part of the upload");
        }
    }

    struct Reply {
        status: u16,
        head: String,
        body: Vec<u8>,
    }

    impl Reply {
        fn header(&self, name: &str) -> Option<String> {
            self.head.lines().find_map(|l| {
                let (k, v) = l.split_once(": ")?;
                k.eq_ignore_ascii_case(name).then(|| v.to_string())
            })
        }

        fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap()
        }
    }

    async fn read_reply(s: &mut TcpStream) -> Reply {
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).await.unwrap();
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        Reply {
            status: head[9..12].parse().unwrap(),
            head,
            body: raw[split + 4..].to_vec(),
        }
    }

    fn unpack(gzip: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(gzip).read_to_end(&mut out).unwrap();
        out
    }

    /// Opens an event stream and returns it with what came up to the end of `hello`.
    async fn open_events(hub: &TestHub, path: &str) -> (TcpStream, String) {
        let mut s = TcpStream::connect(hub.addr).await.unwrap();
        s.write_all(format!("GET {path} HTTP/1.1\r\nHost: test\r\nX-TailClip-Token: {TOKEN}\r\n\r\n").as_bytes()).await.unwrap();
        let mut seen = String::new();
        let mut buf = [0; 4096];
        while !seen.split_once("event: hello").is_some_and(|(_, rest)| rest.contains("\n\n")) {
            let n = s.read(&mut buf).await.unwrap();
            assert!(n > 0, "closed after {seen}");
            seen.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        (s, seen)
    }

    /// One request on its own connection, signed in with the hub's token.
    async fn request(hub: &TestHub, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Reply {
        request_as(hub, ("X-TailClip-Token", TOKEN), method, path, headers, body).await
    }

    async fn request_as(hub: &TestHub, (key, value): (&str, &str), method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Reply {
        let mut s = TcpStream::connect(hub.addr).await.unwrap();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{key}: {value}\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        s.write_all(head.as_bytes()).await.unwrap();
        s.write_all(body).await.unwrap();
        read_reply(&mut s).await
    }

    #[test]
    fn test_hub_listens_on_tailscale_once_it_has_an_address() {
        block_on(async {
            // A free port nothing listens on: the hub came up before Tailscale did.
            let port = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
            let dir = std::env::temp_dir().join(format!("tailclip-test-{}", Uuid::new_v4().simple()));
            let state = AppState::open(TOKEN.into(), "not-up-yet".into(), port, dir.clone(), 30, 1);
            let hub = TestHub {
                addr: SocketAddr::from(([127, 0, 0, 1], port)),
                state: Arc::clone(&state),
                dir,
            };
            // No address the first two times, like `tailscale ip -4` before it connects.
            // The address that then shows up is 127.0.0.1, the only one a test may use.
            let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let n = Arc::clone(&asked);
            let find = move || {
                (n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 2).then(|| "127.0.0.1".to_string())
            };
            assert!(TcpStream::connect(hub.addr).await.is_err(), "nothing listens before the address exists");
            listen_when_tailscale_is_up(Arc::clone(&state), router(state), find, Duration::from_millis(20));

            for _ in 0..400 {
                if TcpStream::connect(hub.addr).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let health = request(&hub, "GET", "/api/health", &[], b"").await;
            assert_eq!(health.status, 200);
            assert_eq!(health.json()["host"], "127.0.0.1");
            assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 3);
            let info = request(&hub, "GET", "/api/info", &[], b"").await.json();
            assert_eq!(info["url"], format!("http://127.0.0.1:{port}"));
        });
    }

    #[test]
    fn test_file_with_a_non_ascii_name_downloads() {
        block_on(async {
            let hub = test_hub().await;
            let name = urlencoding::encode("résumé 日本.txt").into_owned();
            let up = request(&hub, "POST", "/api/clip", &[("Content-Type", "text/plain"), ("X-TailClip-Filename", &name)], b"hello").await;
            assert_eq!(up.status, 200);
            let item = up.json()["item"].clone();
            assert_eq!(item["filename"], "résumé 日本.txt");
            let id = item["id"].as_str().unwrap();
            let down = request(&hub, "GET", &format!("/api/files/{id}"), &[], b"").await;
            assert_eq!(down.status, 200, "{}", down.head);
            assert_eq!(down.body, b"hello");
            assert!(
                down.head.contains("content-disposition: attachment; filename=\"r_sum_ __.txt\"; filename*=UTF-8''r%C3%A9sum%C3%A9%20%E6%97%A5%E6%9C%AC.txt"),
                "{}",
                down.head
            );
        });
    }

    #[test]
    fn test_json_file_is_stored_as_a_file_and_json_text_as_text() {
        block_on(async {
            let hub = test_hub().await;
            let file = br#"{"name": "demo", "text": "inside the file"}"#;
            let up = request(&hub, "POST", "/api/clip", &[("Content-Type", "application/json"), ("X-TailClip-Filename", "data.json"), ("X-TailClip-Kind", "file")], file).await;
            assert_eq!(up.status, 200);
            let item = up.json()["item"].clone();
            assert_eq!(item["kind"], "file");
            assert_eq!(item["filename"], "data.json");
            assert_eq!(item["mime"], "application/json");
            let id = item["id"].as_str().unwrap();
            assert_eq!(request(&hub, "GET", &format!("/api/files/{id}"), &[], b"").await.body, file);

            // The same body without a file name is what every client sends for text.
            let up = request(&hub, "POST", "/api/clip", &[("Content-Type", "application/json")], br#"{"text": "copied text", "device": "Mac"}"#).await;
            let item = up.json()["item"].clone();
            assert_eq!(item["kind"], "text");
            assert_eq!(item["text"], "copied text");
            assert_eq!(item["device"], "Mac");
        });
    }

    #[test]
    fn test_upload_without_a_name_gets_the_usual_extension() {
        block_on(async {
            let hub = test_hub().await;
            for (mime, ext) in [("image/jpeg", ".jpg"), ("text/plain", ".txt"), ("image/png", ".png"), ("application/x-unknown", ".bin")] {
                let up = request(&hub, "POST", "/api/clip", &[("Content-Type", mime)], mime.as_bytes()).await;
                let name = up.json()["item"]["filename"].as_str().unwrap().to_string();
                assert!(name.ends_with(ext), "{mime}: {name}");
            }
        });
    }

    #[test]
    fn test_upload_keeps_its_file_when_clips_arrive_meanwhile() {
        block_on(async {
            let hub = test_hub().await;
            let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
            let (first, rest) = data.split_at(100_000);
            let mut s = hub.start_upload("big.bin", data.len(), first).await;
            // Each of these prunes the files no item points at.
            hub.state.add_item(clip("copied-meanwhile"));
            hub.state.delete_item("copied-meanwhile");
            hub.state.save();
            hub.state.clear();
            hub.state.save();
            let before = Utc::now().to_rfc3339();
            s.write_all(rest).await.unwrap();
            let up = read_reply(&mut s).await;
            assert_eq!(up.status, 200);
            assert!(up.json()["item"]["created_at"].as_str().unwrap() > before.as_str(), "it is newer than what came meanwhile");
            let id = up.json()["item"]["id"].as_str().unwrap().to_string();
            let down = request(&hub, "GET", &format!("/api/files/{id}"), &[], b"").await;
            assert_eq!(down.status, 200, "{}", String::from_utf8_lossy(&down.body));
            assert!(down.body == data);
            // Once its item is deleted the file goes too, as before.
            hub.state.delete_item(&id);
            hub.state.save();
            assert!(hub.stored_files().is_empty());
        });
    }

    #[test]
    fn test_upload_that_fails_or_is_cut_off_leaves_no_file() {
        block_on(async {
            let hub = test_hub().await;
            let s = hub.start_upload("half.bin", 200_000, &[7u8; 100_000]).await;
            assert_eq!(hub.stored_files().len(), 1);
            drop(s);
            for _ in 0..4000 {
                if hub.stored_files().is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(hub.stored_files().is_empty());

            let empty = request(&hub, "POST", "/api/clip", &[("Content-Type", "image/png"), ("X-TailClip-Filename", "empty.png")], b"").await;
            assert_eq!(empty.status, 400);
            assert!(hub.stored_files().is_empty());
            assert!(hub.state.inner.lock().unwrap().pending.is_empty());
            assert!(hub.state.inner.lock().unwrap().items.is_empty());
        });
    }

    #[test]
    fn test_a_browser_gets_the_page_packed_and_only_once() {
        block_on(async {
            let hub = test_hub().await;
            let page = assets::web("web/index.html").unwrap().data;
            // It knows which hub it came from, to notice when that has been updated.
            let named = format!("const PAGE_VERSION = \"{VERSION}\";");
            assert!(String::from_utf8_lossy(&page).contains(&named));
            let plain = request(&hub, "GET", "/", &[("Accept-Encoding", "gzip;q=0, br")], b"").await;
            assert_eq!(plain.body, *page);
            assert!(plain.header("content-encoding").is_none());

            let packed = request(&hub, "GET", "/", &[("Accept-Encoding", "gzip, deflate")], b"").await;
            assert_eq!(packed.header("content-encoding").unwrap(), "gzip");
            assert_eq!(packed.header("vary").unwrap(), "accept-encoding");
            assert!(packed.body.len() < page.len() / 3, "{}", packed.body.len());
            assert_eq!(unpack(&packed.body), *page);

            let etag = packed.header("etag").unwrap();
            for (tag, status) in [(etag.as_str(), 304), ("W/\"another\"", 200)] {
                assert_eq!(request(&hub, "GET", "/", &[("If-None-Match", tag)], b"").await.status, status);
            }
            // The link that signs a browser in is never kept.
            let signed_in = request(&hub, "GET", &format!("/?token={TOKEN}"), &[], b"").await;
            assert_eq!((signed_in.status, signed_in.header("cache-control").unwrap()), (302, "no-store".into()));
        });
    }

    #[test]
    fn test_history_is_packed_for_those_who_ask() {
        block_on(async {
            let hub = test_hub().await;
            hub.state.add_item(ClipItem { text: Some("the same words ".repeat(1000)), ..clip("a") });
            let plain = request(&hub, "GET", "/api/history", &[], b"").await;
            assert_eq!(plain.json()["items"][0]["id"], "a");
            assert_eq!(plain.header("cache-control").unwrap(), "no-store");
            let packed = request(&hub, "GET", "/api/history", &[("Accept-Encoding", "gzip")], b"").await;
            assert!(packed.body.len() < plain.body.len() / 10);
            assert_eq!(unpack(&packed.body), plain.body);
        });
    }

    #[test]
    fn test_web_app_is_told_what_the_history_holds_and_others_the_latest_clip() {
        block_on(async {
            let hub = test_hub().await;
            for id in ["a", "b"] {
                hub.state.add_item(clip(id));
            }
            let hello = |path: &'static str| {
                let hub = &hub;
                async move {
                    let raw = open_events(hub, path).await.1;
                    let data = raw.lines().find_map(|l| l.strip_prefix("data: ")).unwrap().to_string();
                    serde_json::from_str::<Value>(&data).unwrap()
                }
            };
            let web = hello("/api/events?device=x&ids=1").await;
            assert_eq!((&web["ids"], &web["latest"]), (&json!(["b", "a"]), &Value::Null));
            let agent = hello("/api/events?device=x").await;
            assert_eq!((&agent["ids"], &agent["latest"]["text"]), (&Value::Null, &json!("b")));
        });
    }

    /// What a device hears that stops reading until it has missed something: the end of it. `now` is
    /// the newest clip by then, and "2" was when it began to listen.
    async fn last_words(now: ClipItem) -> String {
        let hub = test_hub().await;
        let put = |c: ClipItem| hub.state.inner.lock().unwrap().items = vec![Arc::new(c)];
        put(ClipItem { created_at: "2".into(), ..clip("two") });
        let (mut events, _) = open_events(&hub, "/api/events?device=x").await;
        put(now);
        for _ in 0..200 {
            hub.state.broadcast("peers", &"x".repeat(200_000));
            tokio::task::yield_now().await;
        }
        // The end of the answer: what is left of the connection could take another request.
        let mut got = Vec::new();
        let end = tokio::time::timeout(Duration::from_secs(20), async {
            while !got.ends_with(b"\r\n0\r\n\r\n") {
                events.read_buf(&mut got).await.unwrap();
            }
        });
        assert!(end.await.is_ok(), "it goes on after {} MB", got.len() / 1_000_000);
        assert!(got.len() < 40_000_000, "it missed nothing");
        String::from_utf8_lossy(&got[got.len() - 2_000..]).into_owned()
    }

    /// Otherwise it would never hear of what it has missed.
    #[test]
    fn test_the_stream_ends_for_a_device_that_missed_something() {
        block_on(async {
            let end = last_words(ClipItem { created_at: "3".into(), ..clip("three") }).await;
            assert!(end.contains("event: clip") && end.contains(r#""text":"three""#), "the last thing it hears is the newest clip: {end}");
            // What came after this one has been deleted.
            let end = last_words(ClipItem { created_at: "1".into(), ..clip("one") }).await;
            assert!(!end.contains("event: clip"), "an old clip comes as a new one: {end}");
        });
    }

    #[test]
    fn test_a_clip_goes_out_before_the_history_is_on_the_disk() {
        block_on(async {
            let hub = test_hub().await;
            let (mut events, _) = open_events(&hub, "/api/events?device=x").await;
            // As if a long history was being written.
            let state = Arc::clone(&hub.state);
            let (let_go, wait) = std::sync::mpsc::channel::<()>();
            let (busy, is_busy) = tokio::sync::oneshot::channel();
            let writing = std::thread::spawn(move || {
                let _disk = state.saved.lock().unwrap();
                busy.send(()).unwrap();
                let _ = wait.recv_timeout(Duration::from_secs(10));
            });
            is_busy.await.unwrap();
            let sent = request(&hub, "POST", "/api/clip", &[("Content-Type", "application/json")], br#"{"text": "quick"}"#);
            let arrives = async {
                let mut seen = String::new();
                let mut buf = [0; 4096];
                while !seen.contains("quick") {
                    let n = events.read(&mut buf).await.unwrap();
                    seen.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
                let saved = fs::read_to_string(&hub.state.history_file).unwrap_or_default();
                let_go.send(()).unwrap();
                saved
            };
            let (reply, saved) = tokio::join!(sent, tokio::time::timeout(Duration::from_secs(5), arrives));
            assert!(!saved.expect("it waited for the disk").contains("quick"));
            // The sender is only told once it is safe.
            assert_eq!(reply.status, 200);
            assert!(fs::read_to_string(&hub.state.history_file).unwrap().contains("quick"));
            writing.join().unwrap();
        });
    }

    #[test]
    fn test_lists_get_a_small_picture_and_a_browser_keeps_what_it_has() {
        block_on(async {
            let hub = test_hub().await;
            let icon = assets::get("web/icons/icon-512.png").unwrap();
            let up = request(&hub, "POST", "/api/clip", &[("Content-Type", "image/png"), ("X-TailClip-Filename", "a.png")], &icon).await;
            let path = format!("/api/files/{}?inline=1", up.json()["item"]["id"].as_str().unwrap());
            let full = request(&hub, "GET", &path, &[], b"").await;
            assert_eq!(full.body, *icon);
            let etag = full.header("etag").unwrap();
            assert_eq!(request(&hub, "GET", &path, &[("If-None-Match", &etag)], b"").await.status, 304);

            let thumb = format!("{path}&thumb=1");
            let small = request(&hub, "GET", &thumb, &[], b"").await;
            assert!(small.body.len() < icon.len() / 4, "{}", small.body.len());
            assert_eq!(small.header("x-content-type-options").unwrap(), "nosniff");
            // A browser has to ask each time, or it would show a picture that was deleted.
            let tag = small.header("etag").unwrap();
            assert_ne!(tag, etag);
            for r in [&full, &small] {
                assert_eq!(r.header("cache-control").unwrap(), "private, no-cache");
            }
            assert_eq!(request(&hub, "GET", &thumb, &[("If-None-Match", &tag)], b"").await.status, 304);
            assert_eq!(hub.state.thumbs.lock().unwrap().len(), 1);
            // It goes when its clip does, and something that isn't a picture comes as it is.
            hub.state.clear();
            hub.state.save();
            assert!(hub.state.thumbs.lock().unwrap().is_empty());
            let up = request(&hub, "POST", "/api/clip", &[("Content-Type", "image/png"), ("X-TailClip-Filename", "b.png")], b"no picture").await;
            let path = format!("/api/files/{}?inline=1&thumb=1", up.json()["item"]["id"].as_str().unwrap());
            assert_eq!(request(&hub, "GET", &path, &[], b"").await.body, b"no picture");
        });
    }

    /// Cookies don't tell ports apart, and all devices of a tailnet are one site to a browser.
    #[test]
    fn test_a_page_from_elsewhere_cannot_use_the_browsers_cookie() {
        block_on(async {
            let hub = test_hub().await;
            hub.state.insert(clip("kept"));
            let cookie = format!("tailclip_token={TOKEN}");
            let signed_in = ("Cookie", cookie.as_str());
            for origin in ["http://test:3000", "http://nas.example.ts.net", "null"] {
                for (method, path) in [("POST", "/api/clear"), ("POST", "/api/clip"), ("DELETE", "/api/items/kept")] {
                    let r = request_as(&hub, signed_in, method, path, &[("Origin", origin), ("Content-Type", "text/plain")], b"").await;
                    assert_eq!(r.status, 401, "{method} {path} from {origin}");
                }
            }
            assert_eq!(hub.state.inner.lock().unwrap().items.len(), 1);
            // Nor can it show the hub's inside its own, and lead clicks there.
            assert_eq!(request_as(&hub, signed_in, "GET", "/", &[], b"").await.header("x-frame-options").unwrap(), "DENY");
            // The hub's own page, one that doesn't say, and whoever has the token itself.
            assert_eq!(request_as(&hub, signed_in, "DELETE", "/api/items/kept", &[("Origin", "http://test")], b"").await.status, 200);
            assert_eq!(request_as(&hub, signed_in, "POST", "/api/clear", &[], b"").await.status, 200);
            assert_eq!(request(&hub, "POST", "/api/clear", &[("Origin", "http://test:3000")], b"").await.status, 200);
        });
    }

    /// What the page does with the hub's events, in a browser made of stand-ins.
    #[test]
    fn test_web_page_keeps_up_with_the_hub() {
        run_check("node", &["../web/test.mjs"]);
    }

    /// The older hub in Python, and the agent that goes with it.
    #[test]
    fn test_python_hub_and_linux_agent() {
        run_check("python3", &["../hub-python/test.py"]);
    }

    /// Python has parts that can be missing or broken. The agent has to start without them:
    /// after an update there would be nothing left to put it right.
    #[test]
    fn test_mac_agent_starts_without_ctypes() {
        run_check("python3", &["-c", r#"
import importlib.util, sys
sys.dont_write_bytecode = True
sys.modules["ctypes"] = None
spec = importlib.util.spec_from_file_location("agent", "../clients/macos_agent.py")
agent = importlib.util.module_from_spec(spec)
spec.loader.exec_module(agent)
assert agent.change_count is agent.osascript_counter
"#]);
    }

    /// Runs a check in another language, where that is installed.
    fn run_check(program: &str, args: &[&str]) {
        match Command::new(program).args(args).output() {
            Err(_) => eprintln!("skipped: {program} isn't installed"),
            Ok(o) => assert!(
                o.status.success(),
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        }
    }

    #[test]
    fn test_nothing_is_lost_when_an_update_restarts_the_hub() {
        block_on(async {
            let hub = test_hub().await;
            hub.state.insert(clip("just-in-time"));
            let mut saved = String::new();
            restart(&hub.state, || saved = fs::read_to_string(&hub.state.history_file).unwrap_or_default()).await;
            assert!(saved.contains("just-in-time"));
        });
    }

    #[test]
    fn test_a_picture_the_hub_did_not_survive_is_left_alone() {
        block_on(async {
            let hub = test_hub().await;
            let icon = assets::get("web/icons/icon-512.png").unwrap();
            for name in ["one", "two"] {
                fs::write(hub.state.files_dir.join(name), &icon).unwrap();
            }
            assert!(thumb_of(&hub.state, "one").is_some());
            let marker = hub.dir.join("making-thumb");
            assert!(!marker.exists());
            fs::write(&marker, "one").unwrap();
            let next = AppState::open(TOKEN.into(), "127.0.0.1".into(), 0, hub.dir.clone(), 30, 1);
            assert!(thumb_of(&next, "one").is_none());
            assert!(thumb_of(&next, "two").is_some());
            assert!(!marker.exists());
        });
    }

    #[test]
    fn test_a_received_picture_can_be_pasted_even_if_it_cannot_be_saved() {
        block_on(async {
            let hub = test_hub().await;
            let copied = hub.dir.join("copied");
            let tool = |name: &str, does: String| {
                let path = hub.dir.join(name);
                fs::write(&path, format!("#!/bin/sh\n{does}\n")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
                path.to_string_lossy().into_owned()
            };
            let wl_copy = tool("wl-copy", format!("cat > '{}'", copied.display()));
            let told = hub.dir.join("told");
            let notify = tool("notify", format!("echo \"$*\" >> '{}'", told.display()));
            let receive = |id: &str, kind: &str, dl: &Path| {
                fs::write(hub.state.files_dir.join(id), format!("bytes of {id}")).unwrap();
                let item = ClipItem {
                    text: None,
                    kind: kind.into(),
                    filename: Some(id.into()),
                    file_id: Some(id.into()),
                    ..clip(id)
                };
                let sync = Mutex::new(AgentSyncState::default());
                apply_remote_item(&hub.state, &sync, &wl_copy, &notify, dl, &item);
                fs::read_to_string(&copied).unwrap_or_default()
            };
            // Deleted: it is made again.
            let deleted = hub.dir.join("downloads/TailClip");
            assert_eq!(receive("a.png", "image", &deleted), "bytes of a.png");
            assert_eq!(fs::read_to_string(deleted.join("a.png")).unwrap(), "bytes of a.png");
            // No folder can be made there.
            let blocked = hub.dir.join("copied/TailClip");
            assert_eq!(receive("b.png", "image", &blocked), "bytes of b.png");
            // Nothing to paste, but a word about it.
            assert_eq!(receive("c.zip", "file", &blocked), "bytes of b.png");
            for _ in 0..200 {
                if fs::read_to_string(&told).is_ok_and(|t| t.contains("Couldn't save")) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("nobody was told");
        });
    }

    #[test]
    fn test_next_clip_survives_lag_and_resyncs_to_head() {
        block_on(async {
            let (tx, mut rx) = broadcast::channel(64);
            for i in 0..200 {
                send(&tx, "clip", &clip(&format!("old-{i}")));
            }
            send(&tx, "peers", &clip("ignored"));
            send(&tx, "clip", &clip("after"));
            let head = || Some(Arc::new(clip("head")));
            // Overflowed receiver must resync to the hub's head, not stop.
            assert_eq!(next_clip(&mut rx, &head).await.unwrap().id, "head");
            // ...and the same receiver keeps delivering the retained backlog,
            // skipping non-clip events, up to the newest message.
            let mut reached_newest = false;
            for _ in 0..64 {
                let id = next_clip(&mut rx, &head).await.unwrap().id.clone();
                assert_ne!(id, "ignored");
                if id == "after" {
                    reached_newest = true;
                    break;
                }
            }
            assert!(reached_newest);
        });
    }

    #[test]
    fn test_next_clip_ends_only_when_channel_closed() {
        block_on(async {
            let (tx, mut rx) = broadcast::channel::<SseBroadcast>(4);
            drop(tx);
            assert!(next_clip(&mut rx, &|| Some(Arc::new(clip("head")))).await.is_none());
        });
    }

    #[test]
    fn test_history_keeps_the_newest_text_and_a_limited_amount_of_the_rest() {
        let text = |id: &str, len: usize| Arc::new(ClipItem { text: Some("x".repeat(len)), ..clip(id) });
        let file = |id: &str| Arc::new(ClipItem { text: None, kind: "file".into(), ..clip(id) });
        let ids = |items: &[Arc<ClipItem>]| items.iter().map(|i| i.id.clone()).collect::<Vec<_>>();

        let mut items = vec![text("a", 6), text("b", 4), file("c"), text("d", 1), file("e")];
        trim_history(&mut items, 30, 10);
        assert_eq!(ids(&items), ["a", "b", "c", "e"]);
        // The newest stays whatever its size.
        let mut items = vec![text("a", 50), text("b", 1), file("c")];
        trim_history(&mut items, 30, 10);
        assert_eq!(ids(&items), ["a", "c"]);
        let mut items = vec![text("a", 1), text("b", 1), text("c", 1)];
        trim_history(&mut items, 2, 10);
        assert_eq!(ids(&items), ["a", "b"]);
    }

    #[test]
    fn test_one_clip_that_makes_no_sense_does_not_cost_the_history() {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let saved = json!([clip("a"), 7, {"id": "b"}, clip("c")]);
        fs::write(dir.join("history.json"), saved.to_string()).unwrap();
        let state = AppState::open("t".into(), "127.0.0.1".into(), 0, dir.clone(), 30, 1);
        let ids: Vec<_> = state.inner.lock().unwrap().items.iter().map(|i| i.id.clone()).collect();
        assert_eq!(ids, ["a", "c"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn test_wayland_display_is_one_that_answers() {
        // A short name: the path of a socket can't be longer than 104 bytes.
        let dir = std::env::temp_dir().join(format!("tc-{}", &Uuid::new_v4().simple().to_string()[..8]));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(wayland_display(&dir, ""), None);
        assert_eq!(wayland_display(&dir, "wayland-0"), None);
        // Left behind by a desktop that crashed: the file is there, nobody answers.
        drop(std::os::unix::net::UnixListener::bind(dir.join("wayland-0")).unwrap());
        // A program that another test starts in this moment has the socket too, until it runs.
        for _ in 0..1000 {
            if wayland_display(&dir, "wayland-0").is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(wayland_display(&dir, "wayland-0"), None);
        fs::write(dir.join("wayland-1.lock"), b"").unwrap();
        let _desktop = std::os::unix::net::UnixListener::bind(dir.join("wayland-1")).unwrap();
        assert_eq!(wayland_display(&dir, "").as_deref(), Some("wayland-1"));
        assert_eq!(wayland_display(&dir, "wayland-0").as_deref(), Some("wayland-1"));
        let _other = std::os::unix::net::UnixListener::bind(dir.join("wayland-2")).unwrap();
        assert_eq!(wayland_display(&dir, "wayland-2").as_deref(), Some("wayland-2"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Stands in for `wl-paste` and `wl-copy`. The clipboard is a folder with a file per
    /// type and a `changed` file that gets a byte with every copy.
    #[test]
    fn test_a_clipboard_program_that_hangs_is_given_up_on() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tc-{}", &Uuid::new_v4().simple().to_string()[..8]));
        std::fs::create_dir_all(&dir).unwrap();
        let hangs = dir.join("wl-copy");
        std::fs::write(&hangs, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&hangs, std::fs::Permissions::from_mode(0o755)).unwrap();
        // More than a pipe holds, so the writing gets stuck as well.
        let started = Instant::now();
        wl_set(hangs.to_str().unwrap(), None, "text/plain", &vec![b'a'; 1_000_000]);
        let took = started.elapsed();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    const FAKE_WL: &str = r#"#!/bin/sh
cd "$(dirname "$0")/clipboard"
name() { echo "$1" | tr '/;=' '___'; }
case "$(basename "$0") $1" in
"wl-paste --watch")
    old=
    while [ -d . ] && [ -e changed ]; do
        new=$(wc -c < changed)
        [ "$new" = "$old" ] || echo CHANGED
        old=$new
        sleep 0.05
    done ;;
"wl-paste --list-types") cat types ;;
"wl-paste --no-newline")
    case "$3" in *Hint) printf x >> asked ;; esac
    cat "$(name "$3")"
    if [ -e slow ]; then touch reading; while [ -e slow ]; do sleep 0.02; done; fi ;;
"wl-copy --type") cat > "$(name "$2")"; echo "$2" > types; printf x >> changed ;;
esac
"#;

    #[test]
    fn test_agent_sends_what_is_copied_and_never_what_it_received() {
        let dir = std::env::temp_dir().join(format!("tc-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let board = dir.join("clipboard");
        fs::create_dir_all(&board).unwrap();
        for tool in ["wl-paste", "wl-copy"] {
            fs::write(dir.join(tool), FAKE_WL).unwrap();
            fs::set_permissions(dir.join(tool), fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(board.join("types"), "").unwrap();
        fs::write(board.join("changed"), "").unwrap();
        let _desktop = std::os::unix::net::UnixListener::bind(dir.join("wayland-1")).unwrap();
        // Only this test starts the agent, which is what reads these.
        for (k, v) in [
            ("TAILCLIP_WL_PASTE", dir.join("wl-paste")),
            ("TAILCLIP_WL_COPY", dir.join("wl-copy")),
            ("TAILCLIP_NOTIFY", "true".into()),
            ("TAILCLIP_DOWNLOAD_DIR", dir.join("downloads")),
            ("TAILCLIP_DEVICE", "this-one".into()),
            ("XDG_RUNTIME_DIR", dir.clone()),
            ("WAYLAND_DISPLAY", "".into()),
        ] {
            env::set_var(k, v);
        }
        let copy = |parts: &[(&str, &str)]| {
            for (mime, data) in parts {
                fs::write(board.join(mime.replace(['/', ';', '='], "_")), data).unwrap();
            }
            let types: Vec<&str> = parts.iter().map(|(m, _)| *m).collect();
            fs::write(board.join("types"), types.join("\n")).unwrap();
            let mut changed = OpenOptions::new().append(true).open(board.join("changed")).unwrap();
            changed.write_all(b"x").unwrap();
        };
        block_on(async {
            let hub = test_hub().await;
            start_embedded_agent(Arc::clone(&hub.state));
            let newest = || hub.state.inner.lock().unwrap().items.first().cloned();
            let until = |what: &'static str, ok: Box<dyn Fn() -> bool>| async move {
                for _ in 0..1000 {
                    if ok() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                panic!("never happened: {what}");
            };
            let sent = |text: &'static str| {
                let state = Arc::clone(&hub.state);
                Box::new(move || {
                    let g = state.inner.lock().unwrap();
                    g.items.first().is_some_and(|i| i.device == "this-one" && i.text.as_deref() == Some(text))
                }) as Box<dyn Fn() -> bool>
            };
            tokio::time::sleep(Duration::from_millis(300)).await;

            // Cells of a spreadsheet: the text is meant, not the picture of it.
            copy(&[("image/png", "a picture"), ("text/plain", "Revenue\t2026")]);
            until("the cells arrive as text", sent("Revenue\t2026")).await;

            // Something copied here right after a clip arrives still goes out.
            let text = "from the phone";
            let sha = hex::encode(Sha256::digest(text));
            hub.state.add_item(ClipItem { text: Some(text.into()), sha256: sha, ..clip("remote") });
            let changed = board.join("changed");
            until("the received clip is on the clipboard", Box::new(move || {
                fs::metadata(&changed).is_ok_and(|m| m.len() == 2)
            })).await;
            assert_eq!(fs::read_to_string(board.join("text_plain_charset_utf-8")).unwrap(), text);
            assert_eq!(newest().unwrap().id, "remote");
            copy(&[("text/plain", "copied a moment later")]);
            until("the later copy goes out", sent("copied a moment later")).await;

            // The received clip itself never came back as a copy of this device.
            let devices = || {
                let g = hub.state.inner.lock().unwrap();
                g.items.iter().rev().map(|i| i.device.clone()).collect::<Vec<_>>()
            };
            assert_eq!(devices(), ["this-one", "peer", "this-one"]);

            let on_board = |mime: &str, what: String| {
                let (types, file) = (board.join("types"), board.join(mime.replace(['/', ';', '='], "_")));
                let mime = mime.to_string();
                Box::new(move || {
                    fs::read_to_string(&types).is_ok_and(|t| t.trim() == mime)
                        && fs::read_to_string(&file).is_ok_and(|t| t.contains(&what))
                }) as Box<dyn Fn() -> bool>
            };
            let received = |id: &str, text: &str| ClipItem {
                text: Some(text.into()),
                sha256: hex::encode(Sha256::digest(text)),
                ..clip(id)
            };

            // A text, then a file that takes long to read. Until the file is on the
            // clipboard the text still is, and it must not go out as copied here.
            hub.state.add_item(received("text-first", "the text before the file"));
            until("the text is on the clipboard", on_board(TEXT_TYPES[0], "the text before the file".into())).await;
            let pipe = hub.state.files_dir.join("big");
            assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
            hub.state.add_item(ClipItem {
                text: None,
                kind: "file".into(),
                filename: Some("big.bin".into()),
                file_id: Some("big".into()),
                sha256: hex::encode(Sha256::digest("big file")),
                ..clip("file")
            });
            let touch = || {
                let mut changed = OpenOptions::new().append(true).open(board.join("changed")).unwrap();
                changed.write_all(b"x").unwrap();
            };
            touch();
            tokio::time::sleep(Duration::from_millis(2500)).await;
            let meanwhile = newest().unwrap().id.clone();
            // Before any check can fail: the agent waits for this and would never end.
            tokio::task::spawn_blocking(move || fs::write(pipe, "big file")).await.unwrap().unwrap();
            assert_eq!(meanwhile, "file", "the text went out again");
            until("the file is on the clipboard", on_board("text/uri-list", "big.bin".into())).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(newest().unwrap().id, "file", "a received clip went out again");

            // A clip that arrives while a copy is being read replaces it.
            fs::write(board.join("slow"), "").unwrap();
            copy(&[("text/plain", "read slowly")]);
            let reading = board.join("reading");
            until("the copy is being read", Box::new(move || reading.exists())).await;
            hub.state.add_item(received("meanwhile", "arrived meanwhile"));
            until("it is on the clipboard", on_board(TEXT_TYPES[0], "arrived meanwhile".into())).await;
            fs::remove_file(board.join("slow")).unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(newest().unwrap().id, "meanwhile", "what it replaced went out");

            // Neither does a password: copied while the agent was already reading and thought
            // it was something else, or marked from the start.
            let asked = |times: u64| {
                let asked = board.join("asked");
                Box::new(move || fs::metadata(&asked).is_ok_and(|m| m.len() >= times)) as Box<dyn Fn() -> bool>
            };
            let _ = fs::remove_file(board.join("reading"));
            fs::write(board.join("slow"), "").unwrap();
            copy(&[("text/plain", "hunter2")]);
            let reading = board.join("reading");
            until("the password is being read", Box::new(move || reading.exists())).await;
            fs::write(board.join("types"), "x-kde-passwordManagerHint\ntext/plain").unwrap();
            fs::remove_file(board.join("slow")).unwrap();
            until("the agent sees the mark after reading", asked(1)).await;
            let before = fs::metadata(board.join("asked")).unwrap().len();
            copy(&[("x-kde-passwordManagerHint", "secret"), ("text/plain", "hunter2")]);
            until("the agent sees the mark before reading", asked(before + 1)).await;
            copy(&[("text/plain", "after the password")]);
            until("the next copy goes out", sent("after the password")).await;
            let texts: Vec<_> = hub.state.inner.lock().unwrap().items.iter().filter_map(|i| i.text.clone()).collect();
            assert!(!texts.iter().any(|t| t == "hunter2"), "a password went out: {texts:?}");

            // A received clip whose turn comes after something newer was copied here stays off.
            let sync = Mutex::new(AgentSyncState::default());
            let wl_copy = dir.join("wl-copy").to_string_lossy().into_owned();
            hub.state.add_item(received("newest", "copied since"));
            for (id, there) in [("meanwhile", false), ("newest", true)] {
                assert_eq!(put_received(&hub.state, &sync, &wl_copy, (id, id), "text/plain", b"x"), there);
            }
        });
        stop_clipboard_watcher();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_watcher_that_never_works_is_started_less_and_less() {
        let mut wait = WATCH_RETRY;
        for _ in 0..10 {
            wait = next_retry(wait, Duration::from_millis(10));
        }
        assert_eq!(wait, Duration::from_secs(60));
        assert_eq!(next_retry(wait, Duration::from_secs(3600)), WATCH_RETRY);
    }

    #[test]
    fn test_unique_dest_never_overwrites_a_different_file() {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let dest = |name: &str, bytes: &[u8]| {
            fs::write(dir.join("received"), bytes).unwrap();
            unique_dest(&dir, name, &dir.join("received")).0
        };
        assert_eq!(dest("a.txt", b"one"), dir.join("a.txt"));
        fs::write(dir.join("a.txt"), b"one").unwrap();
        // Same bytes: reuse. Different bytes: next free name.
        assert_eq!(dest("a.txt", b"one"), dir.join("a.txt"));
        assert_eq!(dest("a.txt", b"two"), dir.join("a (2).txt"));
        fs::write(dir.join("a (2).txt"), b"two").unwrap();
        assert_eq!(dest("a.txt", b"three"), dir.join("a (3).txt"));
        assert_eq!(dest("README", b"x"), dir.join("README"));
        fs::write(dir.join("README"), b"y").unwrap();
        assert_eq!(dest("README", b"x"), dir.join("README (2)"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_received_files_of_one_name_are_all_kept() {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", Uuid::new_v4().simple()));
        let (from, to) = (dir.join("from"), dir.join("to"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        std::thread::scope(|s| {
            for i in 0..12u8 {
                let (from, to) = (from.join(i.to_string()), &to);
                s.spawn(move || {
                    fs::write(&from, [i; 9]).unwrap();
                    let saved = save_received(to, "screenshot.png", &from).unwrap();
                    assert_eq!(fs::read(&saved).unwrap(), [i; 9]);
                    assert_eq!(save_received(to, "screenshot.png", &from).unwrap(), saved);
                });
            }
        });
        let mut found: Vec<u8> = fs::read_dir(&to).unwrap().map(|e| fs::read(e.unwrap().path()).unwrap()[0]).collect();
        found.sort();
        assert_eq!(found, (0..12).collect::<Vec<u8>>());
        // One that was cut off long ago goes, others stay.
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(7200);
        for name in [format!(".{}.part", Uuid::new_v4().simple()), ".mine.part".into()] {
            fs::File::create(to.join(name)).unwrap().set_modified(long_ago).unwrap();
        }
        assert!(save_received(&to, "a", &from.join("gone")).is_err());
        fs::remove_file(to.join(".mine.part")).unwrap();
        assert_eq!(fs::read_dir(&to).unwrap().count(), 12);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_constant_time_eq() {
        assert!(ct_eq("secret-token-1234", "secret-token-1234"));
        assert!(!ct_eq("secret-token-1234", "secret-token-1235"));
        assert!(!ct_eq("short", "longer"));
    }

    #[tokio::test]
    async fn test_login_cookie_bearer_and_inline_xss_sandbox() {
        let hub = test_hub().await;

        // 1. POST /api/login: wrong token -> 401 without Set-Cookie; valid token -> 200 with HttpOnly; SameSite=Strict.
        let bad = request_as(&hub, ("X-Unused", "1"), "POST", "/api/login", &[("Content-Type", "application/json")], br#"{"token":"wrong"}"#).await;
        assert_eq!(bad.status, 401);
        assert!(bad.header("set-cookie").is_none());

        let ok = request_as(
            &hub,
            ("X-Unused", "1"),
            "POST",
            "/api/login",
            &[("Content-Type", "application/json")],
            format!(r#"{{"token":"{TOKEN}"}}"#).as_bytes(),
        )
        .await;
        assert_eq!(ok.status, 200);
        let cookie = ok.header("set-cookie").expect("Set-Cookie on login");
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"), "{cookie}");

        // 2. GET /?token=...: valid -> 302 Location: / + no-store + Set-Cookie; wrong -> 200 without Set-Cookie.
        let redir = request_as(&hub, ("X-Unused", "1"), "GET", &format!("/?token={TOKEN}"), &[], b"").await;
        assert_eq!(redir.status, 302);
        assert_eq!(redir.header("location").as_deref(), Some("/"));
        assert_eq!(redir.header("cache-control").as_deref(), Some("no-store"));
        assert!(redir.header("set-cookie").is_some_and(|c| c.contains("HttpOnly") && c.contains("SameSite=Strict")));

        let wrong_q = request_as(&hub, ("X-Unused", "1"), "GET", "/?token=wrong", &[], b"").await;
        assert_eq!(wrong_q.status, 200);
        assert!(wrong_q.header("set-cookie").is_none());

        // 3. Auth via lowercase `bearer` and Cookie header.
        let bearer = request_as(&hub, ("Authorization", &format!("bearer {TOKEN}")), "GET", "/api/info", &[], b"").await;
        assert_eq!(bearer.status, 200);
        let by_cookie = request_as(&hub, ("Cookie", &format!("other=1; tailclip_token={TOKEN}")), "GET", "/api/info", &[], b"").await;
        assert_eq!(by_cookie.status, 200);

        // 4. Active content uploaded and requested with ?inline=1 must stay sandboxed as attachment.
        for (name, mime, bytes) in [
            ("x.html", "text/html", b"<script>alert(1)</script>".as_slice()),
            ("x.svg", "image/svg+xml", b"<svg onload='alert(1)'/>".as_slice()),
        ] {
            let up = request(
                &hub,
                "POST",
                "/api/clip",
                &[("Content-Type", mime), ("X-TailClip-Filename", name)],
                bytes,
            )
            .await;
            assert_eq!(up.status, 200);
            let fid = up.json()["item"]["id"].as_str().unwrap().to_string();
            let got = request(&hub, "GET", &format!("/api/files/{fid}?inline=1"), &[], b"").await;
            assert_eq!(got.status, 200);
            assert!(got.header("content-disposition").is_some_and(|v| v.starts_with("attachment")), "{name}: {:?}", got.header("content-disposition"));
            assert_eq!(got.header("x-content-type-options").as_deref(), Some("nosniff"));
            assert_eq!(got.header("content-security-policy").as_deref(), Some("sandbox; default-src 'none'"));
        }
    }

    #[tokio::test]
    async fn test_update_install_without_an_update_is_a_conflict() {
        let hub = test_hub().await;
        let r = request(&hub, "POST", "/api/update/install", &[], b"").await;
        assert_eq!(r.status, 409);
    }
}
