//! Finds newer releases on GitHub and installs them when the user asks: on Windows with the
//! release's installer, on Linux with the system's package tool after its password dialog.
//! What was downloaded is checked against the release's SHA256SUMS first.

use crate::{PLATFORM, REPO, VERSION};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// A release newer than this one.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// The installer, or the release's page if it has none for this computer.
    pub url: String,
    /// The list of checksums, if `url` is an installer.
    sums: Option<String>,
}

#[derive(Debug)]
pub enum Failed {
    /// The user closed the password dialog. Windows doesn't ask for one.
    #[cfg_attr(windows, allow(dead_code))]
    Cancelled,
    /// Trying again may help; a browser wouldn't.
    Offline(String),
    Other(String),
}

impl Found {
    /// Whether this copy of TailClip can install it: not one that was built by hand or runs
    /// from somewhere else, since the installer would update another copy.
    pub fn installable(&self) -> bool {
        self.sums.is_some() && installed_copy()
    }

    fn file_name(&self) -> Option<&str> {
        self.url.rsplit('/').next().filter(|n| n.starts_with("TailClip-") && n.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c)))
    }
}

#[cfg(windows)]
fn installed_copy() -> bool {
    // The installer leaves its uninstaller next to the app.
    std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("unins000.exe"))).is_some_and(|u| u.exists())
}

#[cfg(not(windows))]
fn installed_copy() -> bool {
    let there = |p: &str| Path::new(p).exists();
    let me = std::fs::read_link("/proc/self/exe").unwrap_or_default();
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    me == Path::new(INSTALLED) && there(HELPER) && there(PKEXEC) && !there("/run/ostree-booted") && !usr_is_read_only(&mounts)
}

/// Systems made of images (Silverblue, MicroOS) have a package tool that can't be used while
/// they run.
#[cfg(not(windows))]
fn usr_is_read_only(mounts: &str) -> bool {
    let options = |at: &str| mounts.lines().rev().map(|l| l.split(' ').collect::<Vec<_>>()).find(|f| f.len() > 3 && f[1] == at).map(|f| f[3].split(',').any(|o| o == "ro"));
    options("/usr").or_else(|| options("/")).unwrap_or(false)
}

/// Downloads, checks and installs `found`. When it returns Ok, this process should end: the
/// new version is about to start. `ready` is called before the installer runs, and can wait for
/// a good moment, or put it off.
pub fn install(found: &Found, ready: impl Fn() -> bool) -> Result<(), Failed> {
    let file = download(found, &download_dir())?;
    if !ready() {
        return Err(Failed::Cancelled);
    }
    run_installer(&file)
}

/// Fetches the installer into `dir`, which is emptied first, and compares it with the release's
/// checksum.
fn download(found: &Found, dir: &Path) -> Result<PathBuf, Failed> {
    let (Some(name), Some(sums)) = (found.file_name(), &found.sums) else { return Err(Failed::Other("not an installer".into())) };
    let list = get_https(sums).map_err(Failed::Offline)?;
    let want = checksum(name, &String::from_utf8_lossy(&list))
        // Files are added to a release one after another, the list last.
        .ok_or_else(|| Failed::Offline(format!("{name} has no checksum yet")))?;
    // Whatever an earlier try left there.
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| Failed::Other(e.to_string()))?;
    let file = dir.join(name);
    curl(&["--connect-timeout", "15", "--speed-time", "30", "--speed-limit", "1000", "--max-filesize", "300000000", "-o", &file.to_string_lossy()], &found.url)
        .map_err(Failed::Offline)?;
    let got = tailclip_core::sha256_file(&file).map_err(|e| Failed::Other(e.to_string()))?.0;
    if got != want {
        let _ = std::fs::remove_dir_all(dir);
        return Err(Failed::Other(format!("{name} arrived damaged")));
    }
    Ok(file)
}

/// `name`'s SHA-256 in a SHA256SUMS file.
fn checksum(name: &str, list: &str) -> Option<String> {
    list.lines().find_map(|line| {
        let (sha, file) = line.trim().split_once(char::is_whitespace)?;
        (sha.len() == 64 && file.trim_start_matches([' ', '*']) == name).then(|| sha.to_ascii_lowercase())
    })
}

