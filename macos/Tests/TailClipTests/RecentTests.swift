import XCTest
@testable import TailClip

final class RecentTests: XCTestCase {
    private func clip(_ text: String, sha: String? = nil, id: String = UUID().uuidString) -> Clip {
        Clip(id: id, origin: "o", originName: "Phone", stamp: 1, kind: "text", text: text, size: 0, sha256: sha ?? Data(text.utf8).sha256Hex, createdAt: "2026-12-23T10:00:00Z")
    }

    private func file(_ name: String) -> Clip {
        Clip(id: name, origin: "o", originName: "Phone", stamp: 1, kind: "file", name: name, mime: "application/pdf", size: 500_000_000, sha256: name, createdAt: "")
    }

    func testTheLastFiftyNewestFirstAndEachOnce() {
        var r = RecentClips()
        for i in 0..<55 { r.add(clip("\(i)")) }
        XCTAssertEqual(r.clips.compactMap(\.text), (5..<55).reversed().map(String.init))
        r.add(clip("8"))
        XCTAssertEqual(r.clips.compactMap(\.text), ["8"] + (5..<55).reversed().filter { $0 != 8 }.map(String.init))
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

    /// The same as in the Rust and Android tests.
    func testAClipIsFoundByItsWords() {
        let letter = clip("Dear Sam,\n\nthe second OPTION works for us."), pdf = file("Übersicht 2026.pdf")
        XCTAssertTrue(letter.has("option sam"))
        XCTAssertFalse(letter.has("option bob"))
        XCTAssertTrue(pdf.has("ÜBERSICHT .pdf"))
        XCTAssertTrue(letter.has(" "))
        XCTAssertTrue(letter.has("us.") && letter.has("DEAR"), "at the very end and start")
        XCTAssertFalse(letter.has("us.x") || clip("a").has("ab") || clip("").has("a"))
        XCTAssertTrue(clip("[x] ÄRGER").has("[X] ärger"))
        XCTAssertFalse(clip("{x}").has("[x]"), "only letters have a case")
        XCTAssertFalse(clip(String(repeating: "x", count: 10_000) + "needle").has("needle"), "too far into a long text")
        // "İstanbul", and an s in the middle of a word that a Greek keyboard has as one at its end.
        for (text, words) in [("İSTANBUL Isparta", "istanbul ısparta"), ("I\u{307}stanbul", "istanbul"), ("istanbul", "İST"), ("Isparta", "ıs"), ("οδος", "ΟΔΟΣ"), ("ΟΔΟΣ", "οδοσ"), ("οδοσήμανση", "ΟΔΟΣ"), ("Straße", "STRAẞE"), ("👍🏽 नमस्ते", "👍 नमस"),
                              // An "ü" as two characters, as the names of files may have it.
                              ("U\u{308}bersicht", "über"), ("Übersicht", "u\u{308}ber")] {
            XCTAssertTrue(clip(text).has(words), words)
        }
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

    /// The same lists as in the Rust and Android tests.
    func testOnlyAWebAddressAloneIsALink() {
        for t in ["https://example.com", "http://example.com:8080/a?b=c&d=%20#e", "HTTPS://Example.com/", "https://münchen.example/straße", "https://[2001:db8::1]/", "https://example.com/a|b"] {
            XCTAssertNotNil(clip(t).link, t)
            XCTAssertEqual(clip(" \(t)\r\n").link, clip(t).link, t)
        }
        XCTAssertEqual(clip("http://example.com:8080/a?b=c&d=%20#e").link?.absoluteString, "http://example.com:8080/a?b=c&d=%20#e")
        for t in ["", " ", "https://", "https:///etc", "https://?a", "example.com", "www.example.com", "see https://example.com", "https://example.com and more",
                  "https://example.com\nhttps://example.org", "ftp://example.com", "file:///etc/passwd", "javascript://example.com/%0aalert(1)", "ms-settings://x",
                  "https://example.com/\" --flag", "https://example.com/\"--flag", "https://example.com/<b>", "https://example.com\\x", "https://example.com/\u{0}",
                  "https://example.com/" + String(repeating: "a", count: 9_000)] {
            XCTAssertNil(clip(t).link, String(t.prefix(60)))
        }
        XCTAssertNil(file("https://example.com").link)
    }

    func testAPinnedTextStaysAboveTheOthers() {
        func sha(_ s: String) -> String { Data(s.utf8).sha256Hex }
        func clip(_ s: String) -> Clip { Clip(id: UUID().uuidString, origin: "a", originName: "Mac", stamp: 1, kind: "text", text: s, size: UInt64(s.utf8.count), sha256: sha(s), createdAt: "") }
        var r = RecentClips()
        for t in ["address", "one", "reply", "two"] { r.add(clip(t)) }
        r.pin(sha("address"), true)
        r.pin(sha("reply"), true)
        XCTAssertEqual(r.clips.compactMap(\.text), ["two", "address", "reply", "one"])
        // Copied again it is the newest, and back in its place after the next copy.
        r.add(clip("reply"))
        XCTAssertEqual(r.clips.compactMap(\.text), ["reply", "address", "two", "one"])
        r.add(clip("three"))
        XCTAssertEqual(r.clips.compactMap(\.text), ["three", "address", "reply", "two", "one"])
        r.clear()
        for i in 0..<60 { r.add(clip("later \(i)")) }
        XCTAssertEqual(r.clips.prefix(3).compactMap(\.text), ["later 59", "address", "reply"])
        // It goes back among the others.
        r.pin(sha("address"), false)
        XCTAssertEqual(r.clips.prefix(3).compactMap(\.text), ["later 59", "reply", "address"])
        // Not too long, and not too many.
        r.add(clip(String(repeating: "x", count: RecentClips.mostPinnedText + 1)))
        r.pin(r.clips[0].sha256, true)
        XCTAssertFalse(r.isPinned(r.clips[0].sha256))
        for i in 0..<RecentClips.mostPinned { r.add(clip("p\(i)")); r.pin(sha("p\(i)"), true) }
        XCTAssertEqual(r.pinned.count, RecentClips.mostPinned)
    }
}
