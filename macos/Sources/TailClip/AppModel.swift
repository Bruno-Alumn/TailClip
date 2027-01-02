import AppKit
import Observation
import ServiceManagement
import UniformTypeIdentifiers
import UserNotifications

/// The app's state and the glue between the clipboard, the peer node and the hub bridge.
@MainActor
@Observable
final class AppModel {
    /// Ephemeral preferences suite used by `--snapshot`, removed before exiting.
    static let snapshotSuite = "tailclip-snapshot-\(ProcessInfo.processInfo.processIdentifier)"

    /// Drawing the screens needs no group, and mustn't ask the Keychain or read this Mac's settings.
    static let shared: AppModel = {
        if CommandLine.arguments.contains("--snapshot") {
            if let own = UserDefaults(suiteName: snapshotSuite) {
                own.removePersistentDomain(forName: snapshotSuite)
                Storage.settings = own
            }
            return AppModel(phase: .running)
        }
        return AppModel(phase: nil)
    }()

    enum Phase { case welcome, running }

    /// An older clip as the list shows it: one line, never the whole text.
    struct Recent: Identifiable, Equatable {
        var id: String
        var sha: String
        var kind: String
        var line: String
        var from: String
        var created: Date
        /// It stays in the list, above the others.
        var pinned: Bool
        var canPin: Bool

        init(_ c: Clip, pinned: Bool = false) {
            (id, sha, kind, line, from, created) = (c.id, c.sha256, c.kind, c.line, c.originName, c.created)
            (self.pinned, canPin) = (pinned, RecentClips.canPin(c))
        }
    }

    private(set) var phase: Phase = .welcome
    /// This Mac is in a group, but macOS didn't let TailClip read its key.
    private(set) var keyIsLocked = false
    private(set) var peers: [Node.PeerState] = []
    private(set) var newest: Clip?
    /// The newest clip's image or file, once it is on this Mac.
    private(set) var newestFiles: [URL] = []
    var newestFile: URL? { newestFiles.first }
    /// The clips before the newest one, for the panel's list.
    private(set) var recent: [Recent] = []
    private(set) var newestPinned = false
    /// The rows made so far, by the clip's ID. Making one takes a moment: it reads a date.
    @ObservationIgnored private var rows: [Clip.ID: Recent] = [:]
    /// The older image or file that is on its way back to the clipboard.
    private(set) var fetching: Recent.ID?
    /// How much of the latest clip's file is here, in percent, while a large one is on its way.
    private(set) var arriving: Int?
    /// The same for an older clip.
    private(set) var arrivingOlder: [Recent.ID: Int] = [:]
    /// The large file that was asked for last.
    private(set) var askedFor: AskedFor?
    struct AskedFor: Equatable {
        var sha: String
        /// There is no space for it. Otherwise it is on its way.
        var noRoom = false
    }
    /// What went wrong with the last click in that list.
    private(set) var recentNote: String?
    private(set) var listening = false
    /// Tailscale is on, but something else listens where TailClip would.
    var portTaken = false
    private(set) var tailscaleInstalled = Tailnet.cli != nil
    var tailscaleOff: Bool { !listening && !portTaken }
    private(set) var hubConnected = false
    private(set) var hubAddress: String?
    private(set) var access = PasteboardWatcher.Access.notAsked
    private(set) var update: Release?
    private(set) var updating = false
    /// The update couldn't be installed, so it is offered as a download.
    private(set) var updateByHand = false
    private(set) var checkingUpdate = false
    private(set) var updateNote: String?
    var paused: Bool {
        didSet {
            Storage.settings.set(paused, forKey: "paused")
            // What gets copied while paused isn't seen, so the last clip may be gone from the clipboard.
            if paused { (lastSha, awaited) = ("", nil) }
            watch()
            node?.fetchesFiles = fetchesFiles
        }
    }
    var syncFiles: Bool {
        didSet {
            Storage.settings.set(syncFiles, forKey: "syncFiles")
            node?.fetchesFiles = fetchesFiles
        }
    }
    private var fetchesFiles: Bool { syncFiles && !paused }
    /// Apps whose copies stay on this Mac.
    private(set) var silentApps: [PasteboardWatcher.Source] {
        didSet { Storage.settings.set(try? JSONEncoder().encode(silentApps), forKey: "silentApps") }
    }
    /// Apps that something was copied in since TailClip started, the latest first.
    private var usedApps: [PasteboardWatcher.Source] = []
    /// Those to choose from in Settings, by name.
    var apps: [PasteboardWatcher.Source] {
        (silentApps + usedApps.filter { !isSilent($0) }).sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }
    func isSilent(_ app: PasteboardWatcher.Source) -> Bool { silentApps.contains { $0.id == app.id } }
    func setSends(_ sends: Bool, from app: PasteboardWatcher.Source) {
        silentApps.removeAll { $0.id == app.id }
        // It stays in the list either way, for a second thought.
        if sends { used(app) } else { silentApps.append(app) }
    }
    private func used(_ app: PasteboardWatcher.Source) {
        guard usedApps.first != app else { return }
        usedApps = Array(([app] + usedApps.filter { $0.id != app.id }).prefix(8))
    }

    /// Something was copied in this app. Whether to read it.
    private func copied(in app: PasteboardWatcher.Source) -> Bool {
        guard let app = silentApps.first(where: { $0.id == app.id }) else { used(app); return true }
        copies += 1
        keptHere()
        notSent = "What you copied last stays on this Mac: you turned off sending from \(app.name)."
        return false
    }

    /// Install updates without being asked, while nobody uses the Mac.
    var autoUpdate: Bool {
        didSet {
            Storage.settings.set(autoUpdate, forKey: "autoUpdate")
            watchForQuiet()
        }
    }
    /// Opens the recent clips from any app.
    var shortcut: Shortcut {
        didSet {
            Storage.settings.set(shortcut.rawValue, forKey: "shortcut")
            shortcutTaken = !shortcut.register()
        }
    }
    /// Pastes the clip that is chosen there into the app those keys were pressed in.
    var pasteChosen: Bool {
        didSet {
            Storage.settings.set(pasteChosen, forKey: "pasteChosen")
            if pasteChosen, !oldValue, !Shortcut.Paste.isAllowed { Shortcut.Paste.ask() }
            mayPaste = Shortcut.Paste.isAllowed
        }
    }
    /// Whether macOS lets TailClip do that.
    private(set) var mayPaste = Shortcut.Paste.isAllowed
    /// Another app has those keys.
    private(set) var shortcutTaken = false
    var deviceName: String {
        didSet {
            Storage.settings.set(deviceName, forKey: "deviceName")
            node?.rename(deviceName)
        }
    }

