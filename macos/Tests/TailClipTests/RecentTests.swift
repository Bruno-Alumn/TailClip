import XCTest
@testable import TailClip

final class RecentTests: XCTestCase {
    private func clip(_ text: String, sha: String? = nil, id: String = UUID().uuidString) -> Clip {
        Clip(id: id, origin: "o", originName: "Phone", stamp: 1, kind: "text", text: text, size: 0, sha256: sha ?? Data(text.utf8).sha256Hex, createdAt: "2026-12-23T10:00:00Z")
    }

    private func file(_ name: String) -> Clip {
        Clip(id: name, origin: "o", originName: "Phone", stamp: 1, kind: "file", name: name, mime: "application/pdf", size: 500_000_000, sha256: name, createdAt: "")
    }

    func testTheLastTenNewestFirstAndEachOnce() {
        var r = RecentClips()
        for i in 0..<15 { r.add(clip("\(i)")) }
        XCTAssertEqual(r.clips.compactMap(\.text), (5..<15).reversed().map(String.init))
        r.add(clip("8"))
        XCTAssertEqual(r.clips.compactMap(\.text), ["8", "14", "13", "12", "11", "10", "9", "7", "6", "5"])
        r.clear()
        XCTAssertEqual(r.clips.compactMap(\.text), ["8"])
    }

    func testOldTextsMakeRoomButFilesAndTheNewestStay() {
        var r = RecentClips()
        r.add(clip("old"))
        r.add(file("a.pdf"))
        r.add(clip(String(repeating: "x", count: 3_000_000)))
        r.add(clip(String(repeating: "y", count: 999_997)))
        XCTAssertEqual(r.clips.count, 4)
        r.add(clip("z"))
        XCTAssertEqual(r.clips.map { $0.text?.count ?? 0 }, [1, 999_997, 3_000_000, 0], "the oldest text goes first")
        r.add(clip(String(repeating: "w", count: 8_000_000)))
        XCTAssertEqual(r.clips.map { $0.text?.count ?? 0 }, [8_000_000, 0])
    }

    func testOneLineOfAnyText() {
        XCTAssertEqual(clip("\n  Dear Sam,\r\n\tthanks ").line, "Dear Sam, thanks")
        XCTAssertEqual(clip(" \n ").line, "Blank text")
        XCTAssertEqual(file("a.pdf").line, "a.pdf")
        // Eight megabytes, once of lines and once of a single character with accents piled on it.
        let long = clip(String(repeating: "line\n", count: 1_600_000)), tall = clip("a" + String(repeating: "\u{301}", count: 4_000_000))
        let started = Date()
        XCTAssertLessThanOrEqual(long.line.unicodeScalars.count, 200)
        XCTAssertLessThanOrEqual(tall.line.unicodeScalars.count, 200)
        XCTAssertLessThan(Date().timeIntervalSince(started), 0.05)
    }
}
