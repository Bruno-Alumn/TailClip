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

    /// Pressing ⌘V in the app in front, for the clip that was chosen. macOS has to allow that:
    /// TailClip then stands under Accessibility in its privacy settings.
    @MainActor
    enum Paste {
        static var isAllowed: Bool { allowed() }
        static var allowed: () -> Bool = { CGPreflightPostEventAccess() }

        /// Puts TailClip in that list, and shows macOS's question the first time.
        static func ask() { CGRequestPostEventAccess() }

        /// Tests don't press keys.
        static var press: () -> Void = {
            // Of its own, so a Shift that is still held from ⇧Return doesn't count.
            let source = CGEventSource(stateID: .privateState)
            let key = keyCode(for: "v") ?? CGKeyCode(kVK_ANSI_V)
            for down in [true, false] {
                let e = CGEvent(keyboardEventSource: source, virtualKey: key, keyDown: down)
                e?.flags = .maskCommand
                e?.post(tap: .cgSessionEventTap)
            }
        }

        /// The key that types this character along with ⌘. It is another one on a Dvorak keyboard,
        /// and one that only types other letters, such as a Russian one, has it where the Latin
        /// one it goes with does.
        static func keyCode(for character: String) -> CGKeyCode? {
            guard let layout = TISCopyCurrentASCIICapableKeyboardLayoutInputSource()?.takeRetainedValue(),
                  let raw = TISGetInputSourceProperty(layout, kTISPropertyUnicodeKeyLayoutData) else { return nil }
            let data = Unmanaged<CFData>.fromOpaque(raw).takeUnretainedValue() as Data
            return data.withUnsafeBytes { bytes in
                guard let layout = bytes.bindMemory(to: UCKeyboardLayout.self).baseAddress else { return nil }
                return (0..<128).first { code in
                    var dead: UInt32 = 0, length = 0, typed = [UniChar](repeating: 0, count: 4)
                    let ok = UCKeyTranslate(layout, code, UInt16(kUCKeyActionDisplay), UInt32(cmdKey >> 8), UInt32(LMGetKbdType()), OptionBits(kUCKeyTranslateNoDeadKeysMask), &dead, 4, &length, &typed)
                    return ok == noErr && String(utf16CodeUnits: typed, count: length).lowercased() == character
                }
            }
        }
    }

    /// Has macOS call `QuickPanel.toggle` when these keys are pressed, in place of those chosen
    /// before. This needs no permission: the app hears of these keys only. Returns false if
    /// another app has them.
    @MainActor func register() -> Bool { Self.take(self) }

    /// Tests take no keys from the apps on this Mac.
    @MainActor static var take: (Shortcut) -> Bool = { keys in
        if let old = registered { UnregisterEventHotKey(old) }
        registered = nil
        guard keys != .off else { return true }
        if !listening {
            var pressed = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
            InstallEventHandler(GetApplicationEventTarget(), { _, _, _ in
                MainActor.assumeIsolated { QuickPanel.toggle(pastes: true) }
                return noErr
            }, 1, &pressed, nil, nil)
            listening = true
        }
        let id = EventHotKeyID(signature: 0x5443_4C50, id: 1) // "TCLP"
        return RegisterEventHotKey(UInt32(kVK_ANSI_V), UInt32(keys.modifiers), id, GetApplicationEventTarget(), 0, &registered) == noErr
    }
}