    private(set) var node: Node?
    private(set) var hub: HubBridge?
    private let watcher: PasteboardWatcher
    private var updateTimer: Timer?
    /// Not kept for the next start: what was found then would be forgotten, and not looked for.
    private var updateChecked: Date?
    /// Runs while an update waits to install itself.
    private var quietTimer: Timer?
    /// When an update last couldn't be downloaded.
    private var updateOffline: Date?
    /// SHA-256 of the last clip put on (or taken from) this Mac's clipboard, so nothing echoes.
    private var lastSha = "" { didSet { lastChanges = watcher.changes } }
    /// How the clipboard was then. If something that stays on this Mac was copied since, the same
    /// clip sent again is wanted.
    @ObservationIgnored private var lastChanges = 0
    /// Where the files of the clips in the list are, by their SHA-256: where they were copied from, or saved
    /// to. TailClip's own copy of an older one makes way for newer ones.
    private var places: [String: [URL]] = [:]
    /// What the pictures in the list look like, by their SHA-256. One is made when its row is first
    /// shown, and goes with its clip.
    private(set) var pictures: [String: CGImage] = [:]
    /// Pictures whose preview couldn't be made from their file: not tried again until the file is remembered anew.
    private var triedPictures: Set<String> = []
    @ObservationIgnored private let small = SmallPictures()
    /// SHA-256 of `newestFiles`, to tell whose files they are.
    private var newestFileSha = ""
    private(set) var copiesUnderWay = 0
    /// Clips on their way here or to the hub. An update that starts by itself waits for them.
    @ObservationIgnored private var underWay = 0
    /// Files that were left out of a clip made here because they can't be read.
    private var unreadable: (sha: String, count: Int) = ("", 0)
    /// Why what was copied last on this Mac didn't go out, or not all of it.
    private(set) var notSent: String?
    /// Counts what is copied here: reading one can take longer than the next.
    @ObservationIgnored private var copies = 0
    /// What was copied here last, on the clipboard: when, as a clip's stamp, and how the clipboard
    /// was then. Also what stays on this Mac, like a password. Nil if it's nothing new.
    @ObservationIgnored private var copy: (stamp: UInt64, changes: Int)?
    /// The stamp of the hub's item that went on the clipboard last.
    @ObservationIgnored private var fromHub: UInt64 = 0
    /// How long a clip from another device waits at most for what was copied here to be read.
    @ObservationIgnored var readFirst: TimeInterval = 3
    /// The image or file that goes on the clipboard once it is here, and how the clipboard was
    /// when we heard of it.
    private var awaited: Awaited?
    private struct Awaited: Equatable {
        let id = UUID()
        var sha: String
        var changes: Int
    }

    /// Tests bring a clipboard of their own, and don't look for this Mac's group.
    init(watcher: PasteboardWatcher? = nil, phase: Phase? = nil) {
        let watcher = watcher ?? PasteboardWatcher()
        self.watcher = watcher
        self.phase = phase ?? (Storage.loadKey() == nil ? .welcome : .running)
        paused = Storage.settings.bool(forKey: "paused")
        syncFiles = Storage.settings.object(forKey: "syncFiles") as? Bool ?? true
        autoUpdate = Storage.settings.bool(forKey: "autoUpdate")
        silentApps = Storage.settings.data(forKey: "silentApps").flatMap { try? JSONDecoder().decode([PasteboardWatcher.Source].self, from: $0) } ?? []
        pasteChosen = Storage.settings.bool(forKey: "pasteChosen")
        shortcut = Storage.settings.string(forKey: "shortcut").flatMap(Shortcut.init) ?? .off
        deviceName = Storage.settings.string(forKey: "deviceName") ?? Host.current().localizedName ?? "Mac"
        watcher.onCopy = { [weak self] c in self?.copiedHere(c) }
        watcher.willRead = { [weak self] app, isText in
            guard let self, isText || syncFiles, app.map(isSilent) != true else { return }
            node?.getReady()
        }
        watcher.onOther = { [weak self] in self?.keptHere() }
        watcher.mayRead = { [weak self] app in self?.copied(in: app) ?? false }
    }

