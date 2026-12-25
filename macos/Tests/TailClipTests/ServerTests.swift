import Network
import XCTest
@testable import TailClip

/// What anyone who can reach the port may send, with or without the group's key.
final class ServerTests: XCTestCase {
    private var servers: [HTTPServer] = []

    private func serve(patience: TimeInterval = 15, key: String? = nil,
                       _ handler: @escaping (HTTPServer.Request) -> HTTPServer.Response = { _ in .json(["ok": true]) }) async -> UInt16 {
        let server = HTTPServer(patience: patience)
        server.handler = handler
        if let key { server.allows = { $0["x-tailclip-key"] == key } }
        server.listen(on: "127.0.0.1", port: 0)
        servers.append(server)
        while (server.port ?? 0) == 0 { try? await Task.sleep(for: .milliseconds(5)) }
        return server.port!
    }

    override func tearDown() {
        for s in servers { s.stop() }
    }

    private func connect(_ port: UInt16) -> NWConnection {
        let c = NWConnection(host: "127.0.0.1", port: NWEndpoint.Port(rawValue: port)!, using: .tcp)
        c.start(queue: .global())
        return c
    }

    /// Everything the server sends before it closes the connection.
    private func answer(on c: NWConnection) async -> String {
        var all = Data()
        while true {
            let (d, done): (Data?, Bool) = await withCheckedContinuation { k in
                c.receive(minimumIncompleteLength: 1, maximumLength: 1 << 20) { d, _, done, err in k.resume(returning: (d, done || err != nil)) }
            }
            if let d { all.append(d) }
            if done { c.cancel(); return String(decoding: all, as: UTF8.self) }
        }
    }

    private func send(_ request: String, to port: UInt16) async -> String {
        let c = connect(port)
        c.send(content: Data(request.utf8), completion: .idempotent)
        return await answer(on: c)
    }

    private func status(_ reply: String) -> String { String(reply.prefix(12)) }

    func testALengthThatIsntOneIsTurnedDown() async {
        let port = await serve()
        // The first of these used to end the app.
        for bad in ["-1", "-9223372036854775808", "abc", "1e3", "99999999999999999999999", "5, 5"] {
            let reply = await send("POST /v1/clip HTTP/1.1\r\nContent-Length: \(bad)\r\n\r\nhello", to: port)
            XCTAssertEqual(status(reply), "HTTP/1.1 400", bad)
        }
        let fine = await send("POST /v1/clip HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello", to: port)
        XCTAssertEqual(status(fine), "HTTP/1.1 200")
    }

    func testNonsenseIsTurnedDown() async {
        let port = await serve()
        for bad in ["\r\n\r\n", "GET\r\n\r\n", "\0\0\0\0\r\n\r\n", String(repeating: "X-Y: z\r\n", count: 20_000)] {
            let reply = await send(bad, to: port)
            XCTAssertTrue(["HTTP/1.1 400", "HTTP/1.1 431"].contains(status(reply)), String(bad.prefix(20)))
        }
        let fine = await send("GET /v1/hello HTTP/1.1\r\n\r\n", to: port)
        XCTAssertEqual(status(fine), "HTTP/1.1 200")
    }

    func testTheKeyIsCheckedBeforeABodyIsRead() async {
        var bodies = 0
        let port = await serve(key: "right") { _ in bodies += 1; return .json(["ok": true]) }
        // Announces a body and never sends it. Without the key, nobody waits for it.
        let started = Date()
        let refused = await send("POST /v1/clip HTTP/1.1\r\nX-TailClip-Key: wrong\r\nContent-Length: 16000000\r\n\r\n", to: port)
        XCTAssertEqual(status(refused), "HTTP/1.1 401")
        XCTAssertLessThan(Date().timeIntervalSince(started), 2)
        XCTAssertEqual(bodies, 0)

        let welcome = await send("POST /v1/clip HTTP/1.1\r\nX-TailClip-Key: right\r\nContent-Length: 5\r\n\r\nhello", to: port)
        XCTAssertEqual(status(welcome), "HTTP/1.1 200")
        XCTAssertEqual(bodies, 1)
    }

