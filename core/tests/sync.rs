//! Real nodes talking HTTP to each other on 127.0.0.1, including the ways a device goes
//! missing: asleep, restarted, or holding something the others never got.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tailclip_core::*;

/// One device: a node with its own folder, listening on its own port.
struct Device {
    node: Arc<Node>,
    addr: SocketAddr,
    dir: PathBuf,
    server: Option<tokio::task::JoinHandle<()>>,
}

impl Device {
    async fn start(key: &GroupKey, name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let mut d = Self { node: Node::open_in(dir.clone(), key.clone(), name.into()), addr: ([127, 0, 0, 1], 0).into(), dir, server: None };
        d.wake().await;
        d
    }

    /// Listens, on the same port as before if it had one.
    async fn wake(&mut self) {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_reuseaddr(true).unwrap();
        socket.bind(self.addr).unwrap();
        let listener = socket.listen(64).unwrap();
        self.addr = listener.local_addr().unwrap();
        self.node.me.lock().unwrap().addr = self.addr.to_string();
        self.server = Some(tokio::spawn(server::answer(Arc::clone(&self.node), listener)));
    }

    /// Stops answering, as a sleeping computer does. Its node keeps its (now stale) state.
    async fn sleep(&mut self) {
        let s = self.server.take().unwrap();
        s.abort();
        let _ = s.await;
    }

    /// Quits and starts again from what's on disk.
    async fn restart(&mut self, key: &GroupKey) {
        self.sleep().await;
        self.node = Node::open_in(self.dir.clone(), key.clone(), self.node.me().name);
        self.wake().await;
    }

    async fn greet(&self, other: &Device) {
        let (n, addr) = (Arc::clone(&self.node), other.addr.to_string());
        tokio::task::spawn_blocking(move || n.greet(&addr)).await.unwrap().unwrap();
    }

    async fn catch_up(&self) {
        let n = Arc::clone(&self.node);
        tokio::task::spawn_blocking(move || n.catch_up()).await.unwrap();
    }

    async fn copy(&self, text: &str) -> Vec<Result<bool, String>> {
        self.push(self.node.new_text_clip(text.into())).await
    }

    async fn push(&self, clip: Clip) -> Vec<Result<bool, String>> {
        let n = Arc::clone(&self.node);
        tokio::task::spawn_blocking(move || n.push_all(&clip)).await.unwrap().into_iter().map(|(_, r, _)| r).collect()
    }

    async fn fetch(&self, clip: &Clip) -> Option<PathBuf> {
        self.node.fetch_blob_retrying(clip, &self.dir.join("blobs"), &[]).await
    }

    fn text(&self) -> Option<String> {
        self.node.newest().and_then(|c| c.text)
    }

    fn sees_online(&self, other: &Device) -> bool {
        self.node.state.lock().unwrap().peers.get(&other.node.me().id).is_some_and(|p| p.online)
    }

