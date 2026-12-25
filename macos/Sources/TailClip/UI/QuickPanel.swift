import AppKit
import Carbon.HIToolbox
import SwiftUI

/// The latest clips in the middle of the screen, opened with a shortcut from any app: arrow keys
/// and Return copy one again, and the app that was in use has the keyboard back. macOS has no
/// way to open the menu bar panel itself.
@MainActor
enum QuickPanel {
    private(set) static var panel: NSPanel?

    static func toggle(_ model: AppModel = .shared) {
        if panel != nil { return close() }
        guard model.phase == .running else { return WelcomeWindow.show() }
        let list = QuickList(model)
        list.done = { close() }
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

        override func keyDown(with event: NSEvent) {
            if list?.press(Int(event.keyCode)) != true { super.keyDown(with: event) }
        }

        override func performKeyEquivalent(with event: NSEvent) -> Bool {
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
    private(set) var selected = 0
    /// The panel's work is done.
    @ObservationIgnored var done: () -> Void = {}

    init(_ model: AppModel) { self.model = model }

    /// The latest clip and those before it.
    var clips: [AppModel.Recent] { (model.newest.map { [AppModel.Recent($0)] } ?? []) + model.recent }

    func select(_ i: Int) { selected = min(max(i, 0), max(clips.count - 1, 0)) }

    /// Returns false for a key that means nothing here.
    func press(_ key: Int) -> Bool {
        switch key {
        case kVK_DownArrow: select(selected + 1)
        case kVK_UpArrow: select(selected - 1)
        case kVK_Return, kVK_ANSI_KeypadEnter: choose(selected)
        case kVK_Escape: done()
        default: return false
        }
        return true
    }

    @discardableResult
    func choose(_ i: Int) -> Bool {
        let clips = clips
        guard clips.indices.contains(i) else { return false }
        select(i)
        if i == 0 {
            if model.canDownload { model.download(); return true }
            // Its image or file is still on its way.
            guard clips[0].kind == "text" || model.newestFile != nil else { return true }
            model.copyNewest()
            done()
        } else {
            model.copyAgain(clips[i].id)
            // An image or file may have to be fetched first: the row shows it.
            if clips[i].kind == "text" { done() }
        }
        return true
    }
}

struct QuickView: View {
    @Environment(AppModel.self) private var model
    var list: QuickList

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if list.clips.isEmpty {
                Text("Nothing copied yet").font(.system(size: 12.5)).foregroundStyle(.secondary).frame(maxWidth: .infinity).padding(.vertical, 18)
            }
            VStack(spacing: 0) {
                ForEach(Array(list.clips.enumerated()), id: \.element.id) { i, clip in
                    RecentRow(clip: clip, fetching: model.fetching == clip.id, arriving: i == 0 ? model.arriving : model.arrivingOlder[clip.id], selected: list.selected == i) { list.choose(i) }
                        .onHover { if $0 { list.select(i) } }
                        .help(i < 9 ? "Copy (⌘\(i + 1))" : "Copy")
                }
            }
            if let note = model.recentNote {
                Text(note).font(.system(size: 11)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true).padding(.horizontal, 8)
            }
            HStack(spacing: 12) {
                Text("↑↓ choose"); Text("↩ copy"); Text("esc close")
            }
            .font(.system(size: 10.5)).foregroundStyle(.secondary).padding(.horizontal, 8).padding(.bottom, 1).accessibilityHidden(true)
        }
        .padding(8)
        .frame(width: 400)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .onChange(of: model.fetching) { before, now in
            if before != nil, now == nil, model.recentNote == nil { list.done() }
        }
    }
}
