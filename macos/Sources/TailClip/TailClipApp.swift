import AppKit
import SwiftUI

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

        Window("Welcome to TailClip", id: "welcome") {
            WelcomeView().environment(model)
        }
        .windowResizability(.contentSize)
        .windowStyle(.hiddenTitleBar)
        .defaultLaunchBehavior(model.phase == .welcome ? .presented : .suppressed)
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        MainActor.assumeIsolated {
            let args = CommandLine.arguments
            if args.contains("--status") {
                // Diagnostics: what macOS currently allows this app to do with the clipboard.
                let names: [NSPasteboard.AccessBehavior: String] = [.default: "default (never asked)", .ask: "ask", .alwaysAllow: "always allow", .alwaysDeny: "always deny"]
                print("clipboard access: \(names[NSPasteboard.general.accessBehavior] ?? "unknown")")
                print("tailscale: \(Tailnet.localIP() ?? "no address"), cli \(Tailnet.cli ?? "not found")")
                exit(0)
            }
            if let i = args.firstIndex(of: "--snapshot"), i + 1 < args.count {
                Snapshot.run(to: args[i + 1])
            }
            AppModel.shared.launch()
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        MainActor.assumeIsolated { AppModel.shared.node?.stop() }
    }
}
