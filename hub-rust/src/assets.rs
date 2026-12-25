//! Files the hub serves (web app, icons, device agents, installers, CLI), compiled into
//! the binary so one file is the whole hub and an update replaces all of it at once.
//!
//! Set `TAILCLIP_WEB_ROOT` to a checkout of the repository to serve these files from disk
//! instead, which lets you edit the web app or an agent without rebuilding.

use std::borrow::Cow;
use std::env;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use bytes::Bytes;
use flate2::{write::GzEncoder, Compression};
use sha2::{Digest, Sha256};

macro_rules! embed {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_bytes!(concat!("../../", $path)) as &[u8])),*]
    };
}

static FILES: &[(&str, &[u8])] = embed!(
    "web/index.html",
    "web/manifest.json",
    "web/icons/favicon.ico",
    "web/icons/favicon-32.png",
    "web/icons/apple-touch-icon.png",
    "web/icons/icon-192.png",
    "web/icons/icon-512.png",
    "web/icons/icon-maskable-512.png",
    "clients/install_macos.sh",
    "clients/macos_agent.py",
    "clients/install_windows.ps1",
    "clients/windows_agent.ps1",
    "clients/android_termux.sh",
    "cli/tailclip",
    "deploy/tailclip-hub.service",
);

fn dev_root() -> Option<PathBuf> {
    env::var("TAILCLIP_WEB_ROOT")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Returns a served file by its path in the repository, e.g. `web/index.html`.
pub fn get(path: &str) -> Option<Cow<'static, [u8]>> {
    let embedded = FILES.iter().find(|(p, _)| *p == path).map(|(_, d)| *d)?;
    if let Some(root) = dev_root() {
        if let Ok(data) = std::fs::read(root.join(path)) {
            return Some(Cow::Owned(data));
        }
    }
    Some(Cow::Borrowed(embedded))
}

/// A file of the web app, ready to be sent.
#[derive(Clone)]
pub struct Asset {
    pub data: Bytes,
    /// `data` packed, where that makes it smaller. Only gzip: on plain HTTP, which is how
    /// the hub is reached, browsers take nothing better.
    pub gzip: Option<Bytes>,
    /// Names this version of the file.
    pub etag: String,
}

impl Asset {
    fn new(path: &str, data: Bytes) -> Self {
        let packs = path.ends_with(".html") || path.ends_with(".json");
        Self {
            gzip: packs.then(|| gzip(&data, 9).into()),
            // Weak, as it stands for the file both packed and not.
            etag: format!("W/\"{}\"", &hex::encode(Sha256::digest(&data))[..16]),
            data,
        }
    }
}

pub fn gzip(data: &[u8], level: u32) -> Vec<u8> {
    let mut out = GzEncoder::new(Vec::new(), Compression::new(level));
    let _ = out.write_all(data);
    out.finish().unwrap_or_default()
}

/// Writes this hub's version into the page. A browser can show one it kept from before an
/// update, and that page can only tell by comparing.
fn with_version(path: &str, data: Bytes) -> Bytes {
    if path != "web/index.html" {
        return data;
    }
    String::from_utf8_lossy(&data).replacen("__HUB_VERSION__", crate::update::VERSION, 1).into()
}

/// Returns a file of the web app by its path in the repository. Packing and hashing the
/// ones in the binary happens once.
pub fn web(path: &str) -> Option<Asset> {
    static READY: Mutex<Vec<(String, Asset)>> = Mutex::new(Vec::new());
    match get(path)? {
        Cow::Owned(edited) => Some(Asset::new(path, with_version(path, edited.into()))),
        Cow::Borrowed(embedded) => {
            let mut ready = READY.lock().unwrap();
            if let Some((_, asset)) = ready.iter().find(|(p, _)| p == path) {
                return Some(asset.clone());
            }
            let asset = Asset::new(path, with_version(path, Bytes::from_static(embedded)));
            ready.push((path.to_string(), asset.clone()));
            Some(asset)
        }
    }
}

/// SHA-256 of each self-updating agent as this hub serves it. Agents compare this with
/// their own file and fetch the new copy when it differs.
pub fn agent_hashes() -> &'static serde_json::Value {
    static HASHES: OnceLock<serde_json::Value> = OnceLock::new();
    HASHES.get_or_init(|| {
        let sha = |p: &str| hex::encode(Sha256::digest(get(p).unwrap_or_default()));
        serde_json::json!({
            "macos": sha("clients/macos_agent.py"),
            "windows": sha("clients/windows_agent.ps1"),
        })
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_embedded_file_is_present() {
        for (path, data) in super::FILES {
            assert!(!data.is_empty(), "{path} is empty");
        }
        assert!(super::get("web/index.html").is_some());
        assert!(super::get("../secret").is_none());
    }
}
