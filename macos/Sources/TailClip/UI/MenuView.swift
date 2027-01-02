import AppKit
import SwiftUI

/// The panel that opens from the menu bar icon: the newest clip, what needs attention, and a few actions.
struct MenuView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openSettings) private var openSettings
    @State private var copiedNewest = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider().padding(.horizontal, 12)
            VStack(alignment: .leading, spacing: 10) {
                if model.keyIsLocked {
                    locked
                } else if model.phase == .welcome {
                    welcome
                } else {
                    notices
                    newestCard
                    notSent
                    if !model.recent.isEmpty { recentList }
                }
            }
            .padding(12)
            Divider().padding(.horizontal, 12)
            actions.padding(.vertical, 6)
        }
        .frame(width: 320)
        .onAppear { model.node?.lookNow() }
        .onChange(of: model.recentNote) { announce($1) }
        .onChange(of: model.notSent) { announce($1) }
        .onChange(of: model.newest?.id) { copiedNewest = false }
    }

    // MARK: header

    private var header: some View {
        HStack(spacing: 8) {
            Image(nsImage: menuBarIcon).renderingMode(.template).foregroundStyle(.secondary).accessibilityHidden(true)
            Text("TailClip").font(.system(size: 13, weight: .semibold))
            Spacer()
            if model.phase == .running {
                HStack(spacing: 6) {
                    StatusDot(color: statusColor)
                    Text(statusText).font(.system(size: 11.5)).foregroundStyle(.secondary)
                }
                .help(statusHelp)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
    }

    private var statusColor: Color {
        if model.paused { return .orange }
        if !model.listening { return .red }
        return model.onlinePeers.isEmpty ? .secondary : .green
    }

    private var statusText: String {
        if model.paused { return "Paused" }
        if !model.listening { return model.portTaken ? "Can’t receive" : model.tailscaleInstalled ? "Tailscale is off" : "No Tailscale" }
        let n = model.onlinePeers.count
        if n == 0 { return model.peers.isEmpty ? "No other devices" : "No devices online" }
        return n == 1 ? "1 device" : "\(n) devices"
    }

    private var statusHelp: String {
        model.onlinePeers.map(\.info.name).joined(separator: ", ")
    }

    // MARK: content

    private var locked: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("TailClip can’t read its key").font(.system(size: 13, weight: .semibold))
            Text("macOS didn’t hand over the key of your group from the Keychain, so nothing is synced. Try again and allow it, or set TailClip up anew.")
                .font(.system(size: 12)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                Button("Try Again") { model.unlockKey() }.buttonStyle(.borderedProminent)
                Button("Set Up Anew…") { WelcomeWindow.show() }
            }
            .controlSize(.regular).padding(.top, 2)
        }
    }

    private var welcome: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Set up TailClip").font(.system(size: 13, weight: .semibold))
            Text("Copy on one device, paste on another, over your own Tailscale network.")
                .font(.system(size: 12)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            Button("Get Started…") { WelcomeWindow.show() }
                .buttonStyle(.borderedProminent).controlSize(.regular).padding(.top, 2)
        }
    }

    @ViewBuilder private var notices: some View {
        ConnectionNotice()
        if model.access != .allowed {
            Notice(symbol: "doc.on.clipboard", title: "Allow clipboard access",
                   message: "macOS asks before apps read what you copy. Set TailClip to Always Allow so it can send your copies.",
                   action: "Open Privacy Settings", tint: .orange) { model.openClipboardSettings() }
        }
        if let u = model.update {
            Notice(symbol: "arrow.down.circle", title: "TailClip \(u.version) is available",
                   message: model.updateByHand ? "Download it and drag it to Applications to update." : model.updateNote ?? "It takes a few seconds, and your settings stay as they are.",
                   action: model.updateAction) { model.installUpdate() }
                .disabled(model.updating)
        }
    }

    @ViewBuilder private var notSent: some View {
        if let why = model.notSent {
            Text(why).font(.system(size: 11.5)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true).padding(.horizontal, 11)
        }
    }

    @ViewBuilder private var newestCard: some View {
        if let c = model.newest {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("Latest").font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary).accessibilityAddTraits(.isHeader)
                    Spacer()
                    FromLine(from: c.originName, rest: "\(relativeTime(c.created))\(model.leftOut(of: c))").font(.system(size: 11)).foregroundStyle(.secondary)
                }
                if c.isText {
                    // Laying out megabytes of text to show six lines would freeze the app.
                    Text(Clip.start(of: c.text ?? "", 1000)).font(.system(size: 12.5)).lineLimit(6).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                } else {
                    HStack(spacing: 10) {
                        thumb(c).frame(width: 44, height: 44).clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        VStack(alignment: .leading, spacing: 2) {
                            Text(c.title ?? "File").font(.system(size: 12.5, weight: .medium)).lineLimit(1).truncationMode(.middle)
                            Text(size(of: c)).font(.system(size: 11)).monospacedDigit().foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                            if let percent = model.arriving {
                                ProgressView(value: Double(percent), total: 100).controlSize(.small).accessibilityLabel("Receiving")
                            }
                        }
                    }
                }
                HStack {
                    Spacer()
                    if !c.isText, model.newestFile != nil {
                        Button("Show in Finder") { model.revealNewest() }.controlSize(.small)
                    }
                    if RecentClips.canPin(c) {
                        Button(model.newestPinned ? "Unpin" : "Pin") { model.togglePin(c.id) }.controlSize(.small)
                            .help(model.newestPinned ? "Take it off the top of the list" : "Keep it at the top of the list, also after a restart")
                    }
                    if c.link != nil {
                        Button("Open Link") { model.openLink() }.controlSize(.small)
                    }
                    if model.canDownload {
                        Button("Download") { model.download() }.controlSize(.small).keyboardShortcut(.defaultAction)
                    } else {
                        // An image or file can only be copied once it has arrived here.
                        Button(copiedNewest ? "Copied" : c.isText ? "Copy" : (c.items ?? 1) > 1 ? "Copy Files" : "Copy File") {
                            model.copyNewest {
                                copiedNewest = true
                                announce("Copied")
                            }
                        }.controlSize(.small).keyboardShortcut(.defaultAction)
                            .disabled(!c.isText && model.newestFile == nil)
                            .task(id: copiedNewest) {
                                guard copiedNewest, (try? await Task.sleep(for: .seconds(1.5))) != nil else { return }
                                copiedNewest = false
                            }
                    }
                }
            }
            .padding(11)
            .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.primary.opacity(0.045)))
        } else {
            VStack(spacing: 4) {
                Image(systemName: "doc.on.clipboard").font(.system(size: 20, weight: .light)).foregroundStyle(.tertiary).accessibilityHidden(true)
                Text("Nothing copied yet").font(.system(size: 12, weight: .medium))
                Text("Copy something on any of your devices.").font(.system(size: 11)).foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 14)
        }
    }

    /// A file's size, and what keeps it from being here.
    private func size(of c: Clip) -> String {
        let size = fileSize(c.size)
        if let percent = model.arriving { return "\(percent)% of \(size)" }
        return model.whyNotHere.map { "\(size) · \($0)" } ?? size
    }

    private var recentList: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text("Recent").font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary).accessibilityAddTraits(.isHeader)
                Spacer()
                Button("Clear") { model.clearRecent() }.buttonStyle(.link).font(.system(size: 11))
                    .help("Forgets all but the latest clip and what is pinned on this Mac")
                    .accessibilityLabel("Clear recent clips")
            }
            .padding(.horizontal, 2)
            // Half a row shows that there is more to scroll to.
            ScrollView {
                VStack(spacing: 0) {
                    let clips = Array(model.recent.enumerated())
                    // Those with a shortcut have to be there for it to work. The others are made when they
                    // come into view.
                    ForEach(clips.prefix(9), id: \.element.id) { i, clip in
                        row(clip).keyboardShortcut(KeyEquivalent(Character("\(i + 1)"))).help("Copy again (⌘\(i + 1))")
                    }
                    if clips.count > 9 {
                        LazyVStack(spacing: 0) {
                            ForEach(clips.dropFirst(9), id: \.element.id) { _, clip in row(clip).help("Copy again") }
                        }
                    }
                }
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(height: RecentRow.height * min(CGFloat(model.recent.count), 4.5))
            // In line with the menu items below.
            .padding(.horizontal, -6)
            if let note = model.recentNote {
                Text(note).font(.system(size: 11)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true).padding(.horizontal, 2)
            }
        }
    }

    private func row(_ clip: AppModel.Recent) -> RecentRow {
        RecentRow(clip: clip, fetching: model.fetching == clip.id, arriving: model.arrivingOlder[clip.id], pin: { model.togglePin(clip.id) }, remove: model.canRemove(clip) ? { model.removeRecent(clip) } : nil) { model.copyAgain(clip.id) }
    }

    @ViewBuilder private func thumb(_ c: Clip) -> some View {
        if c.isImage, let f = model.newestFile {
            Thumbnail(file: f)
        } else {
            ZStack {
                Color.primary.opacity(0.06)
                Image(systemName: c.isImage ? "photo" : "doc").font(.system(size: 17)).foregroundStyle(.secondary)
            }
        }
    }

    // MARK: actions

    private var actions: some View {
        VStack(spacing: 0) {
            if model.phase == .running {
                MenuRow(title: model.paused ? "Resume Syncing" : "Pause Syncing", symbol: model.paused ? "play" : "pause") { model.paused.toggle() }
                MenuRow(title: "Add a Device…", symbol: "plus") { openSettingsTab("devices") }
            }
            MenuRow(title: "Settings…", symbol: "gearshape", shortcut: ",") { openSettingsTab("general") }
            MenuRow(title: "Quit TailClip", symbol: "power", shortcut: "q") { NSApp.terminate(nil) }
        }
        .padding(.horizontal, 6)
    }

    private func openSettingsTab(_ tab: String) {
        Storage.settings.set(tab, forKey: "settingsTab")
        openSettings()
        NSApp.activate(ignoringOtherApps: true)
    }
}

