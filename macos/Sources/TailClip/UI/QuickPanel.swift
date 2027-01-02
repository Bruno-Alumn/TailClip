import AppKit
import Carbon.HIToolbox
import SwiftUI

/// The latest clips in the middle of the screen, opened with a shortcut from any app: arrow keys
/// or a few typed letters and Return copy one again, and the app that was in use has the keyboard back. macOS has no
/// way to open the menu bar panel itself.
@MainActor
enum QuickPanel {
    private(set) static var panel: NSPanel?

    /// With `pastes`, the app in front gets the clip that is chosen, if the user wants that.
    static func toggle(pastes: Bool = false) {
        let model = AppModel.shared
        if panel != nil { return close() }
        if model.keyIsLocked { return model.unlockKey() }
        guard model.phase == .running else { return WelcomeWindow.show() }
        let list = QuickList(model)
        list.done = { close() }
        list.pastes = pastes && model.pasteChosen && Shortcut.Paste.isAllowed
        let p = KeyPanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        p.list = list
        p.contentViewController = NSHostingController(rootView: QuickView(list: list).environment(model))
        p.title = "TailClip"
        p.level = .floating
        p.collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary]
        (p.isOpaque, p.backgroundColor, p.hasShadow) = (false, .clear, true)
        p.isReleasedWhenClosed = false
        p.setContentSize(p.contentViewController!.view.fittingSize)
        // On the screen that is looked at, a bit above the middle.
        let screen = NSScreen.screens.first { NSMouseInRect(NSEvent.mouseLocation, $0.frame, false) } ?? NSScreen.main
        if let on = screen?.visibleFrame {
            p.setFrameOrigin(NSPoint(x: on.midX - p.frame.width / 2, y: on.minY + (on.height - p.frame.height) * 0.62))
        }
        panel = p
        model.node?.lookNow()
        p.makeKeyAndOrderFront(nil)
    }

    static func close() {
        let p = panel
        (p as? KeyPanel)?.list?.isOpen = false
        panel = nil // First: closing takes the keyboard away, which closes it.
        p?.close()
    }

    /// Takes the keys. SwiftUI only passes them on to what has its focus.
    private final class KeyPanel: NSPanel {
        var list: QuickList?
        override var canBecomeKey: Bool { true }

        override func resignKey() {
            super.resignKey()
            QuickPanel.close()
        }

        /// Before the search field, which would move its cursor with the arrow keys. An input method
        /// that is composing a character needs them itself.
        override func sendEvent(_ event: NSEvent) {
            if event.type == .keyDown, (firstResponder as? NSTextView)?.hasMarkedText() != true,
               list?.press(Int(event.keyCode), shift: event.modifierFlags.contains(.shift)) == true { return }
            super.sendEvent(event)
        }

        override func performKeyEquivalent(with event: NSEvent) -> Bool {
            if event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command, event.charactersIgnoringModifiers == "p" { return list?.pin() ?? false }
            // While something is typed, it empties the field, as everywhere.
            if event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command, Int(event.keyCode) == kVK_Delete, list?.search.isEmpty == true { return list?.remove() ?? false }
            if event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command, let n = event.charactersIgnoringModifiers.flatMap({ Int($0) }) {
                return list?.choose(n - 1) ?? false
            }
            return super.performKeyEquivalent(with: event)
        }
    }
}

/// Which clip is chosen, and what the keys do.
@MainActor @Observable
final class QuickList {
    private let model: AppModel
    /// By its contents, so that it stays chosen when another one arrives above it, or it is unpinned. Nil is the first, whichever that is.
    private var chosen: String?
    /// Its row, or -1 if it is no longer in the list.
    var selected: Int { chosen.map { sha in clips.firstIndex { $0.sha == sha } ?? -1 } ?? 0 }
    /// What was typed to find a clip.
    var search = "" {
        didSet {
            guard search != oldValue else { return }
            chosen = nil
            keysTookOver()
        }
    }
    /// How many clips there were when the panel opened. It stays that tall while it is searched.
    let atFirst: Int
    /// Where the mouse was when a key was pressed last: the list moves under it then, and that
    /// doesn't choose what comes to lie there.
    @ObservationIgnored private var mouse = NSEvent.mouseLocation
    /// The panel's work is done.
    @ObservationIgnored var done: () -> Void = {}
    /// Whether the clip that is chosen is also pasted.
    @ObservationIgnored var pastes = false
    /// Someone who closed it while a file was fetched is doing something else by now.
    @ObservationIgnored var isOpen = true
    /// The latest clip's ID, if it was chosen before its image or file was here.
    private var early: String?
    /// Why nothing happened then.
    var note: String? { early != nil && early == model.newest?.id ? model.whyNotHere : nil }

