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
        for (header, most) in [("deflate, file=1000000", 1_000_000), ("file=5,br", 5), ("deflate", 0), ("file", 0), ("file=", 0), ("file=x", 0), ("xfile=5", 0), ("file=99999999999999999999", 0)] {
            XCTAssertEqual(Accepts(header).file, most, header)
        }
        XCTAssertEqual(Accepts(deflate: true, file: 1_000_000).header, "deflate, file=1000000")
        XCTAssertEqual(Accepts(deflate: true).header, "deflate")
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
}

private extension SystemRandomNumberGenerator {
    static func bytes(_ n: Int) -> [UInt8] {
        var g = SystemRandomNumberGenerator()
        return (0..<n).map { _ in g.next() }
    }
}
