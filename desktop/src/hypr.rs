//! Hyprland: Wayland doesn't let an app position its own windows, but Hyprland's IPC
//! socket does. Used to float TailClip's panel and put it under the tray icon, like a
//! menu bar extra on a Mac. Other compositors place the panel themselves.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

fn socket() -> Option<PathBuf> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let rt = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let p = PathBuf::from(rt).join("hypr").join(sig).join(".socket.sock");
    p.exists().then_some(p)
}

fn ask(cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(socket()?).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(cmd.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

pub fn available() -> bool {
    socket().is_some()
}

/// Floats this process's window titled `title` and moves it under the pointer,
/// below the top bar (or above a bottom one).
pub fn place_under_pointer(title: &str) {
    // The window maps a moment after Slint shows it.
    let mut found = None;
    for _ in 0..40 {
        let clients: serde_json::Value = ask("j/clients").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        found = clients.as_array().and_then(|a| {
            a.iter().find(|c| c["pid"].as_i64() == Some(std::process::id() as i64) && c["title"].as_str() == Some(title)).map(|c| {
                (c["address"].as_str().unwrap_or("").to_string(), c["size"][0].as_i64().unwrap_or(340), c["size"][1].as_i64().unwrap_or(300))
            })
        });
        if found.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let Some((addr, w, h)) = found else { return };

    let (cx, cy) = ask("cursorpos")
        .and_then(|s| {
            let mut it = s.split(',').map(|v| v.trim().parse::<i64>().ok());
            Some((it.next()??, it.next()??))
        })
        .unwrap_or((0, 0));
    let monitors: serde_json::Value = ask("j/monitors").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    // The size as it is seen: `width` and `height` are those of the panel before it is turned.
    let seen = |m: &serde_json::Value| {
        let s = m["scale"].as_f64().unwrap_or(1.0);
        let size = ((m["width"].as_f64().unwrap_or(1920.0) / s) as i64, (m["height"].as_f64().unwrap_or(1080.0) / s) as i64);
        if m["transform"].as_i64().unwrap_or(0) % 2 == 1 { (size.1, size.0) } else { size }
    };
    let m = monitors
        .as_array()
        .and_then(|a| {
            a.iter().find(|m| {
                let (x, y) = (m["x"].as_i64().unwrap_or(0), m["y"].as_i64().unwrap_or(0));
                let (mw, mh) = seen(m);
                cx >= x && cx < x + mw && cy >= y && cy < y + mh
            })
        })
        .cloned()
        .unwrap_or_default();
    let (mx, my) = (m["x"].as_i64().unwrap_or(0), m["y"].as_i64().unwrap_or(0));
    let (mw, mh) = seen(&m);
    let reserved = |i: usize| m["reserved"][i].as_i64().unwrap_or(0);
    let gap = 6;
    let x = (cx - w / 2).clamp(mx + gap, (mx + mw - w - gap).max(mx + gap));
    let y = if cy - my < mh / 2 { my + reserved(1).max(gap) + gap } else { my + mh - reserved(3) - h - gap * 2 };

    // Newer Hyprland builds take Lua dispatchers; older ones the classic syntax.
    let lua = ask(&format!("dispatch hl.dsp.window.float({{action = \"enable\", window = \"address:{addr}\"}})"));
    if lua.as_deref().map(str::trim) == Some("ok") {
        ask(&format!("dispatch hl.dsp.window.move({{x = {x}, y = {y}, window = \"address:{addr}\"}})"));
    } else {
        ask(&format!("dispatch setfloating address:{addr}"));
        ask(&format!("dispatch movewindowpixel exact {x} {y},address:{addr}"));
    }
}
