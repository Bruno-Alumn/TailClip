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
        let mut d = Self { node: Self::open(&dir, key, name.into()), addr: ([127, 0, 0, 1], 0).into(), dir, server: None };
        d.wake().await;
        d
    }

    fn open(dir: &Path, key: &GroupKey, name: String) -> Arc<Node> {
        let node = Node::open_in(dir.into(), key.clone(), name);
        node.take_files(1_000_000, &dir.join("blobs"));
        node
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
        self.node.flush();
        self.node = Self::open(&self.dir, key, self.node.me().name);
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
async fn a_long_text_may_take_a_while_to_get_there() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let b = Device::start(&GroupKey::generate(), "B").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = PeerInfo { id: "slow".into(), name: "Slow".into(), platform: "linux".into(), addr: listener.local_addr().unwrap().to_string(), version: String::new() };
    b.node.state.lock().unwrap().peers.insert(info.id.clone(), Peer { info, online: true, lost: None });
    let text = "x".repeat(1_000_000);
    let slow = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut got = 0;
        let mut buf = vec![0u8; 1 << 16];
        while got < 1_000_000 {
            got += s.read(&mut buf).await.unwrap();
        }
        // Longer than a short text may take.
        tokio::time::sleep(Duration::from_millis(5_500)).await;
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 31\r\nConnection: close\r\n\r\n{\"accepted\":true,\"newest\":null}").await.unwrap();
    });
    assert_eq!(b.copy(&text).await, [Ok(true)]);
    slow.await.unwrap();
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

