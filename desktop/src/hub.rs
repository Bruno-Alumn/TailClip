//! Talks to a 0.x TailClip hub so this computer keeps syncing with devices that haven't
//! moved to peer-to-peer yet. Goes away with the hub.

use serde::Deserialize;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tailclip_core::{Clip, Node};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

#[derive(Deserialize, Clone, Debug)]
pub struct Item {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub mime: Option<String>,
    pub sha256: String,
    #[serde(default)]
    pub size: Option<u64>,
    pub device: String,
}

#[derive(Clone)]
pub struct Hub {
    pub base: String,
    token: String,
    device: String,
    agent: ureq::Agent,
    /// Set when the user stops using this hub. Shared by every copy.
    stopped: Arc<AtomicBool>,
    /// To the thread that sends, one clip after another. That thread itself has none.
    uploads: Option<mpsc::Sender<Upload>>,
    /// The stamp of the newest clip that was sent to this hub or came from it.
    newest: Arc<AtomicU64>,
}

/// A clip for the hub. The hub takes what arrives last for the newest, so a clip never
/// goes out after a newer one.
struct Upload {
    stamp: u64,
    what: What,
}

enum What {
    Text(String),
    File { path: PathBuf, name: String, mime: String, kind: String },
}

/// A file being sent, which ends with an error as soon as `overtaken` says so.
struct Until<R, F>(R, F);

impl<R: Read, F: Fn() -> bool> Read for Until<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if (self.1)() {
            return Err(std::io::Error::other("not needed any more"));
        }
        self.0.read(buf)
    }
}

/// Reads `http://100.x.y.z:8787/?token=abc`.
pub fn parse_link(link: &str) -> Option<(String, String)> {
    let link = link.trim();
    let (base, query) = link.split_once('?')?;
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return None;
    }
    let query = query.split('#').next().unwrap_or(query);
    let token = query.split('&').find_map(|kv| kv.strip_prefix("token="))?;
    (token.len() >= 16).then(|| (base.trim_end_matches('/').to_string(), token.to_string()))
}

/// Finds the hub's address, and refuses one that Tailscale should carry when it doesn't:
/// with Tailscale off, whoever has that address on this network would get the token and
/// every copy. A hub on the home network is called as ever.
struct InsideTailscale(DefaultResolver, Arc<Node>);

impl std::fmt::Debug for InsideTailscale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InsideTailscale")
    }
}

impl Resolver for InsideTailscale {
    fn resolve(&self, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let found = self.0.resolve(uri, config, timeout)?;
        let (host, me) = (uri.host().unwrap_or_default(), self.1.me().addr);
        let mut allowed = self.empty();
        for to in found.iter().filter(|to| tailclip_core::hub_stays_inside(host, **to, &me)) {
            allowed.push(*to);
        }
        if allowed.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(allowed) }
    }
}