/// A folder only this user can write to.
fn download_dir() -> PathBuf {
    crate::settings::blob_dir().with_file_name("update")
}

/// The installer closes this app and opens the new one when it's done, or this one again if it
/// fails (packaging/windows/TailClip.iss). So whoever gets an answer here wasn't replaced.
#[cfg(windows)]
fn run_installer(file: &Path) -> Result<(), Failed> {
    let end = Command::new(file).args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]).stdin(Stdio::null()).status();
    Err(Failed::Other(match end {
        Ok(code) => format!("the installer ended with {code}"),
        Err(e) => format!("the installer didn't start: {e}"),
    }))
}

/// Where the Linux packages put the app, and what installs a package as root.
#[cfg(not(windows))]
const INSTALLED: &str = "/usr/bin/tailclip-app";
#[cfg(not(windows))]
const HELPER: &str = "/usr/lib/tailclip/install-update";
#[cfg(not(windows))]
const PKEXEC: &str = "/usr/bin/pkexec";

#[cfg(not(windows))]
fn run_installer(file: &Path) -> Result<(), Failed> {
    // Without its own way of asking for the password, which reads a terminal and can wait there
    // forever: a desktop without a password dialog gets the download instead.
    let out = Command::new(PKEXEC).arg("--disable-internal-agent").arg(HELPER).arg(file).stdin(Stdio::null()).output();
    let _ = std::fs::remove_dir_all(download_dir());
    let out = out.map_err(|e| Failed::Other(e.to_string()))?;
    // Package tools also report trouble that has nothing to do with this package. What counts
    // is whether this program's file has been replaced.
    let replaced = std::fs::read_link("/proc/self/exe").is_ok_and(|me| me.to_string_lossy().ends_with(" (deleted)")) && Path::new(INSTALLED).exists();
    if !replaced {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(match out.status.code() {
            Some(126) => Failed::Cancelled,
            code => Failed::Other(format!("the installer ended with {code:?}: {}", said.trim().lines().last().unwrap_or(""))),
        });
    }
    let me = std::process::id().to_string();
    let service = Command::new("systemctl").args(["--user", "show", "--property=MainPID", "--value", "tailclip.service"]).stdin(Stdio::null()).output();
    if service.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == me)
        && Command::new("systemctl").args(["--user", "--no-block", "restart", "tailclip.service"]).stdin(Stdio::null()).status().is_ok_and(|s| s.success())
    {
        // systemd ends this process; ending it here could come first and cancel the restart.
        std::thread::sleep(Duration::from_secs(10));
        return Ok(());
    }
    // Once this process is gone, or the new one would only ask it to show its window.
    let wait = r#"while kill -0 "$1" 2>/dev/null; do sleep 0.1; done; exec "$2" --background"#;
    let next = Command::new("/bin/sh").args(["-c", wait, "sh", &me, INSTALLED]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    next.map(|_| ()).map_err(|e| Failed::Other(e.to_string()))
}

/// GitHub's latest release, if it's newer than this one. The list of checksums names every
/// file in it, and unlike GitHub's API isn't limited to 60 answers an hour for a whole network.
pub fn latest() -> Result<Option<Found>, String> {
    let list = get_https(&format!("https://github.com/{REPO}/releases/latest/download/SHA256SUMS"))?;
    Ok(newer_release(&String::from_utf8_lossy(&list), VERSION, &installer_suffix()))
}

/// How long nobody has used the keyboard or mouse before an update installs itself.
const UNUSED: Duration = Duration::from_secs(300);
/// Until it is tried again after a download broke off.
const AGAIN: Duration = Duration::from_secs(3600);

/// Whether to install the update at `url` without being asked, if that is switched on: only
/// while nobody uses the computer, and each only once. `offline` is how long ago a download
/// of one last broke off.
pub fn may_start_alone(url: &str, tried: Option<&str>, offline: Option<Duration>, unused: Duration) -> bool {
    unused >= UNUSED && tried != Some(url) && offline.is_none_or(|t| t >= AGAIN)
}

/// Whether nobody is there to mind a restart.
pub fn is_unused() -> bool {
    unused_for() >= UNUSED
}

