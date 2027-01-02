import AppKit
import SwiftUI

/// `TailClip --snapshot <dir>` draws the app's screens into PNGs, light and dark, then quits.
/// For reviewing the design without clicking through the menu bar.
@MainActor
enum Snapshot {
    /// Made when it is drawn, as the panel is when it opens: it is as tall as there are clips then.
    private struct Quick: View {
        @Environment(AppModel.self) private var model
        var body: some View {
            let list = QuickList(model)
            list.select(2)
            return QuickView(list: list)
        }
    }

    static func run(to dir: String) {
        let model = AppModel.shared
        model.loadSampleForSnapshot()
        let out = URL(fileURLWithPath: dir)
        try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
        let screens: [(String, AnyView, CGFloat)] = [
            ("menu", AnyView(MenuView().environment(model).background(.regularMaterial)), 320),
            ("settings", AnyView(SettingsView().environment(model)), 500),
            ("settings-apps", AnyView(AppsTab().environment(model)), 500),
            ("settings-devices", AnyView(DevicesTab().environment(model)), 500),
            ("welcome", AnyView(WelcomeView().environment(model)), 440),
            ("menu-update", AnyView(MenuView().environment(model).background(.regularMaterial)), 320),
            ("menu-link", AnyView(MenuView().environment(model).background(.regularMaterial)), 320),
            ("menu-file", AnyView(MenuView().environment(model).background(.regularMaterial)), 320),
            ("menu-large", AnyView(MenuView().environment(model).background(.regularMaterial)), 320),
            ("quick", AnyView(Quick().environment(model)), 400),
            ("menu-recent", AnyView(MenuView().environment(model).background(.regularMaterial)), 320),
        ]
        for (name, view, width) in screens {
            if name == "menu-update" { model.loadUpdateSampleForSnapshot() }
            if name == "menu-link" { model.loadLinkSampleForSnapshot() }
            if name == "menu-file" { model.loadFileSampleForSnapshot() }
            if name == "menu-large" { model.loadLargeFileSampleForSnapshot() }
            if name == "quick" || name == "menu-recent" { model.loadRecentSampleForSnapshot() }
            for (mode, appearance) in [("light", NSAppearance.Name.aqua), ("dark", .darkAqua)] {
                let host = NSHostingView(rootView: view.frame(width: width).background(Color(nsColor: .windowBackgroundColor)))
                host.appearance = NSAppearance(named: appearance)
                let size = host.fittingSize
                let window = NSWindow(contentRect: NSRect(origin: .zero, size: size), styleMask: [.borderless], backing: .buffered, defer: false)
                window.appearance = NSAppearance(named: appearance)
                window.backgroundColor = appearance == .darkAqua ? NSColor(white: 0.16, alpha: 1) : NSColor(white: 0.96, alpha: 1)
                window.contentView = host
                host.frame = NSRect(origin: .zero, size: size)
                host.layoutSubtreeIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.3))
                guard let rep = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { continue }
                host.cacheDisplay(in: host.bounds, to: rep)
                try? rep.representation(using: .png, properties: [:])?.write(to: out.appendingPathComponent("\(name)-\(mode).png"))
            }
        }
        UserDefaults.standard.removePersistentDomain(forName: AppModel.snapshotSuite)
        exit(0)
    }
}
