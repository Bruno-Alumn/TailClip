//! Files the hub serves (web app, icons, device agents, installers, CLI), compiled into
//! the binary so one file is the whole hub and an update replaces all of it at once.
//!
//! Set `TAILCLIP_WEB_ROOT` to a checkout of the repository to serve these files from disk
//! instead, which lets you edit the web app or an agent without rebuilding.

use std::borrow::Cow;
use std::env;
use std::path::PathBuf;
use std::sync::OnceLock;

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
