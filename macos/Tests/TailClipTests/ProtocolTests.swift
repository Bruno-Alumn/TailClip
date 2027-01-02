import XCTest
@testable import TailClip

/// Conformance with docs/design/protocol.md and the Rust and Kotlin implementations.
final class ProtocolTests: XCTestCase {
    func testRequestTokenMatchesTheSpec() {
        // HMAC-SHA256(key = bytes 0...31, "tailclip-p2p-v1 request"); the same vector is in core/src/lib.rs.
        let key = GroupKey(bytes: Data(0..<32))
        XCTAssertEqual(key.requestToken, "641d4c068f0248a04b8c7afd2fff0447a06cd9304daebc8b8cbd9b011a964b90")
    }

    func testOrderingIsStampThenOrigin() {
        func clip(_ s: UInt64, _ o: String) -> Clip {
            Clip(id: "\(s)\(o)", origin: o, originName: o, stamp: s, kind: "text", text: "x", size: 1, sha256: "", createdAt: "")
        }
        XCTAssertTrue(clip(2, "a").isNewer(than: clip(1, "z")))
        XCTAssertFalse(clip(1, "z").isNewer(than: clip(2, "a")))
        XCTAssertTrue(clip(2, "b").isNewer(than: clip(2, "a")))
        XCTAssertFalse(clip(2, "a").isNewer(than: clip(2, "a")))
        XCTAssertTrue(clip(1, "a").isNewer(than: nil))
    }

    func testTickNeverGoesBack() {
        let far: UInt64 = UInt64.max / 2
        XCTAssertEqual(tick(far), far + 1)
        let a = tick(0)
        XCTAssertGreaterThan(tick(a), a)
    }

    func testInviteRoundTrip() {
        let k = GroupKey.generate()
        let link = Invite(key: k, peer: "100.1.2.3:8788").link
        let back = Invite(link)
        XCTAssertEqual(back?.key, k)
        XCTAssertEqual(back?.peer, "100.1.2.3:8788")
        XCTAssertNil(Invite("tailclip://join?p=1.2.3.4:1"))
        // As a mail or a chat may break it.
        XCTAssertEqual(Invite(link.enumerated().map { $0 % 30 == 29 ? "\($1)\r\n " : "\($1)" }.joined()), Invite(link))
        XCTAssertNil(Invite("http://100.1.2.3:8787/?token=abc"))
    }

    func testHubLinks() {
        XCTAssertEqual(HubBridge.parse(" http://100.64.0.1:8787/?token=aaaaaaaaaaaaaaaa\n")?.base, "http://100.64.0.1:8787")
        XCTAssertEqual(HubBridge.parse("http://[fd7a::1]:8787/?token=aaaaaaaaaaaaaaaa")?.base, "http://[fd7a::1]:8787")
        XCTAssertNil(HubBridge.parse("http://100.64.0.1:8787/?token=short"))
        XCTAssertNil(HubBridge.parse("http://my%20hub:8787/?token=aaaaaaaaaaaaaaaa"), "a host no request can be made to")
    }

    func testClipJSONUsesSnakeCase() throws {
        let c = Clip(id: "i", origin: "o", originName: "Mac", stamp: 5, kind: "text", text: "hi", size: 2, sha256: "s", createdAt: "t")
        let json = String(data: try jsonEncoder.encode(c), encoding: .utf8)!
        XCTAssertTrue(json.contains("\"origin_name\":\"Mac\""))
        XCTAssertTrue(json.contains("\"created_at\":\"t\""))
    }

    func testPackingIsRawDeflate() throws {
        let text = Data(String(repeating: "Zug um 9, übrigens. ", count: 200).utf8)
        // Made by zlib with a window of -15.
        let theirs = "edc8a10d00200c45c155fe0004cf2a9524a4418080743b1c8b3103fe9d3c0b570c95a47beaeadee6ce329224499224499224499224c9ff7c"
        let bytes = Data(stride(from: 0, to: theirs.count, by: 2).map { UInt8(theirs.dropFirst($0).prefix(2), radix: 16)! })
        XCTAssertEqual(try Packing.unpack(bytes, atMost: text.count), text)
        XCTAssertThrowsError(try Packing.unpack(bytes, atMost: text.count - 1)) { XCTAssertTrue($0 is Packing.TooMuch) }
        XCTAssertThrowsError(try Packing.unpack(bytes.dropLast(3), atMost: text.count)) { XCTAssertTrue($0 is Packing.Damaged) }
        let ours = try XCTUnwrap(Packing.pack(text))
        XCTAssertLessThan(ours.count, 100)
        XCTAssertEqual(try Packing.unpack(ours, atMost: text.count), text)
        // Not worth it: short, or already packed.
        XCTAssertNil(Packing.pack(text.prefix(1_999)))
        XCTAssertNil(Packing.pack(Data(SystemRandomNumberGenerator.bytes(5_000))))
    }

