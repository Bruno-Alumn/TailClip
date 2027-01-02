import Network
import XCTest
@testable import TailClip

/// Real nodes talking HTTP to each other on 127.0.0.1. The same cases as core/tests/sync.rs.
final class SyncTests: XCTestCase {
    private let dirsLock = NSLock()
    private var dirs: [URL] = []
    private var wasTold = false

    override func tearDown() {
        for d in dirsLock.withLock({ dirs }) { try? FileManager.default.removeItem(at: d) }
    }

    private func tempDir() -> URL {
        let d = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-test-\(UUID().uuidString)")
        try! FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        dirsLock.withLock { dirs.append(d) }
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
        // Or it would come along with its clip.
        b.fetchesFiles = false
        await b.greet(a.me.addr)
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

    func testAFileIsStillWaitedForWhenItIsSentAgainOrSomethingIsGivenToThisMac() async throws {
        let b = await device(.generate(), "B"), data = try file(50_000).data
        let clip = fileClip(data, stamp: b.stampNow() + 1)
        b.accept(clip, how: "test")
        async let coming = b.fetchBlob(clip, retryingAfter: [60])
        await until { b.isFetching }
        await until { !b.isFetching }
        // The same file once more, and then something for this Mac alone.
        var again = clip
        (again.id, again.stamp) = ("again", clip.stamp + 1)
        b.accept(again, how: "test")
        b.acceptGiven(Clip(id: "given", origin: "z", originName: "Z", stamp: clip.stamp + 2, kind: "text", text: "for you", name: nil, mime: nil, size: 7, sha256: Data("for you".utf8).sha256Hex, createdAt: ""))
        XCTAssertEqual(b.newest?.text, "for you")
        try await Task.sleep(for: .milliseconds(300))
        let o = try await other(of: b, .held(whole(data)))
        defer { o.stop() }
        await until { o.requests.last?.head.contains("/v1/blob/") == true }
        o.release()
        let got = await coming
        XCTAssertEqual(try got.map { try Data(contentsOf: $0) }, data)
    }

    /// A device that answers its one request with `answer`, and hangs up once `enough`. Returns
    /// its address, and later what it was sent.
    private func answering(_ answer: Data, enough: @escaping () -> Bool = { true }) async throws -> (addr: String, asked: () async -> String) {
        let l = try NWListener.local(), asked = expectation(description: "asked")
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

    /// One thing in state.json that can't be read, as from a newer version or a damaged disk, costs that thing alone.
    func testWhatCanBeReadOfTheSavedStateIsKept() async throws {
        let dir = tempDir(), file = dir.appendingPathComponent("state.json")
        let clips = try ["one", "two"].map { try XCTUnwrap(Node(key: GroupKey.generate(), name: "X", dir: tempDir()).share(kind: "text", text: $0)) }
        let full = Storage.Saved(id: "me", clock: 7, newest: clips[1], peers: ["b", "c"].map { PeerInfo(id: $0, name: $0, platform: "linux", addr: "127.0.0.1:1", version: "") },
                                 hubURL: "http://hub", blobs: ["a", "b"].map { .init(sha: $0, path: dir.path) }, removed: ["d", "e"], pinned: clips)
        Storage.saveState(full, to: dir)
        let good = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: file)) as? [String: Any])
        // How much of it there is with this.
        func after(_ state: [String: Any]) throws -> [String: Int] {
            try JSONSerialization.data(withJSONObject: state).write(to: file)
            let kept = dir.appendingPathComponent("state.unreadable.json"), before = try Data(contentsOf: file)
            try? FileManager.default.removeItem(at: kept)
            let (s, unreadable) = Storage.loadState(from: dir)
            // What can't be read is kept as it was.
            let isGood = NSDictionary(dictionary: state).isEqual(to: good)
            XCTAssertEqual(unreadable, isGood ? nil : kept)
            XCTAssertEqual(try? Data(contentsOf: kept), isGood ? nil : before)
            guard let s else { return [:] }
            return ["id": s.id == "me" ? 1 : 0, "clock": s.clock == 7 ? 1 : 0, "newest": s.newest == nil ? 0 : 1, "peers": s.peers.count, "hubURL": s.hubURL == nil ? 0 : 1,
                    "blobs": s.blobs?.count ?? 0, "removed": s.removed?.count ?? 0, "pinned": s.pinned?.count ?? 0]
        }
        let all = ["id": 1, "clock": 1, "newest": 1, "peers": 2, "hubURL": 1, "blobs": 2, "removed": 2, "pinned": 2]
        let metaKeys = Set(["id", "clock", "peers", "hubURL", "blobs", "removed"])
        XCTAssertEqual(try after(good), all)
        XCTAssertEqual(Set(good.keys), metaKeys)
        for field in metaKeys {
            var bad = good, left = all
            (bad[field], left[field]) = (-1.5, 0)
            XCTAssertEqual(try after(bad), left, field)
            guard var list = good[field] as? [Any] else { continue }
            list[0] = ["id": 7]
            (bad[field], left[field]) = (list, 1)
            XCTAssertEqual(try after(bad), left, "one of \(field)")
        }
        // Corrupting one element of pinned.json keeps the other pinned clip and quarantines pinned.json.
        XCTAssertEqual(try after(good), all)
        let pinnedURL = dir.appendingPathComponent("pinned.json"), pinnedKept = dir.appendingPathComponent("pinned.unreadable.json")
        let goodPinned = try Data(contentsOf: pinnedURL)
        var pinnedList = try XCTUnwrap(JSONSerialization.jsonObject(with: goodPinned) as? [Any])
        pinnedList[0] = ["id": 7]
        let badPinned = try JSONSerialization.data(withJSONObject: pinnedList)
        try badPinned.write(to: pinnedURL)
        let (partialPinned, pinnedUnreadable) = Storage.loadState(from: dir)
        XCTAssertEqual(pinnedUnreadable, pinnedKept)
        XCTAssertEqual(try Data(contentsOf: pinnedKept), badPinned)
        XCTAssertEqual(partialPinned?.pinned?.count, 1)
        XCTAssertEqual(partialPinned?.newest, clips[1])
        XCTAssertEqual(partialPinned?.id, "me")
        try goodPinned.write(to: pinnedURL)
        try? FileManager.default.removeItem(at: pinnedKept)
        // Legacy monolithic state.json also keeps readable fields when newest or pinned is damaged.
        let legacyDir = tempDir(), legacyFile = legacyDir.appendingPathComponent("state.json")
        let legacyGood = try XCTUnwrap(JSONSerialization.jsonObject(with: jsonEncoder.encode(full)) as? [String: Any])
        for field in ["newest", "pinned"] {
            var bad = legacyGood
            bad[field] = -1.5
            try JSONSerialization.data(withJSONObject: bad).write(to: legacyFile)
            let (s, u) = Storage.loadState(from: legacyDir)
            XCTAssertNotNil(u, field)
            XCTAssertEqual(s?.id, "me", field)
            XCTAssertEqual(s?.newest == nil, field == "newest", field)
            XCTAssertEqual(s?.pinned?.count ?? 0, field == "pinned" ? 0 : 2, field)
        }
        // A device without an ID gets one, and what is copied next doesn't count as older.
        _ = try after(good.merging(["id": 7, "clock": "x"]) { $1 })
        let node = Node(key: GroupKey.generate(), name: "A", dir: dir)
        XCTAssertEqual(node.me.id.count, 32)
        XCTAssertGreaterThan(try XCTUnwrap(node.share(kind: "text", text: "next")).stamp, clips[1].stamp)
        // None of it, or nobody may read it.
        for mode in [0o600, 0] {
            let dir = tempDir(), file = dir.appendingPathComponent("state.json"), kept = dir.appendingPathComponent("state.unreadable.json")
            try Data("not JSON".utf8).write(to: file)
            try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: file.path)
            XCTAssertEqual(Node(key: GroupKey.generate(), name: "A", dir: dir).unreadable, kept)
            XCTAssertTrue(FileManager.default.fileExists(atPath: kept.path))
            // Told once.
            XCTAssertNil(Node(key: GroupKey.generate(), name: "A", dir: dir).unreadable)
        }
        // It is out of reach for a while. Until it is kept, nothing is saved over it.
        func allow(_ fileMode: Int, _ dirMode: Int) throws {
            for (path, mode) in [(dir.path, 0o700), (file.path, fileMode), (dir.path, dirMode)] { try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: path) }
        }
        let old = Data("all that was saved, for a moment out of reach".utf8), kept = dir.appendingPathComponent("state.unreadable.json")
        let names = Storage.unreadable.map { dir.appendingPathComponent($0) }
        for f in names { try? FileManager.default.removeItem(at: f) }
        try old.write(to: file)
        try allow(0, 0o500)
        let again = Node(key: GroupKey.generate(), name: "A", dir: dir)
        XCTAssertNotNil(again.unreadable)
        try allow(0o600, 0o700)
        again.rename("B")
        await until { (try? Data(contentsOf: kept)) == old }
        XCTAssertEqual(try Data(contentsOf: kept), old)
        await until { Storage.loadState(from: dir).state?.id == again.me.id }
        XCTAssertEqual(Storage.loadState(from: dir).state?.id, again.me.id)
        // A second accident doesn't cost that one, nor what was saved since. There can be a lot more in the first.
        let large = Data(count: 5_000)
        try large.write(to: kept)
        for n in 1..<5 {
            try Data("pinned since: \(n)".utf8).write(to: file)
            XCTAssertEqual(Storage.loadState(from: dir).unreadable, names[n])
        }
        try Data("one too many".utf8).write(to: file)
        XCTAssertNotNil(Storage.loadState(from: dir).unreadable)
        XCTAssertEqual(try names.dropLast().map { try Data(contentsOf: $0) }, [large] + (1..<4).map { Data("pinned since: \($0)".utf8) })
    }

    func testWhatCantBeReadIsKeptOnceWhenManySaveAtOnce() throws {
        for _ in 0..<20 {
            let dir = tempDir(), file = dir.appendingPathComponent("state.json"), old = Data("all that was saved".utf8)
            func allow(_ fileMode: Int, _ dirMode: Int) throws {
                for (path, mode) in [(dir.path, 0o700), (file.path, fileMode), (dir.path, dirMode)] { try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: path) }
            }
            try old.write(to: file)
            try allow(0, 0o500)
            XCTAssertEqual(Storage.loadState(from: dir).unreadable, file)
            try allow(0o600, 0o700)
            let new = Storage.Saved(id: "new", clock: 1, newest: nil, peers: [], hubURL: nil, blobs: [], removed: [], pinned: [])
            DispatchQueue.concurrentPerform(iterations: 8) { _ in Storage.saveState(new, to: dir) }
            XCTAssertEqual(try Storage.unreadable.compactMap { name in
                let f = dir.appendingPathComponent(name)
                return FileManager.default.fileExists(atPath: f.path) ? try Data(contentsOf: f) : nil
            }, [old])
            XCTAssertEqual(Storage.loadState(from: dir).state?.id, "new")
        }
    }

    func testWhatCantBeSavedIsTriedAgainUntilItIs() async throws {
        let dir = tempDir(), a = Node(key: .generate(), name: "A", dir: dir)
        a.firstWait = 0.05
        func allow(_ mode: Int) throws { try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: dir.path) }
        for name in ["one", "two"] {
            try allow(0o500)
            a.hubURL = name
            XCTAssertNotEqual(Storage.loadState(from: dir).state?.hubURL, name)
            try allow(0o700)
            // Nothing else changes.
            await until { Storage.loadState(from: dir).state?.hubURL == name }
        }
        // The app quits before that.
        a.firstWait = 300
        try allow(0o500)
        a.hubURL = "three"
        try allow(0o700)
        a.stop()
        XCTAssertEqual(Storage.loadState(from: dir).state?.hubURL, "three")
        // One that leaves the group meanwhile writes nothing over what the next one saves.
        a.firstWait = 0.05
        try allow(0o500)
        a.hubURL = "four"
        a.forgetAll()
        try allow(0o700)
        try await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(Storage.loadState(from: dir).state?.hubURL, "three")
    }

    /// What was still on its way when this Mac left must not bring the saved state back.
    func testNothingIsWrittenAfterLeaving() async throws {
        let dir = tempDir(), a = Node(key: .generate(), name: "A", dir: dir)
        a.share(kind: "text", text: "a secret of the group")
        a.stop()
        a.forgetAll()
        for name in Storage.stateFiles { XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent(name).path), name) }
        a.rename("late")
        a.hubURL = "late"
        a.pin(Data("a secret of the group".utf8).sha256Hex, true)
        a.stop()
        for name in Storage.stateFiles { XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent(name).path), name) }
    }

    func testAFileIsFetchedAlsoAfterTheFolderWasDeleted() async throws {
        let key = GroupKey.generate(), a = await device(key, "A"), dir = tempDir(), b = Node(key: key, name: "B", dir: dir)
        let file = tempDir().appendingPathComponent("a.pdf")
        try Data("a".utf8).write(to: file)
        let clip = try XCTUnwrap(a.share(kind: "file", file: file, name: "a.pdf", mime: "application/pdf"))
        b.learn(a.me, seen: true)
        try FileManager.default.removeItem(at: dir.appendingPathComponent("blobs"))
        let got = await b.fetchBlob(clip)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), Data("a".utf8))
    }

    /// Each says how far it is, and one that ends says nothing about the other.
    func testTwoLargeFilesOnTheirWayAtOnceBothSayHowFarTheyAre() async throws {
        let b = Node(key: GroupKey.generate(), name: "B", dir: tempDir())
        let files = [10_000_000, 20_000_000].map { Data(count: $0) }
        let clips = try files.enumerated().map { i, d in
            let file = tempDir().appendingPathComponent("film.mov")
            try d.write(to: file)
            return try XCTUnwrap(Node(key: b.key, name: "X", dir: tempDir()).share(kind: "file", file: file, name: "film.mov", mime: "video/quicktime"))
        }
        // Half of each comes, and then the connection breaks: the first one's once both are here.
        var firstEnds = false, secondEnds = false
        var fetches: [Task<URL?, Never>] = [], asked: [() async -> String] = []
        for i in 0..<2 {
            let head = Data("HTTP/1.1 200 OK\r\nContent-Length: \(files[i].count)\r\nConnection: close\r\n\r\n".utf8)
            let device = try await answering(head + files[i].prefix(files[i].count / 2)) { i == 0 ? firstEnds : secondEnds }
            b.learn(PeerInfo(id: "half", name: "Half", platform: "linux", addr: device.addr, version: ""), seen: true)
            fetches.append(Task { await b.fetchBlob(clips[i]) })
            asked.append(device.asked)
            await until(20) { b.arriving(clips[i]) == 50 }
        }
        XCTAssertEqual(clips.map(b.arriving), [50, 50])
        firstEnds = true
        _ = await fetches[0].value
        XCTAssertEqual(clips.map(b.arriving), [nil, 50])
        secondEnds = true
        _ = await fetches[1].value
        XCTAssertEqual(clips.map(b.arriving), [nil, nil])
        for a in asked { _ = await a() }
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

    private func fileClip(_ data: Data, stamp: UInt64 = 1) -> Clip {
        Clip(id: UUID().uuidString, origin: "other", originName: "O", stamp: stamp, kind: "file", text: nil, name: "f", mime: "x/y", size: UInt64(data.count), sha256: data.sha256Hex, createdAt: "")
    }

    private func whole(_ data: Data, from start: Int = 0) -> Data {
        let head = start == 0 ? "200 OK" : "206 Partial Content\r\nContent-Range: bytes \(start)-\(data.count - 1)/\(data.count)"
        return Data("HTTP/1.1 \(head)\r\nContent-Length: \(data.count - start)\r\nConnection: close\r\n\r\n".utf8) + data[start...]
    }

    func testWhatOneFetchGoesOnWithIsNotTakenByAnother() async throws {
        let b = await device(.generate(), "B"), blobs = dirs.last!.appendingPathComponent("blobs")
        let data = try file(100_000).data, half = 50_000, clip = fileClip(data)
        // Left hours ago.
        let left = blobs.appendingPathComponent("\(clip.sha256).part")
        try data.prefix(half).write(to: left)
        try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -7200)], ofItemAtPath: left.path)
        let o = try await other(of: b, .held(whole(data, from: half)), .held(whole(data)))
        defer { o.stop() }
        // The device takes a while to answer, and meanwhile the same file is asked for once more.
        async let first = b.fetchBlob(clip)
        await until { o.requests.count == 1 }
        async let second = b.fetchBlob(clip)
        await until { o.requests.count == 2 }
        XCTAssertEqual(o.requests.map { $0.head.contains("Range: ") }, [true, false])
        o.release()
        for got in await [first, second] { XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), data) }
        XCTAssertEqual(o.requests.count, 2)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path), [clip.sha256])
    }

    func testAFileFetchedTwiceAtOnceIsThereFromTheFirstOn() async throws {
        let b = await device(.generate(), "B"), blobs = dirs.last!.appendingPathComponent("blobs")
        let data = try file(1_000).data, clip = fileClip(data), dest = blobs.appendingPathComponent(clip.sha256)
        let o = try await other(of: b, .held(whole(data)))
        defer { o.stop() }
        let watching = Task.detached {
            var isThere = false, gone = 0
            while !Task.isCancelled {
                let now = access(dest.path, F_OK) == 0
                if isThere, !now { gone += 1 }
                isThere = now
            }
            return gone
        }
        for _ in 0..<20 {
            let before = o.requests.count, fetches = (0..<5).map { _ in Task { await b.fetchBlob(clip) } }
            await until { o.requests.count == before + fetches.count }
            o.release()
            for f in fetches { let got = await f.value; XCTAssertEqual(got, dest) }
            try FileManager.default.removeItem(at: dest)
        }
        watching.cancel()
        let gone = await watching.value
        XCTAssertLessThanOrEqual(gone, 20, "only when it was deleted")
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path), [])
    }

    func testAFileThatIsSentAgainCountsAsNew() async throws {
        let (a, b) = await pair(.generate()), blobs = dirs.last!.appendingPathComponent("blobs")
        func age(_ name: String, _ minutes: Int) throws {
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: Double(-60 * minutes))], ofItemAtPath: blobs.appendingPathComponent(name).path)
        }
        let old = try XCTUnwrap(a.share(kind: "file", file: file(1_000_001).url, name: "old", mime: "x/y"))
        var got = await b.fetchBlob(old)
        XCTAssertNotNil(got)
        b.stop()  // Waits until what is too much has been deleted.
        for i in 0..<Storage.keepBlobs + 5 {
            try Data("x".utf8).write(to: blobs.appendingPathComponent("other \(i)"))
            try age("other \(i)", i + 1)
        }
        try age(old.sha256, 600)
        // Copied again, and then something else comes.
        got = await b.fetchBlob(old)
        XCTAssertNotNil(got)
        b.share(kind: "file", file: got, name: "old", mime: "x/y")
        let next = try file(10), part = blobs.appendingPathComponent("next.part")
        try next.data.write(to: part)
        b.accept(fileClip(next.data, stamp: b.stampNow() + 1), how: "received", file: part)
        b.stop()
        XCTAssertEqual(b.newest?.sha256, next.data.sha256Hex)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path).count, Storage.keepBlobs)
        XCTAssertNotNil(b.heldFile(old.sha256), "it is the last but one")
    }

    func testACallThatFailedIsOldNewsOnceTheDeviceWasHeardFrom() async throws {
        let b = await device(.generate(), "B"), o = try await other(of: b, .silence)
        defer { o.stop() }
        let it = try XCTUnwrap(b.peers.first).info, clip = try fileClip(file(10).data)
        for saysHello in [true, false] {
            let calls: [(String, () async -> Void)] = [
                ("push", { b.share(kind: "text", text: "hi \(saysHello)") }), ("catch up", { await b.catchUp() }), ("fetch", { _ = await b.fetchBlob(clip) }),
            ]
            // A push asks once more then, see below.
            for (what, call) in calls where !saysHello || what != "push" {
                b.learn(it, seen: true)
                let before = o.requests.count, calling = Task { await call() }
                await until { o.requests.count > before }
                if saysHello { b.learn(it, seen: true) }
                // URLSession tries once more by itself.
                let hangingUp = Task { while !Task.isCancelled { o.hangUp(); try? await Task.sleep(for: .milliseconds(20)) } }
                await calling.value
                if saysHello { try await Task.sleep(for: .milliseconds(200)) } else { await until { !b.peers[0].online } }
                hangingUp.cancel()
                XCTAssertEqual(b.peers[0].online, saysHello, what)
            }
        }
    }

    func testAClipIsNotLostWhenItsPushFailsWhileTheDeviceCountsAsOnline() async throws {
        let b = await device(.generate(), "B")
        let old = Clip(id: "old", origin: "z", originName: "Z", stamp: 1, kind: "text", text: "old", size: 3, sha256: Data("old".utf8).sha256Hex, createdAt: "")
        let me = PeerInfo(id: "other", name: "Other", platform: "linux", version: "1")
        let hello = String(decoding: try jsonEncoder.encode(Hello(me: me, clock: 1, newest: old, peers: [])), as: UTF8.self)
        let o = try await other(of: b, .late(60, 200), .status(200, hello), .status(200))
        defer { o.stop() }
        let it = try XCTUnwrap(b.peers.first).info
        b.share(kind: "text", text: "new")
        await until(30) { o.requests.count == 1 }
        // The answer to an earlier clip comes while this one is on its way, and then the connection is gone.
        b.learn(it, seen: true)
        o.hangUp()
        await until(60) { o.requests.count == 3 }
        XCTAssertEqual(o.requests.map { String($0.head.prefix { $0 != " " }) }, ["POST", "GET", "POST"])
        XCTAssertEqual(try JSONDecoder().decode(Clip.self, from: XCTUnwrap(o.requests.last).body).text, "new")
    }

    func testAFileThatHasOnlyJustComeIsNotClearedOut() async throws {
        let b = await device(.generate(), "B"), blobs = dirs.last!.appendingPathComponent("blobs")
        func share(_ i: Int) throws -> URL {
            let data = Data("file \(i)".utf8), file = blobs.appendingPathComponent(data.sha256Hex)
            try data.write(to: file)
            b.share(kind: "file", file: file, name: "f", mime: "x/y")
            b.stop()  // Waits until what is too much has been deleted.
            return file
        }
        for i in 0..<Storage.keepBlobs {
            let file = try share(i)
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: Double(i - 600) * 60)], ofItemAtPath: file.path)
        }
        // Written, but its clip isn't made yet, when another file comes and room is made.
        let copied = blobs.appendingPathComponent("copied")
        try Data("copied".utf8).write(to: copied)
        _ = try share(Storage.keepBlobs)
        XCTAssertTrue(FileManager.default.fileExists(atPath: copied.path))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path).count, Storage.keepBlobs)
    }

    func testASizeThatCantBeIsHarmless() async throws {
        let b = await device(.generate(), "B"), data = try file(100).data
        var clip = fileClip(data), packed = Data()
        clip.size = .max
        try Packer().feed(data, last: true) { packed.append(contentsOf: $0) }
        let head = "HTTP/1.1 200 OK\r\nX-TailClip-Encoding: deflate\r\nContent-Length: \(packed.count)\r\nConnection: close\r\n\r\n"
        let o = try await other(of: b, .bytes(Data(head.utf8) + packed))
        defer { o.stop() }
        let got = await b.fetchBlob(clip)
        XCTAssertNil(got)
    }

    func testWhatWasClearedIsGoneForTheOthersToo() async throws {
        let key = GroupKey.generate(), b = await device(key, "B"), dir = dirs.last!, blobs = dir.appendingPathComponent("blobs")
        let mine = try file(10), old = try file(20), before = try file(30), coming = try file(40), newest = try file(50)
        func put(_ data: Data, _ name: String, minutesAgo: Double = 0) throws {
            try data.write(to: blobs.appendingPathComponent(name))
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -60 * minutesAgo)], ofItemAtPath: blobs.appendingPathComponent(name).path)
        }
        func arrives(_ data: Data) async throws -> Int {
            try await get(b, "/v1/clip", ["X-TailClip-File": "\(data.count)"], jsonEncoder.encode(fileClip(data, stamp: b.stampNow() + 1)) + data).0.statusCode
        }
        let took = try await arrives(old.data)
        XCTAssertEqual(took, 200)
        b.share(kind: "file", file: mine.url, name: "mine", mime: "x/y")
        // From before a restart, so it isn't in the list; and one that is about to be sent.
        try put(before.data, before.data.sha256Hex, minutesAgo: 2)
        try put(coming.data, coming.data.sha256Hex)
        // Half of a file that nobody waits for, and one that still arrives.
        let arriving = "\(String(repeating: "ab", count: 32)).0123.part"
        try put(Data("half".utf8), "\(old.data.sha256Hex).part")
        try put(Data("half".utf8), arriving)
        _ = try await arrives(newest.data)
        func status(_ data: Data) async throws -> Int { try await get(b, "/v1/blob/\(data.sha256Hex)").0.statusCode }
        for f in [old, mine, newest] { let had = try await status(f.data); XCTAssertEqual(had, 200) }

        b.clearRecent()
        let (gone, own, kept) = try await (status(old.data), status(mine.data), status(newest.data))
        XCTAssertEqual([gone, own, kept], [404, 404, 200])
        let stay = [coming.data.sha256Hex, arriving, newest.data.sha256Hex].sorted()
        func there() -> [String] { ((try? FileManager.default.contentsOfDirectory(atPath: blobs.path)) ?? []).sorted() }
        await until { there() == stay }
        XCTAssertEqual(there(), stay)
        XCTAssertEqual(try Data(contentsOf: mine.url), mine.data, "the user's own file")
        // Nor after a restart.
        b.stop()
        XCTAssertEqual(Storage.loadState(from: dir).state?.blobs?.map(\.sha), [newest.data.sha256Hex])
    }

    func testOneRecentClipCanBeRemoved() async throws {
        let b = await device(.generate(), "B"), dir = dirs.last!, blobs = dir.appendingPathComponent("blobs")
        func sha(_ s: String) -> String { Data(s.utf8).sha256Hex }
        for name in ["secret", "other"] {
            let copy = blobs.appendingPathComponent(sha(name))
            try Data(name.utf8).write(to: copy)
            b.share(kind: "file", file: copy, name: name, mime: "x/y")
        }
        // The user's own file is only forgotten.
        let mine = try file(10)
        b.share(kind: "file", file: mine.url, name: "mine", mime: "x/y")
        for text in ["password", "address", "newest"] { b.share(kind: "text", text: text) }
        b.pin(sha("address"), true)
        for stays in ["newest", "address", "nothing"] { XCTAssertFalse(b.removeRecent(sha(stays)), stays) }
        for gone in [sha("password"), sha("secret"), mine.data.sha256Hex] {
            XCTAssertTrue(b.removeRecent(gone))
            XCTAssertFalse(b.removeRecent(gone), "it is gone already")
        }
        XCTAssertEqual(b.recent.map(\.line), ["newest", "address", "other"])
        func status(_ sha: String) async throws -> Int { try await get(b, "/v1/blob/\(sha)").0.statusCode }
        let (gone, own, kept) = try await (status(sha("secret")), status(mine.data.sha256Hex), status(sha("other")))
        XCTAssertEqual([gone, own, kept], [404, 404, 200])
        func there() -> [String] { (try? FileManager.default.contentsOfDirectory(atPath: blobs.path)) ?? [] }
        await until { there() == [sha("other")] }
        XCTAssertEqual(there(), [sha("other")])
        XCTAssertTrue(FileManager.default.fileExists(atPath: mine.url.path))
        // Unpinned, it can go. Copied again, a clip is back.
        b.pin(sha("address"), false)
        XCTAssertTrue(b.removeRecent(sha("address")))
        b.share(kind: "text", text: "password")
        XCTAssertEqual(b.recent.map(\.line), ["password", "newest", "other"])
    }

    func testAClipThatIsRemovedWhileItsFileComesStaysAway() async throws {
        let b = await device(.generate(), "B"), blobs = dirs.last!.appendingPathComponent("blobs")
        func there() -> [String] { (try? FileManager.default.contentsOfDirectory(atPath: blobs.path)) ?? [] }
        let data = try file(300_000).data
        // One file that stops halfway, one that is all there by then, and one that is waited for.
        for (answer, askedFor) in [(Other.Answer.stuck(whole(data).prefix(100_000)), false), (.held(whole(data)), false), (.status(404, ""), true)] {
            let clip = fileClip(data, stamp: b.stampNow() + 1)
            b.accept(clip, how: "test")
            b.share(kind: "text", text: "newer")
            let o = try await other(of: b, answer), before = o.requests.count
            async let coming = askedFor ? b.fetchBlobPatiently(clip, askedFor: true) : b.fetchBlob(clip)
            await until { o.requests.dropFirst(before).contains { $0.head.contains("/v1/blob/") } }
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertTrue(b.removeRecent(clip.sha256))
            let removed = Date()
            o.release()
            let got = await coming
            XCTAssertNil(got)
            XCTAssertLessThan(Date().timeIntervalSince(removed), 4, "it waited for the rest")
            XCTAssertEqual(there(), [])
            XCTAssertNil(b.heldFile(clip.sha256))
            o.stop()
        }
        // Received once more, it comes.
        let clip = fileClip(data, stamp: b.stampNow() + 1), o = try await other(of: b, .held(whole(data)))
        defer { o.stop() }
        b.accept(clip, how: "test")
        async let coming = b.fetchBlob(clip)
        await until { o.requests.last?.head.contains("/v1/blob/") == true }
        o.release()
        let got = await coming
        XCTAssertEqual(try got.map { try Data(contentsOf: $0) }, data)
    }

    func testAClipThatIsRemovedWhileItsFileIsReadIsNotOfferedAgain() async throws {
        let b = await device(.generate(), "B"), blobs = dirs.last!.appendingPathComponent("blobs")
        // It takes a while to read, but no space.
        let large = tempDir().appendingPathComponent("large")
        FileManager.default.createFile(atPath: large.path, contents: nil)
        let h = try FileHandle(forWritingTo: large)
        try h.truncate(atOffset: 400_000_000)
        try h.close()
        let sha = try XCTUnwrap(Node.Contents(large)).sha
        let copy = blobs.appendingPathComponent(sha)
        try FileManager.default.copyItem(at: large, to: copy)
        for file in [copy, large] {
            let clip = try XCTUnwrap(b.share(kind: "file", file: file, name: "large", mime: "x/y"))
            b.share(kind: "text", text: "newer")
            // Saved again as it was: it has to be read to know that.
            try FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: file.path)
            async let reading = b.fetchBlob(clip)
            await until { b.isFetching }
            XCTAssertTrue(b.removeRecent(sha))
            let got = await reading
            XCTAssertNil(got)
            // Nor where it was moved to just then.
            b.moved(sha, to: large)
            let status = try await get(b, "/v1/blob/\(sha)").0.statusCode
            XCTAssertEqual(status, 404)
            await until { !FileManager.default.fileExists(atPath: copy.path) }
            XCTAssertFalse(FileManager.default.fileExists(atPath: copy.path))
        }
        XCTAssertTrue(FileManager.default.fileExists(atPath: large.path), "what was copied stays where it is")
    }

    func testAClipThatWasRemovedJustBeforeIsNotFetched() async throws {
        let b = await device(.generate(), "B"), copy = dirs.last!.appendingPathComponent("blobs/\(Data("there".utf8).sha256Hex)")
        let clip = fileClip(Data("there".utf8), stamp: b.stampNow() + 1)
        b.accept(clip, how: "test")
        b.share(kind: "text", text: "newer")
        for listed in [true, false] {
            try Data("there".utf8).write(to: copy)
            let got = await b.fetchListed(clip)
            XCTAssertEqual(got?.path, listed ? copy.path : nil)
            let status = try await get(b, "/v1/blob/\(clip.sha256)").0.statusCode
            XCTAssertEqual(status, listed ? 200 : 404)
            XCTAssertEqual(b.removeRecent(clip.sha256), listed)
            if listed { await until { !FileManager.default.fileExists(atPath: copy.path) } }
        }
    }

    /// This Mac's own copies and what it offers make way for newer files, but what was copied or saved
    /// is still where it was.
    func testAnOlderFileIsFoundWhereItWasCopiedFrom() async throws {
        let b = await device(.generate(), "B"), dir = tempDir(), blobs = dirs[0].appendingPathComponent("blobs")
        let notes = dir.appendingPathComponent("notes.txt"), photos = dir.appendingPathComponent("Photos", isDirectory: true)
        try Data("notes".utf8).write(to: notes)
        try FileManager.default.createDirectory(at: photos, withIntermediateDirectories: true)
        try Data("sea".utf8).write(to: photos.appendingPathComponent("sea.png"))
        func share(_ file: URL, items: UInt32? = nil) throws -> Clip {
            try XCTUnwrap(b.share(kind: "file", file: file, name: file.lastPathComponent, mime: "x/y", items: items))
        }
        let alone = try share(notes), together = try share(XCTUnwrap(FileBundle.pack([photos], into: blobs)).file, items: 1)
        func offered(_ clip: Clip) async throws -> Bool { try await get(b, "/v1/blob/\(clip.sha256)").0.statusCode == 200 }
        func copyTwentyOthers() async throws {
            for i in 0..<Storage.keepBlobs { _ = try share(file(1000 + i).url) }
            for clip in [alone, together] { let still = try await offered(clip); XCTAssertFalse(still) }
            try? FileManager.default.removeItem(at: blobs.appendingPathComponent(together.sha256))
        }
        try await copyTwentyOthers()
        let none = await b.fetchListed(alone)
        XCTAssertNil(none)
        let found = [await b.fetchListed(alone, known: [notes]), await b.fetchListed(together, known: [photos])]
        XCTAssertEqual(found, [notes, blobs.appendingPathComponent(together.sha256)])
        for clip in [alone, together] { let again = try await offered(clip); XCTAssertTrue(again) }

        // Not if it has changed since.
        try await copyTwentyOthers()
        try Data("other".utf8).write(to: notes)
        try Data("other".utf8).write(to: photos.appendingPathComponent("sea.png"))
        let changed = [await b.fetchListed(alone, known: [notes]), await b.fetchListed(together, known: [photos])]
        XCTAssertEqual(changed, [nil, nil])
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path), [], "nothing that was packed stays")
    }

    /// A symlink's own attributes don't change when its target is edited; `heldFile` must notice.
    func testEditingASymlinksTargetIsNotServedUnderTheOldSha() async throws {
        let b = await device(.generate(), "B"), dir = tempDir()
        let real = dir.appendingPathComponent("real.txt"), link = dir.appendingPathComponent("link.txt")
        try Data("before".utf8).write(to: real)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: real)
        let clip = try XCTUnwrap(b.share(kind: "file", file: link, name: "link.txt", mime: "text/plain"))
        XCTAssertEqual(b.heldFile(clip.sha256), link)
        // Edit the target: the symlink itself is untouched, only its target changed.
        try Data("afterwards, changed".utf8).write(to: real)
        XCTAssertNil(b.heldFile(clip.sha256), "modified target must not be served under the old SHA-256")
        let status = try await get(b, "/v1/blob/\(clip.sha256)").0.statusCode
        XCTAssertEqual(status, 404)
    }

    func testAnOlderFileThatIsRemovedWhileItIsReadAgainIsNotOffered() async throws {
        let b = await device(.generate(), "B"), dir = tempDir(), blobs = dirs[0].appendingPathComponent("blobs")
        for (bytes, items) in [(400_000_000, nil), (140_000_000, 1 as UInt32?)] {
            // It takes a while to read, but no space.
            let large = dir.appendingPathComponent("\(bytes)")
            FileManager.default.createFile(atPath: large.path, contents: nil)
            let h = try FileHandle(forWritingTo: large)
            try h.truncate(atOffset: UInt64(bytes))
            try h.close()
            let from = items == nil ? large : try XCTUnwrap(FileBundle.pack([large], into: blobs)).file
            let clip = try XCTUnwrap(b.share(kind: "file", file: from, name: "large", mime: "x/y", items: items))
            for i in 0..<Storage.keepBlobs { b.share(kind: "file", file: try file(1000 + i).url, name: "x", mime: "x/y") }
            try? FileManager.default.removeItem(at: blobs.appendingPathComponent(clip.sha256))
            async let reading = b.fetchListed(clip, known: [large])
            await until { b.isFetching }
            XCTAssertTrue(b.removeRecent(clip.sha256))
            let got = await reading
            XCTAssertNil(got)
            let status = try await get(b, "/v1/blob/\(clip.sha256)").0.statusCode
            XCTAssertEqual(status, 404)
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path), [], "nothing that was packed stays")
        }
    }

    func testClearingTheListStopsAnInFlightReadAgain() async throws {
        let b = await device(.generate(), "B"), dir = tempDir(), blobs = dirsLock.withLock({ dirs[0] }).appendingPathComponent("blobs")
        let large = dir.appendingPathComponent("bundle-clear")
        FileManager.default.createFile(atPath: large.path, contents: nil)
        let h = try FileHandle(forWritingTo: large)
        try h.truncate(atOffset: 140_000_000)
        try h.close()
        let packed = try XCTUnwrap(FileBundle.pack([large], into: blobs)).file
        let clip = try XCTUnwrap(b.share(kind: "file", file: packed, name: "large.zip", mime: "application/zip", items: 1))
        for i in 0..<Storage.keepBlobs { b.share(kind: "file", file: try file(1000 + i).url, name: "x", mime: "x/y") }
        try? FileManager.default.removeItem(at: blobs.appendingPathComponent(clip.sha256))
        async let reading = b.fetchListed(clip, known: [large])
        await until { b.isFetching }
        b.clearRecent()
        let got = await reading
        XCTAssertNil(got)
        let status = try await get(b, "/v1/blob/\(clip.sha256)").0.statusCode
        XCTAssertEqual(status, 404)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path), [], "nothing that was packed stays after clear")
    }

    func testNoFileStaysAfterLeaving() async throws {
        let b = await device(.generate(), "B"), dir = dirs.last!, blobs = dir.appendingPathComponent("blobs")
        let mine = try file(10), theirs = try file(20), late = try file(30)
        let o = try await other(of: b, .held(whole(late.data)))
        defer { o.stop() }
        b.share(kind: "file", file: mine.url, name: "mine", mime: "x/y")
        _ = try await get(b, "/v1/clip", ["X-TailClip-File": "20"], jsonEncoder.encode(fileClip(theirs.data, stamp: b.stampNow() + 1)) + theirs.data)
        XCTAssertNotNil(b.heldFile(theirs.data.sha256Hex))
        try Data("x".utf8).write(to: blobs.appendingPathComponent("\(mine.data.sha256Hex).part"))
        let before = o.requests.count
        async let coming = b.fetchBlob(fileClip(late.data))
        await until { o.requests.count > before && o.requests.last!.head.contains("/v1/blob/") }
        b.stop()
        b.forgetAll()
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path), [])
        XCTAssertTrue(FileManager.default.fileExists(atPath: mine.url.path), "what was copied stays where it is")
        // Nor does what was on its way.
        o.release()
        let got = await coming
        XCTAssertNil(got)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path), [])
        XCTAssertNil(Storage.loadState(from: dir).state)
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
        // Joined by, and parted by, a character that can't be seen.
        for name in ["👨\u{200D}👩\u{200D}👧 trip.png", "می\u{200C}خواهم.txt"] { XCTAssertEqual(Array(Storage.safeFileName(name).unicodeScalars), Array(name.unicodeScalars)) }
        XCTAssertEqual(Storage.safeFileName("invoice\u{202E}fdp.exe"), "invoice_fdp.exe")
        XCTAssertEqual(Storage.safeFileName("a\u{200B}b\u{2066}c\u{FEFF}d\u{0}.txt"), "a_b_c_d_.txt")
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
        Storage.pruneBlobs(in: dir, keeping: ["clip29"])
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
        let a = Node(key: key, name: "A", dir: dir)
        a.hubURL = "http://100.64.0.9:8787"
        a.stop()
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
        online.stop()

        // After a restart nobody has been heard from yet.
        let a = Node(key: key, name: "A", dir: dir)
        a.remove("b")
        a.learn(b, seen: false)
        XCTAssertTrue(a.peers.isEmpty, "another device still names it")
        a.stop()
        let again = Node(key: key, name: "A", dir: dir)
        again.learn(b, seen: false)
        XCTAssertTrue(again.peers.isEmpty)
        again.learn(b, seen: true)
        XCTAssertEqual(again.peers.map(\.info), [b], "it said hello")
        again.stop()
        let last = Node(key: key, name: "A", dir: dir)
        last.learn(b, seen: false)
        XCTAssertEqual(last.peers.map(\.info), [b])
    }

    /// B has moved, and C is where it was. Someone who hasn't heard of that names B's old address.
    func testOldNewsDoesntPutTwoDevicesAtOneAddress() {
        let a = Node(key: .generate(), name: "A", dir: tempDir())
        func info(_ id: String, _ last: Int) -> PeerInfo { PeerInfo(id: id, name: id, platform: "linux", addr: "100.64.0.\(last):8788", version: "1") }
        a.learn(info("b", 3), seen: true)
        a.learn(info("c", 2), seen: true)
        a.learn(info("b", 2), seen: false)
        XCTAssertEqual(Set(a.peers.map(\.info.addr)), ["100.64.0.2:8788", "100.64.0.3:8788"])
        // It has moved on, to where nobody was.
        a.learn(info("b", 4), seen: false)
        XCTAssertEqual(Set(a.peers.map(\.info.addr)), ["100.64.0.2:8788", "100.64.0.4:8788"])
    }

    /// B was set up from a copy of A's disk, and both go on: they have one ID between them.
    func testACopyOfAMacBecomesOneOfItsOwn() async throws {
        let key = GroupKey.generate()
        let (a, c) = await pair(key)
        try await Task.sleep(for: .milliseconds(200))
        let disk = dirs[0], copy = tempDir()
        try FileManager.default.copyItem(at: disk.appendingPathComponent("state.json"), to: copy.appendingPathComponent("state.json"))
        let b = Node(key: key, name: "B", dir: copy)
        await b.startLocal()
        let was = a.me.id
        XCTAssertEqual(b.me.id, was)

        // As a round does, which finds a device it doesn't know.
        await b.greet(a.me.addr)
        XCTAssertNotEqual(b.me.id, was)
        XCTAssertEqual(a.me.id, was, "one of them keeps it")
        XCTAssertTrue(sees(a, b) && sees(b, a))
        await b.catchUp()
        for (from, text) in [(a, "from A"), (b, "from B"), (c, "from C")] {
            from.share(kind: "text", text: text)
            await until(30) { [a, b, c].allSatisfy { $0.newest?.text == text } }
            for other in [a, b, c] { XCTAssertEqual(other.newest?.text, text) }
        }
        // For good, and saying hello to itself is no reason.
        let id = b.me.id
        await b.greet(b.me.addr)
        XCTAssertEqual(b.me.id, id)
        b.stop()
        XCTAssertEqual(Node(key: key, name: "B", dir: copy).me.id, id)
    }

    /// Nobody is greeted here.
    func testOnlyADeviceTailscaleCallsOfflineIsTakenForOffline() throws {
        let net = try XCTUnwrap(Tailnet.parse(Data("""
        {"Self":{"UserID":1,"HostName":"here","TailscaleIPs":["100.64.0.1"]},"Peer":{
            "a":{"UserID":1,"HostName":"mine","TailscaleIPs":["100.64.0.2"],"Online":true},
            "b":{"UserID":1,"HostName":"mine, off","TailscaleIPs":["100.64.0.3"],"Online":false},
            "c":{"UserID":2,"HostName":"tagged server","TailscaleIPs":["100.64.0.4"],"Online":true},
            "e":{"UserID":2,"HostName":"another","TailscaleIPs":["100.64.0.7"],"Online":true},
            "d":{"UserID":2,"HostName":"tagged, off","TailscaleIPs":["100.64.0.5"],"Online":false}}}
        """.utf8)))
        let node = Node(key: .generate(), name: "A", dir: tempDir())
        let all = [("a", 2), ("b", 3), ("c", 4), ("d", 5), ("gone from the tailnet", 6)]
        func info(_ id: String, _ last: Int) -> PeerInfo { PeerInfo(id: id, name: id, platform: "linux", addr: "100.64.0.\(last):8788") }
        for (id, last) in all { node.learn(info(id, last), seen: true) }
        var round = node.round(net)
        XCTAssertEqual(round.gone.sorted(), ["b", "d", "gone from the tailnet"], "c belongs to someone else on the tailnet, and is there")
        XCTAssertEqual(round.candidates, [])

        // Known, but not heard from yet: of those of others, only that one is asked.
        let started = Node(key: .generate(), name: "A", dir: tempDir())
        for (id, last) in all { started.learn(info(id, last), seen: false) }
        round = started.round(net)
        XCTAssertEqual(round.candidates.sorted(), ["100.64.0.2:8788", "100.64.0.4:8788"])
        XCTAssertEqual(round.gone, [])
    }

    func testAClockAtItsEndStaysThere() {
        let node = Node(key: .generate(), name: "A", dir: tempDir())
        func text(_ id: String, _ stamp: UInt64) -> Clip {
            Clip(id: id, origin: "b", originName: "b", stamp: stamp, kind: "text", text: id, size: 1, sha256: Data(id.utf8).sha256Hex, createdAt: "")
        }
        node.acceptGiven(text("last", .max))
        node.acceptGiven(text("later", 5))
        XCTAssertEqual(node.newest.map { [$0.id, "\($0.stamp)"] }, ["later", "\(UInt64.max)"])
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

    func testTailscaleIsAskedLessOftenThanKnownDevices() async {
        let (a, b) = await pair(.generate())
        let now = Date()
        a.lastScan = now
        _ = await sleep(b)
        await a.catchUp()
        XCTAssertTrue(a.isRoundDue(at: now.addingTimeInterval(60)), "B is missing")
        XCTAssertFalse(a.isScanDue(at: now.addingTimeInterval(60)), "but known")
        XCTAssertTrue(a.isScanDue(at: now.addingTimeInterval(300)))
        let alone = await device(.generate(), "Alone")
        alone.lastScan = now
        XCTAssertTrue(alone.isScanDue(at: now.addingTimeInterval(60)), "nobody is known yet")
    }

    func testADeviceThatComesAndGoesWritesNothing() async throws {
        let key = GroupKey.generate(), dir = tempDir(), a = Node(key: key, name: "A", dir: dir), b = await device(key, "B")
        await a.startLocal()
        await a.greet(b.me.addr)
        b.share(kind: "text", text: "first")
        await until { a.newest != nil }
        // Written as a new file each time.
        func written() throws -> Int? { try FileManager.default.attributesOfItem(atPath: dir.appendingPathComponent("state.json").path)[.systemFileNumber] as? Int }
        await until {
            let s = Storage.loadState(from: dir).state
            return s?.newest != nil && s?.clock == a.newest?.stamp
        }
        let before = try written()
        let port = await sleep(b)
        await a.catchUp()
        XCTAssertFalse(sees(a, b))
        await b.startLocal(port: port)
        await a.catchUp()
        XCTAssertTrue(sees(a, b))
        XCTAssertEqual(try written(), before)
        var renamed = b.me
        renamed.name = "New name"
        a.learn(renamed, seen: true)
        await until { (try? written()) != before }
        XCTAssertNotEqual(try written(), before)
        XCTAssertEqual(Storage.loadState(from: dir).state?.peers.map(\.name), ["New name"])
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
        let savedState = try String(contentsOf: dir.appendingPathComponent("state.json"), encoding: .utf8)
        let savedNewest = try String(contentsOf: dir.appendingPathComponent("newest.json"), encoding: .utf8)
        XCTAssertTrue(savedNewest.contains("sent first"))
        XCTAssertFalse(savedState.contains("sent first") || savedState.contains("received second") || savedState.contains("sent third"))
        XCTAssertFalse(savedNewest.contains("received second") || savedNewest.contains("sent third"))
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
        await until { Storage.loadState(from: dir).state?.newest?.id == "between" }
        XCTAssertEqual(Storage.loadState(from: dir).state?.newest?.id, "between")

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

    func testAFileNobodyWroteToIsNotReadAgain() async throws {
        let a = await device(.generate(), "A"), (url, data) = try file(1000)
        a.share(kind: "file", file: url, name: "f", mime: "x/y")
        // Reading it would fail.
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: url.path)
        XCTAssertEqual(a.heldFile(data.sha256Hex)?.path, url.path)
        try FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: url.path)
        XCTAssertNil(a.heldFile(data.sha256Hex))
    }

    // MARK: packed bodies, and hellos without what the other device has

    /// Writes down the headers of every request a node gets.
    private final class Heard: @unchecked Sendable {
        private let lock = NSLock()
        private var all: [[String: String]] = []
        init(_ n: Node) {
            let allows = n.server.allows
            n.server.allows = { h in self.lock.withLock { self.all.append(h) }; return allows(h) }
        }
        var requests: [[String: String]] { lock.withLock { all } }
        var last: [String: String] { requests.last ?? [:] }
    }

    private func get(_ n: Node, _ path: String, _ headers: [String: String] = [:], _ body: Data? = nil) async throws -> (HTTPURLResponse, Data) {
        var r = URLRequest(url: URL(string: "http://\(n.me.addr)\(path)")!)
        r.setValue(n.key.requestToken, forHTTPHeaderField: "X-TailClip-Key")
        for (k, v) in headers { r.setValue(v, forHTTPHeaderField: k) }
        if let body { r.httpMethod = "POST"; r.httpBody = body }
        let (d, resp) = try await URLSession(configuration: .ephemeral).data(for: r)
        return (resp as! HTTPURLResponse, d)
    }

    private let deflate = ["X-TailClip-Accept": "deflate"]
    /// Text that packs about as well as writing does.
    private let long = (0..<5_000).map { "line \($0 &* 7919 % 10_007), ünïcode ✓\n" }.joined()

    func testLongTextTravelsPackedBetweenDevicesThatCanUnpack() async throws {
        let (a, b) = await pair(.generate())
        let heard = Heard(b)
        XCTAssertTrue(a.taken(by: b.me.id).deflate && b.taken(by: a.me.id).deflate)
        a.share(kind: "text", text: long, html: "<b>\(long)</b>")
        await until { b.newest?.text == long }
        XCTAssertEqual(b.newest, a.newest)
        XCTAssertEqual(heard.last["x-tailclip-encoding"], "deflate")
        XCTAssertLessThan(Int(heard.last["content-length"] ?? "") ?? .max, long.utf8.count)
        a.share(kind: "text", text: "short")
        await until { b.newest?.text == "short" }
        XCTAssertNil(heard.last["x-tailclip-encoding"])
        XCTAssertEqual(heard.last["x-tailclip-accept"], "deflate, file=1000000")

        // The same for answers, if the device that asks can unpack them.
        a.share(kind: "text", text: long)
        await until { b.newest?.text == long }
        let (packed, small) = try await get(b, "/v1/hello", deflate), (plain, whole) = try await get(b, "/v1/hello")
        XCTAssertEqual(packed.value(forHTTPHeaderField: "X-TailClip-Encoding"), "deflate")
        XCTAssertEqual(packed.expectedContentLength, Int64(small.count))
        XCTAssertEqual(try JSONDecoder().decode(Hello.self, from: Packing.unpack(small, atMost: 1_000_000)).newest, a.newest)
        XCTAssertNil(plain.value(forHTTPHeaderField: "X-TailClip-Encoding"))
        XCTAssertEqual(plain.value(forHTTPHeaderField: "X-TailClip-Accept"), "deflate, file=1000000")
        XCTAssertEqual(try JSONDecoder().decode(Hello.self, from: whole).newest, a.newest)
        let c = await device(a.key, "C")
        await c.greet(b.me.addr)
        XCTAssertEqual(c.newest, a.newest)
    }

    func testADeviceThatDoesntSayItCanUnpackGetsItPlain() async throws {
        let reply = "HTTP/1.1 200 OK\r\nContent-Length: 31\r\nConnection: close\r\n\r\n{\"accepted\":true,\"newest\":null}"
        let a = await device(.generate(), "A")
        let old = try await answering(Data(reply.utf8)), info = PeerInfo(id: "old", name: "Old", platform: "linux", addr: old.addr)
        a.learn(info, seen: true)
        a.share(kind: "text", text: long)
        let asked = await old.asked()
        XCTAssertTrue(asked.contains("X-TailClip-Accept: deflate, file=1000000\r\n"), asked)
        XCTAssertFalse(asked.contains("X-TailClip-Encoding"), asked)

        // It could the last time, but has gone back to an older version since. That is what counts.
        let peer = Data(#"{"id":"old","name":"Old","platform":"linux","addr":"\#(old.addr)"}"#.utf8).base64urlNoPad
        _ = try await get(a, "/v1/newest", ["X-TailClip-Peer": peer].merging(deflate) { $1 })
        XCTAssertTrue(a.taken(by: "old").deflate)
        _ = try await get(a, "/v1/newest", ["X-TailClip-Peer": peer])
        XCTAssertFalse(a.taken(by: "old").deflate)
    }

    func testWhatIsTurnedDownPackedIsSentOnceMorePlain() async throws {
        for (status, tries) in [(400, ["deflate", nil]), (415, ["deflate", nil]), (413, ["deflate"]), (401, ["deflate"]), (500, ["deflate"])] as [(Int, [String?])] {
            let a = await device(.generate(), "A"), other = HTTPServer()
            var got: [String?] = [], text: String?
            let long = long
            other.listen(on: "127.0.0.1", port: 0)
            await until { (other.port ?? 0) != 0 }
            defer { other.stop() }
            let info = PeerInfo(id: "x", name: "X", platform: "linux", addr: "127.0.0.1:\(other.port!)")
            other.handler = { r in
                if r.path == "/v1/hello" { return .json(Hello(me: info, clock: 0, newest: nil, peers: [])) }
                got.append(r.headers["x-tailclip-encoding"])
                if got.last != .some(nil) { return .refusal(status) }
                text = try? JSONDecoder().decode(Clip.self, from: r.body).text
                return .json(PushReply(accepted: true, newest: nil))
            }
            await a.greet(info.addr)
            a.share(kind: "text", text: long)
            await until { got.count == tries.count }
            try await Task.sleep(for: .milliseconds(150))
            XCTAssertEqual(got, tries, "\(status)")
            XCTAssertEqual(text == long, tries.count == 2, "\(status)")
            XCTAssertEqual(a.peers.map(\.online), [status != 401], "\(status)")
        }
    }

    /// The text of a blob's answer as it goes over the wire, and what is in its chunks.
    private func wire(_ n: Node, _ sha: String, _ more: String = "") async -> (head: String, body: Data) {
        let all = await read(from: n.server.port!, sending: "GET /v1/blob/\(sha) HTTP/1.1\r\nX-TailClip-Key: \(n.key.requestToken)\r\n\(more)\r\n", pause: .zero)
        let end = all.range(of: Data("\r\n\r\n".utf8))!
        let head = String(decoding: all[..<end.lowerBound], as: UTF8.self)
        guard head.contains("chunked") else { return (head, Data(all[end.upperBound...])) }
        var body = Data(), at = end.upperBound
        while let line = all[at...].range(of: Data("\r\n".utf8)), let n = Int(String(decoding: all[at..<line.lowerBound], as: UTF8.self), radix: 16) {
            body += all[line.upperBound..<line.upperBound + n]
            at = line.upperBound + n + 2
            if n == 0 { XCTAssertEqual(at, all.endIndex, "nothing after the last chunk"); return (head, body) }
        }
        XCTFail("the last chunk is missing")
        return (head, body)
    }

    func testFilesThatShrinkTravelPacked() async throws {
        let (a, b) = await pair(.generate())
        var random = SystemRandomNumberGenerator()
        let noise = Data((0..<250_000).flatMap { _ in withUnsafeBytes(of: random.next() as UInt64) { Array($0) } })
        // Long stretches of nothing too: whole pieces of them pack to no bytes at all at first.
        for (name, data, packs) in [("log.txt", Data(String(repeating: long, count: 20).utf8), true), ("empty.bin", Data(count: 6_000_000), true), ("photo.jpg", noise, false), ("tiny", Data("tiny".utf8), false)] {
            let file = tempDir().appendingPathComponent(name)
            try data.write(to: file)
            let clip = try XCTUnwrap(a.share(kind: "file", file: file, name: name, mime: "text/plain"))
            await until { b.newest == clip }
            let (head, body) = await wire(a, clip.sha256, "X-TailClip-Accept: deflate\r\n")
            XCTAssertEqual(head.contains("X-TailClip-Encoding: deflate"), packs, name)
            XCTAssertEqual(head.contains("Content-Length"), !packs, name)
            XCTAssertEqual(packs ? try Packing.unpack(body, atMost: data.count) : body, data, name)
            let plain = await wire(a, clip.sha256)
            XCTAssertFalse(plain.head.contains("Encoding"), name)
            XCTAssertEqual(plain.body, data, name)
            let got = await b.fetchBlob(clip)
            XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), data, name)

            guard packs else { continue }
            // While too many are being packed, it goes as it is.
            let turns = a.server.packingTurns
            let take = { (most: TimeInterval) in turns.wait(timeout: .now() + most) == .success }
            for _ in 0..<8 { XCTAssertTrue(take(5)) }
            XCTAssertFalse(take(0), "all were given back, and no more than that")
            let busy = await wire(a, clip.sha256, "X-TailClip-Accept: deflate\r\n")
            XCTAssertFalse(busy.head.contains("Encoding"), name)
            XCTAssertEqual(busy.body, data, name)
            for _ in 0..<8 { turns.signal() }

            // The rest of it, packed by itself.
            let rest = await wire(a, clip.sha256, "X-TailClip-Accept: deflate\r\nRange: bytes=1000001-\r\n")
            XCTAssertTrue(rest.head.hasPrefix("HTTP/1.1 206") && rest.head.contains("Content-Range: bytes 1000001-\(data.count - 1)/\(data.count)\r\n"), rest.head)
            XCTAssertEqual(try Packing.unpack(rest.body, atMost: data.count), data[1_000_001...])
        }
    }

    /// An answer with a file packed, in one chunk; without the end if it is `cut`.
    private func packedAnswer(_ packed: Data, cut: Bool = false, status: String = "200 OK") -> Data {
        Data("HTTP/1.1 \(status)\r\nTransfer-Encoding: chunked\r\nX-TailClip-Encoding: deflate\r\nConnection: close\r\n\r\n\(String(packed.count, radix: 16))\r\n".utf8) + packed + Data((cut ? "\r\n" : "\r\n0\r\n\r\n").utf8)
    }

    func testAPackedFileThatWasCutOffGoesOnWhereItStopped() async throws {
        let key = GroupKey.generate(), a = await device(key, "A")
        let data = Data((0..<60_000).map { "\($0 &* 7919 % 100_003) of it\n" }.joined().utf8), whole = try XCTUnwrap(Packing.pack(data))
        let file = tempDir().appendingPathComponent("log.txt")
        try data.write(to: file)
        let clip = try XCTUnwrap(a.share(kind: "file", file: file, name: "log.txt", mime: "text/plain"))
        // Cut in the middle of a chunk, between two, by a device that says that this was all, and in
        // the middle of a part that was only stored.
        let half = whole.prefix(whole.count / 2), packer = FilePacker()
        var stored = Data()
        packer.stores = true
        try packer.feed(data, last: true) { stored.append(contentsOf: $0) }
        for answer in [packedAnswer(whole).prefix(whole.count / 2), packedAnswer(half, cut: true), packedAnswer(half), packedAnswer(stored.prefix(stored.count / 2), cut: true)] {
            let dir = tempDir(), left = dir.appendingPathComponent("blobs/\(clip.sha256).part")
            // Hangs up once half of it is on the disk: what comes together with the end can get lost.
            let device = try await answering(Data(answer)) {
                let parts = (try? FileManager.default.contentsOfDirectory(at: left.deletingLastPathComponent(), includingPropertiesForKeys: nil)) ?? []
                return parts.contains { ((try? Data(contentsOf: $0))?.count ?? 0) > 100_000 }
            }
            let b = Node(key: key, name: "B", dir: dir)
            b.learn(PeerInfo(id: "half", name: "Half", platform: "linux", addr: device.addr), seen: true)
            let nothing = await b.fetchBlob(clip)
            XCTAssertNil(nothing)
            _ = await device.asked()
            XCTAssertEqual(b.peers.map(\.online), [false], "so that its next hello counts as coming back")
            let here = try Data(contentsOf: left)
            XCTAssertGreaterThan(here.count, 100_000)
            XCTAssertEqual(here, data.prefix(here.count), "unpacked")

            let heard = Heard(a)
            b.learn(a.me, seen: true)
            let got = await b.fetchBlob(clip)
            XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), data)
            XCTAssertEqual(heard.last["range"], "bytes=\(here.count)-", "it counts the file's bytes, not the packed ones")
        }
    }

    func testWhatUnpacksToMoreThanItMayIsntTaken() async throws {
        let bomb = try XCTUnwrap(Packing.pack(Data(count: 60_000_000)))
        XCTAssertLessThan(bomb.count, 300_000)
        let a = await device(.generate(), "A")
        let clip = Clip(id: "c", origin: "x", originName: "X", stamp: 5, kind: "file", name: "f", size: 100_000, sha256: Data(count: 100_000).sha256Hex, createdAt: "")
        let device = try await answering(packedAnswer(bomb))
        let info = PeerInfo(id: "x", name: "X", platform: "linux", addr: device.addr)
        a.learn(info, seen: true)
        let nothing = await a.fetchBlob(clip)
        XCTAssertNil(nothing)
        _ = await device.asked()
        XCTAssertTrue(a.peers[0].online)
        let kept = try FileManager.default.contentsOfDirectory(atPath: XCTUnwrap(dirs.last).appendingPathComponent("blobs").path)
        XCTAssertEqual(kept, [], "it can't be the start of this file")
        let hello = try await answering(Data("HTTP/1.1 200 OK\r\nContent-Length: \(bomb.count)\r\nX-TailClip-Encoding: deflate\r\nConnection: close\r\n\r\n".utf8) + bomb)
        let answered = await a.greet(hello.addr)
        XCTAssertFalse(answered)
        _ = await hello.asked()
    }

    func testAHelloLeavesOutWhatTheOtherDeviceHas() async throws {
        let (a, b) = await pair(.generate())
        a.share(kind: "text", text: "secret plans", html: "<b>secret plans</b>")
        await until { b.newest?.html != nil }
        let clip = try XCTUnwrap(b.newest)
        func hello(_ have: String?) async throws -> Clip? { try await JSONDecoder().decode(Hello.self, from: get(b, "/v1/hello", have.map { ["X-TailClip-Have": $0] } ?? [:]).1).newest }
        var bare = clip
        (bare.text, bare.html) = (nil, nil)
        // The same clip, a later one, and one made at the same moment by a "greater" device.
        for have in [try XCTUnwrap(clip.place.header), "\(clip.stamp + 1)-a", "\(clip.stamp)-zz-top"] {
            let newest = try await hello(have)
            XCTAssertEqual(newest, bare, have)
        }
        for have in [nil, "\(clip.stamp - 1)-zz", "\(clip.stamp)-0", "nonsense", "-5-a", "", "\(clip.stamp + 1)"] {
            let newest = try await hello(have)
            XCTAssertEqual(newest, clip, have ?? "no header")
        }
        let newest = try await get(b, "/v1/newest", ["X-TailClip-Have": try XCTUnwrap(clip.place.header)]).1
        XCTAssertEqual(try JSONDecoder().decode(Clip.self, from: newest), clip)

        // Turned down: with the newer clip, but only the name of the one that was sent.
        for (stamp, answer) in [(clip.stamp, bare), (1, clip)] {
            var sent = clip
            (sent.stamp, sent.text) = (stamp, "other")
            let reply = try await JSONDecoder().decode(PushReply.self, from: get(b, "/v1/clip", [:], jsonEncoder.encode(sent)).1)
            XCTAssertFalse(reply.accepted)
            XCTAssertEqual(reply.newest, answer)
        }

        // This Mac says what it has, and only that.
        let heard = Heard(b)
        await a.greet(b.me.addr)
        XCTAssertEqual(heard.last["x-tailclip-have"], clip.place.header)
        XCTAssertEqual(a.newest, clip)
        let c = await device(a.key, "C")
        await c.greet(b.me.addr)
        XCTAssertNil(heard.last["x-tailclip-have"])
        XCTAssertEqual(c.newest, clip)
    }

    func testATextWithoutItsTextIsNeverTaken() async throws {
        let (a, _) = await pair(.generate())
        var bare = try XCTUnwrap(a.newest)
        (bare.id, bare.stamp, bare.text) = ("bare", bare.stamp + 1_000, nil)
        XCTAssertFalse(a.accept(bare, how: "received"))
        a.acceptGiven(bare)
        XCTAssertEqual(a.newest?.text, "first")
        XCTAssertEqual(a.recent.compactMap(\.text), ["first"])
    }

    // MARK: a small file with its clip

    /// Another device that does as it is told: each connection gets the next of `answers`, and
    /// those after them the last.
    private final class Other: @unchecked Sendable {
        enum Answer {
            case status(Int, String = "{\"accepted\":true,\"newest\":null}")
            /// Just this, and the end of the connection.
            case bytes(Data)
            /// The same byte by byte.
            case slowly(Data)
            /// This over and over, after the first.
            case forever(Data, Data)
            /// Nothing, and the connection stays open.
            case silence
            /// An answer after that many seconds.
            case late(TimeInterval, Int)
            /// Just this, once told to with `release`.
            case held(Data)
            /// This, and nothing more until `finish`.
            case stuck(Data)
        }

        struct Request { var head: String, body: Data
            /// The bytes of a file it says it has.
            var file: Int? { head.components(separatedBy: "X-TailClip-File: ").dropFirst().first.flatMap { Int($0.prefix { !$0.isNewline }) } }
        }

        private let l = try! NWListener.local(), queue = DispatchQueue(label: "other")
        private var answers: [Answer], open: [NWConnection] = [], got: [Request] = [], made = 0, left = 0
        var accepts = "deflate, file=1000000"
        /// Reads 3 kB every 50 ms.
        var slowly = false
        /// What it does with a hello on the side: count it and its connection as any other, answer it after so
        /// many seconds or not before a time, or nothing.
        enum Hello { case counts, after(TimeInterval), stalls(until: Date), ignored }
        var hello = Hello.counts
        var says = "{}"
        private var stuck: NWConnection?
        /// What it answers to who asks for one of these files, by SHA-256.
        var files: [String: Answer] = [:]
        func hangUpStuck() { queue.sync { stuck?.cancel(); stuck = nil } }

        init(_ answers: [Answer]) {
            self.answers = answers
            l.newConnectionHandler = { [weak self] c in self?.accept(c) }
            l.start(queue: queue)
        }

        var port: UInt16 { queue.sync { l.port?.rawValue ?? 0 } }
        var requests: [Request] { queue.sync { got } }
        var connections: Int { queue.sync { made } }
        /// Those of them that ended without a request.
        var unused: Int { queue.sync { left } }
        /// The listener takes a moment to close. Who still gets through to it meanwhile is hung up on.
        private var stopped = false
        func stop() { queue.sync { stopped = true; l.cancel(); open.forEach { $0.cancel() } } }
        func hangUp() { queue.sync { open.forEach { $0.cancel() } } }
        private var held: [() -> Void] = []
        func release() { queue.sync { held.forEach { $0() }; held = [] } }

        private func accept(_ c: NWConnection) {
            if stopped { return c.cancel() }
            made += 1
            open.append(c)
            c.start(queue: queue)
            var all = Data()
            func more() {
                c.receive(minimumIncompleteLength: 1, maximumLength: self.slowly ? 3_000 : 1 << 20) { d, _, done, e in
                    all += d ?? Data()
                    if let end = all.range(of: Data("\r\n\r\n".utf8)) {
                        let head = String(decoding: all[..<end.lowerBound], as: UTF8.self) + "\r\n", body = all[end.upperBound...]
                        let length = head.lowercased().components(separatedBy: "content-length: ").dropFirst().first.flatMap { Int($0.prefix { !$0.isNewline }) }
                        if body.count >= length ?? 0 { return self.answer(Request(head: head, body: Data(body)), on: c) }
                    }
                    if done || e != nil { self.left += 1; c.cancel() } else if self.slowly { self.queue.asyncAfter(deadline: .now() + 0.05, execute: more) } else { more() }
                }
            }
            more()
        }

        /// The rest of what it held back.
        func finish(_ d: Data) { queue.sync { stuck?.send(content: d, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in }) } }

        private func late(_ seconds: TimeInterval, _ status: Int, on c: NWConnection) {
            let text = "HTTP/1.1 \(status) Whatever\r\nX-TailClip-Accept: \(accepts)\r\nContent-Length: \(says.utf8.count)\r\n\r\n\(says)"
            queue.asyncAfter(deadline: .now() + seconds) { c.send(content: Data(text.utf8), completion: .contentProcessed { _ in c.cancel() }) }
        }

        private func answer(_ r: Request, on c: NWConnection) {
            if r.head.hasPrefix("GET /v1/hello ") {
                if case .counts = hello {} else { made -= 1 }
                switch hello {
                case .counts: break
                case .after(let seconds): return late(seconds, 200, on: c)
                case .stalls(let end): return late(max(0, end.timeIntervalSinceNow), 200, on: c)
                case .ignored: return
                }
            }
            got.append(r)
            switch files.first(where: { r.head.contains($0.key) })?.value ?? (answers.count > 1 ? answers.removeFirst() : answers[0]) {
            case .status(let status, let body):
                let text = "HTTP/1.1 \(status) Whatever\r\nX-TailClip-Accept: \(accepts)\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)"
                c.send(content: Data(text.utf8), completion: .contentProcessed { _ in c.cancel() })
            case .bytes(let d):
                c.send(content: d, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in c.cancel() })
            case .held(let d):
                held.append { c.send(content: d, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in c.cancel() }) }
            case .slowly(let d):
                func next(_ d: Data) {
                    guard let byte = d.first else { return c.cancel() }
                    c.send(content: Data([byte]), completion: .contentProcessed { _ in self.queue.asyncAfter(deadline: .now() + 0.002) { next(d.dropFirst()) } })
                }
                next(d)
            case .forever(let head, let more):
                func next(_ d: Data) { c.send(content: d, completion: .contentProcessed { if $0 == nil { next(more) } }) }
                next(head)
            case .silence: break
            case .late(let seconds, let status): late(seconds, status, on: c)
            case .stuck(let start):
                stuck = c
                c.send(content: start, completion: .contentProcessed { _ in })
            }
        }

        /// Makes it known to `n`, with what it accepts.
        func join(_ n: Node, _ get: (Node, String, [String: String]) async throws -> Void) async throws {
            while port == 0 { try await Task.sleep(for: .milliseconds(5)) }
            let peer = Data(#"{"id":"other","name":"Other","platform":"linux","addr":"127.0.0.1:\#(port)"}"#.utf8).base64urlNoPad
            try await get(n, "/v1/newest", ["X-TailClip-Peer": peer, "X-TailClip-Accept": accepts])
        }
    }

    private func other(of n: Node, accepts: String? = nil, _ answers: Other.Answer...) async throws -> Other {
        let o = Other(answers)
        if let accepts { o.accepts = accepts }
        try await o.join(n) { _ = try await self.get($0, $1, $2) }
        return o
    }

    private func file(_ bytes: Int, _ first: UInt8 = 0) throws -> (url: URL, data: Data) {
        let url = tempDir().appendingPathComponent("a file"), data = Data([first]) + Data((0..<max(0, bytes - 1)).map { _ in UInt8.random(in: 0...255) })
        try data.prefix(bytes).write(to: url)
        return (url, data.prefix(bytes))
    }

    func testASmallFileComesWithItsClip() async throws {
        let (a, b) = await pair(.generate())
        let toA = Heard(a), toB = Heard(b)
        // More than are kept, so that room is made as well.
        for i in 0..<UInt8(Storage.keepBlobs + 3) {
            let (url, data) = try file(30_000, i)
            var there: Data?
            b.onReceived = { c in there = b.heldFile(c.sha256).flatMap { try? Data(contentsOf: $0) } }
            a.share(kind: "image", file: url, name: "a.png", mime: "image/png")
            await until { there != nil }
            XCTAssertEqual(there, data, "there as soon as the app hears of it")
        }
        XCTAssertEqual(toB.last["x-tailclip-file"], "30000")
        XCTAssertEqual(toA.requests.count, 0, "nothing was asked for")
        let blobs = try XCTUnwrap(b.heldFile(b.newest?.sha256 ?? "")).deletingLastPathComponent()
        await until { try! FileManager.default.contentsOfDirectory(atPath: blobs.path).count == Storage.keepBlobs }
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path).count, Storage.keepBlobs)

        // Others get it from here, too, and whoever sent it has it.
        let (r, _) = try await get(b, "/v1/blob/\(a.newest!.sha256)")
        XCTAssertEqual(r.statusCode, 200)
        b.share(kind: "text", text: "between")
        await until { a.newest?.text == "between" }
        b.share(kind: "image", file: b.heldFile(b.recent[1].sha256)!, name: "a.png", mime: "image/png")
        await until { a.newest?.kind == "image" }
        XCTAssertEqual(a.newest?.kind, "image")
        XCTAssertNil(toA.last["x-tailclip-file"])
    }

    func testOnlyASmallNewFileGoesAlongToWhoTakesIt() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, accepts: "deflate, file=1000", .status(200))
        defer { o.stop() }
        func share(_ f: (url: URL, data: Data), _ change: Bool = false) async -> Int? {
            let before = o.requests.count, contents = Node.Contents(f.url)
            a.share(kind: "file", file: f.url, name: "f", mime: "x/y", contents: contents)
            await until { o.requests.count > before }
            XCTAssertEqual(o.requests.count, before + 1)
            guard let r = o.requests.last else { return nil }
            let clip = try? JSONDecoder().decode(Clip.self, from: r.body.dropLast(r.file ?? 0))
            XCTAssertEqual(clip?.sha256, contents?.sha)
            if let n = r.file { XCTAssertEqual(r.body.suffix(n), f.data) }
            return r.file
        }
        let fits = try file(1000)
        var sent = await share(fits)
        XCTAssertEqual(sent, 1000)
        sent = await share(fits)
        XCTAssertNil(sent, "it may be there by now")
        sent = await share(try file(1001))
        XCTAssertNil(sent, "more than it takes")
        sent = await share(try file(0))
        XCTAssertNil(sent, "empty")
        sent = await share(try file(1))
        XCTAssertEqual(sent, 1)

        // Received before.
        let came = try file(500), sha = came.data.sha256Hex
        let clip = Clip(id: "c", origin: "z", originName: "Z", stamp: a.stampNow() + 1, kind: "file", text: nil, name: "f", mime: "x/y", size: 500, sha256: sha, createdAt: "")
        _ = try await get(a, "/v1/clip", ["X-TailClip-File": "500"], jsonEncoder.encode(clip) + came.data)
        XCTAssertNotNil(a.heldFile(sha))
        // It says so with its answer, which counts from the next clip on.
        o.accepts = "file=5000000"
        sent = await share(came)
        XCTAssertNil(sent)

        // Whatever a device says, no more than the protocol allows.
        await until { a.taken(by: "other").file > 1000 }
        sent = await share(try file(1_000_001))
        XCTAssertNil(sent)
        o.accepts = "deflate"
        sent = await share(try file(1_000_000))
        XCTAssertEqual(sent, 1_000_000)
        await until { a.taken(by: "other").file == 0 }
        sent = await share(try file(10))
        XCTAssertNil(sent)
    }

    func testAClipWhoseFileIsntWantedAfterAllGoesWithoutIt() async throws {
        let refused: [(Other.Answer, again: Bool, online: Bool)] = [
            (.status(400), true, true), (.status(422), true, true), (.bytes(Data()), true, true), (.bytes(Data("HTTP/1.1 20".utf8)), true, true),
            (.status(413), false, true), (.status(500), false, true), (.status(401), false, false),
        ]
        for (answer, again, online) in refused {
            let a = await device(.generate(), "A"), o = try await other(of: a, answer, .status(200))
            defer { o.stop() }
            a.share(kind: "file", file: try file(700).url, name: "f", mime: "x/y")
            await until { o.requests.count == (again ? 2 : 1) }
            try await Task.sleep(for: .milliseconds(100))
            XCTAssertEqual(o.requests.map(\.file), again ? [700, nil] : [700], "\(answer)")
            XCTAssertEqual(a.peers.map(\.online), [online], "\(answer)")
        }
    }

    func testAFileThatComesAlongIsKeptOnlyIfAllIsRight() async throws {
        let b = await device(.generate(), "B")
        let blobs = dirs.last!.appendingPathComponent("blobs"), right = Data("right".utf8), wrong = Data("wrong".utf8)
        var heard: [String] = [], stamp = b.stampNow() + 100
        b.onReceived = { heard.append($0.id) }
        func clip(_ sha: String = right.sha256Hex, _ size: UInt64 = 5, kind: String = "file", stamp: UInt64) -> Clip {
            Clip(id: "\(stamp)", origin: "z", originName: "Z", stamp: stamp, kind: kind, text: kind == "text" ? "right" : nil, name: "f", mime: "x/y", size: size, sha256: sha, createdAt: "")
        }
        func post(_ c: Clip, _ file: Data, _ path: String = "/v1/clip", key: Bool = true) async throws -> Int {
            try await get(b, path, ["X-TailClip-File": "\(file.count)"].merging(key ? [:] : ["X-TailClip-Key": "x"]) { $1 }, jsonEncoder.encode(c) + file).0.statusCode
        }
        func here() throws -> [String] { try FileManager.default.contentsOfDirectory(atPath: blobs.path) }

        // The clip counts all the same; its file can still be fetched.
        for (c, file) in [(clip(stamp: stamp), wrong), (clip(right.sha256Hex, 6, stamp: stamp + 1), right), (clip("../../../escaped", stamp: stamp + 2), right),
                          (clip(right.sha256Hex.uppercased(), stamp: stamp + 3), right), (clip(kind: "text", stamp: stamp + 4), right)] {
            let status = try await post(c, file)
            XCTAssertEqual(status, 200)
            XCTAssertEqual(b.newest?.id, c.id)
            XCTAssertEqual(try here(), [], c.id)
        }
        stamp += 10
        // Not wanted here, whatever the other device thinks.
        b.fetchesFiles = false
        var status = try await post(clip(stamp: stamp), right)
        XCTAssertEqual(status, 200)
        XCTAssertEqual(b.newest?.id, "\(stamp)")
        XCTAssertEqual(try here(), [])
        let (r, _) = try await get(b, "/v1/hello")
        XCTAssertEqual(r.value(forHTTPHeaderField: "X-TailClip-Accept"), "deflate")
        b.fetchesFiles = true
        // Too late, or from a stranger.
        status = try await post(clip(stamp: 1), right)
        XCTAssertEqual(status, 200)
        XCTAssertEqual(try here(), [])
        status = try await post(clip(stamp: stamp + 1), right, key: false)
        XCTAssertEqual(status, 401)
        XCTAssertEqual(try here(), [])
        XCTAssertNil(b.heldFile(right.sha256Hex))

        for (path, data) in [("/v1/clip", right), ("/v1/give", wrong)] {
            stamp += 5
            status = try await post(clip(data.sha256Hex, stamp: stamp), data, path)
            XCTAssertEqual(status, 200)
            XCTAssertEqual(try b.heldFile(data.sha256Hex).map { try Data(contentsOf: $0) }, data)
        }
        XCTAssertEqual(try Set(here()), [right.sha256Hex, wrong.sha256Hex])
        await until { heard.last == "\(stamp)" }
        XCTAssertEqual(heard.last, "\(stamp)")
    }

    func testAFileThatTakesTooLongIsLeftOutForAWhile() async throws {
        for early in [false, true] {
            let a = await device(.generate(), "A"), o = try await other(of: a, .silence, .status(200))
            defer { o.stop() }
            o.hello = .after(0)
            if early {
                a.getReady()
                await until { o.connections == 1 }
            }
            let url = try file(1_000_000).url, started = Date()
            a.share(kind: "file", file: url, name: "f", mime: "x/y")
            await until { o.requests.count == 1 }
            await until { a.taken(by: "other").file == 0 }
            let took = Date().timeIntervalSince(started)
            XCTAssertTrue((4.8..<8).contains(took), "\(took) s")
            await until { o.requests.count == 2 }
            XCTAssertEqual(o.requests.map(\.file), [1_000_000, nil])
            a.share(kind: "file", file: try file(600).url, name: "f", mime: "x/y")
            await until { o.requests.count == 3 }
            XCTAssertEqual(o.requests.map(\.file), [1_000_000, nil, nil])
            XCTAssertEqual(a.peers.map(\.online), [true])
        }
    }

    func testASmallFileHasAsLongAsALargerOne() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .late(3.5, 200))
        defer { o.stop() }
        o.hello = .after(0)
        a.share(kind: "file", file: try file(700).url, name: "f", mime: "x/y")
        await until { o.requests.count == 1 }
        // Longer than the 3 s for connecting, and less than the 5 s for the answer.
        try await Task.sleep(for: .seconds(4.5))
        XCTAssertEqual(o.requests.map(\.file), [700])
        XCTAssertEqual(a.peers.map(\.online), [true])
    }

    /// Side by side, as each of them takes a while.
    func testAShortTextOutlastsAPauseLikeALongOne() async throws {
        async let a: Void = overAPause(7, early: false), b: Void = overAPause(7, early: true)
        async let c: Void = overAPause(12, early: false), d: Void = overAPause(12, early: true)
        _ = try await (a, b, c, d)
    }

    /// Nothing gets through to the other device for `pause` seconds, as on a train.
    private func overAPause(_ pause: TimeInterval, early: Bool) async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .late(pause, 200))
        defer { o.stop() }
        o.hello = .stalls(until: Date() + pause)
        if early {
            a.getReady()
            await until { o.connections == 1 }
        }
        o.hello = .stalls(until: Date() + pause)
        a.share(kind: "text", text: "on its way")
        // One that says nothing at all for 10 s may have gone.
        var always = true
        for _ in 0..<Int(pause * 10 + 15) {
            always = always && a.peers.map(\.online) == [true]
            try await Task.sleep(for: .milliseconds(100))
        }
        await until { a.peers.map(\.online) == [true] }
        XCTAssertEqual(a.peers.map(\.online), [true], "\(pause) s, early \(early)")
        XCTAssertTrue(always || pause > 10, "\(pause) s, early \(early)")
        XCTAssertEqual(o.requests.count, 1, "\(pause) s, early \(early)")
    }

    /// The system still takes its calls, and nobody answers them.
    func testADeviceThatIsFrozenIsOfflineSoonWhateverItWasSent() async throws {
        async let a: Void = frozen(early: false), b: Void = frozen(early: true)
        _ = try await (a, b)
    }

    private func frozen(early: Bool) async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .silence)
        defer { o.stop() }
        o.hello = .ignored
        if early {
            a.getReady()
            await until { o.connections == 1 }
        }
        let started = Date()
        a.share(kind: "text", text: "short")
        await until(30) { a.peers.map(\.online) == [false] }
        let took = Date().timeIntervalSince(started)
        XCTAssertTrue((5..<20).contains(took), "\(took) s, early \(early)")
        // Nor is it sent a second time, once the time for the first is over.
        try await Task.sleep(for: .seconds(max(0, 18 - took)))
        XCTAssertEqual(o.requests.count, 1, "early \(early)")
    }

    func testATextThatWaitsForItsAnswerHoldsUpNoNewerOne() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .late(7, 200), .status(200))
        defer { o.stop() }
        o.hello = .after(0)
        a.share(kind: "text", text: "older")
        await until { o.requests.count == 1 }
        let started = Date()
        a.share(kind: "text", text: "newer")
        await until { o.requests.count == 2 }
        XCTAssertLessThan(Date().timeIntervalSince(started), 4)
        XCTAssertEqual(try o.requests.map { try JSONDecoder().decode(Clip.self, from: $0.body).text }, ["older", "newer"])
        try await Task.sleep(for: .seconds(8))
        XCTAssertEqual(a.peers.map(\.online), [true])
        XCTAssertEqual(o.requests.count, 2)
        XCTAssertEqual(a.newest?.text, "newer")
    }

    func testAFileThatMovesSlowlyHasNoMoreTime() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .status(200))
        defer { o.stop() }
        // 60 kB/s, in steps that are far shorter than any limit.
        o.slowly = true
        o.hello = .after(0)
        let url = try file(1_000_000).url, started = Date()
        a.share(kind: "file", file: url, name: "f", mime: "x/y")
        await until(10) { a.taken(by: "other").file == 0 }
        let took = Date().timeIntervalSince(started)
        XCTAssertTrue((4.8..<8).contains(took), "\(took) s")
        await until { o.requests.count == 1 }
        XCTAssertEqual(o.requests.map(\.file), [nil])
        XCTAssertEqual(a.peers.map(\.online), [true])
    }

    func testTheTryAfterAFileThatTookTooLongHasMoreTime() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .silence, .late(7, 200))
        defer { o.stop() }
        o.hello = .after(0)
        a.share(kind: "file", file: try file(100_000).url, name: "f", mime: "x/y")
        await until(10) { a.taken(by: "other").file == 0 }
        XCTAssertEqual(a.taken(by: "other").file, 0, "whatever comes of the second try")
        await until { o.requests.count == 2 }
        // Longer than the file itself had.
        try await Task.sleep(for: .seconds(7.5))
        XCTAssertEqual(a.peers.map(\.online), [true])
        XCTAssertEqual(o.requests.count, 2)
    }

    func testADeviceThatIsAsleepIsntWaitedForAsLongAsItsFileWouldTake() async throws {
        let a = await device(.generate(), "A")
        // macOS answers for no address of this kind but 127.0.0.1: connecting neither works nor fails.
        let peer = Data(#"{"id":"other","name":"Other","platform":"linux","addr":"127.0.0.77:8788"}"#.utf8).base64urlNoPad
        _ = try await get(a, "/v1/newest", ["X-TailClip-Peer": peer, "X-TailClip-Accept": "file=1000000"])
        let url = try file(1_000_000).url, started = Date()
        a.share(kind: "file", file: url, name: "f", mime: "x/y")
        await until(20) { !a.peers.contains(where: \.online) }
        let took = Date().timeIntervalSince(started)
        XCTAssertTrue((2.8..<8).contains(took), "\(took) s")
        XCTAssertEqual(a.taken(by: "other").file, 1_000_000, "not because of the file")
    }

    func testAnEndBeforeAnyoneWaitsForItIsntLost() async {
        // As with a request of a task that was cancelled already.
        let early = Ending<Int>(), late = Ending<Int>(), both = expectation(description: "both ended")
        early.come(1)
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.1) { late.come(2) }
        Task {
            let ends = [await early.wait(), await late.wait()]
            XCTAssertEqual(ends, [1, 2])
            both.fulfill()
        }
        await fulfillment(of: [both], timeout: 5)

        let (a, b) = await pair(.generate())
        let asking = Task {
            while !Task.isCancelled { await Task.yield() }
            return await b.greet(a.me.addr)
        }
        asking.cancel()
        let answered = await asking.value
        XCTAssertFalse(answered)
    }

    func testAFileEditedWhileItIsSharedIsntTrusted() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .status(200)), f = try file(700)
        defer { o.stop() }
        let contents = try XCTUnwrap(Node.Contents(f.url))
        try Data(count: 700).write(to: f.url)
        a.share(kind: "file", file: f.url, name: "f", mime: "x/y", contents: contents)
        await until { o.requests.count == 1 }
        XCTAssertEqual(o.requests.map(\.file), [nil])
        let (r, _) = try await get(a, "/v1/blob/\(contents.sha)")
        XCTAssertEqual(r.statusCode, 404)
    }

    func testTheNewestClipsFileStaysWhateverElseComes() async throws {
        let b = await device(.generate(), "B"), blobs = dirs.last!.appendingPathComponent("blobs")
        func post(_ path: String, _ stamp: UInt64, _ text: String) async throws -> String {
            let d = Data(text.utf8)
            let c = Clip(id: text, origin: "z", originName: "Z", stamp: stamp, kind: "file", text: nil, name: "f", mime: "x/y", size: UInt64(d.count), sha256: d.sha256Hex, createdAt: "")
            _ = try await get(b, path, ["X-TailClip-File": "\(d.count)"], jsonEncoder.encode(c) + d)
            return c.sha256
        }
        let now = b.stampNow(), given = try await post("/v1/give", now + 1000, "for this Mac")
        try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -1000)], ofItemAtPath: blobs.appendingPathComponent(given).path)
        for i in 1...UInt64(Storage.keepBlobs + 2) { _ = try await post("/v1/clip", now + i, "clip \(i)") }
        b.stop()  // Waits until all is written.
        XCTAssertEqual(b.newest?.sha256, given)
        XCTAssertNotNil(b.heldFile(given))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path).count, Storage.keepBlobs)
    }

    func testPackedNothingComesToAnEnd() async throws {
        let a = await device(.generate(), "A")
        // A block of DEFLATE with nothing in it, and not the last one.
        let nothing = Data((0..<10_000).flatMap { _ in [0, 0, 0, 0xFF, 0xFF] as [UInt8] })
        let o = try await other(of: a, .forever(Data("HTTP/1.1 200 OK\r\nX-TailClip-Encoding: deflate\r\n\r\n".utf8), nothing))
        defer { o.stop() }
        let sha = Data("x".utf8).sha256Hex
        let clip = Clip(id: "c", origin: "other", originName: "O", stamp: 1, kind: "file", text: nil, name: "f", mime: "x/y", size: 1000, sha256: sha, createdAt: "")
        var ended = false
        Task { _ = await a.fetchBlob(clip); ended = true }
        await until { ended }
        XCTAssertTrue(ended)
    }

    /// Not of the whole file, if some of it is here.
    func testPackedNothingIsLimitedByWhatIsMissing() async throws {
        let a = await device(.generate(), "A"), blobs = dirs.last!.appendingPathComponent("blobs")
        let data = try file(1_000_000).data, sha = data.sha256Hex, here = 990_000, left = blobs.appendingPathComponent("\(sha).part")
        var rest = Data()
        try Packer().feed(data[here...], last: true) { rest.append(contentsOf: $0) }
        let nothing = Data((0..<20_000).flatMap { _ in [0, 0, 0, 0xFF, 0xFF] as [UInt8] })
        for (body, right) in [(nothing + rest, false), (rest, true)] {
            try data.prefix(here).write(to: left)
            let head = "HTTP/1.1 206 Partial Content\r\nX-TailClip-Encoding: deflate\r\nContent-Range: bytes \(here)-\(data.count - 1)/\(data.count)\r\nContent-Length: \(body.count)\r\nConnection: close\r\n\r\n"
            let o = try await other(of: a, .bytes(Data(head.utf8) + body))
            defer { o.stop() }
            let got = await a.fetchBlob(Clip(id: "c", origin: "other", originName: "O", stamp: 1, kind: "file", text: nil, name: "f", mime: "x/y", size: UInt64(data.count), sha256: sha, createdAt: ""))
            XCTAssertEqual(got != nil, right)
            XCTAssertFalse(FileManager.default.fileExists(atPath: left.path), "what came of it is thrown away")
        }
    }

    func testAnAnswerThatGoesOnForEverComesToAnEnd() async throws {
        let nothing = Data((0..<20_000).flatMap { _ in [0, 0, 0, 0xFF, 0xFF] as [UInt8] })
        for (header, more) in [("", Data(count: 100_000)), ("X-TailClip-Encoding: deflate\r\n", nothing)] {
            let a = await device(.generate(), "A"), o = try await other(of: a, .forever(Data("HTTP/1.1 200 OK\r\n\(header)\r\n".utf8), more))
            defer { o.stop() }
            var ended = false
            Task { _ = await a.greet("127.0.0.1:\(o.port)"); ended = true }
            await until { ended }
            XCTAssertTrue(ended, "a hello, \(header)")
            a.share(kind: "text", text: "hi")
            await until { a.peers.map(\.online) == [false] }
            XCTAssertEqual(a.peers.map(\.online), [false], "a clip, \(header)")
        }
    }

    func testAHelloWithTheLongestClipIsReadPackedToo() async throws {
        let (a, b) = await pair(.generate())
        var clip = Clip(id: "long", origin: "z", originName: "Z", stamp: a.stampNow() + 1000, kind: "text", text: "", name: nil, mime: nil, size: 0, sha256: "", createdAt: "")
        clip.text = String(repeating: "a", count: HTTPServer.maxBody - (try jsonEncoder.encode(clip).count))
        XCTAssertEqual(try jsonEncoder.encode(clip).count, HTTPServer.maxBody)
        a.accept(clip, how: "test")
        await b.greet(a.me.addr)
        XCTAssertEqual(b.newest?.id, "long")
    }

    func testNoRedirectIsFollowed() async throws {
        let a = await device(.generate(), "A"), elsewhere = try await other(of: device(.generate(), "B"), .status(200))
        let o = try await other(of: a, .bytes(Data("HTTP/1.1 307 Over there\r\nLocation: http://127.0.0.1:\(elsewhere.port)/x\r\nContent-Length: 0\r\n\r\n".utf8)))
        defer { o.stop(); elsewhere.stop() }
        let greeted = await a.greet("127.0.0.1:\(o.port)")
        XCTAssertFalse(greeted)
        let sha = Data("x".utf8).sha256Hex
        let got = await a.fetchBlob(Clip(id: "c", origin: "other", originName: "O", stamp: 1, kind: "file", text: nil, name: "f", mime: "x/y", size: 1, sha256: sha, createdAt: ""))
        XCTAssertNil(got)
        a.share(kind: "text", text: "secret")
        await until { o.requests.count == 3 }
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(o.requests.count, 3)
        XCTAssertEqual(elsewhere.connections, 0, "it would have got the group's key")
    }

    func testManySlowReadersHoldUpNobody() async throws {
        let (a, b) = await pair(.generate())
        let url = tempDir().appendingPathComponent("log"), log = Data((0..<8).map { "\($0)\(long)" }.joined().utf8)
        try log.write(to: url)
        let clip = try XCTUnwrap(a.share(kind: "file", file: url, name: "log", mime: "text/plain"))
        // They ask, and read nothing of it.
        let slow = (0..<100).map { _ in NWConnection(host: "127.0.0.1", port: .init(rawValue: a.server.port!)!, using: .tcp) }
        defer { slow.forEach { $0.cancel() } }
        for c in slow {
            c.start(queue: .global())
            c.send(content: Data("GET /v1/blob/\(clip.sha256) HTTP/1.1\r\nX-TailClip-Key: \(a.key.requestToken)\r\nX-TailClip-Accept: deflate\r\n\r\n".utf8), completion: .idempotent)
        }
        try await Task.sleep(for: .milliseconds(500))
        let started = Date(), got = await b.fetchBlob(clip)
        XCTAssertEqual(try got.map { try Data(contentsOf: $0) }, log)
        XCTAssertLessThan(Date().timeIntervalSince(started), 2)
    }

    // MARK: connecting early

    func testAClipGoesOverTheConnectionThatWasMadeForIt() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .status(200))
        defer { o.stop() }
        for _ in 0..<50 { a.getReady() }
        await until { o.connections > 0 }
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(o.connections, 1, "one is enough")
        a.share(kind: "text", text: "first \(long)")
        await until { o.requests.count == 1 }
        a.share(kind: "text", text: "second")
        await until { o.requests.count == 2 }
        XCTAssertEqual(o.connections, 2, "it is for one request")
        XCTAssertTrue(o.requests[0].head.hasPrefix("POST /v1/clip HTTP/1.1\r\n"), o.requests[0].head)
        XCTAssertTrue(o.requests[0].head.contains("X-TailClip-Encoding: deflate\r\n"))
        XCTAssertEqual(try JSONDecoder().decode(Clip.self, from: Packing.unpack(o.requests[0].body, atMost: 1_000_000)).text, "first \(long)")

        // Ready again, and then nothing to send: closed before a phone would hang up.
        a.getReady()
        await until { o.connections == 3 }
        try await Task.sleep(for: .seconds(3))
        XCTAssertEqual(o.unused, 0)
        await until(1.9) { o.unused == 1 }
        XCTAssertEqual(o.unused, 1)
        // None are left behind either.
        a.getReady()
        await until { o.connections == 4 }
        a.stop()
        await until(1) { o.unused == 2 }
        XCTAssertEqual(o.unused, 2)
    }

    func testAnAnswerOnAnEarlyConnectionIsReadHoweverItComes() async throws {
        let a = await device(.generate(), "A")
        let newer = Clip(id: "newer", origin: "z", originName: "Z", stamp: a.stampNow() + 1_000_000, kind: "text", text: "newer", name: nil, mime: nil, size: 5, sha256: "", createdAt: "")
        let reply = try jsonEncoder.encode(PushReply(accepted: false, newest: newer))
        let o = try await other(of: a, .slowly(Data("HTTP/1.1 200 OK\r\ncontent-length: \(reply.count)\r\nx-tailclip-accept: file=7\r\n\r\n".utf8) + reply))
        defer { o.stop() }
        // On a busy Mac this takes more than 2 s, and then it is asked whether it is still there.
        o.hello = .after(0)
        a.getReady()
        a.share(kind: "text", text: "older")
        await until { a.newest?.id == "newer" }
        XCTAssertEqual(a.newest?.text, "newer")
        XCTAssertEqual(a.taken(by: "other"), Accepts(file: 7))
        await until { o.connections - o.unused == 1 }
        XCTAssertEqual([o.connections - o.unused, o.requests.count], [1, 1])
    }

    func testAClipIsSentAgainIfTheEarlyConnectionFails() async throws {
        func bytes(_ s: String) -> Other.Answer { .bytes(Data(s.utf8)) }
        let ok = "HTTP/1.1 200 OK\r\n", most = HTTPServer.maxAnswer
        let answers: [(Other.Answer, again: Bool)] = [
            (bytes(""), true), (bytes("HTTP/1.1 20"), true), (bytes("\(ok)Content-Length: 50\r\n\r\nabc"), true), (bytes("SSH-2.0-x\r\n\r\n"), true),
            (bytes("\(ok)\r\nabc"), true), (bytes("\(ok)Content-Length: -5\r\n\r\n"), true), (bytes("\(ok)Content-Length: \(most + 1)\r\n\r\n"), true),
            (.forever(Data(ok.utf8), Data("X: \(String(repeating: "x", count: 10_000))\r\n".utf8)), true), (.silence, true), (.status(500), false),
        ]
        for (answer, again) in answers {
            for hasFile in [false, true] {
                if hasFile, case .silence = answer { continue }  // It takes 15 seconds.
                let a = await device(.generate(), "A"), o = try await other(of: a, answer, .status(200))
                defer { o.stop() }
                o.hello = .after(0)
                a.getReady()
                await until { o.connections == 1 }
                if hasFile { a.share(kind: "file", file: try file(700).url, name: "f", mime: "x/y") } else { a.share(kind: "text", text: "hi") }
                await until(40) { o.requests.count == (again ? 2 : 1) }
                try await Task.sleep(for: .milliseconds(50))
                XCTAssertEqual(o.requests.count, again ? 2 : 1, "\(answer)")
                // While the early one was about to be there, there may have been a second.
                await until { o.connections - o.unused == o.requests.count }
                XCTAssertEqual(o.connections - o.unused, o.requests.count, "\(answer)")
                if hasFile {
                    XCTAssertEqual(o.requests.map(\.file), again ? [700, nil] : [700], "\(answer)")
                    if again { XCTAssertEqual(a.taken(by: "other").file, 1_000_000, "not because of the file") }
                }
                XCTAssertEqual(a.peers.map(\.online), [true], "\(answer)")
            }
        }
    }

    func testGettingReadyForADeviceThatIsGoneChangesNothing() async throws {
        let a = await device(.generate(), "A"), gone = try await other(of: a, .status(200)), away = Other([.status(200)])
        defer { away.stop() }
        await until { away.port != 0 }
        a.learn(PeerInfo(id: "away", name: "Away", platform: "linux", addr: "127.0.0.1:\(away.port)"), seen: false)
        gone.stop()
        a.getReady()
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(away.connections, 0, "it is offline")
        XCTAssertEqual(a.peers.filter(\.online).map(\.info.id), ["other"], "that says nothing about it")
        a.share(kind: "text", text: "hi")
        await until { !a.peers.contains(where: \.online) || away.requests.count == 1 }
        await until { a.peers.first { $0.info.id == "other" }?.online == false }
        XCTAssertEqual(a.peers.first { $0.info.id == "other" }?.online, false, "but this does")
    }

    func testADeviceThatIsGoneIsFoundOutAsFastWithAnEarlyConnectionOrALongText() async throws {
        // `ready` is how long the clip takes after the early connection was begun, if there is one.
        @Sendable func gone(_ pair: (Node, Node), _ text: String, ready: TimeInterval?) async throws {
            let (a, b) = pair
            // An address of this Mac's own network that nothing answers at, not even with a no.
            a.learn(PeerInfo(id: b.me.id, name: "B", platform: "macos", addr: "127.0.0.2:9"), seen: true)
            if let ready {
                a.getReady()
                try await Task.sleep(for: .seconds(ready))
            }
            let start = Date()
            a.share(kind: "text", text: text)
            await until(20) { !a.peers.contains(where: \.online) }
            let took = Date().timeIntervalSince(start)
            XCTAssertGreaterThan(took, 2.9)
            XCTAssertLessThan(took, 4.5)
            // It gets the clip as soon as it is back.
            await b.greet(a.me.addr)
            XCTAssertEqual(b.newest?.text, text)
            XCTAssertEqual(a.peers.map(\.online), [true])
        }
        var pairs: [(Node, Node)] = []
        for _ in 0..<4 {
            let key = GroupKey.generate()
            pairs.append((await device(key, "A"), await device(key, "B")))
        }
        let long = long, d = pairs
        async let one: Void = gone(d[0], long, ready: nil), two: Void = gone(d[1], "short", ready: 0.05)
        async let three: Void = gone(d[2], long, ready: 0.05), four: Void = gone(d[3], "short", ready: 2.8)
        _ = try await (one, two, three, four)
    }

    func testAnAnswerThatOnlyURLSessionCanReadCounts() async throws {
        let reply = String(decoding: try jsonEncoder.encode(PushReply(accepted: true, newest: nil)), as: UTF8.self)
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\(String(reply.utf8.count, radix: 16))\r\n\(reply)\r\n0\r\n\r\n"
        let a = await device(.generate(), "A"), o = try await other(of: a, .bytes(Data(chunked.utf8)))
        defer { o.stop() }
        a.share(kind: "text", text: "hi")
        await until { o.requests.count == 2 }
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(o.requests.count, 2)
        XCTAssertEqual(a.peers.map(\.online), [true])
    }

    func testAClipWaitsForTheConnectionThatIsBeingMade() async {
        let early = Early(), started = Date()
        let none = await early.take("127.0.0.1:1")
        XCTAssertNil(none)
        let l = Other([.status(200)])
        defer { l.stop() }
        await until { l.port != 0 }
        let addr = "127.0.0.1:\(l.port)"
        for works in [true, false, true] {
            early.open(addr) { addr in
                try? await Task.sleep(for: .milliseconds(200))
                return works ? try? await Connection(to: addr) : nil
            }
            early.open(addr) { _ in XCTFail("one is on its way"); return nil }
            let before = Date(), got = await early.take(addr) { _ in nil }
            XCTAssertEqual(got != nil, works)
            XCTAssertGreaterThan(Date().timeIntervalSince(before), 0.15)
            let again = await early.take(addr)
            XCTAssertNil(again, "it is for one request")
        }
        XCTAssertLessThan(Date().timeIntervalSince(started), 3)
        // Only addresses, and nothing that asks for names.
        for bad in ["localhost:80", "1.2.3:80", "127.0.0.1", "127.0.0.1:x", "127.0.0.1:99999", ""] {
            let made = try? await Connection(to: bad)
            XCTAssertNil(made, bad)
        }
    }

    /// It takes as long as a connection to another continent, and the clip is ready before it is there.
    func testAConnectionThatTakesAsLongAsUsualIsTheOnlyOne() async {
        let early = Early(), l = Other([.status(200)])
        defer { l.stop() }
        await until { l.port != 0 }
        let addr = "127.0.0.1:\(l.port)", begun = Date()
        early.open(addr) { addr in
            try? await Task.sleep(for: .milliseconds(100))
            return try? await Connection(to: addr)
        }
        let made = await early.take(addr) { addr in try? await Connection(to: addr) }
        XCTAssertNotNil(made)
        // On a busy computer, it may take longer than usual after all.
        if Date().timeIntervalSince(begun) < Early.usual {
            await until { l.connections > 0 }
            try? await Task.sleep(for: .milliseconds(500))
            XCTAssertEqual(l.connections, 1)
        }
    }

    func testAClipTriesAgainWhileTheEarlyConnectionHangs() async {
        let early = Early(), l = Other([.status(200)])
        defer { l.stop() }
        await until { l.port != 0 }
        let addr = "127.0.0.1:\(l.port)", started = Date()
        early.open(addr) { _ in
            try? await Task.sleep(for: .seconds(8))
            return nil
        }
        let got = await early.take(addr)
        XCTAssertNotNil(got)
        XCTAssertLessThan(Date().timeIntervalSince(started), 6, "it didn't wait for the early one")
    }

    /// Until `n` shows the other device as offline. That is more than a slow connection takes, and
    /// less than what is on its way has.
    private func untilLost(_ n: Node) async {
        let since = Date()
        await until(30) { n.peers.map(\.online) == [false] }
        XCTAssertEqual(n.peers.map(\.online), [false])
        XCTAssertGreaterThan(Date().timeIntervalSince(since), 5)
    }

    /// Side by side, as each of them takes a while.
    func testOnlyADeviceThatGoesSilentOverSomethingLongIsOffline() async throws {
        async let text: Void = silentOverALongText(), file: Void = silentOverAFile(), slow: Void = onlySlow()
        _ = try await (text, file, slow)
    }

    private func silentOverALongText() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .stuck(Data()))
        defer { o.stop() }
        o.hello = .ignored
        a.share(kind: "text", text: String(repeating: "a long text ", count: 250_000))
        await until { o.requests.count == 1 }
        await untilLost(a)
        o.hello = .after(0)
        await until(30) { a.peers.map(\.online) == [true] }
        XCTAssertEqual(a.peers.map(\.online), [true], "it answers again, though not to the text yet")
        let reply = String(decoding: try jsonEncoder.encode(PushReply(accepted: true, newest: nil)), as: UTF8.self)
        o.finish(Data("HTTP/1.1 200 OK\r\nContent-Length: \(reply.utf8.count)\r\n\r\n\(reply)".utf8))
        await until { a.peers.map(\.online) == [true] }
        XCTAssertEqual(a.peers.map(\.online), [true])
        XCTAssertEqual(o.requests.count, 1)
    }

    private func silentOverAFile() async throws {
        let data = try file(200_000).data
        let a = await device(.generate(), "A"), o = try await other(of: a, .stuck(Data("HTTP/1.1 200 OK\r\nContent-Length: 200000\r\n\r\n".utf8) + data.prefix(100_000)))
        defer { o.stop() }
        o.hello = .ignored
        let clip = Clip(id: "1", origin: "other", originName: "Other", stamp: 5, kind: "file", text: nil, name: "x", size: 200_000, sha256: data.sha256Hex, createdAt: "")
        let fetched = Task { await a.fetchBlob(clip) }
        await until { o.requests.count == 1 }
        // What is known about it can change meanwhile.
        a.learn(PeerInfo(id: "other", name: "New name", platform: "linux", addr: "127.0.0.1:9", version: "9"), seen: true)
        await untilLost(a)
        o.finish(data.suffix(100_000))
        let url = await fetched.value
        XCTAssertEqual(try url.map { try Data(contentsOf: $0) }, data)
        XCTAssertEqual(a.peers.map(\.online), [true])
        XCTAssertEqual(a.peers.map(\.info.name), ["New name"])
        XCTAssertEqual(a.peers.map(\.info.addr), ["127.0.0.1:9"])
    }

    func testWhoIsAskedOnTheSideSendsNoText() async throws {
        let (a, o) = try await stuckOverAFile()
        defer { o.stop() }
        await until(30) { o.requests.count == 2 }
        let have = o.requests.last?.head.components(separatedBy: "X-TailClip-Have: ").last?.prefix { !$0.isNewline }
        let b = await device(a.key, "B")
        b.share(kind: "text", text: "long")
        let hello = try await JSONDecoder().decode(Hello.self, from: get(b, "/v1/hello", ["X-TailClip-Have": String(XCTUnwrap(have))]).1)
        XCTAssertNotNil(hello.newest)
        XCTAssertNil(hello.newest?.text)
    }

    /// A disk that can't be read any more cuts its file off at the same place each time, and a file that
    /// was changed since is wrong each time. Neither calls for the other.
    func testFilesThatNeverGetHereArentAskedForWithoutAPause() async throws {
        let data = try (0..<4).map { try file(200_000, UInt8($0)).data }
        let a = await device(.generate(), "A"), o = try await other(of: a, .silence)
        defer { o.stop() }
        func answer(_ d: Data) -> Data { Data("HTTP/1.1 200 OK\r\nContent-Length: 200000\r\n\r\n".utf8) + d }
        let clips = data.enumerated().map { Clip(id: "\($0)", origin: "other", originName: "Other", stamp: UInt64($0 + 1), kind: "file", text: nil, name: "x", size: 200_000, sha256: $1.sha256Hex, createdAt: "") }
        o.files = [clips[0].sha256: .stuck(answer(data[0].prefix(100_000))), clips[1].sha256: .bytes(answer(Data(count: 200_000))),
                   clips[2].sha256: .status(404), clips[3].sha256: .bytes(answer(data[3]))]
        func times(_ n: Int) -> Int { o.requests.count { $0.head.contains(clips[n].sha256) } }
        // What comes together with the end can get lost.
        let ends = Task { while !Task.isCancelled { try? await Task.sleep(for: .milliseconds(100)); o.hangUpStuck() } }
        defer { ends.cancel() }
        let others = [1, 2].map { n in Task { await a.fetchBlob(clips[n], retryingAfter: [60], askedFor: true) } }
        let done = expectation(description: "gives up")
        let tries = Task { () -> URL? in
            defer { done.fulfill() }
            return await a.fetchBlob(clips[0], retryingAfter: [0.6, 0.6, 0.6], askedFor: true)
        }
        await fulfillment(of: [done], timeout: 20)
        // Without a pause, it never ends.
        guard times(0) == 4, times(1) <= 2, times(2) <= 2 else { return XCTFail("asked \(times(0)), \(times(1)) and \(times(2)) times") }
        let got = await tries.value
        XCTAssertNil(got)

        // A file that does get here shows that the device is there, also if it counted as online.
        a.learn(PeerInfo(id: "other", name: "Other", platform: "linux", addr: "127.0.0.1:\(o.port)"), seen: true)
        try await Task.sleep(for: .seconds(1))
        let before = times(2)
        let good = await a.fetchBlob(clips[3])
        XCTAssertNotNil(good)
        await until(20) { times(2) > before }
        XCTAssertGreaterThan(times(2), before)
        others.forEach { $0.cancel() }
    }

    /// Neither the clip whose file took too long, once more without it, nor a file from the next device.
    func testNothingIsSentAfterLeaving() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .silence)
        defer { o.stop() }
        o.hello = .ignored
        let f = try file(5_000)
        a.share(kind: "file", file: f.url, name: "x", mime: "x/y")
        await until(30) { o.requests.count == 1 }
        XCTAssertNotNil(o.requests.first?.file, "with its file")
        a.stop()
        a.forgetAll()
        try await Task.sleep(for: .seconds(7))
        XCTAssertEqual(o.requests.count, 1)

        let b = await device(.generate(), "B"), first = try await other(of: b, .stuck(Data())), next = Other([.silence])
        defer { first.stop(); next.stop() }
        await until { next.port != 0 }
        b.learn(PeerInfo(id: "next", name: "Next", platform: "linux", addr: "127.0.0.1:\(next.port)"), seen: true)
        let fetched = Task { await b.fetchBlob(Clip(id: "1", origin: "other", originName: "Other", stamp: 5, kind: "file", text: nil, name: "x", size: 5, sha256: Data("x".utf8).sha256Hex, createdAt: "")) }
        await until(30) { first.requests.count == 1 }
        b.forgetAll()
        first.hangUp()
        let got = await fetched.value
        XCTAssertNil(got)
        XCTAssertEqual(next.requests.count, 0)
        let greeted = await b.greet("127.0.0.1:\(next.port)")
        XCTAssertFalse(greeted)
        XCTAssertEqual(next.connections, 0)
    }

    func testADeviceThatTurnsDownTheKeyIsNotOnline() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .late(60, 200), .status(401))
        defer { o.stop() }
        a.share(kind: "text", text: "never gets there")
        await until(30) { o.requests.count == 1 }
        o.hangUp()
        await until(30) { a.peers.map(\.online) == [false] }
        let clip = Clip(id: "1", origin: "other", originName: "Other", stamp: 5, kind: "file", text: nil, name: "x", size: 1, sha256: Data("x".utf8).sha256Hex, createdAt: "")
        let got = await a.fetchBlob(clip)
        XCTAssertNil(got)
        XCTAssertEqual(o.requests.count, 2)
        XCTAssertEqual(a.peers.map(\.online), [false])
    }

    func testAMacThatHasLeftAsksNobody() async throws {
        let (a, o) = try await stuckOverAFile()
        defer { o.stop() }
        a.forgetAll()
        try await Task.sleep(for: .seconds(4))
        XCTAssertEqual(o.requests.count, 1)
    }

    /// `a` has asked for a file, and nothing has come of it. The other device counts what else it is asked.
    private func stuckOverAFile() async throws -> (Node, Other) {
        let a = await device(.generate(), "A"), o = try await other(of: a, .stuck(Data()))
        let clip = Clip(id: "1", origin: "other", originName: "Other", stamp: 5, kind: "file", text: nil, name: "x", size: 5, sha256: Data("x".utf8).sha256Hex, createdAt: "")
        Task { await a.fetchBlob(clip) }
        await until(30) { o.requests.count == 1 }
        XCTAssertEqual(o.requests.count, 1)
        return (a, o)
    }

    /// The connection is full of the text, so that even a short answer takes seconds. The text has the
    /// time that one of its length takes, not that of the few bytes it packs to.
    private func onlySlow() async throws {
        let a = await device(.generate(), "A"), o = try await other(of: a, .late(11, 200))
        defer { o.stop() }
        o.hello = .after(2.5)
        a.share(kind: "text", text: String(repeating: "a long text ", count: 250_000))
        await until { o.requests.count == 1 }
        for _ in 0..<120 {
            XCTAssertEqual(a.peers.map(\.online), [true])
            try await Task.sleep(for: .milliseconds(100))
        }
        XCTAssertEqual(o.requests.count, 1)
        XCTAssertLessThan(o.requests[0].body.count, 100_000)
    }

    func testAHelloHas5SecondsForItsAnswer() async throws {
        let a = await device(.generate(), "A"), b = await device(.generate(), "B"), o = Other([.late(3.2, 200)])
        defer { o.stop() }
        await until { o.port != 0 }
        o.says = String(decoding: try await get(b, "/v1/hello").1, as: UTF8.self)
        // A busy computer may take the rest of the time for itself. If 3 s were the limit, none would do.
        var there = false
        for _ in 0..<3 where !there { there = await a.greet("127.0.0.1:\(o.port)") }
        XCTAssertTrue(there)
    }

    func testStreamingSha256VerifiesFreshAndResumedDownloads() async throws {
        let b = await device(.generate(), "B"), blobs = dirs.last!.appendingPathComponent("blobs")
        let data = Data(String(repeating: "streaming sha256 check\n", count: 4_000).utf8), half = data.count / 2
        let clip = fileClip(data), packed = try XCTUnwrap(Packing.pack(data))
        var corrupt = data
        corrupt[half] ^= 0xFF
        let o = try await other(of: b, .bytes(whole(corrupt)), .bytes(whole(data)), .bytes(packedAnswer(packed)), .bytes(whole(data, from: half)))
        defer { o.stop() }

        // Fresh 200 with corrupt bytes is rejected and cleaned up.
        let rejected = await b.fetchBlob(clip)
        XCTAssertNil(rejected)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: blobs.path), [])

        // Fresh 200 (plain and packed) verifies inline and saves the blob.
        for label in ["plain 200", "packed 200"] {
            let fetched = await b.fetchBlob(clip)
            let got = try XCTUnwrap(fetched, label)
            XCTAssertEqual(try Data(contentsOf: got), data, label)
            try FileManager.default.removeItem(at: got)
        }

        // Resumed 206 falls back to full-file verification on disk.
        let left = blobs.appendingPathComponent("\(clip.sha256).part")
        try data.prefix(half).write(to: left)
        let fetched = await b.fetchBlob(clip)
        let resumed = try XCTUnwrap(fetched)
        XCTAssertEqual(try Data(contentsOf: resumed), data)
        XCTAssertEqual(o.requests.map { $0.head.contains("Range: bytes=\(half)-") }, [false, false, false, true])
    }

    func testSlowRequestDoesNotBlockConcurrentHello() async throws {
        let server = HTTPServer()
        let entered = Ending<Void>()
        let release = DispatchSemaphore(value: 0)
        server.handler = { r in
            if r.path == "/slow" {
                entered.come(())
                _ = release.wait(timeout: .now() + 5)
                return .json(["slow": true])
            }
            return .json(["path": r.path])
        }
        server.listen(on: "127.0.0.1", port: 0)
        await until { (server.port ?? 0) != 0 }
        defer { release.signal(); server.stop() }
        let port = try XCTUnwrap(server.port)

        let slow = Task {
            try await URLSession(configuration: .ephemeral).data(from: URL(string: "http://127.0.0.1:\(port)/slow")!)
        }
        await entered.wait()

        let before = Date()
        let (data, resp) = try await URLSession(configuration: .ephemeral).data(from: URL(string: "http://127.0.0.1:\(port)/v1/hello")!)
        let elapsed = Date().timeIntervalSince(before)
        XCTAssertEqual((resp as? HTTPURLResponse)?.statusCode, 200)
        XCTAssertEqual((try? JSONSerialization.jsonObject(with: data) as? [String: String])?["path"], "/v1/hello")
        XCTAssertLessThan(elapsed, 2)

        release.signal()
        let (_, slowResp) = try await slow.value
        XCTAssertEqual((slowResp as? HTTPURLResponse)?.statusCode, 200)
    }

    func testInFlightPushDoesNotRevertConcurrentPeerRename() async throws {
        let a = await device(.generate(), "A")
        let newer = Clip(id: "after", origin: "other", originName: "Other", stamp: a.stampNow() + 1_000_000, kind: "text", text: "after push", size: 10, sha256: Data("after push".utf8).sha256Hex, createdAt: "")
        let body = try jsonEncoder.encode(PushReply(accepted: false, newest: newer))
        let reply = Data("HTTP/1.1 200 OK\r\nContent-Length: \(body.count)\r\nConnection: close\r\n\r\n".utf8) + body
        let o = try await other(of: a, .held(reply))
        defer { o.stop() }
        o.hello = .after(0)
        XCTAssertEqual(a.peers.map(\.info.name), ["Other"])
        XCTAssertTrue(a.taken(by: "other").deflate)

        a.share(kind: "text", text: "in flight")
        await until { o.requests.count == 1 }
        // The peer renames itself while the push is waiting for its answer.
        a.learn(PeerInfo(id: "other", name: "Renamed", platform: "linux", addr: "127.0.0.1:\(o.port)", version: "2"), seen: true)
        XCTAssertEqual(a.peers.map(\.info.name), ["Renamed"])

        o.release()
        await until { a.newest?.text == "after push" }
        XCTAssertEqual(a.newest?.text, "after push")
        XCTAssertEqual(a.peers.map(\.info.name), ["Renamed"])
        XCTAssertEqual(a.peers.map(\.info.version), ["2"])
        XCTAssertEqual(a.peers.map(\.online), [true])

        // Removing an offline peer also clears its remembered capabilities.
        o.stop()
        await a.catchUp()
        XCTAssertEqual(a.peers.map(\.online), [false])
        a.remove("other")
        XCTAssertTrue(a.peers.isEmpty)
        XCTAssertEqual(a.taken(by: "other"), Accepts())
    }

    func testLegacyMonolithicStateMigratesToSplitFiles() throws {
        let dir = tempDir()
        let scratch = Node(key: .generate(), name: "S", dir: tempDir())
        let pinnedClip = try XCTUnwrap(scratch.share(kind: "text", text: "pinned legacy"))
        let newestClip = try XCTUnwrap(scratch.share(kind: "text", text: "newest legacy"))
        scratch.stop()
        let peer = PeerInfo(id: "peer-1", name: "Phone", platform: "android", addr: "100.64.0.2:8788", version: "0.32.0")
        let legacy = Storage.Saved(id: "legacy-node-id", clock: newestClip.stamp, newest: newestClip, peers: [peer],
                                   hubURL: "http://100.64.0.9:8787", blobs: [], removed: ["gone-peer"], pinned: [pinnedClip])
        try jsonEncoder.encode(legacy).write(to: dir.appendingPathComponent("state.json"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent("newest.json").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent("pinned.json").path))

        let node = Node(key: .generate(), name: "Mac", dir: dir)
        node.stop()
        XCTAssertNil(node.unreadable)
        XCTAssertEqual(node.me.id, "legacy-node-id")
        XCTAssertEqual(node.peers.map(\.info), [peer])
        XCTAssertEqual(node.hubURL, "http://100.64.0.9:8787")
        XCTAssertEqual(node.newest, newestClip)
        XCTAssertEqual(node.pinned, [pinnedClip.sha256])
        XCTAssertEqual(node.recent.compactMap(\.text), ["newest legacy", "pinned legacy"])

        // Split files are now on disk and state.json no longer embeds newest or pinned.
        for name in Storage.stateFiles { XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appendingPathComponent(name).path), name) }
        let meta = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: dir.appendingPathComponent("state.json"))) as? [String: Any])
        XCTAssertNil(meta["newest"])
        XCTAssertNil(meta["pinned"])

        // A subsequent restart loads cleanly from the split files.
        let again = Node(key: .generate(), name: "Mac", dir: dir)
        again.stop()
        XCTAssertNil(again.unreadable)
        XCTAssertEqual(again.me.id, "legacy-node-id")
        XCTAssertEqual(again.peers.map(\.info), [peer])
        XCTAssertEqual(again.hubURL, "http://100.64.0.9:8787")
        XCTAssertEqual(again.newest, newestClip)
        XCTAssertEqual(again.pinned, [pinnedClip.sha256])
    }

    func testCorruptNewestJsonIsQuarantinedWhilePreservingStateAndPinned() throws {
        let dir = tempDir(), node = Node(key: .generate(), name: "Mac", dir: dir)
        let peer = PeerInfo(id: "peer-1", name: "Linux", platform: "linux", addr: "100.64.0.3:8788", version: "0.33.0")
        node.learn(peer, seen: true)
        node.hubURL = "http://100.64.0.8:8787"
        let pinnedClip = try XCTUnwrap(node.share(kind: "text", text: "keep pinned"))
        node.pin(pinnedClip.sha256, true)
        _ = try XCTUnwrap(node.share(kind: "text", text: "current newest"))
        node.stop()
        let id = node.me.id

        let newestURL = dir.appendingPathComponent("newest.json")
        let corrupt = Data("{not valid json".utf8)
        try corrupt.write(to: newestURL)

        let recovered = Node(key: .generate(), name: "Mac", dir: dir)
        recovered.stop()
        let kept = dir.appendingPathComponent("newest.unreadable.json")
        XCTAssertEqual(recovered.unreadable, kept)
        XCTAssertEqual(try Data(contentsOf: kept), corrupt)
        XCTAssertFalse(FileManager.default.fileExists(atPath: newestURL.path))
        XCTAssertEqual(recovered.me.id, id)
        XCTAssertEqual(recovered.peers.map(\.info), [peer])
        XCTAssertEqual(recovered.hubURL, "http://100.64.0.8:8787")
        XCTAssertNil(recovered.newest)
        XCTAssertEqual(recovered.pinned, [pinnedClip.sha256])
        XCTAssertEqual(recovered.recent.compactMap(\.text), ["keep pinned"])

        // Quarantined once: the next restart is clean and still has state + pinned.
        let next = Node(key: .generate(), name: "Mac", dir: dir)
        next.stop()
        XCTAssertNil(next.unreadable)
        XCTAssertEqual(next.me.id, id)
        XCTAssertEqual(next.peers.map(\.info), [peer])
        XCTAssertEqual(next.pinned, [pinnedClip.sha256])
    }

    func testMetadataUpdatesDoNotTouchNewestOrPinnedFiles() async throws {
        struct FileStat: Equatable { let ino: UInt64, sec: Int, nsec: Int }
        func statOf(_ url: URL) throws -> FileStat {
            var st = stat()
            XCTAssertEqual(stat(url.path, &st), 0, url.lastPathComponent)
            return FileStat(ino: UInt64(st.st_ino), sec: st.st_mtimespec.tv_sec, nsec: st.st_mtimespec.tv_nsec)
        }

        let dir = tempDir(), node = Node(key: .generate(), name: "Mac", dir: dir)
        let oldFile = try file(128)
        let oldClip = try XCTUnwrap(node.share(kind: "file", file: oldFile.url, name: "old.bin", mime: "application/octet-stream"))
        let pinnedClip = try XCTUnwrap(node.share(kind: "text", text: "pinned body"))
        node.pin(pinnedClip.sha256, true)
        let newestClip = try XCTUnwrap(node.share(kind: "text", text: "newest body"))

        let stateURL = dir.appendingPathComponent("state.json")
        let newestURL = dir.appendingPathComponent("newest.json")
        let pinnedURL = dir.appendingPathComponent("pinned.json")
        await until {
            let s = Storage.loadState(from: dir).state
            return s?.clock == newestClip.stamp && s?.newest?.text == "newest body" && s?.pinned?.count == 1 && s?.blobs?.count == 1
        }
        let state0 = try statOf(stateURL), newest0 = try statOf(newestURL), pinned0 = try statOf(pinnedURL)

        // learn() updates state.json without touching newest.json or pinned.json.
        node.learn(PeerInfo(id: "peer-1", name: "Linux", platform: "linux", addr: "100.64.0.4:8788", version: "0.33.0"), seen: true)
        await until { Storage.loadState(from: dir).state?.peers.map(\.id) == ["peer-1"] }
        let state1 = try statOf(stateURL)
        XCTAssertNotEqual(state1.ino, state0.ino)
        XCTAssertEqual(try statOf(newestURL), newest0)
        XCTAssertEqual(try statOf(pinnedURL), pinned0)

        // rename() and removeRecent() leave newest.json and pinned.json untouched; removeRecent() updates state.json.
        node.rename("Mac Renamed")
        XCTAssertTrue(node.removeRecent(oldClip.sha256))
        await until { Storage.loadState(from: dir).state?.blobs?.isEmpty == true }
        let state2 = try statOf(stateURL)
        XCTAssertNotEqual(state2.ino, state1.ino)
        XCTAssertEqual(try statOf(newestURL), newest0)
        XCTAssertEqual(try statOf(pinnedURL), pinned0)

        node.stop()
        XCTAssertEqual(try statOf(newestURL), newest0)
        XCTAssertEqual(try statOf(pinnedURL), pinned0)
    }

    func testForgetAllRemovesSplitStateFiles() throws {
        let dir = tempDir(), node = Node(key: .generate(), name: "Mac", dir: dir)
        let pinnedClip = try XCTUnwrap(node.share(kind: "text", text: "pinned secret"))
        node.pin(pinnedClip.sha256, true)
        _ = try XCTUnwrap(node.share(kind: "text", text: "newest secret"))
        node.stop()
        let backup = dir.appendingPathComponent("newest.unreadable.json")
        try Data("old".utf8).write(to: backup)

        for name in Storage.stateFiles { XCTAssertTrue(FileManager.default.fileExists(atPath: dir.appendingPathComponent(name).path), name) }
        XCTAssertTrue(FileManager.default.fileExists(atPath: backup.path))

        node.forgetAll()
        for name in Storage.stateFiles { XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent(name).path), name) }
        XCTAssertFalse(FileManager.default.fileExists(atPath: backup.path))
        XCTAssertNil(Storage.loadState(from: dir).state)
    }

    func testForgetAllCancelsParkedFetchBlobAskedForImmediately() async throws {
        let a = await device(.generate(), "A")
        a.learn(PeerInfo(id: "off", name: "Off", platform: "linux", addr: "127.0.0.1:1"), seen: false)
        let data = Data("never arrives".utf8)
        let clip = Clip(id: "wait", origin: "off", originName: "Off", stamp: 10, kind: "file", text: nil, name: "wait.bin", mime: "application/octet-stream", size: UInt64(data.count), sha256: data.sha256Hex, createdAt: "")
        let fetched = Task { await a.fetchBlob(clip, retryingAfter: [60], askedFor: true) }
        try await Task.sleep(for: .milliseconds(250))
        let start = Date()
        a.forgetAll()
        let got = await fetched.value
        XCTAssertNil(got)
        XCTAssertLessThan(Date().timeIntervalSince(start), 2.0)
    }

    func testSplitStateMigrationFallbacksAndOrphanedSidecars() throws {
        let legacyPinned = Clip(id: "p1", origin: "m", originName: "Mac", stamp: 3, kind: "text", text: "legacy pin", name: nil, mime: nil, size: 10, sha256: Data("legacy pin".utf8).sha256Hex, createdAt: "")
        let legacyNewest = Clip(id: "n1", origin: "m", originName: "Mac", stamp: 5, kind: "text", text: "legacy newest", name: nil, mime: nil, size: 13, sha256: Data("legacy newest".utf8).sha256Hex, createdAt: "")
        let newerNewest = Clip(id: "n2", origin: "m", originName: "Mac", stamp: 9, kind: "text", text: "newer sidecar", name: nil, mime: nil, size: 13, sha256: Data("newer sidecar".utf8).sha256Hex, createdAt: "")
        let legacy = Storage.Saved(id: "dev-1", clock: 5, newest: legacyNewest, peers: [], hubURL: nil, blobs: nil, removed: nil, pinned: [legacyPinned])

        // 1. Mid-migration crash: legacy state.json + newer newest.json + corrupt array pinned.json.
        let dir1 = tempDir()
        try jsonEncoder.encode(legacy).write(to: dir1.appendingPathComponent("state.json"))
        try Storage.encodeClip(newerNewest).write(to: dir1.appendingPathComponent("newest.json"))
        try Data(#"[{"bad":1}]"#.utf8).write(to: dir1.appendingPathComponent("pinned.json"))
        let loaded1 = Storage.load(from: dir1)
        XCTAssertEqual(loaded1.state?.newest?.text, "newer sidecar")
        XCTAssertEqual(loaded1.state?.pinned?.map(\.text), ["legacy pin"], "all-corrupt pinned array must fall back to legacy state.json pins")
        XCTAssertNotNil(loaded1.unreadable)

        // 2. Orphaned sidecars with missing state.json synthesize a fresh ID and advance clock >= newest.stamp.
        let dir2 = tempDir()
        try Storage.encodeClip(newerNewest).write(to: dir2.appendingPathComponent("newest.json"))
        try Storage.encodeClip([legacyPinned]).write(to: dir2.appendingPathComponent("pinned.json"))
        let node2 = Node(key: .generate(), name: "Mac", dir: dir2)
        XCTAssertFalse(node2.me.id.isEmpty)
        XCTAssertEqual(node2.newest?.text, "newer sidecar")
        XCTAssertEqual(node2.pinned, [legacyPinned.sha256])
        XCTAssertGreaterThanOrEqual(node2.stampNow(), newerNewest.stamp)
        // Unpinning the last clip removes pinned.json cleanly.
        XCTAssertTrue(node2.pin(legacyPinned.sha256, false))
        node2.stop()
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir2.appendingPathComponent("pinned.json").path))
    }

    func testPinReturnsFalseAt50PinLimit() throws {
        let node = Node(key: .generate(), name: "Mac", dir: tempDir())
        defer { node.stop() }
        for i in 0..<RecentClips.mostPinned {
            let c = try XCTUnwrap(node.share(kind: "text", text: "pin-\(i)"))
            XCTAssertTrue(node.pin(c.sha256, true))
        }
        let extra = try XCTUnwrap(node.share(kind: "text", text: "pin-overflow"))
        XCTAssertFalse(node.pin(extra.sha256, true), "51st pin must be refused")
        XCTAssertFalse(node.pinned.contains(extra.sha256))
    }
}
