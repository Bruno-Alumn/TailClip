@testable import TailClip
import XCTest

final class FileBundleTests: XCTestCase {
    private var root: URL!
    private var from: URL { root.appendingPathComponent("from") }
    private var blobs: URL { root.appendingPathComponent("blobs") }
    private var to: URL { root.appendingPathComponent("to") }

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-bundle-\(UUID().uuidString)").resolvingSymlinksInPath()
        for d in [from, blobs, to] { try FileManager.default.createDirectory(at: d, withIntermediateDirectories: true) }
    }

    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    @discardableResult
    private func put(_ name: String, _ text: String, in dir: URL? = nil) throws -> URL {
        let u = (dir ?? from).appendingPathComponent(name)
        try FileManager.default.createDirectory(at: u.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(text.utf8).write(to: u)
        return u
    }

    private func names(_ d: URL) -> [String] { ((try? FileManager.default.contentsOfDirectory(atPath: d.path)) ?? []).sorted() }
    private func text(_ name: String) -> String? { try? String(contentsOf: to.appendingPathComponent(name), encoding: .utf8) }

    /// The same as in core/src/bundle.rs.
    private func sample() throws -> [URL] {
        try put("Trip/notes.txt", "Zug um 9\n")
        try put("Trip/Fotos/übersicht.txt", "1\n2\n3\n")
        try put("Trip/Fotos/.DS_Store", "clutter")
        try FileManager.default.createDirectory(at: from.appendingPathComponent("Trip/empty"), withIntermediateDirectories: true)
        return [try put("a.txt", "first"), from.appendingPathComponent("Trip"), try put("other/a.txt", "second")]
    }

    private let known = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../../../docs/design/bundle.zip").standardizedFileURL

    func testTheSameFilesGiveTheSameBytesAsInRust() throws {
        let p = try XCTUnwrap(FileBundle.pack(try sample(), into: blobs))
        XCTAssertEqual(p.name, "a.txt and 2 more.zip")
        XCTAssertEqual(p.items, 3)
        XCTAssertEqual(try Data(contentsOf: p.file), try Data(contentsOf: known))
        XCTAssertEqual(names(blobs), [p.contents.sha], "nothing else is left behind")
    }

    func testFilesAndFoldersArriveAsTheyWere() throws {
        XCTAssertNil(FileBundle.unpack(known, into: to, save: false), "only looked for")
        XCTAssertEqual(names(to), [])
        let got = try XCTUnwrap(FileBundle.unpack(known, into: to))
        XCTAssertEqual(got.map(\.lastPathComponent), ["a.txt", "Trip", "a (2).txt"])
        XCTAssertEqual(names(to), ["Trip", "a (2).txt", "a.txt"])
        XCTAssertEqual(text("a (2).txt"), "second")
        XCTAssertEqual(text("Trip/Fotos/übersicht.txt"), "1\n2\n3\n")
        XCTAssertEqual(names(to.appendingPathComponent("Trip")), ["Fotos", "empty", "notes.txt"])

        // Again: what is there already is used, unless it has changed since.
        try put("Trip/.DS_Store", "Finder was here", in: to)
        XCTAssertEqual(FileBundle.unpack(known, into: to), got)
        XCTAssertEqual(FileBundle.unpack(known, into: to, save: false), got)
        try put("Trip/notes.txt", "Zug um 8\n", in: to)
        try put("a.txt", "FIRST", in: to)
        XCTAssertNil(FileBundle.unpack(known, into: to, save: false))
        XCTAssertEqual(FileBundle.unpack(known, into: to)?.map(\.lastPathComponent), ["a (3).txt", "Trip (2)", "a (2).txt"])
        XCTAssertEqual(text("a.txt"), "FIRST", "nothing is overwritten")
    }

    func testWhatIsNotPacked() throws {
        try put("v1.2/a", "x")
        try put("secret", "s")
        try FileManager.default.createSymbolicLink(at: from.appendingPathComponent("v1.2/loop"), withDestinationURL: from.appendingPathComponent("v1.2"))
        try FileManager.default.createSymbolicLink(at: from.appendingPathComponent("v1.2/link"), withDestinationURL: from.appendingPathComponent("secret"))
        try put("Some.app/Contents/Info.plist", "x")
        let folder = from.appendingPathComponent("v1.2")
        let p = try XCTUnwrap(FileBundle.pack([folder, from.appendingPathComponent("Some.app"), from.appendingPathComponent("gone")], into: blobs))
        XCTAssertEqual(p.name, "v1.2.zip")
        XCTAssertEqual(p.items, 1)
        XCTAssertEqual(FileBundle.unpack(p.file, into: to).map { names($0[0]) }, ["a"])
        XCTAssertEqual(FileBundle.numbered("v1.2", 2, folder: true), "v1.2 (2)")
        XCTAssertEqual(FileBundle.numbered(".env", 2, folder: false), ".env (2)")

        XCTAssertNil(FileBundle.pack([from.appendingPathComponent("gone")], into: blobs))
        FileManager.default.createFile(atPath: folder.path + "/big", contents: nil)
        let big = try FileHandle(forWritingTo: folder.appendingPathComponent("big"))
        try big.truncate(atOffset: FileBundle.maxBytes)
        XCTAssertNil(FileBundle.pack([folder], into: blobs), "with the byte in a, one too many")
    }

    func testADamagedBundleIsTurnedDown() throws {
        let zip = try Data(contentsOf: known)
        // Any byte of it, and any length.
        var turnedDown = 0
        for i in 0..<zip.count {
            var bad = zip
            bad[i] ^= 0x55
            let f = root.appendingPathComponent("bad")
            try bad.write(to: f)
            if FileBundle.unpack(f, into: to) == nil { turnedDown += 1 }
            try zip.prefix(i).write(to: f)
            XCTAssertNil(FileBundle.unpack(f, into: to), "\(i)")
        }
        XCTAssertGreaterThan(turnedDown, 100)
        XCTAssertEqual(names(to).filter { $0.hasSuffix(".part") }, [])
        XCTAssertEqual(names(root), ["bad", "blobs", "from", "to"], "nothing reached outside")
    }

    func testABundleCannotReachOutsideItsFolder() throws {
        // The names in the sample, replaced by others of the same length.
        let zip = try Data(contentsOf: known)
        for (name, other) in [("Trip/empty/", "Trip/../../"), ("Trip/empty/", "/tmp/xxxxx/"), ("Trip/empty/", "Trip//mpty/"), ("Trip/empty/", "Trip/fotos/"), ("Trip/empty/", "Nope/empty/")] {
            var bad = zip
            while let r = bad.range(of: Data(name.utf8)) { bad.replaceSubrange(r, with: Data(other.utf8)) }
            let f = root.appendingPathComponent("bad")
            try bad.write(to: f)
            let got = FileBundle.unpack(f, into: to)
            // ".." becomes a plain name, here in a folder that isn't listed.
            XCTAssertNil(got, other)
            XCTAssertEqual(names(to), [], other)
        }
    }
}
