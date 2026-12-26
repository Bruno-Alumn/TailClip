//! Devices talk to each other directly. A proxy set for web traffic can't reach a tailnet,
//! and must not be handed what was copied. Alone in this file: it changes the environment
//! of the whole test process.

use std::sync::Arc;
use tailclip_core::*;

#[test]
fn a_web_proxy_is_not_asked_to_carry_clips() {
    // Stands in for a company's proxy. Nothing should ever connect to it.
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    for name in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "NO_PROXY", "no_proxy"] {
        std::env::remove_var(name);
    }
    std::env::set_var("HTTP_PROXY", format!("http://{}", proxy.local_addr().unwrap()));

    let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
    let key = GroupKey::generate();
    let (a, b) = (Node::open_in(dir.join("a"), key.clone(), "A".into()), Node::open_in(dir.join("b"), key, "B".into()));
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let addr = rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(server::answer(Arc::clone(&b), listener));
        addr
    });

    let greeted = a.greet(&addr);
    a.get_ready();
    let sent: Vec<_> = a.push_all(&a.new_text_clip("not for the proxy".into())).into_iter().map(|(_, r, _)| r).collect();
    assert!(proxy.accept().is_err(), "the proxy was asked to pass on a request between devices");
    assert_eq!(greeted.map(|p| p.name).as_deref(), Ok("B"));
    assert_eq!(sent, [Ok(true)]);
    assert_eq!(b.newest().and_then(|c| c.text).as_deref(), Some("not for the proxy"));
    let _ = std::fs::remove_dir_all(dir);
}