impl Hub {
    pub fn new(base: String, token: String, device: String, node: Arc<Node>) -> Self {
        // No limit on the whole of it: a large file on a slow link takes minutes. What ends a
        // call is a hub that isn't there or has gone quiet.
        let config = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_per_read(Some(Duration::from_secs(70)))
            // Shorter: later clips wait for the one on its way.
            .timeout_per_write(Some(Duration::from_secs(15)))
            // Straight to the hub, as for peers: a web proxy has no business seeing what was
            // copied, and a hub doesn't send anyone elsewhere.
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), InsideTailscale(DefaultResolver::default(), node));
        let (uploads, waiting) = mpsc::channel();
        let hub = Self { base, token, device, agent, stopped: Arc::default(), uploads: None, newest: Arc::default() };
        let sender = hub.clone();
        std::thread::spawn(move || sender.send_all(waiting));
        Self { uploads: Some(uploads), ..hub }
    }

    /// Sends a clip to the hub, with its file if it isn't text. Doesn't wait for it.
    pub fn send(&self, clip: Clip, path: Option<PathBuf>) {
        if clip.is_large() {
            return; // More than a hub accepts.
        }
        let what = match (clip.text, path) {
            (Some(text), _) => What::Text(text),
            (None, Some(path)) => What::File {
                path,
                name: clip.name.unwrap_or_else(|| "clip".into()),
                mime: clip.mime.unwrap_or_else(|| "application/octet-stream".into()),
                kind: clip.kind,
            },
            _ => return,
        };
        self.overtaken_by(clip.stamp);
        if let Some(uploads) = &self.uploads {
            let _ = uploads.send(Upload { stamp: clip.stamp, what });
        }
    }

    /// The hub has, or is about to get, a clip with this stamp: a file older than that which
    /// is still on its way there isn't finished.
    pub fn overtaken_by(&self, stamp: u64) {
        self.newest.fetch_max(stamp, Ordering::SeqCst);
    }

    /// Sends what arrives, in order, until nobody can send any more.
    fn send_all(&self, waiting: mpsc::Receiver<Upload>) {
        let (mut next, mut sent) = (None, 0);
        while let Some(Upload { stamp, what }) = next.take().or_else(|| waiting.recv().ok()) {
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            if stamp < sent {
                continue;
            }
            sent = stamp;
            let _busy = crate::Busy::new();
            let overtaken = || self.newest.load(Ordering::SeqCst) > stamp || self.stopped.load(Ordering::Relaxed);
            let ok = match what {
                What::Text(text) => self.send_text(&text),
                // A large file takes a while, and newer clips shouldn't wait for it.
                What::File { path, name, mime, kind } => self.send_file(&path, &name, &mime, &kind, overtaken) || overtaken(),
            };
            if !ok {
                // The hub is off. Once it's back only the newest clip matters.
                next = waiting.try_iter().max_by_key(|u| u.stamp);
            }
        }
    }

    /// Ends the listener: nothing more is taken from this hub. The thread itself goes when
    /// the hub next writes to it, which it does at least every half minute.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    fn get(&self, path: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        self.agent
            .get(format!("{}{}", self.base, path))
            .header("X-TailClip-Token", &self.token)
            .header("X-TailClip-Platform", crate::PLATFORM)
    }

    /// Listens to the hub's event stream on a thread, reconnecting until `stop`.
    pub fn listen(&self, on_item: impl Fn(Item) + Send + 'static, on_state: impl Fn(bool) + Send + 'static) {
        let me = self.clone();
        std::thread::spawn(move || {
            let mut backoff = 1;
            let stopped = || me.stopped.load(Ordering::Relaxed);
            while !stopped() {
                let path = format!(
                    "/api/events?device={}&platform={}&version={}",
                    urlencode(&me.device),
                    crate::PLATFORM,
                    crate::VERSION
                );
                // The hub says something at least every half minute, so silence means it's gone.
                if let Ok(mut r) = me.get(&path).call() {
                    if r.status().is_success() {
                        on_state(true);
                        backoff = 1;
                        let reader = BufReader::new(r.body_mut().as_reader());
                        let mut event = String::new();
                        for line in reader.lines() {
                            let Ok(line) = line else { break };
                            if stopped() {
                                return;
                            }
                            if let Some(e) = line.strip_prefix("event:") {
                                event = e.trim().to_string();
                            } else if let Some(d) = line.strip_prefix("data:") {
                                if event == "clip" {
                                    if let Ok(item) = serde_json::from_str::<Item>(d.trim()) {
                                        on_item(item);
                                    }
                                }
                            }
                        }
                    }
                }
                if stopped() {
                    return;
                }
                on_state(false);
                std::thread::sleep(Duration::from_secs(backoff));
                backoff = (backoff * 2).min(30);
            }
        });
    }

    fn send_text(&self, text: &str) -> bool {
        let body = serde_json::json!({ "text": text, "device": self.device, "platform": crate::PLATFORM });
        self.agent
            .post(format!("{}/api/clip", self.base))
            .header("X-TailClip-Token", &self.token)
            .header("X-TailClip-Platform", crate::PLATFORM)
            .send_json(body)
            .is_ok()
    }

    fn send_file(&self, path: &Path, name: &str, mime: &str, kind: &str, overtaken: impl Fn() -> bool) -> bool {
        // Sent piece by piece: a file can be large.
        let Ok(file) = std::fs::File::open(path) else { return true };
        let Ok(size) = file.metadata().map(|m| m.len()) else { return true };
        self.agent
            // Not in a header, which can't hold every name.
            .post(format!("{}/api/clip?device={}", self.base, urlencode(&self.device)))
            .header("X-TailClip-Token", &self.token)
            .header("X-TailClip-Platform", crate::PLATFORM)
            .header("X-TailClip-Filename", urlencode(name))
            .header("X-TailClip-Kind", kind)
            .header("Content-Length", size)
            .content_type(mime)
            .send(ureq::SendBody::from_reader(&mut Until(file.take(size), overtaken)))
            .is_ok()
    }

    /// Fetches an image or file to `part`. Returns whether all of it is there; if not, nothing is.
    pub fn download(&self, item: &Item, part: &Path) -> std::io::Result<bool> {
        let done = self.download_to(item, part);
        if !matches!(done, Ok(true)) {
            let _ = std::fs::remove_file(part);
        }
        done
    }

    /// False if the hub didn't send it, an error if it can't be written here.
    fn download_to(&self, item: &Item, part: &Path) -> std::io::Result<bool> {
        use std::io::{Read, Write};
        let Ok(mut r) = self.get(&format!("/api/files/{}", item.id)).call() else { return Ok(false) };
        if !r.status().is_success() {
            return Ok(false);
        }
        let mut body = r.body_mut().with_config().limit(200 * 1024 * 1024).reader();
        let mut file = std::fs::File::create(part)?;
        let mut buf = vec![0; 1 << 16];
        loop {
            match body.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => file.write_all(&buf[..n])?,
                Err(_) => return Ok(false),
            }
        }
        Ok(tailclip_core::sha256_file(part)?.0 == item.sha256)
    }
}