    /// The chosen clip is on the clipboard.
    private func copied() {
        guard isOpen else { return }
        done()
        guard pastes, Shortcut.Paste.isAllowed else { return }
        // Once the app in front has the keyboard back.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { Shortcut.Paste.press() }
    }

    init(_ model: AppModel) {
        self.model = model
        atFirst = model.recent.count + 1
    }

    /// What was found last, and where: a key press asks for the list several times.
    @ObservationIgnored private var found: (search: String, all: [AppModel.Recent], clips: [AppModel.Recent])?

    /// The latest clip and those before it, or the ones that were searched for.
    var clips: [AppModel.Recent] {
        let all = (model.newestRow.map { [$0] } ?? []) + model.recent
        if search.allSatisfy(\.isWhitespace) { return all }
        if let found, found.search == search, found.all == all { return found.clips }
        let clips = model.find(search)
        found = (search, all, clips)
        return clips
    }

    func select(_ i: Int) {
        let clips = clips
        chosen = clips.isEmpty ? nil : clips[min(max(i, 0), clips.count - 1)].sha
    }

    /// The mouse is over this one now.
    func point(at i: Int) { if NSEvent.mouseLocation != mouse { select(i) } }

    private func keysTookOver() { mouse = NSEvent.mouseLocation }

    /// Returns false for a key that means nothing here. With `shift`, Return copies a text
    /// without its formatting.
    func press(_ key: Int, shift: Bool = false) -> Bool {
        keysTookOver()
        switch key {
        case kVK_DownArrow: select(selected + 1)
        case kVK_UpArrow: select(selected - 1)
        case kVK_Return, kVK_ANSI_KeypadEnter: choose(selected, plain: shift)
        case kVK_Escape: if search.isEmpty { done() } else { search = "" }
        default: return false
        }
        return true
    }

    /// Pins the chosen text, or unpins it. It stays chosen where it goes.
    func pin() -> Bool {
        let clips = clips, i = selected
        guard clips.indices.contains(i), clips[i].canPin else { return false }
        select(i)
        model.togglePin(clips[i].id)
        announce(clips[i].pinned ? "Unpinned" : "Pinned")
        return true
    }

    /// Takes the chosen clip off the list. The next one is chosen then, or the one above the last.
    func remove(_ clip: AppModel.Recent? = nil) -> Bool {
        let clips = clips, i = clip.map { c in clips.firstIndex { $0.id == c.id } ?? -1 } ?? selected
        guard clips.indices.contains(i), model.canRemove(clips[i]) else { return false }
        if clips.count > 1 { select(i + 1 < clips.count ? i + 1 : i - 1) } else { chosen = nil }
        if model.fetching == clips[i].id { calledOff = clips[i].id }
        model.removeRecent(clips[i])
        announce("Removed")
        return true
    }

    /// The one that was removed while it was fetched.
    @ObservationIgnored private var calledOff: AppModel.Recent.ID?

    /// An older image or file is no longer on its way. Nothing was copied if it was removed.
    func fetched(_ before: AppModel.Recent.ID?, _ now: AppModel.Recent.ID?) {
        guard let before, now == nil else { return }
        defer { calledOff = nil }
        if model.recentNote == nil, calledOff != before { done() }
    }

