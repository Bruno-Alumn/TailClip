//! Talks to a 0.x TailClip hub so this computer keeps syncing with devices that haven't
//! moved to peer-to-peer yet. Goes away with the hub.

use serde::Deserialize;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tailclip_core::Node;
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
}

/// Reads `http://100.x.y.z:8787/?token=abc`.
pub fn parse_link(link: &str) -> Option<(String, String)> {
    let link = link.trim();
    let (base, query) = link.split_once('?')?;
    if !base.starts_with("http") {
        return None;
    }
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
            .timeout_per_write(Some(Duration::from_secs(70)))
            // Straight to the hub, as for peers: a web proxy has no business seeing what was
            // copied, and a hub doesn't send anyone elsewhere.
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), InsideTailscale(DefaultResolver::default(), node));
        Self { base, token, device, agent, stopped: Arc::default() }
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
            .header("X-TailClip-Device", &self.device)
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

    pub fn send_text(&self, text: &str) {
        let body = serde_json::json!({ "text": text, "device": self.device, "platform": crate::PLATFORM });
        let _ = self
            .agent
            .post(format!("{}/api/clip", self.base))
            .header("X-TailClip-Token", &self.token)
            .header("X-TailClip-Device", &self.device)
            .header("X-TailClip-Platform", crate::PLATFORM)
            .send_json(body);
    }

    pub fn send_file(&self, path: &Path, name: &str, mime: &str, kind: &str) {
        // Sent piece by piece: a file can be 150 MB.
        let Ok(file) = std::fs::File::open(path) else { return };
        let _ = self
            .agent
            .post(format!("{}/api/clip", self.base))
            .header("X-TailClip-Token", &self.token)
            .header("X-TailClip-Device", &self.device)
            .header("X-TailClip-Platform", crate::PLATFORM)
            .header("X-TailClip-Filename", urlencode(name))
            .header("X-TailClip-Kind", kind)
            .content_type(mime)
            .send(file);
    }

    /// Fetches an image or file. Returns whether all of it is there.
    pub fn download(&self, item: &Item, to: &Path) -> bool {
        // Under another name until it is complete and what the hub said it would be.
        let part = to.with_file_name(format!("{}.part", tailclip_core::safe_file_name(&item.id)));
        let ok = self.download_to(item, &part).is_some() && std::fs::rename(&part, to).is_ok();
        if !ok {
            let _ = std::fs::remove_file(part);
        }
        ok
    }

    fn download_to(&self, item: &Item, part: &Path) -> Option<()> {
        let mut r = self.get(&format!("/api/files/{}", item.id)).call().ok()?;
        if !r.status().is_success() {
            return None;
        }
        let mut body = r.body_mut().with_config().limit(200 * 1024 * 1024).reader();
        std::io::copy(&mut body, &mut std::fs::File::create(part).ok()?).ok()?;
        (tailclip_core::sha256_file(part).ok()?.0 == item.sha256).then_some(())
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
