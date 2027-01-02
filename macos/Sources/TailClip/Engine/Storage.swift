import Darwin
import Foundation
import Security

/// Where TailClip keeps things: the group key in the Keychain, the settings in its preferences,
/// everything else in Application Support, received files in ~/Downloads/TailClip.
enum Storage {
    /// Tests put a name of their own here, to stay away from the real keys.
    static var service = "io.github.brunoalumn.tailclip"

    /// Tests bring settings of their own.
    static var settings = UserDefaults.standard

    /// Tests put a folder of their own here.
    static var support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]

    static var supportDir: URL {
        let d = support.appendingPathComponent("TailClip", isDirectory: true)
        try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return d
    }

    static var blobDir: URL {
        let d = supportDir.appendingPathComponent("blobs", isDirectory: true)
        try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        return d
    }

    /// Deletes the saved state files (and any unreadable backups) in `dir`.
    static func forgetGroup(in dir: URL) {
        keeping.withLock {
            for file in stateFiles + allUnreadable {
                let url = dir.appendingPathComponent(file)
                try? FileManager.default.removeItem(at: url)
                if !FileManager.default.fileExists(atPath: url.path) { notKept.remove(url) }
            }
        }
    }

    /// Deletes what is known of the group's devices and clips, and TailClip's own copies of what
    /// was copied and received, not what is in Downloads.
    static func forgetGroup() {
        forgetGroup(in: supportDir)
        try? FileManager.default.removeItem(at: blobDir)
    }

    /// Tests put a folder of their own here.
    static var downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask)[0]

    static var downloadsDir: URL {
        let d = downloads.appendingPathComponent("TailClip", isDirectory: true)
        try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        return d
    }

    // MARK: group key (Keychain)

    /// There is a key, but macOS doesn't hand it over: the keychain is locked, or the user said no.
    private(set) static var keyIsLocked = false

    static func loadKey() -> GroupKey? {
        let q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
            kSecAttrAccount as String: "group-key", kSecReturnData as String: true,
        ]
        var out: AnyObject?
        let status = SecItemCopyMatching(q as CFDictionary, &out)
        keyIsLocked = status != errSecSuccess && status != errSecItemNotFound
        guard status == errSecSuccess, let d = out as? Data else { return nil }
        return GroupKey(bytes: d)
    }

    static func saveKey(_ key: GroupKey) {
        deleteKey()
        let q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
            kSecAttrAccount as String: "group-key", kSecValueData as String: key.bytes,
            kSecAttrLabel as String: "TailClip group key",
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        SecItemAdd(q as CFDictionary, nil)
    }

    static func deleteKey() {
        let q: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: "group-key"]
        SecItemDelete(q as CFDictionary)
    }

    // MARK: state

    struct Saved: Codable {
        var id: String
        var clock: UInt64
        var newest: Clip?
        var peers: [PeerInfo]
        var hubURL: String?
        /// Images and files this Mac can hand out, newest last.
        var blobs: [Blob]?
        /// IDs of the devices taken off the list.
        var removed: Set<String>?
        var pinned: [Clip]?
    }

    /// One of several things that were saved, if it makes sense.
    struct Readable<T: Decodable>: Decodable {
        let it: T?
        init(from d: Decoder) {
            it = try? T(from: d)
            if it == nil { Gaps.of(d).found = true }
        }
    }

    /// Whether something was saved that makes no sense.
    final class Gaps {
        static let key = CodingUserInfoKey(rawValue: "gaps")!
        var found = false
        static func of(_ d: Decoder) -> Gaps { d.userInfo[key] as? Gaps ?? Gaps() }
    }

    struct Blob: Codable, Equatable {
        var sha: String
        var path: String
        /// How the file was when it had these contents. Older versions didn't write all of it down.
        var size: UInt64?
        var date: Double?
        var sec: Int64?
        var nsec: Int64?
        var ino: UInt64?

        init(sha: String, path: String) {
            (self.sha, self.path) = (sha, path)
            var st = stat()
            if stat(path, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG {
                size = UInt64(max(0, st.st_size))
                sec = Int64(st.st_mtimespec.tv_sec)
                nsec = Int64(st.st_mtimespec.tv_nsec)
                ino = UInt64(st.st_ino)
                date = Double(st.st_mtimespec.tv_sec) + Double(st.st_mtimespec.tv_nsec) / 1e9
            }
        }

        init(sha: String, path: String, stat st: stat) {
            (self.sha, self.path) = (sha, path)
            size = UInt64(max(0, st.st_size))
            sec = Int64(st.st_mtimespec.tv_sec)
            nsec = Int64(st.st_mtimespec.tv_nsec)
            ino = UInt64(st.st_ino)
            date = Double(st.st_mtimespec.tv_sec) + Double(st.st_mtimespec.tv_nsec) / 1e9
        }
    }

    static let stateFile = "state.json"
    static let newestFile = "newest.json"
    static let pinnedFile = "pinned.json"
    static let stateFiles = [stateFile, newestFile, pinnedFile]

    /// Raw on-disk status of an optional sidecar file (`newest.json` or `pinned.json`) as loaded.
    enum SavedBytes: Equatable, Sendable {
        case absent
        case data(Data)
    }

    struct Loaded {
        var state: Saved?
        var unreadable: URL?
        /// Non-nil when `state.json` existed and decoded cleanly without gaps or legacy clip fields.
        var stateBytes: Data?
        /// Non-nil when `newest.json` on disk already matches `state?.newest`.
        var newestBytes: SavedBytes?
        /// Non-nil when `pinned.json` on disk already matches `state?.pinned`.
        var pinnedBytes: SavedBytes?
    }

    /// Metadata-only projection written to `state.json`, with sorted `peers` and `removed` so
    /// encoded bytes are deterministic across mutations.
    private struct Meta: Encodable {
        var id: String
        var clock: UInt64
        var peers: [PeerInfo]
        var hubURL: String?
        var blobs: [Blob]?
        var removed: [String]?

        init(_ s: Saved) {
            id = s.id
            clock = s.clock
            peers = s.peers.sorted { $0.id < $1.id }
            hubURL = s.hubURL
            blobs = s.blobs
            removed = s.removed.map { $0.sorted() }
        }
    }

    /// Encodes `state.json` metadata without `newest` or `pinned`.
    static func encodeMeta(_ s: Saved) throws -> Data {
        try jsonEncoder.encode(Meta(s))
    }

    /// Encodes `newest.json` or `pinned.json`. `Clip` has no dictionary or set fields, so omitting
    /// `.sortedKeys` avoids unnecessary key sorting on multi-MB clips.
    static func encodeClip<T: Encodable>(_ value: T) throws -> Data {
        try JSONEncoder().encode(value)
    }

    /// Loads `state.json`, `newest.json`, and `pinned.json` independently, falling back to legacy
    /// inline `newest`/`pinned` in `state.json` when the split sidecar files are not present yet.
    static func load(from dir: URL) -> Loaded {
        keeping.lock()
        defer { keeping.unlock() }
        let stateURL = dir.appendingPathComponent(stateFile)
        let newestURL = dir.appendingPathComponent(newestFile)
        let pinnedURL = dir.appendingPathComponent(pinnedFile)
        let fm = FileManager.default
        var unreadable: URL?
        func note(_ file: URL) {
            let kept = keep(file) ?? file
            if unreadable == nil { unreadable = kept }
        }

        var state: Saved?
        var stateBytes: Data?
        if fm.fileExists(atPath: stateURL.path) {
            let gaps = Gaps(), decoder = JSONDecoder()
            decoder.userInfo[Gaps.key] = gaps
            let raw = try? Data(contentsOf: stateURL)
            state = raw.flatMap { try? decoder.decode(Saved.self, from: $0) }
            if state == nil || gaps.found {
                note(stateURL)
            } else if state?.newest == nil, state?.pinned == nil {
                stateBytes = raw
            }
        }

        var newest: Clip?
        var newestBytes: SavedBytes?
        if fm.fileExists(atPath: newestURL.path) {
            let raw = try? Data(contentsOf: newestURL)
            if let raw, let clip = try? JSONDecoder().decode(Clip.self, from: raw) {
                newest = clip
                newestBytes = .data(raw)
            } else {
                note(newestURL)
                newest = state?.newest
            }
        } else {
            newest = state?.newest
            if newest == nil { newestBytes = .absent }
        }

        var pinned: [Clip]?
        var pinnedBytes: SavedBytes?
        if fm.fileExists(atPath: pinnedURL.path) {
            let gaps = Gaps(), decoder = JSONDecoder()
            decoder.userInfo[Gaps.key] = gaps
            let raw = try? Data(contentsOf: pinnedURL)
            let items = raw.flatMap { try? decoder.decode([Readable<Clip>].self, from: $0) }
            if let items {
                let good = items.compactMap(\.it)
                if gaps.found {
                    note(pinnedURL)
                    pinned = good.isEmpty ? state?.pinned : good
                } else {
                    pinned = good
                    if !good.isEmpty {
                        pinnedBytes = raw.map(SavedBytes.data)
                    }
                }
            } else {
                note(pinnedURL)
                pinned = state?.pinned
            }
        } else {
            pinned = state?.pinned
            if pinned?.isEmpty ?? true { pinnedBytes = .absent }
        }

        if state != nil {
            state?.newest = newest
            state?.pinned = pinned
        } else if newest != nil || !(pinned?.isEmpty ?? true) {
            state = Saved(id: "", clock: 0, newest: newest, peers: [], hubURL: nil, blobs: nil, removed: nil, pinned: pinned)
        }
        return Loaded(state: state, unreadable: unreadable, stateBytes: stateBytes, newestBytes: newestBytes, pinnedBytes: pinnedBytes)
    }

    /// Also returns where the old file is, if not all of it could be read: the next one replaces it.
    static func loadState(from dir: URL) -> (state: Saved?, unreadable: URL?) {
        let loaded = load(from: dir)
        return (loaded.state, loaded.unreadable)
    }

    static func unreadableNames(for base: String) -> [String] {
        ["", "-2", "-3", "-4", "-5"].map { "\(base).unreadable\($0).json" }
    }

    /// What the file is called then. An accident can happen more than once, and what an earlier one
    /// left may be all there is of it.
    static let unreadable = unreadableNames(for: "state")

    /// All unreadable backup names across the split state files.
    static let allUnreadable = ["state", "newest", "pinned"].flatMap(unreadableNames(for:))

    /// Files that couldn't be kept yet. Nothing is saved over those.
    private static var notKept: Set<URL> = []
    /// Held from the look at what is there until it is kept: two at once would take the same name.
    private static let keeping = NSRecursiveLock()

    /// Keeps a file that can't be read, or not all of it, under the first of those names that is
    /// free. Returns where it is.
    private static func keep(_ file: URL) -> URL? {
        keeping.lock()
        defer { keeping.unlock() }
        let base = file.deletingPathExtension().lastPathComponent
        let names = unreadableNames(for: base).map { file.deletingLastPathComponent().appendingPathComponent($0) }
        let kept = names.first { !FileManager.default.fileExists(atPath: $0.path) } ?? names.last!
        // One that nobody may read can still be moved.
        let isKept = !FileManager.default.fileExists(atPath: file.path) || copy(file, to: kept) || rename(file.path, kept.path) == 0
        Log.info("couldn't read all of \(file.path)" + (isKept ? ", see \(kept.lastPathComponent)" : ", nor keep it"))
        if isKept { notKept.remove(file) } else { notKept.insert(file) }
        return isKept ? kept : nil
    }

    private static func copy(_ file: URL, to kept: URL) -> Bool {
        guard let d = try? Data(contentsOf: file), (try? d.write(to: kept, options: [.atomic])) != nil else { return false }
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: kept.path)
        return true
    }

    /// Writes `data` atomically to `file` with 0600 permissions, keeping any unreadable file first.
    static func writeFile(_ data: Data, to file: URL) -> Error? {
        do {
            // In one step: whoever reads it meanwhile would keep the old one once more.
            try keeping.withLock {
                guard !notKept.contains(file) || keep(file) != nil else { throw CocoaError(.fileWriteNoPermission) }
                try data.write(to: file, options: [.atomic])
            }
        } catch {
            return error
        }
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
        return nil
    }

    /// Removes `file` if it exists, keeping any unreadable file first.
    static func removeFile(_ file: URL) -> Error? {
        keeping.withLock {
            guard !notKept.contains(file) || keep(file) != nil else { return CocoaError(.fileWriteNoPermission) }
            guard FileManager.default.fileExists(atPath: file.path) else { return nil }
            do {
                try FileManager.default.removeItem(at: file)
            } catch let e as CocoaError where e.code == .fileNoSuchFile {
                return nil
            } catch {
                return error
            }
            return nil
        }
    }

    /// Returns what went wrong, if it isn't on the disk now.
    /// Writes `newest.json` and `pinned.json` before atomically replacing `state.json`, so a crash
    /// mid-migration from a legacy monolithic `state.json` never loses data.
    @discardableResult
    static func saveState(_ s: Saved, to dir: URL) -> Error? {
        do {
            let newest = try s.newest.map { try encodeClip($0) }
            let pinned = try (s.pinned.flatMap { $0.isEmpty ? nil : $0 }).map { try encodeClip($0) }
            let meta = try encodeMeta(s)
            let newestURL = dir.appendingPathComponent(newestFile)
            if let newest {
                if let e = writeFile(newest, to: newestURL) { return e }
            } else if let e = removeFile(newestURL) {
                return e
            }
            let pinnedURL = dir.appendingPathComponent(pinnedFile)
            if let pinned {
                if let e = writeFile(pinned, to: pinnedURL) { return e }
            } else if let e = removeFile(pinnedURL) {
                return e
            }
            return writeFile(meta, to: dir.appendingPathComponent(stateFile))
        } catch {
            return error
        }
    }

    /// How many images and files this Mac keeps for others to fetch.
    static let keepBlobs = 20

    /// Deletes all but the most recent files from a blob folder, and what nobody went on with
    /// for a day. Those named by `keeping` stay.
    static func pruneBlobs(in dir: URL, keeping: Set<String?>) {
        let files = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
        let dated = files.filter { !keeping.contains($0.lastPathComponent) }.map { u in
            (u, (try? u.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast)
        }
        for (u, day) in dated where u.pathExtension == "part" && day.timeIntervalSinceNow < -86_400 { try? FileManager.default.removeItem(at: u) }
        for (u, _) in dated.filter({ $0.0.pathExtension != "part" }).sorted(by: { $0.1 > $1.1 }).dropFirst(max(0, keepBlobs - (files.count - dated.count))) {
            try? FileManager.default.removeItem(at: u)
        }
    }

    /// A file name from another device, made safe to save under: its last path component,
    /// short enough for the disk.
    static func safeFileName(_ name: String) -> String {
        // As Unicode scalars: Swift takes a "/" with an accent on it for another character.
        var s = name.unicodeScalars.split(separator: "/", omittingEmptySubsequences: false).last.map { String($0) } ?? ""
        s = String(String.UnicodeScalarView(s.unicodeScalars.map { isUnseen($0) ? "_" : $0 }))
        if s.utf8.count > 200 {
            let ext = (s as NSString).pathExtension
            let tail = ext.isEmpty || ext.utf8.count > 20 ? "" : ".\(ext)"
            while s.utf8.count > 200 - tail.utf8.count { s.removeLast() }
            s += tail
        }
        return ["", ".", ".."].contains(s) ? "clip" : s
    }

    /// What can't be seen in a name, or turns the direction of the text around, so that "exe" stands
    /// where "txt" would. Not the two that join and part letters: Persian and many emoji need them.
    private static func isUnseen(_ c: Unicode.Scalar) -> Bool {
        switch c.value {
        case 0xAD, 0x61C, 0x180E, 0x200B, 0x200E, 0x200F, 0x2028...0x202E, 0x2060...0x206F, 0xFEFF: true
        default: c.properties.generalCategory == .control
        }
    }

    /// Where a file called `name` is in ~/Downloads/TailClip, or would go: "a.pdf", "a (2).pdf"
    /// and so on. Also whether it is there, with that SHA-256. Only files of its `size` are read.
    static func findSaved(name: String, sha: String, size: UInt64) -> (URL, exists: Bool) {
        placing.withLock { lookFor(name: name, sha: sha, size: size) }
    }

    /// The same for who holds `placing` already.
    private static func lookFor(name: String, sha: String, size: UInt64) -> (URL, exists: Bool) {
        // Another device chose the name; it must not lead out of this folder.
        let name = safeFileName(name), dir = downloadsDir
        for n in 1..<1000 {
            let url = dir.appendingPathComponent(FileBundle.numbered(name, n, folder: false))
            var now = stat()
            // Also a link that leads nowhere is something that is there.
            guard lstat(url.path, &now) == 0 else { return (url, false) }
            if stat(url.path, &now) == 0, now.st_mode & S_IFMT == S_IFREG, now.st_size == size, Node.Contents(url)?.sha == sha { return (url, true) }
        }
        return (dir.appendingPathComponent("\(UUID().uuidString)-\(name)"), false)
    }

    /// Puts a file into ~/Downloads/TailClip, next to what is there, and says where it is now.
    /// Nobody sees half of it. With `moving`, `from` is gone afterwards; if this fails, it stays.
    static func save(_ from: URL, name: String, sha: String, moving: Bool = false) throws -> URL {
        let size = (try FileManager.default.attributesOfItem(atPath: from.path)[.size] as? NSNumber)?.uint64Value ?? 0
        let part = downloadsDir.appendingPathComponent(".\(UUID().uuidString).part")
        defer { try? FileManager.default.removeItem(at: part) }
        func place(_ file: URL) throws -> URL {
            // From the look to the move: what is there now can be a bundle's that isn't saved after all.
            try placing.withLock {
                while true {
                    let (to, exists) = lookFor(name: name, sha: sha, size: size)
                    if exists { return to }
                    // If another file of that name came first: the next name, then.
                    do { try moveNew(file, to) } catch let e as POSIXError where e.code == .EEXIST { continue }
                    return to
                }
            }
        }
        func copied() throws -> URL {
            let (there, exists) = findSaved(name: name, sha: sha, size: size)
            if exists { return there }
            try FileManager.default.copyItem(at: from, to: part)
            return try place(part)
        }
        guard moving else { return try copied() }
        // Straight there, unless it comes from another disk.
        let to: URL
        do { to = try place(from) } catch let e as POSIXError where e.code == .EXDEV { to = try copied() }
        try? FileManager.default.removeItem(at: from)
        return to
    }

    /// Held while a name is looked for or taken, so that no clip sees another one's half done.
    /// Other programs don't have it: a name can still be taken in between.
    static let placing = NSLock()

    /// Moves a file or folder to where nothing is. FileManager looks first, and by then something may be there.
    static func moveNew(_ from: URL, _ to: URL) throws {
        if renamex_np(from.path, to.path, UInt32(RENAME_EXCL)) == 0 { return }
        guard errno == ENOTSUP else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        // Not every file system can. Only one can create the name, and then replaces what it created.
        let folder = from.hasDirectoryPath || (try? from.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true
        let made = folder ? mkdir(to.path, 0o700) : open(to.path, O_CREAT | O_EXCL | O_WRONLY, 0o600)
        guard made >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        if !folder { close(made) }
        if rename(from.path, to.path) != 0 {
            let why = errno
            _ = folder ? rmdir(to.path) : unlink(to.path)
            throw POSIXError(POSIXErrorCode(rawValue: why) ?? .EIO)
        }
    }
}

/// What Tailscale says about this tailnet. TailClip only talks on Tailscale addresses.
enum Tailnet {
    struct Status {
        var selfIP: String?
        var selfName: String?
        /// Online devices of the same Tailscale user: (IPv4, host name).
        var online: [(String, String)]
        /// Online devices of other users, and tagged ones, by IPv4 address. Nobody looks for
        /// TailClip there, but one that joined with an invite isn't offline either.
        var others: [String]
    }

    /// The Tailscale CLI, wherever it's installed. A Finder-launched app has a minimal PATH.
    /// Looked for each time: Tailscale can be installed while TailClip is running.
    static var cli: String? {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        return firstTool(in: [
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale", "\(home)/.local/bin/tailscale", "/usr/bin/tailscale",
        ])
    }

    /// Tailscale's app. There is none if only its command line tool is installed, with Homebrew for one.
    static var app: URL? {
        let app = "/Applications/Tailscale.app"
        return FileManager.default.fileExists(atPath: app) ? URL(fileURLWithPath: app) : nil
    }

    static func firstTool(in candidates: [String]) -> String? {
        candidates.first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    static func status() -> Status? {
        guard let cli, let data = run(cli, ["status", "--json"], asCLI) else { return nil }
        return parse(data)
    }

    /// Tailscale's Mac app is its command line tool too, and goes by variables that only a shell
    /// sets to tell which of them is wanted. An app opened from Finder or at login has none of them.
    static let asCLI = ProcessInfo.processInfo.environment.merging(["TAILSCALE_BE_CLI": "1"]) { $1 }

    /// Runs a tool and returns what it printed, or nil if it failed or didn't finish in time.
    /// One that hangs would hold on to one of the few threads all syncing shares, every round.
    static func run(_ tool: String, _ arguments: [String], _ environment: [String: String]? = nil, timeout: TimeInterval = 10) -> Data? {
        let p = Process()
        p.environment = environment
        p.executableURL = URL(fileURLWithPath: tool)
        p.arguments = arguments
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = FileHandle.nullDevice
        do { try p.run() } catch { return nil }
        let late = DispatchWorkItem { if p.isRunning { p.terminate() } }
        DispatchQueue.global().asyncAfter(deadline: .now() + timeout, execute: late)
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        late.cancel()
        return p.terminationStatus == 0 ? data : nil
    }

    /// Reads the answer of `tailscale status --json`.
    static func parse(_ data: Data) -> Status? {
        guard let v = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let me = v["Self"] as? [String: Any] else { return nil }
        func v4(_ n: [String: Any]) -> String? { (n["TailscaleIPs"] as? [String])?.first { $0.contains(".") } }
        let user = me["UserID"] as? Int
        var online: [(String, String)] = [], others: [String] = []
        for case let peer as [String: Any] in (v["Peer"] as? [String: Any] ?? [:]).values {
            guard peer["Online"] as? Bool == true, let ip = v4(peer) else { continue }
            if user != nil, peer["UserID"] as? Int == user { online.append((ip, peer["HostName"] as? String ?? "")) } else { others.append(ip) }
        }
        return Status(selfIP: v4(me), selfName: me["HostName"] as? String, online: online, others: others)
    }

    /// Whether `addr` can be another device's: an IPv4 address of Tailscale's, or this Mac itself in
    /// tests, and a port, written the one usual way. Addresses come from other devices, and the
    /// group's key goes along with every call: never to a name, or to a device outside Tailscale.
    static func isPeerAddress(_ addr: String) -> Bool {
        let parts = addr.split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count == 2, let port = UInt16(parts[1]), port != 0 else { return false }
        let ip = parts[0].split(separator: ".", omittingEmptySubsequences: false).compactMap { UInt8($0) }
        // Written out again it is the same, so nothing else was in there.
        guard ip.count == 4, Array("\(ip.map(String.init).joined(separator: ".")):\(port)".utf8) == Array(addr.utf8) else { return false }
        return ip[0] == 127 || inRange(String(parts[0]))
    }

    /// Whether another device may be called at `addr`.
    static func mayCall(_ addr: String) -> Bool { isPeerAddress(addr) && staysInside(addr) }

    /// Whether a call to `addr` stays inside Tailscale, given this Mac's own address there and
    /// the one the system would send it from. With Tailscale off, or to a device that has left
    /// the tailnet, a call to a Tailscale address goes out over whatever network there is:
    /// whoever answers there would get the clip, and could answer with one.
    static func staysInside(_ addr: String, me: () -> String? = localIP, sentFrom: (String) -> String? = sentFrom) -> Bool {
        let to = String(addr.prefix { $0 != ":" })
        // Where nothing can be sent at all, nothing leaks either.
        guard inRange(to), let from = sentFrom(to) else { return true }
        return from == me()
    }

    /// The same rule for a 0.x hub, which may also be on the home network: whether `host`, found at
    /// the addresses `found`, may be called. A name of Tailscale's (`*.ts.net`) that leads somewhere
    /// else is not that hub.
    static func hubStaysInside(_ host: String, found: [String], me: () -> String? = localIP, sentFrom: (String) -> String? = sentFrom) -> Bool {
        var name = host.lowercased()
        while name.hasSuffix(".") { name.removeLast() }
        // Which one is called isn't known, so it has to be fine for all of them.
        return !found.isEmpty && found.allSatisfy { ip in
            if ip.lowercased().hasPrefix("fd7a:115c:a1e0:") { return me() != nil }
            return inRange(ip) ? staysInside(ip, me: me, sentFrom: sentFrom) : !name.hasSuffix(".ts.net")
        }
    }

    /// The addresses of a host. Waits for the network.
    static func addresses(of host: String) -> [String] {
        var hints = addrinfo(), first: UnsafeMutablePointer<addrinfo>?
        hints.ai_socktype = SOCK_STREAM
        guard getaddrinfo(host, nil, &hints, &first) == 0, let first else { return [] }
        defer { freeaddrinfo(first) }
        return sequence(first: first, next: { $0.pointee.ai_next }).compactMap {
            var name = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            return getnameinfo($0.pointee.ai_addr, $0.pointee.ai_addrlen, &name, socklen_t(name.count), nil, 0, NI_NUMERICHOST) == 0 ? String(cString: name) : nil
        }
    }

    /// Tailscale's addresses, 100.64.0.0/10.
    private static func inRange(_ ip: String) -> Bool {
        let b = ip.split(separator: ".", omittingEmptySubsequences: false).map { UInt8($0) }
        guard b.count == 4, let first = b[0], let second = b[1], b[2] != nil, b[3] != nil else { return false }
        return first == 100 && second & 0xC0 == 64
    }

    /// The address this Mac would send from to reach an IPv4 address. Asking sends nothing.
    static func sentFrom(_ ip: String) -> String? {
        var to = sockaddr_in()
        to.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        to.sin_family = sa_family_t(AF_INET)
        to.sin_port = in_port_t(9).bigEndian
        guard inet_pton(AF_INET, ip, &to.sin_addr) == 1 else { return nil }
        let s = socket(AF_INET, SOCK_DGRAM, 0)
        guard s >= 0 else { return nil }
        defer { close(s) }
        var size = socklen_t(MemoryLayout<sockaddr_in>.size)
        var from = sockaddr_in()
        let found = withUnsafePointer(to: &to) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(s, $0, size) }
        } == 0 && withUnsafeMutablePointer(to: &from) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(s, $0, &size) }
        } == 0
        guard found, from.sin_addr.s_addr != 0 else { return nil }
        let b = withUnsafeBytes(of: from.sin_addr.s_addr) { Array($0) }
        return "\(b[0]).\(b[1]).\(b[2]).\(b[3])"
    }

    /// This Mac's Tailscale IPv4, read from the network interfaces (cheap, no CLI).
    /// Only utun interfaces count: other networks can use 100.64.0.0/10 too.
    static func localIP() -> String? {
        var ifap: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifap) == 0, let first = ifap else { return nil }
        defer { freeifaddrs(ifap) }
        for p in sequence(first: first, next: { $0.pointee.ifa_next }) {
            let ifa = p.pointee
            guard let sa = ifa.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET),
                  String(cString: ifa.ifa_name).hasPrefix("utun") else { continue }
            let addr = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee.sin_addr }
            let b = withUnsafeBytes(of: addr.s_addr) { Array($0) }
            if b[0] == 100, b[1] & 0xC0 == 64 { return "\(b[0]).\(b[1]).\(b[2]).\(b[3])" }
        }
        return nil
    }
}

extension Storage.Saved {
    /// Reads what can be read. One thing that is missing or makes no sense must not cost this Mac its
    /// ID, or someone their pinned texts.
    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        func one<T: Decodable>(_ key: CodingKeys) -> T? {
            guard c.contains(key), (try? c.decodeNil(forKey: key)) != true else { return nil }
            let read = try? c.decode(T.self, forKey: key)
            if read == nil { Storage.Gaps.of(d).found = true }
            return read
        }
        func each<T: Decodable>(_ key: CodingKeys) -> [T]? { (one(key) as [Storage.Readable<T>]?)?.compactMap(\.it) }
        self.init(id: one(.id) ?? "", clock: one(.clock) ?? 0, newest: one(.newest), peers: each(.peers) ?? [], hubURL: one(.hubURL),
                  blobs: each(.blobs), removed: each(.removed).map(Set.init), pinned: each(.pinned))
    }
}
