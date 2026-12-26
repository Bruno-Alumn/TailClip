//! Command-line flags: `--version`, `--install` (set the hub up as a user service from a
//! downloaded binary), `--rollback` and `--help`.

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{assets, update};

const HELP: &str = "\
tailclip-rs: the TailClip hub

Usage:
  tailclip-rs              run the hub (normally started by its systemd user service)
  tailclip-rs --install    install this binary, the `tailclip` CLI and the user service,
                           then start it (Linux)
  tailclip-rs --rollback   go back to the version the last update replaced
  tailclip-rs --version    print the version
";

/// Handles a command-line flag. Returns `None` to run the hub.
pub fn run(args: &[String]) -> Option<i32> {
    let flag = args.get(1)?.as_str();
    Some(match flag {
        "--version" | "-V" => {
            println!("tailclip-rs {}", update::VERSION);
            0
        }
        "--help" | "-h" => {
            print!("{HELP}");
            0
        }
        "--rollback" => match update::rollback() {
            Ok(path) => {
                println!("Restored the previous version at {path}.");
                println!("Restart the hub to use it: systemctl --user restart tailclip-hub");
                0
            }
            Err(e) => {
                eprintln!("tailclip-rs: {e}");
                1
            }
        },
        "--install" => match install() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("tailclip-rs: {e}");
                1
            }
        },
        other => {
            eprintln!("tailclip-rs: unknown option {other}\n\n{HELP}");
            2
        }
    })
}

fn home() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn write_executable(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("new");
    fs::write(&tmp, data).map_err(|e| format!("couldn't write {}: {e}", tmp.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| format!("couldn't write {}: {e}", path.display()))
}

fn on_path(bin: &str) -> bool {
    env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .any(|d| Path::new(d).join(bin).is_file())
}

fn install() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("--install sets up a systemd user service, so it only works on Linux".into());
    }
    let bin_dir = home().join(".local/bin");
    let unit_dir = home().join(".config/systemd/user");
    fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(&unit_dir).map_err(|e| e.to_string())?;

    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let target = bin_dir.join("tailclip-rs");
    if fs::canonicalize(&exe).ok() != fs::canonicalize(&target).ok() {
        let data = fs::read(&exe).map_err(|e| e.to_string())?;
        write_executable(&target, &data)?;
    }
    write_executable(&bin_dir.join("tailclip"), &assets::get("cli/tailclip").unwrap_or_default())?;
    fs::write(
        unit_dir.join("tailclip-hub.service"),
        assets::get("deploy/tailclip-hub.service").unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;

    for args in [
        &["--user", "daemon-reload"][..],
        &["--user", "enable", "tailclip-hub.service"],
        &["--user", "restart", "tailclip-hub.service"],
    ] {
        let ok = Command::new("systemctl").args(args).status().map(|s| s.success()).unwrap_or(false);
        if !ok {
            return Err(format!("`systemctl {}` failed", args.join(" ")));
        }
    }

    println!("TailClip {} is installed and running.", update::VERSION);
    println!("  Hub:      {}", target.display());
    println!("  CLI:      {}", bin_dir.join("tailclip").display());
    println!("  Service:  systemctl --user status tailclip-hub");
    if !on_path("tailscale") {
        println!("Note: tailscale isn't on your PATH, so the hub only listens on 127.0.0.1.");
    }
    if !on_path("wl-paste") {
        println!("Note: wl-paste isn't on your PATH. Install wl-clipboard to sync this machine's clipboard.");
    }
    println!("Next: run `tailclip pair` for the commands that connect your other devices.");
    Ok(())
}

/// Keeps the `tailclip` CLI next to the hub binary in step with it after an update.
/// Only rewrites a file that is already TailClip's CLI.
pub fn sync_cli_beside_binary() {
    if env::var("TAILCLIP_WEB_ROOT").map(|v| !v.is_empty()).unwrap_or(false) {
        return;
    }
    let Some(dir) = env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) else {
        return;
    };
    let cli = dir.join("tailclip");
    let Ok(existing) = fs::read(&cli) else {
        return;
    };
    let Some(embedded) = assets::get("cli/tailclip") else {
        return;
    };
    let is_ours = String::from_utf8_lossy(&existing).contains("TailClip CLI");
    if is_ours && existing != embedded.as_ref() {
        if let Err(e) = write_executable(&cli, &embedded) {
            eprintln!("[TailClip-RS] Couldn't update the CLI: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_starts_the_hub_in_a_home_with_a_space() {
        let home = env::temp_dir().join(format!("tailclip unit {}", uuid::Uuid::new_v4()));
        let bin = home.join(".local/bin");
        fs::create_dir_all(&bin).unwrap();
        write_executable(&bin.join("tailclip-rs"), b"#!/bin/sh\necho started\n").unwrap();
        write_executable(&bin.join("tailscale"), b"#!/bin/sh\necho 100.64.0.1\n").unwrap();

        let unit = String::from_utf8(assets::get("deploy/tailclip-hub.service").unwrap().into_owned()).unwrap();
        let line = unit.lines().find_map(|l| l.strip_prefix("ExecStart=/bin/sh -c '")).unwrap();
        let script = line.trim_end_matches('\'').replace("%h", &home.to_string_lossy());
        let path = format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default());
        let out = Command::new("/bin/sh").args(["-c", &script]).env("PATH", path).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "started\n", "{}", String::from_utf8_lossy(&out.stderr));
        let _ = fs::remove_dir_all(home);
    }
}