pub fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_hub_ends_up_with_the_newest_clip() {
        let dir = std::env::temp_dir().join(format!("tailclip-hub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("big");
        std::fs::write(&big, vec![7u8; 60_000_000]).unwrap();

        // A hub that is slow to take a file in, and counts only what arrived whole.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (arrived, whole) = mpsc::channel();
        let (started, file_started) = mpsc::channel();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let mut s = BufReader::new(s);
                let (mut size, mut line) = (0, String::new());
                while s.read_line(&mut line).is_ok_and(|n| n > 2) {
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        size = n.trim().parse().unwrap();
                    }
                    line.clear();
                }
                if size > 1000 {
                    started.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(300));
                }
                let mut body = Vec::new();
                let _ = s.by_ref().take(size).read_to_end(&mut body);
                if body.len() as u64 == size {
                    let _ = s.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = arrived.send(String::from_utf8_lossy(&body[..body.len().min(100)]).into_owned());
                }
            }
        });

        let node = Node::open_in(dir.clone(), tailclip_core::GroupKey::generate(), "A".into());
        let hub = Hub::new(base, "token".into(), "Anna’s PC".into(), Arc::clone(&node));
        let old = node.new_text_clip("older".into());
        hub.send(node.new_file_clip("file", &big, "big".into(), "application/octet-stream".into()).unwrap(), Some(big));
        file_started.recv_timeout(Duration::from_secs(10)).unwrap();
        for text in ["second", "third"] {
            hub.send(node.new_text_clip(text.into()), None);
        }
        // One that was slow to get here stays behind.
        hub.send(old, None);
        hub.send(node.new_text_clip("last".into()), None);
        let got: Vec<String> = (0..3).map(|_| whole.recv_timeout(Duration::from_secs(10)).unwrap()).collect();
        for (got, text) in got.iter().zip(["second", "third", "last"]) {
            assert!(got.contains(text), "{got:?}");
        }
        assert!(whole.recv_timeout(Duration::from_millis(500)).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_link_enforces_http_schemes_and_strips_fragments() {
        let tok = "0123456789abcdef";
        assert_eq!(parse_link(&format!("http://100.64.0.1:8787/?token={tok}")), Some(("http://100.64.0.1:8787".into(), tok.into())));
        assert_eq!(parse_link(&format!("  https://hub.ts.net/?foo=1&token={tok}#frag  ")), Some(("https://hub.ts.net".into(), tok.into())));
        assert!(parse_link(&format!("httpx://100.64.0.1:8787/?token={tok}")).is_none());
        assert!(parse_link(&format!("ftp://100.64.0.1:8787/?token={tok}")).is_none());
        assert!(parse_link("http://100.64.0.1:8787/?token=short").is_none());
        assert!(parse_link("http://100.64.0.1:8787/").is_none());
    }

    #[test]
    fn download_refuses_redirects_and_verifies_sha256() {
        let dir = std::env::temp_dir().join(format!("tailclip-hub-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let node = Node::open_in(dir.clone(), tailclip_core::GroupKey::generate(), "A".into());

        // Trap listener must receive zero connections when hub returns 302.
        let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let trap_addr = trap.local_addr().unwrap();
        trap.set_nonblocking(true).unwrap();

        let hub_srv = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hub_base = format!("http://{}", hub_srv.local_addr().unwrap());
        let good_bytes = b"verified payload";
        let good_sha = tailclip_core::sha256_hex(good_bytes);
        std::thread::spawn(move || {
            for (idx, s) in hub_srv.incoming().flatten().take(3).enumerate() {
                let mut r = BufReader::new(s);
                let mut line = String::new();
                while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let resp = match idx {
                    0 => format!("HTTP/1.1 302 Found\r\nLocation: http://{trap_addr}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes(),
                    1 => [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", good_bytes.len()).as_bytes(), good_bytes].concat(),
                    _ => b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\ncorrupt".to_vec(),
                };
                let _ = r.get_mut().write_all(&resp);
            }
        });

        let hub = Hub::new(hub_base, "0123456789abcdef".into(), "PC".into(), node);
        let item = |id: &str| Item {
            id: id.into(),
            kind: "file".into(),
            text: None,
            filename: Some("a.bin".into()),
            mime: None,
            sha256: good_sha.clone(),
            size: None,
            device: "Mac".into(),
        };
        let p1 = dir.join("redir.part");
        assert!(!hub.download(&item("f1"), &p1).unwrap());
        assert!(!p1.exists());
        assert!(trap.accept().is_err(), "redirect target must never be contacted");

        let p2 = dir.join("ok.part");
        assert!(hub.download(&item("f2"), &p2).unwrap());
        assert_eq!(std::fs::read(&p2).unwrap(), good_bytes);

        let p3 = dir.join("bad.part");
        assert!(!hub.download(&item("f3"), &p3).unwrap());
        assert!(!p3.exists(), "corrupt download must be deleted");

        let _ = std::fs::remove_dir_all(dir);
    }
}
