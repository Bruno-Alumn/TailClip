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
        let files = try sample()
        let sha = FileBundle.sha(of: files, in: blobs)
        XCTAssertEqual(try? FileManager.default.contentsOfDirectory(atPath: blobs.path), [], "only to compare it")
        let p = try XCTUnwrap(FileBundle.pack(files, into: blobs))
        XCTAssertEqual(sha, p.contents.sha)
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
        // What is around the files counts too: whoever gets it goes by the size of the ZIP.
        let around = p.contents.size - 1 + 76 + 2 * UInt64("v1.2/big".utf8.count)
        try big.truncate(atOffset: FileBundle.maxBytes - around)
        XCTAssertNil(FileBundle.pack([folder], into: blobs))
        try big.truncate(atOffset: FileBundle.maxBytes - around - 1)
        XCTAssertEqual(FileBundle.pack([folder], into: blobs)?.contents.size, FileBundle.maxBytes)
    }

    func testWhatCannotBeReadIsLeftOutAndCounted() throws {
        let (a, b) = (try put("a", "x"), try put("b", "y"))
        let c = try put("d/c", "z"), locked = try put("d/locked/e", "e").deletingLastPathComponent()
        for u in [a, c, locked] { try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: u.path) }
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: locked.path) }
        let p = try XCTUnwrap(FileBundle.pack([a, b, from.appendingPathComponent("d")], into: blobs))
        XCTAssertEqual(p.name, "b and 1 more.zip")
        XCTAssertEqual(p.items, 2)
        XCTAssertEqual(p.unreadable, 3)
        XCTAssertEqual(FileBundle.unpack(p.file, into: to)?.count, 2)
        XCTAssertNil(FileBundle.pack([a], into: blobs))
    }

    func testABundleIsKnownByItsFirstBytes() throws {
        XCTAssertTrue(FileBundle.isOurs(known))
        var other = try Data(contentsOf: known)
        other[8] = 8
        let f = root.appendingPathComponent("other")
        try other.write(to: f)
        XCTAssertFalse(FileBundle.isOurs(f))
        XCTAssertFalse(FileBundle.isOurs(root.appendingPathComponent("gone")))
    }

    func testBundlesThatArriveAtOnceAreAllUnpacked() throws {
        // Different files and folders of the same names, each bundle twice.
        let zips = try (0..<8).map { i in
            let both = [try put("\(i)/a.txt", "\(i)"), try put("\(i)/d/x", "\(i)").deletingLastPathComponent()]
            return try XCTUnwrap(FileBundle.pack(both, into: blobs)).file
        }
        for round in 0..<20 {
            let out = to.appendingPathComponent("\(round)")
            try FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
            DispatchQueue.concurrentPerform(iterations: 16) { n in
                guard let got = FileBundle.unpack(zips[n % 8], into: out) else { return XCTFail("not unpacked") }
                XCTAssertEqual(try? String(contentsOf: got[0], encoding: .utf8), "\(n % 8)")
                XCTAssertEqual(try? String(contentsOf: got[1].appendingPathComponent("x"), encoding: .utf8), "\(n % 8)")
            }
            XCTAssertEqual(names(out).filter { $0.hasPrefix(".") }, [], "nothing else is left behind")
            XCTAssertEqual(names(out).count, 16, "the same files are there once")
        }
    }

    func testWhatWasThereStaysWhenTheRestCannotBeSaved() throws {
        let all = [try put("a", "same"), try put("b", "1"), try put("c", "2")]
        let tops = try FileBundle.read(Data(contentsOf: XCTUnwrap(FileBundle.pack(all, into: blobs)).file)).map { [$0] }
        // Since the names were chosen, the same "a" has come with another clip, and "c" is lost.
        try put("a", "other", in: to)
        try put("a (2)", "same", in: to)
        var found = ["a", "b", "c"].map { to.appendingPathComponent($0) }
        XCTAssertFalse(FileBundle.moveAll([(all[0], 0), (all[1], 1), (from.appendingPathComponent("gone"), 2)], tops, to: to, &found))
        XCTAssertEqual(names(to), ["a", "a (2)"])
        // And without that, the one that was there is the clip's.
        try put("b", "1")
        found = ["a", "b"].map { to.appendingPathComponent($0) }
        XCTAssertTrue(FileBundle.moveAll([(all[0], 0), (all[1], 1)], tops, to: to, &found))
        XCTAssertEqual(found.map(\.lastPathComponent), ["a (2)", "b"])
    }

    func testNamesThatDifferOnlyInCaseAreTwoFiles() throws {
        let zip = try XCTUnwrap(FileBundle.pack([try put("A (2).txt", "same"), try put("a.txt", "same")], into: blobs)).file
        try put("a.txt", "other", in: to)
        for _ in 0..<2 {
            XCTAssertEqual(FileBundle.unpack(zip, into: to)?.map(\.lastPathComponent), ["A (2).txt", "a (3).txt"])
            XCTAssertEqual(names(to).count, 3)
        }
    }

    func testOnlyOldLeftoversAreRemoved() throws {
        let old = [".\(UUID().uuidString).part", ".mine.part", "a"], new = ".\(UUID().uuidString).part"
        for n in old { try put("\(n)/x", "x", in: to) }
        for n in old { try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -7200)], ofItemAtPath: to.appendingPathComponent(n).path) }
        try put("\(new)/x", "x", in: to)
        FileBundle.tidy(to)
        XCTAssertEqual(names(to), [new, ".mine.part", "a"].sorted())
    }

    func testAnAccentDoesNotHideAFolder() throws {
        // To Swift, "/" and this one character after it are a single other character.
        let accent = "/\u{301}"
        XCTAssertEqual(Storage.safeFileName("..\(accent)x"), "\u{301}x")
        let zip = try Data(contentsOf: known)
        for other in ["Trip/..\(accent)/", "Trip\(accent)emp/"] {
            var bad = zip
            XCTAssertEqual(other.utf8.count, "Trip/empty/".utf8.count)
            while let r = bad.range(of: Data("Trip/empty/".utf8)) { bad.replaceSubrange(r, with: Data(other.utf8)) }
            let f = root.appendingPathComponent("bad")
            try bad.write(to: f)
            XCTAssertNil(FileBundle.unpack(f, into: to), other)
            XCTAssertEqual(names(to), [], other)
        }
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

    private func craftZip(
        name: Data,
        payload: Data,
        method: UInt16 = 0,
        comp: UInt32? = nil,
        uncomp: UInt32? = nil,
        extraLen: UInt16 = 0,
        commentLen: UInt16 = 0,
        countOverride: UInt16? = nil,
        eocdTrailing: Data = Data()
    ) -> Data {
        func u16(_ v: UInt16) -> Data { withUnsafeBytes(of: v.littleEndian) { Data($0) } }
        func u32(_ v: UInt32) -> Data { withUnsafeBytes(of: v.littleEndian) { Data($0) } }
        let c = comp ?? UInt32(payload.count)
        let u = uncomp ?? UInt32(payload.count)
        let crc = payload.withUnsafeBytes { ptr -> UInt32 in
            var s: UInt32 = 0xFFFFFFFF
            for b in ptr {
                s ^= UInt32(b)
                for _ in 0..<8 { s = (s & 1) != 0 ? (s >> 1) ^ 0xEDB88320 : s >> 1 }
            }
            return s ^ 0xFFFFFFFF
        }
        var out = Data("PK\u{3}\u{4}".utf8)
        for v in [20, 0x0800, method, 0, 0x0021] as [UInt16] { out += u16(v) }
        for v in [crc, c, u] { out += u32(v) }
        out += u16(UInt16(name.count)) + u16(0) + name + payload
        let cdStart = UInt32(out.count)
        var cd = Data("PK\u{1}\u{2}".utf8) + u16(0x0314)
        for v in [20, 0x0800, method, 0, 0x0021] as [UInt16] { cd += u16(v) }
        for v in [crc, c, u] { cd += u32(v) }
        cd += u16(UInt16(name.count)) + u16(extraLen) + u16(commentLen) + Data(count: 8) + u32(0) + name + Data(count: Int(extraLen) + Int(commentLen))
        let count = countOverride ?? 1
        out += cd + Data("PK\u{5}\u{6}\0\0\0\0".utf8) + u16(count) + u16(count) + u32(UInt32(cd.count)) + u32(cdStart) + u16(UInt16(eocdTrailing.count)) + eocdTrailing
        return out
    }

    func testAdversarialZipEntriesAreRejectedExplicitly() throws {
        let ok = craftZip(name: Data("ok.txt".utf8), payload: Data("hi".utf8))
        let okFile = root.appendingPathComponent("ok.zip")
        try ok.write(to: okFile)
        XCTAssertEqual(FileBundle.unpack(okFile, into: to)?.map(\.lastPathComponent), ["ok.txt"])
        try FileManager.default.removeItem(at: to.appendingPathComponent("ok.txt"))

        let badCases: [(String, Data)] = [
            ("deflate method", craftZip(name: Data("a.txt".utf8), payload: Data("hi".utf8), method: 8)),
            ("uncomp != comp", craftZip(name: Data("a.txt".utf8), payload: Data("hi".utf8), comp: 2, uncomp: 999)),
            ("extraLen != 0", craftZip(name: Data("a.txt".utf8), payload: Data("hi".utf8), extraLen: 4)),
            ("commentLen != 0", craftZip(name: Data("a.txt".utf8), payload: Data("hi".utf8), commentLen: 4)),
            ("count == 0", craftZip(name: Data("a.txt".utf8), payload: Data("hi".utf8), countOverride: 0)),
            ("count > max", craftZip(name: Data("a.txt".utf8), payload: Data("hi".utf8), countOverride: UInt16(FileBundle.maxEntries + 1))),
            ("folder nonzero size", craftZip(name: Data("dir/".utf8), payload: Data("hi".utf8))),
            ("invalid utf8", craftZip(name: Data([0xFF, 0xFE, 0x2E, 0x74]), payload: Data("hi".utf8))),
            ("eocd trailing", craftZip(name: Data("a.txt".utf8), payload: Data("hi".utf8), eocdTrailing: Data("tail".utf8))),
        ]
        for (label, raw) in badCases {
            let f = root.appendingPathComponent("adv.zip")
            try raw.write(to: f)
            XCTAssertNil(FileBundle.unpack(f, into: to), label)
            XCTAssertEqual(names(to), [], label)
        }
    }
}
