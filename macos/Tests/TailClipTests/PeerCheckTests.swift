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

        func ask(_ path: String, _ body: (any Encodable)? = nil) async throws -> (Int, Data) {
            var r = URLRequest(url: URL(string: "http://\(daemon)\(path)")!)
            r.setValue(key.requestToken, forHTTPHeaderField: "X-TailClip-Key")
            if let body {
                r.httpMethod = "POST"
                r.setValue("application/json", forHTTPHeaderField: "Content-Type")
                r.httpBody = try JSONEncoder().encode(body)
            }
            let (d, resp) = try await URLSession.shared.data(for: r)
            return ((resp as! HTTPURLResponse).statusCode, d)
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
    }
}
