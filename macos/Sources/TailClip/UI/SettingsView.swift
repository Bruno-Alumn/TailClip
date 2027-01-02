import AppKit
import SwiftUI

struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @AppStorage("settingsTab", store: Storage.settings) private var tab = "general"

    /// The window is as tall as what is in it, but stays on a small screen, with its title and tabs.
    private var most: CGFloat { min(760, (NSScreen.main?.visibleFrame.height ?? 800) - 100) }

    var body: some View {
        TabView(selection: $tab) {
            UpTo(height: most) { GeneralTab() }.tabItem { Label("General", systemImage: "gearshape") }.tag("general")
            UpTo(height: most) { DevicesTab() }.tabItem { Label("Devices", systemImage: "laptopcomputer.and.iphone") }.tag("devices")
            UpTo(height: most) { AppsTab() }.tabItem { Label("Apps", systemImage: "square.grid.2x2") }.tag("apps")
            AboutTab().tabItem { Label("About", systemImage: "info.circle") }.tag("about")
        }
        .frame(width: 500)
        .fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: General

private struct GeneralTab: View {
    private static let taken = "Another app uses these keys. Choose others."
    private static let needAccessibility = "macOS has to allow it: turn on TailClip under Accessibility."
    @Environment(AppModel.self) private var model
    @State private var name = ""
    @State private var login = false
    @State private var loginError: String?

    var body: some View {
        @Bindable var model = model
        Form {
            Section {
                // A second text in a label is its hint: under it, and read out with it.
                TextField(text: $name, prompt: Text("Mac")) {
                    Text("Name")
                    Text("Your other devices see this next to what you copy here.")
                }
                .onSubmit { saveName() }
                .onDisappear { saveName() }
                Toggle("Open at login", isOn: Binding(
                    get: { login },
                    set: { v in
                        loginError = model.setLaunchAtLogin(v)
                        login = model.launchAtLogin
                        announce(loginError)
                    }
                ))
                if let loginError { Warning(loginError) }
                Picker(selection: $model.shortcut) {
                    ForEach(Shortcut.allCases) { Text($0.label) }
                } label: {
                    Text("Open recent clips with")
                    Text("From any app: choose a clip with the arrow keys or type to find it, press Return, and paste. ⇧Return leaves out its formatting.")
                }
                .onChange(of: model.shortcutTaken) { if $1 { announce(Self.taken) } }
                if model.shortcutTaken { Warning(Self.taken) }
                if model.shortcut != .off {
                    Toggle(isOn: $model.pasteChosen) {
                        Text("Paste the clip you choose")
                        Text("At once, into the app where you pressed these keys.")
                    }
                    .onChange(of: model.pasteChosen && !model.mayPaste) { if $1 { announce(Self.needAccessibility) } }
                    if model.pasteChosen, !model.mayPaste {
                        HStack {
                            Warning(Self.needAccessibility)
                            Spacer()
                            Button("Open Accessibility Settings") { model.openPasteSettings() }
                        }
                    }
                }
                Toggle(isOn: $model.autoUpdate) {
                    Text("Install updates automatically")
                    Text("While you aren’t using this Mac. TailClip restarts by itself.")
                }
            }
            Section("Syncing") {
                Toggle("Pause syncing", isOn: $model.paused)
                Toggle(isOn: $model.syncFiles) {
                    Text("Sync images and files")
                    Text("Files up to 150 MB arrive in Downloads › TailClip and on the clipboard. Larger ones, up to 2 GB, wait until you download them. Text always syncs.")
                }
            }
            Section("Clipboard access") {
                LabeledContent {
                    HStack(spacing: 6) {
                        StatusDot(color: model.access == .allowed ? .green : .orange)
                        Text(accessText)
                    }
                } label: {
                    Text("Status")
                    Text("macOS asks before an app reads what you copy without you pasting. TailClip needs Always Allow to send your copies; receiving works either way.")
                }
                if model.access != .allowed {
                    HStack {
                        if model.access == .notAsked { Button("Ask Now") { model.askForClipboardAccess() } }
                        Button("Open Privacy Settings") { model.openClipboardSettings() }
                    }
                }
            }
        }
        .formStyle(.grouped)
        .onAppear { name = model.deviceName; login = model.launchAtLogin; loginError = nil }
    }

    private var accessText: String {
        switch model.access {
        case .allowed: return "Always allowed"
        case .denied: return "Denied"
        case .asks: return "Asks each time"
        case .notAsked: return "Not asked yet"
        }
    }

    private func saveName() {
        let v = name.trimmingCharacters(in: .whitespaces)
        if !v.isEmpty, v != model.deviceName { model.deviceName = String(v.prefix(60)) }
        name = model.deviceName
    }
}

// MARK: Devices

struct DevicesTab: View {
    @Environment(AppModel.self) private var model
    @State private var copied = false
    @State private var hubLink = ""
    @State private var hubError: String?
    @State private var confirmLeave = false

    var body: some View {
        Form {
            Section {
                if model.keyIsLocked {
                    Text("TailClip can’t read its key, so nothing is synced.").foregroundStyle(.secondary)
                    Button("Try Again") { model.unlockKey() }
                } else if model.phase == .welcome {
                    Text("This Mac isn’t in a TailClip group.").foregroundStyle(.secondary)
                    Button("Get Started…") { WelcomeWindow.show() }
                } else if model.peers.isEmpty {
                    Text("No other devices yet. Add one below.").foregroundStyle(.secondary)
                }
                ForEach(model.peers, id: \.info.id) { p in
                    HStack(spacing: 10) {
                        Image(systemName: platformSymbol(p.info.platform)).frame(width: 22).foregroundStyle(.secondary).accessibilityHidden(true)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(p.info.name)
                            Text([platformLabel(p.info.platform), p.info.version].filter { !$0.isEmpty }.joined(separator: " · "))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        HStack(spacing: 5) {
                            StatusDot(color: p.online ? .green : .secondary.opacity(0.5))
                            Text(p.online ? "Online" : "Offline").font(.caption).foregroundStyle(.secondary)
                        }
                        if !p.online {
                            Button("Remove") { model.removeDevice(p) }.controlSize(.small).accessibilityLabel("Remove \(p.info.name)")
                        }
                    }
                }
            } header: {
                Text("Your devices")
            } footer: {
                if model.peers.contains(where: { !$0.online }) { note("A device you remove comes back by itself if it connects again.") }
            }
            if let link = model.inviteLink {
                Section("Add a device") {
                    HStack(alignment: .top, spacing: 16) {
                        if let qr = qrImage(link, size: 140) {
                            Image(nsImage: qr).interpolation(.none).resizable().frame(width: 140, height: 140)
                                .padding(8).background(RoundedRectangle(cornerRadius: 10).fill(.white))
                                .accessibilityLabel("QR code of the invite")
                        }
                        VStack(alignment: .leading, spacing: 8) {
                            Text("**Phone:** open the TailClip app and scan this code.")
                            Text("**Computer:** copy the invite, then paste it into TailClip on the other computer.")
                            Button(copied ? "Copied" : "Copy Invite") {
                                model.copyInvite()
                                copied = true
                                announce("Copied")
                            }
                            // Something else may be on the clipboard soon.
                            .task(id: copied) {
                                guard copied, (try? await Task.sleep(for: .seconds(3))) != nil else { return }
                                copied = false
                            }
                            Text("The code and invite let a device into your group. Only share them with your own devices.")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        .font(.callout)
                    }
                    .padding(.vertical, 4)
                }
            }
            if model.phase == .running { Section {
                if let hub = model.hubAddress {
                    LabeledContent("Hub") {
                        HStack(spacing: 6) {
                            StatusDot(color: model.hubConnected ? .green : .orange)
                            Text("\(hub) · \(model.hubConnected ? "connected" : "connecting")").foregroundStyle(.secondary)
                        }
                    }
                    Button("Stop Using the Hub") { model.unpairHub() }
                } else {
                    TextField("Hub pairing link", text: $hubLink, prompt: Text("http://100.x.y.z:8787/?token=…"))
                        .onChange(of: hubLink) { hubError = nil }
                        .onSubmit(pairHub)
                    if let hubError { Warning(hubError, tint: .red) }
                    if !hubLink.isEmpty { Button("Pair", action: pairHub) }
                }
            } header: {
                Text("Older devices")
            } footer: {
                note("Devices still running TailClip 0.3 sync through a hub. Pair with it here and TailClip passes clips between them and your group.")
            } }
            // Also without its key: what is left of the group goes then.
            if model.phase == .running || model.keyIsLocked {
                Section {
                    Button("Leave Group…", role: .destructive) { confirmLeave = true }
                }
            }
        }
        .formStyle(.grouped)
        .confirmationDialog("Leave your TailClip group?", isPresented: $confirmLeave) {
            Button("Leave Group", role: .destructive) { model.leaveGroup() }
        } message: {
            Text("This Mac stops syncing. To join again, you need an invite from one of your devices.")
        }
    }

    private func pairHub() {
        hubError = model.pairHub(hubLink)
        announce(hubError)
        if hubError == nil { hubLink = "" }
    }
}

/// A line of help under a section. A form would set it to the right, in the size of its rows.
private func note(_ text: String) -> some View {
    Text(text).font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.leading).frame(maxWidth: .infinity, alignment: .leading)
}

// MARK: Apps

struct AppsTab: View {
    @Environment(AppModel.self) private var model
    @State private var icons: [String: CGImage] = [:]

    var body: some View {
        Form {
            Section("Send copies from") {
                ForEach(model.apps) { app in
                    Toggle(isOn: Binding { !model.isSilent(app) } set: { model.setSends($0, from: app) }) {
                        HStack(spacing: 8) {
                            Group {
                                if let cg = icons[app.id] {
                                    Image(decorative: cg, scale: 2).resizable()
                                } else {
                                    Image(systemName: "app").resizable().foregroundStyle(.secondary)
                                }
                            }
                            .frame(width: 20, height: 20)
                            .accessibilityHidden(true)
                            Text(app.name)
                        }
                    }
                }
                note(model.apps.isEmpty ? "The apps you copy from appear here. Turn one off, and what you copy in it stays on this Mac."
                    : "Turn one off, and what you copy in it stays on this Mac. Apps appear here once you have copied something in them.")
                note("macOS itself can still take it to your other Apple devices (Universal Clipboard). A Mac with TailClip among them sends it on.")
            }
        }
        .formStyle(.grouped)
        .task(id: model.apps.map(\.id)) {
            let missing = model.apps.map(\.id).filter { icons[$0] == nil }
            guard !missing.isEmpty else { return }
            let loaded = await Task.detached(priority: .utility) {
                Dictionary(uniqueKeysWithValues: missing.compactMap { id in Self.bundleIcon(for: id).map { (id, $0) } })
            }.value
            guard !Task.isCancelled else { return }
            icons.merge(loaded) { _, new in new }
        }
    }

    /// Reads an app's icon directly from its bundle, never asking macOS's icon service, which can
    /// hang when it doesn't answer.
    private nonisolated static func bundleIcon(for bundleID: String) -> CGImage? {
        guard let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleID),
              let bundle = Bundle(url: url) else { return nil }
        let info = bundle.infoDictionary
        var rect = NSRect(x: 0, y: 0, width: 40, height: 40)
        for name in [info?["CFBundleIconName"] as? String, info?["CFBundleIconFile"] as? String].compactMap({ $0 }) where !name.isEmpty {
            let img = bundle.image(forResource: name) ?? bundle.url(forResource: name, withExtension: "icns").flatMap(NSImage.init(contentsOf:))
            if let cg = img?.cgImage(forProposedRect: &rect, context: nil, hints: nil) { return cg }
        }
        return nil
    }
}

// MARK: About

private struct AboutTab: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(spacing: 10) {
            Image(nsImage: appIcon).resizable().frame(width: 72, height: 72).accessibilityHidden(true)
            Text("TailClip").font(.title2.weight(.semibold))
            Text("Version \(appVersion)").foregroundStyle(.secondary)
            if let u = model.update {
                Text("TailClip \(u.version) is available.").font(.callout)
                Button(model.updateAction) { model.installUpdate() }.buttonStyle(.borderedProminent).disabled(model.updating)
            } else {
                Button(model.checkingUpdate ? "Checking…" : "Check for Updates") { model.checkForUpdate(force: true) }
                    .disabled(model.checkingUpdate)
            }
            if let note = model.updateNote { Text(note).font(.callout).foregroundStyle(.secondary) }
            Link("Source code and help", destination: URL(string: "https://github.com/Bruno-Alumn/TailClip")!).font(.callout)
        }
        .padding(28)
        .frame(maxWidth: .infinity)
    }
}
