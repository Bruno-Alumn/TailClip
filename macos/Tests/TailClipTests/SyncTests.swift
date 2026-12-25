import Network
import XCTest
@testable import TailClip

/// Real nodes talking HTTP to each other on 127.0.0.1. The same cases as core/tests/sync.rs.
final class SyncTests: XCTestCase {
    private var dirs: [URL] = []
    private var wasTold = false

    override func tearDown() {
        for d in dirs { try? FileManager.default.removeItem(at: d) }
    }

    private func tempDir() -> URL {
        let d = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-test-\(UUID().uuidString)")
        try! FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        dirs.append(d)
        return d
    }

    private func device(_ key: GroupKey, _ name: String) async -> Node {
        let n = Node(key: key, name: name, dir: tempDir())
        await n.startLocal()
        return n
    }

    /// Two devices that know each other and already share a clip.
    private func pair(_ key: GroupKey) async -> (Node, Node) {
        let a = await device(key, "A"), b = await device(key, "B")
        await a.greet(b.me.addr)
        a.share(kind: "text", text: "first")
        await until { b.newest?.text == "first" }
        XCTAssertEqual(b.newest?.text, "first")
        return (a, b)
    }

    private func until(_ timeout: TimeInterval = 5, _ done: () -> Bool) async {
        let end = Date().addingTimeInterval(timeout)
        while !done(), Date() < end { try? await Task.sleep(for: .milliseconds(10)) }
    }

    private func sees(_ a: Node, _ b: Node) -> Bool { a.peers.contains { $0.info.id == b.me.id && $0.online } }

    /// Stops answering, as a sleeping Mac does. Returns the port to wake up on.
    private func sleep(_ n: Node) async -> UInt16 {
        let port = n.server.port!
        n.server.stop()
        try? await Task.sleep(for: .milliseconds(100))
        return port
    }

    func testAClipMissedWhileAsleepIsHandedOverOnTheNextHello() async {
        let (a, b) = await pair(.generate())
        let port = await sleep(b)
        a.share(kind: "text", text: "while B was asleep")
        await until { !sees(a, b) }
        XCTAssertFalse(sees(a, b))

        // B still believes A is online, so it doesn't ask. A noticing B again has to be enough.
        await b.startLocal(port: port)
        XCTAssertTrue(sees(b, a))
        let applied = expectation(description: "the app hears about it")
        b.onReceived = { if $0.text == "while B was asleep" { applied.fulfill() } }
        await a.greet(b.me.addr)
        await fulfillment(of: [applied], timeout: 5)
        XCTAssertEqual(b.newest?.text, "while B was asleep")
    }

    func testADeviceThatJustJoinedGetsNoOldClipPushed() async {
        let key = GroupKey.generate()
        let (a, _) = await pair(key)
        let c = await device(key, "C")
        c.onReceived = { XCTFail("pasted a clip from before it joined: \($0)") }
        await a.greet(c.me.addr)
        XCTAssertNil(c.newest)
        await c.greet(a.me.addr)
        XCTAssertEqual(c.newest?.text, "first")
        try? await Task.sleep(for: .milliseconds(100))
    }