    func launch() {
        watch()
        watcher.start()
        access = watcher.access
        shortcutTaken = !shortcut.register()
        if let key = Storage.loadKey() { startNode(key) }
        keyIsLocked = node == nil && Storage.keyIsLocked
        // `open TailClip.app --args --join <invite>`: joins without the welcome window
        // (scripts and testing; the invite never touches the clipboard).
        let args = CommandLine.arguments
        if let i = args.firstIndex(of: "--join"), i + 1 < args.count, node == nil { _ = join(args[i + 1]) }
        // `open --env TAILCLIP_PAIR_HUB=<link>`: pairs with a 0.x hub (moving from the old agent).
        if let link = ProcessInfo.processInfo.environment["TAILCLIP_PAIR_HUB"], node != nil, hub == nil { _ = pairHub(link) }
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert]) { _, _ in }
        NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didWakeNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                if self?.keyIsLocked == true { self?.unlockKey() }
                self?.node?.askEveryone()
            }
        }
        NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didDeactivateApplicationNotification, object: nil, queue: .main) { [weak self] n in
            let app = PasteboardWatcher.Source(n.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)
            MainActor.assumeIsolated { self?.watcher.left(app) }
        }
        // The panel or a window opened: show who is there now, not at the last look.
        NotificationCenter.default.addObserver(forName: NSWindow.didBecomeKeyNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.opened() }
        }
        if keyIsLocked { notify("TailClip can’t read its key", "Nothing is synced. Open TailClip to try again.", action: "unlockKey") }
        else if phase == .welcome { WelcomeWindow.show() }
        checkForUpdate(force: false)
        // TailClip runs for weeks; look again when the last look was 6 hours ago.
        updateTimer = Timer.scheduledTimer(withTimeInterval: 1800, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.checkForUpdate(force: false) }
        }
        updateTimer?.tolerance = 600
    }

    /// The clipboard is left unread while syncing is paused, and until there is a group to send
    /// copies to: macOS can ask the user about a read, and the welcome window hasn't said why yet.
    private func watch() { watcher.paused = paused || node == nil }

    /// Sample state for `--snapshot`: what the panel looks like with everything working.
    func loadSampleForSnapshot() {
        listening = true
        access = .allowed
        usedApps = [("com.apple.Safari", "Safari"), ("com.apple.mail", "Mail"), ("com.apple.TextEdit", "TextEdit")].map { PasteboardWatcher.Source(id: $0.0, name: $0.1) }
        peers = [
            Node.PeerState(info: PeerInfo(id: "a", name: "Galaxy S24 Ultra", platform: "android", version: "0.4.0"), online: true),
            Node.PeerState(info: PeerInfo(id: "b", name: "Desktop PC", platform: "windows", version: "0.4.0"), online: true),
            Node.PeerState(info: PeerInfo(id: "c", name: "ThinkPad", platform: "linux", version: "0.4.0"), online: false),
        ]
        newest = Clip(id: "s", origin: "a", originName: "Galaxy S24 Ultra", stamp: 1, kind: "text",
                      text: "Meeting moved to Thursday at 3, same room. Bring the printed draft and the two signed copies.",
                      size: 90, sha256: "", createdAt: ISO8601DateFormatter.now())
    }

    /// The same with older clips to copy again.
    func loadRecentSampleForSnapshot() {
        let older: [(kind: String, contents: String, from: String, minutes: Double)] = [
            ("text", "https://example.com/tickets/48213", "Desktop PC", 4),
            ("image", "Screenshot 2026-12-23 at 14.02.11.png", "MacBook Pro", 12),
            ("image", "IMG_20261223_1146.jpg", "Galaxy S24 Ultra", 31),
            ("text", "Dear Sam,\n\nThanks for the quick answer. The second option works for us.", "MacBook Pro", 48),
            ("file", "Quarterly report, final version with comments from everyone (2).pdf", "Desktop PC", 130),
            ("text", "+44 20 7946 0958", "Galaxy S24 Ultra", 300),
            ("text", "sudo systemctl restart tailscaled", "ThinkPad", 1500),
        ]
        recent = ([("text", "TailClip Ltd, 1 Example Street, London", "MacBook Pro", 9000)] + older).enumerated().map { i, c in
            let when = ISO8601DateFormatter().string(from: Date().addingTimeInterval(-60 * c.minutes))
            return Recent(Clip(id: "r\(i)", origin: "", originName: c.from, stamp: 0, kind: c.kind, text: c.kind == "text" ? c.contents : nil,
                               name: c.kind == "text" ? nil : c.contents, size: 0, sha256: "r\(i)", createdAt: when), pinned: i == 0)
        }
        pictures = Dictionary(uniqueKeysWithValues: recent.filter { $0.kind == "image" }.compactMap { r in Self.sample(r.line).map { (r.sha, $0) } })
    }

    /// A window with lines of text for a screenshot, hills in the evening for a photo.
    private static func sample(_ name: String) -> CGImage? {
        NSImage(size: NSSize(width: 112, height: 70), flipped: false) { all in
            if name.hasPrefix("Screenshot") {
                NSColor.white.setFill(); all.fill()
                NSColor(white: 0.9, alpha: 1).setFill(); NSRect(x: 0, y: 58, width: 112, height: 12).fill()
                for (i, color) in [NSColor.systemBlue, .gray, .gray, .systemGreen].enumerated() {
                    color.setFill(); NSRect(x: 30, y: 46 - 12 * i, width: [34, 50, 42, 24][i], height: 5).fill()
                }
            } else {
                NSGradient(colors: [.systemOrange, .systemPurple])?.draw(in: all, angle: 90)
                NSColor(red: 0.1, green: 0.2, blue: 0.25, alpha: 1).setFill()
                NSBezierPath(ovalIn: NSRect(x: -20, y: -46, width: 100, height: 80)).fill()
                NSBezierPath(ovalIn: NSRect(x: 40, y: -60, width: 110, height: 80)).fill()
            }
            return true
        }.cgImage(forProposedRect: nil, context: nil, hints: nil)
    }

    /// The same with a link as the latest clip.
    func loadLinkSampleForSnapshot() {
        newest = Clip(id: "l", origin: "a", originName: "Galaxy S24 Ultra", stamp: 1, kind: "text", text: "https://example.com/tickets/48213",
                      size: 33, sha256: "", createdAt: ISO8601DateFormatter.now())
    }

    /// The same with a large file that is on its way.
    func loadFileSampleForSnapshot() {
        newest = Clip(id: "f", origin: "b", originName: "Desktop PC", stamp: 1, kind: "file", name: "Site walkthrough.mov",
                      size: 121_600_000, sha256: "", createdAt: ISO8601DateFormatter.now())
        arriving = 45
    }

    /// The same with one that waits to be asked for.
    func loadLargeFileSampleForSnapshot() {
        newest = Clip(id: "g", origin: "b", originName: "Desktop PC", stamp: 1, kind: "file", name: "Holiday, all of it.mov",
                      size: 1_840_000_000, sha256: "", createdAt: ISO8601DateFormatter.now())
        arriving = nil
    }

    /// The same with a newer version to install.
    func loadUpdateSampleForSnapshot() {
        update = Release(sums: "0  TailClip-9.0.0.dmg")
    }

    // MARK: group

    var onlinePeers: [Node.PeerState] { peers.filter(\.online) }

    /// Asks for the group's key again. macOS may show its password dialog.
    func unlockKey() {
        if let key = Storage.loadKey() { startNode(key) }
        keyIsLocked = node == nil && Storage.keyIsLocked
    }

    func createGroup() {
        let key = GroupKey.generate()
        Storage.saveKey(key)
        startNode(key)
    }

    /// Joins with an invite (`tailclip://join?...`). Returns an error message, or nil.
    func join(_ text: String) -> String? {
        guard let invite = Invite(text) else { return "That isn’t a TailClip invite. Copy it again from another device’s Add a Device screen." }
        Storage.saveKey(invite.key)
        startNode(invite.key)
        if let p = invite.peer, let node { Task.detached { await node.greet(p) } }
        return nil
    }

    /// Takes a device that is offline off the list. If it connects again, it is back.
    func removeDevice(_ p: Node.PeerState) { node?.remove(p.info.id) }

    func leaveGroup() {
        // The hub goes with the group, or Settings would keep showing it as paired.
        unpairHub()
        node?.stop()
        node?.forgetAll()
        node = nil
        watch()
        Storage.deleteKey()
        // Also if nothing was running, because the key couldn't be read.
        Storage.forgetGroup()
        peers = []
        (newest, recent, rows, fetching, recentNote) = (nil, [], [:], nil, nil)
        (newestFiles, newestFileSha, places, pictures, askedFor) = ([], "", [:], [:], nil)
        triedPictures = []
        (lastSha, awaited) = ("", nil)
        (phase, keyIsLocked) = (.welcome, false)
        // One that was left open stays on its last step.
        WelcomeWindow.close()
        // Without a group there is nothing to open for. The next group turns it on again.
        if launchAtLogin {
            launchAtLogin = false
            Storage.settings.set(false, forKey: "loginItemOffered")
        }
    }

    var inviteLink: String? {
        guard let node else { return nil }
        let addr = node.me.addr
        return Invite(key: node.key, peer: addr.isEmpty ? nil : addr).link
    }

    /// Puts the invite on the clipboard as a clip of our own, so it isn't sent to the group
    /// (or a hub) like something the user copied: it holds the group's key.
    func copyInvite() {
        guard let link = inviteLink else { return }
        lastSha = Data(link.utf8).sha256Hex
        watcher.write(text: link, secret: true)
    }

    private func startNode(_ key: GroupKey) {
        // A menu bar app that syncs in the background should start with the Mac; the
        // user can turn it off in Settings. Only asked once, on first setup.
        // Not for a copy on the disk image, which is gone after a restart.
        if !Storage.settings.bool(forKey: "loginItemOffered"), !Self.isPassing(Bundle.main.bundlePath) {
            Storage.settings.set(true, forKey: "loginItemOffered")
            launchAtLogin = true
        }
        let n = Node(key: key, name: deviceName)
        if let old = n.unreadable {
            notify("TailClip couldn’t read all it had saved", "Pinned texts, devices or the hub may be missing. The old file was kept.",
                   // One that couldn't be kept yet is moved out of the way by what is saved next.
                   files: Storage.allUnreadable.contains(old.lastPathComponent) ? [old] : [])
        }
        connect(n)
        n.start()
        (phase, keyIsLocked) = (.running, false)
        findNewestFile(n)
        if let base = n.hubURL, let token = Storage.loadSecret("hub-token") { startHub(base: base, token: token) }
        refresh()
    }

    /// Whether an app in this place is only there for now: on a disk image, or where macOS runs
    /// a download from.
    nonisolated static func isPassing(_ path: String) -> Bool { path.hasPrefix("/Volumes/") || path.contains("/AppTranslocation/") }

    func connect(_ n: Node) {
        n.onChange = { [weak self] in self?.refresh() }
        n.onReceived = { [weak self] c in self?.received(c) }
        n.fetchesFiles = fetchesFiles
        node = n
        watch()
    }

    /// After a restart, the newest image or file may still be on this Mac, or on its way here.
    func findNewestFile(_ n: Node) {
        Task { await aside { FileBundle.tidy(Storage.downloadsDir) } }
        guard let c = n.newest, !c.isText else { return }
        Task {
            // Cut off when the Mac or the app was switched off. An older one nobody waits for any more.
            if c.origin != n.me.id, !c.isLarge, c.created.timeIntervalSinceNow > -86_400, await aside({ n.heldFile(c.sha256) == nil }) { return received(c) }
            let found: [URL]? = await aside {
                guard let held = n.heldFile(c.sha256) else { return nil }
                if !n.isOwnCopy(held) { return [held] }
                if c.items != nil, let files = FileBundle.unpack(held, into: Storage.downloadsDir, save: false) { return files }
                let (saved, exists) = Storage.findSaved(name: c.name ?? "clip", sha: c.sha256, size: c.size)
                return exists ? [saved] : c.isPNG ? [held] : nil
            }
            if let found, node === n, newestFile == nil, n.newest?.sha256 == c.sha256 {
                (newestFiles, newestFileSha) = (found, c.sha256)
                remember(found, of: c.sha256)
            }
        }
    }

    private func refresh() {
        guard let node else { return }
        // Setting a value redraws what shows it, even if it's the same.
        func set<T: Equatable>(_ path: ReferenceWritableKeyPath<AppModel, T>, _ v: T) { if self[keyPath: path] != v { self[keyPath: path] = v } }
        set(\.peers, node.peers)
        let clip = node.newest
        if clip?.id != newest?.id {
            newest = clip
            // The last clip's file isn't this one's: it must not be shown or copied as if it were.
            if clip?.sha256 != newestFileSha { newestFiles = [] }
        }
        set(\.arriving, clip.flatMap(node.arriving))
        let older = node.recent.filter { $0.id != clip?.id }, pinned = node.pinned
        set(\.newestPinned, clip.map { pinned.contains($0.sha256) } ?? false)
        set(\.arrivingOlder, Dictionary(uniqueKeysWithValues: older.compactMap { c in node.arriving(c).map { (c.id, $0) } }))
        if !older.map(\.id).elementsEqual(recent.map(\.id)) || !older.map({ pinned.contains($0.sha256) }).elementsEqual(recent.map(\.pinned)) {
            recent = older.map { row($0, pinned: pinned.contains($0.sha256)) }
            let listed = Set(recent.map(\.id) + [clip?.id].compactMap { $0 })
            rows = rows.filter { listed.contains($0.key) }
            let shas = Set(recent.map(\.sha) + [clip?.sha256].compactMap { $0 })
            if !pictures.keys.allSatisfy(shas.contains) { pictures = pictures.filter { shas.contains($0.key) } }
            if !places.keys.allSatisfy(shas.contains) { places = places.filter { shas.contains($0.key) } }
            if !triedPictures.isSubset(of: shas) { triedPictures.formIntersection(shas) }
        }
        set(\.listening, node.listening)
        set(\.portTaken, !listening && Tailnet.localIP() != nil)
        set(\.access, watcher.access)
        // An address on a Tailscale interface says as much as finding its command line tool.
        set(\.tailscaleInstalled, listening || portTaken || Tailnet.cli != nil)
    }

    private func row(_ c: Clip, pinned: Bool) -> Recent {
        var r = rows[c.id].flatMap { $0.sha == c.sha256 ? $0 : nil } ?? Recent(c)
        r.pinned = pinned
        rows[c.id] = r
        return r
    }

    /// The newest clip as a list shows it.
    var newestRow: Recent? { newest.map { row($0, pinned: newestPinned) } }

    private func opened() {
        access = watcher.access
        mayPaste = Shortcut.Paste.isAllowed
        recentNote = nil
        node?.lookNow()
    }

    // MARK: hub (until every device runs a 1.0 app)

    func pairHub(_ link: String) -> String? {
        guard let (base, token) = HubBridge.parse(link) else { return "That isn’t a hub pairing link. It starts with http:// and ends with ?token=…" }
        Storage.saveSecret("hub-token", token)
        node?.hubURL = base
        startHub(base: base, token: token)
        return nil
    }

    func unpairHub() {
        hub?.stop()
        hub = nil
        hubConnected = false
        hubAddress = nil
        node?.hubURL = nil
        Storage.deleteSecret("hub-token")
    }

    func startHub(base: String, token: String) {
        hub?.stop()
        let h = HubBridge(base: base, token: token, device: deviceName)
        h.onConnected = { [weak self] ok in self?.hubConnected = ok }
        h.onItem = { [weak self] item in self?.receivedFromHub(item) }
        hub = h
        hubAddress = base.replacingOccurrences(of: "http://", with: "")
        h.start()
    }

    // MARK: copying here → everywhere

    private func copiedHere(_ c: PasteboardWatcher.Copied) {
        access = watcher.access
        notSent = nil
        copies += 1
        guard let node, !paused else { return }
        // A text copied while a large file is still read doesn't wait for it: the stamps say what came last.
        let copied = node.stampNow()
        copy = (copied, watcher.changes)
        copiesUnderWay += 1
        let which = copies, after = watcher.copiedAfter
        Task {
            await share(c, copied) { [self] in if copies == which { notSent = $0 } }
            // It wasn't sent, or something newer has come.
            if let c = copy, c.stamp == copied, node.newest?.stamp != copied { keep(c.changes, after) }
            copiesUnderWay -= 1
        }
    }

    /// Something was copied that stays on this Mac. When isn't known exactly: a clip that may have
    /// been copied after it goes on the clipboard.
    private func keptHere() { keep(watcher.changes, watcher.copiedAfter) }
    private func keep(_ changes: Int, _ after: Date) { copy = (UInt64(max(0, after.timeIntervalSince1970) * 1000), changes) }

    /// Whether something with this SHA-256, copied here at `copied`, is news.
    private func isNews(_ sha: String, _ copied: UInt64) -> Bool {
        guard sha == lastSha else { return true }
        if copy?.stamp == copied { copy = nil }
        return false
    }

    /// Whether something copied here is still being read or shared. A clip from another device
    /// waits for it: the two then follow each other as if they had been copied one by one,
    /// and the clipboard ends up the same everywhere.
    private var isCopying: Bool { watcher.isBehind() || copiesUnderWay > 0 }

    private func afterCopying(_ work: @escaping () -> Void) {
        guard isCopying else { return work() }
        Task {
            // Not for long: a file copied from a slow disk can take minutes to read.
            let end = Date().addingTimeInterval(readFirst)
            while isCopying, Date() < end { try? await Task.sleep(for: .milliseconds(20)) }
            work()
        }
    }

    /// Runs slow work (reading, hashing, converting) off the main thread, which draws the panel.
    private func aside<T: Sendable>(_ work: @escaping @Sendable () -> T) async -> T { await Task.detached(operation: work).value }

    /// Runs work that an update must not cut off.
    private func work(_ work: @escaping @MainActor () async -> Void) {
        underWay += 1
        Task {
            await work()
            underWay -= 1
        }
    }

    /// `copied` is when, as the clip's stamp. `wasNotSent` gets the reason if it isn't sent, or not
    /// all of it.
    private func share(_ c: PasteboardWatcher.Copied, _ copied: UInt64, wasNotSent: (String?) -> Void) async {
        switch c {
        case .text(let s, let rich):
            guard s.utf8.count <= maxText else {
                wasNotSent("What you copied last wasn’t sent: a text can have up to 8 MB.")
                return
            }
            let (contents, html) = await aside { (Node.Contents(s), rich?.html) }
            guard let node, isNews(contents.sha, copied), node.share(kind: "text", text: s, html: html, contents: contents, copied: copied) != nil else { return }
            (lastSha, awaited) = (contents.sha, nil)
            if let hub { work { await hub.sendText(s) } }
        case .image(let data, let isPNG):
            guard syncFiles else { return }
            let made: (URL, Node.Contents)? = await aside {
                guard let png = isPNG ? data : NSBitmapImageRep(data: data)?.representation(using: .png, properties: [:]) else { return nil }
                let contents = Node.Contents(png)
                let url = Storage.blobDir.appendingPathComponent(contents.sha)
                let part = Storage.blobDir.appendingPathComponent("\(contents.sha).\(UUID().uuidString).part")
                guard (try? png.write(to: part)) != nil else { try? FileManager.default.removeItem(at: part); return nil }
                guard Darwin.rename(part.path, url.path) == 0 else { try? FileManager.default.removeItem(at: part); return nil }
                return (url, contents)
            }
            guard let node, let (url, contents) = made, isNews(contents.sha, copied) else { return }
            send(url, contents, name: Self.screenshotName(), mime: "image/png", kind: "image", node, copied: copied)
        case .files(let urls):
            guard syncFiles else { return }
            // Several, or a folder, go together. If they are too much for that, the first file
            // still goes, as from versions that never sent more.
            if urls.count > 1 || urls.first.map(Self.isFolder) == true,
               let b = await aside({ FileBundle.pack(urls, into: Storage.blobDir) }) {
                guard let node, isNews(b.contents.sha, copied) else { return }
                guard send(b.file, b.contents, name: b.name, mime: "application/zip", kind: "file", node, items: b.items, files: urls, copied: copied), b.unreadable > 0 else { return }
                unreadable = (b.contents.sha, b.unreadable)
                return notify(b.unreadable == 1 ? "One item wasn’t sent" : "\(b.unreadable) items weren’t sent", "TailClip isn’t allowed to read them. The rest is on your other devices.")
            }
            let tooMuch = urls.count > 1 || urls.first.map(Self.isFolder) == true ? await aside { FileBundle.isTooMuch(urls) } : false
            let found: (URL, Node.Contents)? = await aside {
                // One that arrives everywhere, or one alone that others can ask for.
                let most = Int(urls.count == 1 ? maxFile : maxUnasked)
                let url = urls.first { u in (1...most).contains((try? u.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0) }
                return url.flatMap { u in Node.Contents(u).map { (u, $0) } }
            }
            guard let (url, contents) = found else {
                wasNotSent(tooMuch ? "What you copied last wasn’t sent: \(Self.together)" : urls.first.map(Self.whyNot))
                return
            }
            // Once it is there, now or since before.
            defer { if tooMuch, contents.sha == lastSha { wasNotSent("Only “\(url.lastPathComponent)” was sent: \(Self.together)") } }
            guard let node, isNews(contents.sha, copied) else { return }
            let mime = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType ?? "application/octet-stream"
            // macOS may store an "ü" as two characters. Others look for it as one.
            send(url, contents, name: url.lastPathComponent.precomposedStringWithCanonicalMapping, mime: mime, kind: mime.hasPrefix("image/") ? "image" : "file", node, copied: copied)
        }
    }

    /// Whether it was sent: not if another device's clip has come after `copied`.
    @discardableResult
    private func send(_ file: URL, _ contents: Node.Contents, name: String, mime: String, kind: String, _ node: Node, items: UInt32? = nil, files: [URL]? = nil, copied: UInt64? = nil) -> Bool {
        let sent = node.share(kind: kind, file: file, name: name, mime: mime, contents: contents, items: items, copied: copied) != nil
        // It is in the list either way.
        remember(files ?? [file], of: contents.sha)
        guard sent else { return false }
        (lastSha, awaited) = (contents.sha, nil)
        (newestFiles, newestFileSha) = (files ?? [file], contents.sha)
        if let hub, contents.size <= maxUnasked { work { await hub.sendFile(file, name: name, mime: mime, kind: kind) } }
        return true
    }

    private func remember(_ files: [URL], of sha: String) {
        let listed = Set(node?.recent.map(\.sha256) ?? [])
        places = places.filter { listed.contains($0.key) }
        places[sha] = files
        triedPictures.remove(sha)
    }

    /// Whether a clip is a picture whose file is here, and what it looks like isn't known yet.
    func canShow(_ clip: Recent) -> Bool {
        clip.kind == "image" && pictures[clip.sha] == nil && !triedPictures.contains(clip.sha) && places[clip.sha] != nil
    }

    func makePicture(of clip: Recent) async {
        guard canShow(clip), let node, let file = places[clip.sha]?.first else { return }
        let made = await small.make(of: clip.sha, file, node)
        guard !Task.isCancelled, node === self.node else { return }
        // Unless it was taken off the list meanwhile.
        if let made {
            if node.recent.contains(where: { $0.sha256 == clip.sha }) { pictures[clip.sha] = made }
        } else if places[clip.sha]?.first == file {
            triedPictures.insert(clip.sha)
        }
    }

    /// What the panel adds to a clip that isn't everything that was copied.
    func leftOut(of c: Clip) -> String { unreadable.sha == c.sha256 && unreadable.count > 0 ? " · \(unreadable.count) couldn’t be read" : "" }

    private static let together = "files and folders can have up to 150 MB and 2,000 items together."

    /// Why a file that was copied alone wasn't sent.
    static func whyNot(_ file: URL) -> String {
        let name = file.lastPathComponent
        guard !isFolder(file) else { return "“\(name)” couldn’t be sent." }
        switch (try? file.resourceValues(forKeys: [.fileSizeKey]))?.fileSize {
        case 0: return "“\(name)” wasn’t sent: it’s empty."
        case let size? where size > maxFile: return "“\(name)” wasn’t sent: a file can have up to 2 GB."
        default: return "“\(name)” wasn’t sent: TailClip can’t read it."
        }
    }

    private static func isFolder(_ url: URL) -> Bool { (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true }

    /// Whether a picture was copied as a file. One that wasn't, like a screenshot, is named after
    /// the time by the apps, and TailClip's own copy is named by its hash. Pasted as a file it
    /// would become an attachment or a path in some apps, where the picture is wanted.
    static func wasAFile(_ picture: URL) -> Bool {
        !picture.path.hasPrefix(Storage.blobDir.path)
            && picture.lastPathComponent.range(of: #"^Screenshot \d{4}-\d\d-\d\d at \d\d\.\d\d\.\d\d( \(\d+\))?\.png$"#, options: .regularExpression) == nil
    }

    static func screenshotName() -> String {
        let f = DateFormatter()
        f.dateFormat = "'Screenshot' yyyy-MM-dd 'at' HH.mm.ss'.png'"
        return f.string(from: Date())
    }

    // MARK: everywhere → here

    private func received(_ c: Clip) {
        let waits = isCopying
        afterCopying { [self] in apply(c, stays: waits && isCopyNewer(than: c.stamp)) }
    }

    /// What was copied before a clip arrived may be newer. It stays on the clipboard, also if it
    /// isn't sent, or is still being read.
    private func isCopyNewer(than stamp: UInt64) -> Bool { copy.map { $0.stamp > stamp && $0.changes == watcher.changes } == true }

    /// If a newer copy `stays` on the clipboard, the clip is in the list, and its file is fetched.
    private func apply(_ c: Clip, stays: Bool) {
        notSent = nil
        // Not if it was overtaken by something copied here since.
        guard let node, c.origin != node.me.id, c.sha256 != lastSha || watcher.changes != lastChanges, !paused, node.newest?.id == c.id else { return }
        // Pass it on to hub-only devices too (the hub drops it if it already has it), unless it
        // was given to this Mac alone.
        if c.isText, let t = c.text {
            if !stays { write(text: t, html: c.html, sha: c.sha256, hereOnly: isFromAMac(c)) }
            if let hub, c.to == nil { work { await hub.sendText(t) } }
            return
        }
        let mine = expect(c.sha256, stays: stays)
        // Nothing to say if images and files are turned off: that isn't a file too large.
        guard syncFiles else { return giveUp(mine) }
        if c.isLarge, newestFile == nil || newestFileSha != c.sha256 {
            giveUp(mine)
            return notify("\(c.title ?? "A file") from \(c.originName), \(fileSize(c.size))", "Open TailClip to download it.", action: "openPanel")
        }
        Task { [self] in
            // The device that has it may have gone to sleep right after the copy. Syncing may
            // have been turned off by the time it's back.
            guard let blob = await node.fetchBlobPatiently(c), !paused, syncFiles else { return giveUp(mine) }
            work { [self] in await receive(blob, as: c, mine) }
        }
    }

    /// Whether the latest clip is a large file that isn't here, and nobody has asked for yet.
    var canDownload: Bool {
        guard let c = newest, c.isLarge, newestFile == nil, arriving == nil else { return false }
        return c.origin != node?.me.id && (askedFor?.sha != c.sha256 || askedFor?.noRoom == true)
    }

    /// Why the latest clip's image or file can't be copied, or nil if it can, or can be downloaded.
    var whyNotHere: String? {
        guard let c = newest, !c.isText, newestFile == nil, arriving == nil else { return nil }
        if askedFor?.sha == c.sha256, askedFor?.noRoom == true { return "Not enough space on this Mac" }
        if canDownload { return nil }
        if awaited?.sha == c.sha256 || askedFor?.sha == c.sha256 { return "Waiting for the device that has it" }
        if paused { return "Syncing is paused" }
        return syncFiles ? "Not on this Mac" : "Images and files are turned off in Settings"
    }

    /// Fetches the latest clip's file, which is too large to come unasked. It goes on the
    /// clipboard, unless something else is copied before it is here.
    func download() {
        guard let node, let c = newest, canDownload else { return }
        askedFor = AskedFor(sha: c.sha256, noRoom: hasNoRoom(for: c))
        guard askedFor?.noRoom == false else { return }
        let mine = expect(c.sha256)
        Task { [self] in
            let done = { [self] in if askedFor?.sha == c.sha256 { askedFor = nil } }
            guard let blob = await node.fetchBlobPatiently(c, askedFor: true) else { done(); return giveUp(mine) }
            work { [self] in
                await receive(blob, as: c, mine, askedFor: true)
                done()
            }
        }
    }

    private func hasNoRoom(for c: Clip) -> Bool {
        let free = try? Storage.blobDir.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey]).volumeAvailableCapacityForImportantUsage
        return free.map { $0 < Int64(min(c.size, maxFile)) + 200_000_000 } ?? false
    }

    private func isFromAMac(_ c: Clip) -> Bool { node?.peers.contains { $0.info.id == c.origin && $0.info.platform == "macos" } == true }

    private func receive(_ blob: URL, as c: Clip, _ mine: Awaited, askedFor: Bool = false) async {
        // One that was saved before is found where it is.
        let files = await download(blob, as: c), saved = files != [blob] || node?.isOwnCopy(blob) == false
        let outcome = await put(files, mine, asPicture: c.isPNG, hereOnly: isFromAMac(c))
        if !saved, outcome == .done || askedFor {
            notifyUnsaved(c.title ?? "a file", from: c.originName)
        } else if outcome == .done {
            if c.isPNG {
                notify("Image from \(c.originName)", "It’s on your clipboard. Press ⌘V to paste.", files: files)
            } else {
                notify("\(c.items == nil ? files[0].lastPathComponent : c.title ?? "Files") from \(c.originName)", "Saved to Downloads/TailClip. Press ⌘V in Finder to paste \((c.items ?? 1) > 1 ? "them" : "it").", files: files)
            }
        } else if askedFor {
            notify("\(files[0].lastPathComponent) from \(c.originName)", "Saved to Downloads/TailClip.", files: files)
        }
        // Last: a hub that is slow or off mustn't hold up the paste.
        if outcome != .overtaken, !c.isLarge, c.to == nil, let hub {
            let (file, name) = c.items == nil ? (files[0], files[0].lastPathComponent) : (blob, c.name ?? "Files.zip")
            await hub.sendFile(file, name: name, mime: c.mime ?? "application/octet-stream", kind: c.kind)
        }
    }

    private func notifyUnsaved(_ name: String, from device: String) {
        notify("Couldn’t save \(name) from \(device)", "Check the free space, and that TailClip may use Downloads: System Settings, Privacy & Security, Files & Folders.")
    }

    /// Copies what another device sent to Downloads, under the name it has there. A bundle that
    /// can't be unpacked is saved as the ZIP it is. Returns the blob itself if macOS doesn't let
    /// TailClip into that folder, or the disk is full.
    private func download(_ blob: URL, as c: Clip) async -> [URL] {
        guard let node else { return [blob] }
        return await aside {
            if c.items != nil, let files = FileBundle.unpack(blob, into: Storage.downloadsDir) { return files }
            // A large one isn't kept twice, or it would go on taking up space once it's deleted there.
            let moving = c.isLarge && node.isOwnCopy(blob), name = c.name ?? "clip"
            do {
                let dest = try Storage.save(blob, name: name, sha: c.sha256, moving: moving)
                if moving { node.moved(c.sha256, to: dest) }
                return [dest]
            } catch {
                Log.info("couldn't save \(name): \(error.localizedDescription)")
                return [blob]
            }
        }
    }

    private func write(text: String, html: String? = nil, sha: String, hereOnly: Bool = false) {
        (lastSha, awaited, notSent) = (sha, nil, nil)
        watcher.write(text: text, html: html, hereOnly: hereOnly)
        lastChanges = watcher.changes
    }

    /// An image or file is on its way to the clipboard. Until it is there, a copy of anything
    /// here is news, and so is the same file copied again on the other device. If a newer copy
    /// `stays` on the clipboard, it doesn't get there.
    private func expect(_ sha: String, stays: Bool = false) -> Awaited {
        let a = Awaited(sha: sha, changes: stays ? -1 : watcher.changes)
        (lastSha, awaited) = ("", a)
        return a
    }

    /// It isn't coming. Copied again on its device, it is news.
    private func giveUp(_ mine: Awaited?) {
        if awaited == mine { awaited = nil }
    }

    private enum Outcome {
        case done
        /// Something that stays on this Mac was copied meanwhile, a password for one.
        case clipboardInUse
        /// A newer clip was sent or received meanwhile. This one is old news for every device.
        case overtaken
    }

    /// Puts files from another device on the clipboard, unless something newer was copied
    /// while it was on its way.
    private func put(_ files: [URL], _ mine: Awaited, asPicture: Bool, hereOnly: Bool = false) async -> Outcome {
        let png = asPicture ? await aside { try? Data(contentsOf: files[0]) } : nil
        // The panel can offer it either way.
        if node?.newest?.sha256 == mine.sha { (newestFiles, newestFileSha) = (files, mine.sha) }
        remember(files, of: mine.sha)
        guard awaited == mine else { return .overtaken }
        awaited = nil
        guard watcher.isUnchanged(since: mine.changes) else { return .clipboardInUse }
        (lastSha, notSent) = (mine.sha, nil)
        if let png { watcher.write(png: png, file: Self.wasAFile(files[0]) ? files[0] : nil, hereOnly: hereOnly) } else { watcher.write(files: files, hereOnly: hereOnly) }
        lastChanges = watcher.changes
        return .done
    }

    private func receivedFromHub(_ item: HubBridge.Item) {
        guard let node else { return }
        // A hub doesn't say when something was copied, so it counts as copied when it arrives.
        var stamp = node.stampNow()
        // A peer's clip already went to the whole group directly. Its hub copy, which any of the
        // peers may have passed on, is there in case that didn't get through: not a text that did,
        // nor what was copied here, nor what something newer has replaced.
        if isFromPeer(item), let c = node.recent.first(where: { $0.sha256 == item.sha256 && $0.to == nil }), stamp < c.stamp || stamp - c.stamp < 60_000 {
            guard !c.isText, c.origin != node.me.id, node.newest?.id == c.id else { return }
            stamp = c.stamp
        }
        let waits = isCopying
        afterCopying { [self] in apply(item, stamp, stays: waits && isCopyNewer(than: stamp)) }
    }

    private func isFromPeer(_ item: HubBridge.Item) -> Bool { node?.peers.contains { $0.info.name == item.device } == true }

    /// `stamp` is when it was copied. If a newer copy `stays` on the clipboard, it goes to the group only.
    private func apply(_ item: HubBridge.Item, _ stamp: UInt64, stays: Bool) {
        guard item.device != deviceName, item.sha256 != lastSha, item.sha256 != awaited?.sha, !paused, let node else { return }
        // Of several that waited, the last one ends up on the clipboard, whichever is first here.
        let stays = stays || fromHub > stamp || (node.newest?.stamp ?? 0) > stamp
        if !stays { fromHub = stamp }
        // A peer's clip isn't sent on again.
        let fromPeer = isFromPeer(item)
        // Carry it into the peer group too, so phones and new apps get what hub-only devices copy.
        if item.kind == "text", let t = item.text {
            if !stays { write(text: t, sha: item.sha256) }
            if !fromPeer { Task.detached { node.share(kind: "text", text: t, copied: stamp) } }
            return
        }
        // Nothing else that is on its way makes room for one that doesn't go on the clipboard.
        let mine = stays ? nil : expect(item.sha256)
        guard syncFiles else { return giveUp(mine) }
        work { [self] in
            guard let hub, let tmp = await hub.download(item) else { return giveUp(mine) }
            let name = item.filename ?? "clip"
            let saved: (URL, [URL], UInt32?)? = await aside {
                // A hub doesn't say so when a file is several, packed by another of the apps.
                if FileBundle.isOurs(tmp), let sha = Node.Contents(tmp)?.sha, let files = FileBundle.unpack(tmp, into: Storage.downloadsDir) {
                    let blob = Storage.blobDir.appendingPathComponent(sha)
                    if Darwin.rename(tmp.path, blob.path) != 0 {
                        if !FileManager.default.fileExists(atPath: blob.path) {
                            try? FileManager.default.copyItem(at: tmp, to: blob)
                        }
                        try? FileManager.default.removeItem(at: tmp)
                    }
                    return (blob, files, UInt32(files.count))
                }
                do {
                    let dest = try Storage.save(tmp, name: name, sha: item.sha256, moving: true)
                    return (dest, [dest], nil)
                } catch {
                    Log.info("couldn't save \(name): \(error.localizedDescription)")
                    try? FileManager.default.removeItem(at: tmp)
                    return nil
                }
            }
            guard let (dest, files, items) = saved else {
                notifyUnsaved(name, from: item.device)
                return giveUp(mine)
            }
            if mine == nil { remember(files, of: item.sha256) }
            let outcome = mine == nil ? .clipboardInUse : await put(files, mine!, asPicture: item.kind == "image" && item.mime == "image/png")
            if outcome == .done {
                notify("\(item.kind == "image" ? "Image" : items != nil && name.hasSuffix(".zip") ? String(name.dropLast(4)) : name) from \(item.device)", item.kind == "image" ? "It’s on your clipboard." : "Saved to Downloads/TailClip.", files: files)
            }
            if !fromPeer, outcome != .overtaken { await aside { _ = node.share(kind: item.kind, file: dest, name: name, mime: item.mime ?? "application/octet-stream", items: items, copied: stamp) } }
        }
    }

    // MARK: actions

    /// `plain` leaves out the formatting of a text. Calls `then` once it is on the clipboard.
    func copyNewest(plain: Bool = false, then: @escaping () -> Void = {}) {
        guard let c = newest else { return }
        if c.isText, let t = c.text { write(text: t, html: plain ? nil : c.html, sha: c.sha256); then() }
        else if !newestFiles.isEmpty {
            let mine = expect(c.sha256), files = newestFiles
            Task { if await put(files, mine, asPicture: c.isPNG) == .done { then() } }
        }
    }

    /// Puts an older clip on the clipboard and makes it the newest one everywhere, as if it had
    /// been copied again now. While syncing is paused, it stays on this Mac, like any copy.
    func copyAgain(_ id: Recent.ID, plain: Bool = false, then: @escaping () -> Void = {}) {
        guard let node, let c = node.recent.first(where: { $0.id == id }), askedFor != AskedFor(sha: c.sha256) else { return }
        recentNote = nil
        if c.isText, let t = c.text {
            let html = plain ? nil : c.html
            write(text: t, html: html, sha: c.sha256)
            defer { then() }
            guard !paused else { lastSha = ""; return }
            node.share(kind: "text", text: t, html: html, contents: Node.Contents(c))
            if let hub { Task { await hub.sendText(t) } }
            return
        }
        let mine = expect(c.sha256)
        fetching = id
        Task {
            defer { if fetching == id { fetching = nil } }
            let known = places[c.sha256] ?? []
            if c.isLarge, hasNoRoom(for: c), await aside({ node.heldFile(c.sha256) == nil && known.first.flatMap { Node.Contents($0) }?.sha != c.sha256 }) {
                if awaited == mine { awaited = nil; recentNote = "There isn’t enough free space on this Mac for “\(c.line)”." }
                return
            }
            guard let fetched = await node.fetchListedResult(c, known: known) else {
                if awaited == mine { awaited = nil; recentNote = "Couldn’t get “\(c.line)”. None of your devices that are on has it any more." }
                return
            }
            let held = fetched.file
            var files = [held]
            let asTheyWere: Bool
            if c.items == nil || known.isEmpty {
                asTheyWere = false
            } else if fetched.fromKnown {
                asTheyWere = true
            } else {
                asTheyWere = await aside { FileBundle.sha(of: known, in: Storage.blobDir) == c.sha256 }
            }
            // Taken off the list meanwhile, it doesn't go to Downloads either.
            let listed = { node.recent.contains { $0.sha256 == c.sha256 } }
            guard listed() else { return }
            // What was copied here is still where it was, or is a picture without a file.
            let ours = c.origin == node.me.id && c.isPNG
            if asTheyWere { files = known } else if node.isOwnCopy(held), !ours { files = await download(held, as: c) }
            guard await put(files, mine, asPicture: c.isPNG) == .done, self.node === node, listed() else { return }
            defer { then() }
            guard !paused else { lastSha = ""; return }
            guard syncFiles else { return }
            send(c.items == nil ? files[0] : held, Node.Contents(c), name: c.name ?? files[0].lastPathComponent, mime: c.mime ?? "application/octet-stream", kind: c.kind, node, items: c.items, files: files)
        }
    }

    /// The latest clip and those before it with these words in them.
    func find(_ words: String) -> [Recent] {
        guard let node else { return [] }
        let pinned = node.pinned
        return node.recent.filter { $0.has(words) }.map { row($0, pinned: pinned.contains($0.sha256)) }
    }

    /// Pins a text, so that it stays in the list and is there after a restart, or takes it off again.
    /// Returns whether the pinned state changed.
    @discardableResult
    func togglePin(_ id: Recent.ID) -> Bool {
        guard let node, let c = node.recent.first(where: { $0.id == id }) else { return false }
        let target = !node.pinned.contains(c.sha256)
        guard !target || RecentClips.canPin(c) else { return false }
        let changed = node.pin(c.sha256, target)
        if !changed && target {
            recentNote = "You can pin up to 50 clips. Unpin one first."
        } else if changed, recentNote == "You can pin up to 50 clips. Unpin one first." {
            recentNote = nil
        }
        return changed
    }

    /// Whether a clip in the list can be taken off it: not the latest, nor a pinned one.
    func canRemove(_ clip: Recent) -> Bool { !clip.pinned && clip.id != newest?.id }

    /// Takes one clip off the list, on this Mac only.
    func removeRecent(_ clip: Recent) {
        guard node?.removeRecent(clip.sha) == true else { return }
        pictures.removeValue(forKey: clip.sha)
        places.removeValue(forKey: clip.sha)
        triedPictures.remove(clip.sha)
        recentNote = nil
        // If its image or file was on its way: it isn't wanted any more, here or on another device.
        if awaited?.sha == clip.sha { awaited = nil }
    }

    func clearRecent() {
        recentNote = nil
        let coming = fetching.flatMap { id in node?.recent.first { $0.id == id }?.sha256 }
        node?.clearRecent()
        let keep = newest?.sha256
        pictures = pictures.filter { $0.key == keep }
        places = places.filter { $0.key == keep }
        triedPictures = triedPictures.filter { $0 == keep }
        if let coming, awaited?.sha == coming, node?.recent.contains(where: { $0.sha256 == coming }) == false { awaited = nil }
    }

    func openLink() {
        if let link = newest?.link { NSWorkspace.shared.open(link) }
    }

    func revealNewest() {
        if !newestFiles.isEmpty { NSWorkspace.shared.activateFileViewerSelecting(newestFiles) }
    }

    /// Reads the clipboard once, on purpose, so macOS shows its permission prompt now
    /// (while the user is looking at TailClip) rather than at a random later copy.
    func askForClipboardAccess() {
        _ = watcher.readNow()
        access = watcher.access
    }

    func openClipboardSettings() {
        NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Pasteboard")!)
    }

    func openPasteSettings() {
        Shortcut.Paste.ask()
        NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")!)
    }

    var launchAtLogin: Bool {
        get { SMAppService.mainApp.status == .enabled }
        set { try? newValue ? SMAppService.mainApp.register() : SMAppService.mainApp.unregister() }
    }

    func setLaunchAtLogin(_ on: Bool) -> String? {
        do {
            if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
            return nil
        } catch {
            return on ? "macOS didn’t turn on Open at login." : "macOS didn’t turn off Open at login."
        }
    }

    /// A click on it shows `files` in Finder, or runs `action` (`"openPanel"` / `"unlockKey"`).
    private func notify(_ title: String, _ body: String, files: [URL] = [], action: String? = nil) {
        // Only an app has notifications; asking for them in a test ends the process.
        guard Bundle.main.bundleURL.pathExtension == "app" else { return }
        let c = UNMutableNotificationContent()
        c.title = title
        c.body = body
        var info: [String: Any] = ["files": files.map(\.path)]
        if let action { info["action"] = action }
        c.userInfo = info
        UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: UUID().uuidString, content: c, trigger: nil))
    }

    // MARK: updates

    func checkForUpdate(force: Bool) {
        guard !updating, force || updateChecked.map({ Date().timeIntervalSince($0) > 6 * 3600 }) ?? true, !checkingUpdate else { return }
        checkingUpdate = true
        updateNote = nil
        Task {
            defer { checkingUpdate = false }
            var r = URLRequest(url: Release.latest)
            r.setValue("TailClip-macOS/\(appVersion)", forHTTPHeaderField: "User-Agent")
            guard let (d, answer) = try? await URLSession.shared.data(for: r), (answer as? HTTPURLResponse)?.statusCode == 200 else {
                updateNote = "Couldn’t check for updates."
                if force { announce(updateNote) }
                return
            }
            updateChecked = Date()
            if let found = Release(sums: String(decoding: d, as: UTF8.self)), found.isNewer(than: appVersion) {
                // One that couldn't be installed gets another chance.
                updateByHand = Updater.own() == nil
                update = found
                if force { announce("TailClip \(found.version) is available.") }
                watchForQuiet()
            } else {
                update = nil
                updateNote = "You’re on the latest version."
                if force { announce(updateNote) }
            }
        }
    }

    /// Waits for a moment when nobody uses the Mac, if an update is there and may install itself.
    private func watchForQuiet() {
        quietTimer?.invalidate()
        quietTimer = nil
        guard autoUpdate, update != nil, !updateByHand else { return }
        quietTimer = Timer.scheduledTimer(withTimeInterval: 60, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.updateAlone() }
        }
        quietTimer?.tolerance = 20
    }

    private func updateAlone() {
        guard autoUpdate, let release = update, !updateByHand else { return watchForQuiet() }
        // TailClip is only the active app while its panel or a window is in use.
        guard !updating, !NSApp.isActive, let any = CGEventType(rawValue: ~0) else { return }
        let unused = CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: any)
        let tried = Storage.settings.string(forKey: "autoTried")
        guard Updater.mayStartAlone(release.version, tried: tried, offline: updateOffline.map { Date().timeIntervalSince($0) }, unused: unused) else { return }
        // Someone may be waiting for a file at another device.
        installUpdate { [self] in
            while underWay + copiesUnderWay > 0 || node?.isFetching == true { try? await Task.sleep(for: .seconds(1)) }
            // Someone came back during the download. The next quiet moment will do.
            let unused = CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: any)
            guard Updater.mayStartAlone(release.version, tried: nil, offline: nil, unused: unused) else { return false }
            // Written down before it starts, so that one that doesn't work isn't tried again after a
            // restart, and not earlier: a download that was cut off says nothing about the update.
            Storage.settings.set(release.version, forKey: "autoTried")
            return true
        }
    }

    /// Installs the update and starts it. Where that doesn't work, the next click downloads it.
    /// `ready` waits for the moment to do it, or says that this isn't one.
    func installUpdate(when ready: @escaping @MainActor @Sendable () async -> Bool = { true }) {
        guard let release = update, !updating else { return }
        guard !updateByHand, let updater = Updater.own() else {
            NSWorkspace.shared.open(release.dmg)
            return
        }
        updating = true
        updateNote = nil
        Task {
            do {
                try await updater.install(release, ready: ready)
                updater.restart()
                updateNote = "The update is installed. Quit TailClip and open it again."
            } catch Updater.Problem.putOff {
                updating = false
            } catch {
                NSLog("TailClip: update to %@ failed: %@", release.version, String(describing: error))
                // Trying again may help, and without a connection a browser wouldn't.
                if case Updater.Problem.download = error {
                    updateOffline = Date()
                } else { updateByHand = true }
                updateNote = "Couldn’t install the update."
                // Not out of nowhere, when it installs itself.
                if NSApp.isActive { announce(updateNote) }
                updating = false
            }
        }
    }

    /// What the button for the update says.
    var updateAction: String { updating ? "Updating…" : updateByHand ? "Download" : "Update and Restart" }
}

extension Storage {
    static func saveSecret(_ account: String, _ value: String) {
        deleteSecret(account)
        let q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account,
            kSecValueData as String: Data(value.utf8), kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        SecItemAdd(q as CFDictionary, nil)
    }

    static func loadSecret(_ account: String) -> String? {
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account, kSecReturnData as String: true]
        var out: AnyObject?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
        return String(data: d, encoding: .utf8)
    }

    static func deleteSecret(_ account: String) {
        SecItemDelete([kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account] as CFDictionary)
    }
}
