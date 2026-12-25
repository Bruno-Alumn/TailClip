import XCTest
@testable import TailClip

/// The Mac's engine against a running `tailclipd` (the Rust engine). scripts/protocol-check.sh
/// starts the daemon and sets the environment; without it, this is skipped.
final class PeerCheckTests: XCTestCase {
    func testAgainstTheRustEngine() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let daemon = env["TAILCLIP_CHECK_PEER"], let key = env["TAILCLIP_CHECK_KEY"].flatMap(GroupKey.init(base64url:)) else {
            throw XCTSkip("run scripts/protocol-check.sh")
        }
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-check-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let node = Node(key: key, name: "Swift", dir: dir)
        await node.startLocal()
        let port = node.server.port!

        // What the daemon says in its requests.
        var heard: [[String: String]] = []
        let lock = NSLock(), allows = node.server.allows
        node.server.allows = { h in lock.withLock { heard.append(h) }; return allows(h) }
        func requests() -> [[String: String]] { lock.withLock { heard } }
        // What it asked for, and how much of a file it sent along.
        var asked: [(path: String, file: Int?)] = []
        let handler = node.server.handler
        node.server.handler = { r in lock.withLock { asked.append((r.path, r.file?.count)) }; return handler(r) }

        func raw(_ path: String, _ headers: [String: String] = [:], body: Data? = nil) async throws -> (HTTPURLResponse, Data) {
            var r = URLRequest(url: URL(string: "http://\(daemon)\(path)")!)
            r.setValue(key.requestToken, forHTTPHeaderField: "X-TailClip-Key")
            for (k, v) in headers { r.setValue(v, forHTTPHeaderField: k) }
            if let body {
                r.httpMethod = "POST"
                r.setValue("application/json", forHTTPHeaderField: "Content-Type")
                r.httpBody = body
            }
            let (d, resp) = try await URLSession.shared.data(for: r)
            return (resp as! HTTPURLResponse, d)
        }
        func ask(_ path: String, _ body: (any Encodable)? = nil) async throws -> (Int, Data) {
            let (r, d) = try await raw(path, body: body.map { try JSONEncoder().encode($0) })
            return (r.statusCode, d)
        }
        func until(_ what: String, _ done: () async throws -> Bool) async throws {
            for _ in 0..<200 {
                if try await done() { return }
                try await Task.sleep(for: .milliseconds(50))
            }
            XCTFail("never happened: \(what)")
        }

        let answered = await node.greet(daemon)
        XCTAssertTrue(answered)

        // Mac → Rust: text, then a file it fetches by itself.
        node.share(kind: "text", text: "from Swift, ünïcode ✓")
        try await until("the daemon has the text") {
            try JSONDecoder().decode(Clip?.self, from: await ask("/v1/newest").1)?.text == "from Swift, ünïcode ✓"
        }
        let data = Data((0..<2_000_000).map { UInt8($0 % 253) })
        let file = dir.appendingPathComponent("from swift.bin")
        try data.write(to: file)
        let sent = try XCTUnwrap(node.share(kind: "file", file: file, name: "from swift.bin", mime: "application/octet-stream"))
        try await until("the daemon has the file") { try await ask("/v1/blob/\(sent.sha256)").1 == data }

