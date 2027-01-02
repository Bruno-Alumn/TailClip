import AppKit
import SwiftUI
import UserNotifications

@main
struct TailClipApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    private let model = AppModel.shared

    var body: some Scene {
        MenuBarExtra {
            MenuView().environment(model)
        } label: {
            Image(nsImage: menuBarIcon).opacity(model.paused ? 0.45 : 1)
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView().environment(model)
        }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        MainActor.assumeIsolated {
            let args = CommandLine.arguments
            if args.contains("--status") {
                // Diagnostics: what macOS currently allows this app to do with the clipboard.
                let names: [PasteboardWatcher.Access: String] = [.notAsked: "default (never asked)", .asks: "ask", .allowed: "always allow", .denied: "always deny"]
                print("clipboard access: \(names[PasteboardWatcher().access] ?? "unknown")")
                print("tailscale: \(Tailnet.localIP() ?? "no address"), cli \(Tailnet.cli ?? "not found")")
                exit(0)
            }
            if let i = args.firstIndex(of: "--snapshot"), i + 1 < args.count {
                Snapshot.run(to: args[i + 1])
            }
            // `--move`: goes to Applications without asking (scripts and testing).
            if let mover = Mover.own() {
                if args.contains("--move") { exit(mover.go(mover.offer) == nil ? 0 : 1) }
                if args.count == 1 { mover.ask() }
            }
            // Before the launch is over, or the click that started the app would be missed.
            if Bundle.main.bundleURL.pathExtension == "app" { UNUserNotificationCenter.current().delegate = self }
            AppModel.shared.launch()
        }
    }

    /// Opened again while it runs, by someone who looks for it: the icon in the menu bar may be
    /// hidden behind the notch.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        MainActor.assumeIsolated { if QuickPanel.panel == nil { QuickPanel.toggle() } }
        return false
    }

    func applicationWillTerminate(_ notification: Notification) {
        MainActor.assumeIsolated { AppModel.shared.node?.stop() }
    }
}

extension AppDelegate: UNUserNotificationCenterDelegate {
    /// A click on a notification shows what arrived in Finder, or opens TailClip when asked.
    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler done: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        let paths = info["files"] as? [String] ?? []
        let action = info["action"] as? String
        DispatchQueue.main.async {
            if action == "unlockKey" {
                AppModel.shared.unlockKey()
            } else if action == "openPanel" {
                if QuickPanel.panel == nil { QuickPanel.toggle() }
            } else {
                QuickPanel.close() // The click can count as opening the app again.
                let files = paths.filter(FileManager.default.fileExists(atPath:)).map(URL.init(fileURLWithPath:))
                if !files.isEmpty { NSWorkspace.shared.activateFileViewerSelecting(files) }
            }
            done()
        }
    }
}
