//! TailClip 1.0 engine (spike).
//!
//! Every device runs a node. Nodes on the same Tailscale tailnet that share a group key
//! find each other and keep one thing in sync: the newest clip. There is no hub; a
//! device that was away asks any online peer for the newest clip when it comes back.
//!
//! Wire protocol (HTTP/1.1 on the device's Tailscale address, port 8788):
//!   GET  /v1/hello   who you are, the peers you know, your newest clip
//!   POST /v1/clip    "here is a newer clip" (push)
//!   GET  /v1/newest  the newest clip you have (catch-up)
//! Every request carries `X-TailClip-Key`, derived from the group key, and
//! `X-TailClip-Peer`, the caller's own PeerInfo, so peers learn about each other.
//!
//! Ordering uses a hybrid logical clock (milliseconds since 1970, but never behind any
//! stamp this device has seen) plus the origin device's ID. With synced clocks the most
//! recent copy wins; a device whose clock is behind still orders after what it has seen.

use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PORT: u16 = 8788;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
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
    eprintln!("{} {}", chrono::Local::now().format("%H:%M:%S%.3f"), msg.as_ref());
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
    /// File name, for "image" and "file".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    pub size: u64,
    pub sha256: String,
    pub created_at: String,
}

impl Clip {
    /// Total order across devices: the later stamp wins, ties go to the higher origin ID.
    pub fn is_newer_than(&self, other: Option<&Clip>) -> bool {
        match other {
            None => true,
            Some(o) => (self.stamp, self.origin.as_str()) > (o.stamp, o.origin.as_str()),
        }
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
    let q = link.trim().split_once('?')?.1;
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

#[derive(Serialize, Deserialize)]
struct Saved {
    id: String,
    clock: u64,
    newest: Option<Clip>,
    peers: Vec<PeerInfo>,
}

fn private_write(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(tmp, path)
}

pub fn load_key() -> Option<GroupKey> {
    GroupKey::from_b64(&fs::read_to_string(config_dir().join("group.key")).ok()?)
}

pub fn save_key(key: &GroupKey) -> std::io::Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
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
}

fn tailscale_bin() -> String {
    if let Ok(p) = std::env::var("TAILCLIP_TAILSCALE") {
        return p;
    }
    if cfg!(windows) {
        return r"C:\Program Files\Tailscale\tailscale.exe".into();
    }
    if cfg!(target_os = "macos") && Command::new("tailscale").arg("version").output().is_err() {
        return "/Applications/Tailscale.app/Contents/MacOS/Tailscale".into();
    }
    "tailscale".into()
}

/// Asks the local Tailscale daemon which of this user's devices are online.
/// Works on macOS, Windows and Linux; Android apps have no access to it.
pub fn tailnet() -> Option<Tailnet> {
    let mut cmd = Command::new(tailscale_bin());
    cmd.args(["status", "--json"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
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
    let mut online = Vec::new();
    if let Some(peers) = v.get("Peer").and_then(|p| p.as_object()) {
        for p in peers.values() {
            let is_online = p.get("Online").and_then(|o| o.as_bool()).unwrap_or(false);
            let same_user = my_user.is_some() && p.get("UserID").and_then(|u| u.as_i64()) == my_user;
            if is_online && same_user {
                if let Some(ip) = v4(p) {
                    let name = p.get("HostName").and_then(|h| h.as_str()).unwrap_or("").to_string();
                    online.push((ip, name));
                }
            }
        }
    }
    Some(Tailnet {
        self_ip: v4(me),
        self_name: me.get("HostName").and_then(|h| h.as_str()).map(str::to_string),
        online,
    })
}

// ---------------------------------------------------------------------------- node

#[derive(Debug, Clone)]
pub struct Peer {
    pub info: PeerInfo,
    pub online: bool,
    pub last_seen: Option<Instant>,
    pub last_fail: Option<Instant>,
}

pub struct State {
    pub clock: u64,
    pub newest: Option<Clip>,
    pub peers: HashMap<String, Peer>,
    /// Addresses that answered nothing or weren't TailClip, so discovery doesn't retry them every round.
    pub not_tailclip: HashMap<String, Instant>,
}

/// What happened, for the app to show or act on (put the text on the clipboard).
#[derive(Debug, Clone)]
pub enum Event {
    Received(Clip),
    PeersChanged,
}

pub struct Node {
    pub me: Mutex<PeerInfo>,
    pub key: GroupKey,
    pub token: String,
    pub state: Mutex<State>,
    pub events: tokio::sync::broadcast::Sender<Event>,
    /// Images and files this device can hand out, by SHA-256.
    pub blobs: Mutex<HashMap<String, PathBuf>>,
    agent: ureq::Agent,
}

impl Node {
    pub fn open(key: GroupKey, name: String) -> Arc<Self> {
        let dir = config_dir();
        let _ = fs::create_dir_all(&dir);
        let saved: Option<Saved> = fs::read(dir.join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let id = saved.as_ref().map(|s| s.id.clone()).unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let mut peers = HashMap::new();
        for p in saved.as_ref().map(|s| s.peers.clone()).unwrap_or_default() {
            peers.insert(p.id.clone(), Peer { info: p, online: false, last_seen: None, last_fail: None });
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(3)))
            .http_status_as_error(false)
            .build()
            .into();
        let node = Arc::new(Self {
            me: Mutex::new(PeerInfo { id, name, platform: platform().into(), addr: String::new(), version: VERSION.into() }),
            token: key.request_token(),
            key,
            state: Mutex::new(State {
                clock: saved.as_ref().map(|s| s.clock).unwrap_or(0),
                newest: saved.and_then(|s| s.newest),
                peers,
                not_tailclip: HashMap::new(),
            }),
            events: tokio::sync::broadcast::channel(32).0,
            blobs: Mutex::new(HashMap::new()),
            agent,
        });
        node.save();
        node
    }

    pub fn me(&self) -> PeerInfo {
        self.me.lock().unwrap().clone()
    }

    fn save(&self) {
        let st = self.state.lock().unwrap();
        let saved = Saved {
            id: self.me().id,
            clock: st.clock,
            newest: st.newest.clone(),
            peers: st.peers.values().map(|p| p.info.clone()).collect(),
        };
        drop(st);
        if let Ok(b) = serde_json::to_vec_pretty(&saved) {
            let _ = private_write(&config_dir().join("state.json"), &b);
        }
    }

    /// The version this node reports to peers (the app's, not the library's).
    pub fn set_version(&self, v: &str) {
        self.me.lock().unwrap().version = v.to_string();
    }

    pub fn rename(&self, name: &str) {
        self.me.lock().unwrap().name = name.to_string();
        self.save();
    }

    pub fn hello(&self) -> Hello {
        let st = self.state.lock().unwrap();
        Hello {
            me: self.me(),
            clock: st.clock,
            newest: st.newest.clone(),
            peers: st.peers.values().map(|p| p.info.clone()).collect(),
        }
    }

    /// Accepts a clip if it's newer than ours. Returns true when it replaced our newest.
    pub fn accept(&self, clip: Clip, how: &str) -> bool {
        let mut st = self.state.lock().unwrap();
        st.clock = st.clock.max(clip.stamp);
        if !clip.is_newer_than(st.newest.as_ref()) {
            return false;
        }
        // A device that never held a clip takes a caught-up one as its starting point.
        let first_ever = st.newest.is_none();
        log(format!("{how}: \"{}\" from {} (t={})", preview(&clip), clip.origin_name, clip.stamp));
        st.newest = Some(clip.clone());
        drop(st);
        self.save();
        if !(first_ever && how.starts_with("caught up")) {
            let _ = self.events.send(Event::Received(clip));
        }
        true
    }

    /// Records a device we heard from (a request carried its PeerInfo, or gossip named it).
    pub fn learn(&self, info: PeerInfo, seen: bool) {
        let me = self.me();
        if info.id == me.id || info.id.is_empty() || (!info.addr.is_empty() && info.addr == me.addr) {
            return;
        }
        let mut st = self.state.lock().unwrap();
        // One address is one device: a device seen at an address replaces older identities
        // there, and gossip about a different identity at a known address is ignored.
        if !info.addr.is_empty() {
            if seen {
                st.peers.retain(|id, p| *id == info.id || p.info.addr != info.addr);
            } else if !st.peers.contains_key(&info.id) && st.peers.values().any(|p| p.info.addr == info.addr) {
                return;
            }
        }
        let changed = match st.peers.get_mut(&info.id) {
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
                if seen {
                    p.online = true;
                    p.last_seen = Some(Instant::now());
                }
                was != (p.info.clone(), p.online)
            }
            None => {
                if seen {
                    log(format!("found {} ({}) at {}", info.name, info.platform, info.addr));
                }
                let online = seen;
                st.peers.insert(info.id.clone(), Peer { info, online, last_seen: seen.then(Instant::now), last_fail: None });
                true
            }
        };
        drop(st);
        if changed {
            self.save();
            let _ = self.events.send(Event::PeersChanged);
        }
    }

    fn mark_offline(&self, id: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(p) = st.peers.get_mut(id) {
            if p.online {
                log(format!("lost {}", p.info.name));
            }
            p.online = false;
            p.last_fail = Some(Instant::now());
        }
        drop(st);
        let _ = self.events.send(Event::PeersChanged);
    }

    fn peer_header(&self) -> String {
        B64.encode(serde_json::to_vec(&self.me()).unwrap_or_default())
    }

    /// Blocking HTTP call to another node.
    fn call(&self, addr: &str, path: &str, body: Option<&Clip>) -> Result<ureq::http::Response<ureq::Body>, String> {
        let url = format!("http://{addr}{path}");
        let res = match body {
            Some(c) => self
                .agent
                .post(&url)
                .header("X-TailClip-Key", &self.token)
                .header("X-TailClip-Peer", &self.peer_header())
                .send_json(c),
            None => self
                .agent
                .get(&url)
                .header("X-TailClip-Key", &self.token)
                .header("X-TailClip-Peer", &self.peer_header())
                .call(),
        };
        let res = res.map_err(|e| e.to_string())?;
        if res.status() == 401 {
            return Err("not in this group (wrong key)".into());
        }
        if !res.status().is_success() {
            return Err(format!("answered {}", res.status()));
        }
        Ok(res)
    }

    /// Says hello to an address. On success, learns the peer and the peers it knows,
    /// and catches up if it has a newer clip.
    pub fn greet(&self, addr: &str) -> Result<PeerInfo, String> {
        let mut res = self.call(addr, "/v1/hello", None)?;
        let h: Hello = res.body_mut().read_json().map_err(|e| e.to_string())?;
        let mut info = h.me.clone();
        if info.addr.is_empty() {
            info.addr = addr.to_string();
        }
        self.learn(info.clone(), true);
        for p in h.peers {
            if p.id != self.me().id {
                self.learn(p, false);
            }
        }
        if let Some(c) = h.newest {
            self.accept(c, &format!("caught up from {}", info.name));
        }
        {
            let mut st = self.state.lock().unwrap();
            st.clock = st.clock.max(h.clock);
        }
        Ok(info)
    }

    /// Creates a clip from text copied on this device.
    pub fn new_text_clip(&self, text: String) -> Clip {
        let me = self.me();
        let mut st = self.state.lock().unwrap();
        st.clock = tick(st.clock);
        let clip = Clip {
            id: uuid::Uuid::new_v4().simple().to_string(),
            origin: me.id,
            origin_name: me.name,
            stamp: st.clock,
            kind: "text".into(),
            name: None,
            mime: None,
            size: text.len() as u64,
            sha256: hex::encode(Sha256::digest(text.as_bytes())),
            text: Some(text),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        st.newest = Some(clip.clone());
        drop(st);
        self.save();
        clip
    }

    /// Creates a clip for an image or file copied on this device and keeps the file servable.
    pub fn new_file_clip(&self, kind: &str, path: &std::path::Path, name: String, mime: String) -> std::io::Result<Clip> {
        let mut f = fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        let mut size = 0u64;
        loop {
            let n = std::io::Read::read(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            hasher.update(&buf[..n]);
        }
        let sha = hex::encode(hasher.finalize());
        self.blobs.lock().unwrap().insert(sha.clone(), path.to_path_buf());
        let me = self.me();
        let mut st = self.state.lock().unwrap();
        st.clock = tick(st.clock);
        let clip = Clip {
            id: uuid::Uuid::new_v4().simple().to_string(),
            origin: me.id,
            origin_name: me.name,
            stamp: st.clock,
            kind: kind.into(),
            text: None,
            name: Some(name),
            mime: Some(mime),
            size,
            sha256: sha,
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        st.newest = Some(clip.clone());
        drop(st);
        self.save();
        Ok(clip)
    }

    /// Fetches an announced image or file into `dir/<sha256>`: from its origin first, then any peer.
    pub fn fetch_blob(&self, clip: &Clip, dir: &std::path::Path) -> Option<PathBuf> {
        let dest = dir.join(&clip.sha256);
        if let Some(p) = self.blobs.lock().unwrap().get(&clip.sha256).cloned() {
            if p.is_file() {
                return Some(p);
            }
        }
        let sources: Vec<String> = {
            let st = self.state.lock().unwrap();
            let mut all: Vec<&Peer> = st.peers.values().filter(|p| !p.info.addr.is_empty()).collect();
            all.sort_by_key(|p| p.info.id != clip.origin);
            all.into_iter().map(|p| p.info.addr.clone()).collect()
        };
        let _ = fs::create_dir_all(dir);
        for addr in sources {
            let url = format!("http://{addr}/v1/blob/{}", clip.sha256);
            let res = self
                .agent
                .get(&url)
                .config()
                .timeout_global(Some(Duration::from_secs(300)))
                .build()
                .header("X-TailClip-Key", &self.token)
                .header("X-TailClip-Peer", &self.peer_header())
                .call();
            let Ok(mut res) = res else { continue };
            if !res.status().is_success() {
                continue;
            }
            let tmp = dir.join(format!("{}.part", clip.sha256));
            let Ok(mut out) = fs::File::create(&tmp) else { continue };
            let mut reader = res.body_mut().with_config().limit(200 * 1024 * 1024).reader();
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 1 << 16];
            let mut ok = true;
            loop {
                match std::io::Read::read(&mut reader, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        hasher.update(&buf[..n]);
                        if std::io::Write::write_all(&mut out, &buf[..n]).is_err() {
                            ok = false;
                            break;
                        }
                    }
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
            drop(out);
            if ok && hex::encode(hasher.finalize()) == clip.sha256 && fs::rename(&tmp, &dest).is_ok() {
                self.blobs.lock().unwrap().insert(clip.sha256.clone(), dest.clone());
                return Some(dest);
            }
            let _ = fs::remove_file(&tmp);
        }
        None
    }

    /// Sends a clip to every known peer at once. Returns (name, result, milliseconds) per peer.
    pub fn push_all(self: &Arc<Self>, clip: &Clip) -> Vec<(String, Result<bool, String>, u128)> {
        let targets: Vec<PeerInfo> = {
            let st = self.state.lock().unwrap();
            st.peers.values().filter(|p| !p.info.addr.is_empty()).map(|p| p.info.clone()).collect()
        };
        let handles: Vec<_> = targets
            .into_iter()
            .map(|p| {
                let node = Arc::clone(self);
                let clip = clip.clone();
                std::thread::spawn(move || {
                    let t = Instant::now();
                    let r = node.call(&p.addr, "/v1/clip", Some(&clip)).and_then(|mut res| {
                        res.body_mut().read_json::<PushReply>().map_err(|e| e.to_string())
                    });
                    let ms = t.elapsed().as_millis();
                    match r {
                        Ok(reply) => {
                            node.learn(PeerInfo { version: String::new(), ..p.clone() }, true);
                            if let Some(newer) = reply.newest {
                                node.accept(newer, &format!("{} had newer", p.name));
                            }
                            (p.name, Ok(reply.accepted), ms)
                        }
                        Err(e) => {
                            node.mark_offline(&p.id);
                            (p.name, Err(e), ms)
                        }
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    }

    /// One discovery round: ask Tailscale who's online and greet the ones we don't know yet,
    /// plus any peers gossip told us about.
    pub fn discover(self: &Arc<Self>) {
        self.discover_with(tailnet())
    }

    /// A discovery round using a Tailscale status the caller already read.
    pub fn discover_with(self: &Arc<Self>, net: Option<Tailnet>) {
        let mut candidates: Vec<String> = Vec::new();
        if let Some(net) = net {
            if let Some(ip) = &net.self_ip {
                self.me.lock().unwrap().addr = format!("{ip}:{PORT}");
            }
            let online_ips: Vec<String> = net.online.iter().map(|(ip, _)| ip.clone()).collect();
            let st = self.state.lock().unwrap();
            for ip in &online_ips {
                let addr = format!("{ip}:{PORT}");
                let known_online = st.peers.values().any(|p| p.online && p.info.addr == addr);
                let recently_failed = st.not_tailclip.get(&addr).is_some_and(|t| t.elapsed() < Duration::from_secs(300));
                if !known_online && !recently_failed {
                    candidates.push(addr);
                }
            }
            // Devices Tailscale reports offline are offline for us too.
            let gone: Vec<String> = st
                .peers
                .values()
                .filter(|p| p.online && !p.info.addr.is_empty())
                .filter(|p| !online_ips.iter().any(|ip| p.info.addr.starts_with(&format!("{ip}:"))))
                .map(|p| p.info.id.clone())
                .collect();
            drop(st);
            for id in gone {
                self.mark_offline(&id);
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
        let handles: Vec<_> = candidates
            .into_iter()
            .map(|addr| {
                let node = Arc::clone(self);
                std::thread::spawn(move || {
                    if node.greet(&addr).is_err() {
                        node.state.lock().unwrap().not_tailclip.insert(addr, Instant::now());
                    }
                })
            })
            .collect();
        for h in handles {
            let _ = h.join();
        }
    }
}

/// Next hybrid-logical-clock stamp: now in milliseconds, or one past the last stamp seen
/// if that is later (another device's clock is ahead, or two copies in the same millisecond).
pub fn tick(last: u64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    now.max(last + 1)
}

pub fn preview(c: &Clip) -> String {
    let t = c.text.clone().unwrap_or_default().replace('\n', " ");
    if t.chars().count() > 40 {
        format!("{}…", t.chars().take(40).collect::<String>())
    } else {
        t
    }
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub fn decode_peer_header(v: &str) -> Option<PeerInfo> {
    serde_json::from_slice(&B64.decode(v).ok()?).ok()
}

// ---------------------------------------------------------------------------- server

pub mod server {
    use super::*;
    use axum::{
        extract::State as AxState,
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::{get, post},
        Json, Router,
    };
    use std::net::SocketAddr;

    fn authed(node: &Node, h: &HeaderMap) -> bool {
        h.get("x-tailclip-key").and_then(|v| v.to_str().ok()).is_some_and(|t| ct_eq(t, &node.token))
    }

    fn caller(node: &Node, h: &HeaderMap, remote: Option<SocketAddr>) {
        if let Some(mut info) = h.get("x-tailclip-peer").and_then(|v| v.to_str().ok()).and_then(decode_peer_header) {
            // Trust the address the request came from over the one it claims.
            if let Some(r) = remote {
                if !r.ip().is_loopback() {
                    info.addr = format!("{}:{PORT}", r.ip());
                }
            }
            if !info.addr.is_empty() {
                node.learn(info, true);
            }
        }
    }

    async fn hello(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        h: HeaderMap,
    ) -> Response {
        if !authed(&node, &h) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        caller(&node, &h, Some(remote));
        Json(node.hello()).into_response()
    }

    async fn newest(AxState(node): AxState<Arc<Node>>, h: HeaderMap) -> Response {
        if !authed(&node, &h) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        Json(node.state.lock().unwrap().newest.clone()).into_response()
    }

    async fn clip(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        h: HeaderMap,
        Json(c): Json<Clip>,
    ) -> Response {
        if !authed(&node, &h) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        caller(&node, &h, Some(remote));
        let accepted = node.accept(c, "received");
        let newest = if accepted { None } else { node.state.lock().unwrap().newest.clone() };
        Json(PushReply { accepted, newest }).into_response()
    }

    async fn blob(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::Path(sha): axum::extract::Path<String>,
        h: HeaderMap,
    ) -> Response {
        if !authed(&node, &h) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let path = node.blobs.lock().unwrap().get(&sha).cloned();
        let mime = node
            .state
            .lock()
            .unwrap()
            .newest
            .as_ref()
            .filter(|c| c.sha256 == sha)
            .and_then(|c| c.mime.clone())
            .unwrap_or_else(|| "application/octet-stream".into());
        match path {
            Some(p) => match tokio::fs::read(&p).await {
                Ok(data) => ([(axum::http::header::CONTENT_TYPE, mime)], data).into_response(),
                Err(_) => StatusCode::NOT_FOUND.into_response(),
            },
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    #[derive(Deserialize)]
    struct SendReq {
        text: String,
    }

    /// Local control for the CLI and tests: copy text "on this device".
    async fn local_send(
        AxState(node): AxState<Arc<Node>>,
        axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<SocketAddr>,
        h: HeaderMap,
        Json(r): Json<SendReq>,
    ) -> Response {
        if !authed(&node, &h) || !remote.ip().is_loopback() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let clip = node.new_text_clip(r.text);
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
        h: HeaderMap,
    ) -> Response {
        if !authed(&node, &h) || !remote.ip().is_loopback() {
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
            .route("/v1/blob/{sha}", get(blob))
            .route("/local/send", post(local_send))
            .route("/local/status", get(local_status))
            .with_state(node)
    }

    /// Runs a node: listens on the Tailscale address (moving when it changes, or waiting
    /// while Tailscale is off) and looks for peers every `every`. With `local`, also
    /// listens on 127.0.0.1 for the `tailclipd` CLI. Never returns.
    pub async fn run(node: Arc<Node>, every: Duration, local: bool) {
        if local {
            let n = Arc::clone(&node);
            tokio::spawn(async move { listen(n, "127.0.0.1".into()).await });
        }
        let mut bound: Option<String> = None;
        let mut task: Option<tokio::task::JoinHandle<()>> = None;
        loop {
            let net = tokio::task::spawn_blocking(tailnet).await.ok().flatten();
            let ip = net.as_ref().and_then(|n| n.self_ip.clone());
            if ip != bound {
                if let Some(t) = task.take() {
                    t.abort();
                }
                node.me.lock().unwrap().addr = ip.as_ref().map(|i| format!("{i}:{PORT}")).unwrap_or_default();
                if let Some(ip) = &ip {
                    let n = Arc::clone(&node);
                    let ip = ip.clone();
                    task = Some(tokio::spawn(async move { listen(n, ip).await }));
                } else {
                    log("Tailscale is off; waiting for it");
                }
                bound = ip;
                let _ = node.events.send(Event::PeersChanged);
            }
            let n = Arc::clone(&node);
            let _ = tokio::task::spawn_blocking(move || n.discover_with(net)).await;
            tokio::time::sleep(every).await;
        }
    }

    async fn listen(node: Arc<Node>, host: String) {
        let Ok(addr) = format!("{host}:{PORT}").parse::<SocketAddr>() else { return };
        // The address can take a moment to come up after Tailscale connects.
        for _ in 0..10 {
            match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => {
                    log(format!("listening on {addr}"));
                    let app = router(Arc::clone(&node)).into_make_service_with_connect_info::<SocketAddr>();
                    let _ = axum::serve(l, app).await;
                    return;
                }
                Err(e) => {
                    log(format!("can't listen on {addr} yet: {e}"));
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
    }

    /// Listens on the Tailscale address (never the LAN) and on 127.0.0.1 for local control.
    pub async fn serve(node: Arc<Node>, tailscale_ip: Option<String>) {
        let mut hosts = vec!["127.0.0.1".to_string()];
        if let Some(ip) = tailscale_ip {
            hosts.push(ip);
        }
        let mut tasks = Vec::new();
        for host in hosts {
            let addr: SocketAddr = match format!("{host}:{PORT}").parse() {
                Ok(a) => a,
                Err(_) => continue,
            };
            match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => {
                    log(format!("listening on {addr}"));
                    let app = router(Arc::clone(&node)).into_make_service_with_connect_info::<SocketAddr>();
                    tasks.push(tokio::spawn(async move {
                        let _ = axum::serve(l, app).await;
                    }));
                }
                Err(e) => log(format!("can't listen on {addr}: {e}")),
            }
        }
        for t in tasks {
            let _ = t.await;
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
            name: None,
            mime: None,
            size: 1,
            sha256: String::new(),
            created_at: String::new(),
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
    }
}

/// Lowercase hex SHA-256, as clips carry it.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
