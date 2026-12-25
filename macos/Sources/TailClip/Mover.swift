import AppKit

/// Puts TailClip in Applications when it was opened from its disk image or a download. From
/// there it can't open at login or update itself, and it is gone once the image is ejected.
struct Mover {
    var app: URL
    /// The Applications folder it belongs in.
    var folder: URL

    var target: URL { folder.appendingPathComponent("TailClip.app") }

    /// To replace names the version that is there; none if that one is damaged.
    enum Offer: Equatable { case move, replace(String?), open }

    enum Problem: Error { case copy, stillOpen }

    /// For the app that is running, if it is only here for now. An app that someone keeps on
    /// another disk is not: that can be written to.
    static func own() -> Mover? {
        let app = Bundle.main.bundleURL
        guard app.pathExtension == "app", AppModel.isPassing(app.path),
              (try? app.resourceValues(forKeys: [.volumeIsReadOnlyKey]))?.volumeIsReadOnly == true else { return nil }
        return folder(of: folders).map { Mover(app: app, folder: $0) }
    }

    /// The one for everybody, and the user's own. Asked for together, they come the other way round.
    static var folders: [URL] {
        [.localDomainMask, .userDomainMask].flatMap { FileManager.default.urls(for: .applicationDirectory, in: $0) }
    }

    /// Where TailClip is already, or else the first that this user can change: only an
    /// administrator can put something in the Applications folder that everyone shares. The last
    /// one is made if it isn't there.
    static func folder(of all: [URL]) -> URL? {
        let fm = FileManager.default
        return all.first { fm.fileExists(atPath: $0.appendingPathComponent("TailClip.app").path) } ?? all.first { fm.isWritableFile(atPath: $0.path) } ?? all.last
    }

    /// What to ask, by the version that is there already.
    static func offer(here: String, there: String) -> Offer {
        there.compare(here, options: .numeric) == .orderedAscending ? .replace(there) : .open
    }

    var offer: Offer {
        guard FileManager.default.fileExists(atPath: target.path) else { return .move }
        let version = NSDictionary(contentsOf: target.appendingPathComponent("Contents/Info.plist"))?["CFBundleShortVersionString"] as? String
        // One that is broken wouldn't open, and this one would be gone by then.
        var code: SecStaticCode?
        guard let version, SecStaticCodeCreateWithPath(target as CFURL, [], &code) == errSecSuccess, let code,
              SecStaticCodeCheckValidity(code, [], nil) == errSecSuccess else { return .replace(nil) }
        return Self.offer(here: appVersion, there: version)
    }

    /// Asks, and returns if TailClip is to go on from where it is.
    @MainActor func ask() {
        let offer = offer
        let a = NSAlert()
        switch offer {
        case .move:
            a.messageText = "Move TailClip to Applications?"
            a.informativeText = "From here it can’t open at login or update itself."
            a.addButton(withTitle: "Move to Applications")
        case .replace(let old):
            a.messageText = "Replace the TailClip in Applications?"
            a.informativeText = old.map { "This one is \(appVersion), and the one in Applications is \($0)." } ?? "The one in Applications is damaged."
            a.addButton(withTitle: "Replace")
        case .open:
            a.messageText = "TailClip is already in Applications"
            a.informativeText = "Open it from there. This copy can’t open at login or update itself."
            a.addButton(withTitle: "Open It")
        }
        a.addButton(withTitle: "Not Now")
        NSApp.activate(ignoringOtherApps: true)
        guard a.runModal() == .alertFirstButtonReturn, let problem = go(offer) else { return }
        let sorry = NSAlert()
        sorry.messageText = "TailClip couldn’t be moved"
        sorry.informativeText = problem == .stillOpen ? "Another TailClip is open. Quit it, and open this one again." : "Quit it, and drag it to Applications in Finder."
        sorry.runModal()
    }

    /// Goes on from Applications: without a problem, this process is ending.
    @MainActor func go(_ offer: Offer) -> Problem? {
        if offer != .open {
            do { try put { try Self.endOthers() } } catch {
                Log.info("couldn't move to \(folder.path): \(error)")
                return error as? Problem ?? .copy
            }
        }
        return Updater.restart(as: target) ? nil : .copy
    }

    /// The one that is replaced would keep the port, and the menu bar would have two.
    @MainActor private static func endOthers() throws {
        let others = NSRunningApplication.runningApplications(withBundleIdentifier: Bundle.main.bundleIdentifier ?? "").filter { $0 != .current }
        others.forEach { $0.terminate() }
        let until = Date(timeIntervalSinceNow: 5)
        while others.contains(where: { !$0.isTerminated }) {
            if Date() > until { throw Problem.stillOpen }
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        }
    }

    /// Copies the app to where it belongs. What is there stays until the copy is complete;
    /// `ready` is called then, and can still stop it.
    func put(ready: () throws -> Void = {}) throws {
        let fm = FileManager.default
        try fm.createDirectory(at: folder, withIntermediateDirectories: true)
        guard fm.isWritableFile(atPath: folder.path) else { throw Problem.copy }
        // On the same disk, so that the last step is a rename.
        let work = try fm.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: folder, create: true)
        defer { try? fm.removeItem(at: work) }
        let new = work.appendingPathComponent("TailClip.app")
        try fm.copyItem(at: app, to: new)
        // The user has already let macOS open this app. With the mark of a download, macOS would
        // ask again, and run even the one in Applications from a read-only copy.
        let files = fm.enumerator(at: new, includingPropertiesForKeys: nil)?.compactMap { $0 as? URL } ?? []
        for file in [new] + files { removexattr(file.path, "com.apple.quarantine", XATTR_NOFOLLOW) }
        try ready()
        if fm.fileExists(atPath: target.path) { _ = try fm.replaceItemAt(target, withItemAt: new) } else { try fm.moveItem(at: new, to: target) }
    }
}