        // Rust → Mac.
        _ = try await ask("/local/send", ["text": "from Rust, ünïcode ✓"])
        try await until("the Mac has the text") { node.newest?.text == "from Rust, ünïcode ✓" }
        _ = try await ask("/local/send", ["text": "bold", "html": "<b>bold</b>"])
        try await until("the Mac has the formatting") { node.newest?.html == "<b>bold</b>" }
        node.share(kind: "text", text: "italic ü", html: "<i>italic</i> ü")
        try await until("the daemon has the formatting") {
            try JSONDecoder().decode(Clip?.self, from: await ask("/v1/newest").1)?.html == "<i>italic</i> ü"
        }
        let theirs = dir.appendingPathComponent("from rust.png")
        try data.dropFirst().write(to: theirs)
        _ = try await ask("/local/send", ["path": theirs.path])
        try await until("the Mac has the image clip") { node.newest?.kind == "image" && node.newest?.name == "from rust.png" }
        // The first half is here from an earlier try.
        let image = try XCTUnwrap(node.newest)
        try Data(contentsOf: theirs).prefix(1_000_000).write(to: dir.appendingPathComponent("blobs/\(image.sha256).part"))
        let got = await node.fetchBlob(image)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(got)), Data(data.dropFirst()))

        // Several files together, there and back.
        let folder = dir.appendingPathComponent("Ordner/in")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try data.prefix(300_000).write(to: folder.appendingPathComponent("unten.bin"))
        let packed = try XCTUnwrap(FileBundle.pack([theirs, folder.deletingLastPathComponent()], into: dir))
        node.share(kind: "file", file: packed.file, name: packed.name, mime: "application/zip", contents: packed.contents, items: packed.items)
        try await until("the daemon has the bundle") { try await ask("/v1/blob/\(packed.contents.sha)").1.sha256Hex == packed.contents.sha }
        _ = try await ask("/local/send", ["paths": [theirs.path, folder.deletingLastPathComponent().path]])
        try await until("the Mac has the bundle's clip") { node.newest?.items == 2 && node.newest?.originName != "Swift" }
        XCTAssertEqual(node.newest?.sha256, packed.contents.sha, "both pack the same files alike")
        XCTAssertEqual(node.newest?.title, "from rust.png and 1 more")

        // For the Mac alone: the daemon goes on with the clip both have.
        _ = try await ask("/local/send", ["text": "only for the Mac", "to": "Swift"])
        try await until("the given clip") { node.newest?.text == "only for the Mac" }
        XCTAssertEqual(node.newest?.to, node.me.id)
        let everyones = try JSONDecoder().decode(Clip?.self, from: await ask("/v1/newest").1)
        XCTAssertEqual(everyones?.sha256, packed.contents.sha)

        // What the Mac missed while asleep comes to it, without the Mac asking.
        node.server.stop()
        _ = try await ask("/local/send", ["text": "while the Mac slept"])
        XCTAssertNotEqual(node.newest?.text, "while the Mac slept")
        await node.startLocal(port: port)
        try await until("the missed clip") { node.newest?.text == "while the Mac slept" }

        // Packed bodies, and hellos without what this Mac has. A daemon from before 0.28 gets and
        // sends everything plain, so all the checks above have to do for it.
        let deflate = ["X-TailClip-Accept": "deflate"], encoding = "X-TailClip-Encoding"
        let knows = Accepts(try await raw("/v1/newest", deflate).0.value(forHTTPHeaderField: "X-TailClip-Accept")).deflate
        await node.greet(daemon)
        let rust = try XCTUnwrap(node.peers.first { $0.info.name == "Rust" }?.info)
        XCTAssertEqual(node.taken(by: rust.id).deflate, knows)
        print("the daemon \(knows ? "packs" : "is from before packed bodies")")

        // A long text, there and back.
        let long = (0..<3_000).map { "line \($0 * 7919 % 10_007), ünïcode ✓\n" }.joined()
        node.share(kind: "text", text: long)
        try await until("the daemon has the long text") {
            try JSONDecoder().decode(Clip?.self, from: await ask("/v1/newest").1)?.text == long
        }
        _ = try await ask("/local/send", ["text": long + "from Rust"])
        try await until("the Mac has the long text") { node.newest?.text == long + "from Rust" }
        XCTAssertEqual(requests().contains { $0[encoding.lowercased()] == "deflate" }, knows)
        let text = try XCTUnwrap(node.newest)

        // A hello from one that has this clip, one that has none, and one that has an older one.
        for (have, whole) in [(text.place.header, !knows), (nil, true), ("1-a", true)] {
            let (r, d) = try await raw("/v1/hello", deflate.merging(have.map { ["X-TailClip-Have": $0] } ?? [:]) { $1 })
            let packed = r.value(forHTTPHeaderField: encoding) != nil
            XCTAssertEqual(packed, knows && whole, "\(have ?? "none")")
            let newest = try JSONDecoder().decode(Hello.self, from: packed ? Packing.unpack(d, atMost: 1_000_000) : d).newest
            XCTAssertEqual(newest?.id, text.id)
            XCTAssertEqual(newest?.text, whole ? text.text : nil, "\(have ?? "none")")
        }
        let answers = await node.greet(daemon)
        XCTAssertTrue(answers)
        XCTAssertEqual(node.newest, text, "still with its text")
        if knows { XCTAssertTrue(requests().contains { $0["x-tailclip-have"] != nil }, "the daemon says what it has") }

        // Packed here, unpacked there.
        if knows {
            var mine = text
            (mine.id, mine.stamp, mine.origin, mine.text) = ("packed", text.stamp + 1, node.me.id, long)
            (mine.size, mine.sha256) = (UInt64(long.utf8.count), Data(long.utf8).sha256Hex)
            let body = try XCTUnwrap(Packing.pack(jsonEncoder.encode(mine)))
            let (r, d) = try await raw("/v1/clip", [encoding: "deflate"], body: body)
            XCTAssertEqual(r.statusCode, 200)
            XCTAssertTrue(try JSONDecoder().decode(PushReply.self, from: d).accepted)
            let bomb = try XCTUnwrap(Packing.pack(Data(count: 100_000_000)))
            let refused = try await raw("/v1/clip", [encoding: "deflate"], body: bomb).0.statusCode
            XCTAssertEqual(refused, 413)
        }

        // Files that shrink, there and back, and one that is here in part.
        let log = Data(String(repeating: long, count: 10).utf8)
        let ours = dir.appendingPathComponent("swift.log"), rusts = dir.appendingPathComponent("rust.log")
        try log.write(to: ours)
        try (log + Data("from Rust".utf8)).write(to: rusts)
        let shared = try XCTUnwrap(node.share(kind: "file", file: ours, name: "swift.log", mime: "text/plain"))
        try await until("the daemon has the log") { try await ask("/v1/blob/\(shared.sha256)").1 == log }
        XCTAssertEqual(requests().last { $0["x-tailclip-accept"] != nil } != nil, knows)
        _ = try await ask("/local/send", ["path": rusts.path])
        try await until("the Mac has the log's clip") { node.newest?.name == "rust.log" }
        let theirLog = try XCTUnwrap(node.newest)
        let (r, d) = try await raw("/v1/blob/\(theirLog.sha256)", deflate.merging(["Range": "bytes=1000-"]) { $1 })
        XCTAssertEqual(r.statusCode, 206)
        XCTAssertEqual(r.value(forHTTPHeaderField: encoding), knows ? "deflate" : nil)
        XCTAssertEqual(try knows ? Packing.unpack(d, atMost: 10_000_000) : d, try Data(contentsOf: rusts).dropFirst(1000))
        try Data(contentsOf: rusts).prefix(500_000).write(to: dir.appendingPathComponent("blobs/\(theirLog.sha256).part"))
        let gotLog = await node.fetchBlob(theirLog)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(gotLog)), try Data(contentsOf: rusts))

        // A small file, there and back: along with its clip, and over a connection made before.
        // A daemon from before 0.28 fetches it, and has it fetched.
        let takes = node.taken(by: rust.id).file
        XCTAssertEqual(takes, knows ? 1_000_000 : 0)
        let small = dir.appendingPathComponent("small.png"), theirSmall = dir.appendingPathComponent("their small.png")
        try log.prefix(30_000).write(to: small)
        try log.prefix(40_000).write(to: theirSmall)
        node.getReady()
        let ourSmall = try XCTUnwrap(node.share(kind: "image", file: small, name: "small.png", mime: "image/png"))
        try await until("the daemon has the small file") { try await ask("/v1/blob/\(ourSmall.sha256)").1 == log.prefix(30_000) }
        if knows { XCTAssertFalse(lock.withLock { asked.contains { $0.path.hasSuffix(ourSmall.sha256) } }, "it came along") }
        _ = try await ask("/local/send", ["path": theirSmall.path])
        try await until("the Mac has the small file's clip") { node.newest?.name == "their small.png" }
        let last = try XCTUnwrap(node.newest)
        XCTAssertEqual(node.heldFile(last.sha256) != nil, knows)
        XCTAssertEqual(lock.withLock { asked.last { $0.path == "/v1/clip" }?.file }, knows ? 40_000 : nil)
        let gotSmall = await node.fetchBlob(last)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(gotSmall)), log.prefix(40_000))
        node.getReady()
        node.share(kind: "text", text: "over a connection made before")
        try await until("the daemon has the last text") {
            try JSONDecoder().decode(Clip?.self, from: await ask("/v1/newest").1)?.text == "over a connection made before"
        }
        XCTAssertTrue(node.peers.contains { $0.info.id == rust.id && $0.online })
        // Had such a connection failed, the clip would have gone again on another.
        let made = try await Connection(to: daemon)
        var post = URLRequest(url: URL(string: "http://\(daemon)/v1/clip")!, timeoutInterval: 3)
        post.httpMethod = "POST"
        post.setValue(key.requestToken, forHTTPHeaderField: "X-TailClip-Key")
        post.setValue("application/json", forHTTPHeaderField: "Content-Type")
        var next = try XCTUnwrap(node.newest)
        (next.id, next.stamp) = ("early", next.stamp + 1)
        post.httpBody = try jsonEncoder.encode(next)
        let (said, how) = try await made.send(post)
        XCTAssertEqual((how as? HTTPURLResponse)?.statusCode, 200)
        XCTAssertTrue(try JSONDecoder().decode(PushReply.self, from: said).accepted)
    }
}
