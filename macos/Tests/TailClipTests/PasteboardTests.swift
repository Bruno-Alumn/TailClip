import AppKit
import XCTest
@testable import TailClip

/// The clipboard watcher on a pasteboard of its own, so nothing touches the real one.
@MainActor
final class PasteboardTests: XCTestCase {
    private var pb: NSPasteboard!
    private var watcher: PasteboardWatcher!
    private var copied: [PasteboardWatcher.Copied] = []

    override func setUp() async throws {
        pb = NSPasteboard.withUniqueName()
        copied = []
    }

    override func tearDown() async throws {
        watcher?.stop()
        pb.releaseGlobally()
    }

    private func watch(idle: TimeInterval = 0) {
        watcher = PasteboardWatcher(pb, idle: { idle })
        watcher.onCopy = { [unowned self] in copied.append($0) }
        watcher.start()
    }

    private func until(_ timeout: TimeInterval = 3, _ done: () -> Bool) async {
        let end = Date().addingTimeInterval(timeout)
        while !done(), Date() < end { try? await Task.sleep(for: .milliseconds(5)) }
    }

    private var texts: [String] { copied.compactMap { if case .text(let s) = $0 { s } else { nil } } }

    func testACopyIsNoticedOnceAndQuickly() async {
        watch()
        for i in 0..<5 {
            let started = Date()
            pb.clearContents()
            pb.setString("copy \(i)", forType: .string)
            await until { texts.count > i }
            XCTAssertLessThan(Date().timeIntervalSince(started), 1)
        }
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(texts, (0..<5).map { "copy \($0)" })
    }

    func testACopyIsNoticedWhileNobodyTouchesTheMac() async {
        watch(idle: 3600)
        pb.clearContents()
        pb.setString("from a script", forType: .string)
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["from a script"])
    }

    func testTheMacsOwnIdleClockWorks() async {
        // The clock the app runs with (seconds since the last key or click), not a stand-in.
        watcher = PasteboardWatcher(pb)
        watcher.onCopy = { [unowned self] in copied.append($0) }
        watcher.start()
        pb.clearContents()
        pb.setString("with the real clock", forType: .string)
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["with the real clock"])
    }

    func testACopyThatTakesItsTimeIsWaitedFor() async {
        watch()
        pb.clearContents()
        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertTrue(copied.isEmpty)
        pb.setString("at last", forType: .string)
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["at last"])
    }

    func testOnlyTheLastOfSeveralQuickCopiesCounts() async {
        watch()
        for i in 0..<10 {
            pb.clearContents()
            pb.setString("step \(i)", forType: .string)
        }
        await until { !texts.isEmpty }
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertEqual(texts, ["step 9"])
    }

    func testNothingIsReadWhilePausedOrSentAfterwards() async {
        watch()
        watcher.paused = true
        pb.clearContents()
        pb.setString("while paused", forType: .string)
        try? await Task.sleep(for: .milliseconds(400))
        watcher.paused = false
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertTrue(copied.isEmpty)
        pb.clearContents()
        pb.setString("after", forType: .string)
        await until { !texts.isEmpty }
        XCTAssertEqual(texts, ["after"])
    }

    func testPasswordsAndOwnWritesAreLeftAlone() async {
        watch()
        for type in PasteboardWatcher.privateTypes.sorted() {
            pb.clearContents()
            pb.setString("secret", forType: .string)
            pb.setString("", forType: .init(type))
            try? await Task.sleep(for: .milliseconds(400))
        }
        watcher.write(text: "from another device")
        try? await Task.sleep(for: .milliseconds(400))
        XCTAssertTrue(copied.isEmpty)
    }
}