    func testABodyInPiecesIsPutTogether() async {
        var got = Data()
        let port = await serve(key: "right") { r in got = r.body; return .json(["ok": true]) }
        let body = Data((0..<3_000_000).map { UInt8($0 % 251) })
        let c = connect(port)
        c.send(content: Data("POST /v1/clip HTTP/1.1\r\nX-TailClip-Key: right\r\nContent-Le".utf8), completion: .idempotent)
        try? await Task.sleep(for: .milliseconds(50))
        c.send(content: Data("ngth: \(body.count)\r\n\r\n".utf8) + body.prefix(10), completion: .idempotent)
        try? await Task.sleep(for: .milliseconds(50))
        c.send(content: body.dropFirst(10), completion: .idempotent)
        let reply = await answer(on: c)
        XCTAssertEqual(status(reply), "HTTP/1.1 200")
        XCTAssertEqual(got, body)
    }

    func testABodyLongerThanAClipCanBeIsTurnedDown() async {
        var longest = 0
        let port = await serve(key: "right") { r in longest = r.body.count; return .json(["ok": true]) }
        let most = 16 * 1024 * 1024
        let c = connect(port)
        c.send(content: Data("POST /v1/clip HTTP/1.1\r\nX-TailClip-Key: right\r\nContent-Length: \(most)\r\n\r\n".utf8) + Data(count: most), completion: .idempotent)
        let fits = await answer(on: c)
        XCTAssertEqual(status(fits), "HTTP/1.1 200")
        XCTAssertEqual(longest, most)
        let reply = await send("POST /v1/clip HTTP/1.1\r\nX-TailClip-Key: right\r\nContent-Length: \(16 * 1024 * 1024 + 1)\r\n\r\n", to: port)
        XCTAssertEqual(status(reply), "HTTP/1.1 413")
    }

    func testAPackedBodyIsUnpackedUpToTheSameLimit() async throws {
        var got: [Data] = []
        let port = await serve { r in got.append(r.body); return .json(["ok": true]) }
        func post(_ body: Data, _ encoding: String = "deflate") async -> String {
            let c = connect(port)
            c.send(content: Data("POST /v1/clip HTTP/1.1\r\nX-TailClip-Encoding: \(encoding)\r\nContent-Length: \(body.count)\r\n\r\n".utf8) + body, completion: .idempotent)
            return status(await answer(on: c))
        }
        let most = 16 * 1024 * 1024, fits = Data(count: most), packed = try XCTUnwrap(Packing.pack(fits))
        var reply = await post(packed)
        XCTAssertEqual(reply, "HTTP/1.1 200")
        XCTAssertEqual(got, [fits])
        for size in [most + 1, 200_000_000] {
            let bomb = try XCTUnwrap(Packing.pack(Data(count: size)))
            reply = await post(bomb)
            XCTAssertEqual(reply, "HTTP/1.1 413", "\(size)")
        }
        // Damaged, cut off, or packed some other way: a 4xx, after which it is sent plain.
        for (body, encoding) in [(Data("hello there".utf8), "deflate"), (packed.dropLast(20), "deflate"), (Data(), "deflate"), (packed, "br")] {
            reply = await post(body, encoding)
            XCTAssertEqual(reply, "HTTP/1.1 400", encoding)
        }
        XCTAssertEqual(got.count, 1)
    }

    func testAFileAfterTheJSONIsSetApart() async {
        var got: [(body: Data, file: Data?)] = []
        let port = await serve { r in got.append((r.body, r.file)); return .json(["ok": true]) }
        func post(_ size: String, _ more: String = "") async -> String {
            status(await send("POST /v1/clip HTTP/1.1\r\nX-TailClip-File: \(size)\r\n\(more)Content-Length: 7\r\n\r\n{}right", to: port))
        }
        for (size, body, file) in [("5", "{}", "right"), ("0", "{}right", ""), ("7", "", "{}right")] {
            let reply = await post(size)
            XCTAssertEqual(reply, "HTTP/1.1 200", size)
            XCTAssertEqual(got.last?.body, Data(body.utf8), size)
            XCTAssertEqual(got.last?.file, Data(file.utf8), size)
        }
        let good = got.count
        for size in ["", "x", "-1", "+5", "5.0", "5,5", "0x5", "٥", "8", "99999999999999999999"] {
            let reply = await post(size)
            XCTAssertEqual(reply, "HTTP/1.1 400", size)
        }
        for encoding in ["deflate", "br"] {
            let reply = await post("5", "X-TailClip-Encoding: \(encoding)\r\n")
            XCTAssertEqual(reply, "HTTP/1.1 400", encoding)
        }
        XCTAssertEqual(got.count, good)
    }