    func testFilesSurviveARestartAndComeFromWhoeverHasThem() async throws {
        let key = GroupKey.generate()
        let dir = tempDir()
        var a: Node? = Node(key: key, name: "A", dir: dir)
        await a!.startLocal()
        let b = await device(key, "B")
        await b.greet(a!.me.addr)
        let data = Data((0..<3_000_000).map { UInt8($0 % 251) })
        let file = tempDir().appendingPathComponent("report.pdf")
        try data.write(to: file)
        let clip = try XCTUnwrap(a!.share(kind: "file", file: file, name: "report.pdf", mime: "application/pdf"))
        await until { b.newest == clip }

        // Announced, then the sender restarts before anyone fetched the file.
        let port = await sleep(a!)
        a!.stop()
        a = Node(key: key, name: "A", dir: dir)
        await a!.startLocal(port: port)
        let got = await b.fetchBlob(clip)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), data)

        // The origin goes away; a device that only knows B still gets the file.
        _ = await sleep(a!)
        let c = await device(key, "C")
        await c.greet(b.me.addr)
        let again = await c.fetchBlob(clip)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(again)), data)
    }

    func testAFileIsFetchedOnceItsDeviceIsBack() async throws {
        let (a, b) = await pair(.generate())
        let file = tempDir().appendingPathComponent("report.pdf")
        try Data("hello".utf8).write(to: file)
        let clip = try XCTUnwrap(a.share(kind: "file", file: file, name: "report.pdf", mime: "application/pdf"))
        await until { b.newest == clip }
        let port = await sleep(a)
        async let fetched = b.fetchBlob(clip, retryingAfter: Array(repeating: 0.3, count: 20))
        try await Task.sleep(for: .milliseconds(400))
        await a.startLocal(port: port)
        let got = await fetched
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), Data("hello".utf8))

        // Without waiting for the next try, if the device says that it is back.
        try Data("late".utf8).write(to: file)
        let late = try XCTUnwrap(a.share(kind: "file", file: file, name: "late.pdf", mime: "application/pdf"))
        await until { b.newest == late }
        let again = await sleep(a)
        async let soon = b.fetchBlob(late, retryingAfter: [60])
        await until { !sees(b, a) }
        XCTAssertFalse(sees(b, a))
        await until { !b.isFetching }
        await a.startLocal(port: again)
        let started = Date()
        await a.greet(b.me.addr)
        let arrived = await soon
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(arrived)), Data("late".utf8))
        XCTAssertLessThan(Date().timeIntervalSince(started), 20)

        // A newer clip ends the wait for an older file, and so does leaving the group.
        for ending in [{ _ = b.share(kind: "text", text: "newer") }, { b.forgetAll() }] {
            try Data(UUID().uuidString.utf8).write(to: file)
            let old = try XCTUnwrap(a.share(kind: "file", file: file, name: "old.pdf", mime: "application/pdf"))
            await until { b.newest == old }
            let port = await sleep(a)
            async let never = b.fetchBlobPatiently(old)
            await until { !sees(b, a) && !b.isFetching }
            let started = Date()
            ending()
            let nothing = await never
            XCTAssertNil(nothing)
            XCTAssertLessThan(Date().timeIntervalSince(started), 4)
            await a.startLocal(port: port)
        }
    }

    /// A device that answers its one request with `answer`, and hangs up once `enough`. Returns
    /// its address, and later what it was sent.
    private func answering(_ answer: Data, enough: @escaping () -> Bool = { true }) async throws -> (addr: String, asked: () async -> String) {
        let l = try NWListener(using: .tcp, on: .any), asked = expectation(description: "asked")
        var head = ""
        l.newConnectionHandler = { c in
            c.start(queue: .main)
            c.receive(minimumIncompleteLength: 1, maximumLength: 65_536) { d, _, _, _ in
                head = String(decoding: d ?? Data(), as: UTF8.self)
                asked.fulfill()
                c.send(content: answer, completion: .contentProcessed { _ in
                    Task {
                        await self.until { enough() }
                        c.send(content: nil, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in l.cancel() })
                    }
                })
            }
        }
        l.start(queue: .main)
        while (l.port?.rawValue ?? 0) == 0 { try await Task.sleep(for: .milliseconds(5)) }
        return ("127.0.0.1:\(l.port!.rawValue)", { await self.fulfillment(of: [asked], timeout: 5); return head })
    }

    func testAFileThatWasCutOffGoesOnWhereItStopped() async throws {
        let key = GroupKey.generate()
        let a = await device(key, "A")
        let data = Data((0..<6_000_000).map { UInt8($0 % 251) }), half = 3_000_000
        let file = tempDir().appendingPathComponent("film.mov")
        try data.write(to: file)
        let clip = try XCTUnwrap(a.share(kind: "file", file: file, name: "film.mov", mime: "video/quicktime"))
        func whole(_ body: Data) -> Data { Data("HTTP/1.1 200 OK\r\nContent-Length: \(data.count)\r\nConnection: close\r\n\r\n".utf8) + body }

        // The connection breaks halfway. What came is kept, and the device counts as offline.
        let dir = tempDir(), blobs = dir.appendingPathComponent("blobs"), left = blobs.appendingPathComponent("\(clip.sha256).part")
        func only(_ addr: String) -> Node {
            let b = Node(key: key, name: "B", dir: dir)
            b.learn(PeerInfo(id: "half", name: "Half", platform: "linux", addr: addr, version: ""), seen: true)
            return b
        }
        let first = Node(key: key, name: "B", dir: dir)
        var device = try await answering(whole(data[..<half])) { first.arriving(clip) == 50 && self.wasTold }
        var b = first
        b.learn(PeerInfo(id: "half", name: "Half", platform: "linux", addr: device.addr, version: ""), seen: true)
        b.onChange = { if first.arriving(clip) == 50 { self.wasTold = true } }
        let nothing = await b.fetchBlob(clip)
        XCTAssertNil(nothing)
        var asked = await device.asked()
        XCTAssertFalse(asked.contains("Range:"))
        XCTAssertEqual(try Data(contentsOf: left), data[..<half])
        XCTAssertEqual(b.peers.map(\.online), [false])
        XCTAssertTrue(wasTold, "that half of it is here")
        XCTAssertNil(b.arriving(clip), "nothing is on its way any more")
        b.onChange = {}

        // The next one has the rest.
        b = only(a.me.addr)
        var got = await b.fetchBlob(clip)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), data)

        // Asked for exactly that; and one that knows no better sends it all.
        let rest = Data("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes \(half)-\(data.count - 1)/\(data.count)\r\nContent-Length: \(data.count - half)\r\nConnection: close\r\n\r\n".utf8) + data[half...]
        for (answer, name) in [(rest, "part"), (whole(data), "0F.part")] {
            try FileManager.default.removeItem(at: XCTUnwrap(got))
            // The second as an app leaves it that is closed in the middle of a download.
            let file = blobs.appendingPathComponent("\(clip.sha256).\(name)")
            try data[..<half].write(to: file)
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -90)], ofItemAtPath: file.path)
            device = try await answering(answer)
            got = await only(device.addr).fetchBlob(clip)
            XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), data)
            asked = await device.asked()
            XCTAssertTrue(asked.contains("Range: bytes=\(half)-\r\n"), asked)
        }

        // What was left isn't the start of this file: it goes, and the next try starts over.
        try FileManager.default.removeItem(at: XCTUnwrap(got))
        try Data(repeating: 7, count: half).write(to: left)
        b = only(a.me.addr)
        let wrong = await b.fetchBlob(clip)
        XCTAssertNil(wrong)
        XCTAssertFalse(FileManager.default.fileExists(atPath: left.path))
        got = await b.fetchBlob(clip)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), data)

        // Other ways to ask get the whole file, and one for more than there is gets nothing.
        for (range, expected) in [("bytes=5999999-", 206), ("bytes=6000000-", 416), ("bytes=18446744073709551615-", 416), ("bytes=18446744073709551616-", 200),
                                  ("bytes=0-", 200), ("bytes=-5", 200), ("bytes=5-3", 200), ("bytes=1-2,4-5", 200), ("pages=1-", 200)] {
            var r = URLRequest(url: URL(string: "http://\(a.me.addr)/v1/blob/\(clip.sha256)")!)
            r.setValue(key.requestToken, forHTTPHeaderField: "X-TailClip-Key")
            r.setValue(range, forHTTPHeaderField: "Range")
            let status = try await (URLSession.shared.data(for: r).1 as? HTTPURLResponse)?.statusCode
            XCTAssertEqual(status, expected, range)
        }
    }

    func testAnAddressThatIsntOneIsHarmless() async {
        let n = await device(.generate(), "A")
        for bad in ["", "[", "127.0.0.1:99999999", "127.0.0.1:1/ x"] {
            let answered = await n.greet(bad)
            XCTAssertFalse(answered, bad)
        }
    }

    func testFileNamesFromPeersStayInTheirFolder() {
        XCTAssertEqual(Storage.safeFileName("report.pdf"), "report.pdf")
        XCTAssertEqual(Storage.safeFileName("../../.ssh/authorized_keys"), "authorized_keys")
        XCTAssertEqual(Storage.safeFileName("Müller – 請求書.pdf"), "Müller – 請求書.pdf")
        for bad in ["", ".", "..", "dir/", "../.."] { XCTAssertEqual(Storage.safeFileName(bad), "clip", bad) }
        let long = Storage.safeFileName(String(repeating: "é", count: 300) + ".pdf")
        XCTAssertTrue(long.utf8.count <= 200 && long.hasSuffix(".pdf"))
    }

    func testOldFilesAreClearedOut() throws {
        let dir = tempDir()
        for i in 0..<30 {
            let f = dir.appendingPathComponent("clip\(i)")
            try Data("x".utf8).write(to: f)
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: Double(-60 * i))], ofItemAtPath: f.path)
        }
        for (name, hours) in [("stuck.part", 25.0), ("running.part", 23)] {
            let f = dir.appendingPathComponent(name)
            try Data("x".utf8).write(to: f)
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -3600 * hours)], ofItemAtPath: f.path)
        }
        Storage.pruneBlobs(in: dir, newest: "clip29")
        let left = Set(try FileManager.default.contentsOfDirectory(atPath: dir.path))
        XCTAssertEqual(left, Set((0...18).map { "clip\($0)" } + ["clip29", "running.part"]))
    }

    // MARK: the HTTP server

    /// Connects and reads until the server closes, pausing `pause` before each read.
    private func read(from port: UInt16, sending request: String, pause: Duration) async -> Data {
        let c = NWConnection(host: "127.0.0.1", port: NWEndpoint.Port(rawValue: port)!, using: .tcp)
        c.start(queue: .global())
        if !request.isEmpty { c.send(content: Data(request.utf8), completion: .idempotent) }
        var all = Data()
        while true {
            try? await Task.sleep(for: pause)
            let (d, done): (Data?, Bool) = await withCheckedContinuation { k in
                c.receive(minimumIncompleteLength: 1, maximumLength: 1 << 20) { d, _, done, err in k.resume(returning: (d, done || err != nil)) }
            }
            if let d { all.append(d) }
            if done { c.cancel(); return all }
        }
    }

    func testASlowDownloadIsntCutOffButASilentClientIs() async {
        let server = HTTPServer(patience: 0.5)
        let body = Data(repeating: 7, count: 20_000_000)
        server.handler = { _ in .init(status: 200, contentType: "application/octet-stream", body: body) }
        server.listen(on: "127.0.0.1", port: 0)
        while (server.port ?? 0) == 0 { try? await Task.sleep(for: .milliseconds(5)) }
        defer { server.stop() }

        // Takes several times the server's patience, but never stops for that long.
        let started = Date()
        let got = await read(from: server.port!, sending: "GET / HTTP/1.1\r\n\r\n", pause: .milliseconds(60))
        XCTAssertGreaterThan(Date().timeIntervalSince(started), 1)
        XCTAssertEqual(got.suffix(body.count), body)

        let silent = Date()
        let nothing = await read(from: server.port!, sending: "", pause: .zero)
        XCTAssertTrue(nothing.isEmpty)
        XCTAssertLessThan(Date().timeIntervalSince(silent), 3)
    }

    func testTheLongestTextArrives() async {
        let (a, b) = await pair(.generate())
        // As long as text may be, and every byte of it takes two on the way.
        let text = String(repeating: "\n", count: maxText)
        a.share(kind: "text", text: text)
        await until(20) { b.newest?.size == UInt64(maxText) }
        XCTAssertTrue(b.newest?.text == text)
        XCTAssertTrue(sees(a, b))
    }

    func testOnlyTheGroupGetsABodyRead() async {
        let (a, _) = await pair(.generate())
        // Another group's key, and a megabyte that never comes: turned away without waiting for it.
        let started = Date()
        let stranger = "POST /v1/clip HTTP/1.1\r\nX-TailClip-Key: \(GroupKey.generate().requestToken)\r\nContent-Length: 1000000\r\n\r\n"
        let reply = await read(from: a.server.port!, sending: stranger, pause: .zero)
        XCTAssertTrue(String(decoding: reply, as: UTF8.self).hasPrefix("HTTP/1.1 401"))
        XCTAssertLessThan(Date().timeIntervalSince(started), 2)
        XCTAssertEqual(a.newest?.text, "first")
    }

    /// The app reads these on the main thread while the node changes them on its own queue.
    func testThisMacCanBeAskedAboutWhileItChanges() async {
        let n = await device(.generate(), "A")
        let port = n.server.port!
        await withTaskGroup(of: Void.self) { g in
            g.addTask { for i in 0..<100 { n.rename("A\(i)"); n.hubURL = i % 2 == 0 ? "http://100.64.0.9:8787" : nil } }
            g.addTask { for _ in 0..<2000 { _ = n.me.name.count + n.me.addr.count + (n.hubURL?.count ?? 0) } }
            g.addTask { for _ in 0..<100 { await n.startLocal(port: port) } }
        }
        XCTAssertEqual(n.me.name, "A99")
        XCTAssertEqual(n.me.addr, "127.0.0.1:\(port)")
    }

    func testTheHubIsRememberedAcrossARestart() {
        let key = GroupKey.generate(), dir = tempDir()
        Node(key: key, name: "A", dir: dir).hubURL = "http://100.64.0.9:8787"
        XCTAssertEqual(Node(key: key, name: "A", dir: dir).hubURL, "http://100.64.0.9:8787")
    }

    func testASizeNoFormatterCanCountIsStillShown() {
        // A clip states its size, and the panel shows it. This one used to end the app.
        XCTAssertFalse(fileSize(.max).isEmpty)
    }

    func testAMacIsNotItsOwnPeer() async {
        let (a, b) = await pair(.generate())
        // Another TailClip that ran on this Mac before, known from back then.
        let old = await device(.generate(), "Old")
        a.learn(old.me, seen: false)
        XCTAssertEqual(a.peers.count, 2)
        _ = await sleep(a)
        let port = await sleep(old)
        await a.startLocal(port: port)
        XCTAssertEqual(a.peers.map(\.info.id), [b.me.id])
    }

    func testARemovedDeviceComesBackOnlyByItself() {
        let key = GroupKey.generate(), dir = tempDir()
        let b = PeerInfo(id: "b", name: "B", platform: "linux", addr: "100.64.0.2:8788", version: "1")
        let online = Node(key: key, name: "A", dir: dir)
        online.learn(b, seen: true)
        online.remove("b")
        XCTAssertEqual(online.peers.count, 1, "it is online")

        // After a restart nobody has been heard from yet.
        let a = Node(key: key, name: "A", dir: dir)
        a.remove("b")
        a.learn(b, seen: false)
        XCTAssertTrue(a.peers.isEmpty, "another device still names it")
        let again = Node(key: key, name: "A", dir: dir)
        again.learn(b, seen: false)
        XCTAssertTrue(again.peers.isEmpty)
        again.learn(b, seen: true)
        XCTAssertEqual(again.peers.map(\.info), [b], "it said hello")
        let last = Node(key: key, name: "A", dir: dir)
        last.learn(b, seen: false)
        XCTAssertEqual(last.peers.map(\.info), [b])
    }

    func testRoundsAreRareUnlessSomeoneJustLeft() async {
        let (a, b) = await pair(.generate())
        let now = Date()
        XCTAssertTrue(a.isRoundDue(at: now), "never looked")
        a.lastLook = now
        await until { sees(a, b) }
        XCTAssertFalse(a.isRoundDue(at: now.addingTimeInterval(60)))
        XCTAssertTrue(a.isRoundDue(at: now.addingTimeInterval(300)))
        _ = await sleep(b)
        await a.catchUp()
        XCTAssertTrue(a.isRoundDue(at: now.addingTimeInterval(60)), "B is missing")
        a.lastLook = now.addingTimeInterval(3700)
        XCTAssertFalse(a.isRoundDue(at: now.addingTimeInterval(3760)), "B isn't coming back soon")
    }

    func testRecentClipsAreBothSentAndReceivedAndNeverSaved() async throws {
        let key = GroupKey.generate(), dir = tempDir()
        let a = Node(key: key, name: "A", dir: dir), b = await device(key, "B")
        await a.startLocal()
        await a.greet(b.me.addr)
        a.share(kind: "text", text: "sent first")
        await until { b.newest?.text == "sent first" }
        b.share(kind: "text", text: "received second")
        await until { a.newest?.text == "received second" }
        a.share(kind: "text", text: "sent third")
        await until { b.newest?.text == "sent third" }
        for n in [a, b] { XCTAssertEqual(n.recent.compactMap(\.text), ["sent third", "received second", "sent first"]) }

        // Copied again: on top everywhere, and once.
        a.share(kind: "text", text: "sent first")
        await until { b.newest?.text == "sent first" }
        for n in [a, b] { XCTAssertEqual(n.recent.compactMap(\.text), ["sent first", "sent third", "received second"]) }

        a.stop()
        let saved = try String(contentsOf: dir.appendingPathComponent("state.json"), encoding: .utf8)
        XCTAssertTrue(saved.contains("sent first"))
        XCTAssertFalse(saved.contains("received second") || saved.contains("sent third"))
        XCTAssertEqual(Node(key: key, name: "A", dir: dir).recent.compactMap(\.text), ["sent first"])
        b.clearRecent()
        XCTAssertEqual(b.recent.compactMap(\.text), ["sent first"])
    }

    /// What a phone gives to this Mac alone goes on its clipboard, and nowhere else.
    func testAGivenClipStaysHereAndTheGroupGoesOn() async throws {
        let dir = tempDir(), key = GroupKey.generate()
        let node = Node(key: key, name: "a", dir: dir)
        var received: [String] = []
        node.onReceived = { received.append($0.id) }
        func text(_ stamp: UInt64, _ s: String) -> Clip {
            Clip(id: s, origin: "b", originName: "b", stamp: stamp, kind: "text", text: s, size: 1, sha256: Data(s.utf8).sha256Hex, createdAt: "")
        }
        await node.startLocal()
        let port = try XCTUnwrap(node.server.port)
        func post(_ path: String, _ c: Clip) async throws -> PushReply {
            var r = URLRequest(url: URL(string: "http://127.0.0.1:\(port)\(path)")!)
            r.httpMethod = "POST"
            r.setValue(key.requestToken, forHTTPHeaderField: "X-TailClip-Key")
            r.httpBody = try JSONEncoder().encode(c)
            return try await JSONDecoder().decode(PushReply.self, from: URLSession.shared.data(for: r).0)
        }
        _ = try await post("/v1/clip", text(10, "for all"))
        // From a device whose clock is behind, and sent twice because the answer got lost.
        for _ in 0..<2 {
            let reply = try await post("/v1/give", text(5, "for me"))
            XCTAssertTrue(reply.accepted && reply.newest == nil)
        }
        XCTAssertEqual(node.newest.map { [$0.id, $0.to, "\($0.stamp)"] }, ["for me", node.me.id, "11"])
        XCTAssertEqual(node.recent.map(\.id), ["for me", "for all"])

        // Older than the group's: turned down, with that one. Older than the given one: only listed.
        let old = try await post("/v1/clip", text(9, "old"))
        XCTAssertEqual(old.newest?.id, "for all", "the given one is nobody else's business")
        let between = try await post("/v1/clip", text(11, "between"))
        XCTAssertTrue(between.accepted)
        XCTAssertEqual(node.newest?.id, "for me")
        XCTAssertEqual(node.recent.map(\.id), ["for me", "between", "for all"])
        let twice = try await post("/v1/clip", text(9, "old"))
        XCTAssertEqual(twice.newest?.id, "between")
        await until { Storage.loadState(from: dir)?.newest?.id == "between" }
        XCTAssertEqual(Storage.loadState(from: dir)?.newest?.id, "between")

        _ = try await post("/v1/clip", text(12, "next"))
        XCTAssertEqual(node.newest?.id, "next")
        await until { received.count == 3 }
        XCTAssertEqual(received, ["for all", "for me", "next"])
        node.server.stop()
    }

    func testAnAnswerThatComesAfterLeavingBringsNothingBack() async {
        let key = GroupKey.generate(), dir = tempDir()
        let a = Node(key: key, name: "A", dir: dir), b = await device(key, "B")
        await a.startLocal()
        b.share(kind: "text", text: "of the old group")
        await a.greet(b.me.addr)
        XCTAssertEqual(a.newest?.text, "of the old group")
        a.stop()
        a.forgetAll()
        await a.greet(b.me.addr)
        XCTAssertNil(a.newest)
        // The next group starts from what is on disk.
        let next = Node(key: .generate(), name: "A", dir: dir)
        XCTAssertNil(next.newest)
        XCTAssertTrue(next.peers.isEmpty && next.recent.isEmpty)
    }

    func testAfterSleepAMacAsksAgainUntilSomeoneAnswers() async {
        let (a, b) = await pair(.generate())
        let port = await sleep(b)
        await a.catchUp()
        XCTAssertFalse(sees(a, b))
        b.share(kind: "text", text: "copied meanwhile")  // can't reach A's app: it only learns by asking
        a.server.stop()
        let asking = Task { await a.catchUpIfAlone(after: [0.3, 0.3, 0.3, 5]) }
        try? await Task.sleep(for: .milliseconds(400))
        await b.startLocal(port: port)
        let started = Date()
        await asking.value
        XCTAssertTrue(sees(a, b))
        XCTAssertEqual(a.newest?.text, "copied meanwhile")
        XCTAssertLessThan(Date().timeIntervalSince(started), 3, "stops asking once someone answered")
    }

    func testAFileCopiedHereIsFoundUnlessItChanged() async throws {
        let a = await device(.generate(), "A")
        let file = tempDir().appendingPathComponent("notes.txt")
        try Data("one".utf8).write(to: file)
        let clip = try XCTUnwrap(a.share(kind: "file", file: file, name: "notes.txt", mime: "text/plain"))
        XCTAssertEqual(a.heldFile(clip.sha256)?.path, file.path)
        XCTAssertFalse(a.isOwnCopy(file))
        let got = await a.fetchBlob(clip)
        XCTAssertEqual(got?.path, file.path)
        try Data("two".utf8).write(to: file)
        XCTAssertNil(a.heldFile(clip.sha256))
        let none = await a.fetchBlob(clip)
        XCTAssertNil(none)
    }
}
