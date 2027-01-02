//! Release updates. The hub asks GitHub for the latest release every few hours and tells
//! the web app when a newer one exists. Installing is a separate step the user starts:
//! the hub downloads its binary for this platform, checks it against the release's
//! SHA256SUMS, makes sure it runs, swaps it in (keeping the old one as `<binary>.prev`)
//! and restarts into it. Agents then update themselves from the new hub.
//!
//! Environment:
//!   TAILCLIP_UPDATE_CHECK=0    no automatic checks (the "Check now" button still works)
//!   TAILCLIP_AUTO_UPDATE=1     install new releases without asking
//!   TAILCLIP_UPDATE_URL=...    release API URL (for testing against a local server)

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "Bruno-Alumn/TailClip";
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_BINARY_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Default)]
pub struct Status {
    pub current: String,
    pub latest: Option<String>,
    pub available: bool,
    pub notes: Option<String>,
    pub url: Option<String>,
    pub published_at: Option<String>,
    pub checked_at: Option<i64>,
    /// idle | checking | installing | restarting | error
    pub state: String,
    pub error: Option<String>,
    /// A build for this platform is attached to the release and the binary can be replaced.
    pub can_install: bool,
    pub auto_check: bool,
    #[serde(skip)]
    asset_url: Option<String>,
    #[serde(skip)]
    sums_url: Option<String>,
}

pub struct Updater {
    status: Mutex<Status>,
    busy: AtomicBool,
}

pub fn asset_name() -> String {
    let os = match env::consts::OS {
        "macos" => "macos",
        other => other,
    };
    format!("tailclip-rs-{}-{}", env::consts::ARCH, os)
}

fn api_url() -> String {
    env::var("TAILCLIP_UPDATE_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("https://api.github.com/repos/{REPO}/releases/latest"))
}

pub fn auto_check_enabled() -> bool {
    env::var("TAILCLIP_UPDATE_CHECK").map(|v| v != "0").unwrap_or(true)
}

pub fn auto_install_enabled() -> bool {
    env::var("TAILCLIP_AUTO_UPDATE").map(|v| v == "1").unwrap_or(false)
}

/// Parses "1.2.3", "v1.2.3" or "1.2.3-rc1" into a comparable triple. Pre-releases are
/// rejected so they are never offered as updates.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    if v.contains('-') {
        return None;
    }
    let mut parts = v.split('.').map(|p| p.parse::<u64>().ok());
    let out = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// Finds `name`'s checksum in a SHA256SUMS file (`<hex>  <name>` or `<hex> *<name>`).
pub fn sum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        let hash = it.next()?;
        let file = it.next()?.trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let ua = format!("TailClip/{VERSION}");
    // Nor by way of a redirect. Plain only from a server of one's own, for testing.
    let schemes = if api_url().starts_with("http://") { "=https,http" } else { "=https" };
    let out = Command::new("curl")
        .args(["-fsSL", "--proto", schemes, "-A", &ua])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run curl: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { "download failed".into() } else { err })
    }
}

fn current_exe() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let exe = fs::canonicalize(&exe).unwrap_or(exe);
    // A binary replaced while running shows up as "path (deleted)" on Linux.
    let s = exe.to_string_lossy();
    Ok(PathBuf::from(s.trim_end_matches(" (deleted)")))
}