    @discardableResult
    func choose(_ i: Int, plain: Bool = false) -> Bool {
        let clips = clips
        guard clips.indices.contains(i) else { return false }
        select(i)
        if clips[i].id == model.newest?.id {
            guard clips[i].kind == "text" || model.newestFile != nil else {
                early = clips[i].id
                model.download()
                return true
            }
            model.copyNewest(plain: plain) { [weak self] in self?.copied() }
        } else {
            // An image or file may have to be fetched first: the row shows it.
            model.copyAgain(clips[i].id, plain: plain) { [weak self] in self?.copied() }
        }
        return true
    }
}

struct QuickView: View {
    @Environment(AppModel.self) private var model
    @Bindable var list: QuickList
    @FocusState private var searching: Bool

    /// The keyboard stays in the search field, so VoiceOver has to be told what Return would copy.
    private func say(_ clip: AppModel.Recent?) {
        AccessibilityNotification.Announcement(clip.map { "\($0.line), from \($0.from)" } ?? "Nothing found").post()
    }

    /// Scrolls to a row, once the list has it: one that has just changed doesn't find a row that
    /// wasn't in view.
    private func show(_ clip: AppModel.Recent, in view: ScrollViewProxy) { DispatchQueue.main.async { view.scrollTo(clip.id) } }

    private struct Chosen: Equatable {
        var search: String
        var row: Int
    }

    /// How many rows are in view. Half a row more shows that there are others below.
    private static let most = 9.5

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            let clips = list.clips, selected = list.selected
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").font(.system(size: 12)).foregroundStyle(.secondary).frame(width: 16).accessibilityHidden(true)
                TextField("Type to find a clip", text: $list.search).textFieldStyle(.plain).font(.system(size: 13)).focused($searching)
            }
            .padding(.horizontal, 8).padding(.top, 3).padding(.bottom, 1)
            Divider()
            ScrollViewReader { view in
                ScrollView {
                    if clips.isEmpty {
                        Text(list.search.isEmpty ? "Nothing copied yet" : "Nothing found").font(.system(size: 12.5)).foregroundStyle(.secondary).frame(maxWidth: .infinity, minHeight: RecentRow.height)
                    }
                    // Only the rows in view are made.
                    LazyVStack(spacing: 0) {
                        ForEach(Array(clips.enumerated()), id: \.element.id) { i, clip in
                            RecentRow(clip: clip, fetching: model.fetching == clip.id, arriving: clip.id == model.newest?.id ? model.arriving : model.arrivingOlder[clip.id], selected: selected == i, pin: { model.togglePin(clip.id) }, remove: model.canRemove(clip) ? { _ = list.remove(clip) } : nil) { list.choose(i) }
                                .onHover { if $0 { list.point(at: i) } }
                                .help(i < 9 ? "Copy (⌘\(i + 1))" : "Copy")
                        }
                    }
                }
                .scrollBounceBehavior(.basedOnSize)
                .frame(height: RecentRow.height * min(CGFloat(list.atFirst), Self.most))
                // Together: what is typed also changes which one is chosen, and it is said once.
                .onChange(of: Chosen(search: list.search, row: selected)) { was, now in
                    guard clips.indices.contains(now.row) else {
                        if was.search != now.search { say(nil) }
                        return
                    }
                    if was.row != now.row { show(clips[now.row], in: view) }
                    say(clips[now.row])
                }
            }
            if let note = model.recentNote ?? list.note {
                Text(note).font(.system(size: 11)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true).padding(.horizontal, 8)
            }
            HStack(spacing: 12) {
                Text("↑↓ choose"); Text(list.pastes ? "↩ paste" : "↩ copy"); Text(list.pastes ? "⇧↩ paste as plain text" : "⇧↩ copy as plain text"); Text("⌘P pin"); Text("esc close")
            }
            .font(.system(size: 10.5)).foregroundStyle(.secondary).padding(.horizontal, 8).padding(.bottom, 1).accessibilityHidden(true)
        }
        .padding(8)
        .frame(width: 400)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .onAppear {
            searching = true
            if let first = list.clips.first { say(first) }
        }
        .onChange(of: model.recentNote ?? list.note) { announce($1) }
        .onChange(of: model.fetching) { list.fetched($0, $1) }
    }
}