/// Where a clip is from, and when or how far along. Only the device's name is cut short.
struct FromLine: View {
    var from: String
    var rest: String

    var body: some View {
        HStack(spacing: 0) {
            Text(from).lineLimit(1)
            Text(" · \(rest)").lineLimit(1).layoutPriority(1)
        }
        .accessibilityElement(children: .combine)
    }
}

/// An older clip. A click copies it again.
struct RecentRow: View {
    static let height: CGFloat = 36
    private static let pictureSize: CGFloat = 28
    @Environment(AppModel.self) private var model
    var clip: AppModel.Recent
    var fetching: Bool
    /// How much of its file is here, in percent, while it is on its way.
    var arriving: Int?
    /// Chosen with the keyboard, where that is possible. The mouse then moves the choice.
    var selected: Bool?
    var pin: () -> Void
    /// Nil if it can't be taken off the list.
    var remove: (() -> Void)?
    var perform: () -> Void
    @State private var pointed = false
    @FocusState private var focused: Bool
    private var hover: Bool { selected ?? (pointed || focused) }
    /// What a picture looks like, once that is known.
    private var picture: CGImage? { clip.kind == "image" ? model.pictures[clip.sha] : nil }

    private var symbol: String {
        switch clip.kind {
        case "text": return "text.alignleft"
        case "image": return "photo"
        default: return "doc"
        }
    }

