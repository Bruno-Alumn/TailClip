import AppKit
import XCTest
@testable import TailClip

/// The app between a clipboard of its own and a real node on 127.0.0.1, with another device
/// across from it. No file is received here: those go to this Mac's Downloads folder.
@MainActor
final class AppModelTests: XCTestCase {
    private var pb: NSPasteboard!
    private var watcher: PasteboardWatcher!
    private var app: AppModel!
    private var mac: Node!
    private var phone: Node!
    private var dir: URL!

    override func setUp() async throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-test-\(UUID().uuidString)")
        let key = GroupKey.generate()
        mac = Node(key: key, name: "Mac", dir: dir.appendingPathComponent("mac"))
        phone = Node(key: key, name: "Phone", dir: dir.appendingPathComponent("phone"))
        await mac.startLocal()
        await phone.startLocal()
        await phone.greet(mac.me.addr)
        await mac.greet(phone.me.addr)
        pb = NSPasteboard.withUniqueName()
        watcher = PasteboardWatcher(pb, idle: { 0 })
        app = AppModel(watcher: watcher, phase: .running)
        app.paused = false
        app.syncFiles = true
        app.connect(mac)
        watcher.start()
        copy("start")
        await until { self.phone.newest?.text == "start" }
    }

    override func tearDown() async throws {
        watcher.stop()
        mac.stop()
        phone.stop()
        pb.releaseGlobally()
        for setting in ["paused", "syncFiles"] { UserDefaults.standard.removeObject(forKey: setting) }
        try? FileManager.default.removeItem(at: dir)
    }

    private func until(_ timeout: TimeInterval = 5, _ done: () -> Bool) async {
        let end = Date().addingTimeInterval(timeout)
        while !done(), Date() < end { try? await Task.sleep(for: .milliseconds(5)) }
    }

    private func copy(_ text: String) {
        pb.clearContents()
        pb.setString(text, forType: .string)
    }

    private var onClipboard: String? { pb.string(forType: .string) }

    func testAClipThatArrivesDuringACopyDoesNotWipeIt() async {
        for i in 0..<20 {
            // From right after the copy until after it was read and sent.
            copy("mac \(i)")
            try? await Task.sleep(for: .milliseconds(i * 12))
            phone.share(kind: "text", text: "phone \(i)")
            await until { self.phone.newest == self.mac.newest && self.onClipboard == self.mac.newest?.text }
            XCTAssertEqual(phone.newest, mac.newest)
            XCTAssertEqual(onClipboard, mac.newest?.text, "the clipboard holds what every device calls the newest")
            XCTAssertTrue(mac.recent.contains { $0.text == "mac \(i)" }, "the copy at \(i * 12) ms was lost")
            try? await Task.sleep(for: .milliseconds(100))
        }
    }

    func testAnOlderClipIsCopiedAgainEverywhere() async throws {
        phone.share(kind: "text", text: "from the phone")
        await until { self.onClipboard == "from the phone" }
        copy("later")
        await until { self.phone.newest?.text == "later" && self.app.recent.count == 2 }
        XCTAssertEqual(app.recent.map(\.line), ["from the phone", "start"])
        app.copyAgain(app.recent[0].id)
        XCTAssertEqual(onClipboard, "from the phone")
        await until { self.phone.newest?.text == "from the phone" && self.app.recent.first?.line == "later" }
        XCTAssertEqual(phone.newest?.originName, "Mac")
        XCTAssertEqual(app.newest?.text, "from the phone")
        XCTAssertEqual(app.recent.map(\.line), ["later", "start"])
        // Our own write is no copy.
        let id = mac.newest?.id
        try await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(mac.newest?.id, id)
        app.clearRecent()
        await until { self.app.recent.isEmpty }
        XCTAssertEqual(app.newest?.text, "from the phone")
    }

    func testAnOlderFileIsCopiedAgainOrSaidToBeGone() async throws {
        let file = dir.appendingPathComponent("notes.txt")
        try Data("notes".utf8).write(to: file)
        pb.clearContents()
        pb.writeObjects([file as NSURL])
        await until { self.phone.newest?.name == "notes.txt" }
        copy("later")
        await until { self.phone.newest?.text == "later" && self.app.recent.first?.line == "notes.txt" }
        app.copyAgain(app.recent[0].id)
        await until { self.phone.newest?.name == "notes.txt" }
        XCTAssertEqual(phone.newest?.kind, "file")
        XCTAssertEqual((pb.readObjects(forClasses: [NSURL.self]) as? [URL])?.first?.standardizedFileURL.path, file.standardizedFileURL.path)
        XCTAssertNil(app.fetching)

        copy("last")
        await until { self.phone.newest?.text == "last" && self.app.recent.first?.line == "notes.txt" }
        try FileManager.default.removeItem(at: file)
        app.copyAgain(app.recent[0].id)
        await until { self.app.recentNote != nil }
        XCTAssertEqual(app.recentNote, "Couldn’t get “notes.txt”. None of your devices that are on has it any more.")
        XCTAssertEqual(onClipboard, "last")
        XCTAssertEqual(phone.newest?.text, "last")
        XCTAssertNil(app.fetching)
    }

    func testWhilePausedAnOlderClipStaysOnThisMac() async {
        copy("later")
        await until { self.phone.newest?.text == "later" && self.app.recent.count == 1 }
        app.paused = true
        app.copyAgain(app.recent[0].id)
        XCTAssertEqual(onClipboard, "start")
        try? await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(phone.newest?.text, "later")
        app.paused = false
        copy("start")
        await until { self.phone.newest?.text == "start" }
        XCTAssertEqual(phone.newest?.text, "start", "a real copy of it is sent once syncing is on")
    }
}
