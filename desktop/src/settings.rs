//! App settings (not the group key, which tailclip-core keeps in its own folder).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Settings {
    #[serde(default)]
    pub name: Option<String>,
    /// What Tailscale called this computer when it was last asked. It goes by that while it has no
    /// name of its own.
    #[serde(default)]
    pub tailscale_name: Option<String>,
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
    /// Which of `clip::SHORTCUTS` opens the panel from any app; 0 is none. On Linux 1 is the
    /// keys that the desktop keeps for TailClip.
    #[serde(default)]
    pub shortcut: usize,
    /// Apps whose copies stay on this computer. Windows only: Linux doesn't tell who copied.
    #[serde(default)]
    pub silent_apps: Vec<Source>,
    /// Paste the clip that was chosen in the panel into the app those keys were pressed in.
    #[serde(default)]
    pub paste: bool,
    /// The update last installed that way, whether or not it worked: a failed one isn't tried
    /// again, since the installer then opens this version again.
    #[serde(default)]
    pub auto_tried: Option<String>,
}

/// An app that something was copied in.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Source {
    /// The name of its program, in lower case. Where that is can change with an update.
    pub id: String,
    pub name: String,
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

/// Where this user's downloads go: another folder than Downloads if they moved it, or if Linux
/// named it in their language.
#[cfg(windows)]
fn users_downloads() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{System::Com::CoTaskMemFree, UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath}};
    let mut path = std::ptr::null_mut();
    // SAFETY: Windows makes the string, which ends with a zero and is freed here in any case.
    unsafe {
        let found = SHGetKnownFolderPath(&FOLDERID_Downloads, 0, std::ptr::null_mut(), &mut path) == 0 && !path.is_null();
        let dir = found.then(|| {
            let len = (0..).take_while(|&i| *path.add(i) != 0).count();
            std::ffi::OsString::from_wide(std::slice::from_raw_parts(path, len)).into()
        });
        CoTaskMemFree(path.cast());
        dir
    }
}

#[cfg(not(windows))]
fn users_downloads() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").ok()?);
    let config = std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| home.join(".config"));
    downloads_in(&std::fs::read_to_string(config.join("user-dirs.dirs")).ok()?, &home)
}

/// What xdg-user-dirs has in its file: `XDG_DOWNLOAD_DIR="$HOME/Téléchargements"`.
#[cfg(not(windows))]
fn downloads_in(user_dirs: &str, home: &std::path::Path) -> Option<PathBuf> {
    let value = user_dirs.lines().rev().find_map(|l| l.trim().strip_prefix("XDG_DOWNLOAD_DIR="))?;
    let value = value.trim().trim_matches('"').replace('\\', "");
    let dir = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(value),
    };
    // The home folder itself stands for none.
    (dir.is_absolute() && dir != home).then_some(dir)
}

pub fn downloads_dir() -> PathBuf {
    let home = || PathBuf::from(std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_else(|_| ".".into()));
    // The drive it is on may not be there.
    if let Some(d) = users_downloads().map(|d| d.join("TailClip")).filter(|d| std::fs::create_dir_all(d).is_ok()) {
        return d;
    }
    let d = home().join("Downloads").join("TailClip");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// That folder as it is called on this computer, like "Downloads/TailClip".
pub fn downloads_name() -> String {
    let dir = downloads_dir();
    let name = dir.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("Downloads");
    format!("{name}/TailClip")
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

    /// Also returns where the old file is, if there was one that couldn't be read.
    pub fn load() -> (Self, Option<PathBuf>) {
        Self::load_from(&Self::file())
    }

    fn load_from(file: &std::path::Path) -> (Self, Option<PathBuf>) {
        let new = Settings { sync_files: true, ..Default::default() };
        let Some(read) = tailclip_core::read_saved(file) else { return (new, None) };
        // Windows tools (PowerShell's Set-Content) often start UTF-8 with a byte-order mark.
        match read.ok().and_then(|b| serde_json::from_slice(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b)).ok()) {
            Some(settings) => (settings, None),
            None => (new, Some(tailclip_core::keep_unreadable(file))),
        }
    }

    /// The old file can hold the token of a hub that this computer has left.
    pub fn forget_unreadable() {
        let _ = std::fs::remove_file(tailclip_core::unreadable(&Self::file()));
    }

    pub fn save(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            // Can hold the hub's token, so not for other users to read.
            let _ = tailclip_core::save_over(&Self::file(), &b);
        }
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn settings_that_cannot_be_read_are_kept() {
        let dir = std::env::temp_dir().join(format!("tailclip-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("app.json");
        assert!(Settings::load_from(&file).1.is_none(), "a first start");
        std::fs::write(&file, b"\xEF\xBB\xBF{\"paused\": true}").unwrap();
        let (settings, unreadable) = Settings::load_from(&file);
        assert!(settings.paused && unreadable.is_none());
        std::fs::write(&file, "{\"paused\": true,}").unwrap();
        let (settings, unreadable) = Settings::load_from(&file);
        assert!(settings.sync_files);
        assert_eq!(std::fs::read_to_string(unreadable.unwrap()).unwrap(), "{\"paused\": true,}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn downloads_are_where_the_desktop_says() {
        let home = std::path::Path::new("/home/me");
        let dir = |s: &str| downloads_in(s, home);
        assert_eq!(dir("# made by xdg-user-dirs-update\nXDG_DESKTOP_DIR=\"$HOME/Bureau\"\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n"), Some("/home/me/Téléchargements".into()));
        assert_eq!(dir("XDG_DOWNLOAD_DIR=\"/data/in\""), Some("/data/in".into()));
        for none in ["", "XDG_DOWNLOAD_DIR=\"$HOME/\"", "XDG_DOWNLOAD_DIR=\"$HOME\"", "XDG_DOWNLOAD_DIR=\"in\"", "#XDG_DOWNLOAD_DIR=\"$HOME/x\""] {
            assert_eq!(dir(none), None, "{none}");
        }
    }
}
