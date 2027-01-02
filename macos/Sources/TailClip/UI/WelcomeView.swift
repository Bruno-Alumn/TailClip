import AppKit
import SwiftUI

/// The window for the first run. SwiftUI's own windows can only be kept from opening at every
/// launch since macOS 15, so this is a plain one.
@MainActor
enum WelcomeWindow {
    private static var window: NSWindow?

    static func show() {
        if window == nil {
            let w = NSWindow(contentViewController: NSHostingController(rootView: WelcomeView().environment(AppModel.shared)))
            w.title = "Welcome to TailClip"
            w.styleMask = [.titled, .closable, .miniaturizable, .fullSizeContentView]
            w.titlebarAppearsTransparent = true
            w.titleVisibility = .hidden
            w.isMovableByWindowBackground = true
            w.isReleasedWhenClosed = false
            w.center()
            window = w
        }
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    /// The next one starts from its first step again.
    static func close() {
        window?.close()
        window = nil
    }
}

/// First run: start a group or join one, then allow clipboard access.
struct WelcomeView: View {
    @Environment(AppModel.self) private var model
    @State private var step = 0
    @State private var invite = ""
    @State private var error: String?
    @State private var joined = false
    @FocusState private var typing: Bool

    var body: some View {
        VStack(spacing: 0) {
            Image(nsImage: appIcon).resizable().frame(width: 64, height: 64).accessibilityHidden(true).padding(.top, 28)
            Group {
                switch step {
                case 0: start
                case 1: join
                default: access
                }
            }
            .padding(.horizontal, 36)
            .padding(.bottom, 28)
        }
        .frame(width: 440)
        .onAppear { if model.phase == .running { step = 2 } }
    }

    private var start: some View {
        VStack(spacing: 14) {
            Text("Welcome to TailClip").font(.title2.weight(.semibold)).padding(.top, 14)
            Text("Copy on one device, paste on another. Your devices talk to each other directly over Tailscale, with no server in between.")
                .multilineTextAlignment(.center).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            VStack(spacing: 8) {
                WelcomeChoice(title: "Join My Other Devices", detail: "TailClip is already on another device.", primary: true) { step = 1 }
                    .keyboardShortcut(.defaultAction)
                WelcomeChoice(title: "This Is My First Device", detail: "Start a new group here, then add the rest.", primary: false) {
                    model.createGroup()
                    step = 2
                }
            }
            .padding(.top, 6)
        }
    }

    private var join: some View {
        VStack(spacing: 12) {
            Text("Join your devices").font(.title2.weight(.semibold)).padding(.top, 14)
            Text("On a device that already has TailClip, open **Add a Device** and copy the invite. Then paste it here.")
                .multilineTextAlignment(.center).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            TextField("Invite", text: $invite, prompt: Text("tailclip://join?…"))
                .textFieldStyle(.roundedBorder).onSubmit(submit)
                .onChange(of: invite) { error = nil }
                .focused($typing).onAppear { typing = true }
            if let error { Warning(error, tint: .red) }
            HStack {
                Button("Back") { step = 0; error = nil }
                Spacer()
                Button("Join", action: submit).keyboardShortcut(.defaultAction).disabled(invite.isEmpty)
            }
            .padding(.top, 4)
        }
    }

    private func submit() {
        error = model.join(invite)
        announce(error)
        if error == nil { (joined, step) = (true, 2) }
    }

    private var access: some View {
        VStack(spacing: 12) {
            Text(model.access == .allowed && model.listening ? "You’re all set" : "One last thing").font(.title2.weight(.semibold)).padding(.top, 14)
            if model.access != .allowed {
                Text("macOS asks before an app reads what you copy. Choose **Allow**, then set TailClip to **Always Allow** in Privacy & Security so your copies can reach your other devices.")
                    .multilineTextAlignment(.center).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: 6) {
                StatusDot(color: model.access == .allowed ? .green : .orange)
                Text(model.access == .allowed ? "Clipboard access is on" : "Clipboard access isn’t on yet").font(.callout)
            }
            ConnectionNotice()
            // An old invite, or a device that sleeps: nothing else would say so here.
            if joined, model.listening, model.onlinePeers.isEmpty {
                Text("No devices online yet. TailClip connects by itself as soon as one of your other devices is on.")
                    .font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true)
            }
            Text("TailClip lives in the menu bar. Add your phone and other computers from **Add a Device** there.")
                .font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true)
            HStack {
                if model.access != .allowed {
                    Button("Allow Access") {
                        model.askForClipboardAccess()
                        model.openClipboardSettings()
                    }
                }
                Spacer()
                Button("Done") { WelcomeWindow.close() }.keyboardShortcut(.defaultAction)
            }
            .padding(.top, 4)
        }
    }
}

private struct WelcomeChoice: View {
    var title: String
    var detail: String
    var primary: Bool
    var perform: () -> Void
    @FocusState private var focused: Bool

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 9, style: .continuous)
        Button(action: perform) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.system(size: 13, weight: .semibold))
                Text(detail).font(.system(size: 11.5)).foregroundStyle(primary ? .white.opacity(0.9) : .secondary)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 14).padding(.vertical, 10)
            .foregroundStyle(primary ? .white : .primary)
            .background(shape.fill(primary ? Color.selection : Color.primary.opacity(0.06)))
            .overlay(shape.strokeBorder(focused ? Color.accentColor : .clear, lineWidth: 2))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focused($focused)
    }
}