    fn file(&self, name: &str, data: &[u8]) -> Clip {
        let path = self.dir.join(name);
        std::fs::write(&path, data).unwrap();
        self.node.new_file_clip("file", &path, name.into(), "application/pdf".into()).unwrap()
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Two devices that know each other and already share a clip.
async fn pair(key: &GroupKey) -> (Device, Device) {
    let (a, b) = (Device::start(key, "A").await, Device::start(key, "B").await);
    a.greet(&b).await;
    assert_eq!(a.copy("first").await, [Ok(true)]);
    assert_eq!(b.text().as_deref(), Some("first"));
    (a, b)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_missed_while_asleep_is_handed_over_on_the_next_hello() {
    let key = GroupKey::generate();
    let (a, mut b) = pair(&key).await;
    b.sleep().await;
    assert!(a.copy("while B was asleep").await[0].is_err());
    assert!(!a.sees_online(&b));

    // B still believes A is online, so it doesn't ask. A noticing B again has to be enough.
    b.wake().await;
    let mut events = b.node.events.subscribe();
    assert!(b.sees_online(&a));
    a.greet(&b).await;
    assert_eq!(b.text().as_deref(), Some("while B was asleep"));
    let mut applied = false;
    while let Ok(e) = events.try_recv() {
        applied |= matches!(e, Event::Received(c) if c.text.as_deref() == Some("while B was asleep"));
    }
    assert!(applied, "the app has to hear about it, to put it on the clipboard");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_wakes_asks_everyone_it_knows() {
    let key = GroupKey::generate();
    let (a, mut b) = pair(&key).await;
    b.sleep().await;
    a.copy("while B was asleep").await;
    b.wake().await;
    b.catch_up().await;
    assert_eq!(b.text().as_deref(), Some("while B was asleep"));

    // And notices who left in the meantime.
    let mut a = a;
    a.sleep().await;
    b.catch_up().await;
    assert!(!b.sees_online(&a));
}

#[tokio::test(flavor = "multi_thread")]
async fn no_connection_is_kept_to_a_device_that_may_leave() {
    let key = GroupKey::generate();
    let a = Device::start(&key, "A").await;
    // A device that answers one hello properly and offers to keep the connection open.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut s, _) = l.accept().await.unwrap();
        let mut buf = vec![0; 8192];
        let _ = s.read(&mut buf).await.unwrap();
        let hello = r#"{"me":{"id":"b","name":"B","platform":"linux","addr":"","version":"1"},"clock":0,"newest":null,"peers":[]}"#;
        s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{hello}", hello.len()).as_bytes()).await.unwrap();
        s.read(&mut buf).await.unwrap_or(0)
    });
    let n = Arc::clone(&a.node);
    tokio::task::spawn_blocking(move || n.greet(&addr)).await.unwrap().unwrap();
    let more = tokio::time::timeout(Duration::from_secs(5), server).await.expect("the caller hangs up").unwrap();
    assert_eq!(more, 0);

    // Nor by others to us: macOS and Android would keep it, and lose the clip they send next.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(a.addr).await.unwrap();
    s.write_all(format!("GET /v1/hello HTTP/1.1\r\nHost: a\r\nX-TailClip-Key: {}\r\n\r\n", a.node.token).as_bytes()).await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_string(&mut reply)).await.expect("the device hangs up").unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 OK\r\n") && reply.ends_with('}'), "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_is_not_its_own_peer() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    // Another TailClip that ran on this computer before, known from back then.
    let old = PeerInfo { id: "old".into(), name: "Old".into(), platform: "linux".into(), addr: "100.64.0.9:8788".into(), version: String::new() };
    a.node.learn(old, false);
    assert_eq!(a.node.state.lock().unwrap().peers.len(), 2);
    a.node.set_addr("100.64.0.9:8788".into());
    let left: Vec<String> = a.node.state.lock().unwrap().peers.keys().cloned().collect();
    assert_eq!(left, [b.node.me().id]);
    assert_eq!(a.copy("only to B").await, [Ok(true)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_just_joined_gets_no_old_clip_pushed() {
    let key = GroupKey::generate();
    let (a, _b) = pair(&key).await;
    let c = Device::start(&key, "C").await;
    a.greet(&c).await;
    assert_eq!(c.node.newest(), None);

    // Its own hello takes the clip as a starting point, without an event to paste it.
    let mut events = c.node.events.subscribe();
    c.greet(&a).await;
    assert_eq!(c.text().as_deref(), Some("first"));
    while let Ok(e) = events.try_recv() {
        assert!(!matches!(e, Event::Received(_)));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn long_text_arrives_and_too_long_doesnt_cost_the_connection() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    // Every byte becomes two in JSON: the longest text that must still fit.
    let long = "\n".repeat(MAX_TEXT);
    assert_eq!(a.copy(&long).await, [Ok(true)]);
    assert_eq!(b.text().map(|t| t.len()), Some(MAX_TEXT));

    let c = Device::start(&key, "C").await;
    c.greet(&a).await;
    assert_eq!(c.text().map(|t| t.len()), Some(MAX_TEXT), "a hello carries it too");

    let refused = a.copy(&"\n".repeat(MAX_BODY)).await;
    assert!(refused.iter().all(Result::is_err), "{refused:?}");
    assert!(a.sees_online(&b), "it answered, so it's there");
}

#[tokio::test(flavor = "multi_thread")]
async fn files_survive_a_restart_and_come_from_whoever_has_them() {
    let key = GroupKey::generate();
    let (mut a, b) = pair(&key).await;
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let clip = a.file("report.pdf", &data);
    assert_eq!(a.push(clip.clone()).await, [Ok(true)]);

    // Announced, then the sender restarts before anyone fetched the file.
    a.restart(&key).await;
    let got = b.fetch(&clip).await.expect("A still serves it");
    assert_eq!(std::fs::read(got).unwrap(), data);

    // The origin goes away; a device that only knows B still gets the file.
    a.sleep().await;
    let c = Device::start(&key, "C").await;
    c.greet(&b).await;
    let got = c.fetch(&clip).await.expect("B has it too");
    assert_eq!(std::fs::read(got).unwrap(), data);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_fetched_once_its_device_is_back() {
    let key = GroupKey::generate();
    let (mut a, b) = pair(&key).await;
    let clip = a.file("report.pdf", b"hello");
    a.push(clip.clone()).await;
    a.sleep().await;
    let (node, dir, wanted) = (Arc::clone(&b.node), b.dir.join("blobs"), clip.clone());
    let fetch = tokio::spawn(async move { node.fetch_blob_retrying(&wanted, &dir, &[Duration::from_millis(300); 10]).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!fetch.is_finished());
    a.wake().await;
    let got = fetch.await.unwrap().expect("fetched on a later try");
    assert_eq!(std::fs::read(got).unwrap(), b"hello");

    // A newer clip ends the wait for an older file.
    let old = a.file("old.pdf", b"old");
    a.push(old.clone()).await;
    a.sleep().await;
    let started = std::time::Instant::now();
    b.node.new_text_clip("newer".into());
    assert_eq!(b.node.fetch_blob_retrying(&old, &b.dir.join("blobs"), &[Duration::from_millis(10), Duration::from_secs(60)]).await, None);
    assert!(started.elapsed() < Duration::from_secs(30));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hash_that_isnt_one_never_reaches_the_disk() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let mut clip = a.file("report.pdf", b"hello");
    clip.sha256 = "../../escaped".into();
    assert_eq!(b.fetch(&clip).await, None);
    assert!(!b.dir.join("blobs").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_outside_the_group_gets_nothing() {
    let (a, _b) = pair(&GroupKey::generate()).await;
    let stranger = Device::start(&GroupKey::generate(), "Stranger").await;
    let (n, addr) = (Arc::clone(&stranger.node), a.addr.to_string());
    let answer = tokio::task::spawn_blocking(move || n.greet(&addr)).await.unwrap();
    assert!(answer.unwrap_err().contains("wrong key"));
    assert_eq!(stranger.node.newest(), None);
    assert!(!a.node.state.lock().unwrap().peers.contains_key(&stranger.node.me().id));

    // One that was in the group once, and still sends us its clips, learns that we're gone.
    for i in 0..20 {
        stranger.node.learn(a.node.me(), true);
        let r = stranger.copy(&format!("clip {i}")).await;
        assert!(matches!(&r[..], [Err(e)] if e.contains("wrong key")), "{r:?}");
        assert!(!stranger.sees_online(&a));
    }
    assert_eq!(a.text().as_deref(), Some("first"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_falls_behind_keeps_getting_events() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let mut events = b.node.events.subscribe();
    for _ in 0..500 {
        let _ = b.node.events.send(Event::PeersChanged);
    }
    a.copy("after the flood").await;
    let mut last = None;
    while let Ok(Some(e)) = tokio::time::timeout(Duration::from_millis(500), b.node.next_event(&mut events)).await {
        if let Event::Received(c) = e {
            last = c.text;
        }
    }
    assert_eq!(last.as_deref(), Some("after the flood"));
}

#[test]
fn saving_from_many_threads_keeps_the_state_readable() {
    let key = GroupKey::generate();
    let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
    let node = Node::open_in(dir.clone(), key.clone(), "A".into());
    let id = node.me().id;
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let node = Arc::clone(&node);
            std::thread::spawn(move || (0..50).for_each(|i| drop(node.new_text_clip(format!("{t} {i} ").repeat(50 * (t + 1))))))
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let again = Node::open_in(dir.clone(), key, "A".into());
    assert_eq!(again.me().id, id, "an unreadable file would mean a new identity");
    assert_eq!(again.newest(), node.newest());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join("state.json")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn old_files_are_cleared_out() {
    let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let age = |path: &Path, minutes: u64| {
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(60 * minutes)).unwrap();
    };
    for i in 0..30 {
        let p = dir.join(format!("clip{i}"));
        std::fs::write(&p, "x").unwrap();
        age(&p, i);
    }
    for (name, minutes) in [("stuck.part", 120), ("running.part", 1)] {
        std::fs::write(dir.join(name), "x").unwrap();
        age(&dir.join(name), minutes);
    }
    prune_blobs(&dir, Some("clip29"));
    let left = |n: &str| dir.join(n).exists();
    assert!(left("clip0") && left("clip18") && !left("clip19") && !left("clip28"));
    assert!(left("clip29"), "the newest clip's file stays, however old");
    assert!(!left("stuck.part") && left("running.part"));
    let _ = std::fs::remove_dir_all(dir);
}
