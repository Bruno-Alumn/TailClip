//! A computer that has just started. Alone in this file: it changes the environment of the
//! whole test process.
#![cfg(unix)]

use std::sync::Arc;
use std::time::{Duration, Instant};
use tailclip_core::*;

/// Tailscale names this computer's address before it reaches anyone.
#[tokio::test(flavor = "multi_thread")]
async fn a_computer_asks_again_soon_if_nobody_answers_when_it_starts() {
    let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    // Nothing is sent to that address, and few systems let anyone listen there.
    let tool = dir.join("tailscale");
    std::fs::write(&tool, "#!/bin/sh\necho '{\"Self\":{\"UserID\":1,\"TailscaleIPs\":[\"127.0.0.99\"]}}'\n").unwrap();
    std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::env::set_var("TAILCLIP_TAILSCALE", &tool);

    let key = GroupKey::generate();
    let (a, b) = (Node::open_in(dir.join("a"), key.clone(), "A".into()), Node::open_in(dir.join("b"), key, "B".into()));
    // Until B can be reached, whoever calls it is hung up on.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    b.set_addr(listener.local_addr().unwrap().to_string());
    b.new_text_clip("copied while A was off".into());
    a.learn(b.me(), false);
    let running = tokio::spawn(server::run(Arc::clone(&a), Duration::from_secs(30), false));
    let started = Instant::now();
    drop(listener.accept().await.unwrap());
    tokio::spawn(server::answer(b, listener));

    while a.newest().is_none() && started.elapsed() < Duration::from_secs(120) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    running.abort();
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(a.newest().and_then(|c| c.text).as_deref(), Some("copied while A was off"));
}