    var body: some View {
        Button(action: perform) {
            HStack(spacing: 8) {
                Image(systemName: symbol).font(.system(size: 12)).frame(width: 16).foregroundStyle(hover ? .white : .secondary)
                VStack(alignment: .leading, spacing: 1) {
                    Text(clip.line).font(.system(size: 12.5)).lineLimit(1).truncationMode(clip.kind == "text" ? .tail : .middle)
                    FromLine(from: clip.from, rest: arriving.map { "\($0)% received" } ?? relativeTime(clip.created)).font(.system(size: 10.5))
                        .foregroundStyle(hover ? .white.opacity(0.9) : .secondary)
                }
                Spacer(minLength: 0)
                if fetching {
                    ProgressView().controlSize(.mini)
                } else if hover, remove == nil {
                    Image(systemName: "doc.on.doc").font(.system(size: 11)).foregroundStyle(.white)
                }
            }
            .foregroundStyle(hover ? .white : .primary)
            .padding(.leading, 8)
            .padding(.trailing, 8 + (clip.canPin ? 22 : 0) + (picture != nil ? Self.pictureSize + 4 : 0) + (hover && remove != nil ? 22 : 0))
            .frame(height: Self.height)
            .background(RoundedRectangle(cornerRadius: 5, style: .continuous).fill(hover ? Color.selection : .clear))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focused($focused)
        .accessibilityLabel("\(clip.pinned ? "Pinned: " : "")\(clip.line), from \(clip.from), \(relativeTime(clip.created))")
        .accessibilityValue(arriving.map { "\($0)% received" } ?? (fetching ? "Fetching" : ""))
        .accessibilityHint("Copies it again, here and on your other devices")
        .accessibilityAddTraits(selected == true ? .isSelected : [])
        .accessibilityActions {
            if clip.canPin { Button(clip.pinned ? "Unpin" : "Pin", action: pin) }
            if let remove { Button("Remove from the list", action: remove) }
        }
        .overlay(alignment: .trailing) {
            HStack(spacing: 0) {
                if hover, let remove {
                    button("xmark", "Remove from the list", remove).help("Remove from the list on this Mac")
                }
                if clip.canPin, clip.pinned || hover {
                    button(clip.pinned ? "pin.fill" : "pin", clip.pinned ? "Unpin" : "Pin", pin)
                        .help(clip.pinned ? "Unpin" : "Pin: keep it in the list, also after a restart")
                }
                if let picture { small(picture) }
            }
            .padding(.trailing, 2)
            // The row has these as actions, which say the same once.
            .accessibilityHidden(true)
        }
        .onHover { pointed = $0 }
        .task(id: model.canShow(clip)) { await model.makePicture(of: clip) }
    }

    private func small(_ picture: CGImage) -> some View {
        let shape = RoundedRectangle(cornerRadius: 5, style: .continuous)
        return Image(decorative: picture, scale: 2).resizable().scaledToFill()
            .frame(width: Self.pictureSize, height: Self.pictureSize).clipShape(shape)
            // Or a white page would have no edge.
            .overlay { shape.strokeBorder(Color.primary.opacity(0.15), lineWidth: 0.5) }
            .padding(.leading, 2).padding(.trailing, 4)
            .allowsHitTesting(false)
    }

    private func button(_ symbol: String, _ label: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 11)).foregroundStyle(hover ? .white : .secondary)
                .frame(width: 24, height: Self.height).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
    }
}

/// A full-width row that highlights on hover, like a menu item.
struct MenuRow: View {
    var title: String
    var symbol: String
    /// Together with ⌘.
    var shortcut: KeyEquivalent? = nil
    var perform: () -> Void
    @State private var pointed = false
    @FocusState private var focused: Bool
    private var hover: Bool { pointed || focused }

    var body: some View {
        Button(action: perform) {
            HStack(spacing: 8) {
                Image(systemName: symbol).font(.system(size: 12)).frame(width: 16).foregroundStyle(hover ? .white : .secondary).accessibilityHidden(true)
                Text(title).font(.system(size: 13))
                Spacer()
                if let shortcut {
                    Text("⌘\(shortcut.character.uppercased())").font(.system(size: 12)).foregroundStyle(hover ? .white.opacity(0.9) : .secondary).accessibilityHidden(true)
                }
            }
            .foregroundStyle(hover ? .white : .primary)
            .padding(.horizontal, 8)
            .padding(.vertical, 4.5)
            .background(RoundedRectangle(cornerRadius: 5, style: .continuous).fill(hover ? Color.selection : .clear))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focused($focused)
        .keyboardShortcut(shortcut.map { KeyboardShortcut($0) })
        .onHover { pointed = $0 }
    }
}