    func testAFilesTypeCantAddAHeader() async {
        let port = await serve { _ in .init(status: 200, contentType: "image/png\r\nX-Extra: 1\r\n\r\nother", body: Data("body".utf8)) }
        let reply = await send("GET / HTTP/1.1\r\n\r\n", to: port)
        XCTAssertTrue(reply.hasPrefix("HTTP/1.1 200 OK\r\nContent-Type: image/pngX-Extra: 1other\r\nContent-Length: 4\r\n"), reply)
        XCTAssertTrue(reply.hasSuffix("\r\n\r\nbody"))
    }

    func testManySilentConnectionsDontStopARealOne() async {
        let port = await serve(patience: 0.5)
        // More than the server keeps open at once: the ones that waited longest make room.
        let silent = (0..<100).map { _ in connect(port) }
        try? await Task.sleep(for: .milliseconds(200))
        let started = Date()
        let reply = await send("GET /v1/hello HTTP/1.1\r\n\r\n", to: port)
        XCTAssertEqual(status(reply), "HTTP/1.1 200")
        XCTAssertLessThan(Date().timeIntervalSince(started), 3)
        // Each of them is hung up on once the server's patience runs out.
        for c in silent {
            let nothing = await answer(on: c)
            XCTAssertTrue(nothing.isEmpty)
        }
        XCTAssertLessThan(Date().timeIntervalSince(started), 10)
    }

    // MARK: the listener

    private func until(_ timeout: TimeInterval = 3, _ done: () -> Bool) async {
        let end = Date().addingTimeInterval(timeout)
        while !done(), Date() < end { try? await Task.sleep(for: .milliseconds(10)) }
    }

    func testAPortThatIsTakenIsNoticedAndCanBeTriedAgain() async {
        let port = await serve()
        let second = HTTPServer()
        servers.append(second)
        let failed = expectation(description: "told that it isn't listening")
        second.onFailure = { failed.fulfill() }
        second.listen(on: "127.0.0.1", port: port)
        await fulfillment(of: [failed], timeout: 3)
        XCTAssertNil(second.boundIP)

        // Once the port is free, asking again is enough.
        servers[0].stop()
        try? await Task.sleep(for: .milliseconds(100))
        second.listen(on: "127.0.0.1", port: port)
        await until { second.port == port }
        let reply = await send("GET / HTTP/1.1\r\n\r\n", to: port)
        XCTAssertEqual(status(reply), "HTTP/1.1 404")
    }

    func testAnAddressThisMacNoLongerHasIsNotTakenForListening() async {
        let server = HTTPServer()
        servers.append(server)
        let failed = expectation(description: "told that it isn't listening")
        server.onFailure = { failed.fulfill() }
        server.listen(on: "192.0.2.1", port: 0)
        await fulfillment(of: [failed], timeout: 3)
        XCTAssertNil(server.boundIP)
        server.listen(on: "127.0.0.1", port: 0)
        await until { (server.port ?? 0) != 0 }
        let reply = await send("GET / HTTP/1.1\r\n\r\n", to: server.port ?? 0)
        XCTAssertEqual(status(reply), "HTTP/1.1 404")
    }

    /// The app asks from the main thread while the node moves the listener from its own.
    func testTheListenerCanBeMovedAndAskedAboutFromSeveralThreads() async {
        let server = HTTPServer()
        servers.append(server)
        await withTaskGroup(of: Void.self) { g in
            for i in 0..<8 {
                g.addTask {
                    for _ in 0..<50 {
                        switch i % 4 {
                        case 0: server.listen(on: "127.0.0.1", port: 0)
                        case 1: server.stop()
                        case 2: _ = server.port
                        default: _ = server.boundIP
                        }
                    }
                }
            }
        }
        server.stop()
        server.listen(on: "127.0.0.1", port: 0)
        await until { (server.port ?? 0) != 0 }
        let reply = await send("GET / HTTP/1.1\r\n\r\n", to: server.port ?? 0)
        XCTAssertEqual(status(reply), "HTTP/1.1 404")
    }
}