fn dir_writable(dir: &Path) -> bool {
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

impl Updater {
    pub fn new() -> Self {
        Self {
            status: Mutex::new(Status {
                current: VERSION.into(),
                state: "idle".into(),
                auto_check: auto_check_enabled(),
                ..Default::default()
            }),
            busy: AtomicBool::new(false),
        }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn set(&self, f: impl FnOnce(&mut Status)) -> Status {
        let mut g = self.status.lock().unwrap();
        f(&mut g);
        g.clone()
    }

    /// Asks GitHub for the latest release. Blocking; call from `spawn_blocking`.
    /// `notify` is called with each status change so open web apps can show it.
    pub fn check(&self, notify: &dyn Fn(&Status)) -> Status {
        if self.busy.swap(true, Ordering::SeqCst) {
            return self.status();
        }
        notify(&self.set(|s| s.state = "checking".into()));
        let result = self.fetch_latest();
        self.busy.store(false, Ordering::SeqCst);
        let st = self.set(|s| {
            s.checked_at = Some(chrono::Utc::now().timestamp());
            match result {
                Ok(rel) => {
                    // A failed install stays on screen until a newer release replaces it.
                    let keep_install_error = s.error.as_deref().is_some_and(|e| e.starts_with("Update failed"))
                        && s.latest.as_deref() == Some(rel.version.as_str());
                    s.available = is_newer(&rel.version, VERSION);
                    s.latest = Some(rel.version);
                    s.notes = rel.notes;
                    s.url = rel.url;
                    s.published_at = rel.published_at;
                    s.can_install = rel.asset_url.is_some()
                        && rel.sums_url.is_some()
                        && current_exe()
                            .ok()
                            .and_then(|p| p.parent().map(dir_writable))
                            .unwrap_or(false);
                    s.asset_url = rel.asset_url;
                    s.sums_url = rel.sums_url;
                    if keep_install_error {
                        s.state = "error".into();
                    } else {
                        s.state = "idle".into();
                        s.error = None;
                    }
                }
                Err(e) => {
                    s.state = "error".into();
                    s.error = Some(format!("Couldn't check for updates: {e}"));
                }
            }
        });
        notify(&st);
        st
    }

    fn fetch_latest(&self) -> Result<Release, String> {
        let raw = curl(&[
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            &api_url(),
        ])?;
        let v: Value = serde_json::from_slice(&raw).map_err(|_| "unexpected reply from GitHub")?;
        Release::from_json(&v).ok_or_else(|| "the latest release has no version tag".into())
    }

    /// Downloads, verifies and swaps in the new binary, then returns the path to exec.
    /// Blocking; call from `spawn_blocking`.
    pub fn install(&self, notify: &dyn Fn(&Status)) -> Result<PathBuf, String> {
        // A scheduled check may be running; wait for it rather than dropping the request.
        let mut waited = Duration::ZERO;
        while self.busy.swap(true, Ordering::SeqCst) {
            if self.status().state == "installing" {
                return Err("Another update is already running.".into());
            }
            if waited >= Duration::from_secs(30) {
                let msg = "Update failed: another update is still running.".to_string();
                notify(&self.set(|s| {
                    s.state = "error".into();
                    s.error = Some(msg.clone());
                }));
                return Err(msg);
            }
            std::thread::sleep(Duration::from_millis(200));
            waited += Duration::from_millis(200);
        }
        // Re-read status after acquiring `busy` so a concurrent check's newer release isn't lost,
        // and so two simultaneous install requests don't double-install over `.prev`.
        let st = self.status();
        if st.state == "restarting" {
            self.busy.store(false, Ordering::SeqCst);
            return Err("The update is already installed.".into());
        }
        if !st.available {
            self.busy.store(false, Ordering::SeqCst);
            return Err("No update to install.".into());
        }
        let (Some(asset_url), Some(sums_url), Some(latest)) =
            (st.asset_url.clone(), st.sums_url.clone(), st.latest.clone())
        else {
            self.busy.store(false, Ordering::SeqCst);
            return Err(format!("This release has no {} build.", asset_name()));
        };
        notify(&self.set(|s| {
            s.state = "installing".into();
            s.error = None;
        }));
        let result = install_binary(&asset_url, &sums_url, &latest);
        self.busy.store(false, Ordering::SeqCst);
        match result {
            Ok(path) => {
                notify(&self.set(|s| s.state = "restarting".into()));
                Ok(path)
            }
            Err(e) => {
                let msg = format!("Update failed: {e}");
                notify(&self.set(|s| {
                    s.state = "error".into();
                    s.error = Some(msg.clone());
                }));
                Err(msg)
            }
        }
    }
}

struct Release {
    version: String,
    notes: Option<String>,
    url: Option<String>,
    published_at: Option<String>,
    asset_url: Option<String>,
    sums_url: Option<String>,
}

impl Release {
    fn from_json(v: &Value) -> Option<Self> {
        let tag = v.get("tag_name")?.as_str()?;
        parse_version(tag)?;
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        let want = asset_name();
        let asset = |name: &str| {
            v.get("assets")?.as_array()?.iter().find_map(|a| {
                (a.get("name")?.as_str()? == name)
                    .then(|| a.get("browser_download_url")?.as_str().map(str::to_string))
                    .flatten()
            })
        };
        Some(Self {
            version: tag.trim_start_matches('v').to_string(),
            notes: s("body").map(|b| b.chars().take(4000).collect()),
            url: s("html_url"),
            published_at: s("published_at"),
            asset_url: asset(&want),
            sums_url: asset("SHA256SUMS"),
        })
    }
}

fn install_binary(asset_url: &str, sums_url: &str, version: &str) -> Result<PathBuf, String> {
    let exe = current_exe()?;
    let dir = exe.parent().ok_or("can't find the hub's folder")?;
    if !dir_writable(dir) {
        return Err(format!("{} isn't writable", dir.display()));
    }
    let sums = String::from_utf8_lossy(&curl(&["--max-time", "30", sums_url])?).into_owned();
    let want = sum_for(&sums, &asset_name()).ok_or("the release's SHA256SUMS doesn't list this build")?;

    let tmp = dir.join(".tailclip-rs.download");
    let _ = fs::remove_file(&tmp);
    let max = MAX_BINARY_BYTES.to_string();
    let tmp_s = tmp.to_string_lossy().into_owned();
    let dl = curl(&["--max-time", "600", "--max-filesize", &max, "-o", &tmp_s, asset_url]);
    if let Err(e) = dl {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let cleanup = |e: String| {
        let _ = fs::remove_file(&tmp);
        e
    };

    let mut hasher = Sha256::new();
    let mut f = fs::File::open(&tmp).map_err(|e| cleanup(e.to_string()))?;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| cleanup(e.to_string()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    if hex::encode(hasher.finalize()) != want {
        return Err(cleanup("the download doesn't match the release checksum".into()));
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).map_err(|e| cleanup(e.to_string()))?;

    // The new binary has to start and report the version it claims to be.
    let out = Command::new(&tmp)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| cleanup(format!("the new version won't start: {e}")))?;
    let reported = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || reported != format!("tailclip-rs {version}") {
        return Err(cleanup(format!("the new binary reported \"{reported}\"")));
    }

    let prev = exe.with_file_name(format!(
        "{}.prev",
        exe.file_name().and_then(|n| n.to_str()).unwrap_or("tailclip-rs")
    ));
    keep_previous(&exe, &prev).map_err(|e| cleanup(format!("couldn't keep the old version: {e}")))?;
    fs::rename(&tmp, &exe).map_err(|e| cleanup(format!("couldn't replace the hub: {e}")))?;
    Ok(exe)
}

/// Copies the hub to `prev` for `--rollback`: all of it, or `prev` stays as it was. A copy cut
/// short by a full disk would be what a rollback puts in the hub's place.
fn keep_previous(exe: &Path, prev: &Path) -> std::io::Result<()> {
    let part = prev.with_file_name(".tailclip-rs.prev");
    let done = fs::copy(exe, &part).and_then(|_| fs::rename(&part, prev));
    if done.is_err() {
        let _ = fs::remove_file(&part);
    }
    done
}

/// Replaces this process with the binary at `exe`, keeping its arguments. Systemd sees
/// the same process, so the service doesn't restart or lose its environment.
pub fn exec_into(exe: &Path) -> ! {
    use std::os::unix::process::CommandExt;
    let args: Vec<String> = env::args().skip(1).collect();
    let err = Command::new(exe).args(&args).exec();
    eprintln!("[TailClip-RS] Restart into {} failed: {err}", exe.display());
    // Exiting lets the service manager start the (already replaced) binary instead.
    std::process::exit(1);
}

/// `tailclip-rs --rollback`: puts back the version that was replaced by the last update.
pub fn rollback() -> Result<String, String> {
    let exe = current_exe()?;
    let prev = exe.with_file_name(format!(
        "{}.prev",
        exe.file_name().and_then(|n| n.to_str()).unwrap_or("tailclip-rs")
    ));
    if !prev.is_file() {
        return Err(format!("no previous version at {}", prev.display()));
    }
    fs::rename(&prev, &exe).map_err(|e| e.to_string())?;
    Ok(exe.display().to_string())
}

pub fn check_interval() -> Duration {
    CHECK_EVERY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("0.3.0-rc1", "0.2.0"), "pre-releases are never offered");
        assert!(!is_newer("garbage", "0.2.0"));
        assert!(parse_version("1.2").is_none());
        assert!(parse_version("1.2.3.4").is_none());
    }

    #[test]
    fn second_install_does_nothing_once_the_first_succeeded() {
        let u = Updater::new();
        u.set(|s| {
            s.available = true;
            s.latest = Some("9.9.9".into());
            // Nothing listens here; the test fails if anything is fetched at all.
            s.asset_url = Some("http://127.0.0.1:9/tailclip-rs".into());
            s.sums_url = Some("http://127.0.0.1:9/SHA256SUMS".into());
            s.state = "restarting".into();
        });
        let err = u
            .install(&|s| panic!("status changed to {}", s.state))
            .unwrap_err();
        assert_eq!(err, "The update is already installed.");
        assert_eq!(u.status().state, "restarting");
        assert!(!u.busy.load(Ordering::SeqCst), "the next check must not be blocked");
    }

    #[test]
    fn a_second_install_ends_at_once_while_the_first_is_running() {
        let u = Updater::new();
        u.set(|s| {
            s.available = true;
            s.state = "installing".into();
        });
        u.busy.store(true, Ordering::SeqCst);
        let begin = std::time::Instant::now();
        let err = u.install(&|s| panic!("status changed to {}", s.state)).unwrap_err();
        assert_eq!(err, "Another update is already running.");
        assert!(begin.elapsed() < Duration::from_secs(5));
        assert!(u.busy.load(Ordering::SeqCst), "the first one is still at it");
    }

    /// Reading /proc/self/mem fails after the copy has begun, as writing to a full disk does.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_that_breaks_off_leaves_the_previous_version_alone() {
        let dir = env::temp_dir().join(format!("tailclip-prev-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let (exe, prev) = (dir.join("tailclip-rs"), dir.join("tailclip-rs.prev"));
        fs::write(&exe, "running").unwrap();
        keep_previous(&exe, &prev).unwrap();
        assert!(keep_previous(Path::new("/proc/self/mem"), &prev).is_err());
        assert_eq!(fs::read(&prev).unwrap(), b"running");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "nothing half copied stays");
        fs::remove_file(&prev).unwrap();
        assert!(keep_previous(Path::new("/proc/self/mem"), &prev).is_err());
        assert!(!prev.exists(), "nothing for --rollback to take");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn checksum_lookup_matches_exact_names() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!(
            "{a}  tailclip-rs-x86_64-linux\n{b} *tailclip-rs-aarch64-linux\nshort  tailclip-rs-arm-linux\n"
        );
        assert_eq!(sum_for(&sums, "tailclip-rs-x86_64-linux"), Some(a));
        assert_eq!(sum_for(&sums, "tailclip-rs-aarch64-linux"), Some("b".repeat(64)));
        assert_eq!(sum_for(&sums, "tailclip-rs-arm-linux"), None);
        assert_eq!(sum_for(&sums, "tailclip-rs-x86_64"), None);
    }

    #[test]
    fn release_json_picks_this_platforms_asset() {
        let name = asset_name();
        let v = serde_json::json!({
            "tag_name": "v9.9.9",
            "body": "- Fixed things",
            "html_url": "https://example.invalid/r",
            "assets": [
                {"name": "other", "browser_download_url": "https://x/other"},
                {"name": name, "browser_download_url": "https://x/bin"},
                {"name": "SHA256SUMS", "browser_download_url": "https://x/sums"}
            ]
        });
        let r = Release::from_json(&v).unwrap();
        assert_eq!(r.version, "9.9.9");
        assert_eq!(r.asset_url.as_deref(), Some("https://x/bin"));
        assert_eq!(r.sums_url.as_deref(), Some("https://x/sums"));
        assert!(Release::from_json(&serde_json::json!({"tag_name": "nightly"})).is_none());
    }
}
