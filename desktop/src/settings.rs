//! App settings (not the group key, which tailclip-core keeps in its own folder).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Settings {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default = "yes")]
    pub sync_files: bool,
    #[serde(default)]
    pub hub_url: Option<String>,
    #[serde(default)]
    pub hub_token: Option<String>,
    #[serde(default)]
    pub login_offered: bool,
    /// Install updates without being asked, while nobody uses the computer.
    #[serde(default)]
    pub auto_update: bool,
    /// Which of `clip::SHORTCUTS` opens the panel from any app; 0 is none. Windows only: on
    /// Linux the desktop runs `tailclip-app --panel` for the keys it is told.
    #[serde(default)]
    pub shortcut: usize,
    /// The update last installed that way, whether or not it worked: a failed one isn't tried
    /// again, since the installer then opens this version again.
    #[serde(default)]
    pub auto_tried: Option<String>,
}

fn yes() -> bool {
    true
}

pub fn app_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| ".".into())
    } else {
        std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".config"))
    };
    let d = if cfg!(windows) { base.join("TailClip") } else { base.join("tailclip") };
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Images and files received or copied here, so peers can fetch them.
pub fn blob_dir() -> PathBuf {
    let d = if cfg!(windows) {
        std::env::var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|_| app_dir()).join("TailClip").join("blobs")
    } else {
        std::env::var("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".cache"))
            .join("tailclip")
            .join("blobs")
    };
    let _ = std::fs::create_dir_all(&d);
    // Copies of what's on the clipboard are nobody else's business on a shared computer.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700));
    }
    d
}

pub fn downloads_dir() -> PathBuf {
    let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_else(|_| ".".into());
    let d = PathBuf::from(home).join("Downloads").join("TailClip");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// How many bytes are left for TailClip's files, if the system says.
#[cfg(windows)]
pub fn free_space() -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let dir: Vec<u16> = blob_dir().as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(dir.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(target_os = "linux")]
pub fn free_space() -> Option<u64> {
    rustix::fs::statvfs(blob_dir()).ok().map(|s| s.f_bavail * s.f_frsize)
}

/// The app is only built here to check the code.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn free_space() -> Option<u64> {
    None
}

/// A path in Downloads/TailClip that doesn't overwrite a different file of the same name.
pub fn unique_download(name: &str, sha: &str) -> (PathBuf, bool) {
    let dir = downloads_dir();
    // Another device chose the name; it must not lead out of this folder.
    let name = &tailclip_core::safe_file_name(name);
    let p = std::path::Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file").to_string();
    let ext = p.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    for n in 1..1000 {
        let file = if n == 1 { name.to_string() } else { format!("{stem} ({n}){ext}") };
        let cand = dir.join(file);
        if !cand.exists() {
            return (cand, false);
        }
        if tailclip_core::sha256_file(&cand).is_ok_and(|(s, _)| s == sha) {
            return (cand, true);
        }
    }
    (dir.join(format!("{}-{name}", chrono::Utc::now().timestamp_millis())), false)
}

impl Settings {
    fn file() -> PathBuf {
        app_dir().join("app.json")
    }

    pub fn load() -> Self {
        std::fs::read(Self::file())
            .ok()
            // Windows tools (PowerShell's Set-Content) often start UTF-8 with a byte-order mark.
            .map(|b| b.strip_prefix(b"\xEF\xBB\xBF").map(<[u8]>::to_vec).unwrap_or(b))
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Settings { sync_files: true, ..Default::default() })
    }

    pub fn save(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            // Can hold the hub's token, so not for other users to read.
            let _ = tailclip_core::private_write(&Self::file(), &b);
        }
    }
}