    func testWhatADeviceAcceptsIsAList() {
        for yes in ["deflate", "br, deflate", "zstd,Deflate ,x;q=1"] { XCTAssertTrue(Accepts(yes).deflate, yes) }
        for no in [nil, "", "br", "deflated", "x-deflate, br"] { XCTAssertFalse(Accepts(no).deflate, no ?? "nothing") }
        for (header, most) in [("deflate, file=1000000", 1_000_000), ("file=5,br", 5), ("deflate", 0), ("file", 0), ("file=", 0), ("file=x", 0), ("file=-1", 0), ("file=5, file=-1", 5), ("xfile=5", 0), ("file=99999999999999999999", 0)] {
            XCTAssertEqual(Accepts(header).file, most, header)
        }
        XCTAssertEqual(Accepts(deflate: true, file: 1_000_000).header, "deflate, file=1000000")
        XCTAssertEqual(Accepts(deflate: true).header, "deflate")
    }

    func testPackedAndStoredBlocksTakeTurns() throws {
        // The same bytes in the tests of all three engines: packed, nothing, stored, and packed
        // again from scratch. The last block is empty.
        let mixed = "4a54c8c9cc4b55c84f534854c8c94fd70151c8025c00000000ffff001000efff73746f7265642061732069742069730a4a54c8c9cc4b55c84f534854c8c94fd70151c8025c00000000ffff010000ffff"
        let hex = Array(mixed), bytes = Data(stride(from: 0, to: hex.count, by: 2).map { UInt8(String(hex[$0...($0 + 1)]), radix: 16)! })
        let text = "a line of a log, a line of a log\n"
        XCTAssertEqual(try Packing.unpack(bytes, atMost: 1_000), Data("\(text)stored as it is\n\(text)".utf8))

        let data = Data(String(repeating: "line after line of a log\n", count: 60_000).utf8) + Data(SystemRandomNumberGenerator.bytes(1_500_000))
        let piece = 256 * 1024
        // Changes at every piece, never, at once, and in between.
        for turns in [[false, true], [false], [true], [false, false, false, true, true, true]] {
            for size in [1, piece - 1, piece, piece + 1, data.count] {
                let packer = FilePacker()
                var out = Data()
                for (i, start) in stride(from: 0, to: size, by: piece).enumerated() {
                    packer.stores = turns[i % turns.count]
                    try packer.feed(data[start..<min(start + piece, size)], last: start + piece >= size) { out.append(contentsOf: $0) }
                }
                XCTAssertLessThanOrEqual(out.count, size + size / 8 + 64 * 1024)
                XCTAssertTrue(try Packing.unpack(out, atMost: size) == data.prefix(size), "\(turns), \(size)")
                XCTAssertThrowsError(try Packing.unpack(out.dropLast(), atMost: size), "it has an end")
            }
        }
    }

    /// Sends 400 MB over a connection that takes `link` MB/s, and `buffer` MB at once, with a packer that
    /// does `pack` MB/s and makes a third of it. Returns the seconds and MB that took, and how often
    /// it changed its mind.
    private func sent(over link: Double, buffer: Double, pack: Double, size: Double = 400) -> (time: Double, sent: Double, turns: Int) {
        var choice = Choice(), time = 0.0, sent = 0.0, waiting = 0.0, turns = 0
        for _ in 0..<Int(size * 4) {
            let stored = choice.stores, busy = 0.25 / (stored ? 3_000 : pack), out = stored ? 0.25 : 0.25 / 3
            waiting = max(0, waiting - link * busy) + out
            let waited = max(0, waiting - buffer) / link
            waiting -= waited * link
            time += busy + waited
            sent += out
            choice.after(read: 250_000, sent: Int(out * 1e6), busy: busy, waited: waited)
            if choice.stores != stored { turns += 1 }
        }
        return (time + waiting / link, sent, turns)
    }

    func testAFileIsPackedUnlessThatHoldsItUp() {
        for buffer in [0.2, 4] {
            for pack in [30.0, 90] {
                for link in [0.5, 2.5, 0.8 * pack / 3] {
                    let r = sent(over: link, buffer: buffer, pack: pack)
                    XCTAssertLessThan(r.sent, 1.05 * 400 / 3, "\(link)")
                    XCTAssertLessThan(r.time, 1.06 * 400 / 3 / link, "\(link)")
                }
                // Between the two, it makes little difference, but trying mustn't cost much, or go on.
                for part in [0.4, 0.6, 0.8, 1, 1.2] {
                    let r = sent(over: part * pack, buffer: buffer, pack: pack)
                    XCTAssertLessThanOrEqual(r.turns, 10, "\(part)")
                    XCTAssertLessThan(r.time, 1.07 * 400 / pack, "\(part)")
                }
                let r = sent(over: 1_000, buffer: buffer, pack: pack)
                XCTAssertEqual(r.turns, 1)
                XCTAssertLessThan(r.time, 0.25 * 400 / pack)
            }
        }
        // Nothing is tried with a file that soon is through.
        XCTAssertEqual(sent(over: 1_000, buffer: 4, pack: 60, size: 20).turns, 0)
    }

