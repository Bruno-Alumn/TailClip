import XCTest
@testable import TailClip

final class MoverTests: XCTestCase {
    private var dir: URL!

    override func setUpWithError() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("mover-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    override func tearDown() { try? FileManager.default.removeItem(at: dir) }

    private func app(in folder: String, says what: String) throws -> URL {
        let app = dir.appendingPathComponent(folder).appendingPathComponent("TailClip.app")
        let inside = app.appendingPathComponent("Contents/MacOS")
        try FileManager.default.createDirectory(at: inside, withIntermediateDirectories: true)
        try Data(what.utf8).write(to: inside.appendingPathComponent("TailClip"))
        return app
    }

    private func marked(_ file: URL) -> Bool { getxattr(file.path, "com.apple.quarantine", nil, 0, 0, 0) >= 0 }

    func testWhatIsOffered() {
        XCTAssertEqual(Mover.offer(here: "0.27.0", there: "0.9.1"), .replace("0.9.1"))
        XCTAssertEqual(Mover.offer(here: "0.27.0", there: "0.27.0"), .open)
        XCTAssertEqual(Mover.offer(here: "0.27.0", there: "0.100.0"), .open)
    }

    func testABrokenOneInApplicationsIsReplacedAndNotOpened() throws {
        let mover = Mover(app: try app(in: "image", says: "new"), folder: dir.appendingPathComponent("Applications"))
        XCTAssertEqual(mover.offer, .move)
        let there = try app(in: "Applications", says: "not a program")
        XCTAssertEqual(mover.offer, .replace(nil))
        NSDictionary(dictionary: ["CFBundleShortVersionString": "99.0"]).write(to: there.appendingPathComponent("Contents/Info.plist"), atomically: true)
        XCTAssertEqual(mover.offer, .replace(nil))
    }

    /// macOS lists the user's own folder first, whatever order it is asked for.
    func testTheApplicationsFolderOfAllComesFirst() {
        XCTAssertEqual(Mover.folders.map(\.path), ["/Applications", NSHomeDirectory() + "/Applications"])
    }

    func testACopyIsPutInApplicationsWithoutTheMarkOfADownload() throws {
        let from = try app(in: "image", says: "new")
        let binary = "Contents/MacOS/TailClip"
        let mark = Data("0081;0;Safari;".utf8)
        for file in [from, from.appendingPathComponent(binary)] {
            XCTAssertEqual(mark.withUnsafeBytes { setxattr(file.path, "com.apple.quarantine", $0.baseAddress, mark.count, 0, 0) }, 0)
        }
        let mover = Mover(app: from, folder: dir.appendingPathComponent("Applications"))
        // Into a folder that isn't there yet, and over the one that was put there.
        for says in ["new", "newer"] {
            try Data(says.utf8).write(to: from.appendingPathComponent(binary))
            try mover.put()
            XCTAssertEqual(try String(contentsOf: mover.target.appendingPathComponent(binary), encoding: .utf8), says)
            XCTAssertFalse(marked(mover.target))
            XCTAssertFalse(marked(mover.target.appendingPathComponent(binary)))
        }
        XCTAssertTrue(marked(from))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: mover.folder.path), ["TailClip.app"])
    }

    func testACopyThatFailsLeavesTheOldOne() throws {
        let old = try app(in: "Applications", says: "old")
        let mover = Mover(app: dir.appendingPathComponent("gone/TailClip.app"), folder: dir.appendingPathComponent("Applications"))
        XCTAssertThrowsError(try mover.put())
        XCTAssertEqual(try String(contentsOf: old.appendingPathComponent("Contents/MacOS/TailClip"), encoding: .utf8), "old")
        // The copy is made, but the old one can't be ended.
        struct StillOpen: Error {}
        let good = Mover(app: try app(in: "image", says: "new"), folder: dir.appendingPathComponent("Applications"))
        XCTAssertThrowsError(try good.put { throw StillOpen() })
        XCTAssertEqual(try String(contentsOf: old.appendingPathComponent("Contents/MacOS/TailClip"), encoding: .utf8), "old")
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: good.folder.path), ["TailClip.app"])
    }

    func testItGoesWhereItIsAlreadyOrWhereTheUserMayWrite() throws {
        let fm = FileManager.default
        let (all, mine) = (dir.appendingPathComponent("all"), dir.appendingPathComponent("mine"))
        for d in [all, mine] { try fm.createDirectory(at: d, withIntermediateDirectories: true) }
        XCTAssertEqual(Mover.folder(of: [all, mine]), all)
        try fm.setAttributes([.posixPermissions: 0o555], ofItemAtPath: all.path)
        XCTAssertEqual(Mover.folder(of: [all, mine]), mine)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: all.path)
        _ = try app(in: "mine", says: "here")
        XCTAssertEqual(Mover.folder(of: [all, mine]), mine)
    }
}
