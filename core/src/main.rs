//! tailclipd: a headless TailClip node, for testing the apps and scripts/protocol-check.sh.
//!
//!   tailclipd init            create a group key on the first device and print the invite
//!   tailclipd join <link>     join with an invite from another device
//!   tailclipd invite          print this device's invite link
//!   tailclipd invite-qr <svg> write the invite as a QR code image
//!   tailclipd run             run the node (finds peers, receives and serves clips)
//!   tailclipd send <text>     copy text "on this device" and push it to every peer
//!   tailclipd send-file <path>  the same with an image or file
//!   tailclipd send-files <path>...  the same with several files, or folders
//!   tailclipd status          show peers and the newest clip

use std::sync::Arc;
use std::time::Duration;
use tailclip_core::*;

fn saved_key() -> Option<GroupKey> {
    load_key().unwrap_or_else(|e| {
        eprintln!("tailclipd: can't read the group's key: {e}");
        std::process::exit(1)
    })
}

fn key_or_exit() -> GroupKey {
    saved_key().unwrap_or_else(|| {
        eprintln!("tailclipd: no group yet. Run `tailclipd init` on one device, or `tailclipd join <link>`.");
        std::process::exit(1)
    })
}

fn local(path: &str, body: Option<serde_json::Value>) -> serde_json::Value {
    let key = key_or_exit();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();
    let url = format!("http://127.0.0.1:{PORT}{path}");
    let res = match body {
        Some(b) => agent.post(&url).header("X-TailClip-Key", &key.request_token()).send_json(&b),
        None => agent.get(&url).header("X-TailClip-Key", &key.request_token()).call(),
    };
    match res {
        Ok(mut r) if r.status().is_success() => r.body_mut().read_json().unwrap_or_default(),
        Ok(r) => {
            eprintln!("tailclipd: the node answered {}", r.status());
            std::process::exit(1)
        }
        Err(_) => {
            eprintln!("tailclipd: the node isn't running here (start it with `tailclipd run`)");
            std::process::exit(1)
        }
    }
}

