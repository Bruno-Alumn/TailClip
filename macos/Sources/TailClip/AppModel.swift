import AppKit
import Observation
import ServiceManagement
import UniformTypeIdentifiers
import UserNotifications

/// The app's state and the glue between the clipboard, the peer node and the hub bridge.
@MainActor
@Observable
final class AppModel {
    static let shared = AppModel()

    enum Phase { case welcome, running }

    private(set) var phase: Phase = .welcome
    private(set) var peers: [Node.PeerState] = []
    private(set) var newest: Clip?
    private(set) var newestFile: URL?
    private(set) var listening = false
    private(set) var tailscaleInstalled = Tailnet.cli != nil
    private(set) var hubConnected = false
    private(set) var hubAddress: String?
    private(set) var access: NSPasteboard.AccessBehavior = .default
    private(set) var update: (version: String, url: URL)?
    private(set) var checkingUpdate = false
    private(set) var updateNote: String?
    var paused: Bool { didSet { UserDefaults.standard.set(paused, forKey: "paused"); watcher.paused = paused } }
    var syncFiles: Bool { didSet { UserDefaults.standard.set(syncFiles, forKey: "syncFiles") } }
    var deviceName: String {
        didSet {
            UserDefaults.standard.set(deviceName, forKey: "deviceName")
            node?.rename(deviceName)
        }
    }

    private(set) var node: Node?
    private var hub: HubBridge?
    private let watcher = PasteboardWatcher()
    /// SHA-256 of the last clip put on (or taken from) this Mac's clipboard, so nothing echoes.
    private var lastSha = ""

    private init() {
        phase = Storage.loadKey() == nil ? .welcome : .running
        paused = UserDefaults.standard.bool(forKey: "paused")
        syncFiles = UserDefaults.standard.object(forKey: "syncFiles") as? Bool ?? true
        deviceName = UserDefaults.standard.string(forKey: "deviceName") ?? Host.current().localizedName ?? "Mac"
    }

