import Foundation
@testable import TailClip

/// Settings and shortcuts of a test's own. Nothing is written to the settings that every project's
/// tests share on this Mac, and no keys are taken from its apps.
@MainActor
final class OwnSettings {
    private let before = (settings: Storage.settings, take: Shortcut.take)
    private let name: String
    /// The shortcuts that were asked for, and whether another app has them.
    private(set) var asked: [Shortcut] = []
    var areTaken = false

    /// They are kept in `dir`, which goes after the test.
    init(in dir: URL) {
        name = dir.appendingPathComponent("settings").path
        Storage.settings = UserDefaults(suiteName: name)!
        Shortcut.take = { [unowned self] in
            asked.append($0)
            return !areTaken
        }
    }

    func giveBack() {
        Storage.settings.removePersistentDomain(forName: name)
        (Storage.settings, Shortcut.take) = before
    }
}