fn self_addr() -> String {
    tailnet().and_then(|t| t.self_ip).map(|ip| format!("{ip}:{PORT}")).unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("init") => {
            let key = saved_key().unwrap_or_else(|| {
                let k = GroupKey::generate();
                save_key(&k).expect("can't save the group key");
                k
            });
            println!("{}", invite_link(&key, &self_addr()));
        }
        Some("invite") => println!("{}", invite_link(&key_or_exit(), &self_addr())),
        Some("invite-qr") => {
            // Draws the invite as an SVG QR code for a phone to scan; the link never hits the terminal.
            let Some(path) = args.get(2) else {
                eprintln!("usage: tailclipd invite-qr <file.svg>");
                std::process::exit(2)
            };
            let link = invite_link(&key_or_exit(), &self_addr());
            let code = qrcode::QrCode::with_error_correction_level(link.as_bytes(), qrcode::EcLevel::M).expect("invite too long for a QR code");
            let svg = code.render::<qrcode::render::svg::Color>().min_dimensions(360, 360).quiet_zone(true).build();
            std::fs::write(path, svg).expect("can't write the QR code");
            println!("Wrote {path}");
        }
        Some("join") => {
            let Some((key, peer)) = args.get(2).and_then(|l| parse_invite(l)) else {
                eprintln!("tailclipd: that isn't a TailClip invite link");
                std::process::exit(2)
            };
            save_key(&key).expect("can't save the group key");
            println!("Joined. Peer to start from: {}", peer.unwrap_or_else(|| "(none, discovery finds them)".into()));
        }
        Some(cmd @ ("send" | "send-file" | "send-files")) => {
            let rest = args[2..].join(" ");
            let body = if cmd == "send" {
                serde_json::json!({ "text": rest })
            } else if cmd == "send-files" {
                let paths: Vec<_> = args[2..].iter().map(|p| std::path::absolute(p).expect("not a path")).collect();
                serde_json::json!({ "paths": paths })
            } else {
                serde_json::json!({ "path": std::path::absolute(&rest).expect("not a path") })
            };
            let r = local("/local/send", Some(body));
            for p in r["results"].as_array().into_iter().flatten() {
                if p["ok"].as_bool() == Some(true) {
                    let kept = if p["accepted"].as_bool() == Some(false) { "  (it already had a newer clip)" } else { "" };
                    println!("  {:<24} {} ms{kept}", p["peer"].as_str().unwrap_or("?"), p["ms"]);
                } else {
                    println!("  {:<24} failed after {} ms: {}", p["peer"].as_str().unwrap_or("?"), p["ms"], p["error"].as_str().unwrap_or("?"));
                }
            }
        }
        Some("status") => {
            let r = local("/local/status", None);
            println!("{} ({}), clock {}", r["me"]["name"].as_str().unwrap_or("?"), r["me"]["addr"].as_str().unwrap_or("?"), r["clock"]);
            match r["newest"].as_object() {
                Some(c) => println!(
                    "newest: {} from {} (t={})",
                    c.get("text").and_then(|t| t.as_str()).map(|t| format!("\"{t}\"")).or_else(|| c.get("name").and_then(|n| n.as_str()).map(str::to_string)).unwrap_or_default(),
                    c.get("origin_name").and_then(|v| v.as_str()).unwrap_or("?"),
                    c.get("stamp").cloned().unwrap_or_default()
                ),
                None => println!("newest: nothing yet"),
            }
            for p in r["peers"].as_array().into_iter().flatten() {
                let _ = &p["name"];
                println!(
                    "  {} {:<24} {:<8} {:<22} {}",
                    if p["online"].as_bool() == Some(true) { "●" } else { "○" },
                    p["name"].as_str().unwrap_or("?"),
                    p["platform"].as_str().unwrap_or("?"),
                    p["addr"].as_str().unwrap_or(""),
                    p["version"].as_str().unwrap_or("")
                );
            }
        }
        Some("run") => run(),
        _ => {
            eprintln!("usage: tailclipd init | join <link> | invite | run | send <text> | send-file <path> | send-files <path>... | status");
            std::process::exit(2)
        }
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn run() {
    let key = key_or_exit();
    let net = tailnet();
    let name = std::env::var("TAILCLIP_NAME")
        .ok()
        .or_else(|| net.as_ref().and_then(|n| n.self_name.clone()))
        .unwrap_or_else(|| "device".into());
    let node = Node::open(key, name);
    node.take_files(1_000_000, &config_dir().join("blobs"));
    let ip = net.as_ref().and_then(|n| n.self_ip.clone());
    log(format!("{} ({}) starting, {}", node.me().name, platform(), if ip.is_some() { "Tailscale is up" } else { "no Tailscale address" }));

    let mut events = node.events.subscribe();
    let n = Arc::clone(&node);
    tokio::spawn(async move {
        while let Some(e) = n.next_event(&mut events).await {
            // The apps put this on the clipboard; the daemon only reports it.
            match e {
                Event::Received(c) if c.kind == "text" => log(format!("→ newest is now \"{}\"", preview(&c))),
                Event::Received(c) if c.is_large() => log(format!("→ {} waits to be asked for", c.title())),
                Event::Received(c) => match n.fetch_blob_retrying(&c, &config_dir().join("blobs"), &[Duration::from_secs(5)]).await {
                    Some(path) => {
                        log(format!("→ fetched {} to {}", c.title(), path.display()));
                        if c.items.is_some() {
                            let dir = config_dir().join("files");
                            let _ = std::fs::create_dir_all(&dir);
                            log(format!("→ unpacked {:?}", bundle::unpack(&path, &dir, true)));
                        }
                    }
                    None => log("→ couldn't fetch the file"),
                },
                Event::PeersChanged | Event::Arriving => {}
            }
        }
    });

    let _ = ip;
    let every = std::env::var("TAILCLIP_DISCOVER_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(30u64);
    tokio::select! {
        _ = server::run(Arc::clone(&node), Duration::from_secs(every), true) => {},
        _ = tokio::signal::ctrl_c() => log("stopping"),
    }
    node.flush();
}