    func launch() {
        watcher.paused = paused
        watcher.onCopy = { [weak self] c in self?.copiedHere(c) }
        watcher.start()
        access = watcher.access
        if let key = Storage.loadKey() { startNode(key) }
        // `open TailClip.app --args --join <invite>`: joins without the welcome window
        // (scripts and testing; the invite never touches the clipboard).
        let args = CommandLine.arguments
        if let i = args.firstIndex(of: "--join"), i + 1 < args.count, node == nil { _ = join(args[i + 1]) }
        // `open --env TAILCLIP_PAIR_HUB=<link>`: pairs with a 0.x hub (moving from the old agent).
        if let link = ProcessInfo.processInfo.environment["TAILCLIP_PAIR_HUB"], node != nil, hub == nil { _ = pairHub(link) }
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert]) { _, _ in }
        checkForUpdate(force: false)
    }

    /// Sample state for `--snapshot`: what the panel looks like with everything working.
    func loadSampleForSnapshot() {
        listening = true
        access = .alwaysAllow
        peers = [
            Node.PeerState(info: PeerInfo(id: "a", name: "Galaxy S24 Ultra", platform: "android", version: "0.4.0"), online: true),
            Node.PeerState(info: PeerInfo(id: "b", name: "Desktop PC", platform: "windows", version: "0.4.0"), online: true),
            Node.PeerState(info: PeerInfo(id: "c", name: "ThinkPad", platform: "linux", version: "0.4.0"), online: false),
        ]
        newest = Clip(id: "s", origin: "a", originName: "Galaxy S24 Ultra", stamp: 1, kind: "text",
                      text: "Meeting moved to Thursday at 3, same room. Bring the printed draft and the two signed copies.",
                      size: 90, sha256: "", createdAt: ISO8601DateFormatter.now())
    }

    // MARK: group

    var onlinePeers: [Node.PeerState] { peers.filter(\.online) }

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

    func leaveGroup() {
        node?.stop()
        node?.forgetAll()
        node = nil
        hub?.stop()
        hub = nil
        Storage.deleteKey()
        Storage.deleteSecret("hub-token")
        peers = []
        newest = nil
        phase = .welcome
    }

    var inviteLink: String? {
        guard let node else { return nil }
        return Invite(key: node.key, peer: node.me.addr.isEmpty ? nil : node.me.addr).link
    }

    private func startNode(_ key: GroupKey) {
        // A menu bar app that syncs in the background should start with the Mac; the
        // user can turn it off in Settings. Only asked once, on first setup.
        if !UserDefaults.standard.bool(forKey: "loginItemOffered") {
            UserDefaults.standard.set(true, forKey: "loginItemOffered")
            launchAtLogin = true
        }
        let n = Node(key: key, name: deviceName)
        n.onChange = { [weak self] in self?.refresh() }
        n.onReceived = { [weak self] c in self?.received(c) }
        node = n
        n.start()
        phase = .running
        if let base = n.hubURL, let token = Storage.loadSecret("hub-token") { startHub(base: base, token: token) }
        refresh()
    }

    private func refresh() {
        guard let node else { return }
        peers = node.peers
        newest = node.newest
        listening = node.listening
        access = watcher.access
        tailscaleInstalled = Tailnet.cli != nil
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

    private func startHub(base: String, token: String) {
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
        guard let node, !paused else { return }
        switch c {
        case .text(let s):
            let sha = Data(s.utf8).sha256Hex
            guard sha != lastSha else { return }
            lastSha = sha
            node.share(kind: "text", text: s)
            if let hub { Task { await hub.sendText(s) } }
        case .image(let png):
            guard syncFiles else { return }
            let sha = png.sha256Hex
            guard sha != lastSha else { return }
            lastSha = sha
            let url = Storage.blobDir.appendingPathComponent(sha)
            try? png.write(to: url)
            let name = Self.screenshotName()
            node.share(kind: "image", file: url, name: name, mime: "image/png")
            newestFile = url
            if let hub { Task { await hub.sendFile(url, name: name, mime: "image/png", kind: "image") } }
        case .files(let urls):
            guard syncFiles, let url = urls.first(where: { u in (1...150_000_000).contains((try? u.resourceValues(forKeys: [.fileSizeKey]).fileSize) ?? 0) }),
                  let d = try? Data(contentsOf: url, options: .mappedIfSafe) else { return }
            let sha = d.sha256Hex
            guard sha != lastSha else { return }
            lastSha = sha
            let mime = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType ?? "application/octet-stream"
            let kind = mime.hasPrefix("image/") ? "image" : "file"
            node.share(kind: kind, file: url, name: url.lastPathComponent, mime: mime)
            newestFile = url
            if let hub { Task { await hub.sendFile(url, name: url.lastPathComponent, mime: mime, kind: kind) } }
        }
    }

    static func screenshotName() -> String {
        let f = DateFormatter()
        f.dateFormat = "'Screenshot' yyyy-MM-dd 'at' HH.mm.ss'.png'"
        return f.string(from: Date())
    }

    // MARK: everywhere → here

    private func received(_ c: Clip) {
        refresh()
        guard let node, c.origin != node.me.id, c.sha256 != lastSha, !paused else { return }
        lastSha = c.sha256
        // Pass it on to hub-only devices too (the hub drops it if it already has it).
        if c.isText, let t = c.text {
            watcher.write(text: t)
            if let hub { Task { await hub.sendText(t) } }
            return
        }
        guard syncFiles, c.size <= 150_000_000 else { notify("\(c.name ?? "A file") from \(c.originName)", "Too large to download automatically.") ; return }
        Task {
            guard let blob = await node.fetchBlob(c) else { return }
            let (dest, exists) = Storage.uniqueDownload(name: c.name ?? "clip", sha: c.sha256)
            if !exists { try? FileManager.default.copyItem(at: blob, to: dest) }
            newestFile = dest
            if let hub { await hub.sendFile(dest, name: dest.lastPathComponent, mime: c.mime ?? "application/octet-stream", kind: c.kind) }
            if c.isImage && (c.mime == "image/png" || dest.pathExtension.lowercased() == "png") {
                watcher.write(image: dest)
                notify("Image from \(c.originName)", "It’s on your clipboard. Press ⌘V to paste.")
            } else {
                watcher.write(file: dest)
                notify("\(dest.lastPathComponent) from \(c.originName)", "Saved to Downloads/TailClip. Press ⌘V in Finder to paste it.")
            }
        }
    }

    private func receivedFromHub(_ item: HubBridge.Item) {
        guard item.device != deviceName, item.sha256 != lastSha, !paused, let node else { return }
        // A peer's clip already went to the whole group directly; apply its hub copy here
        // (in case the direct push didn't get through) but don't send it on again.
        let fromPeer = node.peers.contains(where: { $0.info.name == item.device })
        lastSha = item.sha256
        // Carry it into the peer group too, so phones and new apps get what hub-only devices copy.
        if item.kind == "text", let t = item.text {
            watcher.write(text: t)
            if !fromPeer { node.share(kind: "text", text: t) }
            return
        }
        guard syncFiles else { return }
        Task {
            guard let hub, let tmp = await hub.download(item) else { return }
            let name = item.filename ?? "clip"
            let (dest, exists) = Storage.uniqueDownload(name: name, sha: item.sha256)
            if !exists { try? FileManager.default.moveItem(at: tmp, to: dest) }
            newestFile = dest
            if item.kind == "image", item.mime == "image/png" { watcher.write(image: dest) } else { watcher.write(file: dest) }
            if !fromPeer { node.share(kind: item.kind, file: dest, name: name, mime: item.mime ?? "application/octet-stream") }
            notify("\(item.kind == "image" ? "Image" : name) from \(item.device)", item.kind == "image" ? "It’s on your clipboard." : "Saved to Downloads/TailClip.")
        }
    }

    // MARK: actions

    func copyNewest() {
        guard let c = newest else { return }
        lastSha = c.sha256
        if c.isText, let t = c.text { watcher.write(text: t) }
        else if let f = newestFile { c.isImage ? watcher.write(image: f) : watcher.write(file: f) }
    }

    func revealNewest() {
        if let f = newestFile { NSWorkspace.shared.activateFileViewerSelecting([f]) }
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

    var launchAtLogin: Bool {
        get { SMAppService.mainApp.status == .enabled }
        set { try? newValue ? SMAppService.mainApp.register() : SMAppService.mainApp.unregister() }
    }

    private func notify(_ title: String, _ body: String) {
        let c = UNMutableNotificationContent()
        c.title = title
        c.body = body
        UNUserNotificationCenter.current().add(UNNotificationRequest(identifier: UUID().uuidString, content: c, trigger: nil))
    }

    // MARK: updates

    func checkForUpdate(force: Bool) {
        let last = UserDefaults.standard.double(forKey: "lastUpdateCheck")
        guard force || Date().timeIntervalSince1970 - last > 6 * 3600, !checkingUpdate else { return }
        checkingUpdate = true
        updateNote = nil
        Task {
            defer { checkingUpdate = false }
            var r = URLRequest(url: URL(string: "https://api.github.com/repos/Bruno-Alumn/TailClip/releases/latest")!)
            r.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
            r.setValue("TailClip-macOS/\(appVersion)", forHTTPHeaderField: "User-Agent")
            guard let (d, _) = try? await URLSession.shared.data(for: r),
                  let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any],
                  let tag = (o["tag_name"] as? String)?.replacingOccurrences(of: "v", with: "") else {
                updateNote = "Couldn’t check for updates."
                return
            }
            UserDefaults.standard.set(Date().timeIntervalSince1970, forKey: "lastUpdateCheck")
            let dmg = (o["assets"] as? [[String: Any]])?.first { ($0["name"] as? String)?.hasSuffix(".dmg") == true }
            if let s = dmg?["browser_download_url"] as? String, let url = URL(string: s), tag.compare(appVersion, options: .numeric) == .orderedDescending {
                update = (tag, url)
            } else {
                update = nil
                updateNote = "You’re on the latest version."
            }
        }
    }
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
