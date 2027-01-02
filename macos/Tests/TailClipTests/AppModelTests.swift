import Carbon.HIToolbox
import AppKit
import Network
import SwiftUI
import XCTest
@testable import TailClip

/// The app between a clipboard of its own and a real node on 127.0.0.1, with another device
/// across from it. What it receives and saves goes to a folder of its own, not this Mac's Downloads
/// and settings.
@MainActor
final class AppModelTests: XCTestCase {
    private var pb: NSPasteboard!
    private var watcher: PasteboardWatcher!
    private var app: AppModel!
    private var mac: Node!
    private var phone: Node!
    private var dir: URL!
    private var folders: (downloads: URL, support: URL)!
    private var own: OwnSettings!
    private let service = Storage.service
    private var hub: HTTPServer?
    /// The app things are copied in.
    private var front: PasteboardWatcher.Source?

    override func setUp() async throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-test-\(UUID().uuidString)")
        folders = (Storage.downloads, Storage.support)
        Storage.service = "tailclip-test-\(UUID().uuidString)"
        Storage.downloads = dir.appendingPathComponent("downloads")
        Storage.support = dir.appendingPathComponent("support")
        let key = GroupKey.generate()
        mac = Node(key: key, name: "Mac", dir: dir.appendingPathComponent("mac"))
        phone = Node(key: key, name: "Phone", dir: dir.appendingPathComponent("phone"))
        await mac.startLocal()
        await phone.startLocal()
        await phone.greet(mac.me.addr)
        await mac.greet(phone.me.addr)
        pb = NSPasteboard.withUniqueName()
        watcher = PasteboardWatcher(pb, idle: { 0 }, inFront: { [unowned self] in front })
        own = OwnSettings(in: dir)
        app = AppModel(watcher: watcher, phase: .running)
        app.connect(mac)
        watcher.start()
        copy("start")
        await until { self.phone.newest?.text == "start" }
    }

    override func tearDown() async throws {
        app.hub?.stop()  // not unpaired: that would ask the Keychain
        hub?.stop()
        (Storage.downloads, Storage.support) = folders
        Storage.service = service
        watcher.stop()
        mac.stop()
        phone.stop()
        pb.releaseGlobally()
        own.giveBack()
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

    private static let picture = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 4, pixelsHigh: 4, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                                                  isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!.representation(using: .png, properties: [:])!

    /// Copied by the user, then a password that its manager takes off the clipboard again.
    private func copyThenAPassword(_ text: String) async {
        copy(text)
        await until { self.mac.newest?.text == text }
        pb.clearContents()
        pb.setString("secret", forType: .string)
        pb.setString("", forType: .init("org.nspasteboard.ConcealedType"))
        try? await Task.sleep(for: .milliseconds(300))
        pb.clearContents()
    }

    /// A 0.x hub with a picture that is copied `times` on a device that only knows the hub: the
    /// app hears of it each time it connects, which it does again after a second.
    private func startHub(times: Int, file: @escaping () -> HTTPServer.Response) async {
        let sha = Self.picture.sha256Hex, h = HTTPServer()
        var left = times
        h.handler = { r in
            if r.path.hasPrefix("/api/files/") { return file() }
            guard r.path.hasPrefix("/api/events") else { return .json(["ok": true]) }
            left -= 1
            guard left >= 0 else { return .init(status: 200, contentType: "text/event-stream") }
            let item = #"{"id":"1","kind":"image","filename":"photo.png","mime":"image/png","size":1,"sha256":"\#(sha)","device":"Old PC","platform":"windows"}"#
            return .init(status: 200, contentType: "text/event-stream", body: Data("event: clip\ndata: \(item)\n\n".utf8))
        }
        h.listen(on: "127.0.0.1", port: 0)
        await until { (h.port ?? 0) != 0 }
        hub = h
        app.startHub(base: "http://127.0.0.1:\(h.port!)", token: "aaaaaaaaaaaaaaaa")
    }

    /// Macs are called "Anna’s MacBook", and no header can hold that.
    func testTheHubHearsWhoSentAFile() async throws {
        let h = HTTPServer(), file = dir.appendingPathComponent("notes.txt")
        var asked: [HTTPServer.Request] = []
        h.handler = { r in DispatchQueue.main.sync { asked.append(r) }; return .json(["ok": true]) }
        h.listen(on: "127.0.0.1", port: 0)
        defer { h.stop() }
        await until { (h.port ?? 0) != 0 }
        try Data("notes".utf8).write(to: file)
        await HubBridge(base: "http://127.0.0.1:\(h.port!)", token: "aaaaaaaaaaaaaaaa", device: "Anna’s MacBook").sendFile(file, name: "notes.txt", mime: "text/plain", kind: "file")
        XCTAssertEqual(asked.map(\.path), ["/api/clip?device=Anna%E2%80%99s%20MacBook"])
        XCTAssertNil(asked.first?.headers["x-tailclip-device"])
    }

    func testTheHubsTokenGoesNowhereElse() async throws {
        let other = HTTPServer(), lock = NSLock()
        var there = 0, asked = 0
        other.handler = { _ in lock.withLock { there += 1 }; return .json(["ok": true]) }
        other.listen(on: "127.0.0.1", port: 0)
        defer { other.stop() }
        await until { (other.port ?? 0) != 0 }
        let elsewhere = "http://127.0.0.1:\(other.port!)/"
        let hub = try NWListener.local()
        hub.newConnectionHandler = { c in
            c.start(queue: .global())
            c.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { _, _, _, _ in
                lock.withLock { asked += 1 }
                c.send(content: Data("HTTP/1.1 302 Found\r\nLocation: \(elsewhere)\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".utf8), completion: .contentProcessed { _ in c.cancel() })
            }
        }
        hub.start(queue: .global())
        defer { hub.cancel() }
        await until { (hub.port?.rawValue ?? 0) != 0 }
        let bridge = HubBridge(base: "http://127.0.0.1:\(hub.port!.rawValue)", token: "aaaaaaaaaaaaaaaa", device: "Mac")
        await bridge.sendText("hi")
        // One that isn't used any more can still be asked, without harm.
        bridge.stop()
        await bridge.sendText("hi")
        XCTAssertEqual(lock.withLock { [asked, there] }, [2, 0])
        await HubBridge(base: "http://a b", token: "aaaaaaaaaaaaaaaa", device: "Mac").sendText("an address that isn't one is harmless")
    }

    func testFormattingGoesAlongBothWays() async {
        pb.clearContents()
        pb.setString("fett", forType: .string)
        pb.setString("<b>fett</b>", forType: .html)
        await until { self.phone.newest?.text == "fett" }
        XCTAssertEqual(phone.newest?.html, "<b>fett</b>")
        phone.share(kind: "text", text: "kursiv", html: "<i>kursiv</i>")
        await until { self.onClipboard == "kursiv" }
        XCTAssertEqual(pb.string(forType: .html), "<meta charset=\"utf-8\"><i>kursiv</i>")
        // From the list of recent clips, too.
        app.copyAgain(mac.recent[1].id)
        XCTAssertEqual(pb.string(forType: .html), "<meta charset=\"utf-8\"><b>fett</b>")
        await until { self.phone.newest?.text == "fett" }
        XCTAssertEqual(phone.newest?.html, "<b>fett</b>")
    }

    func testAPictureThatComesAfterANewerCopyStaysOffTheClipboard() async throws {
        let file = dir.appendingPathComponent("photo.png")
        try Self.picture.write(to: file)
        // Larger ones don't come with their clip.
        mac.fetchesFiles = false
        await mac.greet(phone.me.addr)
        let serve = phone.server.handler, served = expectation(description: "the picture was sent")
        phone.server.handler = { r in
            guard r.path.contains("/v1/blob/") else { return serve(r) }
            Thread.sleep(forTimeInterval: 1.5)
            served.fulfill()
            return serve(r)
        }
        phone.share(kind: "image", file: file, name: "photo.png", mime: "image/png")
        await until { self.mac.newest?.kind == "image" }
        try await Task.sleep(for: .milliseconds(200))
        await copyThenAPassword("my own copy")
        await fulfillment(of: [served], timeout: 5)
        try await Task.sleep(for: .milliseconds(500))
        XCTAssertNil(pb.data(forType: .png), "an older picture landed on the clipboard")
        XCTAssertEqual(phone.newest?.text, "my own copy")
    }

    func testAClipThatIsRemovedWhileItIsFetchedDoesNotComeBack() async throws {
        let file = dir.appendingPathComponent("private.txt")
        try Data("private".utf8).write(to: file)
        // Not along with its clip, nor by itself after that.
        mac.fetchesFiles = false
        app.syncFiles = false
        await mac.greet(phone.me.addr)
        phone.share(kind: "file", file: file, name: "private.txt", mime: "text/plain")
        await until { self.app.newest?.name == "private.txt" }
        copy("later")
        await until { self.phone.newest?.text == "later" && self.app.recent.first?.line == "private.txt" }
        app.syncFiles = true
        let serve = phone.server.handler, asked = expectation(description: "it was asked for")
        phone.server.handler = { r in
            guard r.path.contains("/v1/blob/") else { return serve(r) }
            asked.fulfill()
            Thread.sleep(forTimeInterval: 1)
            return serve(r)
        }
        let clip = app.recent[0], list = QuickList(app)
        var closed = false
        list.done = { closed = true }
        XCTAssertTrue(list.choose(1))
        await fulfillment(of: [asked], timeout: 5)
        XCTAssertEqual(app.fetching, clip.id)
        XCTAssertTrue(list.remove(clip))
        await until { self.app.fetching == nil }
        list.fetched(clip.id, nil)
        XCTAssertFalse(closed, "nothing was copied")
        list.fetched("another", nil)
        XCTAssertTrue(closed)
        try await Task.sleep(for: .milliseconds(1500))
        XCTAssertEqual(onClipboard, "later")
        XCTAssertEqual(phone.newest?.text, "later")
        XCTAssertNil(app.recentNote)
        XCTAssertEqual(app.recent.map(\.line), ["start"])
    }

    func testItConnectsWhileACopyIsReadUnlessTheAppIsTurnedOff() async throws {
        let other = try NWListener.local()
        var connections = 0
        other.newConnectionHandler = { _ in connections += 1 }
        other.start(queue: .main)
        defer { other.cancel() }
        await until { (other.port?.rawValue ?? 0) != 0 }
        mac.learn(PeerInfo(id: "x", name: "X", platform: "linux", addr: "127.0.0.1:\(other.port!.rawValue)"), seen: true)
        let chat = PasteboardWatcher.Source(id: "a.chat", name: "Chat")
        app.setSends(false, from: chat)
        defer { app.setSends(true, from: chat) }
        // What was sent last isn't sent again, so all that connects is this.
        front = chat
        copy("start")
        try await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(connections, 0)
        front = PasteboardWatcher.Source(id: "a.mail", name: "Mail")
        // Nor for a picture or file that won't be sent.
        app.syncFiles = false
        pb.clearContents()
        pb.setData(Self.picture, forType: .png)
        try await Task.sleep(for: .milliseconds(400))
        pb.clearContents()
        pb.writeObjects([dir as NSURL])
        try await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(connections, 0)
        app.syncFiles = true
        copy("start")
        await until { connections == 1 }
        XCTAssertEqual(connections, 1)
        app.paused = true
        copy("start")
        try await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(connections, 1)
    }

    func testASmallFileComesAlongOnlyWhileTheAppWouldFetchIt() {
        XCTAssertTrue(mac.fetchesFiles)
        app.paused = true
        XCTAssertFalse(mac.fetchesFiles)
        app.syncFiles = false
        app.paused = false
        XCTAssertFalse(mac.fetchesFiles)
        app.connect(phone)
        XCTAssertFalse(phone.fetchesFiles)
        app.syncFiles = true
        XCTAssertTrue(phone.fetchesFiles)
    }

    func testAPictureThatWasAFileCanBePastedAsOne() async throws {
        let file = dir.appendingPathComponent("logo.png")
        try Self.picture.write(to: file)
        phone.share(kind: "image", file: file, name: "logo.png", mime: "image/png")
        await until { self.pb.data(forType: .png) != nil }
        XCTAssertEqual(pb.data(forType: .png), Self.picture)
        XCTAssertEqual(filesOnClipboard.first?.path, Storage.downloadsDir.appendingPathComponent("logo.png").standardizedFileURL.path)

        // A screenshot was none, and some apps would take it for an attachment or a path.
        XCTAssertFalse(AppModel.wasAFile(URL(fileURLWithPath: "/tmp/\(AppModel.screenshotName())")))
        XCTAssertFalse(AppModel.wasAFile(URL(fileURLWithPath: "/tmp/Screenshot 2026-12-25 at 08.09.10 (2).png")))
        XCTAssertFalse(AppModel.wasAFile(Storage.blobDir.appendingPathComponent("abc")))
        XCTAssertTrue(AppModel.wasAFile(URL(fileURLWithPath: "/tmp/Screenshot_20261225-080910.png")))
    }

    func testNothingThatWasCopiedStaysOnDiskAfterLeaving() async throws {
        XCTAssertNotEqual(Storage.service, service, "this would delete this Mac's own key")
        let file = dir.appendingPathComponent("notes.txt")
        try Data("notes".utf8).write(to: file)
        phone.share(kind: "file", file: file, name: "notes.txt", mime: "text/plain")
        await until { !self.filesOnClipboard.isEmpty }
        pb.clearContents()
        pb.setData(Self.picture, forType: .png)
        await until { self.phone.newest?.kind == "image" }
        let kept = { try FileManager.default.contentsOfDirectory(atPath: Storage.blobDir.path) }
        XCTAssertFalse(try kept().isEmpty)

        app.leaveGroup()
        XCTAssertEqual(try kept(), [])
        XCTAssertNil(Storage.loadState(from: dir.appendingPathComponent("mac")).state?.newest)
        // What was saved for the user, and what they copied, is theirs.
        XCTAssertEqual(try Data(contentsOf: Storage.downloadsDir.appendingPathComponent("notes.txt")), Data("notes".utf8))
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
    }

    func testFilesOfOneNameAreKeptSideBySide() throws {
        let from = Storage.supportDir, dir = Storage.downloadsDir
        // Many at once, each of them twice; some of them moved.
        let saved = NSMutableArray(array: Array(repeating: NSNull(), count: 24)), lock = NSLock()
        DispatchQueue.concurrentPerform(iterations: 24) { i in
            let data = Data(repeating: UInt8(i / 2), count: 9), file = from.appendingPathComponent("from-\(i)")
            try? data.write(to: file)
            let to = try? Storage.save(file, name: "../screenshot.png", sha: data.sha256Hex, moving: i % 3 == 0)
            lock.withLock { if let to { saved[i] = to } }
        }
        for i in 0..<24 {
            XCTAssertEqual(try Data(contentsOf: XCTUnwrap(saved[i] as? URL)), Data(repeating: UInt8(i / 2), count: 9))
            XCTAssertEqual(FileManager.default.fileExists(atPath: from.appendingPathComponent("from-\(i)").path), i % 3 != 0)
        }
        let names = try FileManager.default.contentsOfDirectory(atPath: dir.path)
        XCTAssertTrue(names.allSatisfy { $0.hasPrefix("screenshot") }, "\(names)")

        // Once more, it is the same file. A link that leads nowhere isn't written through.
        let file = from.appendingPathComponent("from-1"), sha = Data(repeating: 0, count: 9).sha256Hex
        _ = try Storage.save(file, name: "screenshot.png", sha: sha)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: dir.path).count, names.count)
        try FileManager.default.createSymbolicLink(at: dir.appendingPathComponent("a"), withDestinationURL: from.appendingPathComponent("elsewhere"))
        XCTAssertEqual(try Storage.save(file, name: "a", sha: sha).lastPathComponent, "a (2)")
        XCTAssertThrowsError(try Storage.save(from.appendingPathComponent("gone"), name: "b", sha: sha, moving: true))
    }

    func testAFileDoesNotGoWithABundleThatIsNotSaved() throws {
        let from = Storage.supportDir, to = Storage.downloadsDir, same = Data("same".utf8)
        let a = from.appendingPathComponent("a"), b = from.appendingPathComponent("b"), alone = from.appendingPathComponent("alone")
        for u in [a, b] { try same.write(to: u) }
        let tops = try FileBundle.read(Data(contentsOf: XCTUnwrap(FileBundle.pack([a, b], into: from)).file)).map { [$0] }
        for _ in 0..<500 {
            for u in [a, alone] { try same.write(to: u) }
            DispatchQueue.concurrentPerform(iterations: 2) { i in
                if i == 0 {
                    var found = ["a", "b"].map { to.appendingPathComponent($0) }
                    XCTAssertFalse(FileBundle.moveAll([(a, 0), (from.appendingPathComponent("gone"), 1)], tops, to: to, &found))
                } else {
                    XCTAssertEqual((try? Storage.save(alone, name: "a", sha: same.sha256Hex, moving: true)).flatMap { try? Data(contentsOf: $0) }, same)
                }
            }
            try FileManager.default.removeItem(at: to.appendingPathComponent("a"))
        }
    }

    func testLeavingWithoutAKeyForgetsWhatIsKnownToo() throws {
        XCTAssertNotEqual(Storage.service, service, "this would delete this Mac's own key")
        // As when macOS didn't hand over the key: nothing runs, and the state is on the disk.
        let locked = AppModel(watcher: PasteboardWatcher(NSPasteboard.withUniqueName()), phase: .running)
        let clip = Clip(id: "c", origin: "z", originName: "Z", stamp: 5, kind: "text", text: "a secret", size: 8, sha256: "0", createdAt: "")
        Storage.saveState(Storage.Saved(id: "me", clock: 5, newest: clip, peers: [], pinned: [clip]), to: Storage.supportDir)
        locked.leaveGroup()
        XCTAssertNil(Node(key: .generate(), name: "Mac").newest, "the next group would get it")
    }

    func testAFileThatCannotBeSavedIsStillPasted() async throws {
        // As when macOS keeps TailClip out of Downloads.
        try Data().write(to: Storage.downloads)
        let file = dir.appendingPathComponent("notes.txt")
        try Data("notes".utf8).write(to: file)
        phone.share(kind: "file", file: file, name: "notes.txt", mime: "text/plain")
        await until { !self.filesOnClipboard.isEmpty }
        XCTAssertEqual(try filesOnClipboard.first.map { try Data(contentsOf: $0) }, Data("notes".utf8))
    }

    func testAHubsPictureThatComesAfterANewerCopyIsNotAnnounced() async throws {
        let served = expectation(description: "the picture was sent")
        await startHub(times: 1) {
            Thread.sleep(forTimeInterval: 1.5)
            served.fulfill()
            return .init(status: 200, contentType: "image/png", body: Self.picture)
        }
        try await Task.sleep(for: .milliseconds(500))
        await copyThenAPassword("my own copy")
        await fulfillment(of: [served], timeout: 5)
        try await Task.sleep(for: .milliseconds(500))
        XCTAssertNil(pb.data(forType: .png), "an older picture landed on the clipboard")
        XCTAssertEqual(phone.newest?.text, "my own copy")
    }

    func testAHubsPictureThatFailedIsFetchedWhenItIsCopiedAgain() async {
        var asked = 0
        await startHub(times: 2) {
            asked += 1
            return asked == 1 ? .notFound : .init(status: 200, contentType: "image/png", body: Self.picture)
        }
        await until { self.pb.data(forType: .png) != nil }
        XCTAssertEqual(pb.data(forType: .png), Self.picture)
        await until { self.phone.newest?.name == "photo.png" }
        XCTAssertEqual(phone.newest?.name, "photo.png")
    }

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

    /// A clip from the phone that was copied there at `stamp`, and gets here now.
    private func comes(_ text: String, _ stamp: UInt64) {
        mac.accept(Clip(id: UUID().uuidString, origin: phone.me.id, originName: "Phone", stamp: stamp, kind: "text", text: text, size: UInt64(text.utf8.count),
                        sha256: Data(text.utf8).sha256Hex, createdAt: ISO8601DateFormatter.now()), how: "received")
    }

    func testAnOlderClipDoesNotReplaceAFileThatTakesLongToRead() async throws {
        let before = mac.stampNow(), film = try sparse("film.mov", 1_900_000_000)
        pb.clearContents()
        pb.writeObjects([film as NSURL])
        await until { self.app.copiesUnderWay > 0 }
        app.readFirst = 0.05
        comes("older", before)
        await until { self.mac.newest?.text == "older" }
        XCTAssertGreaterThan(app.copiesUnderWay, 0, "or this shows nothing")
        await until(60) { self.app.copiesUnderWay == 0 }
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(mac.newest?.name, "film.mov")
        XCTAssertEqual(filesOnClipboard, [film.standardizedFileURL], "the file was copied after it")
    }

    private func copyAPassword(_ password: String = "secret") {
        pb.clearContents()
        pb.setString(password, forType: .string)
        pb.setString("", forType: .init("org.nspasteboard.ConcealedType"))
    }

    /// A stamp from before the last look at the clipboard: what is copied next is surely newer.
    private func earlier() async -> UInt64 {
        let stamp = mac.stampNow(), now = Date()
        await until { self.watcher.looked > now }
        return stamp
    }

    /// The Mac only looks at its clipboard several times a second, and hears of the password when
    /// the clip is there.
    func testAClipCopiedRightAfterAPasswordReplacesIt() async throws {
        for i in 1...5 {
            _ = await earlier()
            copyAPassword("secret \(i)")
            phone.share(kind: "text", text: "newer \(i)")
            await until(2) { self.onClipboard == "newer \(i)" }
            XCTAssertEqual(onClipboard, "newer \(i)")
        }
    }

    /// A 0.x hub that says what it is told to, to an app that listens.
    private func startHub() async -> (_ text: String, _ device: String) -> Void {
        let h = HTTPServer()
        var asked = false, items: [String] = []
        h.handler = { r in
            guard r.path.hasPrefix("/api/events") else { return .json(["ok": true]) }
            // Each answer ends, and the app asks again.
            return DispatchQueue.main.sync {
                asked = true
                defer { items = [] }
                return .init(status: 200, contentType: "text/event-stream", body: Data(items.joined().utf8))
            }
        }
        h.listen(on: "127.0.0.1", port: 0)
        await until { (h.port ?? 0) != 0 }
        hub = h
        app.startHub(base: "http://127.0.0.1:\(h.port!)", token: "aaaaaaaaaaaaaaaa")
        await until { asked }
        return { text, device in
            items.append("event: clip\ndata: " + #"{"id":"\#(UUID().uuidString)","kind":"text","text":"\#(text)","size":1,"sha256":"\#(Data(text.utf8).sha256Hex)","device":"\#(device)","platform":"windows"}"# + "\n\n")
        }
    }

    /// Neither is sent: images are turned off, and the file is empty.
    func testAClipCopiedRightAfterSomethingThatIsNotSentReplacesIt() async throws {
        let empty = dir.appendingPathComponent("empty.txt")
        try Data().write(to: empty)
        for i in 1...4 {
            app.syncFiles = i % 2 == 0
            _ = await earlier()
            pb.clearContents()
            if i % 2 == 0 { pb.writeObjects([empty as NSURL]) } else { pb.setData(Self.picture, forType: .png) }
            phone.share(kind: "text", text: "newer \(i)")
            await until(2) { self.onClipboard == "newer \(i)" }
            XCTAssertEqual(onClipboard, "newer \(i)")
        }
    }

    private func fromHub(_ data: Data, _ kind: String, _ device: String) -> HubBridge.Item {
        .init(id: "\(data.count)", kind: kind, text: kind == "text" ? String(decoding: data, as: UTF8.self) : nil, filename: "photo \(data.count).png", mime: "image/png",
              size: UInt64(data.count), sha256: data.sha256Hex, device: device, platform: "windows")
    }

    /// A hub names the computer that passed a clip on to it, not the one it was copied on.
    func testAHubsCopyThatAnotherComputerPassedOnReplacesNothing() async throws {
        await startHub(times: 0) { .notFound }
        mac.learn(PeerInfo(id: "laptop", name: "Laptop", platform: "linux", addr: "127.0.0.1:9"), seen: true)
        phone.share(kind: "text", text: "older")
        await until { self.onClipboard == "older" }
        copyAPassword()
        try await Task.sleep(for: .milliseconds(400))
        app.hub?.onItem(fromHub(Data("older".utf8), "text", "Laptop"))
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(onClipboard, "secret")
        copy("copied here")
        await until { self.phone.newest?.text == "copied here" }
        app.hub?.onItem(fromHub(Data("older".utf8), "text", "Laptop"))
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(onClipboard, "copied here")
    }

    /// Both wait for a password to be read, and either can be the first to go on.
    func testOfTwoPicturesFromAHubTheLaterOneIsOnTheClipboard() async throws {
        // The size tells them apart.
        func picture(_ n: Int) -> Data { Self.picture + Data(count: n) }
        await startHub(times: 0) { .notFound }
        hub?.handler = { r in
            guard r.path.hasPrefix("/api/files/") else { return .json(["ok": true]) }
            return .init(status: 200, contentType: "image/png", body: Self.picture + Data(count: Int(r.path.split(separator: "/").last ?? "")! - Self.picture.count))
        }
        for i in 1...12 {
            _ = await earlier()
            copyAPassword("secret \(i)")
            app.hub?.onItem(fromHub(picture(i), "image", "Old PC"))
            try await Task.sleep(for: .milliseconds(5 + i % 4 * 5))
            let later = picture(100 + i)
            app.hub?.onItem(fromHub(later, "image", "Old PC"))
            await until(2) { self.pb.data(forType: .png) == later && self.mac.newest?.sha256 == later.sha256Hex }
            XCTAssertEqual(pb.data(forType: .png), later, "\(i)")
            XCTAssertEqual(mac.newest?.sha256, later.sha256Hex, "\(i)")
        }
    }

    /// The hub's copy of another app's clip comes a moment later, and that one was dealt with.
    func testTheHubsCopyOfAPeersClipDoesNotReplaceAPassword() async throws {
        let says = await startHub(), before = await earlier()
        copyAPassword()
        comes("older", before)
        await until { self.mac.newest?.text == "older" }
        says("older", "Phone")
        says("the end", "Phone")
        await until { self.onClipboard == "the end" }
        XCTAssertEqual(onClipboard, "the end", "the app hears the hub")
        // The same without anything after it.
        let again = await earlier()
        copyAPassword()
        comes("older still", again)
        await until { self.mac.newest?.text == "older still" }
        says("older still", "Phone")
        try await Task.sleep(for: .milliseconds(2500))
        XCTAssertEqual(onClipboard, "secret")
    }

    func testAPasswordStaysUnlessTheClipIsNewer() async throws {
        let before = await earlier()
        copyAPassword()
        comes("older", before)
        try await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(onClipboard, "secret")
        XCTAssertEqual(mac.newest?.text, "older", "it is in the list")
        phone.share(kind: "text", text: "newer")
        await until { self.onClipboard == "newer" }
        XCTAssertEqual(onClipboard, "newer")

        // Something only its own app knows.
        let earlier = await earlier(), layers = NSPasteboard.PasteboardType("test.layers")
        pb.clearContents()
        pb.setString("two layers", forType: layers)
        comes("older than the layers", earlier)
        try await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(pb.string(forType: layers), "two layers")
        XCTAssertEqual(mac.newest?.text, "older than the layers")

        // Emptied right away: that is no copy, and the clip goes there.
        let then = await self.earlier()
        copy("gone")
        pb.clearContents()
        comes("instead of nothing", then)
        await until { self.onClipboard == "instead of nothing" }
        XCTAssertEqual(onClipboard, "instead of nothing")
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

    func testAnOlderClipIsChosenWithTheKeyboard() async {
        for t in ["one", "two"] {
            copy(t)
            await until { self.phone.newest?.text == t && self.app.newest?.text == t }
        }
        let list = QuickList(app)
        var closed = 0
        list.done = { closed += 1 }
        XCTAssertEqual(list.clips.map(\.line), ["two", "one", "start"])
        for key in [kVK_UpArrow, kVK_DownArrow, kVK_DownArrow, kVK_DownArrow, kVK_UpArrow] { XCTAssertTrue(list.press(key)) }
        XCTAssertEqual(list.selected, 1, "it stops at both ends")
        XCTAssertFalse(list.press(kVK_ANSI_A))
        XCTAssertEqual(closed, 0)
        XCTAssertTrue(list.press(kVK_Return))
        XCTAssertEqual(onClipboard, "one")
        XCTAssertEqual(closed, 1)
        await until { self.phone.newest?.text == "one" }
        XCTAssertEqual(phone.newest?.text, "one")
        XCTAssertFalse(list.choose(3), "there is no fourth")
    }

    func testTheChosenClipIsPastedOnlyWhileThePanelIsOpen() async {
        copy("one")
        await until { self.app.newest?.text == "one" }
        let before = Shortcut.Paste.allowed, press = Shortcut.Paste.press
        defer { (Shortcut.Paste.allowed, Shortcut.Paste.press) = (before, press) }
        var pasted: [String?] = []
        Shortcut.Paste.allowed = { true }
        Shortcut.Paste.press = { pasted.append(self.onClipboard) }
        func choose(pastes: Bool, open: Bool = true) async {
            let list = QuickList(app)
            (list.pastes, list.isOpen) = (pastes, open)
            XCTAssertTrue(list.choose(list.clips.count - 1))
            try? await Task.sleep(for: .milliseconds(120))
        }
        await choose(pastes: false)
        await choose(pastes: true, open: false)
        XCTAssertEqual(pasted, [])
        await choose(pastes: true)
        XCTAssertEqual(pasted, ["start"])
        Shortcut.Paste.allowed = { false }
        await choose(pastes: true)
        XCTAssertEqual(pasted, ["start"], "macOS doesn't allow it")
        XCTAssertNotNil(Shortcut.Paste.keyCode(for: "v"))
        XCTAssertNil(Shortcut.Paste.keyCode(for: "vv"))
    }

    func testTheShortcutIsThereAfterARestartAlsoIfAnotherAppHasIt() {
        XCTAssertEqual(app.shortcut, .off)
        app.shortcut = .controlOption
        XCTAssertFalse(app.shortcutTaken)
        own.areTaken = true
        app.shortcut = .controlCommand
        XCTAssertTrue(app.shortcutTaken)
        XCTAssertEqual(own.asked, [.controlOption, .controlCommand])
        let next = AppModel(watcher: PasteboardWatcher(NSPasteboard.withUniqueName()), phase: .running)
        XCTAssertEqual(next.shortcut, .controlCommand)
        XCTAssertEqual(own.asked.count, 2, "only the app takes them when it starts")
    }

    func testWhatIsCopiedInAnAppThatWasTurnedOffStaysHere() async {
        let chat = PasteboardWatcher.Source(id: "test.chat", name: "Chat"), mail = PasteboardWatcher.Source(id: "test.mail", name: "Mail")
        front = chat
        copy("from the chat")
        await until { self.app.newest?.text == "from the chat" }
        XCTAssertEqual(app.apps, [chat])
        app.setSends(false, from: chat)
        copy("a secret")
        await until { self.app.notSent != nil }
        XCTAssertEqual(app.notSent?.hasSuffix("sending from Chat."), true)
        XCTAssertEqual(app.newest?.text, "from the chat")
        // Sent again by the other device, a clip doesn't count as still being here.
        phone.share(kind: "text", text: "from the chat")
        await until { self.onClipboard == "from the chat" }
        XCTAssertEqual(onClipboard, "from the chat")

        // Copied, and off to another app before TailClip looked.
        front = mail
        app.setSends(false, from: chat)
        copy("one more secret")
        watcher.left(chat)
        await until { self.app.notSent != nil }
        XCTAssertNotNil(app.notSent)
        XCTAssertEqual(app.newest?.text, "from the chat")

        copy("from the mail")
        await until { self.app.newest?.text == "from the mail" }
        XCTAssertEqual(app.newest?.text, "from the mail")
        XCTAssertEqual(app.apps, [chat, mail])
        // The copy itself says that it comes from the chat.
        pb.clearContents()
        pb.setString("another secret", forType: .string)
        pb.setString("test.chat", forType: .init("org.nspasteboard.source"))
        await until { self.app.notSent != nil }
        XCTAssertEqual(app.newest?.text, "from the mail")
        app.setSends(true, from: chat)
        XCTAssertEqual(app.apps, [chat, mail])
        front = chat
        copy("no secret")
        await until { self.app.newest?.text == "no secret" }
        XCTAssertEqual(app.newest?.text, "no secret")
    }

    func testTellsWhyACopyWasNotSent() async throws {
        copy(String(repeating: "x", count: maxText + 1))
        await until { self.app.notSent != nil }
        XCTAssertEqual(app.notSent?.hasSuffix("a text can have up to 8 MB."), true)
        copy("short")
        await until { self.app.newest?.text == "short" }
        XCTAssertNil(app.notSent)

        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        // Files with nothing in them, which take no space.
        func file(_ name: String, _ size: UInt64) throws -> URL {
            let url = dir.appendingPathComponent(name)
            FileManager.default.createFile(atPath: url.path, contents: nil)
            try FileHandle(forWritingTo: url).truncate(atOffset: size)
            return url
        }
        let small = try file("small.bin", 10), large = try file("large.bin", maxUnasked)
        XCTAssertEqual(AppModel.whyNot(try file("empty.txt", 0)), "“empty.txt” wasn’t sent: it’s empty.")
        XCTAssertEqual(AppModel.whyNot(try file("film.mov", maxFile + 1)), "“film.mov” wasn’t sent: a file can have up to 2 GB.")
        XCTAssertEqual(AppModel.whyNot(dir.appendingPathComponent("gone")), "“gone” wasn’t sent: TailClip can’t read it.")
        XCTAssertTrue(FileBundle.isTooMuch([small, large]))
        XCTAssertFalse(FileBundle.isTooMuch([small]))
        pb.clearContents()
        pb.writeObjects([large as NSURL, small as NSURL])
        // All of the large one is read first, which takes a busy Mac a while.
        await until(60) { self.app.notSent != nil }
        XCTAssertEqual(app.notSent?.hasPrefix("Only “large.bin” was sent"), true)
    }

    func testAnOlderClipIsFoundByTypingAndCopiedPlain() async {
        for t in ["the budget", "two", "three"] {
            phone.share(kind: "text", text: t, html: "<b>\(t)</b>")
            await until { self.onClipboard == t }
        }
        let list = QuickList(app)
        var closed = 0
        list.done = { closed += 1 }
        list.search = "t"
        XCTAssertTrue(list.press(kVK_DownArrow))
        list.search = "BUDG"
        XCTAssertEqual(list.clips.map(\.line), ["the budget"])
        XCTAssertEqual(list.selected, 0, "a new search starts at its first clip")
        XCTAssertTrue(list.press(kVK_Return, shift: true))
        XCTAssertEqual(onClipboard, "the budget")
        XCTAssertNil(pb.string(forType: .html))
        XCTAssertEqual(closed, 1)
        await until { self.phone.newest?.text == "the budget" }
        XCTAssertNil(phone.newest?.html)

        list.search = "no such thing"
        XCTAssertTrue(list.clips.isEmpty)
        XCTAssertTrue(list.press(kVK_Return))
        XCTAssertTrue(list.press(kVK_Escape))
        XCTAssertEqual(list.search, "")
        XCTAssertEqual(closed, 1, "Escape clears the search first")
        XCTAssertTrue(list.press(kVK_Escape))
        XCTAssertEqual(closed, 2)
    }

    func testAnOlderFileIsCopiedAgainOrSaidToBeGone() async throws {
        let file = dir.appendingPathComponent("notes.txt")
        try Data("notes".utf8).write(to: file)
        // It would get the file along with the clip, and still have it later.
        phone.fetchesFiles = false
        await phone.greet(mac.me.addr)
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

    /// The list is longer than what TailClip keeps copies of.
    func testAFileIsCopiedAgainAfterManyOthersFromWhereItIs() async throws {
        let mine = dir.appendingPathComponent("mine.txt"), theirs = dir.appendingPathComponent("theirs.txt")
        try Data("mine".utf8).write(to: mine)
        try Data("theirs".utf8).write(to: theirs)
        pb.clearContents()
        pb.writeObjects([mine as NSURL])
        await until { self.phone.newest?.name == "mine.txt" }
        phone.share(kind: "file", file: theirs, name: "theirs.txt", mime: "text/plain")
        await until { self.filesOnClipboard.first?.lastPathComponent == "theirs.txt" }
        let saved = try XCTUnwrap(filesOnClipboard.first)
        XCTAssertTrue(saved.path.hasPrefix(Storage.downloadsDir.standardizedFileURL.path))
        for i in 0..<Storage.keepBlobs {
            let other = dir.appendingPathComponent("other \(i)")
            try Data("other \(i)".utf8).write(to: other)
            mac.share(kind: "file", file: other, name: "other \(i)", mime: "text/plain")
        }
        phone.server.stop()
        for (name, file) in [("mine.txt", mine.standardizedFileURL), ("theirs.txt", saved)] {
            let old = try XCTUnwrap(app.recent.first { $0.line == name })
            // As soon as as many others have come from other devices.
            try? FileManager.default.removeItem(at: dir.appendingPathComponent("mac/blobs/\(old.sha)"))
            XCTAssertNil(mac.heldFile(old.sha))
            app.copyAgain(old.id)
            await until { self.mac.newest?.name == name || self.app.recentNote != nil }
            XCTAssertNil(app.recentNote)
            XCTAssertEqual(filesOnClipboard, [file])
            XCTAssertEqual(mac.heldFile(old.sha)?.standardizedFileURL, file, "the others can get it")
        }
    }

    private func picture(_ color: NSColor, at file: URL) throws {
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 300, pixelsHigh: 200, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                                   isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        color.setFill()
        NSRect(x: 0, y: 0, width: 300, height: 200).fill()
        NSGraphicsContext.restoreGraphicsState()
        try rep.representation(using: .png, properties: [:])!.write(to: file)
    }

    /// How much of an image is red, green or blue, by its number.
    private func share(of color: Int, in image: CGImage) -> Double {
        let (w, h) = (image.width, image.height)
        var all = [UInt8](repeating: 0, count: w * h * 4)
        CGContext(data: &all, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
        let n = stride(from: 0, to: all.count, by: 4).count { i in (0..<3).allSatisfy { $0 == color ? all[i + $0] > 180 : all[i + $0] < 90 } }
        return Double(n) / Double(w * h)
    }

    func testAPictureInTheListShowsWhatItLooksLike() async throws {
        let (mine, theirs, edited) = (dir.appendingPathComponent("mine.png"), dir.appendingPathComponent("theirs.png"), dir.appendingPathComponent("edited.png"))
        for (file, color) in [(mine, NSColor(red: 1, green: 0, blue: 0, alpha: 1)), (edited, .yellow)] {
            try picture(color, at: file)
            pb.clearContents()
            pb.writeObjects([file as NSURL])
            await until { self.phone.newest?.name == file.lastPathComponent }
        }
        try picture(NSColor(red: 0, green: 1, blue: 0, alpha: 1), at: theirs)
        phone.share(kind: "image", file: theirs, name: "theirs.png", mime: "image/png")
        await until { self.app.newestFile != nil && self.app.newest?.name == "theirs.png" }
        copy("later")
        await until { self.app.newest?.text == "later" && self.app.recent.count == 4 }
        func row(_ name: String) throws -> AppModel.Recent { try XCTUnwrap(app.recent.first { $0.line == name }) }
        // Saved under the same name: that isn't what was copied.
        try picture(.blue, at: edited)
        XCTAssertTrue(app.pictures.isEmpty, "none is made before someone looks")

        // The list makes them itself.
        let host = NSHostingView(rootView: MenuView().environment(app).frame(width: 320))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 320, height: 500), styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        await until { self.app.pictures.count == 2 }
        for (name, color) in [("mine.png", 0), ("theirs.png", 1)] {
            let small = try XCTUnwrap(app.pictures[try row(name).sha], name)
            XCTAssertEqual([small.width, small.height], [112, 75])
            XCTAssertGreaterThan(share(of: color, in: small), 0.99, name)
            XCTAssertFalse(app.canShow(try row(name)), "it is made once")
        }
        await app.makePicture(of: try row("edited.png"))
        XCTAssertNil(app.pictures[try row("edited.png").sha])
        // And each is in its row.
        let one = 28.0 * 28 / (host.bounds.width * host.bounds.height)
        var drawn = [0.0, 0]
        await until(2) {
            guard let all = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { return true }
            host.cacheDisplay(in: host.bounds, to: all)
            drawn = (0...1).map { self.share(of: $0, in: all.cgImage!) / one }
            return drawn.allSatisfy { $0 > 0.75 }
        }
        XCTAssertTrue(drawn.allSatisfy { (0.75...1.25).contains($0) }, "\(drawn)")

        // A clip that is taken off the list leaves nothing to see.
        let gone = try row("mine.png")
        app.removeRecent(gone)
        await until { self.app.pictures[gone.sha] == nil }
        XCTAssertEqual(app.pictures.count, 1)
        // Nor one that is taken off while its picture is made.
        window.contentView = nil
        let late = dir.appendingPathComponent("late.png")
        try picture(.orange, at: late)
        pb.clearContents()
        pb.writeObjects([late as NSURL])
        await until { self.phone.newest?.name == "late.png" }
        copy("later still")
        await until { self.app.newest?.text == "later still" }
        let taken = try row("late.png")
        XCTAssertTrue(app.canShow(taken))
        let making = Task { await app.makePicture(of: taken) }
        await Task.yield()
        app.removeRecent(taken)
        await making.value
        XCTAssertNil(app.pictures[taken.sha])
    }

    func testAFilesNameHasItsAccentsTheWayOthersLookForThem() async throws {
        let file = dir.appendingPathComponent("U\u{308}bersicht.txt")
        try Data("notes".utf8).write(to: file)
        pb.clearContents()
        pb.writeObjects([file as NSURL])
        await until { self.phone.newest?.kind == "file" }
        // To Swift, both ways to write it are the same.
        XCTAssertEqual(phone.newest?.name.map { Array($0.utf8) }, Array("\u{DC}bersicht.txt".utf8))
    }

    private var filesOnClipboard: [URL] { ((pb.readObjects(forClasses: [NSURL.self]) as? [URL]) ?? []).map(\.standardizedFileURL) }

    func testSeveralFilesAndFoldersGoTogether() async throws {
        let files = FileManager.default, from = dir.appendingPathComponent("from").standardizedFileURL
        try files.createDirectory(at: from.appendingPathComponent("Photos"), withIntermediateDirectories: true)
        let (a, photos) = (from.appendingPathComponent("a.txt"), from.appendingPathComponent("Photos", isDirectory: true))
        try Data("a".utf8).write(to: a)
        try Data("b".utf8).write(to: photos.appendingPathComponent("b.txt"))
        pb.clearContents()
        pb.writeObjects([a as NSURL, photos as NSURL])
        await until { self.phone.newest?.items == 2 }
        let sent = try XCTUnwrap(phone.newest)
        XCTAssertEqual([sent.name, sent.title, sent.kind], ["a.txt and 1 more.zip", "a.txt and 1 more", "file"])
        XCTAssertEqual(app.newestFiles.map(\.standardizedFileURL.path), [a.path, photos.path])

        // Copied again, it's the files themselves that are pasted, as long as they are the same.
        copy("later")
        await until { self.phone.newest?.text == "later" && self.app.recent.first?.line == "a.txt and 1 more" }
        app.copyAgain(app.recent[0].id)
        await until { self.phone.newest?.items == 2 }
        XCTAssertEqual(filesOnClipboard.map(\.path), [a.path, photos.path])

        // The other way: they arrive in Downloads, and all of them can be pasted.
        try Data("changed".utf8).write(to: a)
        let packed = try XCTUnwrap(FileBundle.pack([a, photos], into: dir))
        phone.share(kind: "file", file: packed.file, name: packed.name, mime: "application/zip", contents: packed.contents, items: packed.items)
        await until { self.filesOnClipboard.first?.path.hasPrefix(Storage.downloadsDir.standardizedFileURL.path) == true }
        XCTAssertEqual(filesOnClipboard.map(\.lastPathComponent), ["a.txt", "Photos"])
        XCTAssertEqual(try String(contentsOf: XCTUnwrap(filesOnClipboard.first), encoding: .utf8), "changed")
        XCTAssertEqual(try String(contentsOf: XCTUnwrap(filesOnClipboard.last).appendingPathComponent("b.txt"), encoding: .utf8), "b")
        // Our own write is no copy.
        let id = mac.newest?.id
        try await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(mac.newest?.id, id)
    }

    func testACopyThatTookLongToPackDoesNotReplaceANewerOne() async throws {
        let first = mac.stampNow()
        try await Task.sleep(for: .milliseconds(5))
        phone.share(kind: "text", text: "newer")
        await until { self.mac.newest?.text == "newer" }
        XCTAssertNil(mac.share(kind: "text", text: "older", copied: first))
        await until { self.app.recent.first?.line == "older" }
        XCTAssertEqual(app.recent.first?.line, "older", "not lost")
        XCTAssertEqual([mac.newest?.text, phone.newest?.text], ["newer", "newer"])
        XCTAssertEqual(mac.share(kind: "text", text: "newest", copied: mac.stampNow())?.text, "newest")
        await until { self.phone.newest?.text == "newest" }
        XCTAssertEqual(phone.newest?.text, "newest")
    }

    func testAFileThatWasCutOffByARestartStillArrives() async throws {
        let file = dir.appendingPathComponent("notes.txt")
        try Data("notes".utf8).write(to: file)
        mac.onReceived = { _ in }  // The app ends before it can do anything about it.
        mac.fetchesFiles = false
        await mac.greet(phone.me.addr)
        phone.share(kind: "file", file: file, name: "notes.txt", mime: "text/plain")
        await until { self.mac.newest?.name == "notes.txt" }
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertNil(mac.heldFile(phone.newest!.sha256))
        app.connect(mac)
        app.findNewestFile(mac)
        await until { self.filesOnClipboard.first?.lastPathComponent == "notes.txt" }
        XCTAssertEqual(filesOnClipboard.map(\.path), [Storage.downloadsDir.appendingPathComponent("notes.txt").standardizedFileURL.path])
        // Once it was here, a restart leaves the clipboard alone.
        copy("later")
        await until { self.phone.newest?.text == "later" }
        phone.share(kind: "file", file: file, name: "notes.txt", mime: "text/plain")
        await until { self.filesOnClipboard.first?.lastPathComponent == "notes.txt" }
        pb.clearContents()
        pb.setString("secret", forType: .string)
        pb.setString("", forType: .init("org.nspasteboard.ConcealedType"))
        app.findNewestFile(mac)
        try await Task.sleep(for: .milliseconds(500))
        XCTAssertEqual(onClipboard, "secret")
    }

    func testALargeFileWaitsUntilItIsAskedFor() async throws {
        let file = dir.appendingPathComponent("film.mov")
        try Data("film".utf8).write(to: file)
        let big = try FileHandle(forWritingTo: file)
        try big.truncate(atOffset: maxUnasked + 1)
        try big.close()
        // Copied here, it is announced.
        pb.clearContents()
        pb.writeObjects([file as NSURL])
        await until(20) { self.phone.newest?.name == "film.mov" }
        let sha = try XCTUnwrap(phone.newest?.sha256)
        XCTAssertEqual(phone.newest?.size, maxUnasked + 1)
        XCTAssertFalse(app.canDownload, "it is here already")
        copy("later")
        await until { self.phone.newest?.text == "later" }

        // From another device, it isn't fetched until someone asks.
        let other = dir.appendingPathComponent("other.mov")
        try FileManager.default.copyItem(at: file, to: other)
        let end = try FileHandle(forWritingTo: other)
        try end.seekToEnd()
        try end.write(contentsOf: Data("!".utf8))
        try end.close()
        phone.share(kind: "file", file: other, name: "other.mov", mime: "video/quicktime")
        await until(20) { self.app.newest?.name == "other.mov" }
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertFalse(mac.isFetching)
        XCTAssertEqual(onClipboard, "later")
        XCTAssertTrue(app.canDownload)
        app.download()
        XCTAssertFalse(app.canDownload, "once is enough")
        await until(30) { self.filesOnClipboard.first?.lastPathComponent == "other.mov" }
        let there = Storage.downloadsDir.appendingPathComponent("other.mov")
        XCTAssertEqual(filesOnClipboard.first?.path, there.standardizedFileURL.path)
        let got = try XCTUnwrap(phone.newest)
        XCTAssertNotEqual(got.sha256, sha)
        XCTAssertEqual(mac.heldFile(got.sha256)?.path, there.path, "it is there once, and can be fetched from there")
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent("mac/blobs/\(got.sha256)").path))
        XCTAssertNil(app.askedFor)
    }

    func testTellsWhyAnImageOrFileIsNotHere() async {
        func comes(_ id: String, size: UInt64 = 5, stamp: UInt64) async {
            mac.accept(Clip(id: id, origin: "z", originName: "Z", stamp: mac.stampNow() + stamp, kind: "file", text: nil, name: id, mime: "x/y", size: size, sha256: String(repeating: id, count: 64), createdAt: ISO8601DateFormatter.now()), how: "received")
            await until { self.app.newest?.id == id }
        }
        XCTAssertNil(app.whyNotHere, "a text is always here")
        await comes("a", stamp: 1)
        await until { self.app.whyNotHere == "Waiting for the device that has it" }
        XCTAssertEqual(app.whyNotHere, "Waiting for the device that has it")

        // Return on it says so, instead of doing nothing.
        let list = QuickList(app)
        var closed = false
        list.done = { closed = true }
        XCTAssertNil(list.note, "nobody has asked yet")
        XCTAssertTrue(list.press(kVK_Return))
        XCTAssertEqual(list.note, "Waiting for the device that has it")
        XCTAssertFalse(closed)

        app.syncFiles = false
        await comes("b", stamp: 2)
        await until { self.app.whyNotHere == "Images and files are turned off in Settings" }
        XCTAssertEqual(app.whyNotHere, "Images and files are turned off in Settings")
        XCTAssertNil(list.note, "that was about the one before")
        app.paused = true
        XCTAssertEqual(app.whyNotHere, "Syncing is paused")
        (app.paused, app.syncFiles) = (false, true)
        XCTAssertEqual(app.whyNotHere, "Not on this Mac")
        await comes("c", size: maxUnasked + 1, stamp: 3)
        XCTAssertNil(app.whyNotHere, "there is a button for it")
    }

    func testASizeThatCantBeIsHarmless() async {
        mac.accept(Clip(id: "c", origin: "z", originName: "Z", stamp: mac.stampNow() + 1, kind: "file", text: nil, name: "f", mime: "x/y", size: .max, sha256: String(repeating: "0", count: 64), createdAt: ""), how: "received")
        await until { self.app.canDownload }
        app.download()
        XCTAssertFalse(app.canDownload)
    }

    func testAHubsBundleIsUnpacked() async throws {
        let zip = try Data(contentsOf: URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../../../docs/design/bundle.zip").standardizedFileURL)
        let sha = zip.sha256Hex, h = HTTPServer()
        var told = false
        h.handler = { r in
            if r.path.hasPrefix("/api/files/") { return .init(status: 200, contentType: "application/zip", body: zip) }
            guard r.path.hasPrefix("/api/events"), !told else { return .json(["ok": true]) }
            told = true
            let item = #"{"id":"1","kind":"file","filename":"a.txt and 2 more.zip","mime":"application/zip","size":1,"sha256":"\#(sha)","device":"Old PC","platform":"windows"}"#
            return .init(status: 200, contentType: "text/event-stream", body: Data("event: clip\ndata: \(item)\n\n".utf8))
        }
        h.listen(on: "127.0.0.1", port: 0)
        await until { (h.port ?? 0) != 0 }
        hub = h
        app.startHub(base: "http://127.0.0.1:\(h.port!)", token: "aaaaaaaaaaaaaaaa")
        await until { self.phone.newest?.items == 3 }
        XCTAssertEqual(phone.newest?.items, 3, "the group gets it as several too")
        XCTAssertEqual(phone.newest?.sha256, sha)
        XCTAssertEqual(filesOnClipboard.map(\.lastPathComponent), ["a.txt", "Trip", "a (2).txt"])
        XCTAssertNotNil(mac.heldFile(sha))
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

    private func sparse(_ name: String, _ size: UInt64) throws -> URL {
        let file = dir.appendingPathComponent(name)
        try Data(name.utf8).write(to: file)
        let h = try FileHandle(forWritingTo: file)
        try h.truncate(atOffset: size)
        try h.close()
        return file
    }

    private func give(_ id: String, _ text: String) {
        mac.acceptGiven(Clip(id: id, origin: phone.me.id, originName: "Phone", stamp: 1, kind: "text", text: text, size: UInt64(text.utf8.count), sha256: Data(text.utf8).sha256Hex, createdAt: ISO8601DateFormatter.now()))
    }

    func testALargeFileAfterAPictureWaitsToBeAskedFor() async throws {
        let picture = dir.appendingPathComponent("photo.png")
        try Self.picture.write(to: picture)
        phone.share(kind: "image", file: picture, name: "photo.png", mime: "image/png")
        await until { self.pb.data(forType: .png) != nil }
        phone.share(kind: "file", file: try sparse("film.mov", maxUnasked + 5), name: "film.mov", mime: "video/quicktime")
        await until(20) { self.app.newest?.name == "film.mov" }
        try await Task.sleep(for: .seconds(1))
        XCTAssertTrue(app.canDownload)
        XCTAssertNil(mac.heldFile(mac.newest!.sha256))
        XCTAssertNotNil(pb.data(forType: .png), "the picture is still on the clipboard")
    }

    func testATextDoesNotWaitForAFileThatIsStillReadAndAGivenOneDoesNotKeepItFromTheOthers() async throws {
        pb.clearContents()
        pb.writeObjects([try sparse("film.mov", 1_900_000_000) as NSURL])
        await until { self.app.copiesUnderWay > 0 }
        copy("quick")
        await until(1) { self.phone.newest?.text == "quick" }
        XCTAssertEqual(phone.newest?.text, "quick")
        XCTAssertGreaterThan(app.copiesUnderWay, 0, "or this shows nothing")
        await until(60) { self.app.copiesUnderWay == 0 }
        XCTAssertEqual(phone.newest?.text, "quick", "the file was copied before it")

        pb.clearContents()
        pb.writeObjects([try sparse("slow.mov", 1_000_000_000) as NSURL])
        await until { self.app.copiesUnderWay > 0 }
        give("g", "for the Mac")
        await until(60) { self.phone.newest?.name == "slow.mov" }
        XCTAssertEqual(phone.newest?.name, "slow.mov")
        XCTAssertEqual(mac.newest?.text, "for the Mac")
    }

    func testTheSameClipSentAgainReplacesAPasswordCopiedInBetween() async throws {
        give("g1", "code 1234")
        await until { self.onClipboard == "code 1234" }
        pb.clearContents()
        pb.setString("secret", forType: .string)
        pb.setString("", forType: .init("org.nspasteboard.ConcealedType"))
        try await Task.sleep(for: .milliseconds(300))
        give("g2", "code 1234")
        await until { self.onClipboard == "code 1234" }
        XCTAssertEqual(onClipboard, "code 1234")
    }

    func testTheChosenRowMovesWithItsClip() async throws {
        for t in ["one", "two"] {
            copy(t)
            await until { self.app.newest?.text == t }
        }
        let list = QuickList(app)
        _ = list.press(kVK_DownArrow)
        XCTAssertEqual(list.clips[list.selected].line, "one")
        phone.share(kind: "text", text: "incoming")
        await until { self.app.newest?.text == "incoming" }
        XCTAssertEqual(list.selected, 2)
        _ = list.press(kVK_Return)
        XCTAssertEqual(onClipboard, "one")
    }

    func testAFileThatWasEditedIsNotOffered() async throws {
        let file = try sparse("notes.bin", 5_000)
        app.syncFiles = false
        let clip = phone.share(kind: "file", file: file, name: "notes.bin", mime: "application/octet-stream")!
        await until { self.mac.newest?.id == clip.id }
        var fetched = 0
        let serve = phone.server.handler
        phone.server.handler = { r in
            let answer = serve(r)
            if r.path.contains("/v1/blob/"), answer.status == 200 { fetched += 1 }
            return answer
        }
        // Saved again as it was: still the one.
        try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: 5)], ofItemAtPath: file.path)
        let h = try FileHandle(forWritingTo: file)
        try h.write(contentsOf: Data("EDIT".utf8))
        let before = await mac.fetchBlob(clip)
        XCTAssertNil(before)
        XCTAssertEqual(fetched, 0)
        try h.seek(toOffset: 0)
        try h.write(contentsOf: Data("note".utf8))
        try h.close()
        // It is read again first, which nobody waits for.
        var after: URL?
        for _ in 0..<250 where after == nil {
            after = await mac.fetchBlob(clip)
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertNotNil(after)
    }

    func testAFileThatIsSavedOverAndOverIsOfferedInTheEnd() async throws {
        let file = try sparse("notes.bin", 5_000)
        app.syncFiles = false
        let clip = phone.share(kind: "file", file: file, name: "notes.bin", mime: "application/octet-stream")!
        let r = HTTPServer.Request(method: "GET", path: "/v1/blob/\(clip.sha256)", headers: ["x-tailclip-key": phone.key.requestToken], body: Data())
        for i in 1...100 {
            // Asked for each time, so that it is read several times at once.
            for j in 0..<3 {
                try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: Double(i * 10 + j))], ofItemAtPath: file.path)
                _ = phone.server.handler(r)
            }
            var status = 0
            await until { status = self.phone.server.handler(r).status; return status == 200 }
            guard status == 200 else { return XCTFail("not any more after \(i) times") }
        }
    }

    func testASearchKeepsUpWithWhatIsCopied() async {
        copy("apple one")
        await until { self.app.newest?.text == "apple one" }
        let list = QuickList(app)
        list.search = "apple"
        XCTAssertEqual(list.clips.map(\.line), ["apple one"])
        phone.share(kind: "text", text: "apple two")
        await until { self.app.newest?.text == "apple two" }
        XCTAssertEqual(list.clips.map(\.line), ["apple two", "apple one"])
        list.select(1)
        XCTAssertTrue(list.pin())
        await until { self.app.recent.first?.pinned == true }
        XCTAssertEqual(list.clips.map(\.pinned), [false, true])
        list.search = "apple t"
        XCTAssertEqual(list.clips.map(\.line), ["apple two"])
        list.search = ""
        XCTAssertEqual(list.clips.map(\.line), ["apple two", "apple one", "start"])
    }

    func testAClipIsTakenOffTheListWithTheKeyboard() async {
        for t in ["one", "two", "three"] {
            copy(t)
            await until { self.app.newest?.text == t }
        }
        let list = QuickList(app)
        XCTAssertEqual(list.clips.map(\.line), ["three", "two", "one", "start"])
        XCTAssertFalse(list.remove(), "the latest stays")
        list.select(1)
        XCTAssertTrue(list.remove())
        await until { self.app.recent.count == 2 }
        XCTAssertEqual(list.clips.map(\.line), ["three", "one", "start"])
        XCTAssertEqual(list.selected, 1, "the next one is chosen")
        XCTAssertTrue(list.pin())
        await until { self.app.recent.first?.pinned == true }
        XCTAssertFalse(list.remove(), "a pinned one stays")
        // The last one: the one above is chosen then.
        XCTAssertTrue(list.remove(list.clips[2]))
        await until { self.app.recent.count == 1 }
        XCTAssertEqual(list.clips.map(\.line), ["three", "one"])
        XCTAssertEqual(list.selected, 1)
        XCTAssertEqual(onClipboard, "three")
    }

    /// The rows that aren't in view don't exist, and a list can't scroll to those by itself.
    func testASearchStartsAtTheTopOfTheList() async throws {
        for i in 0..<40 { mac.share(kind: "text", text: "clip \(i)") }
        await until { self.app.recent.count == 40 }
        let list = QuickList(app), view = NSHostingView(rootView: QuickView(list: list).environment(app))
        let window = NSWindow(contentRect: NSRect(origin: .zero, size: view.fittingSize), styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = view
        defer { window.close() }
        func scrolled(_ v: NSView) -> NSScrollView? { (v as? NSScrollView) ?? v.subviews.lazy.compactMap(scrolled).first }
        view.layoutSubtreeIfNeeded()
        let top = try XCTUnwrap(scrolled(view)).contentView
        try? await Task.sleep(for: .milliseconds(200))
        for _ in 0..<30 {
            _ = list.press(kVK_DownArrow)
            try? await Task.sleep(for: .milliseconds(10))
        }
        await until { top.bounds.minY > 500 }
        XCTAssertGreaterThan(top.bounds.minY, 500)
        list.search = "clip 1"
        await until(2) { top.bounds.minY < 1 }
        XCTAssertLessThan(top.bounds.minY, 1)
    }

    func testAPinnedTextIsThereAfterARestart() async throws {
        copy("my address")
        await until { self.app.newest?.text == "my address" }
        let list = QuickList(app)
        XCTAssertTrue(list.pin())
        await until { self.app.newestPinned }
        copy("something else")
        await until { self.app.newest?.text == "something else" && self.app.recent.first?.pinned == true }
        XCTAssertEqual(app.recent.map(\.line), ["my address", "start"])
        XCTAssertEqual(list.clips[list.selected].line, "my address", "it is still the chosen one")
        app.clearRecent()
        await until { self.app.recent.count == 1 }
        XCTAssertEqual(app.recent.map(\.line), ["my address"])

        let newestFile = dir.appendingPathComponent("mac/newest.json")
        await until { (try? String(contentsOf: newestFile, encoding: .utf8))?.contains("something else") == true }
        let again = Node(key: mac.key, name: "Mac", dir: dir.appendingPathComponent("mac"))
        XCTAssertEqual(again.recent.map(\.line), ["something else", "my address"])
        // For the others it is a clip like any other.
        XCTAssertNil(phone.recent.first { phone.pinned.contains($0.sha256) })
        // Sent once more since: that is the clip that is left when the pinned one goes.
        phone.share(kind: "text", text: "my address")
        let last = phone.share(kind: "text", text: "something else")
        // By its ID: the same text was the newest one before.
        await until { self.app.newest?.id == last?.id && self.app.recent.count == 1 }
        _ = list.pin()
        await until { self.app.recent.first?.pinned == false }
        XCTAssertEqual(list.selected, 1, "still the chosen one")
        XCTAssertEqual(app.recent.map(\.line), ["my address"])
    }
}