    func testUnpackingStopsWhereItIsTold() throws {
        let bomb = try XCTUnwrap(Packing.pack(Data(count: 50_000_000)))
        struct Enough: Error {}
        var most = 0, pieces = 0
        XCTAssertThrowsError(try Unpacker().feed(bomb) { piece in
            (most, pieces) = (max(most, piece.count), pieces + 1)
            if pieces == 3 { throw Enough() }
        }) { XCTAssertTrue($0 is Enough) }
        XCTAssertEqual(pieces, 3, "all of it came at once")
        XCTAssertLessThanOrEqual(most, 64 * 1024)
    }

    func testWhatADeviceHasIsAStampAndAnOrigin() {
        let c = Clip(id: "i", origin: "a-b", originName: "Mac", stamp: 5, kind: "text", text: "hi", size: 2, sha256: "s", createdAt: "t")
        XCTAssertEqual(c.place.header, "5-a-b")
        let back = Clip.Place(header: "5-a-b")
        XCTAssertEqual(back?.stamp, 5)
        XCTAssertEqual(back?.origin, "a-b")
        XCTAssertEqual(Clip.Place(stamp: 5, origin: String(repeating: "a", count: 200)).header?.count, 202)
        for origin in ["ü", "a\r\nX-Extra: 1", "a\0", "\u{7F}", String(repeating: "a", count: 201)] {
            var c = c
            c.origin = origin
            XCTAssertNil(c.place.header, origin)
        }
        for bad in ["", "-", "5", "5-", "-a", "x-a", "-1-a", "5-ü", "18446744073709551616-a"] { XCTAssertNil(Clip.Place(header: bad), bad) }
    }

    func testInviteParsingAndConstantTimeEqualAndUIHelpers() throws {
        let key = GroupKey.generate()
        let link = Invite(key: key, peer: "100.64.0.1:8788").link
        XCTAssertEqual(Invite(link), Invite(key: key, peer: "100.64.0.1:8788"))
        XCTAssertNil(Invite("https://example.com/?k=\(key.bytes.base64urlNoPad)&p=100.64.0.1:8788"))
        XCTAssertNil(Invite("tailclip://other?k=\(key.bytes.base64urlNoPad)"))
        XCTAssertNil(Invite("tailclip://join?k=\(Data(repeating: 7, count: 31).base64urlNoPad)"))
        XCTAssertNil(Invite("tailclip://join?k=\(Data(repeating: 7, count: 33).base64urlNoPad)"))

        XCTAssertTrue(constantTimeEqual("", ""))
        XCTAssertTrue(constantTimeEqual("abcdef", "abcdef"))
        XCTAssertFalse(constantTimeEqual("", "a"))
        XCTAssertFalse(constantTimeEqual("a", "ab"))
        XCTAssertFalse(constantTimeEqual("abcdef", "bbcdef"))
        XCTAssertFalse(constantTimeEqual("abcdef", "abcdee"))
        XCTAssertFalse(constantTimeEqual("abcdef", "ABCDEF"))

        // Pure UI helpers & pixel-bomb thumbnail guard (20,000 x 20,000 PNG IHDR > 128M pixels).
        XCTAssertEqual(platformLabel("macos"), "Mac")
        XCTAssertEqual(platformLabel("windows"), "Windows")
        XCTAssertEqual(platformLabel("linux"), "Linux")
        XCTAssertEqual(platformLabel("android"), "Android")
        XCTAssertEqual(platformSymbol("macos"), "laptopcomputer")
        XCTAssertEqual(relativeTime(Date()), "just now")

        // Construct a minimal PNG with 20_000 x 20_000 IHDR header.
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-png-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        func crc32(_ data: Data) -> UInt32 {
            var s: UInt32 = 0xFFFFFFFF
            for b in data {
                s ^= UInt32(b)
                for _ in 0..<8 { s = (s & 1) != 0 ? (s >> 1) ^ 0xEDB88320 : s >> 1 }
            }
            return s ^ 0xFFFFFFFF
        }
        func chunk(_ type: String, _ payload: Data) -> Data {
            var out = withUnsafeBytes(of: UInt32(payload.count).bigEndian) { Data($0) }
            let body = Data(type.utf8) + payload
            out += body
            out += withUnsafeBytes(of: crc32(body).bigEndian) { Data($0) }
            return out
        }
        var ihdr = Data()
        ihdr += withUnsafeBytes(of: UInt32(20_000).bigEndian) { Data($0) }
        ihdr += withUnsafeBytes(of: UInt32(20_000).bigEndian) { Data($0) }
        ihdr += Data([8, 2, 0, 0, 0])
        let bombPNG = Data([137, 80, 78, 71, 13, 10, 26, 10]) + chunk("IHDR", ihdr) + chunk("IEND", Data())
        let url = dir.appendingPathComponent("bomb.png")
        try bombPNG.write(to: url)
        XCTAssertNil(Thumbnail.make(url), "pixel-bomb PNG (>128M pixels) must be refused")
    }
}

private extension SystemRandomNumberGenerator {
    static func bytes(_ n: Int) -> [UInt8] {
        var g = SystemRandomNumberGenerator()
        return (0..<n).map { _ in g.next() }
    }
}
