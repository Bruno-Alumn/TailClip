import AppKit
import SwiftUI
import XCTest
@testable import TailClip

/// What the screens say, read the way VoiceOver reads them.
@MainActor
final class ScreenTests: XCTestCase {
    private var own: OwnSettings!
    private let dir = FileManager.default.temporaryDirectory.appendingPathComponent("tailclip-test-\(UUID().uuidString)")

    override func setUp() async throws {
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        own = OwnSettings(in: dir)
    }

    override func tearDown() async throws {
        own.giveBack()
        try? FileManager.default.removeItem(at: dir)
    }

    private func words(_ view: some View, _ model: AppModel) throws -> [String] {
        // SwiftUI only describes a screen once something like VoiceOver asks for it.
        NSApplication.shared.accessibilitySetValue(true, forAttribute: NSAccessibility.Attribute(rawValue: "AXEnhancedUserInterface"))
        let host = NSHostingView(rootView: view.environment(model).frame(width: 500))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 500, height: 900), styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        var found: [String] = []
        func read(_ x: Any, _ depth: Int) {
            guard depth < 40, let e = x as? NSObject else { return }
            // SwiftUI's own elements answer these without saying that they conform to the protocol.
            func ask(_ what: String) -> Any? { e.responds(to: Selector(what)) ? e.perform(Selector(what))?.takeUnretainedValue() : nil }
            for case let s as String in [ask("accessibilityLabel"), ask("accessibilityTitle"), ask("accessibilityValue")] where !s.isEmpty && found.last != s { found.append(s) }
            (ask("accessibilityChildren") as? [Any])?.forEach { read($0, depth + 1) }
        }
        read(host, 0)
        try XCTSkipIf(found.isEmpty, "this macOS doesn't describe a window that isn't on screen")
        return found
    }

    private func model(_ phase: AppModel.Phase) -> AppModel {
        AppModel(watcher: PasteboardWatcher(NSPasteboard.withUniqueName()), phase: phase)
    }

    /// "Add one below" stood there, with nothing below to add one with, but with a group to leave.
    func testDevicesWithoutAGroupSaysHowToStart() throws {
        let said = try words(DevicesTab(), model(.welcome))
        XCTAssertTrue(said.contains("Get Started…"), "\(said)")
        XCTAssertFalse(said.contains { $0.contains("Add one below") || $0.contains("Leave Group") }, "\(said)")
    }

    func testDevicesAreReadByTheirNames() throws {
        let m = model(.running)
        m.loadSampleForSnapshot()
        let said = try words(DevicesTab(), m)
        XCTAssertEqual(Array(said.prefix(4)), ["Your devices", "Galaxy S24 Ultra", "Android · 0.4.0", "Online"])
    }

    /// The last step said "You’re all set" while nothing could reach this Mac.
    func testTheLastStepSaysThatTailscaleIsOff() throws {
        let said = try words(WelcomeView(), model(.running))
        XCTAssertTrue(said.contains("Tailscale is off") || said.contains("Tailscale isn’t installed"), "\(said)")
    }

    /// Nor can anything reach it while another app has the port.
    func testTheLastStepSaysThatThePortIsTaken() throws {
        let m = model(.running)
        m.portTaken = true
        let said = try words(WelcomeView(), m)
        XCTAssertTrue(said.contains("This Mac can’t receive clips") && said.contains("One last thing"), "\(said)")
    }

    /// Apps tab renders without calling macOS's icon service synchronously.
    func testAppsTabListsAppsWithoutHanging() throws {
        let m = model(.running)
        m.loadSampleForSnapshot()
        let said = try words(AppsTab(), m)
        XCTAssertTrue(said.contains("Safari") && said.contains("Mail") && said.contains("TextEdit"), "\(said)")
    }
}