/// Whether updates can install themselves here. Linux asks for the password each time.
pub const ALONE: bool = cfg!(windows);

/// How long ago someone last used the keyboard or mouse.
#[cfg(windows)]
pub fn unused_for() -> Duration {
    use windows_sys::Win32::{System::SystemInformation::GetTickCount, UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO}};
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: Windows fills in the struct, whose size it is told.
    if unsafe { GetLastInputInfo(&mut last) } == 0 {
        return Duration::ZERO;
    }
    // Both count milliseconds in 32 bits and start over after 49 days.
    Duration::from_millis(unsafe { GetTickCount() }.wrapping_sub(last.dwTime).into())
}

#[cfg(not(windows))]
pub fn unused_for() -> Duration {
    Duration::ZERO
}

/// Whether to look for an update: 6 hours after the last answer, `answered` seconds ago, but
/// not within 5 minutes of the last try. At login the network is often not there yet.
pub fn check_due(answered: i64, tried: Option<Duration>) -> bool {
    // An answer from the future came while the clock was wrong.
    !(0..6 * 3600).contains(&answered) && tried.is_none_or(|t| t >= Duration::from_secs(300))
}

/// Fetches a page with curl, which comes with Windows 10 and later and with most Linux
/// systems, as the hub does. The app's own HTTP client has no encryption built in: between
/// devices, Tailscale does that.
fn get_https(url: &str) -> Result<Vec<u8>, String> {
    curl(&["--max-time", "15", "--max-filesize", "4000000"], url)
}

fn curl(options: &[&str], url: &str) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(if cfg!(windows) { r"C:\Windows\System32\curl.exe" } else { "curl" });
    cmd.args(["-fsSL", "--proto", "=https"]).args(options);
    cmd.args(["-A", &format!("TailClip-{PLATFORM}/{VERSION}")]).arg(url).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout)
}

/// The release whose checksums `list` holds, if it's newer than `current`, with the installer
/// whose name ends with `want`. The addresses are made here: only ever this project's.
fn newer_release(list: &str, current: &str, want: &str) -> Option<Found> {
    let parts = |s: &str| s.split('.').map(|x| x.parse::<u64>().ok()).collect::<Option<Vec<_>>>();
    // "TailClip-1.2.3-linux-amd64.deb", "TailClip-Setup-1.2.3-windows-x64.exe"
    let version = |name: &str| {
        let rest = name.strip_prefix("TailClip-")?;
        rest.strip_prefix("Setup-").unwrap_or(rest).split_once('-').map(|(v, _)| v.to_string()).filter(|v| parts(v).is_some())
    };
    let names = || list.lines().filter_map(|l| l.split_whitespace().nth(1)).map(|n| n.trim_start_matches('*'));
    let new = names().find_map(version)?;
    if parts(&new) <= parts(current) {
        return None;
    }
    let releases = format!("https://github.com/{REPO}/releases");
    let plain = |n: &&str| n.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c));
    Some(match names().filter(plain).find(|n| n.ends_with(want) && version(n).as_ref() == Some(&new)) {
        Some(name) => Found { url: format!("{releases}/download/v{new}/{name}"), sums: Some(format!("{releases}/download/v{new}/SHA256SUMS")) },
        // No installer of this kind in the release: send the user to the release page.
        None => Found { url: format!("{releases}/tag/v{new}"), sums: None },
    })
}

/// The end of the installer's file name for this computer, e.g. "windows-x64.exe",
/// "linux-amd64.deb", "linux-x86_64.rpm" or "linux-x86_64.pkg.tar.zst" (see packaging/).
fn installer_suffix() -> String {
    let arm = cfg!(target_arch = "aarch64");
    #[cfg(windows)]
    return if arm || on_arm() { "windows-arm64.exe" } else { "windows-x64.exe" }.into();
    #[cfg(not(windows))]
    linux_suffix(arm)
}

/// Whether the PC has an ARM processor, on which the x64 app runs too, but slower.
#[cfg(windows)]
fn on_arm() -> bool {
    use windows_sys::Win32::System::{SystemInformation::IMAGE_FILE_MACHINE_ARM64, Threading::{GetCurrentProcess, IsWow64Process2}};
    let (mut app, mut pc) = (0, 0);
    // SAFETY: Windows writes the two numbers it is given room for.
    (unsafe { IsWow64Process2(GetCurrentProcess(), &mut app, &mut pc) }) != 0 && pc == IMAGE_FILE_MACHINE_ARM64
}

