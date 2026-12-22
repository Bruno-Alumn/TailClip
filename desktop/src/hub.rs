//! Talks to a 0.x TailClip hub so this computer keeps syncing with devices that haven't
//! moved to peer-to-peer yet. Goes away with the hub.

use serde::Deserialize;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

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

impl Hub {
    pub fn new(base: String, token: String, device: String) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .build()
            .into();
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
                let res = me.get(&path).config().timeout_global(None).timeout_recv_body(Some(Duration::from_secs(70))).build().call();
                if let Ok(mut r) = res {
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
        let Ok(data) = std::fs::read(path) else { return };
        let _ = self
            .agent
            .post(format!("{}/api/clip", self.base))
            .header("X-TailClip-Token", &self.token)
            .header("X-TailClip-Device", &self.device)
            .header("X-TailClip-Platform", crate::PLATFORM)
            .header("X-TailClip-Filename", urlencode(name))
            .header("X-TailClip-Kind", kind)
            .content_type(mime)
            .send(&data[..]);
    }

    pub fn download(&self, item: &Item, to: &Path) -> Option<PathBuf> {
        let mut r = self.get(&format!("/api/files/{}", item.id)).call().ok()?;
        if !r.status().is_success() {
            return None;
        }
        let data = r.body_mut().with_config().limit(200 * 1024 * 1024).read_to_vec().ok()?;
        std::fs::write(to, data).ok()?;
        Some(to.to_path_buf())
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
