import Carbon.HIToolbox
import Foundation

/// The keys that open the recent clips from any app. A few to choose from, so that there is one
/// that no other app uses.
enum Shortcut: String, CaseIterable, Identifiable {
    case off, controlCommand, controlOption, controlOptionCommand

    var id: Self { self }

    var label: String {
        switch self {
        case .off: return "Off"
        case .controlCommand: return "⌃⌘V"
        case .controlOption: return "⌃⌥V"
        case .controlOptionCommand: return "⌃⌥⌘V"
        }
    }

    private var modifiers: Int {
        switch self {
        case .off: return 0
        case .controlCommand: return controlKey | cmdKey
        case .controlOption: return controlKey | optionKey
        case .controlOptionCommand: return controlKey | optionKey | cmdKey
        }
    }

    @MainActor private static var registered: EventHotKeyRef?
    @MainActor private static var listening = false

    /// Has macOS call `QuickPanel.toggle` when these keys are pressed, in place of those chosen
    /// before. This needs no permission: the app hears of these keys only. Returns false if
    /// another app has them.
    @MainActor func register() -> Bool {
        if let old = Self.registered { UnregisterEventHotKey(old) }
        Self.registered = nil
        guard self != .off else { return true }
        if !Self.listening {
            var pressed = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
            InstallEventHandler(GetApplicationEventTarget(), { _, _, _ in
                MainActor.assumeIsolated { QuickPanel.toggle() }
                return noErr
            }, 1, &pressed, nil, nil)
            Self.listening = true
        }
        let id = EventHotKeyID(signature: 0x5443_4C50, id: 1) // "TCLP"
        return RegisterEventHotKey(UInt32(kVK_ANSI_V), UInt32(modifiers), id, GetApplicationEventTarget(), 0, &Self.registered) == noErr
    }
}