#[cfg(not(windows))]
fn linux_suffix(arm: bool) -> String {
    let has = |p: &str| std::path::Path::new(p).exists();
    let cpu = if arm { "aarch64" } else { "x86_64" };
    if has("/usr/bin/pacman") {
        format!("linux-{cpu}.pkg.tar.zst")
    } else if has("/usr/bin/rpm") && !has("/etc/debian_version") {
        // Debian and Ubuntu can have the rpm tool installed too.
        format!("linux-{cpu}.rpm")
    } else {
        format!("linux-{}.deb", if arm { "arm64" } else { "amd64" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn an_arm_pc_is_told_from_one_that_isnt() {
        assert_eq!(on_arm(), std::env::var("PROCESSOR_ARCHITEW6432").or_else(|_| std::env::var("PROCESSOR_ARCHITECTURE")).unwrap() == "ARM64");
    }

    #[test]
    fn an_update_installs_itself_once_and_only_while_nobody_is_there() {
        let (long, short) = (Duration::from_secs(301), Duration::from_secs(299));
        assert!(may_start_alone("b", None, None, long));
        assert!(may_start_alone("b", Some("a"), None, long));
        assert!(!may_start_alone("b", None, None, short), "someone is using the computer");
        assert!(!may_start_alone("b", Some("b"), None, long), "it didn't work before");
        assert!(!may_start_alone("b", None, Some(long), long), "the download just broke off");
        assert!(may_start_alone("b", None, Some(Duration::from_secs(3600)), long));
    }

    #[test]
    fn a_newer_release_leads_to_this_systems_installer() {
        let at = |p: &str| Some(format!("https://github.com/{REPO}/releases/{p}"));
        let sha = "a".repeat(64);
        let list = |names: &[&str]| names.iter().map(|n| format!("{sha}  {n}\n")).collect::<String>();
        let all = list(&["TailClip-1.10.0-linux-amd64.deb", "tailclip-android.apk", "tailclip-rs-x86_64-linux", "TailClip-Setup-1.10.0-windows-x64.exe", "TailClip-1.10.0.dmg"]);
        let found = |list: &str, current, want| newer_release(list, current, want).map(|f| f.url);
        let x64 = newer_release(&all, "1.9.3", "windows-x64.exe").unwrap();
        assert_eq!(Some(x64.url), at("download/v1.10.0/TailClip-Setup-1.10.0-windows-x64.exe"));
        assert_eq!(x64.sums, at("download/v1.10.0/SHA256SUMS"));
        assert_eq!(found(&all, "1.9.3", "linux-amd64.deb"), at("download/v1.10.0/TailClip-1.10.0-linux-amd64.deb"));
        assert_eq!(found(&all, "1.9.3", "windows-arm64.exe"), at("tag/v1.10.0"));
        assert_eq!(found(&all, "1.10.0", "windows-x64.exe"), None);
        assert_eq!(found(&all, "2.0.0", "windows-x64.exe"), None);

        // Something else than the list, as from a network that wants a sign-in first.
        for other in ["", "Not Found", "<html><body>TailClip-9.0.0-windows-x64.exe</body></html>", &list(&["TailClip-x.y-windows-x64.exe"])] {
            assert_eq!(found(other, "1.0.0", "windows-x64.exe"), None, "{other}");
        }
        // A name that would lead anywhere else is never opened.
        for bad in ["TailClip-Setup-9.0.0-/../../../../x/windows-x64.exe", "TailClip-Setup-9.0.0-%2e%2e%2fwindows-x64.exe", "TailClip-Setup-9.0.0-\\windows-x64.exe"] {
            assert_eq!(found(&list(&[bad]), "1.0.0", "windows-x64.exe"), at("tag/v9.0.0"), "{bad}");
        }
    }

    #[test]
    fn a_failed_update_check_is_tried_again_soon() {
        let (hour, min) = (3600, |m: u64| Some(Duration::from_secs(m * 60)));
        assert!(check_due(1_800_000_000, None), "never answered");
        assert!(!check_due(1_800_000_000, min(4)));
        assert!(check_due(1_800_000_000, min(5)), "no network at login, for one");
        assert!(!check_due(5 * hour, None));
        assert!(!check_due(5 * hour, min(300)));
        assert!(check_due(6 * hour, min(360)));
        assert!(check_due(-hour, None), "answered while the clock was ahead");
    }

    /// Needs GitHub, so only CI asks for it: cargo test -- --ignored
    #[test]
    #[ignore]
    fn a_real_release_is_downloaded_and_checked() {
        let at = |name: &str| format!("https://github.com/{REPO}/releases/download/v0.6.0/{name}");
        let installer = format!("TailClip-{}0.6.0-{}", if cfg!(windows) { "Setup-" } else { "" }, installer_suffix());
        let dir = std::env::temp_dir().join(format!("tailclip-download-{}", std::process::id()));
        let file = download(&Found { url: at(&installer), sums: Some(at("SHA256SUMS")) }, &dir).expect("downloaded");
        assert_eq!(file.file_name().unwrap().to_str(), Some(installer.as_str()));
        assert!(std::fs::metadata(&file).unwrap().len() > 1_000_000);
        // The list doesn't name this one, and that one doesn't exist.
        assert!(matches!(download(&Found { url: at("TailClip-0.6.0-other.exe"), sums: Some(at("SHA256SUMS")) }, &dir), Err(Failed::Offline(_))));
        assert!(matches!(download(&Found { url: at(&installer), sums: Some(at("SHA256SUM")) }, &dir), Err(Failed::Offline(_))));
        let _ = std::fs::remove_dir_all(dir);

        // The newest release, as the app asks for it, seen from an older version.
        assert_eq!(latest().map(|_| ()), Ok(()));
        let list = get_https(&format!("https://github.com/{REPO}/releases/latest/download/SHA256SUMS")).expect("the list");
        let newest = newer_release(&String::from_utf8_lossy(&list), "0.6.0", &installer_suffix()).expect("a newer release");
        assert!(newest.url.ends_with(&installer_suffix()), "{newest:?}");
    }

    #[cfg(not(windows))]
    #[test]
    fn a_system_made_of_images_is_left_alone() {
        assert!(!usr_is_read_only("/dev/sda2 / ext4 rw,relatime 0 0\nproc /proc proc ro 0 0\n"));
        assert!(!usr_is_read_only("overlay / overlay ro 0 0\n/dev/sda3 /usr ext4 rw 0 0\n"));
        assert!(usr_is_read_only("/dev/sda2 / btrfs ro,relatime,subvol=/x 0 0\n/dev/sda2 /var btrfs rw 0 0\n"));
        assert!(usr_is_read_only("/dev/sda2 / ext4 rw,errors=remount-ro 0 0\n/dev/sda3 /usr erofs ro 0 0\n"));
        assert!(!usr_is_read_only("/dev/sda2 / ext4 rw,errors=remount-ro 0 0\n"));
        assert!(!usr_is_read_only(""));
    }

    #[test]
    fn only_a_checked_installer_is_installed() {
        let list = format!("{}  TailClip-1.0.0.deb.old\n{} *TailClip-1.0.0.deb\nshort  x\n", "a".repeat(64), "B".repeat(64));
        assert_eq!(checksum("TailClip-1.0.0.deb", &list), Some("b".repeat(64)));
        assert_eq!(checksum("TailClip-2.0.0.deb", &list), None);
        assert_eq!(checksum("x", &list), None);

        let at = |url: &str, sums: Option<&str>| Found { url: url.into(), sums: sums.map(str::to_string) };
        assert_eq!(at("https://github.com/x/TailClip-1.0.0.deb", None).file_name(), Some("TailClip-1.0.0.deb"));
        assert_eq!(at("https://github.com/x/latest", None).file_name(), None);
        assert_eq!(at("https://github.com/x/TailClip-%2e%2e.deb", None).file_name(), None);
        assert!(!at("https://github.com/x/latest", None).installable());
        // This test isn't an installed copy.
        assert!(!at("https://github.com/x/TailClip-1.0.0.deb", Some("https://github.com/x/SHA256SUMS")).installable());
    }
}