/// Someone who sees that a file doesn't arrive sends it again: the same file, as a new clip.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_sent_again_still_arrives_for_who_waits_for_the_first() {
    let key = GroupKey::generate();
    let (mut a, b) = pair(&key).await;
    b.node.take_files(0, &b.dir);
    let file = a.dir.join("video.bin");
    std::fs::write(&file, b"as large as you like").unwrap();
    let send = |a: &Device| a.node.new_file_clip("file", &file, "video.bin".into(), "video/mp4".into()).unwrap();
    a.push(send(&a)).await;
    let first = b.node.newest().unwrap();
    // It is announced, and then the sender is gone.
    a.sleep().await;
    let (node, dir) = (Arc::clone(&b.node), b.dir.join("blobs"));
    let waiting = tokio::spawn(async move { node.fetch_blob_retrying(&first, &dir, &[Duration::from_secs(20)]).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    a.wake().await;
    a.push(send(&a)).await;
    let got = tokio::time::timeout(Duration::from_secs(10), waiting).await.expect("it comes with the second").unwrap().expect("the file");
    assert_eq!(std::fs::read(got).unwrap(), b"as large as you like");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_fetched_twice_at_once_arrives_whole_both_times() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let data: Vec<u8> = (0..20_000_000u32).map(|i| (i % 251) as u8).collect();
    let clip = a.file("big.bin", &data);
    // It arrives, and is then copied again from the recent clips before it is all there.
    let fetches: Vec<_> = (0..4)
        .map(|i| {
            let (node, dir, clip) = (Arc::clone(&b.node), b.dir.join("blobs"), clip.clone());
            tokio::task::spawn_blocking(move || {
                std::thread::sleep(Duration::from_millis(i * 15));
                let got = node.fetch_blob(&clip, &dir).expect("A serves it to everyone who asks");
                sha256_file(&got).unwrap().0
            })
        })
        .collect();
    for f in fetches {
        assert_eq!(f.await.unwrap(), clip.sha256, "handed out half written");
    }
    let left: Vec<_> = std::fs::read_dir(b.dir.join("blobs")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, [clip.sha256.as_str()]);
}

/// Waits until a try to get a file from a device that is away has failed. On Windows, a closed
/// port takes two seconds to say so.
async fn given_up_for_now(who: &Device, from: &Device) {
    let end = std::time::Instant::now() + Duration::from_secs(15);
    while who.sees_online(from) || who.node.is_fetching() {
        assert!(std::time::Instant::now() < end, "still trying");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_fetched_once_its_device_is_back() {
    let key = GroupKey::generate();
    let (mut a, b) = pair(&key).await;
    b.node.take_files(0, &b.dir);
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

    // Without waiting for the next try, if the device says that it is back.
    let clip = a.file("late.pdf", b"late");
    a.push(clip.clone()).await;
    a.sleep().await;
    let (node, dir, wanted) = (Arc::clone(&b.node), b.dir.join("blobs"), clip.clone());
    let fetch = tokio::spawn(async move { node.fetch_blob_retrying(&wanted, &dir, &[Duration::from_secs(60)]).await });
    given_up_for_now(&b, &a).await;
    assert!(!fetch.is_finished());
    a.wake().await;
    a.greet(&b).await;
    let got = tokio::time::timeout(Duration::from_secs(20), fetch).await.expect("fetched right away").unwrap();
    assert_eq!(std::fs::read(got.unwrap()).unwrap(), b"late");

    // A newer clip ends the wait for an older file.
    let old = a.file("old.pdf", b"old");
    a.push(old.clone()).await;
    a.sleep().await;
    let (node, dir) = (Arc::clone(&b.node), b.dir.join("blobs"));
    let fetch = tokio::spawn(async move { node.fetch_blob_patiently(&old, &dir).await });
    given_up_for_now(&b, &a).await;
    let started = std::time::Instant::now();
    b.node.new_text_clip("newer".into());
    assert_eq!(fetch.await.unwrap(), None);
    assert!(started.elapsed() < Duration::from_secs(4), "before the next try");

    // But not for one that someone asked for.
    a.wake().await;
    a.greet(&b).await;
    let asked = a.file("asked for.pdf", b"asked for");
    a.push(asked.clone()).await;
    a.sleep().await;
    let (node, dir) = (Arc::clone(&b.node), b.dir.join("blobs"));
    let fetch = tokio::spawn(async move { node.fetch_blob_asked_for(&asked, &dir).await });
    given_up_for_now(&b, &a).await;
    b.node.new_text_clip("newer still".into());
    a.wake().await;
    a.greet(&b).await;
    let got = tokio::time::timeout(Duration::from_secs(20), fetch).await.expect("fetched").unwrap();
    assert_eq!(std::fs::read(got.unwrap()).unwrap(), b"asked for");
}

/// A device that answers each request for a file with the next of `answers`, and returns the
/// `Range` headers it got.
async fn answering(b: &Device, answers: Vec<Vec<u8>>) -> tokio::task::JoinHandle<Vec<Option<String>>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = PeerInfo { id: "half".into(), name: "Half".into(), platform: "linux".into(), addr: listener.local_addr().unwrap().to_string(), version: String::new() };
    b.node.state.lock().unwrap().peers.insert(info.id.clone(), Peer { info, online: true, lost: None });
    tokio::spawn(async move {
        let mut ranges = vec![];
        for answer in answers {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(s.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap().to_lowercase();
            ranges.push(head.lines().find_map(|l| l.strip_prefix("range: ")).map(str::to_string));
            s.write_all(&answer).await.unwrap();
        }
        ranges
    })
}

/// Each says how far it is, and that isn't news with every piece that comes.
#[tokio::test(flavor = "multi_thread")]
async fn two_large_files_on_their_way_at_once_both_say_how_far_they_are() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let key = GroupKey::generate();
    let b = Device::start(&key, "B").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = PeerInfo { id: "both".into(), name: "Both".into(), platform: "linux".into(), addr: listener.local_addr().unwrap().to_string(), version: String::new() };
    b.node.state.lock().unwrap().peers.insert(info.id.clone(), Peer { info, online: true, lost: None });
    let files = [10_000_000, 20_000_000].map(|n| vec![7u8; n]);
    let clips = [0, 1].map(|i| Clip::file("file", "film.mov".into(), "video/quicktime".into(), sha256_hex(&files[i]), files[i].len() as u64));
    let mut events = b.node.events.subscribe();
    let fetches = clips.clone().map(|c| {
        let (node, dir) = (Arc::clone(&b.node), b.dir.join("blobs"));
        tokio::task::spawn_blocking(move || node.fetch_blob(&c, &dir))
    });
    let mut calls = vec![];
    for _ in &files {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(s.read_u8().await.unwrap());
        }
        let i = usize::from(String::from_utf8(head).unwrap().contains(&clips[1].sha256));
        s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", files[i].len()).as_bytes()).await.unwrap();
        calls.push((i, s));
    }
    // By turns, half of each, in a hundred pieces.
    for n in 0..100 {
        for (i, s) in &mut calls {
            let piece = files[*i].len() / 200;
            s.write_all(&files[*i][n * piece..(n + 1) * piece]).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let far = || clips.each_ref().map(|c| b.node.arriving(&c.sha256));
    for _ in 0..2000 {
        if far() == [Some(50); 2] {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(far(), [Some(50); 2]);
    let mut news = 0;
    loop {
        match events.try_recv() {
            Ok(Event::Arriving) => news += 1,
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => news += n,
            Err(_) => break,
        }
    }
    assert!(news <= 2 * 51, "{news}");
    // One that is here says nothing about the other.
    calls.sort_by_key(|c| c.0);
    for ((i, mut s), fetch) in calls.into_iter().zip(fetches) {
        s.write_all(&files[i][files[i].len() / 2..]).await.unwrap();
        drop(s);
        assert!(fetch.await.unwrap().is_some());
        assert_eq!(far(), if i == 0 { [None, Some(50)] } else { [None; 2] });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_was_cut_off_goes_on_where_it_stopped() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let data: Vec<u8> = (0..6_000_000u32).map(|i| (i % 251) as u8).collect();
    let (blobs, half) = (b.dir.join("blobs"), data.len() / 2);
    let left = |clip: &Clip| blobs.join(format!("{}.part", clip.sha256));
    let whole = |body: &[u8]| [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len()).as_bytes(), body].concat();

    // The connection breaks halfway. What came is kept, and the device counts as offline.
    let clip = a.file("film.mov", &data);
    b.node.state.lock().unwrap().peers.clear();
    let mut progress = b.node.events.subscribe();
    let device = answering(&b, vec![whole(&data[..half])]).await;
    assert_eq!(b.fetch(&clip).await, None);
    assert_eq!(device.await.unwrap(), [None]);
    assert_eq!(std::fs::read(left(&clip)).unwrap(), &data[..half]);
    assert!(!b.node.state.lock().unwrap().peers["half"].online);
    assert!(matches!(progress.try_recv(), Ok(Event::Arriving)));
    assert_eq!(b.node.arriving(&clip.sha256), None, "nothing is on its way any more");

    // The next one has the rest.
    b.greet(&a).await;
    b.node.state.lock().unwrap().peers.remove("half");
    let got = b.fetch(&clip).await.expect("the rest");
    assert!(std::fs::read(&got).unwrap() == data);
    assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), 1, "nothing is left over");

    // Asked for exactly that; and one that knows no better sends it all.
    let again = |bytes: &[u8]| {
        std::fs::remove_file(&got).unwrap();
        std::fs::write(left(&clip), bytes).unwrap();
        b.node.state.lock().unwrap().peers.clear();
    };
    let rest = [format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {half}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len() - 1, data.len(), data.len() - half).as_bytes(), &data[half..]].concat();
    for (answer, name) in [(rest, "part"), (whole(&data), "0f.part")] {
        again(&data[..half]);
        // The second as an app leaves it that is closed in the middle of a download.
        let file = blobs.join(format!("{}.{name}", clip.sha256));
        std::fs::rename(left(&clip), &file).unwrap();
        std::fs::File::options().write(true).open(file).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(90)).unwrap();
        let device = answering(&b, vec![answer]).await;
        assert!(std::fs::read(b.fetch(&clip).await.expect("fetched")).unwrap() == data);
        assert_eq!(device.await.unwrap(), [Some(format!("bytes={half}-"))]);
    }

    // Other ways to ask get the whole file, and one for more than there is gets nothing.
    let token = format!("X-TailClip-Key: {}", a.node.token);
    for (range, expected) in [("bytes=5999999-", 206), ("bytes=6000000-", 416), ("bytes=18446744073709551615-", 416), ("bytes=18446744073709551616-", 200),
                              ("bytes=0-", 200), ("bytes=-5", 200), ("bytes=5-3", 200), ("bytes=1-2,4-5", 200), ("pages=1-", 200)] {
        let got = answer_to(a.addr, format!("GET /v1/blob/{} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n{token}\r\nRange: {range}\r\n\r\n", clip.sha256).as_bytes()).await;
        assert_eq!(got, Some(expected), "{range}");
    }

    // What was left isn't the start of this file: it goes, and the next try starts over.
    again(&vec![7; half]);
    b.greet(&a).await;
    assert_eq!(b.fetch(&clip).await, None);
    assert!(!left(&clip).exists());
    assert!(std::fs::read(b.fetch(&clip).await.expect("fetched")).unwrap() == data);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_one_fetch_goes_on_with_is_not_taken_by_another() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let b = Device::start(&GroupKey::generate(), "B").await;
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let clip = Clip::file("file", "film.mov".into(), String::new(), sha256_hex(&data), data.len() as u64);
    let (blobs, half) = (b.dir.join("blobs"), data.len() / 2);
    std::fs::create_dir_all(&blobs).unwrap();
    // Left hours ago.
    let left = blobs.join(format!("{}.part", clip.sha256));
    std::fs::write(&left, &data[..half]).unwrap();
    age(&left, 120);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = PeerInfo { id: "slow".into(), name: "Slow".into(), platform: "linux".into(), addr: listener.local_addr().unwrap().to_string(), version: String::new() };
    b.node.state.lock().unwrap().peers.insert(info.id.clone(), Peer { info, online: true, lost: None });
    let asked = async || {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(s.read_u8().await.unwrap());
        }
        (s, String::from_utf8(head).unwrap().to_lowercase().contains("range: "))
    };
    let fetch = || {
        let (node, blobs, clip) = (Arc::clone(&b.node), blobs.clone(), clip.clone());
        tokio::task::spawn_blocking(move || node.fetch_blob(&clip, &blobs).map(|f| std::fs::read(f).unwrap()))
    };

    // The device takes a while to answer, and meanwhile the same file is asked for once more.
    let first = fetch();
    let (mut one, rest) = asked().await;
    assert!(rest);
    let second = fetch();
    let (mut two, rest) = asked().await;
    assert!(!rest, "that is taken");
    one.write_all(&answer("206 Partial Content", &[&format!("Content-Range: bytes {half}-{}/{}", data.len() - 1, data.len())], &data[half..])).await.unwrap();
    assert!(first.await.unwrap().is_some_and(|d| d == data));
    two.write_all(&answer("200 OK", &[], &data)).await.unwrap();
    assert!(second.await.unwrap().is_some_and(|d| d == data));
    assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), 1, "nothing is left over");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_failed_is_old_news_once_the_device_was_heard_from() {
    let b = Device::start(&GroupKey::generate(), "B").await;
    b.node.new_text_clip("first".into());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = PeerInfo { id: "c".into(), name: "C".into(), platform: "linux".into(), addr: listener.local_addr().unwrap().to_string(), version: String::new() };
    let online = || b.node.state.lock().unwrap().peers["c"].online;
    for says_hello in [true, false] {
        for call in ["push", "give", "catch up", "fetch"] {
            b.node.learn(info.clone(), true);
            let node = Arc::clone(&b.node);
            let dir = b.dir.join("blobs");
            let calling = tokio::task::spawn_blocking(move || match call {
                "push" => drop(node.push_all(&node.newest().unwrap())),
                "give" => drop(node.give("c", Clip::text("for you".into()))),
                "catch up" => node.catch_up(),
                _ => assert_eq!(node.fetch_blob(&Clip::file("file", "f".into(), String::new(), sha256_hex(b"f"), 1), &dir), None),
            });
            let (mut waiting, _) = listener.accept().await.unwrap();
            read_request(&mut waiting).await;
            if says_hello {
                b.node.learn(info.clone(), true);
            }
            drop(waiting);
            if says_hello && call == "push" {
                // It is asked whether it has the clip.
                use tokio::io::AsyncWriteExt;
                let (mut s, _) = tokio::time::timeout(Duration::from_secs(30), listener.accept()).await.expect("it is asked again").unwrap();
                read_request(&mut s).await;
                let hello = Hello { me: info.clone(), clock: 0, newest: None, peers: vec![] };
                s.write_all(&answer("200 OK", &[], &serde_json::to_vec(&hello).unwrap())).await.unwrap();
            }
            calling.await.unwrap();
            assert_eq!(online(), says_hello, "{call}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_is_not_lost_when_its_push_fails_while_the_device_counts_as_online() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let first = a.node.new_text_clip("first".into());
    let listener = known(&a).await;
    let info = a.node.state.lock().unwrap().peers.values().next().unwrap().info.clone();
    let copying = a.copy("second");
    let device = async {
        // The answer to an earlier clip comes while this one is on its way, and then the connection is gone.
        let (mut waiting, _) = listener.accept().await.unwrap();
        read_request(&mut waiting).await;
        a.node.learn(info.clone(), true);
        drop(waiting);
        let (mut s, _) = listener.accept().await.unwrap();
        let (head, _) = read_request(&mut s).await;
        assert!(head.starts_with("get /v1/hello"), "{head}");
        let hello = Hello { me: info.clone(), clock: first.stamp, newest: Some(first.clone()), peers: vec![] };
        s.write_all(&answer("200 OK", &[], &serde_json::to_vec(&hello).unwrap())).await.unwrap();
        let (mut s, _) = listener.accept().await.unwrap();
        let (_, body) = read_request(&mut s).await;
        s.write_all(&answer("200 OK", &[], TAKEN)).await.unwrap();
        serde_json::from_slice::<Clip>(&body).unwrap().text
    };
    let both = async { tokio::join!(copying, device) };
    let (_, text) = tokio::time::timeout(Duration::from_secs(60), both).await.expect("nobody asked it again");
    assert_eq!(text.as_deref(), Some("second"));

    // And if it is gone by then, it doesn't go on counting as online.
    let device = async {
        let (mut waiting, _) = listener.accept().await.unwrap();
        read_request(&mut waiting).await;
        a.node.learn(info.clone(), true);
        drop(waiting);
        drop(listener.accept().await.unwrap());
    };
    tokio::join!(a.copy("third"), device);
    assert!(a.node.state.lock().unwrap().peers.values().all(|p| !p.online));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_on_its_way_leaves_nothing_after_leaving() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    let blobs = a.dir.join("blobs");
    a.node.new_text_clip("a secret of the group".into());
    let late = Clip::file("file", "f".into(), String::new(), sha256_hex(b"late"), 4);
    let leaving = async {
        let (mut s, _) = listener.accept().await.unwrap();
        read_request(&mut s).await;
        // As the desktop app does.
        a.node.leave();
        let _ = std::fs::remove_file(a.dir.join("state.json"));
        std::fs::remove_dir_all(&blobs).unwrap();
        s.write_all(&answer("200 OK", &[], b"late")).await.unwrap();
    };
    let (got, _) = tokio::join!(a.fetch(&late), leaving);
    assert_eq!(got, None);
    let small = Clip { id: "s".into(), origin: "b".into(), stamp: u64::MAX / 2, ..Clip::file("file", "s".into(), String::new(), sha256_hex(b"small"), 5) };
    ask(&a, "POST /v1/clip", &["X-TailClip-File: 5"], &[&serde_json::to_vec(&small).unwrap()[..], b"small"].concat()).await;
    a.node.learn(PeerInfo { id: "c".into(), name: "C".into(), platform: "linux".into(), addr: "127.0.0.1:1".into(), version: String::new() }, true);
    assert_eq!(a.fetch(&late).await, None);
    a.node.flush();
    // Nor does the group get what was copied before, and sent only now.
    let sent = a.copy("nobody's business").await;
    assert!(sent.len() == 2 && sent.iter().all(|r| *r == Err("this device has left the group".into())), "{sent:?}");
    assert!(a.node.greet(&listener.local_addr().unwrap().to_string()).is_err());
    assert!(nobody(&listener).await);
    // Nothing is written on another thread either.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!a.dir.join("state.json").exists() && !a.dir.join("newest.json").exists() && !a.dir.join("pinned.json").exists() && !blobs.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_that_is_removed_while_its_file_comes_stays_away() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    let blobs = a.dir.join("blobs");
    let data = vec![7u8; 300_000];
    let file = Clip { id: "f".into(), origin: "b".into(), stamp: 1, ..Clip::file("file", "f".into(), String::new(), sha256_hex(&data), data.len() as u64) };
    let wait = Duration::from_secs(30);
    for (asked_for, whole) in [(false, true), (false, false), (true, false)] {
        a.node.accept_given(file.clone());
        a.node.new_text_clip("newer".into());
        let (node, clip, dir) = (Arc::clone(&a.node), file.clone(), blobs.clone());
        let got = tokio::spawn(async move {
            if asked_for {
                return node.fetch_blob_asked_for(&clip, &dir).await;
            }
            tokio::task::spawn_blocking(move || node.fetch_blob(&clip, &dir)).await.unwrap()
        });
        let (mut s, _) = listener.accept().await.unwrap();
        read_request(&mut s).await;
        let all = answer("200 OK", &[], &data);
        s.write_all(&all[..100_000]).await.unwrap();
        assert!(a.node.remove_recent(&file.sha256, &blobs));
        // Whether the rest comes at once, or only some of it: nobody reads all of a large file for nothing.
        // The client may already have aborted and closed the socket right after `remove_recent`.
        let _ = s.write_all(&all[100_000..if whole { all.len() } else { 200_000 }]).await;
        assert_eq!(tokio::time::timeout(wait, got).await.expect("it waits for the rest").unwrap(), None);
        let _ = tokio::time::timeout(wait, s.read_to_end(&mut Vec::new())).await.expect("the connection stays open");
        assert!(a.node.local_blob(&file, &blobs).is_none() && std::fs::read_dir(&blobs).unwrap().count() == 0);
        let info = a.node.state.lock().unwrap().peers["fake"].info.clone();
        a.node.learn(info, true);
    }

    // So does one that waits for a device that has it. Removed and received once more, it comes.
    a.node.accept_given(file.clone());
    a.node.new_text_clip("newer".into());
    let (node, clip, dir) = (Arc::clone(&a.node), file.clone(), blobs.clone());
    let waits = tokio::spawn(async move { node.fetch_blob_asked_for(&clip, &dir).await });
    let (mut s, _) = listener.accept().await.unwrap();
    read_request(&mut s).await;
    s.write_all(&answer("404 Not Found", &[], b"")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(a.node.remove_recent(&file.sha256, &blobs));
    assert_eq!(tokio::time::timeout(Duration::from_secs(3), waits).await.expect("it still waits").unwrap(), None);
    a.node.accept_given(file.clone());
    let again = async {
        let (mut s, _) = listener.accept().await.unwrap();
        read_request(&mut s).await;
        s.write_all(&answer("200 OK", &[], &data)).await.unwrap();
    };
    let (got, _) = tokio::join!(a.fetch(&file), again);
    assert!(got.is_some_and(|p| std::fs::read(p).unwrap() == data));
    let _ = std::fs::remove_dir_all(&a.dir);
}

/// A device that isn't one of ours: it answers each request with the next of `answers`, and
/// returns what it was sent, the head in lower case and the body. `b` knows it as "fake".
async fn fake(b: &Device, answers: Vec<Vec<u8>>) -> (String, tokio::task::JoinHandle<Vec<(String, Vec<u8>)>>) {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let info = PeerInfo { id: "fake".into(), name: "Fake".into(), platform: "linux".into(), addr: addr.clone(), version: String::new() };
    b.node.state.lock().unwrap().peers.insert(info.id.clone(), Peer { info, online: true, lost: None });
    let sent = tokio::spawn(async move {
        let mut sent = vec![];
        for answer in answers {
            let (mut s, head, body) = next_request(&listener).await;
            sent.push((head, body));
            // It may have enough before all of a long answer is out.
            let _ = s.write_all(&answer).await;
        }
        sent
    });
    (addr, sent)
}

fn header_of(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(": ")).map(str::to_string)
}

/// An answer with these headers, whose length is said.
fn answer(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let headers: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
    [format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len()).as_bytes(), body].concat()
}

const ACCEPT: &str = "X-TailClip-Accept: deflate";
const PACKED: &str = "X-TailClip-Encoding: deflate";

fn deflate(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut out = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    out.write_all(data).unwrap();
    out.finish().unwrap()
}

fn inflate(data: &[u8]) -> Vec<u8> {
    use std::io::Read;
    let mut all = Vec::new();
    flate2::read::DeflateDecoder::new(data).read_to_end(&mut all).unwrap();
    all
}

/// Asks a device and returns the head of its answer, in lower case, and the body.
async fn ask(d: &Device, first: &str, headers: &[&str], body: &[u8]) -> (String, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let headers: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
    let head = format!("{first} HTTP/1.1\r\nHost: a\r\nX-TailClip-Key: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n", d.node.token, body.len());
    let mut s = tokio::net::TcpStream::connect(d.addr).await.unwrap();
    s.write_all(&[head.as_bytes(), body].concat()).await.unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.unwrap();
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let body = all.split_off(end);
    let head = String::from_utf8(all).unwrap().to_lowercase();
    (head.clone(), if header_of(&head, "transfer-encoding").is_some() { unchunked(&body) } else { body })
}

fn unchunked(mut body: &[u8]) -> Vec<u8> {
    let mut all = Vec::new();
    loop {
        let line = body.windows(2).position(|w| w == b"\r\n").unwrap();
        let n = usize::from_str_radix(std::str::from_utf8(&body[..line]).unwrap(), 16).unwrap();
        if n == 0 {
            return all;
        }
        all.extend_from_slice(&body[line + 2..line + 2 + n]);
        body = &body[line + 4 + n..];
    }
}

fn long_text() -> String {
    (0..5_000).map(|i| format!("line {i} of a text that is worth packing\n")).collect()
}

const TAKEN: &[u8] = br#"{"accepted":true,"newest":null}"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_long_text_travels_packed_to_a_device_that_can_unpack_it() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let text = long_text();
    let as_sent = |body: &[u8]| serde_json::from_slice::<Clip>(body).unwrap().text;
    // The first three answers say that it can, then one says it can't, as after going back to an older version.
    let answers = vec![answer("200 OK", &[ACCEPT], TAKEN), answer("200 OK", &[ACCEPT], TAKEN), answer("200 OK", &[ACCEPT], TAKEN), answer("200 OK", &[], TAKEN), answer("200 OK", &[], TAKEN)];
    let (_, device) = fake(&a, answers).await;
    for t in [text.as_str(), &text, "short", &text, &text] {
        assert_eq!(a.copy(t).await, [Ok(true)]);
    }
    let sent = device.await.unwrap();
    assert!(sent.iter().all(|(head, _)| header_of(head, "x-tailclip-accept").as_deref() == Some("deflate, file=1000000")));
    let packed: Vec<bool> = sent.iter().map(|(head, _)| header_of(head, "x-tailclip-encoding").as_deref() == Some("deflate")).collect();
    assert_eq!(packed, [false, true, false, true, false], "it wasn't known yet, it was, it was too short, it still was, and it no longer could");
    assert!(sent[1].1.len() < text.len() / 5, "{} bytes", sent[1].1.len());
    assert_eq!(as_sent(&inflate(&sent[1].1)).as_ref(), Some(&text));
    assert_eq!(as_sent(&sent[4].1).as_ref(), Some(&text));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_packed_text_that_is_turned_down_is_sent_again_as_it_is() {
    for (status, again) in [("400 Bad Request", true), ("415 Unsupported Media Type", true), ("413 Payload Too Large", false), ("401 Unauthorized", false), ("500 Internal Server Error", false)] {
        let a = Device::start(&GroupKey::generate(), "A").await;
        let mut answers = vec![answer("200 OK", &[ACCEPT], TAKEN), answer(status, &[], b"")];
        answers.extend(again.then(|| answer("200 OK", &[], TAKEN)));
        let (_, device) = fake(&a, answers).await;
        a.copy("first").await;
        let done = a.copy(&long_text()).await;
        assert_eq!(done[0].is_ok(), again, "{status}: {done:?}");
        let sent = tokio::time::timeout(Duration::from_secs(5), device).await.expect("asked too rarely").unwrap();
        assert!(header_of(&sent[1].0, "x-tailclip-encoding").is_some());
        if again {
            assert_eq!(header_of(&sent[2].0, "x-tailclip-encoding"), None);
            assert_eq!(sent[2].1, inflate(&sent[1].1));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_packed_answer_is_understood_and_one_without_end_is_not_read() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let text = long_text();
    let theirs = Clip { id: "x".into(), origin: "fake".into(), origin_name: "Fake".into(), stamp: 5, ..Clip::text(text.clone()) };
    let hello = |c: &Clip, pad: usize| {
        let json = serde_json::json!({"me": {"id": "fake", "name": "Fake", "platform": "linux"}, "clock": 5, "newest": c, "peers": []});
        deflate(&[json.to_string().into_bytes(), vec![b' '; pad]].concat())
    };
    // Spaces after the JSON, which harm nothing until it is too much of them.
    let too_long = hello(&Clip { stamp: 6, ..theirs.clone() }, MAX_BODY);
    let (addr, device) = fake(&a, vec![answer("200 OK", &[ACCEPT, PACKED], &hello(&theirs, 100_000)), answer("200 OK", &[ACCEPT, PACKED], &too_long), answer("200 OK", &["X-TailClip-Encoding: br"], b"{}")]).await;
    let greet = async || {
        let (n, addr) = (Arc::clone(&a.node), addr.clone());
        tokio::task::spawn_blocking(move || n.greet(&addr)).await.unwrap()
    };
    greet().await.unwrap();
    assert_eq!(a.text().as_ref(), Some(&text));
    assert!(greet().await.is_err_and(|e| e.contains("too long")));
    assert!(greet().await.is_err_and(|e| e.contains("br")));
    assert_eq!(a.node.newest().unwrap().stamp, 5);
    device.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_unpacks_what_it_is_sent_and_packs_only_for_who_can_unpack() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let text = long_text();
    let clip = |stamp| serde_json::to_vec(&Clip { id: format!("{stamp}"), origin: "b".into(), origin_name: "B".into(), stamp, ..Clip::text(text.clone()) }).unwrap();
    let status = |head: &str| head[9..12].parse::<u16>().unwrap();

    let (head, body) = ask(&a, "POST /v1/clip", &[ACCEPT, PACKED], &deflate(&clip(5))).await;
    assert_eq!((status(&head), &body[..]), (200, TAKEN), "a short answer isn't packed");
    assert_eq!(header_of(&head, "x-tailclip-encoding"), None);
    assert_eq!(a.text().as_ref(), Some(&text));
    ask(&a, "POST /v1/give", &[PACKED], &deflate(&clip(6))).await;
    assert!(a.node.newest().unwrap().to.is_some());

    for path in ["GET /v1/hello", "GET /v1/newest"] {
        let (head, plain) = ask(&a, path, &[], b"").await;
        assert_eq!((header_of(&head, "x-tailclip-encoding"), header_of(&head, "x-tailclip-accept").as_deref()), (None, Some("deflate, file=1000000")), "{path}");
        let (head, packed) = ask(&a, path, &[ACCEPT], b"").await;
        assert_eq!(header_of(&head, "x-tailclip-encoding").as_deref(), Some("deflate"), "{path}");
        assert_eq!(header_of(&head, "content-type").as_deref(), Some("application/json"));
        assert!(packed.len() < plain.len() / 5);
        assert_eq!(inflate(&packed), plain);
    }

    // Too much once it is unpacked, not packed at all, cut off, and packed in a way nobody agreed on.
    let mut long = clip(7);
    long.resize(MAX_BODY + 1, b' ');
    assert_eq!(status(&ask(&a, "POST /v1/clip", &[PACKED], &deflate(&long)).await.0), 413);
    long.pop();
    assert_eq!(status(&ask(&a, "POST /v1/clip", &[PACKED], &deflate(&long)).await.0), 200, "just short enough");
    let packed = deflate(&clip(8));
    for (headers, body) in [(PACKED, &clip(8)[..]), (PACKED, &packed[..packed.len() / 2]), (PACKED, b""), ("X-TailClip-Encoding: gzip", &packed)] {
        let (head, _) = ask(&a, "POST /v1/clip", &[headers], body).await;
        assert!(matches!(status(&head), 400 | 415), "{head}");
        assert!(header_of(&head, "x-tailclip-accept").is_some());
    }
    assert_eq!(a.node.newest().unwrap().stamp, 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hello_leaves_out_the_text_that_the_other_has() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let text = long_text();
    a.push(a.node.new_clip_again(Clip::rich(text.clone(), Some("<b>x</b>".into())))).await;
    let newest = a.node.newest().unwrap();
    let asked = async |have: Option<String>| {
        let have = have.map(|h| format!("X-TailClip-Have: {h}"));
        let (_, body) = ask(&a, "GET /v1/hello", have.as_deref().as_slice(), b"").await;
        serde_json::from_slice::<Hello>(&body).unwrap().newest.unwrap()
    };
    let lean = Clip { text: None, html: None, ..newest.clone() };
    let (stamp, origin) = (newest.stamp, newest.origin.as_str());
    assert_eq!(asked(Some(format!("{stamp}-{origin}"))).await, lean);
    assert_eq!(asked(Some(format!("{}-a", stamp + 1))).await, lean, "the caller's is newer");
    assert_eq!(asked(Some(format!("{stamp}-~-~"))).await, lean, "an origin may have dashes");
    for older in [Some(format!("{}-{origin}", stamp - 1)), Some(format!("{stamp}-")), Some("nonsense".into()), Some(format!("x{stamp}-{origin}")), None] {
        assert_eq!(asked(older.clone()).await, newest, "{older:?}");
    }

    // The two of them, as every round does it: nothing changes, and nothing is pasted.
    let mut events = b.node.events.subscribe();
    b.greet(&a).await;
    a.greet(&b).await;
    assert_eq!((a.node.newest(), b.node.newest()), (Some(newest.clone()), Some(newest.clone())));
    while let Ok(e) = events.try_recv() {
        assert!(!matches!(e, Event::Received(_)));
    }

    // A clip that was given to this device alone isn't what it has of the group's.
    let (addr, device) = fake(&b, vec![answer("200 OK", &[], b"")]).await;
    b.node.accept_given(Clip { id: "given".into(), ..Clip::text("for B".into()) });
    let n = Arc::clone(&b.node);
    let _ = tokio::task::spawn_blocking(move || n.greet(&addr)).await.unwrap();
    assert_eq!(header_of(&device.await.unwrap()[0].0, "x-tailclip-have"), Some(format!("{stamp}-{origin}")));

    // An origin that doesn't fit in a header isn't named.
    for (newer, origin) in ["ü".to_string(), "x".repeat(201)].into_iter().enumerate() {
        let (addr, device) = fake(&b, vec![answer("200 OK", &[], b"")]).await;
        assert!(b.node.accept(Clip { id: origin.clone(), stamp: stamp + 1 + newer as u64, origin, ..Clip::text("odd".into()) }, "test"));
        let n = Arc::clone(&b.node);
        let _ = tokio::task::spawn_blocking(move || n.greet(&addr)).await.unwrap();
        assert_eq!(header_of(&device.await.unwrap()[0].0, "x-tailclip-have"), None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_without_its_text_is_never_taken() {
    let key = GroupKey::generate();
    let (a, _b) = pair(&key).await;
    let newest = a.node.newest().unwrap();
    let push = async |path: &str, c: &Clip| {
        let (_, body) = ask(&a, path, &[], &serde_json::to_vec(c).unwrap()).await;
        serde_json::from_slice::<PushReply>(&body).unwrap()
    };
    let hollow = Clip { id: "hollow".into(), stamp: newest.stamp + 5, text: None, ..newest.clone() };
    assert!(!push("POST /v1/clip", &hollow).await.accepted);
    push("POST /v1/give", &hollow).await;
    assert_eq!(a.node.newest(), Some(newest.clone()));

    // What a push is answered with: the text only if it is news to whoever sent the clip.
    let same = push("POST /v1/clip", &newest).await;
    assert_eq!((same.accepted, same.newest), (false, Some(Clip { text: None, ..newest.clone() })));
    let old = push("POST /v1/clip", &Clip { stamp: 1, ..newest.clone() }).await;
    assert_eq!((old.accepted, old.newest), (false, Some(newest)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_shrinks_travels_packed_and_goes_on_where_it_stopped() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let data = long_text().repeat(20).into_bytes();
    let clip = a.file("server.log", &data);
    let path = format!("GET /v1/blob/{}", clip.sha256);

    // Whole and in part, for a device that can unpack and one that can't.
    let (head, body) = ask(&a, &path, &[], b"").await;
    assert_eq!(header_of(&head, "content-length"), Some(data.len().to_string()));
    assert!(header_of(&head, "x-tailclip-encoding").is_none() && body == data);
    let (head, packed) = ask(&a, &path, &[ACCEPT], b"").await;
    assert_eq!((header_of(&head, "x-tailclip-encoding").as_deref(), header_of(&head, "content-length")), (Some("deflate"), None));
    assert!(packed.len() < data.len() / 4 && inflate(&packed) == data);
    let (head, rest) = ask(&a, &path, &[ACCEPT, "Range: bytes=1000001-"], b"").await;
    assert!(head.starts_with("http/1.1 206") && inflate(&rest) == data[1_000_001..]);
    assert_eq!(header_of(&head, "content-range"), Some(format!("bytes 1000001-{}/{}", data.len() - 1, data.len())));

    // The connection breaks partway: what could be unpacked by then is kept, and the rest is asked for.
    b.node.state.lock().unwrap().peers.clear();
    let left = b.dir.join("blobs").join(format!("{}.part", clip.sha256));
    let chunked = |status: &str, body: &[u8]| [format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n{PACKED}\r\n\r\n{:x}\r\n", packed.len()).as_bytes(), body].concat();
    let (_, device) = fake(&b, vec![chunked("200 OK", &packed[..packed.len() / 2])]).await;
    assert_eq!(b.fetch(&clip).await, None);
    device.await.unwrap();
    assert!(!b.node.state.lock().unwrap().peers["fake"].online);
    let here = std::fs::read(&left).unwrap();
    assert!(here.len() > data.len() / 4 && here.len() < data.len() && here == data[..here.len()], "{} bytes", here.len());

    b.node.state.lock().unwrap().peers.clear();
    let from = format!("content-range: bytes {}-{}/{}", here.len(), data.len() - 1, data.len());
    let (_, device) = fake(&b, vec![answer("206 Partial Content", &[PACKED, &from], &deflate(&data[here.len()..]))]).await;
    let got = b.fetch(&clip).await.expect("the rest");
    assert!(std::fs::read(&got).unwrap() == data);
    let asked = device.await.unwrap();
    assert_eq!(header_of(&asked[0].0, "range"), Some(format!("bytes={}-", here.len())));
    assert_eq!(header_of(&asked[0].0, "x-tailclip-accept").as_deref(), Some("deflate, file=1000000"));

    // It broke in the middle of a part that was only stored.
    std::fs::remove_file(&got).unwrap();
    b.node.state.lock().unwrap().peers.clear();
    let stored = [&[0, 0x50, 0xc3, 0xaf, 0x3c], &data[..20_000]].concat();
    let (_, device) = fake(&b, vec![chunked("200 OK", &stored)]).await;
    assert_eq!(b.fetch(&clip).await, None);
    device.await.unwrap();
    assert!(std::fs::read(&left).unwrap() == data[..20_000]);

    // The same between two of ours.
    std::fs::write(&left, &here).unwrap();
    b.node.state.lock().unwrap().peers.clear();
    b.greet(&a).await;
    assert!(std::fs::read(b.fetch(&clip).await.expect("the rest")).unwrap() == data);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_packed_file_that_is_too_long_or_damaged_is_thrown_away() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let data = long_text().into_bytes();
    let clip = a.file("server.log", &data);
    std::fs::remove_file(a.dir.join("server.log")).unwrap();
    // Good up to the middle, and then a kind of block that doesn't exist.
    let damaged = {
        use std::io::Write;
        let mut out = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        out.write_all(&data[..data.len() / 2]).unwrap();
        out.flush().unwrap();
        [&out.get_ref()[..], &[0xff; 100]].concat()
    };
    // The first is a hundred times what was announced, in a fraction of it.
    for body in [deflate(&data.repeat(100)), damaged, deflate(&vec![b'x'; data.len()])] {
        let (_, device) = fake(&a, vec![answer("200 OK", &[PACKED], &body)]).await;
        assert_eq!(a.fetch(&clip).await, None);
        device.await.unwrap();
        assert_eq!(std::fs::read_dir(a.dir.join("blobs")).unwrap().count(), 0);
        assert!(a.node.state.lock().unwrap().peers["fake"].online, "it answered");
    }
    let (_, device) = fake(&a, vec![answer("200 OK", &[PACKED], &deflate(&data))]).await;
    assert!(std::fs::read(a.fetch(&clip).await.unwrap()).unwrap() == data);
    device.await.unwrap();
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
    node.flush();
    let again = Node::open_in(dir.clone(), key, "A".into());
    assert_eq!(again.me().id, id, "an unreadable file would mean a new identity");
    assert_eq!(again.newest(), node.newest());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join("state.json")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(dir.join("newest.json")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// One thing in state.json that can't be read, as from a newer version or a damaged disk, costs that thing alone.
#[test]
fn what_can_be_read_of_the_saved_state_is_kept() {
    let first = |file: &std::path::Path| unreadable(file)[0].clone();
    let key = GroupKey::generate();
    let dir = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
    let node = Node::open_in(dir.clone(), key.clone(), "A".into());
    for id in ["b", "c"] {
        node.learn(PeerInfo { id: id.into(), name: id.to_uppercase(), platform: "linux".into(), addr: format!("127.0.0.1:{}", id.as_bytes()[0]), version: String::new() }, true);
    }
    for t in ["one", "two"] {
        assert!(node.pin(&node.new_text_clip(t.into()).sha256, true));
    }
    for name in ["a.pdf", "b.pdf"] {
        std::fs::write(dir.join(name), name).unwrap();
        node.new_file_clip("file", &dir.join(name), name.into(), "application/pdf".into()).unwrap();
    }
    node.flush();
    let file = dir.join("state.json");
    let good: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    // How much of it there is after a start with this: whether it is the same device, its newest clip, devices, pinned texts and files.
    let after = |state: &serde_json::Value| {
        std::fs::write(&file, serde_json::to_vec(state).unwrap()).unwrap();
        let _ = std::fs::remove_file(first(&file));
        let again = Node::open_in(dir.clone(), key.clone(), "A".into());
        again.flush();
        // What can't be read is kept as it was.
        assert_eq!(again.unreadable, (*state != good).then(|| first(&file)));
        assert_eq!(std::fs::read(first(&file)).ok(), (*state != good).then(|| serde_json::to_vec(state).unwrap()));
        let files = ["a.pdf", "b.pdf"].map(|f| Clip::file("file", f.into(), String::new(), sha256_hex(f.as_bytes()), 5));
        let held = files.iter().filter(|c| again.local_blob(c, &dir.join("blobs")).is_some()).count();
        let state = again.state.lock().unwrap();
        let peers = state.peers.len();
        assert!(state.clock >= state.newest.as_ref().map_or(0, |c| c.stamp), "what is copied next would count as older");
        drop(state);
        (again.me().id == node.me().id, again.newest().is_some(), peers, again.recent().iter().filter(|r| r.pinned).count(), held)
    };
    assert_eq!(after(&good), (true, true, 2, 2, 2));
    for field in good.as_object().unwrap().keys() {
        let mut bad = good.clone();
        bad[field] = serde_json::json!(-1.5);
        let is = |f: &str| usize::from(field == f);
        assert_eq!(after(&bad), (field != "id", true, 2 - 2 * is("peers"), 2, 2 - 2 * is("blobs")), "{field}");
    }
    for field in ["peers", "blobs"] {
        let mut bad = good.clone();
        bad[field][0] = serde_json::json!({"id": 7});
        let is = |f: &str| usize::from(field == f);
        assert_eq!(after(&bad), (true, true, 2 - is("peers"), 2, 2 - is("blobs")), "one of the {field}");
    }
    // Partial corruption of pinned.json preserves the valid pinned entries and state/newest.
    let pinned_file = dir.join("pinned.json");
    let good_pinned = std::fs::read(&pinned_file).unwrap();
    let mut bad_pinned: serde_json::Value = serde_json::from_slice(&good_pinned).unwrap();
    bad_pinned[0] = serde_json::json!({"id": 7});
    std::fs::write(&pinned_file, serde_json::to_vec(&bad_pinned).unwrap()).unwrap();
    let again = Node::open_in(dir.clone(), key.clone(), "A".into());
    again.flush();
    assert_eq!(again.unreadable, Some(first(&pinned_file)));
    assert_eq!(again.me().id, node.me().id);
    assert!(again.newest().is_some());
    assert_eq!(again.recent().iter().filter(|r| r.pinned).count(), 1);
    forget_unreadable(&pinned_file);
    std::fs::write(&pinned_file, &good_pinned).unwrap();
    // None of it, or nobody may read it.
    forget_unreadable(&file);
    for hidden in [false, true] {
        std::fs::write(&file, "not JSON").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(if hidden { 0 } else { 0o600 })).unwrap();
        let again = Node::open_in(dir.clone(), key.clone(), "A".into());
        assert_eq!(again.unreadable, Some(first(&file)), "hidden: {hidden}");
        assert!(first(&file).exists());
        again.flush();
        // Told once.
        let after = Node::open_in(dir.clone(), key.clone(), "A".into());
        assert_eq!(after.unreadable, None);
        after.flush();
        std::fs::remove_file(first(&file)).unwrap();
    }
    // Another program holds on to it for a while. Until it is kept, nothing is saved over it.
    std::fs::write(&file, "all that was saved, for a moment out of reach").unwrap();
    let allow = |_file: u32, _dir: u32| {
        #[cfg(unix)]
        for (path, mode) in [(&dir, 0o700), (&file, _file), (&dir, _dir)] {
            std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
        }
    };
    allow(0, 0o500);
    let again = Node::open_in(dir.clone(), key.clone(), "A".into());
    assert!(again.unreadable.is_some());
    again.flush();
    allow(0o600, 0o700);
    again.new_text_clip("copied after that".into());
    again.flush();
    assert_eq!(std::fs::read_to_string(first(&file)).unwrap(), "all that was saved, for a moment out of reach");
    assert!(std::fs::read_to_string(&file).unwrap().contains(&again.me().id));
    assert!(std::fs::read_to_string(dir.join("newest.json")).unwrap().contains("copied after that"));
    // A second accident doesn't cost that one, nor what was saved since. There can be a lot more in the first.
    std::fs::write(first(&file), "x".repeat(5_000)).unwrap();
    for n in 1..5 {
        std::fs::write(&file, format!("pinned since: {n}")).unwrap();
        let again = Node::open_in(dir.clone(), key.clone(), "A".into());
        assert_eq!(again.unreadable, Some(unreadable(&file)[n].clone()));
        again.flush();
    }
    let kept = unreadable(&file).map(|f| std::fs::read_to_string(f).unwrap());
    assert_eq!(kept[0].len(), 5_000);
    assert_eq!(kept[1..], [1, 2, 3, 4].map(|n| format!("pinned since: {n}")));
    std::fs::write(&file, "one too many").unwrap();
    let again = Node::open_in(dir.clone(), key.clone(), "A".into());
    assert!(again.unreadable.is_some());
    again.flush();
    assert_eq!(unreadable(&file).map(|f| std::fs::read_to_string(f).unwrap())[..4], kept[..4]);
    forget_unreadable(&file);
    assert!(unreadable(&file).iter().all(|f| !f.exists()));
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
    for (name, minutes) in [("stuck.part", 25 * 60), ("running.part", 23 * 60)] {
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

/// A listener that `a` knows as an online device.
async fn known(a: &Device) -> tokio::net::TcpListener {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = PeerInfo { id: "fake".into(), name: "Fake".into(), platform: "linux".into(), addr: listener.local_addr().unwrap().to_string(), version: String::new() };
    a.node.state.lock().unwrap().peers.insert(info.id.clone(), Peer { info, online: true, lost: None });
    listener
}

/// Reads a request with a clip and returns the clip's text.
async fn read_clip(s: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(s.read_u8().await.unwrap());
    }
    let mut body = vec![0; header_of(&String::from_utf8(head).unwrap().to_lowercase(), "content-length").unwrap().parse().unwrap()];
    s.read_exact(&mut body).await.unwrap();
    serde_json::from_slice::<Clip>(&body).unwrap().text.unwrap()
}

/// Whether nobody connects for a moment.
async fn nobody(listener: &tokio::net::TcpListener) -> bool {
    tokio::time::timeout(Duration::from_millis(300), listener.accept()).await.is_err()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_goes_over_the_connection_that_was_made_for_it() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    for _ in 0..50 {
        a.node.get_ready();
    }
    let (mut early, _) = listener.accept().await.unwrap();
    assert!(nobody(&listener).await, "one is enough, however often something changes");
    // The answer comes in the smallest of pieces.
    let (sent, got) = tokio::join!(a.copy("over the early one"), async {
        let got = read_clip(&mut early).await;
        early.set_nodelay(true).unwrap();
        for b in answer("200 OK", &[], TAKEN) {
            early.write_all(&[b]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        got
    });
    assert_eq!((sent, got.as_str()), (vec![Ok(true)], "over the early one"));
    assert!(nobody(&listener).await);

    // It was for one request.
    let (sent, got) = tokio::join!(a.copy("over its own"), async {
        let (mut s, _) = listener.accept().await.unwrap();
        let got = read_clip(&mut s).await;
        s.write_all(&answer("200 OK", &[], TAKEN)).await.unwrap();
        got
    });
    assert_eq!((sent, got.as_str()), (vec![Ok(true)], "over its own"));

    // One that nothing comes of is closed again, before a phone would hang up on it.
    a.node.get_ready();
    let (mut unused, _) = listener.accept().await.unwrap();
    let since = std::time::Instant::now();
    assert_eq!(tokio::time::timeout(Duration::from_secs(20), unused.read(&mut [0])).await.expect("closed").unwrap(), 0);
    assert!(since.elapsed() > Duration::from_secs(3), "{:?}", since.elapsed());
    a.node.get_ready();
    listener.accept().await.expect("and the next copy gets one again");

    // Nor is one made to a device that is away.
    a.node.state.lock().unwrap().peers.get_mut("fake").unwrap().online = false;
    tokio::time::sleep(Duration::from_millis(4_500)).await;
    a.node.get_ready();
    assert!(nobody(&listener).await);
}

/// What can go wrong with a connection that was made early says nothing about the device.
#[tokio::test(flavor = "multi_thread")]
async fn a_clip_is_sent_again_if_the_early_connection_fails() {
    use tokio::io::AsyncWriteExt;
    let full = answer("200 OK", &[], TAKEN);
    let endless = [b"HTTP/1.1 200 OK\r\nX-Long: ".to_vec(), vec![b'x'; 30_000_000]].concat();
    // Nothing at all, a part of an answer, something else, one that never ends, and silence.
    let ways: Vec<(&str, Vec<u8>, bool)> = vec![("nothing", vec![], false), ("a part", full[..40].to_vec(), false), ("nonsense", b"SSH-2.0-x\r\n\r\n".to_vec(), false), ("endless", endless, false), ("silence", vec![], true)];
    let mut tries = vec![];
    for (name, bytes, stay) in ways {
        tries.push(tokio::spawn(async move {
            let a = Device::start(&GroupKey::generate(), "A").await;
            let listener = known(&a).await;
            a.node.get_ready();
            // On a busy computer, it may still not be there for the clip, which then gets another one.
            tokio::time::sleep(Duration::from_millis(200)).await;
            let text = |body: &[u8]| serde_json::from_slice::<Clip>(body).unwrap().text.unwrap();
            let device = async {
                let (mut early, _, body) = next_request(&listener).await;
                assert_eq!(text(&body), "twice");
                let _ = early.write_all(&bytes).await;
                let kept = if stay { Some(early) } else { drop(early); None };
                let (mut s, _, body) = next_clip(&listener, &[]).await;
                assert_eq!(text(&body), "twice");
                s.write_all(&answer("200 OK", &[], TAKEN)).await.unwrap();
                drop(kept);
            };
            let (sent, _) = tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(a.copy("twice"), device) }).await.unwrap_or_else(|_| panic!("{name}: no second try"));
            assert_eq!(sent, [Ok(true)], "{name}");
            assert!(a.node.state.lock().unwrap().peers["fake"].online, "{name}");
        }));
    }
    for t in tries {
        t.await.unwrap();
    }

    // An answer is an answer, also when it is a no.
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    a.node.get_ready();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (sent, _) = tokio::join!(a.copy("no"), async {
        let (mut early, _, _) = next_request(&listener).await;
        early.write_all(&answer("500 Internal Server Error", &[], b"")).await.unwrap();
    });
    assert!(sent[0].is_err() && nobody(&listener).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn getting_ready_for_a_device_that_is_gone_changes_nothing() {
    let key = GroupKey::generate();
    let (a, mut b) = pair(&key).await;
    b.sleep().await;
    a.node.get_ready();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(a.sees_online(&b), "only a clip or a hello that doesn't arrive says so");
    b.wake().await;
    assert_eq!(a.copy("back").await, [Ok(true)]);

    // It went between the two.
    a.node.get_ready();
    tokio::time::sleep(Duration::from_millis(100)).await;
    b.sleep().await;
    assert!(a.copy("lost").await[0].is_err());
    assert!(!a.sees_online(&b));
}

/// A listener where so many wait already that Linux drops whoever else comes, as if that got lost
/// on the way.
#[cfg(target_os = "linux")]
async fn full() -> (tokio::net::TcpListener, Vec<tokio::net::TcpStream>) {
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let (listener, mut waiting) = (s.listen(1).unwrap(), vec![]);
    let addr = listener.local_addr().unwrap();
    while let Ok(s) = tokio::time::timeout(Duration::from_millis(500), tokio::net::TcpStream::connect(addr)).await {
        waiting.push(s.unwrap());
    }
    (listener, waiting)
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_takes_a_while_to_answer_is_not_gone() {
    let key = GroupKey::generate();
    // It is there before the early connection asks for the second time, and after that.
    for back in [500, 1_500] {
        let (a, b) = pair(&key).await;
        let (listener, _waiting) = full().await;
        a.node.state.lock().unwrap().peers.values_mut().for_each(|p| p.info.addr = listener.local_addr().unwrap().to_string());
        a.node.get_ready();
        let node = Arc::clone(&b.node);
        let answers = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(back)).await;
            server::answer(node, listener).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(a.copy("late").await, [Ok(true)], "{back}");
        assert_eq!(b.text().as_deref(), Some("late"));
        assert!(a.sees_online(&b));
        answers.abort();
    }
}

/// An address where nothing answers, not even with a no, and what keeps it like that.
#[cfg(target_os = "linux")]
async fn silence() -> (String, impl Send) {
    let full = full().await;
    (full.0.local_addr().unwrap().to_string(), full)
}

/// A Mac has only one of the addresses that lead back to it.
#[cfg(target_os = "macos")]
async fn silence() -> (String, impl Send) {
    ("127.0.0.2:9".into(), ())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_gone_is_found_out_as_fast_with_an_early_connection() {
    let key = GroupKey::generate();
    let (addr, _keep) = silence().await;
    // How long the clip takes to be ready: next to nothing, and as long as the early connection.
    for ready in [50, 2_800] {
        let (a, b) = pair(&key).await;
        a.node.state.lock().unwrap().peers.values_mut().for_each(|p| p.info.addr = addr.clone());
        a.node.get_ready();
        tokio::time::sleep(Duration::from_millis(ready)).await;
        let start = std::time::Instant::now();
        assert!(a.copy("for later").await[0].is_err());
        let took = start.elapsed().as_secs_f64();
        assert!((2.9..5.0).contains(&took), "{took} s");
        assert!(!a.sees_online(&b));
        // It gets the clip as soon as it is back.
        b.greet(&a).await;
        assert_eq!(b.text().as_deref(), Some("for later"));
        assert!(a.sees_online(&b));
    }
}

const FILES: &str = "X-TailClip-Accept: deflate, file=1000";

#[tokio::test(flavor = "multi_thread")]
async fn a_small_file_comes_with_its_clip() {
    let key = GroupKey::generate();
    let (mut a, b) = pair(&key).await;
    let mut events = b.node.events.subscribe();
    let clip = a.file("small.pdf", b"small");
    assert_eq!(a.push(clip.clone()).await, [Ok(true)]);
    a.sleep().await;
    let blobs = b.dir.join("blobs");
    while !matches!(events.try_recv(), Ok(Event::Received(_))) {}
    let got = b.node.local_blob(&clip, &blobs).expect("here before anyone asks");
    assert_eq!(std::fs::read(got).unwrap(), b"small");
    assert!(b.fetch(&clip).await.is_some());
    assert!(b.sees_online(&a), "nobody was asked for it");

    // Given to one device alone, too.
    a.wake().await;
    let clip = a.file("given.pdf", b"given");
    let (n, to, c) = (Arc::clone(&a.node), b.node.me().id, clip.clone());
    tokio::task::spawn_blocking(move || n.give(&to, c)).await.unwrap().unwrap();
    assert!(b.node.newest().unwrap().to.is_some() && b.node.local_blob(&clip, &blobs).is_some());

    // They count like any other that was received.
    for i in 0..KEEP_BLOBS + 5 {
        a.push(a.file("many.txt", format!("file {i}").as_bytes())).await;
    }
    assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), KEEP_BLOBS);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_small_file_that_is_new_goes_along_to_who_takes_it() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let (_, device) = fake(&a, vec![answer("200 OK", &[FILES], TAKEN); 8]).await;
    a.copy("so that it says what it takes").await;
    let fits = a.file("fits", &[b'a'; 1000]);
    a.push(fits.clone()).await;
    a.push(a.node.new_clip_again(fits.clone())).await;
    a.push(a.file("the same", &[b'a'; 1000])).await;
    a.push(a.file("too large", &[b'b'; 1001])).await;
    a.push(a.file("empty", b"")).await;
    let changed = a.file("changed", b"as it was");
    std::fs::write(a.dir.join("changed"), b"as it is!").unwrap();
    let later = std::time::SystemTime::now() + Duration::from_secs(5);
    std::fs::File::options().write(true).open(a.dir.join("changed")).unwrap().set_modified(later).unwrap();
    a.push(changed).await;
    // One that came from another device before.
    let theirs = Clip { id: "x".into(), origin: "b".into(), stamp: u64::MAX / 2, sha256: sha256_hex(b"received"), size: 8, ..fits.clone() };
    ask(&a, "POST /v1/clip", &["X-TailClip-File: 8"], &[&serde_json::to_vec(&theirs).unwrap()[..], b"received"].concat()).await;
    a.push(a.file("received", b"received")).await;

    let sent = device.await.unwrap();
    let along: Vec<_> = sent.iter().map(|(head, _)| header_of(head, "x-tailclip-file")).collect();
    assert_eq!(along, [None, Some("1000".into()), None, None, None, None, None, None]);
    let (head, body) = &sent[1];
    assert!(body.ends_with(&[b'a'; 1000]) && header_of(head, "x-tailclip-encoding").is_none());
    assert_eq!(serde_json::from_slice::<Clip>(&body[..body.len() - 1000]).unwrap(), fits);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clip_whose_file_isnt_wanted_after_all_goes_without() {
    // An empty answer is a connection that ends without one.
    for (status, again) in [("400 Bad Request", true), ("422 Unprocessable Entity", true), ("", true), ("413 Payload Too Large", false), ("401 Unauthorized", false), ("500 Internal Server Error", false)] {
        for early in [false, true] {
            let a = Device::start(&GroupKey::generate(), "A").await;
            let first = if status.is_empty() { vec![] } else { answer(status, &[], b"") };
            let mut answers = vec![answer("200 OK", &[FILES], TAKEN), first];
            answers.extend(again.then(|| answer("200 OK", &[], TAKEN)));
            let (_, device) = fake(&a, answers).await;
            a.copy("first").await;
            let clip = a.file("small", b"small");
            if early {
                a.node.get_ready();
            }
            let done = a.push(clip.clone()).await;
            assert_eq!(done[0].is_ok(), again, "{status}: {done:?}");
            let sent = tokio::time::timeout(Duration::from_secs(5), device).await.expect("asked too rarely").unwrap();
            assert_eq!(header_of(&sent[1].0, "x-tailclip-file").as_deref(), Some("5"));
            if again {
                assert_eq!(header_of(&sent[2].0, "x-tailclip-file"), None);
                assert_eq!(serde_json::from_slice::<Clip>(&sent[2].1).unwrap(), clip);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_comes_along_is_kept_only_if_all_is_right() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let blobs = a.dir.join("blobs");
    let files = || std::fs::read_dir(&blobs).map_or(0, |d| d.count());
    let file: &[u8] = b"a file";
    let clip = |stamp, sha: &str, size| Clip { id: format!("{stamp}"), origin: "b".into(), origin_name: "B".into(), stamp, kind: "file".into(), text: None, name: Some("x".into()), sha256: sha.into(), size, ..Clip::text(String::new()) };
    let send = async |path: &str, c: &Clip, headers: &[&str], file: &[u8]| {
        let (head, _) = ask(&a, path, headers, &[&serde_json::to_vec(c).unwrap(), file].concat()).await;
        head[9..12].parse::<u16>().unwrap()
    };
    let right = sha256_hex(file);

    // Not a number, or more than there is: turned down, and nothing is taken.
    for count in ["", "x", "-1", "+6", "6.0", "100000", "99999999999999999999999"] {
        assert_eq!(send("POST /v1/clip", &clip(5, &right, 6), &[&format!("X-TailClip-File: {count}")], file).await, 400, "{count:?}");
    }
    assert_eq!(send("POST /v1/clip", &clip(5, &right, 6), &["X-TailClip-File: 6", PACKED], file).await, 400, "nothing here is packed");
    assert!(send("POST /v1/clip", &clip(5, &right, 6), &["X-TailClip-File: 5"], file).await >= 400, "the JSON has a byte too many");
    assert_eq!((a.node.newest(), files()), (None, 0));

    // Another file than the clip's: the clip is taken, and what came is not.
    let six = "X-TailClip-File: 6";
    for (i, (sha, size)) in [(sha256_hex(b"other!"), 6), (right.clone(), 7), ("../../../escaped".into(), 6)].into_iter().enumerate() {
        let c = clip(10 + i as u64, &sha, size);
        assert_eq!(send("POST /v1/clip", &c, &[six], file).await, 200);
        assert_eq!((a.node.newest().unwrap().stamp, files()), (c.stamp, 0));
        assert_eq!(send("POST /v1/give", &Clip { id: format!("given {i}"), ..c }, &[six], file).await, 200);
        assert_eq!(files(), 0);
    }
    // More than it takes, or none at all.
    for most in [5, 0] {
        a.node.take_files(most, &blobs);
        let stamp = a.node.newest().unwrap().stamp + 1;
        assert_eq!(send("POST /v1/clip", &clip(stamp, &right, 6), &[six], file).await, 200);
        assert_eq!((a.node.newest().unwrap().stamp, files()), (stamp, 0));
    }
    // One that came too late, and one from a stranger.
    a.node.take_files(6, &blobs);
    assert_eq!(send("POST /v1/clip", &clip(1, &right, 6), &[six], file).await, 200);
    let json = serde_json::to_vec(&clip(100, &right, 6)).unwrap();
    let head = format!("POST /v1/clip HTTP/1.1\r\nHost: a\r\nX-TailClip-Key: wrong\r\nContent-Type: application/json\r\n{six}\r\nContent-Length: {}\r\n\r\n", json.len() + 6);
    assert_eq!(answer_to(a.addr, &[head.as_bytes(), &json, file].concat()).await, Some(401));
    assert_eq!(files(), 0);

    let good = clip(101, &right, 6);
    assert_eq!(send("POST /v1/clip", &good, &[six], file).await, 200);
    assert_eq!(std::fs::read(a.node.local_blob(&good, &blobs).unwrap()).unwrap(), file);
    assert_eq!(files(), 1);
}

/// The next connection that something is asked on. Of two that are made at once for a clip, one is
/// closed unused.
async fn next_request(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String, Vec<u8>) {
    loop {
        let (mut s, _) = listener.accept().await.unwrap();
        if s.peek(&mut [0]).await.is_ok_and(|n| n > 0) {
            let (head, body) = read_request(&mut s).await;
            return (s, head, body);
        }
    }
}

/// The same, after an answer to everyone who only asks whether the device is still there.
async fn next_clip(listener: &tokio::net::TcpListener, headers: &[&str]) -> (tokio::net::TcpStream, String, Vec<u8>) {
    use tokio::io::AsyncWriteExt;
    loop {
        let (mut s, head, body) = next_request(listener).await;
        if !head.starts_with("get /v1/hello ") {
            return (s, head, body);
        }
        s.write_all(&answer("200 OK", headers, b"{}")).await.unwrap();
    }
}

/// Reads a request, the head in lower case and the body.
async fn read_request(s: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
    use tokio::io::AsyncReadExt;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(s.read_u8().await.unwrap());
    }
    let head = String::from_utf8(head).unwrap().to_lowercase();
    let mut body = vec![0; header_of(&head, "content-length").map_or(0, |n| n.parse().unwrap())];
    s.read_exact(&mut body).await.unwrap();
    (head, body)
}

/// On a slow connection, the file takes longer than anyone waits for an answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_clip_whose_file_takes_too_long_goes_without_it() {
    use tokio::io::AsyncWriteExt;
    const LARGE: &str = "X-TailClip-Accept: deflate, file=1000000";
    let tries = [false, true].map(|given| {
        tokio::spawn(async move {
            let a = Device::start(&GroupKey::generate(), "A").await;
            let listener = known(&a).await;
            let answer_next = async |headers: &[&str]| {
                let (mut s, head, body) = next_clip(&listener, headers).await;
                s.write_all(&answer("200 OK", headers, TAKEN)).await.unwrap();
                (head, body)
            };
            let send = async |clip: &Clip| {
                if !given {
                    return a.push(clip.clone()).await[0].clone().map(drop);
                }
                let (n, c) = (Arc::clone(&a.node), clip.clone());
                tokio::task::spawn_blocking(move || n.give("fake", c)).await.unwrap()
            };
            let _ = tokio::join!(a.copy("so that it says what it takes"), answer_next(&[LARGE]));

            let clip = a.file("small", &[7; 900_000]);
            let (done, _) = tokio::join!(send(&clip), async {
                let (mut slow, _) = listener.accept().await.unwrap();
                assert_eq!(header_of(&read_request(&mut slow).await.0, "x-tailclip-file").as_deref(), Some("900000"));
                let (head, body) = tokio::time::timeout(Duration::from_secs(10), answer_next(&[LARGE])).await.expect("a second try");
                assert_eq!(header_of(&head, "x-tailclip-file"), None);
                assert_eq!(serde_json::from_slice::<Clip>(&body).unwrap().sha256, clip.sha256);
            });
            assert_eq!(done, Ok(()));
            assert!(a.node.state.lock().unwrap().peers["fake"].online);

            // Nobody waits for that a second time.
            let next = a.file("next", b"next");
            let (done, (head, _)) = tokio::join!(send(&next), answer_next(&[LARGE]));
            assert_eq!((done, header_of(&head, "x-tailclip-file")), (Ok(()), None));
        })
    });
    for t in tries {
        t.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_packed_file_that_never_ends_is_given_up() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let clip = a.file("small", b"small");
    std::fs::remove_file(a.dir.join("small")).unwrap();
    let listener = known(&a).await;
    // Blocks that hold nothing, at the start and after all of the file.
    for start in [&b""[..], b"\x00\x05\x00\xfa\xffsmall"] {
        let device = async {
            let (mut s, _) = listener.accept().await.unwrap();
            read_request(&mut s).await;
            s.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\n{PACKED}\r\n\r\n").as_bytes()).await.unwrap();
            s.write_all(start).await.unwrap();
            let empty = b"\x00\x00\x00\xff\xff".repeat(1_000);
            let mut sent = 0;
            while s.write_all(&empty).await.is_ok() {
                sent += empty.len();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            sent
        };
        let (got, _) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(a.fetch(&clip), device) }).await.expect("it ends");
        assert_eq!(got, None);
        assert_eq!(std::fs::read_dir(a.dir.join("blobs")).unwrap().count(), 0, "nothing of it is kept");
    }
}

/// As long ago as this many minutes.
fn age(path: &Path, minutes: u64) {
    let then = std::time::SystemTime::now() - Duration::from_secs(60 * minutes);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(then).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_newest_clips_keep_their_files_whatever_else_comes() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let blobs = a.dir.join("blobs");
    let send = async |path: &str, stamp, file: &str| {
        let clip = Clip { id: file.into(), origin: "b".into(), stamp, kind: "file".into(), text: None, sha256: sha256_hex(file.as_bytes()), size: file.len() as u64, ..Clip::text(String::new()) };
        ask(&a, path, &[&format!("X-TailClip-File: {}", file.len())], &[&serde_json::to_vec(&clip).unwrap()[..], file.as_bytes()].concat()).await;
        clip.sha256
    };
    // The newest came long ago, and many others were fetched since.
    let newest = blobs.join(send("POST /v1/clip", u64::MAX / 2, "the newest").await);
    age(&newest, 600);
    let others = || {
        for i in 0..KEEP_BLOBS + 5 {
            std::fs::write(blobs.join(format!("other {i}")), "x").unwrap();
            age(&blobs.join(format!("other {i}")), i as u64);
        }
    };
    others();
    let refused = send("POST /v1/clip", 1, "too old").await;
    assert!(newest.exists() && !blobs.join(refused).exists());
    assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), KEEP_BLOBS + 6, "nothing came, so nothing has to go");

    // For this device alone: the group's newest is still that one.
    let given = blobs.join(send("POST /v1/give", 1, "given").await);
    assert!(newest.exists() && given.exists());
    assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), KEEP_BLOBS);

    // Nor does one that is fetched push them out.
    age(&given, 600);
    others();
    let clip = b.file("fetched", b"fetched");
    assert_eq!(a.fetch(&clip).await, Some(blobs.join(&clip.sha256)));
    assert!(newest.exists() && given.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_sent_again_counts_as_new() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let blobs = b.dir.join("blobs");
    let old = a.file("old.pdf", b"old");
    let had = b.fetch(&old).await.expect("fetched");
    age(&had, 600);
    for i in 0..KEEP_BLOBS + 5 {
        std::fs::write(blobs.join(format!("other {i}")), "x").unwrap();
        age(&blobs.join(format!("other {i}")), i as u64 + 1);
    }
    // Copied again, and then something else comes.
    assert_eq!(b.fetch(&old).await, Some(had.clone()));
    b.push(b.node.new_clip_again(old)).await;
    let next = a.file("next.pdf", b"next");
    a.push(next.clone()).await;
    assert!(b.fetch(&next).await.is_some());
    assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), KEEP_BLOBS);
    assert!(had.exists(), "it is the last but one");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_copied_again_is_handed_out_as_long_as_a_new_one() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let clips: Vec<Clip> = (0..KEEP_BLOBS).map(|i| a.file(&format!("file {i}"), format!("file {i}").as_bytes())).collect();
    assert!(a.fetch(&clips[0]).await.is_some());
    a.file("next", b"next");
    let answers = async |c: &Clip| ask(&a, &format!("GET /v1/blob/{}", c.sha256), &[], b"").await.0;
    assert!(answers(&clips[0]).await.starts_with("http/1.1 200"), "it was copied again");
    assert!(answers(&clips[1]).await.starts_with("http/1.1 404"), "it is the oldest");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_has_only_just_come_is_not_cleared_out() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let blobs = a.dir.join("blobs");
    std::fs::create_dir_all(&blobs).unwrap();
    for i in 0..KEEP_BLOBS {
        let path = blobs.join(sha256_hex(&[i as u8]));
        std::fs::write(&path, [i as u8]).unwrap();
        a.node.new_file_clip("file", &path, "f".into(), String::new()).unwrap();
        age(&path, 600 - i as u64);
    }
    // Written, but its clip isn't made yet, when another file comes and room is made.
    let copied = blobs.join(sha256_hex(b"copied"));
    let fetched = blobs.join(sha256_hex(b"fetched"));
    std::fs::write(&fetched, "fetched").unwrap();
    std::fs::write(&copied, "copied").unwrap();
    a.node.prune(&blobs, &sha256_hex(b"fetched"));
    assert!(fetched.exists());
    assert!(copied.exists());
    assert_eq!(std::fs::read_dir(&blobs).unwrap().count(), KEEP_BLOBS);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_edited_right_after_it_was_read_isnt_the_copy() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let (_, device) = fake(&a, vec![answer("200 OK", &[FILES], TAKEN); 2]).await;
    a.copy("so that it says what it takes").await;
    let file = a.dir.join("notes.txt");
    std::fs::write(&file, "first").unwrap();
    age(&file, 5);
    let (sha, size) = sha256_file(&file).unwrap();
    std::fs::write(&file, "other").unwrap();
    let clip = a.node.new_clip_since(a.node.stamp_now(), Clip::file("file", "notes.txt".into(), "text/plain".into(), sha, size), Some(&file)).unwrap();
    assert_eq!(a.node.local_blob(&clip, &a.dir.join("blobs")), None);

    std::fs::write(&file, "first").unwrap();
    age(&file, 5);
    let (sha, size) = sha256_file(&file).unwrap();
    std::fs::write(&file, "other").unwrap();
    let clip = a.node.new_hashed_file_clip("file", &file, "notes.txt".into(), "text/plain".into(), sha, size);
    let (head, _) = ask(&a, &format!("GET /v1/blob/{}", clip.sha256), &[], b"").await;
    assert!(head.starts_with("http/1.1 404"), "{head}");
    a.push(clip).await;
    assert_eq!(header_of(&device.await.unwrap()[1].0, "x-tailclip-file"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hello_may_be_as_long_packed_as_it_may_be_plain() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let json = serde_json::json!({"me": {"id": "fake", "name": "Fake", "platform": "linux"}, "clock": 5, "newest": null, "peers": []}).to_string();
    let hello = |size: usize| [json.as_bytes(), &vec![b' '; size - json.len()]].concat();
    let (fits, too_long) = (hello(MAX_BODY + 65_536), hello(MAX_BODY + 65_537));
    let answers = vec![answer("200 OK", &[], &fits), answer("200 OK", &[PACKED], &deflate(&fits)), answer("200 OK", &[], &too_long), answer("200 OK", &[PACKED], &deflate(&too_long))];
    let (addr, device) = fake(&a, answers).await;
    for fits in [true, true, false, false] {
        let (n, addr) = (Arc::clone(&a.node), addr.clone());
        let done = tokio::task::spawn_blocking(move || n.greet(&addr)).await.unwrap();
        assert_eq!(done.is_ok(), fits, "{:?}", done.err());
    }
    device.await.unwrap();
}

/// Each file that is packed for someone takes a thread until it is read, and there are only so many.
#[tokio::test(flavor = "multi_thread")]
async fn slow_readers_leave_room_for_others() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let a = Device::start(&GroupKey::generate(), "A").await;
    // Digits pack to about half, which is still more than fits on the way.
    let mut x = 1u64;
    let data: Vec<u8> = (0..60_000_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            b'0' + (x % 10) as u8
        })
        .collect();
    let clip = a.file("digits.txt", &data);
    let ask_for_it = async || {
        let mut s = tokio::net::TcpStream::connect(a.addr).await.unwrap();
        s.write_all(format!("GET /v1/blob/{} HTTP/1.1\r\nHost: a\r\nX-TailClip-Key: {}\r\n{ACCEPT}\r\n\r\n", clip.sha256, a.node.token).as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(s.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap().to_lowercase();
        assert!(head.starts_with("http/1.1 200"), "{head}");
        (header_of(&head, "x-tailclip-encoding").is_some(), s)
    };
    let mut readers = vec![];
    for _ in 0..12 {
        readers.push(ask_for_it().await);
    }
    assert_eq!(readers.iter().map(|r| r.0).collect::<Vec<_>>(), [[true; 8].as_slice(), &[false; 4]].concat());
    // The next one gets a plain one, whole, and a packed one again once somebody is done.
    let (packed, mut s) = ask_for_it().await;
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.unwrap();
    assert!(!packed && all == data);
    drop(readers);
    for _ in 0..200 {
        if ask_for_it().await.0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("nothing is packed any more");
}

/// The key would go along.
#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_is_not_followed() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let clip = a.file("small", b"small");
    std::fs::remove_file(a.dir.join("small")).unwrap();
    let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to = format!("Location: http://{}/", elsewhere.local_addr().unwrap());
    for status in ["301 Moved Permanently", "302 Found", "303 See Other", "307 Temporary Redirect", "308 Permanent Redirect"] {
        let (addr, device) = fake(&a, vec![answer(status, &[&to], b""); 3]).await;
        let n = Arc::clone(&a.node);
        assert!(tokio::task::spawn_blocking(move || n.greet(&addr)).await.unwrap().is_err());
        assert!(a.copy("somewhere else").await[0].is_err());
        assert_eq!(a.fetch(&clip).await, None);
        tokio::time::timeout(Duration::from_secs(5), device).await.expect("three requests").unwrap();
    }
    assert!(nobody(&elsewhere).await);
}

/// Sends raw bytes to a device and returns the status it answers with, or None if it
/// hangs up without one.
async fn answer_to(addr: SocketAddr, request: &[u8]) -> Option<u16> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    // It may answer and hang up before all of a long request is out.
    let _ = s.write_all(request).await;
    let mut reply = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut reply)).await.expect("an answer or the end, not silence");
    std::str::from_utf8(reply.get(9..12)?).ok()?.parse().ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn nonsense_from_the_network_is_turned_away_and_harms_nothing() {
    // A panic in a release build closes the app, so none may happen, on whatever thread.
    static PANICKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICKED.store(true, std::sync::atomic::Ordering::SeqCst);
        usual(info);
    }));

    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let token = format!("X-TailClip-Key: {}", a.node.token);
    let request = |first: &str, headers: &[&str], body: &[u8]| {
        let mut r = format!("{first} HTTP/1.1\r\nHost: a\r\n").into_bytes();
        for h in headers {
            r.extend_from_slice(format!("{h}\r\n").as_bytes());
        }
        if !body.is_empty() {
            r.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        }
        r.extend_from_slice(b"\r\n");
        r.extend_from_slice(body);
        r
    };
    let json = "Content-Type: application/json";
    let clip = serde_json::to_vec(&a.node.newest().unwrap()).unwrap();

    // Without the group's key nothing is answered, whatever else is right.
    for headers in [&[][..], &["X-TailClip-Key:"], &["X-TailClip-Key: 0000000000000000000000000000000000000000000000000000000000000000"], &["X-TailClip-Key: \u{e9}"]] {
        assert_eq!(answer_to(a.addr, &request("GET /v1/hello", headers, b"")).await, Some(401), "{headers:?}");
        assert_eq!(answer_to(a.addr, &request("GET /v1/blob/abc", headers, b"")).await, Some(401), "{headers:?}");
        assert_eq!(answer_to(a.addr, &request("POST /v1/clip", &[headers, &[json]].concat(), &clip)).await, Some(401), "{headers:?}");
    }

    // Not HTTP, or more of it than anyone needs.
    let many: Vec<String> = (0..300).map(|i| format!("X-{i}: {i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).chain([token.as_str()]).collect();
    let huge = format!("X-Long: {}", "x".repeat(1 << 20));
    for raw in [
        b"\0\x01\x02\xff\r\n\r\n".to_vec(),
        b"hello\r\n\r\n".to_vec(),
        format!("GET /v1/hello HTTP/9.9\r\n{token}\r\n\r\n").into_bytes(),
        request(&format!("GET /v1/blob/{}", "a".repeat(200_000)), &[&token], b""),
        request("GET /v1/hello", &many, b""),
        request("GET /v1/hello", &[&huge, &token], b""),
        request("POST /v1/clip", &[&token, json, "Content-Length: -1"], b""),
        request("POST /v1/clip", &[&token, json, "Content-Length: 99999999999999999999999999"], b""),
        request("POST /v1/clip", &[&token, json, "Transfer-Encoding: chunked"], b"zz\r\nnot a chunk\r\n"),
    ] {
        let status = answer_to(a.addr, &raw).await;
        assert!(status.is_none_or(|s| (400..600).contains(&s)), "{status:?} to {:?}", String::from_utf8_lossy(&raw[..raw.len().min(60)]));
    }

    // The right key, and requests that make no sense.
    for (first, expected) in [
        ("GET /nothing", 404),
        ("GET /v1/blob/", 404),
        ("GET /v1/blob/not-a-hash", 404),
        ("GET /v1/blob/..%2f..%2f..%2fetc%2fpasswd", 404),
        ("GET /v1/blob/0000000000000000000000000000000000000000000000000000000000000000", 404),
        ("GET /v1/blob/%ff%fe", 400),
        ("POST /v1/hello", 405),
        ("GET /v1/clip", 405),
        ("DELETE /v1/newest", 405),
    ] {
        assert_eq!(answer_to(a.addr, &request(first, &[&token], b"")).await, Some(expected), "{first}");
    }

    // Clips that aren't clips.
    let deep = "[".repeat(200_000);
    let bodies: [&[u8]; 17] = [
        b"{",
        b"[]",
        b"null",
        b"\"text\"",
        b"{}",
        br#"{"id":"x","origin":"o","origin_name":"O","kind":"text","text":"no stamp","size":8,"sha256":"","created_at":""}"#,
        br#"{"id":"x","origin":"o","origin_name":"O","stamp":-1,"kind":"text","text":"t","size":1,"sha256":"","created_at":""}"#,
        br#"{"id":"x","origin":"o","origin_name":"O","stamp":1e400,"kind":"text","text":"t","size":1,"sha256":"","created_at":""}"#,
        br#"{"id":"x","origin":"o","origin_name":"O","stamp":1.5,"kind":"text","text":"t","size":1,"sha256":"","created_at":""}"#,
        br#"{"id":"x","origin":"o","origin_name":"O","stamp":"9999999999999","kind":"text","text":"t","size":1,"sha256":"","created_at":""}"#,
        br#"{"id":"x","origin":"o","origin_name":"O","stamp":99999999999999999999999999,"kind":"text","text":"t","size":1,"sha256":"","created_at":""}"#,
        br#"{"id":"x","origin":"o","origin_name":"O","stamp":9999999999999,"kind":"text","text":5,"size":1,"sha256":"","created_at":""}"#,
        br#"{"id":"x","origin":"o","origin_name":"O","stamp":9999999999999,"kind":"text","text":"t","size":-1,"sha256":"","created_at":""}"#,
        br#"{"id":["x"],"origin":{},"origin_name":null,"stamp":9999999999999,"kind":7,"size":1,"sha256":"","created_at":""}"#,
        b"{\"id\":\"\xff\xfe\",\"origin\":\"o\",\"origin_name\":\"O\",\"stamp\":9999999999999,\"kind\":\"text\",\"text\":\"t\",\"size\":1,\"sha256\":\"\",\"created_at\":\"\"}",
        b"{\"id\":\"\\ud800\",\"origin\":\"o\",\"origin_name\":\"O\",\"stamp\":9999999999999,\"kind\":\"text\",\"text\":\"t\",\"size\":1,\"sha256\":\"\",\"created_at\":\"\"}",
        deep.as_bytes(),
    ];
    for body in bodies {
        let status = answer_to(a.addr, &request("POST /v1/clip", &[&token, json], body)).await;
        assert!(status.is_some_and(|s| (400..500).contains(&s)), "{status:?} to {:?}", String::from_utf8_lossy(&body[..body.len().min(80)]));
    }
    assert_eq!(answer_to(a.addr, &request("POST /v1/clip", &[&token, json], b"")).await.map(|s| s / 100), Some(4));
    assert_eq!(answer_to(a.addr, &request("POST /v1/clip", &[&token], &clip)).await, Some(415), "not said to be JSON");
    // More than a device accepts: said up front, or sent piece by piece without a length.
    assert_eq!(answer_to(a.addr, &request("POST /v1/clip", &[&token, json, "Content-Length: 17000000"], b"")).await, Some(413));
    let mut pieces = request("POST /v1/clip", &[&token, json, "Transfer-Encoding: chunked"], b"");
    for _ in 0..17 {
        pieces.extend_from_slice(b"100000\r\n");
        pieces.extend_from_slice(&vec![b' '; 1 << 20]);
        pieces.extend_from_slice(b"\r\n");
    }
    pieces.extend_from_slice(b"0\r\n\r\n");
    let status = answer_to(a.addr, &pieces).await;
    assert!(status.is_none_or(|s| s == 413), "{status:?}");

    // Callers that say odd things about themselves are answered, and not remembered.
    let b64 = |s: &str| {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s)
    };
    let mine = a.node.me().id;
    for peer in [
        "!!! not base64 !!!".to_string(),
        b64("not JSON"),
        b64(r#"{"id":5}"#),
        b64(r#"{"id":"","name":"Nobody","platform":"linux","addr":"127.0.0.1:1","version":"1"}"#),
        b64(&format!(r#"{{"id":"{mine}","name":"Me too","platform":"linux","addr":"127.0.0.1:1","version":"1"}}"#)),
        b64(&format!(r#"{{"id":"c","name":"{}","platform":"linux","addr":"","version":"1"}}"#, "n".repeat(50_000))),
    ] {
        let header = format!("X-TailClip-Peer: {peer}");
        assert_eq!(answer_to(a.addr, &request("GET /v1/hello", &[&token, &header], b"")).await, Some(200), "{:?}", &peer[..peer.len().min(40)]);
    }

    // After all that: the same peer, the same clip, and the next one arrives as ever.
    let known: Vec<String> = a.node.state.lock().unwrap().peers.keys().cloned().collect();
    assert_eq!(known, [b.node.me().id]);
    assert_eq!(a.text().as_deref(), Some("first"));
    assert_eq!(b.copy("and still syncing").await, [Ok(true)]);
    assert_eq!(a.text().as_deref(), Some("and still syncing"));
    assert!(!PANICKED.load(std::sync::atomic::Ordering::SeqCst), "something panicked");
}

/// A clip as another device sends it, with these fields instead of the usual ones.
fn clip_with(change: impl FnOnce(&mut Clip)) -> Clip {
    let mut c = Clip { id: uuid::Uuid::new_v4().to_string(), origin: "zz".into(), origin_name: "Z".into(), stamp: tick(0), ..Clip::text("from Z".into()) };
    change(&mut c);
    c
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clock_at_its_end_stays_there() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    a.node.accept(clip_with(|c| c.stamp = u64::MAX), "received");
    a.node.accept_given(clip_with(|c| c.text = Some("for A".into())));
    assert_eq!(a.text().as_deref(), Some("for A"));
    assert_eq!(a.node.state.lock().unwrap().clock, u64::MAX);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_handed_on_whatever_its_type_says() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let data = b"a file".to_vec();
    let sha = a.file("file", &data).sha256;
    for (mime, said) in [("image/png", "image/png"), ("image/png\r\nX-More: 1", "image/pngx-more: 1"), ("\n", "application/octet-stream")] {
        let clip = Clip::file("file", "file".into(), mime.into(), sha.clone(), data.len() as u64);
        assert!(a.node.accept(clip_with(|c| *c = Clip { stamp: a.node.stamp_now() + 1, origin: "zz".into(), ..clip }), "received"));
        let (head, body) = ask(&a, &format!("GET /v1/blob/{sha}"), &[], b"").await;
        assert!(head.starts_with("http/1.1 200 ") && body == data, "{mime:?}: {head}");
        assert_eq!(header_of(&head, "content-type").as_deref(), Some(said));
        assert_eq!(header_of(&head, "x-more"), None);
    }
}

/// B has moved, and C is where it was. D hasn't heard of that, and names B's old address.
#[tokio::test(flavor = "multi_thread")]
async fn old_news_doesnt_put_two_devices_at_one_address() {
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let (c, d) = (Device::start(&key, "C").await, Device::start(&key, "D").await);
    a.greet(&c).await;
    let info = PeerInfo { addr: c.addr.to_string(), ..b.node.me() };
    d.node.state.lock().unwrap().peers.insert(info.id.clone(), Peer { info, online: false, lost: None });
    a.greet(&d).await;
    assert_eq!(a.copy("for everyone").await, [Ok(true), Ok(true), Ok(true)]);
    for other in [&b, &c, &d] {
        assert_eq!(other.text().as_deref(), Some("for everyone"), "{}", other.node.me().name);
        assert!(a.sees_online(other));
    }
}

/// B was set up from a copy of A's disk, and both go on: they have one ID between them.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_of_a_device_becomes_one_of_its_own() {
    let key = GroupKey::generate();
    let (mut a, c) = pair(&key).await;
    a.sleep().await;
    a.node.flush();
    let mut b = Device::start(&key, "B").await;
    b.sleep().await;
    // What it saves itself comes before the copy.
    b.node.flush();
    std::fs::copy(a.dir.join("state.json"), b.dir.join("state.json")).unwrap();
    b.node = Device::open(&b.dir, &key, "B".into());
    b.wake().await;
    a.wake().await;
    let was = a.node.me().id;
    assert_eq!(b.node.me().id, was);

    // As a round does, which finds a device it doesn't know.
    b.greet(&a).await;
    assert_ne!(b.node.me().id, was);
    assert_eq!(a.node.me().id, was, "one of them keeps it");
    assert!(a.sees_online(&b) && b.sees_online(&a));
    b.catch_up().await;
    for (from, text) in [(&a, "from A"), (&b, "from B"), (&c, "from C")] {
        assert_eq!(from.copy(text).await, [Ok(true), Ok(true)]);
        for other in [&a, &b, &c] {
            assert_eq!(other.text().as_deref(), Some(text));
        }
    }
    // For good, and saying hello to itself is no reason.
    let id = b.node.me().id;
    b.restart(&key).await;
    b.greet(&b).await;
    assert_eq!(b.node.me().id, id);
}

/// Real requests and answers with something broken in them, in ways nobody thought of. The same
/// ones each time; with TAILCLIP_FUZZ_ROUNDS there are more of them.
#[tokio::test(flavor = "multi_thread")]
async fn whatever_is_broken_on_the_way_harms_nothing() {
    static PANICKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICKED.store(true, std::sync::atomic::Ordering::SeqCst);
        usual(info);
    }));
    let rounds = std::env::var("TAILCLIP_FUZZ_ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(100);

    let key = GroupKey::generate();
    let (a, b) = (Device::start(&key, "A").await, Device::start(&key, "B").await);
    let data = long_text().into_bytes();
    let file = a.file("secret name", &data);
    let named = |c: &mut Clip| (c.kind, c.text, c.name, c.size, c.sha256) = ("file".into(), None, Some("../x".into()), data.len() as u64, sha256_hex(&data));
    let me = |id: &str| {
        use base64::Engine;
        let info = PeerInfo { id: id.into(), name: "F".into(), platform: "linux".into(), addr: "127.0.0.1:1".into(), version: String::new() };
        format!("X-TailClip-Peer: {}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&info).unwrap()))
    };
    let request = |first: &str, headers: &[&str], body: &[u8]| {
        let headers: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
        [format!("{first} HTTP/1.1\r\nHost: a\r\nX-TailClip-Key: {}\r\n{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n", a.node.token, me("fuzz"), body.len()).as_bytes(), body].concat()
    };
    let json = |c: &Clip| serde_json::to_vec(c).unwrap();
    let with_file = clip_with(named);
    let along = format!("X-TailClip-File: {}", data.len());
    let requests = [
        request("GET /v1/hello", &[ACCEPT, "X-TailClip-Have: 5-zz"], b""),
        request(&format!("GET /v1/blob/{}", file.sha256), &[ACCEPT, "Range: bytes=100-"], b""),
        request("POST /v1/clip", &[], &json(&clip_with(|_| ()))),
        request("POST /v1/clip", &[PACKED], &deflate(&json(&clip_with(|_| ())))),
        request("POST /v1/clip", &[&along], &[&json(&with_file)[..], &data].concat()),
        request("POST /v1/give", &[&along], &[&json(&with_file)[..], &data].concat()),
    ];
    // Without addresses: a broken one could be somebody's.
    let info = |id: &str| PeerInfo { id: id.into(), addr: String::new(), ..b.node.me() };
    let hello = Hello { me: info("q"), clock: 5, newest: Some(clip_with(|_| ())), peers: vec![info("p")] };
    let hello = serde_json::to_vec(&hello).unwrap();
    let answers = [
        answer("200 OK", &[ACCEPT], &hello),
        answer("200 OK", &[ACCEPT, PACKED], &deflate(&hello)),
        answer("200 OK", &["X-TailClip-Accept: deflate, file=1000000"], &serde_json::to_vec(&PushReply { accepted: false, newest: Some(clip_with(|_| ())) }).unwrap()),
        answer("200 OK", &[], &data),
        answer("200 OK", &[PACKED], &deflate(&data)),
        answer("206 Partial Content", &["Content-Range: bytes 1000-99999/200000"], &data[1000..]),
    ];

    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as usize % n.max(1)
    };
    let odd: [&[u8]; 22] = [b"\r\n", b"\r\n\r\n", b"\0", b"\xff\xfe", b"-1", b"0", b"18446744073709551615", b"99999999999999999999", b"X-TailClip-File: 7\r\n", b"X-TailClip-Encoding: deflate\r\n",
        b"X-TailClip-Encoding: br\r\n", b"Transfer-Encoding: chunked\r\n", b"Content-Length: 5\r\n", b"Range: bytes=18446744073709551615-\r\n", b"X-TailClip-Have: 1-\r\n", b"null", b"\"", b"{", b"../../", b"\\u0000", b"\\ud800", b"HTTP/1.1 100 Continue\r\n\r\n"];
    let mut broken = |whole: &Vec<u8>| {
        let mut all = whole.to_vec();
        let head = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        for _ in 0..1 + below(3) {
            // Mostly the head and the start of the body: that is where a byte matters.
            let most = if below(4) == 0 { all.len() } else { all.len().min(head + 400) };
            let at = below(most);
            let to = all.len().min(at + 1 + below(30));
            match below(6) {
                0 => all.truncate(at),
                1 => drop(all.drain(at..to)),
                2 => drop(all.splice(at..at, all[at..to].to_vec())),
                3 => drop(all.splice(at..at, odd[below(odd.len())].to_vec())),
                4 => drop(all.splice(at..to, odd[below(odd.len())].to_vec())),
                _ if at < all.len() => all[at] ^= 1 << below(8),
                _ => {}
            }
        }
        all
    };

    let bad: Vec<Vec<u8>> = (0..rounds).flat_map(|_| requests.iter().map(&mut broken).collect::<Vec<_>>()).collect();
    let mut understood = 0;
    // Several at once: some wait for more that never comes.
    for some in bad.chunks(60) {
        let replies = some.iter().map(|bad| tokio::spawn(exchange(a.addr, bad.clone()))).collect::<Vec<_>>();
        for (bad, reply) in some.iter().zip(replies) {
            let good = reply.await.unwrap().starts_with(b"HTTP/1.1 2");
            // Whoever gets anything out of it has said the key.
            let knows = bad.windows(64).any(|w| w == a.node.token.as_bytes());
            assert!(knows || !good, "{:?}", String::from_utf8_lossy(&bad[..bad.len().min(400)]));
            understood += usize::from(good);
        }
    }
    // Broken enough to matter, and not so broken that nobody looks at the rest.
    assert!((rounds / 2..rounds * 5).contains(&understood), "{understood} of {} requests were understood", bad.len());

    for _ in 0..rounds {
        for (i, whole) in answers.iter().enumerate() {
            b.node.state.lock().unwrap().peers.clear();
            let (addr, device) = fake(&b, vec![broken(whole)]).await;
            let (n, f, dir) = (Arc::clone(&b.node), file.clone(), b.dir.join("blobs"));
            tokio::task::spawn_blocking(move || match i {
                0 | 1 => drop(n.greet(&addr)),
                2 => drop(n.give("fake", Clip::text("for one".into()))),
                _ => drop(n.fetch_blob(&f, &dir)),
            })
            .await
            .unwrap();
            device.abort();
        }
    }
    // Nothing half done is left, and both go on as before.
    assert!(!PANICKED.load(std::sync::atomic::Ordering::SeqCst), "something panicked");
    for d in [&a, &b] {
        for f in std::fs::read_dir(d.dir.join("blobs")).into_iter().flatten().flatten() {
            let name = f.file_name().into_string().unwrap();
            assert!(name.ends_with(".part") || sha256_file(&f.path()).unwrap().0 == name, "{name}");
        }
        assert!(d.node.newest().is_none_or(|c| c.kind != "text" || c.text.is_some()));
        d.node.state.lock().unwrap().peers.clear();
    }
    a.greet(&b).await;
    a.node.state.lock().unwrap().peers.retain(|id, _| *id == b.node.me().id);
    assert_eq!(a.copy("still here").await, [Ok(true)]);
    assert_eq!(b.text().as_deref(), Some("still here"));
}

/// Sends raw bytes, says that this is all if no answer comes, and returns whatever does.
async fn exchange(addr: SocketAddr, request: Vec<u8>) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let begin = std::time::Instant::now();
    let mut s = loop {
        // By itself, Linux tries for over two minutes.
        let tried = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect(addr)).await;
        match tried.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into())) {
            // Each connection keeps its port for a while after its end, and there are only so many.
            // A computer that is busy enough doesn't get to one in time.
            Err(e) if matches!(e.kind(), std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::TimedOut) && begin.elapsed() < Duration::from_secs(90) => {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            s => break s.unwrap(),
        }
    };
    let _ = s.write_all(&request).await;
    let mut reply = Vec::new();
    if tokio::time::timeout(Duration::from_millis(300), s.read_to_end(&mut reply)).await.is_ok() {
        return reply;
    }
    let _ = s.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut reply)).await.expect("an answer or the end, not silence");
    reply
}

/// A slow connection takes a little now and then, which mustn't start the wait again.
#[tokio::test(flavor = "multi_thread")]
async fn a_clip_waits_5_seconds_at_most_for_its_file() {
    let tries = [(false, None), (true, None), (false, Some(20_000)), (true, Some(200_000))].map(|(early, pace)| {
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let a = Device::start(&GroupKey::generate(), "A").await;
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket.set_recv_buffer_size(16_384).unwrap();
            socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
            let listener = socket.listen(8).unwrap();
            let info = PeerInfo { id: "slow".into(), name: "Slow".into(), platform: "linux".into(), addr: listener.local_addr().unwrap().to_string(), version: String::new() };
            a.node.state.lock().unwrap().peers.insert(info.id.clone(), Peer { info, online: true, lost: None });
            let taken = async |headers: &[&str]| {
                let (mut s, head, _) = next_clip(&listener, headers).await;
                s.write_all(&answer("200 OK", headers, TAKEN)).await.unwrap();
                head
            };
            let _ = tokio::join!(a.copy("so that it says what it takes"), taken(&["X-TailClip-Accept: file=1000000"]));

            let clip = a.file("small", &[7; 1_000_000]);
            if early {
                a.node.get_ready();
            }
            let (done, waited) = tokio::join!(a.push(clip), async {
                let mut slow = loop {
                    let (s, _) = listener.accept().await.unwrap();
                    if s.peek(&mut [0]).await.is_ok_and(|n| n > 0) {
                        break s;
                    }
                };
                let since = std::time::Instant::now();
                let reading = tokio::spawn(async move {
                    let mut piece = vec![0; pace.unwrap_or(1) / 20];
                    while pace.is_none() || slow.read(&mut piece).await.is_ok_and(|n| n > 0) {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                });
                let head = taken(&[]).await;
                assert_eq!(header_of(&head, "x-tailclip-file"), None);
                reading.abort();
                since.elapsed()
            });
            assert_eq!(done, [Ok(true)]);
            // Without the limit, it is 50 s or more. macOS sometimes starts the time limit of a write that is
            // stuck once more, when a last bit of it gets away, and a busy computer takes its time.
            assert!(waited > Duration::from_secs(4) && waited < Duration::from_secs(20), "{waited:?} for early {early}, {pace:?}");
        })
    });
    for t in tries {
        t.await.unwrap();
    }
}

const SMALL_FILES: &str = "X-TailClip-Accept: deflate, file=1000000";

/// Whether `a` shows the "fake" device as online.
fn shown(a: &Device) -> bool {
    a.node.state.lock().unwrap().peers["fake"].online
}

/// Until `a` shows it as offline.
async fn until_lost(a: &Device) -> Duration {
    let since = std::time::Instant::now();
    while shown(a) {
        assert!(since.elapsed() < Duration::from_secs(30), "still shown as online");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    since.elapsed()
}

/// A text that takes a while even though it packs well, to a device that says it can unpack.
async fn a_long_text_for(a: &Device, listener: &tokio::net::TcpListener) -> Clip {
    use tokio::io::AsyncWriteExt;
    let _ = tokio::join!(a.copy("so that it says what it takes"), async {
        next_clip(listener, &[SMALL_FILES]).await.0.write_all(&answer("200 OK", &[SMALL_FILES], TAKEN)).await.unwrap();
    });
    a.node.new_text_clip("a long text ".repeat(250_000))
}

/// It is shown long before the transfer is given up, which goes on once the device is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_goes_silent_over_something_long_is_offline_until_it_goes_on() {
    use tokio::io::AsyncWriteExt;
    let text = tokio::spawn(async {
        let a = Device::start(&GroupKey::generate(), "A").await;
        let listener = known(&a).await;
        let clip = a_long_text_for(&a, &listener).await;
        let (done, ()) = tokio::join!(a.push(clip), async {
            let (mut s, _, _) = next_request(&listener).await;
            // The listener takes the call that asks for it, and nobody answers.
            let took = until_lost(&a).await;
            assert!(took > Duration::from_secs(5), "{took:?} is no more than a slow connection takes");
            s.write_all(&answer("200 OK", &[SMALL_FILES], TAKEN)).await.unwrap();
        });
        assert_eq!(done, [Ok(true)]);
        assert!(shown(&a));
    });
    let file = tokio::spawn(async {
        let a = Device::start(&GroupKey::generate(), "A").await;
        let listener = known(&a).await;
        let data = [7; 200_000];
        let clip = clip_with(|c| (c.kind, c.text, c.name, c.size, c.sha256) = ("file".into(), None, Some("x".into()), data.len() as u64, sha256_hex(&data)));
        let (n, dir) = (Arc::clone(&a.node), a.dir.join("blobs"));
        let fetched = tokio::task::spawn_blocking(move || n.fetch_blob(&clip, &dir));
        let (mut s, _, _) = next_request(&listener).await;
        let all = answer("200 OK", &[], &data);
        s.write_all(&all[..100_000]).await.unwrap();
        let took = until_lost(&a).await;
        assert!(took > Duration::from_secs(5), "{took:?} is no more than a slow connection takes");
        s.write_all(&all[100_000..]).await.unwrap();
        assert_eq!(std::fs::read(fetched.await.unwrap().expect("the file")).unwrap(), data);
        assert!(shown(&a));
    });
    text.await.unwrap();
    file.await.unwrap();
}

/// The connection is full of a clip, so that even a short answer takes seconds.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_only_slow_stays_online() {
    use tokio::io::AsyncWriteExt;
    /// Answers hellos after 2.5 s for as long, and says whether it was shown as online all the time.
    async fn slowly(a: &Device, listener: &tokio::net::TcpListener, time: Duration) -> bool {
        let (until, mut always) = (tokio::time::Instant::now() + time, true);
        let mut asked: Option<(tokio::net::TcpStream, tokio::time::Instant)> = None;
        // Kept from one look to the next, or one that has only just connected would be hung up on.
        let mut next = Box::pin(next_request(listener));
        while tokio::time::Instant::now() < until {
            if let Ok((s, head, _)) = tokio::time::timeout(Duration::from_millis(50), &mut next).await {
                next = Box::pin(next_request(listener));
                assert!(head.starts_with("get /v1/hello "), "{head}");
                asked = Some((s, tokio::time::Instant::now() + Duration::from_millis(2_500)));
            }
            if let Some((mut s, _)) = asked.take_if(|(_, at)| tokio::time::Instant::now() >= *at) {
                s.write_all(&answer("200 OK", &[SMALL_FILES], b"{}")).await.unwrap();
            }
            always &= shown(a);
        }
        always
    }
    // It has the time that a text of its length takes, not that of the few bytes it packs to.
    let text = tokio::spawn(async {
        let a = Device::start(&GroupKey::generate(), "A").await;
        let listener = known(&a).await;
        let clip = a_long_text_for(&a, &listener).await;
        let (done, always) = tokio::join!(a.push(clip), async {
            let (mut s, head, body) = next_request(&listener).await;
            assert!(head.contains("deflate") && body.len() < 100_000);
            let always = slowly(&a, &listener, Duration::from_secs(11)).await;
            s.write_all(&answer("200 OK", &[SMALL_FILES], TAKEN)).await.unwrap();
            always
        });
        assert_eq!((done, always, shown(&a)), (vec![Ok(true)], true, true));
    });
    // The file that was given up is still in front of the clip, however small it is.
    let file = tokio::spawn(async {
        let a = Device::start(&GroupKey::generate(), "A").await;
        let listener = known(&a).await;
        a_long_text_for(&a, &listener).await;
        let clip = a.file("small", &[7; 100_000]);
        let (done, ()) = tokio::join!(a.push(clip), async {
            let (_slow, head, _) = next_request(&listener).await;
            assert!(header_of(&head, "x-tailclip-file").is_some());
            let (mut s, head, _) = next_clip(&listener, &[SMALL_FILES]).await;
            assert_eq!(header_of(&head, "x-tailclip-file"), None);
            assert!(slowly(&a, &listener, Duration::from_secs(7)).await);
            s.write_all(&answer("200 OK", &[SMALL_FILES], TAKEN)).await.unwrap();
        });
        assert_eq!((done, shown(&a)), (vec![Ok(true)], true));
    });
    text.await.unwrap();
    file.await.unwrap();
}

/// Asks `a` to send a short text while nothing gets through to the other device, as on a train. With
/// `early`, over a connection that was made before. Returns what came of it, whether it was shown as online all
/// the time, and how often it was sent.
async fn over_a_pause(pause: u64, early: bool) -> (Vec<Result<bool, String>>, bool, usize) {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    if early {
        a.node.get_ready();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let (mut waiting, mut clips, mut always) = (vec![], 0, true);
    let sending = a.copy("on its way");
    tokio::pin!(sending);
    let end = tokio::time::Instant::now() + Duration::from_secs(pause);
    // Kept from one look to the next, see `slowly`.
    let mut next = Box::pin(next_request(&listener));
    let done = loop {
        tokio::select! {
            done = &mut sending => break done,
            (s, head, _) = &mut next => {
                next = Box::pin(next_request(&listener));
                clips += head.starts_with("post /v1/clip ") as usize;
                waiting.push((s, head));
            }
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
        always &= shown(&a);
        if tokio::time::Instant::now() >= end {
            for (mut s, head) in waiting.drain(..) {
                let _ = s.write_all(&answer("200 OK", &[], if head.starts_with("get ") { b"{}" } else { TAKEN })).await;
            }
        }
    };
    assert!(shown(&a), "it has answered");
    (done, always, clips)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_text_outlasts_a_pause_like_a_long_one() {
    let tries = [(7, false), (7, true), (12, false), (12, true)].map(|(pause, early)| tokio::spawn(async move { (pause, early, over_a_pause(pause, early).await) }));
    for t in tries {
        let (pause, early, (done, always, clips)) = t.await.unwrap();
        assert_eq!((done, clips), (vec![Ok(true)], 1), "{pause} s, early {early}");
        // One that says nothing at all for 10 s may have gone.
        assert!(always || pause > 10, "{pause} s, early {early}");
    }
}

/// The system still takes its calls, and nobody answers them.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_is_frozen_is_offline_soon_whatever_it_was_sent() {
    let tries = [("short", false), ("short", true), ("file", false)].map(|(what, early)| {
        tokio::spawn(async move {
            let a = Device::start(&GroupKey::generate(), "A").await;
            let _listener = known(&a).await;
            let clip = if what == "file" { a.file("small", &[7; 100_000]) } else { a.node.new_text_clip("short".into()) };
            if early {
                a.node.get_ready();
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let (n, since) = (Arc::clone(&a.node), std::time::Instant::now());
            let sending = tokio::task::spawn_blocking(move || n.push_all(&clip));
            let took = until_lost(&a).await;
            assert!((5.0..20.0).contains(&took.as_secs_f64()), "{took:?} for {what}, early {early}");
            // Nor is it waited for a second time, which would be 30 s.
            sending.await.unwrap();
            assert!(since.elapsed() < Duration::from_secs(28), "{:?} for {what}, early {early}", since.elapsed());
        })
    });
    for t in tries {
        t.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_that_waits_for_its_answer_holds_up_no_newer_one() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    let (older, ()) = tokio::join!(a.copy("older"), async {
        let (mut waits, _, _) = next_request(&listener).await;
        let start = std::time::Instant::now();
        let (newer, body) = tokio::join!(a.copy("newer"), async {
            let (mut s, _, body) = next_clip(&listener, &[]).await;
            s.write_all(&answer("200 OK", &[], TAKEN)).await.unwrap();
            body
        });
        assert_eq!(newer, [Ok(true)]);
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        // By the time that the older one gets there, the device has the newer one, and says so.
        tokio::time::sleep(Duration::from_secs(6)).await;
        let has = [br#"{"accepted":false,"newest":"#.to_vec(), body, b"}".to_vec()].concat();
        waits.write_all(&answer("200 OK", &[], &has)).await.unwrap();
    });
    assert_eq!((older, a.text().as_deref(), shown(&a)), (vec![Ok(false)], Some("newer"), true));
}

/// One hello on the side got lost, or took too long. The next one is answered, long before the clip is.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_answers_again_is_online_again() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    let clip = a_long_text_for(&a, &listener).await;
    let (done, ()) = tokio::join!(a.push(clip), async {
        let (mut s, _, _) = next_request(&listener).await;
        until_lost(&a).await;
        let since = std::time::Instant::now();
        // The one that was waited for in vain, and then the next.
        while !shown(&a) && since.elapsed() < Duration::from_secs(15) {
            if let Ok((mut hello, _, _)) = tokio::time::timeout(Duration::from_millis(500), next_request(&listener)).await {
                let _ = hello.write_all(&answer("200 OK", &[SMALL_FILES], b"{}")).await;
            }
        }
        assert!(shown(&a), "it answers");
        s.write_all(&answer("200 OK", &[SMALL_FILES], TAKEN)).await.unwrap();
    });
    assert_eq!(done, [Ok(true)]);
}

/// What is known about a device can change while a large file comes from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_arrives_says_nothing_new_about_its_device() {
    use tokio::io::AsyncWriteExt;
    for removed in [false, true] {
        let a = Device::start(&GroupKey::generate(), "A").await;
        let listener = known(&a).await;
        let data = [7; 2_000];
        let clip = clip_with(|c| (c.kind, c.text, c.name, c.size, c.sha256) = ("file".into(), None, Some("x".into()), data.len() as u64, sha256_hex(&data)));
        let (n, dir) = (Arc::clone(&a.node), a.dir.join("blobs"));
        let fetched = tokio::task::spawn_blocking(move || n.fetch_blob(&clip, &dir));
        let (mut s, _, _) = next_request(&listener).await;
        let all = answer("200 OK", &[], &data);
        s.write_all(&all[..1_000]).await.unwrap();
        if removed {
            // One that is online can't be removed, and the first bytes can still say in between that it is.
            while a.node.state.lock().unwrap().peers.get_mut("fake").map(|p| p.online = false).is_some() {
                a.node.remove("fake");
            }
        } else {
            a.node.learn(PeerInfo { id: "fake".into(), name: "New name".into(), platform: "linux".into(), addr: "127.0.0.1:9".into(), version: "9".into() }, true);
        }
        s.write_all(&all[1_000..]).await.unwrap();
        assert!(fetched.await.unwrap().is_some());
        let now = a.node.state.lock().unwrap().peers.get("fake").map(|p| (p.info.name.clone(), p.info.addr.clone()));
        assert_eq!(now, (!removed).then(|| ("New name".into(), "127.0.0.1:9".into())));
    }
}

/// A disk that can't be read any more cuts its file off at the same place each time, and a file that
/// was changed since is wrong each time. Neither calls for the other.
#[tokio::test(flavor = "multi_thread")]
async fn files_that_never_get_here_arent_asked_for_without_a_pause() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    let [cut, wrong, missing, good] = [1u8, 2, 3, 4].map(|n| clip_with(|c| (c.kind, c.text, c.name, c.size, c.sha256, c.stamp) = ("file".into(), None, Some("x".into()), 2_000, sha256_hex(&[n; 2_000]), n.into())));
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (counts, shas) = (Arc::clone(&asked), [&cut, &wrong, &missing, &good].map(|c| c.sha256.clone()));
    let serving = tokio::spawn(async move {
        loop {
            let (mut s, head, _) = next_clip(&listener, &[]).await;
            let n = shas.iter().position(|sha| head.contains(sha)).expect("one of the files");
            counts.lock().unwrap().push(n);
            let _ = s.write_all(&match n {
                0 => answer("200 OK", &[], &[1; 2_000])[..1_000].to_vec(),
                1 => answer("200 OK", &[], &[9; 2_000]),
                2 => answer("404 Not Found", &[], b""),
                _ => answer("200 OK", &[], &[4; 2_000]),
            }).await;
        }
    });
    let times = |n: usize| asked.lock().unwrap().iter().filter(|m| **m == n).count();
    let waiting = |clip: &Clip| {
        let (n, clip, dir) = (Arc::clone(&a.node), clip.clone(), a.dir.join("blobs"));
        tokio::spawn(async move { n.fetch_blob_asked_for(&clip, &dir).await })
    };
    let others = [waiting(&wrong), waiting(&missing)];
    a.node.accept(cut.clone(), "test");
    let (dir, pause) = (a.dir.join("blobs"), Duration::from_millis(400));
    let tries = async { a.node.fetch_blob_retrying(&cut, &dir, &[pause; 3]).await };
    assert_eq!(tokio::time::timeout(Duration::from_secs(20), tries).await, Ok(None), "asked {:?}", asked.lock().unwrap());
    assert_eq!(times(0), 4);
    assert!(times(1) <= 2 && times(2) <= 2, "{:?}", asked.lock().unwrap());
    others.iter().for_each(|o| o.abort());

    // A file that does get here shows that the device is there, whether it counted as online or not.
    for online in [true, false] {
        a.node.accept(missing.clone(), "test");
        let (node, clip, blobs, before) = (Arc::clone(&a.node), missing.clone(), dir.clone(), times(2));
        let waits = tokio::spawn(async move { node.fetch_blob_retrying(&clip, &blobs, &[Duration::from_secs(60)]).await });
        while times(2) == before || a.node.is_fetching() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        a.node.state.lock().unwrap().peers.get_mut("fake").unwrap().online = online;
        let _ = std::fs::remove_file(dir.join(&good.sha256));
        assert!(a.fetch(&good).await.is_some());
        let since = std::time::Instant::now();
        while times(2) < before + 2 {
            assert!(since.elapsed() < Duration::from_secs(20), "nobody told the one that waits");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        waits.abort();
    }
    serving.abort();
}

/// Nor is it there for this group if it turns down the key, and nor does that end a silence.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_turns_down_the_key_is_not_online() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let clip = clip_with(|c| (c.kind, c.text, c.name, c.size, c.sha256) = ("file".into(), None, Some("x".into()), 1, sha256_hex(b"x")));
    fake(&a, vec![answer("401 Unauthorized", &[], b"")]).await;
    a.node.state.lock().unwrap().peers.get_mut("fake").unwrap().online = false;
    assert_eq!(a.fetch(&clip).await, None);
    assert!(!shown(&a));
    fake(&a, vec![answer("401 Unauthorized", &[], b"")]).await;
    a.copy(&"a long text ".repeat(250_000)).await;
    assert!(!shown(&a));
}

/// A hello has 5 s, and a connection that is full of a file may need more for its answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_file_keeps_coming_is_online_whatever_else_fails() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    let data = [7; 2_000];
    let clip = clip_with(|c| (c.kind, c.text, c.name, c.size, c.sha256) = ("file".into(), None, Some("x".into()), data.len() as u64, sha256_hex(&data)));
    let (n, dir) = (Arc::clone(&a.node), a.dir.join("blobs"));
    let fetched = tokio::task::spawn_blocking(move || n.fetch_blob(&clip, &dir));
    let (mut s, _, _) = next_request(&listener).await;
    let all = answer("200 OK", &[], &data);
    s.write_all(&all[..1_000]).await.unwrap();
    a.node.state.lock().unwrap().peers.get_mut("fake").unwrap().online = false;
    s.write_all(&all[1_000..1_500]).await.unwrap();
    let since = std::time::Instant::now();
    while !shown(&a) && since.elapsed() < Duration::from_secs(15) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(shown(&a), "it sends");
    s.write_all(&all[1_500..]).await.unwrap();
    assert!(fetched.await.unwrap().is_some());
}

/// Liveness probes ask the peer to omit clip bodies via `X-TailClip-Have: 9223372036854775807-<id>`.
#[tokio::test(flavor = "multi_thread")]
async fn liveness_probe_omits_clip_bodies() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener = known(&a).await;
    let expected_have = format!("{}-{}", i64::MAX, a.node.me().id);
    let (done, probe_have) = tokio::join!(a.copy("waiting"), async {
        let (mut clip_stream, head, _) = next_request(&listener).await;
        assert!(head.starts_with("post /v1/clip "), "{head}");
        let (mut probe, probe_head, _) = tokio::time::timeout(Duration::from_secs(10), next_request(&listener))
            .await
            .expect("liveness probe");
        assert!(probe_head.starts_with("get /v1/hello "), "{probe_head}");
        let have = header_of(&probe_head, "x-tailclip-have");
        probe.write_all(&answer("200 OK", &[], b"{}")).await.unwrap();
        clip_stream.write_all(&answer("200 OK", &[], TAKEN)).await.unwrap();
        have
    });
    assert_eq!(done, [Ok(true)]);
    assert_eq!(probe_have.as_deref(), Some(expected_have.as_str()));

    // On `/v1/hello`, that header omits `text` and `html` while keeping metadata and peer info.
    a.node.new_clip_again(Clip::rich("body text".into(), Some("<b>body text</b>".into())));
    let (head, body) = ask(&a, "GET /v1/hello", &[&format!("X-TailClip-Have: {expected_have}")], b"").await;
    assert!(head.starts_with("http/1.1 200 "), "{head}");
    let hello: Hello = serde_json::from_slice(&body).unwrap();
    assert_eq!(hello.me.id, a.node.me().id);
    let newest = hello.newest.unwrap();
    assert_eq!((newest.text, newest.html), (None, None));
    assert_eq!((newest.kind.as_str(), newest.size), ("text", "body text".len() as u64));
}

/// Authenticated `/v1/blob/{sha}` and `/v1/newest` requests refresh caller online status.
#[tokio::test(flavor = "multi_thread")]
async fn blob_and_newest_requests_mark_caller_online() {
    use base64::Engine;
    let key = GroupKey::generate();
    let (a, b) = pair(&key).await;
    let clip = a.file("doc.pdf", b"hello blob");

    a.node.state.lock().unwrap().peers.get_mut(&b.node.me().id).unwrap().online = false;
    assert!(!a.sees_online(&b));
    assert!(b.fetch(&clip).await.is_some());
    assert!(a.sees_online(&b), "blob fetch marks caller online");

    a.node.state.lock().unwrap().peers.get_mut(&b.node.me().id).unwrap().online = false;
    let peer_header = format!(
        "X-TailClip-Peer: {}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&b.node.me()).unwrap())
    );
    let (head, _) = ask(&a, "GET /v1/newest", &[&peer_header], b"").await;
    assert!(head.starts_with("http/1.1 200 "), "{head}");
    assert!(a.sees_online(&b), "newest fetch marks caller online");

    // Wrong key must not mark the caller online.
    a.node.state.lock().unwrap().peers.get_mut(&b.node.me().id).unwrap().online = false;
    let raw = format!(
        "GET /v1/blob/{} HTTP/1.1\r\nHost: a\r\nX-TailClip-Key: wrong\r\n{peer_header}\r\nConnection: close\r\n\r\n",
        clip.sha256
    );
    assert_eq!(answer_to(a.addr, raw.as_bytes()).await, Some(401));
    assert!(!a.sees_online(&b));
}

/// Peer capabilities are keyed by peer ID so they survive IP changes and are pruned on `remove()`.
#[tokio::test(flavor = "multi_thread")]
async fn peer_capabilities_survive_ip_change_and_prune_on_remove() {
    use tokio::io::AsyncWriteExt;
    let a = Device::start(&GroupKey::generate(), "A").await;
    let listener1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr1 = listener1.local_addr().unwrap().to_string();
    let addr2 = listener2.local_addr().unwrap().to_string();
    assert_ne!(addr1, addr2);
    let info1 = PeerInfo { id: "moving".into(), name: "Moving".into(), platform: "linux".into(), addr: addr1, version: String::new() };
    a.node.learn(info1.clone(), true);

    // Learn deflate capability at addr1.
    let (sent, ()) = tokio::join!(a.copy("learn"), async {
        let (mut s, _, _) = next_request(&listener1).await;
        s.write_all(&answer("200 OK", &[ACCEPT], TAKEN)).await.unwrap();
    });
    assert_eq!(sent, [Ok(true)]);

    // Move the peer to addr2: the very next push should already pack with deflate.
    let info2 = PeerInfo { addr: addr2, ..info1 };
    a.node.learn(info2.clone(), true);
    let text = long_text();
    let (sent, head) = tokio::join!(a.copy(&text), async {
        let (mut s, head, _) = next_request(&listener2).await;
        s.write_all(&answer("200 OK", &[ACCEPT], TAKEN)).await.unwrap();
        head
    });
    assert_eq!(sent, [Ok(true)]);
    assert_eq!(header_of(&head, "x-tailclip-encoding").as_deref(), Some("deflate"));

    // Removing the offline peer prunes its capabilities; if it returns, it starts fresh.
    a.node.state.lock().unwrap().peers.get_mut("moving").unwrap().online = false;
    a.node.remove("moving");
    a.node.learn(info2, true);
    let (sent, head) = tokio::join!(a.copy(&text), async {
        let (mut s, head, _) = next_request(&listener2).await;
        s.write_all(&answer("200 OK", &[], TAKEN)).await.unwrap();
        head
    });
    assert_eq!(sent, [Ok(true)]);
    assert_eq!(header_of(&head, "x-tailclip-encoding"), None);
}

/// An in-flight `push()` must not overwrite a concurrent peer rename/move or resurrect a removed peer.
#[tokio::test(flavor = "multi_thread")]
async fn in_flight_push_does_not_revert_peer_metadata() {
    use tokio::io::AsyncWriteExt;
    for removed in [false, true] {
        let a = Device::start(&GroupKey::generate(), "A").await;
        let listener = known(&a).await;
        let (done, ()) = tokio::join!(a.copy("in flight"), async {
            let (mut s, head, _) = next_request(&listener).await;
            assert!(head.starts_with("post /v1/clip "), "{head}");
            if removed {
                while a.node.state.lock().unwrap().peers.get_mut("fake").map(|p| p.online = false).is_some() {
                    a.node.remove("fake");
                }
            } else {
                a.node.learn(
                    PeerInfo { id: "fake".into(), name: "Renamed".into(), platform: "linux".into(), addr: "127.0.0.1:9".into(), version: "2.0".into() },
                    true,
                );
            }
            s.write_all(&answer("200 OK", &[], TAKEN)).await.unwrap();
        });
        assert_eq!(done, [Ok(true)]);
        let now = a
            .node
            .state
            .lock()
            .unwrap()
            .peers
            .get("fake")
            .map(|p| (p.info.name.clone(), p.info.addr.clone(), p.info.version.clone()));
        assert_eq!(now, (!removed).then(|| ("Renamed".into(), "127.0.0.1:9".into(), "2.0".into())));
    }
}

/// Large (>= 64 KiB) packed requests and responses round-trip cleanly via offloaded DEFLATE.
#[tokio::test(flavor = "multi_thread")]
async fn large_packed_clip_round_trips_via_offloaded_deflate() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    // Pseudo-random lowercase ASCII so compressed size exceeds 64 KiB while still shrinking.
    let mut x = 0x1234_5678_9abc_def0u64;
    let text: String = (0..140_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (b'a' + (x % 26) as u8) as char
        })
        .collect();
    let clip = Clip { id: "big".into(), origin: "b".into(), origin_name: "B".into(), stamp: 10, ..Clip::text(text.clone()) };
    let compressed = deflate(&serde_json::to_vec(&clip).unwrap());
    assert!(compressed.len() >= 64 * 1024, "compressed len {} should exceed 64 KiB", compressed.len());

    let (head, body) = ask(&a, "POST /v1/clip", &[ACCEPT, PACKED], &compressed).await;
    assert!(head.starts_with("http/1.1 200 "), "{head}");
    assert_eq!(&body[..], TAKEN);
    assert_eq!(a.text().as_ref(), Some(&text));

    let (head, body) = ask(&a, "GET /v1/hello", &[ACCEPT], b"").await;
    assert!(head.starts_with("http/1.1 200 "), "{head}");
    assert_eq!(header_of(&head, "x-tailclip-encoding").as_deref(), Some("deflate"));
    let hello: Hello = serde_json::from_slice(&inflate(&body)).unwrap();
    assert_eq!(hello.newest.and_then(|c| c.text).as_ref(), Some(&text));
}

#[tokio::test(flavor = "multi_thread")]
async fn leave_cancels_parked_fetch_blob_asked_for_immediately() {
    let a = Device::start(&GroupKey::generate(), "A").await;
    let fake = PeerInfo { id: "off".into(), name: "Off".into(), platform: "linux".into(), addr: "127.0.0.1:1".into(), version: "1".into() };
    a.node.learn(fake, false);
    let data = b"never arrives";
    let clip = clip_with(|c| {
        c.kind = "file".into();
        c.text = None;
        c.name = Some("wait.bin".into());
        c.size = data.len() as u64;
        c.sha256 = sha256_hex(data);
        c.origin = "off".into();
    });
    let blobs = a.dir.join("blobs");
    let n = Arc::clone(&a.node);
    let b = blobs.clone();
    let task = tokio::spawn(async move { n.fetch_blob_asked_for(&clip, &b).await });
    // Wait until the initial attempt finishes and the waiter is parked.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while a.node.is_fetching() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let before_leave = std::time::Instant::now();
    a.node.leave();
    let res = tokio::time::timeout(Duration::from_secs(2), task).await.expect("leave() must wake parked fetch_blob_asked_for").unwrap();
    assert!(res.is_none());
    assert!(before_leave.elapsed() < Duration::from_secs(2));
}
