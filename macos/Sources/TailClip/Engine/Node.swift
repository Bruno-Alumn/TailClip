import CryptoKit
import Foundation
import Network

/// This Mac's node in the TailClip peer group: finds peers over Tailscale, keeps the
/// newest clip, pushes local copies, serves images and files to peers that fetch them.
final class Node {
    struct PeerState: Equatable {
        var info: PeerInfo
        var online: Bool
        /// When it stopped answering, if it did since we started.
        var lost: Date?
    }

    let key: GroupKey
    private let token: String
    private let dir: URL
    private var blobDir: URL { dir.appendingPathComponent("blobs", isDirectory: true) }
    private let q = DispatchQueue(label: "tailclip.node")
    /// Writes what was copied here to disk, while the clip is on its way already.
    private let disk = DispatchQueue(label: "tailclip.disk", qos: .utility, autoreleaseFrequency: .workItem)
    /// Held while writing state files, so an older state never lands on top of a newer one.
    private let saving = NSLock()
    /// Coalesces rapid async saves so at most one write is queued on `disk` at a time.
    private let pendingLock = NSLock()
    private var saveQueued = false
    /// The disk doesn't have what it should, and how often that began. To use with `saving` held.
    private var unsaved = false, failures = 0
    /// Nothing is written any more: this Mac has left the group. The same.
    private var ended = false
    /// Last bytes written to (or loaded cleanly from) `state.json`, `newest.json`, `pinned.json`.
    /// To use with `saving` held (on `disk`, except during `init`).
    private var lastSavedState: Data?
    private var lastSavedNewest: Storage.SavedBytes?
    private var lastSavedPinned: Storage.SavedBytes?
    /// Last clip values matching `lastSavedNewest`/`lastSavedPinned`, avoiding multi-MB re-encoding.
    private var lastSavedNewestClip: Clip?
    private var lastSavedPinnedClips: [Clip]?
    /// How soon it is tried again. Tests don't wait that long.
    var firstWait: TimeInterval = 5
    let server = HTTPServer()
    private let session: URLSession
    /// For images and files.
    private let files: URLSession
    private let early = Early()
    private var monitor: NWPathMonitor?
    private var timer: DispatchSourceTimer?
    private var networkChange: DispatchWorkItem?
    /// The round that is under way. A new one takes its place.
    private var asking: Task<Void, Never>?
    var lastLook = Date.distantPast
    /// When Tailscale was last asked who is there.
    var lastScan = Date.distantPast

    /// This Mac as other devices know it. The app reads it on the main thread while the
    /// address changes on the node's queue, so everyone outside that queue asks through it.
    var me: PeerInfo { q.sync { myself } }
    private var myself: PeerInfo
    private var clock: UInt64
    /// What was copied, received or given to this Mac last.
    private var newestClip: Clip?
    /// The group's newest clip, while `newestClip` is one that was given to this Mac only.
    private var behind: Clip?
    /// The newest clip that every device has: the one to compare and hand over.
    private var sharedClip: Clip? { newestClip?.to == nil ? newestClip : behind }
    /// The newest clip and those before it. Never written to disk, except what is pinned.
    private var recents = RecentClips()
    /// This Mac left the group. An answer still on its way must not bring any of it back.
    private var left = false
    private var hasLeft: Bool { q.sync { left } }
    private var peerMap: [String: PeerState] = [:]
    /// IDs of the devices taken off the list, see `remove`.
    private var removed: Set<String> = []
    private var notTailClip: [String: Date] = [:]
    /// When a device was heard from last, by its ID.
    private var lastHeard: [String: DispatchTime] = [:]
    /// What each device can take, by its ID, going by what came from it last.
    private var takes: [String: Accepts] = [:]
    /// Until when a device gets no files along with clips, by its ID: one took too long.
    private var withoutFiles: [String: Date] = [:]
    /// Whether an image or file is fetched here without anyone asking for it. A small one can then
    /// come along with its clip.
    var fetchesFiles: Bool {
        get { q.sync { fetching } }
        set { q.sync { fetching = newValue } }
    }
    private var fetching = true
    /// Images and files this Mac can hand out, newest last.
    private var blobs: [Storage.Blob] = []
    /// The SHA-256 of those that were copied here and that no other device can have yet.
    private var unsent: Set<String> = []
    /// Those of them that have other contents by now, as they were when that was noticed.
    private var edited: [String: Storage.Blob] = [:]
    /// The 0.x hub this Mac passes clips to and from, if it's paired with one.
    var hubURL: String? {
        get { q.sync { hub } }
        set { q.sync { hub = newValue }; saveSoon() }
    }
    private var hub: String?

    /// How often something happened that a wait for a file has to know of, and those waits.
    private var stirs = 0
    private var naps: [UUID: Task<Bool, Never>] = [:]
    /// How many images and files are being fetched right now, not only waited for.
    private var fetches = 0
    var isFetching: Bool { q.sync { fetches > 0 } }
    /// An image or file that is being fetched or waited for. Once its clip is taken off the list, it is
    /// `off`: what is here of it goes, and nobody gets it.
    private final class Coming {
        let sha: String
        var off = false
        /// What is asking a device for it right now.
        var asking: Task<Bool, Never>?
        init(_ sha: String) { self.sha = sha }
    }
    private var coming: [Coming] = []

    /// How much of the large files that are on their way is here, in percent, by SHA-256.
    private var arriving: [String: Int] = [:]
    /// How much of this clip's file has arrived, in percent, while a large one is on its way.
    func arriving(_ c: Clip) -> Int? { q.sync { arriving[c.sha256] } }

    /// If not all that was saved could be read: where the old file is.
    let unreadable: URL?

    /// Called on the main queue.
    var onReceived: (Clip) -> Void = { _ in }
    var onChange: () -> Void = {}

    /// `dir` holds the node's state and the images and files it hands out.
    init(key: GroupKey, name: String, dir: URL = Storage.supportDir) {
        self.key = key
        self.dir = dir
        token = key.requestToken
        try? FileManager.default.createDirectory(at: dir.appendingPathComponent("blobs"), withIntermediateDirectories: true)
        let loaded = Storage.load(from: dir)
        let saved = loaded.state
        unreadable = loaded.unreadable
        lastSavedState = loaded.stateBytes
        lastSavedNewest = loaded.newestBytes
        lastSavedPinned = loaded.pinnedBytes
        lastSavedNewestClip = loaded.newestBytes != nil ? saved?.newest : nil
        lastSavedPinnedClips = loaded.pinnedBytes != nil ? (saved?.pinned ?? []) : nil
        myself = PeerInfo(id: saved.flatMap { $0.id.isEmpty ? nil : $0.id } ?? newID(),
                          name: name, platform: platformName, version: appVersion)
        clock = max(saved?.clock ?? 0, saved?.newest?.stamp ?? 0)
        newestClip = saved?.newest
        recents = RecentClips(pinned: saved?.pinned ?? [])
        if let newestClip { recents.add(newestClip) }
        hub = saved?.hubURL
        removed = saved?.removed ?? []
        for p in saved?.peers ?? [] { peerMap[p.id] = PeerState(info: p, online: false) }
        blobs = (saved?.blobs ?? []).filter { FileManager.default.fileExists(atPath: $0.path) }
        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 3
        cfg.timeoutIntervalForResource = 600
        cfg.waitsForConnectivity = false
        // Straight to the device: a proxy set for the web can't reach the tailnet.
        cfg.connectionProxyDictionary = [:]
        session = URLSession(configuration: cfg, delegate: StayingThere(), delegateQueue: nil)
        // A large file on a slow link may take its time, as long as it keeps coming.
        cfg.timeoutIntervalForResource = 86_400
        files = URLSession(configuration: cfg, delegate: StayingThere(), delegateQueue: nil)
        server.allows = { [weak self] headers in self?.holdsKey(headers) ?? false }
        server.accepts = { [weak self] in self?.accepts ?? Accepts() }
        server.handler = { [weak self] r in self?.handle(r) ?? .notFound }
        server.onFailure = { [weak self] in self?.changed() }
        Storage.pruneBlobs(in: blobDir, keeping: [newestClip?.sha256])
        save()
    }

    deinit {
        session.invalidateAndCancel()
        files.invalidateAndCancel()
    }

    var newest: Clip? { q.sync { newestClip } }
    /// The newest clip, the pinned ones, and the others sent or received lately.
    var recent: [Clip] { q.sync { recents.clips } }
    var peers: [PeerState] { q.sync { Array(peerMap.values) }.sorted { $0.info.name.localizedStandardCompare($1.info.name) == .orderedAscending } }
    var listening: Bool { server.boundIP != nil }

    func rename(_ name: String) {
        q.sync { myself.name = name }
        saveSoon()
    }

    /// The SHA-256 of the pinned texts.
    var pinned: Set<String> { q.sync { Set(recents.pinned.map(\.sha256)) } }

    /// See `RecentClips.pin`.
    @discardableResult
    func pin(_ sha: String, _ on: Bool) -> Bool {
        guard q.sync(execute: { recents.pin(sha, on) }) else { return false }
        changed()
        saveSoon()
        return true
    }

    /// Forgets the recent clips but the newest and what is pinned. The other devices no longer get
    /// the images and files that go, and this Mac's own copies are deleted a moment later. The
    /// user's files stay where they are.
    func clearRecent() {
        let (kept, gone) = q.sync {
            recents.clear()
            let kept = Set([newestClip, behind].compactMap { $0?.sha256 }), gone = Set(blobs.map(\.sha)).subtracting(kept)
            for c in coming where !kept.contains(c.sha) {
                c.off = true
                c.asking?.cancel()
                stir()
            }
            blobs.removeAll { gone.contains($0.sha) }
            unsent.subtract(gone)
            return (kept, gone)
        }
        changed()
        let now = Date()
        disk.async { [self] in
            save()
            sweep({ !kept.contains($0) }, gone: gone, since: now)
        }
    }

    /// Forgets one of the recent clips, as `clearRecent` does with all of them. On this Mac only.
    /// If its image or file is on its way, that ends. Returns false if it can't be removed.
    @discardableResult
    func removeRecent(_ sha: String) -> Bool {
        let (done, gone): (Bool, Bool) = q.sync {
            guard recents.canRemove(sha) else { return (false, false) }
            recents.remove(sha)
            for c in coming where c.sha == sha {
                c.off = true
                c.asking?.cancel()
                // For who waits for a device that has it.
                stir()
            }
            // The group's newest clip, behind one that was for this Mac alone: the others may ask for it.
            guard behind?.sha256 != sha else { return (true, false) }
            blobs.removeAll { $0.sha == sha }
            unsent.remove(sha)
            return (true, true)
        }
        if done { changed() }
        let now = Date()
        if gone {
            disk.async { [self] in
                save()
                sweep({ $0 == sha }, gone: [sha], since: now)
            }
        }
        return done
    }

    /// Deletes this Mac's own copies that are `over`, by their SHA-256: those that are `gone` from the list since
    /// `then`, and what else has been there for a while. What isn't held yet but was written a moment
    /// ago is about to be, or is still on its way.
    private func sweep(_ over: (String) -> Bool, gone: Set<String>, since then: Date) {
        for file in (try? FileManager.default.contentsOfDirectory(at: blobDir, includingPropertiesForKeys: nil)) ?? [] {
            let name = file.lastPathComponent, sha = String(name.prefix { $0 != "." })
            guard isSha256(sha), over(sha) else { continue }
            let settled: TimeInterval = gone.contains(name) || name == "\(sha).part" ? 0 : 60
            guard let day = (try? FileManager.default.attributesOfItem(atPath: file.path))?[.modificationDate] as? Date, day + settled <= then else { continue }
            // Copied or received once more meanwhile, it stays.
            q.sync { if !blobs.contains(where: { $0.sha == sha }) { try? FileManager.default.removeItem(at: file) } }
        }
    }

    // MARK: lifecycle

    func start() {
        askEveryone()
        // Ask again whenever the network (or Tailscale) changes. That takes several steps, and
        // the first call only says how things are now.
        let m = NWPathMonitor()
        var first = true
        m.pathUpdateHandler = { [weak self] _ in
            guard let self, !first else { first = false; return }
            networkChange?.cancel()
            let change = DispatchWorkItem { [weak self] in self?.askEveryone() }
            networkChange = change
            q.asyncAfter(deadline: .now() + 1.5, execute: change)
        }
        m.start(queue: q)
        monitor = m
        // A device that comes or returns says hello itself; a slow round finds what that missed.
        let t = DispatchSource.makeTimerSource(queue: q)
        t.schedule(deadline: .now() + 60, repeating: 60, leeway: .seconds(15))
        t.setEventHandler { [weak self] in
            guard let self else { return }
            // macOS doesn't report every change of Tailscale's address, and a listener can fail
            // while nothing changes. Without this, the Mac would stay deaf until the next change.
            if Tailnet.localIP() != server.boundIP { return askEveryone() }
            guard isRoundDue(at: Date()) else { return }
            lastLook = Date()
            let scan = isScanDue(at: Date())
            Task.detached { if scan { await self.discover() } else { await self.catchUp(onlyMissing: true) } }
        }
        t.resume()
        timer = t
    }

    /// Rounds are rare unless there is someone to look for: a device that went missing within the
    /// last hour, or the first one.
    func isRoundDue(at now: Date) -> Bool {
        let looking = peerMap.isEmpty || peerMap.values.contains { p in !p.online && p.lost.map { now.timeIntervalSince($0) < 3600 } ?? false }
        return looking || now.timeIntervalSince(lastLook) >= 300 - 15
    }

    /// Whether a round is to ask Tailscale who is there. That starts its command line tool, which
    /// takes more than all else this Mac does at rest; a device that is known can be asked itself.
    func isScanDue(at now: Date) -> Bool { peerMap.isEmpty || now.timeIntervalSince(lastScan) >= 300 - 15 }

    /// Asks every device for news: on start, after sleep or a network change, and when the user
    /// opens the panel. What we last heard about who is online means nothing then.
    func askEveryone() {
        rebind()
        q.async {
            self.lastLook = Date()
            self.asking?.cancel()
            self.asking = Task.detached {
                await self.catchUp()
                await self.discover()
                // Right after sleep, Tailscale takes some seconds to reach anyone.
                await self.catchUpIfAlone(after: [5, 10])
            }
        }
    }

    /// For someone who opens the app to see who is there.
    func lookNow() {
        if q.sync(execute: { Date().timeIntervalSince(lastLook) > 5 }) { askEveryone() }
    }

    /// Listens on 127.0.0.1 and looks for nobody (tests).
    func startLocal(port: UInt16 = 0) async {
        server.listen(on: "127.0.0.1", port: port)
        while (server.port ?? 0) == 0 { try? await Task.sleep(for: .milliseconds(5)) }
        q.sync { setAddress("127.0.0.1:\(server.port!)") }
    }

    func stop() {
        timer?.cancel()
        monitor?.cancel()
        // A network change that is still settling would start listening again.
        q.sync { networkChange?.cancel(); asking?.cancel() }
        server.stop()
        early.closeAll()
        disk.sync {
            // The last chance for what couldn't be saved.
            saving.withLock { if unsaved { write() } }
        }
    }

    private func rebind() {
        if let ip = Tailnet.localIP() {
            server.listen(on: ip)
            q.async { self.setAddress("\(ip):\(peerPort)") }
        } else {
            server.stop()
            q.async { self.setAddress("") }
        }
        changed()
    }

    /// Whatever once ran at our own address under another identity is no peer.
    private func setAddress(_ addr: String) {
        myself.addr = addr
        let others = peerMap.filter { addr.isEmpty || $0.value.info.addr != addr }
        if others.count < peerMap.count {
            peerMap = others
            saveSoon()
            changed()
        }
    }

    private func save() { saving.withLock { write() } }

    private func saveSoon() {
        let schedule = pendingLock.withLock {
            if saveQueued { return false }
            saveQueued = true
            return true
        }
        guard schedule else { return }
        disk.async {
            // Clear before `write()` snapshots state, so any mutation arriving meanwhile queues one more save.
            self.pendingLock.withLock { self.saveQueued = false }
            self.save()
        }
    }

    /// To call with `saving` held.
    private func write() {
        guard !ended else { return }
        let (s, gone) = q.sync { (Storage.Saved(id: myself.id, clock: clock, newest: sharedClip, peers: peerMap.values.map(\.info), hubURL: hub, blobs: blobs, removed: removed, pinned: recents.pinned), left) }
        if gone {
            // That was the last of a group that this Mac has left. More would get in the way of the next one.
            ended = true
            unsaved = false
            return
        }
        let error = saveSplit(s), before = unsaved
        unsaved = error != nil
        if let error, !before { Log.info("couldn't save, trying again: \(error.localizedDescription)") }
        if error == nil, before { Log.info("saved after all") }
        if unsaved, !before {
            failures += 1
            tryAgain(failures, in: firstWait)
        }
    }

    /// Writes only the split state files whose payload changed, always persisting `newest.json`
    /// and `pinned.json` before atomically replacing `state.json`. To call with `saving` held.
    private func saveSplit(_ s: Storage.Saved) -> Error? {
        if lastSavedNewest == nil || s.newest != lastSavedNewestClip {
            let desired: Storage.SavedBytes
            do {
                desired = try s.newest.map { .data(try Storage.encodeClip($0)) } ?? .absent
            } catch {
                return error
            }
            if desired != lastSavedNewest {
                let url = dir.appendingPathComponent(Storage.newestFile)
                let error = switch desired {
                case .data(let data): Storage.writeFile(data, to: url)
                case .absent: Storage.removeFile(url)
                }
                if let error { return error }
                lastSavedNewest = desired
            }
            lastSavedNewestClip = s.newest
        }

        let pinned = s.pinned ?? []
        if lastSavedPinned == nil || pinned != lastSavedPinnedClips {
            let desired: Storage.SavedBytes
            do {
                desired = pinned.isEmpty ? .absent : .data(try Storage.encodeClip(pinned))
            } catch {
                return error
            }
            if desired != lastSavedPinned {
                let url = dir.appendingPathComponent(Storage.pinnedFile)
                let error = switch desired {
                case .data(let data): Storage.writeFile(data, to: url)
                case .absent: Storage.removeFile(url)
                }
                if let error { return error }
                lastSavedPinned = desired
            }
            lastSavedPinnedClips = pinned
        }

        let meta: Data
        do {
            meta = try Storage.encodeMeta(s)
        } catch {
            return error
        }
        if meta != lastSavedState {
            if let error = Storage.writeFile(meta, to: dir.appendingPathComponent(Storage.stateFile)) { return error }
            lastSavedState = meta
        }
        return nil
    }

    /// The disk is full, or nobody may write there. That passes, and what was pinned meanwhile is
    /// to be there after a restart. This goes on until `failure` is over.
    private func tryAgain(_ failure: Int, in wait: TimeInterval) {
        disk.asyncAfter(deadline: .now() + wait) { [weak self] in
            guard let self else { return }
            // Held all the while: nothing is written once `forgetAll` is done.
            saving.withLock {
                guard self.unsaved, self.failures == failure else { return }
                self.write()
                if self.unsaved { self.tryAgain(failure, in: min(wait * 2, 300)) }
            }
        }
    }

    private func changed() { DispatchQueue.main.async { self.onChange() } }

    /// Wakes whoever waits for a file: a device has come back, or a newer clip has taken over.
    /// To call on `q`.
    private func stir() {
        stirs += 1
        naps.values.forEach { $0.cancel() }
        naps = [:]
    }

    /// Waits until `end`, or until something stirs or has done so since `seen`. Returns whether
    /// it did.
    private func nap(until end: Date, since seen: Int) async -> Bool {
        let id = UUID(), nap = Task { (try? await Task.sleep(for: .seconds(max(0, end.timeIntervalSinceNow)))) == nil }
        q.sync { if stirs == seen { naps[id] = nap } else { nap.cancel() } }
        let stirred = await nap.value
        q.sync { naps[id] = nil }
        return stirred
    }

    // MARK: serving

    private func holdsKey(_ headers: [String: String]) -> Bool {
        headers["x-tailclip-key"].map { constantTimeEqual($0, token) } ?? false
    }

    private func handle(_ r: HTTPServer.Request) -> HTTPServer.Response {
        guard holdsKey(r.headers) else { return .unauthorized }
        if let h = r.headers["x-tailclip-peer"], let d = Data(base64urlNoPad: h), var info = try? JSONDecoder().decode(PeerInfo.self, from: d) {
            if let ip = r.remoteIP, !ip.hasPrefix("127.") { info.addr = "\(ip):\(peerPort)" }
            if !info.addr.isEmpty { learn(info, seen: true) }
            heard(from: info.id, r.headers[Packing.accept.lowercased()])
        }
        let path = r.path.split(separator: "?").first.map(String.init) ?? r.path
        switch (r.method, path) {
        case ("GET", "/v1/hello"):
            var h = hello()
            if let theirs = r.headers["x-tailclip-have"].flatMap(Clip.Place.init(header:)) { h.newest = h.newest?.forOne(at: theirs) }
            return .json(h)
        case ("GET", "/v1/newest"): return .json(hello().newest)
        case ("POST", "/v1/clip"):
            guard let clip = try? JSONDecoder().decode(Clip.self, from: r.body) else { return HTTPServer.Response(status: 400) }
            let file = stage(clip, r.file)
            defer { drop(file) }
            let accepted = accept(clip, how: "received", file: file)
            return .json(PushReply(accepted: accepted, newest: accepted ? nil : hello().newest?.forOne(at: clip.place)))
        case ("POST", "/v1/give"):
            guard let clip = try? JSONDecoder().decode(Clip.self, from: r.body) else { return HTTPServer.Response(status: 400) }
            let file = stage(clip, r.file)
            defer { drop(file) }
            acceptGiven(clip, file: file)
            return .json(PushReply(accepted: true, newest: nil))
        case ("GET", _) where path.hasPrefix("/v1/blob/"):
            let sha = String(path.dropFirst("/v1/blob/".count))
            guard let path = offered(sha), let file = FileHandle(forReadingAtPath: path), let size = (try? file.seekToEnd()).map(Int.init) else { return .notFound }
            let mime = q.sync { newestClip?.sha256 == sha ? newestClip?.mime : nil } ?? "application/octet-stream"
            // "bytes=1000-": the device has the first 1000 from an earlier try.
            let range = r.headers["range"].flatMap { $0.hasPrefix("bytes=") && $0.hasSuffix("-") ? UInt64($0.dropFirst(6).dropLast()) : nil } ?? 0
            guard range == 0 || range < UInt64(size) else { return HTTPServer.Response(status: 416, range: "bytes */\(size)") }
            guard size > 0, (try? file.seek(toOffset: range)) != nil else { return HTTPServer.Response(status: 200, contentType: mime) }
            let rest = (file, size - Int(range))
            guard range > 0 else { return HTTPServer.Response(status: 200, contentType: mime, file: rest) }
            return HTTPServer.Response(status: 206, contentType: mime, file: rest, range: "bytes \(range)-\(size - 1)/\(size)")
        default: return .notFound
        }
    }

    /// What this Mac can take.
    private var accepts: Accepts { Accepts(deflate: true, file: fetchesFiles ? Accepts.mostAlong : 0) }

    /// Remembers what a device can take, by the `X-TailClip-Accept` it sent last.
    private func heard(from id: String, _ accept: String?) { q.sync { takes[id] = Accepts(accept) } }

    /// What a device can take, as far as is known.
    func taken(by id: String) -> Accepts {
        q.sync {
            var all = takes[id] ?? Accepts()
            if let until = withoutFiles[id], until > Date() { all.file = 0 }
            return all
        }
    }

    /// Writes the file that came along with a clip next to where it belongs, if it is wanted and
    /// the right one. `settle` puts it there once the clip is taken.
    private func stage(_ clip: Clip, _ file: Data?) -> URL? {
        guard let file, !clip.isText, file.count <= accepts.file, UInt64(file.count) == clip.size, file.sha256Hex == clip.sha256 else { return nil }
        let part = blobDir.appendingPathComponent("\(clip.sha256).\(UUID().uuidString).part")
        return (try? file.write(to: part)) == nil ? nil : part
    }

    /// To call on `q`.
    private func settle(_ clip: Clip, _ part: URL?) {
        let file = blobDir.appendingPathComponent(clip.sha256)
        if let part, Darwin.rename(part.path, file.path) == 0 { hold(clip.sha256, file) }
    }

    /// Its clip wasn't taken, or it is in its place by now.
    private func drop(_ part: URL?) { if let part { unlink(part.path) } }

    private func hello() -> Hello {
        q.sync { Hello(me: myself, clock: clock, newest: sharedClip, peers: peerMap.values.map(\.info)) }
    }

    // MARK: state

    /// Keeps a clip if it's newer than the group's newest here, then tells the app (which applies it to the clipboard).
    /// A device that has never held a clip (just joined) takes what it catches up on as
    /// its starting point instead of pasting it: it isn't news to anyone.
    @discardableResult
    func accept(_ clip: Clip, how: String, file: URL? = nil) -> Bool {
        var clip = clip
        clip.to = nil
        let (isNew, firstEver, late): (Bool, Bool, Bool) = q.sync {
            guard !left else { return (false, false, false) }
            clock = max(clock, clip.stamp)
            guard clip.isWhole, clip.isNewer(than: sharedClip) else { return (false, false, false) }
            // It has to be there once the app hears of the clip.
            settle(clip, file)
            let first = sharedClip == nil
            recents.add(clip)
            // Something was given to this Mac since: that stays on the clipboard.
            if let given = newestClip, given.to != nil, !clip.isNewer(than: given) {
                behind = clip
                recents.add(given)
                return (true, first, true)
            }
            (newestClip, behind) = (clip, nil)
            stir()
            return (true, first, false)
        }
        guard isNew else { return false }
        // The clipboard first: someone may be waiting to paste. The log and disk can follow.
        let apply = !late && !(firstEver && how.hasPrefix("caught up"))
        DispatchQueue.main.async { [clip] in if apply { self.onReceived(clip) }; self.onChange() }
        Log.info("\(how): \(clip.kind) from \(clip.originName)")
        saveSoon()
        return true
    }

    /// Takes a clip that another device gave to this Mac only.
    func acceptGiven(_ clip: Clip, file: URL? = nil) {
        let given: Clip? = q.sync {
            // The sender didn't hear that it had arrived, and tried again.
            guard !left, clip.isWhole, !recents.had(clip.id) else { return nil }
            settle(clip, file)
            clock = max(clip.stamp, clock == .max ? clock : clock + 1)
            var c = clip
            (c.stamp, c.to) = (clock, myself.id)
            (behind, newestClip) = (sharedClip, c)
            recents.add(c)
            stir()
            return c
        }
        guard let given else { return }
        DispatchQueue.main.async { self.onReceived(given); self.onChange() }
        Log.info("given: \(given.kind) from \(given.originName)")
        saveSoon()
    }

    /// Takes a device that is away off the list. The others in the group may still name it; it
    /// comes back only by being heard from itself.
    func remove(_ id: String) {
        let gone: Bool = q.sync {
            guard let p = peerMap[id], !p.online else { return false }
            peerMap[id] = nil
            removed.insert(id)
            takes.removeValue(forKey: id)
            withoutFiles.removeValue(forKey: id)
            return true
        }
        if gone { saveSoon(); changed() }
    }

    func learn(_ told: PeerInfo, seen: Bool) {
        var info = told
        // One that can't be called must not take the place of one that can.
        if !Tailnet.isPeerAddress(info.addr) { info.addr = "" }
        learn(checked: info, seen: seen)
    }

    private func learn(checked info: PeerInfo, seen: Bool) {
        let mine = me
        guard !info.id.isEmpty, info.id != mine.id, info.addr.isEmpty || info.addr != mine.addr else { return }
        var unsaved = false
        let changedAny: Bool = q.sync {
            guard !left else { return false }
            if seen { (lastHeard[info.id], unsaved) = (.now(), removed.remove(info.id) != nil) } else if removed.contains(info.id) { return false }
            // One address is one device: a device seen at an address replaces any older
            // identity there (an app reinstalled, or a test daemon replaced by the app). Gossip that
            // puts another identity at a known address is old news, from before one of them moved.
            if seen, !info.addr.isEmpty {
                for (id, p) in peerMap where id != info.id && p.info.addr == info.addr { (peerMap[id], unsaved) = (nil, true) }
            } else if !info.addr.isEmpty, peerMap.values.contains(where: { $0.info.id != info.id && $0.info.addr == info.addr }) {
                return false
            }
            let old = peerMap[info.id]
            var merged = PeerState(info: info, online: seen || (old?.online ?? false), lost: old?.lost)
            if merged.info.addr.isEmpty { merged.info.addr = old?.info.addr ?? "" }
            if merged.info.version.isEmpty { merged.info.version = old?.info.version ?? "" }
            if old == merged { return false }
            // Whether it is online isn't saved. With a long text as the newest clip, that would be
            // megabytes written each time a device comes back.
            if old?.info != merged.info { unsaved = true }
            if old == nil, seen { Log.info("found \(info.name) (\(info.platform)) at \(info.addr)") }
            peerMap[info.id] = merged
            if seen, old?.online != true { stir() }
            return true
        }
        if unsaved { saveSoon() }
        if changedAny { changed() }
    }

    /// A call to a device that was made at `asked` has failed. If the device was heard from since,
    /// that is old news: it has come back while the call waited for it. Returns whether it still
    /// counts as online because of that.
    @discardableResult
    private func markOffline(_ id: String, asked: DispatchTime = .now()) -> Bool {
        let (lost, online): (Bool, Bool) = q.sync {
            guard let p = peerMap[id], p.online else { return (false, false) }
            guard (lastHeard[id] ?? asked) <= asked else { return (false, true) }
            peerMap[id]?.online = false
            peerMap[id]?.lost = Date()
            Log.info("lost \(p.info.name)")
            return (true, false)
        }
        if lost { changed() }
        return online
    }

    /// A device is there, as something shows that is about nothing else: what is known of it may have
    /// changed since that began, and it may have been taken off the list. `heard`: a call to it that
    /// was made before this and fails is old news, see `markOffline`. Returns whether it was offline.
    @discardableResult
    private func isBack(_ id: String, heard: Bool) -> Bool {
        let news: Bool = q.sync {
            guard let p = peerMap[id] else { return false }
            if heard { lastHeard[id] = .now() }
            if p.online { return false }
            peerMap[id]?.online = true
            return true
        }
        if news { changed() }
        return news
    }

    func forgetAll() {
        q.sync {
            left = true; peerMap = [:]; removed = []; newestClip = nil; behind = nil; recents = RecentClips(); clock = 0; blobs = []
            for c in coming {
                c.off = true
                c.asking?.cancel()
            }
            stir()
        }
        early.closeAll()
        // URLSession itself asks once more for what broke off.
        files.getAllTasks { $0.forEach { $0.cancel() } }
        // The group's images and files, and copies of this Mac's own.
        for file in (try? FileManager.default.contentsOfDirectory(at: blobDir, includingPropertiesForKeys: nil)) ?? [] { try? FileManager.default.removeItem(at: file) }
        disk.sync {
            saving.withLock {
                ended = true
                unsaved = false
                lastSavedState = nil
                lastSavedNewest = nil
                lastSavedPinned = nil
                lastSavedNewestClip = nil
                lastSavedPinnedClips = nil
                Storage.forgetGroup(in: dir)
            }
        }
        changed()
    }

    // MARK: talking to peers

    private func request(_ addr: String, _ path: String, method: String = "GET", body: Data? = nil, timeout: TimeInterval = 5) throws -> URLRequest {
        // Addresses come from other devices; one that isn't an address must not take the app down.
        guard let url = URL(string: "http://\(addr)\(path)") else { throw URLError(.badURL) }
        guard !hasLeft, Tailnet.mayCall(addr) else { throw URLError(.cannotConnectToHost) }
        var r = URLRequest(url: url, timeoutInterval: timeout)
        r.httpMethod = method
        r.setValue(token, forHTTPHeaderField: "X-TailClip-Key")
        r.setValue((try? jsonEncoder.encode(me))?.base64urlNoPad, forHTTPHeaderField: "X-TailClip-Peer")
        r.setValue(accepts.header, forHTTPHeaderField: Packing.accept)
        if let body { r.httpBody = body; r.setValue("application/json", forHTTPHeaderField: "Content-Type") }
        return r
    }

    /// Follows no redirect: the group's key would go along to wherever it leads.
    private final class StayingThere: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
            completionHandler(nil)
        }
    }

    /// Collects an answer, if it isn't longer than one can be. It could go on for ever.
    private final class Answer: NSObject, URLSessionDataDelegate, @unchecked Sendable {
        // Only on the session's queue, one call after another.
        private var all = Data()
        private var tooLong = false
        private let ending = Ending<Result<(Data, URLResponse), Error>>()

        func to(_ r: URLRequest, _ session: URLSession) async throws -> (Data, URLResponse) {
            let task = session.dataTask(with: r)
            task.delegate = self
            return try await withTaskCancellationHandler {
                task.resume()
                return await ending.wait()
            } onCancel: { task.cancel() }.get()
        }

        func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
            tooLong = tooLong || all.count + data.count > HTTPServer.maxAnswer
            if tooLong { dataTask.cancel() } else { all += data }
        }

        func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
            if let response = task.response, error == nil, !tooLong {
                ending.come(.success((all, response)))
            } else {
                ending.come(.failure(tooLong ? URLError(.dataLengthExceedsMaximum) : error ?? URLError(.badServerResponse)))
            }
        }
    }

    /// The answer to a request, unpacked if it came packed. Nothing if it can't be.
    private func ask(_ r: URLRequest, on connection: Connection? = nil, within all: TimeInterval = .infinity) async throws -> (Data, HTTPURLResponse) {
        let (data, resp) = if let connection { try await connection.send(r, within: all) } else { try await Answer().to(r, session) }
        guard let resp = resp as? HTTPURLResponse else { throw URLError(.badServerResponse) }
        guard let packed = resp.value(forHTTPHeaderField: Packing.encoding) else { return (data, resp) }
        return (packed.lowercased() == Packing.name ? (try? Packing.unpack(data, atMost: HTTPServer.maxAnswer)) ?? Data() : Data(), resp)
    }

    /// How long a device may say nothing while a clip goes to it or a file comes from it, before it
    /// is asked whether it is still there.
    private static let quiet: TimeInterval = 2

    /// How long it has to answer that. A slow connection that is full of what is on its way takes some
    /// seconds even for this, and drops packets.
    private static let aside: TimeInterval = 8

    /// Waits for a device that a clip goes to or a file comes from. If nothing comes from it for a
    /// while, a hello on the side tells whether it is only slow. If it doesn't answer that either, it
    /// is shown as offline, until it answers the next one, or something comes after all. What is on its
    /// way keeps its time.
    private final class Awaited: @unchecked Sendable {
        private let lock = NSLock()
        private var askAt = Date() + Node.quiet
        private var over = false
        /// Whoever waits for a file is told once this is over: the device was offline until something
        /// came from it, or a file has arrived from it.
        private var tells = false
        private let lost: (_ asked: DispatchTime) -> Void, back: (_ heard: Bool) -> Bool, isThereAgain: () -> Void

        /// `isThere` asks it, `lost` and `back` show it as offline and online. `isThereAgain` tells who waits for a file.
        init(isThere: @escaping (_ within: TimeInterval) async -> Bool, lost: @escaping (_ asked: DispatchTime) -> Void, back: @escaping (_ heard: Bool) -> Bool, isThereAgain: @escaping () -> Void) {
            (self.lost, self.back, self.isThereAgain) = (lost, back, isThereAgain)
            Task { [weak self] in
                var patience = Node.aside
                while let at = self?.next() {
                    if at.timeIntervalSinceNow > 0 {
                        try? await Task.sleep(for: .seconds(at.timeIntervalSinceNow))
                        continue
                    }
                    let asked = DispatchTime.now(), started = Date(), answers = await isThere(patience)
                    // It may well take longer the next time.
                    if answers { patience = max(Node.aside, 2 * Date().timeIntervalSince(started)) }
                    self?.asked(at, answers) { lost(asked) }
                }
            }
        }

        /// When to ask it, if nothing comes until then. Never again once it is over.
        private func next() -> Date? { lock.withLock { over ? nil : askAt } }

        private func asked(_ at: Date, _ answers: Bool, _ lost: () -> Void) {
            lock.withLock {
                // Something came meanwhile.
                guard askAt == at, !over else { return }
                askAt = Date() + Node.quiet
                if !answers { lost() } else if back(false) { isThereAgain() }
            }
        }

        /// Something came from it.
        func heard() {
            lock.withLock {
                askAt = Date() + Node.quiet
                if back(true) { tells = true }
            }
        }

        /// Whether the file is here that was fetched. Any other can be asked for then, also one that timed
        /// out while this one came. Without it, the device has to say hello first, as if it were still
        /// away: two files that never get here would call for each other without a pause otherwise.
        func fetched(_ all: Bool) {
            lock.withLock {
                if tells, !all { lost(.now()) }
                tells = all
            }
        }

        /// Tells whoever waits for a file. Not before: one that always breaks off would be asked for without a pause.
        func end() {
            lock.withLock {
                if tells { isThereAgain() }
                (over, tells) = (true, false)
            }
        }
    }

    /// Call `end` on it as soon as nothing is waited for any more.
    private func awaiting(_ p: PeerInfo) -> Awaited {
        Awaited(isThere: { [weak self] limit in
            guard let self, var r = try? self.request(p.addr, "/v1/hello", timeout: limit) else { return false }
            // The answer is read to its end. A long text in it would be in front of what is on its way.
            r.setValue(Clip.Place(stamp: UInt64(Int64.max), origin: self.me.id).header, forHTTPHeaderField: "X-TailClip-Have")
            guard let (_, answer) = try? await self.ask(r) else { return false }
            return answer.statusCode != 401
        }, lost: { [weak self] in self?.markOffline(p.id, asked: $0) }, back: { [weak self] in self?.isBack(p.id, heard: $0) ?? false }, isThereAgain: { [weak self] in
            guard let self else { return }
            q.sync { if self.peerMap[p.id]?.online == true { self.stir() } }
        })
    }

    /// Says hello: learns the peer and those it knows, and whichever of the two has the
    /// older clip gets the newer one.
    @discardableResult
    func greet(_ addr: String) async -> Bool {
        guard var r = try? request(addr, "/v1/hello") else { return false }
        // It needn't send a text that this Mac has or wouldn't take.
        r.setValue(hello().newest?.place.header, forHTTPHeaderField: "X-TailClip-Have")
        guard let (data, resp) = try? await ask(r), resp.statusCode == 200,
              let h = try? JSONDecoder().decode(Hello.self, from: data) else { return false }
        var info = h.me
        if !Tailnet.isPeerAddress(info.addr) { info.addr = addr }
        if parts(from: info) { return await greet(addr) }
        learn(info, seen: true)
        heard(from: info.id, resp.value(forHTTPHeaderField: Packing.accept))
        for p in h.peers { learn(p, seen: false) }
        q.sync { clock = max(clock, h.clock) }
        if let c = h.newest { accept(c, how: "caught up from \(info.name)") }
        // It was away when we sent our newest clip. A device without any clip has only just
        // joined: it takes its first one as a starting point, from its own hello.
        if let theirs = h.newest, let mine = hello().newest, mine.isNewer(than: theirs), let body = Body(mine, for: [taken(by: info.id)]) { await push(body, to: info) }
        return true
    }

    /// Whether a device that answered had our ID: one of the two was set up from a copy of the other's
    /// disk. They would never hear of each other, and the others would take them for one device that
    /// keeps moving. So this Mac has a new ID now, and is to say hello again.
    private func parts(from other: PeerInfo) -> Bool {
        let parted = q.sync {
            guard other.id == myself.id, !myself.addr.isEmpty, other.addr != myself.addr else { return false }
            myself.id = newID()
            return true
        }
        guard parted else { return false }
        Log.info("\(other.name) has the ID of this Mac, which takes a new one")
        saveSoon()
        Task { await self.catchUp() }
        return true
    }

    /// One discovery round: greet online Tailscale devices we haven't heard from.
    func discover() async {
        q.sync { lastScan = Date() }
        let asked = DispatchTime.now()
        guard let net = Tailnet.status() else { await catchUp(onlyMissing: true); return }
        let (candidates, gone) = round(net)
        // Not one that was heard from while Tailscale was asked.
        for id in gone { markOffline(id, asked: asked) }
        await withTaskGroup(of: Void.self) { g in
            for addr in candidates {
                g.addTask {
                    if !(await self.greet(addr)), !Task.isCancelled { self.q.sync { self.notTailClip[addr] = Date() } }
                }
            }
        }
    }

    /// Going by who Tailscale says is there: the addresses to say hello to, and the IDs of the devices that are gone.
    func round(_ net: Tailnet.Status) -> (candidates: [String], gone: [String]) {
        let online = Set(net.online.map(\.0)), others = Set(net.others)
        return q.sync {
            var c: [String] = []
            // Of what belongs to others, only a device that joined with an invite.
            for ip in online.union(others.filter { ip in peerMap.values.contains { $0.info.addr == "\(ip):\(peerPort)" } }) {
                let addr = "\(ip):\(peerPort)"
                // A device of ours that was away is tried every round; others only now and then.
                if let p = peerMap.values.first(where: { $0.info.addr == addr }) {
                    if p.online { continue }
                } else if let t = notTailClip[addr], Date().timeIntervalSince(t) < 300 { continue }
                c.append(addr)
            }
            // Phones don't show as online to `tailscale status` reliably; they're only dropped when a push fails.
            let g = peerMap.values.filter { p in
                p.online && p.info.platform != "android" && !online.union(others).contains(where: { ip in p.info.addr.hasPrefix("\(ip):") })
            }.map(\.info.id)
            return (c, g)
        }
    }

    /// Asks every known peer for news, or just those that were away.
    func catchUp(onlyMissing: Bool = false) async {
        let all = q.sync { peerMap.values.filter { !$0.info.addr.isEmpty && !(onlyMissing && $0.online) } }
        await withTaskGroup(of: Void.self) { g in
            for p in all { g.addTask { await self.ask(p.info) } }
        }
    }

    private func ask(_ p: PeerInfo) async {
        let asked = DispatchTime.now()
        if !(await greet(p.addr)), !Task.isCancelled { markOffline(p.id, asked: asked) }
    }

    /// Asks the known peers again after each of `waits` (seconds), as long as none has answered.
    func catchUpIfAlone(after waits: [TimeInterval]) async {
        for wait in waits {
            guard !Task.isCancelled, q.sync(execute: { !peerMap.isEmpty && !peerMap.values.contains(where: \.online) }) else { return }
            try? await Task.sleep(for: .seconds(wait))
            guard !Task.isCancelled else { return }
            await catchUp(onlyMissing: true)
        }
    }

    // MARK: sharing

    /// What identifies the contents of a clip. Working it out takes a moment for a large one.
    struct Contents {
        let sha: String
        let size: UInt64
        /// The file they were read from, as it was before.
        let from: Storage.Blob?

        /// What a clip we have already says about itself.
        init(_ c: Clip) { (sha, size, from) = (c.sha256, c.size, nil) }
        init(_ d: Data) { (sha, size, from) = (d.sha256Hex, UInt64(d.count), nil) }
        init(_ text: String) { self.init(Data(text.utf8)) }
        init?(_ file: URL) {
            // Piece by piece: a file can be 2 GB, on a disk that is pulled out meanwhile.
            guard let from = try? FileHandle(forReadingFrom: file) else { return nil }
            defer { try? from.close() }
            // Of this very file: the same one fetched twice takes its place under this name.
            var before = stat(), after = stat()
            guard fstat(from.fileDescriptor, &before) == 0, (before.st_mode & S_IFMT) == S_IFREG else { return nil }
            var hash = SHA256(), size = 0
            do {
                while try autoreleasepool(invoking: {
                    guard !Task.isCancelled else { throw CancellationError() }
                    let piece = try from.read(upToCount: 1 << 20) ?? Data()
                    hash.update(data: piece)
                    size += piece.count
                    return !piece.isEmpty
                }) {}
            } catch { return nil }
            // Changed meanwhile: these would be the contents of something that never was.
            guard fstat(from.fileDescriptor, &after) == 0,
                  after.st_ino == before.st_ino, after.st_size == before.st_size,
                  after.st_mtimespec.tv_sec == before.st_mtimespec.tv_sec,
                  after.st_mtimespec.tv_nsec == before.st_mtimespec.tv_nsec else { return nil }
            let digest = Data(hash.finalize()).hex
            (sha, self.size, self.from) = (digest, UInt64(size), Storage.Blob(sha: digest, path: file.path, stat: before))
        }
    }

    /// The stamp of something that is copied right now, for `share`: reading and packing it can
    /// take a while.
    func stampNow() -> UInt64 {
        q.sync {
            clock = tick(clock)
            return clock
        }
    }

    /// Something was copied, and is about to be read and shared: connects to the devices that are
    /// online, so that the clip needn't wait for that. Returns at once. Not for a copy that is
    /// private or won't be sent.
    func getReady() {
        q.async { [self] in
            for p in peerMap.values where p.online && !p.info.addr.isEmpty { early.open(p.info.addr) }
        }
    }

    /// Makes a clip from something copied on this Mac and pushes it to every peer. Quick if
    /// `contents` is known already. Nil if another device's clip has come after `copied`: then
    /// it is only listed among the recent ones. If that one was for this Mac only, the others still
    /// get this one, but it isn't the newest here.
    @discardableResult
    func share(kind: String, text: String? = nil, html: String? = nil, file: URL? = nil, name: String? = nil, mime: String? = nil, contents: Contents? = nil, items: UInt32? = nil, copied: UInt64? = nil) -> Clip? {
        guard let contents = contents ?? text.map(Contents.init) ?? file.flatMap(Contents.init) else { return nil }
        let (sha, size) = (contents.sha, contents.size)
        if let file { keepBlob(sha, file, contents.from, copied: true) }
        var unseen: Clip?
        let made: Clip? = q.sync {
            guard !left else { return nil }
            if copied == nil { clock = tick(clock) }
            let c = Clip(id: newID(), origin: myself.id, originName: myself.name,
                         stamp: copied ?? clock, kind: kind, text: text, name: name, mime: mime, size: size, sha256: sha, createdAt: ISO8601DateFormatter.now(), items: items, html: html)
            recents.add(c)
            if let newer = newestClip, !c.isNewer(than: newer) {
                recents.add(newer)
                if newer.to != nil, c.isNewer(than: behind) { (behind, unseen) = (c, c) }
                return nil
            }
            (newestClip, behind) = (c, nil)
            stir()
            return c
        }
        changed()
        guard let clip = made ?? unseen else { return nil }
        Task.detached { await self.push(clip) }
        saveSoon()
        return made
    }

    /// A clip on its way to several devices, in each form that one of them can take. It is packed
    /// once for all of them, aside: those that can't unpack don't wait for it.
    private struct Body {
        struct Form {
            let body: Data
            /// Says what the body is, if it isn't just the clip.
            var header: (name: String, value: String)?
            var hasFile: Bool { header?.name == Packing.file }
        }

        let plain: Form
        let packed: Task<Data?, Never>?
        let file: Data?
        /// How much longer than a short text it may take to get there. That counts it as it is without
        /// packing, or a long text wouldn't outlast a pause that it would otherwise.
        var time: TimeInterval { (Double(plain.body.count) / 100_000).rounded(.down) }

        init?(_ clip: Clip, for takers: [Accepts], file: Data? = nil) {
            guard let json = try? jsonEncoder.encode(clip) else { return nil }
            plain = Form(body: json)
            self.file = file
            packed = json.count >= Packing.least && takers.contains(where: \.deflate) ? Task { Packing.pack(json) } : nil
        }

        /// The form that serves a device best.
        func best(for taker: Accepts) async -> Form {
            if let file, file.count <= taker.file { return Form(body: plain.body + file, header: (Packing.file, "\(file.count)")) }
            if taker.deflate, let packed = await packed?.value { return Form(body: packed, header: (Packing.encoding, Packing.name)) }
            return plain
        }
    }

    /// The bytes of a clip's file, if they can go along with it: it is small, and no other device
    /// has it yet. Only the first time; after that, they may.
    private func along(_ clip: Clip) -> Data? {
        guard let blob = q.sync(execute: { unsent.remove(clip.sha256) == nil ? nil : blobs.last { $0.sha == clip.sha256 } }),
              !clip.isText, (1...UInt64(Accepts.mostAlong)).contains(clip.size),
              // Changed since, it would be turned down.
              blob == Storage.Blob(sha: blob.sha, path: blob.path),
              let file = try? Data(contentsOf: URL(fileURLWithPath: blob.path)), UInt64(file.count) == clip.size else { return nil }
        return file
    }

    private func push(_ clip: Clip) async {
        let targets = q.sync { peerMap.values.filter { !$0.info.addr.isEmpty }.map(\.info) }
        guard !targets.isEmpty, let body = Body(clip, for: targets.map { taken(by: $0.id) }, file: along(clip)) else { return }
        await withTaskGroup(of: Void.self) { g in
            // One that was heard from while the clip didn't get through counts as online, so no round
            // will look for it. It may not have heard of that clip.
            for p in targets { g.addTask { if await self.push(body, to: p) { await self.ask(p) } } }
        }
    }

    /// How long a device has to answer once a clip was handed over. Whether it is there at all shows
    /// sooner, see `Awaited`.
    private static let answer: TimeInterval = 15

    /// How long a try with a file may take to be sent and answered. Where that isn't enough, the
    /// clip would only wait for its file.
    private static let withFile: TimeInterval = 5

    /// How much longer it has to take the call after that: what is left of the file may still be in front of it.
    private static let leftOver: TimeInterval = 10

    /// Returns whether the device couldn't be reached, but counts as online, see `markOffline`.
    @discardableResult
    private func push(_ clip: Body, to p: PeerInfo) async -> Bool {
        let started = Date(), called = DispatchTime.now()
        /// Once it has taken a call. Until then, connecting has a limit of its own.
        var awaited: Awaited?
        defer { awaited?.end() }
        /// How much longer it has to take a call because of what an earlier try may have left on the way.
        var before: TimeInterval = 0
        func send(_ form: Body.Form, on early: Connection?) async throws -> (Data, HTTPURLResponse) {
            // A long text on a slow connection is still on its way after it has been handed over.
            var r = try request(p.addr, "/v1/clip", method: "POST", body: form.body, timeout: form.hasFile ? Self.withFile : Self.answer + clip.time)
            if let (name, value) = form.header { r.setValue(value, forHTTPHeaderField: name) }
            var connection = early
            // For a time limit of its own: a device that is asleep needn't be waited for as long.
            if early == nil, readable { connection = try await Connection(to: p.addr, limit: patience + before) }
            // While it was made.
            guard !hasLeft else { throw URLError(.cannotConnectToHost) }
            if awaited == nil { awaited = awaiting(p) }
            let answer = try await ask(r, on: connection, within: form.hasFile ? Self.withFile : .infinity)
            heard(from: p.id, answer.1.value(forHTTPHeaderField: Packing.accept))
            return answer
        }
        var answer: (Data, HTTPURLResponse)?
        var form = await clip.best(for: taken(by: p.id))
        let asked = Date()
        var connection = await early.take(p.addr) { try? await Connection(to: $0, limit: max(0.3, 3 + asked.timeIntervalSinceNow)) }
        /// How long the device has to take a call. However long it was waited for in vain by now, a clip
        /// gets the same time for it. Always a little: one that is back since then answers at once.
        var patience = max(0.3, 3 + asked.timeIntervalSinceNow)
        /// Whether `Connection` understood what came back so far. URLSession takes any kind of answer.
        var readable = true
        while true {
            let early = connection
            connection = nil
            do {
                defer { patience = 3 }
                answer = try await send(form, on: early)
                // Another TailClip runs there by now, or something is wrong with the packing or the file.
                guard form.header != nil, let status = answer?.1.statusCode, (400..<500).contains(status), status != 401, status != 413 else { break }
                form = clip.plain
            } catch {
                answer = nil
                // An early connection that fails says nothing about the device, and a clip that
                // arrives twice changes nothing. With a file, that can be what is wrong, unless
                // the device wasn't even reached.
                let code = (error as? URLError)?.code
                let strange = readable && code == .badServerResponse
                guard early != nil || strange || form.hasFile && code != .cannotConnectToHost else { break }
                if strange { readable = false }
                // It had its time, and doesn't answer anything else either.
                if !form.hasFile, code == .timedOut, !q.sync(execute: { peerMap[p.id]?.online == true }) { break }
                guard form.hasFile else { continue }
                if code == .timedOut {
                    before = Self.leftOver
                    q.sync { withoutFiles[p.id] = Date() + 600 }
                }
                form = clip.plain
            }
        }
        guard let (data, resp) = answer else {
            return !Task.isCancelled && markOffline(p.id, asked: called)
        }
        if resp.statusCode != 401 { awaited?.heard() }
        awaited?.end()
        switch resp.statusCode {
        case 200:
            if isBack(p.id, heard: true) { q.sync { stir() } }
            Log.info("sent to \(p.name) in \(Int(Date().timeIntervalSince(started) * 1000)) ms")
            if let reply = try? JSONDecoder().decode(PushReply.self, from: data), let newer = reply.newest {
                accept(newer, how: "\(p.name) had newer")
            }
        case 401: return markOffline(p.id, asked: called)  // not in this group any more
        case let status: Log.info("\(p.name) turned the clip down (\(status))")
        }
        return false
    }

    /// The image or file with this SHA-256, if this Mac has it: what was copied here, unless it
    /// changed since, or what another device sent.
    func heldFile(_ sha: String) -> URL? { held(sha).map { URL(fileURLWithPath: $0.path) } }

    /// The path currently remembered for this SHA-256, without reading the file.
    func heldPath(_ sha: String) -> String? { q.sync { blobs.last { $0.sha == sha }?.path } }

    private func held(_ sha: String) -> Storage.Blob? {
        guard isSha256(sha) else { return nil }
        let known = q.sync { blobs.last { $0.sha == sha } }
        // Nothing was written to it since it was last read, so it needn't be read again.
        if let known, known.ino != nil, known == Storage.Blob(sha: sha, path: known.path) { return known }
        return [known.map { URL(fileURLWithPath: $0.path) }, blobDir.appendingPathComponent(sha)].compactMap { $0 }.lazy.compactMap { Contents($0) }.first { $0.sha == sha }?.from
    }

    /// Where the bytes with this SHA-256 are, unless the file was edited since: the other device
    /// would fetch all of it, again and again, to find that it isn't the one. A file that was only
    /// saved again is offered once it has been read: nobody waits for an answer that long, and
    /// no other device gets one meanwhile.
    private func offered(_ sha: String) -> String? {
        guard let blob = q.sync(execute: { blobs.last { $0.sha == sha } }) else { return nil }
        let now = Storage.Blob(sha: sha, path: blob.path)
        if blob.size == nil || (blob.ino != nil && now == blob) { return blob.path }
        let known = q.sync {
            if edited[sha] == now { return true }
            edited = edited.filter { e in blobs.contains { $0.sha == e.key } }
            edited[sha] = now
            return false
        }
        if !known {
            DispatchQueue.global(qos: .utility).async { [self] in
                guard let read = Contents(URL(fileURLWithPath: blob.path)), read.sha == sha, let verified = read.from else { return }
                // Saved once more meanwhile: it is being read again then, and that counts.
                q.sync { if edited[sha] == now, let i = blobs.lastIndex(where: { $0.sha == sha && $0.path == blob.path }) { blobs[i] = verified } }
            }
        }
        return nil
    }

    /// Whether this is TailClip's own copy, under a name that means nothing to anyone.
    func isOwnCopy(_ file: URL) -> Bool { file.deletingLastPathComponent().path == blobDir.path }

    /// Fetches an image or file announced by a clip, from its origin first, then anyone.
    func fetchBlob(_ clip: Clip) async -> URL? {
        await fetching(clip) { await self.fetchBlob(clip, $0)?.file }
    }

    /// The same for a clip that someone chose in the list: nothing is fetched if it was taken off
    /// the list, also if that was just before this. `known` is where its file or files were copied
    /// from or saved to: once this Mac's own copy has made way for newer ones, they may still be there.
    func fetchListed(_ clip: Clip, known: [URL] = []) async -> URL? {
        await fetchListedResult(clip, known: known)?.file
    }

    /// Like `fetchListed`, also saying whether `known` itself matched and was re-held.
    func fetchListedResult(_ clip: Clip, known: [URL] = []) async -> (file: URL, fromKnown: Bool)? {
        await fetching(clip) { it in
            guard self.recent.contains(where: { $0.sha256 == clip.sha256 }) else { return nil }
            return await self.fetchBlob(clip, it, known: known)
        }
    }

    private func fetching<T>(_ clip: Clip, _ fetch: (Coming) async -> T) async -> T {
        let it = Coming(clip.sha256)
        q.sync { coming.append(it) }
        defer { q.sync { coming.removeAll { $0 === it } } }
        return await fetch(it)
    }

    private func fetchBlob(_ clip: Clip, _ it: Coming, known: [URL] = []) async -> (file: URL, fromKnown: Bool)? {
        q.sync { fetches += 1 }
        defer { q.sync { fetches -= 1 } }
        guard isSha256(clip.sha256) else { return nil }
        if let here = held(clip.sha256) {
            let file = URL(fileURLWithPath: here.path)
            // Reading a large one takes a while. In one step: removed meanwhile, it isn't held again.
            let wanted = q.sync {
                guard !it.off else { return false }
                hold(clip.sha256, file, here)
                return true
            }
            guard wanted else { return nil }
            // The list may have been cleared since, too.
            if FileManager.default.fileExists(atPath: file.path) { return (file, false) }
        }
        // Someone may have deleted the folder.
        let fm = FileManager.default
        try? fm.createDirectory(at: blobDir, withIntermediateDirectories: true)
        if let again = holdAgain(clip, it, known) { return (again, true) }
        let dest = blobDir.appendingPathComponent(clip.sha256)
        let sources = q.sync { () -> [PeerInfo] in
            let all = peerMap.values.filter { !$0.info.addr.isEmpty }
            let origin = all.filter { $0.info.id == clip.origin }, others = all.filter { $0.info.id != clip.origin }
            return (origin + others.filter(\.online) + others.filter { !$0.online }).map(\.info)
        }
        // What an earlier try left behind, under a name of its own meanwhile: the same file may
        // be on its way for two reasons at once.
        let left = blobDir.appendingPathComponent("\(clip.sha256).part"), part = blobDir.appendingPathComponent("\(clip.sha256).\(UUID().uuidString).part")
        if let l = leftover(clip.sha256) {
            // Not left over any more, though nothing is written to it before a device answers.
            try? fm.setAttributes([.modificationDate: Date()], ofItemAtPath: l.path)
            try? fm.moveItem(at: l, to: part)
        }
        var found = false
        for p in sources where !found {
            let asking = q.sync { () -> Task<Bool, Never>? in
                guard !it.off else { return nil }
                it.asking = Task { await self.fetch(clip, from: p, into: part) }
                return it.asking
            }
            guard let asking else { break }
            found = await withTaskCancellationHandler { await asking.value } onCancel: { asking.cancel() }
        }
        if q.sync(execute: { arriving.removeValue(forKey: clip.sha256) != nil }) { changed() }
        // In one step: who fetched the same file a moment ago may be reading it. After this Mac has
        // left the group, nothing stays.
        let kept = q.sync {
            guard found, !self.left, !it.off, Darwin.rename(part.path, dest.path) == 0 else { return false }
            hold(clip.sha256, dest)
            return true
        }
        if kept {
            saveSoon()
            return (dest, false)
        }
        if found || q.sync(execute: { self.left || it.off }) || Self.size(part) <= Self.size(left) || Darwin.rename(part.path, left.path) != 0 { try? fm.removeItem(at: part) }
        return nil
    }

    /// Makes a clip's file available once more from where it was copied from or saved to, if it is
    /// still the same there. What was copied together is packed again.
    private func holdAgain(_ clip: Clip, _ it: Coming, _ known: [URL]) -> URL? {
        guard let first = known.first, !q.sync(execute: { it.off }) else { return nil }
        let made = clip.items == nil ? nil : FileBundle.packAside(known, in: blobDir)
        // Unless it has gone to its place by then.
        defer { if let made { try? FileManager.default.removeItem(at: made.file) } }
        guard let found = clip.items == nil ? Contents(first) : made?.contents, found.sha == clip.sha256 else { return nil }
        let file = made == nil ? first : blobDir.appendingPathComponent(clip.sha256)
        // In one step: removed meanwhile, it isn't held again.
        let held = q.sync {
            guard !left, !it.off, made.map({ Darwin.rename($0.file.path, file.path) == 0 }) ?? true else { return false }
            hold(clip.sha256, file, made == nil ? found.from : nil)
            return true
        }
        guard held else { return nil }
        saveSoon()
        return file
    }

    /// What there is of a file that didn't arrive whole: left by a try that ended, or by an app
    /// that was closed in the middle of one. A download that is going on writes at least every 30 seconds.
    private func leftover(_ sha: String) -> URL? {
        let all = (try? FileManager.default.contentsOfDirectory(at: blobDir, includingPropertiesForKeys: nil)) ?? []
        return all.filter { u in
            guard u.lastPathComponent.hasPrefix(sha), u.pathExtension == "part" else { return false }
            let day = try? FileManager.default.attributesOfItem(atPath: u.path)[.modificationDate] as? Date
            return u.lastPathComponent == "\(sha).part" || (day?.timeIntervalSinceNow ?? 0) < -60
        }.max { Self.size($0) < Self.size($1) }
    }

    private static func size(_ file: URL) -> UInt64 { (try? FileManager.default.attributesOfItem(atPath: file.path)[.size] as? UInt64) ?? 0 }

    /// Fetches what is missing of a clip's file into `part`. Returns whether it is all there, and
    /// the right one.
    private func fetch(_ clip: Clip, from p: PeerInfo, into part: URL) async -> Bool {
        var here = Self.size(part)
        if here >= clip.size { here = 0 }
        guard var r = try? request(p.addr, "/v1/blob/\(clip.sha256)", timeout: 30) else { return false }
        if here > 0 { r.setValue("bytes=\(here)-", forHTTPHeaderField: "Range") }
        let asked = DispatchTime.now()
        let awaited = awaiting(p)
        let arrival = Arrival(into: part, here: here, size: clip.size) { [weak self] in
            awaited.heard()
            self?.hasArrived(clip, $0)
        }
        let end = await arrival.run(files.dataTask(with: r))
        if case .broken(let e) = end {
            // So that its next hello counts as coming back.
            if [.cannotConnectToHost, .timedOut, .networkConnectionLost, .notConnectedToInternet].contains(e?.code) { markOffline(p.id, asked: arrival.answer == nil ? asked : .now()) }
        } else if arrival.answer?.statusCode != 401 { awaited.heard() }
        if let answer = arrival.answer { heard(from: p.id, answer.value(forHTTPHeaderField: Packing.accept)) }
        var all = false
        if case .complete(let sha) = end {
            all = (sha ?? Contents(part)?.sha) == clip.sha256 && Self.size(part) == clip.size
        }
        awaited.fetched(all)
        awaited.end()
        switch end {
        case .broken, .refused: break
        case .useless, .complete: if !all { try? FileManager.default.removeItem(at: part) }
        }
        return all
    }

    /// Smaller files are here before anyone could read how far they are.
    private static let large: UInt64 = 5_000_000

    private func hasArrived(_ clip: Clip, _ bytes: UInt64) {
        guard clip.size >= Self.large else { return }
        let percent = Int(min(bytes, clip.size) * 100 / clip.size)
        let news = q.sync {
            guard arriving[clip.sha256] != percent else { return false }
            arriving[clip.sha256] = percent
            return true
        }
        if news { changed() }
    }

    /// Writes a file to disk as it comes in, after what is there from an earlier try.
    private final class Arrival: NSObject, URLSessionDataDelegate, @unchecked Sendable {
        enum End {
            /// All bytes are written; carries the streaming SHA-256 hex digest for fresh `200` downloads.
            case complete(String?)
            /// What came until then can stay.
            case broken(URLError?)
            /// The device doesn't have it.
            case refused
            /// What is there can't be the start of this file, or the disk is full.
            case useless
        }

        private let part: URL
        private let size: UInt64
        private let progress: (UInt64) -> Void
        // Only on the session's queue, one call after another.
        private var here: UInt64
        private var out: FileHandle?
        /// Incremental digest for fresh `200` transfers; nil for resumed `206` transfers.
        private var hasher: SHA256?
        /// If it comes packed.
        private var unpacker: Unpacker?
        /// How much may come of that. What packs worse than this isn't sent packed, and packed
        /// nothing could go on for ever.
        private var packedLeft: UInt64 = 0
        /// To read once it has ended.
        private(set) var answer: HTTPURLResponse?
        private var end: End?
        private let ending = Ending<End>()

        init(into part: URL, here: UInt64, size: UInt64, progress: @escaping (UInt64) -> Void) {
            (self.part, self.here, self.size, self.progress) = (part, here, size, progress)
        }

        func run(_ task: URLSessionDataTask) async -> End {
            task.delegate = self
            return await withTaskCancellationHandler {
                task.resume()
                return await ending.wait()
            } onCancel: { task.cancel() }
        }

        func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse, completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
            let r = response as? HTTPURLResponse
            answer = r
            switch r?.statusCode {
            case 206 where here > 0 && r?.value(forHTTPHeaderField: "Content-Range")?.hasPrefix("bytes \(here)-") == true:
                out = try? FileHandle(forWritingTo: part)
                _ = try? out?.seekToEnd()
                hasher = nil
            // The whole file: nothing was here, or that device is older than 0.16.
            case 200:
                here = 0
                FileManager.default.createFile(atPath: part.path, contents: nil)
                out = try? FileHandle(forWritingTo: part)
                hasher = SHA256()
            case 416: end = .useless
            default: end = .refused
            }
            if out == nil, end == nil { end = .refused }
            if end == nil, let packed = r?.value(forHTTPHeaderField: Packing.encoding) {
                unpacker = packed.lowercased() == Packing.name ? try? Unpacker() : nil
                // Another device states the size, and could say anything.
                let missing = min(size - here, maxFile)
                packedLeft = missing + missing / 8 + 64 * 1024
                if unpacker == nil { end = .refused }
            }
            completionHandler(end == nil ? .allow : .cancel)
        }

        func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
            guard end == nil else { return }
            do {
                if let unpacker {
                    guard data.count <= packedLeft else { throw Packing.TooMuch() }
                    packedLeft -= UInt64(data.count)
                    try unpacker.feed(data) { try write(Data($0)) }
                } else {
                    try write(data)
                }
            } catch {
                end = .useless
                return dataTask.cancel()
            }
            progress(here)
        }

        /// Never more than the clip says there is: a few kB can unpack to gigabytes.
        private func write(_ d: Data) throws {
            guard here + UInt64(d.count) <= min(size, maxFile), let out else { throw Packing.TooMuch() }
            try out.write(contentsOf: d)
            hasher?.update(data: d)
            here += UInt64(d.count)
        }

        func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
            try? out?.close()
            // Packed bytes that stop too early are a broken connection, whatever the system says.
            let cut = unpacker?.ended == false
            let done = end ?? (error == nil && here == size && !cut
                ? .complete(hasher.map { Data($0.finalize()).hex })
                : .broken(error as? URLError ?? (cut ? URLError(.networkConnectionLost) : nil)))
            ending.come(done)
        }
    }

    /// Fetches an announced image or file, trying again after each of `waits` (seconds): the
    /// device that has it may be asleep or still reconnecting. Also tries as soon as a device
    /// comes back. Stops once a newer clip arrives, but not for the same file sent again or for something
    /// that was given to this Mac only, nor if someone asked for this one.
    func fetchBlob(_ clip: Clip, retryingAfter waits: [TimeInterval], askedFor: Bool = false) async -> URL? {
        await fetching(clip) { await self.fetchBlob(clip, $0, retryingAfter: waits, askedFor: askedFor) }
    }

    private func fetchBlob(_ clip: Clip, _ it: Coming, retryingAfter waits: [TimeInterval], askedFor: Bool) async -> URL? {
        // Called off before this, nothing would wake it later.
        var seen = q.sync { stirs }
        if hasLeft || q.sync(execute: { it.off }) { return nil }
        if let got = await fetchBlob(clip, it) { return got.file }
        for wait in waits {
            let end = Date().addingTimeInterval(wait)
            while true {
                let stirred = await nap(until: end, since: seen)
                seen = q.sync { stirs }
                guard askedFor || isLatest(clip.sha256), !hasLeft, !q.sync(execute: { it.off }) else { return nil }
                if let got = await fetchBlob(clip, it) { return got.file }
                if !stirred { break }
            }
        }
        return nil
    }

    /// Whether it is the newest clip here or in the group.
    private func isLatest(_ sha: String) -> Bool { q.sync { [newestClip, behind].contains { $0?.sha256 == sha } } }

    /// The same for the app: tries again for a while, then waits up to a day for a device that
    /// has it to come back.
    func fetchBlobPatiently(_ clip: Clip, askedFor: Bool = false) async -> URL? {
        await fetchBlob(clip, retryingAfter: [5, 15, 60, 300, 900, 86_400], askedFor: askedFor)
    }

    /// An image or file is in another place now, where other devices get it from. Unless it was
    /// removed meanwhile: then they don't.
    func moved(_ sha: String, to file: URL) {
        let isHeld = q.sync {
            guard blobs.contains(where: { $0.sha == sha }) else { return false }
            hold(sha, file)
            return true
        }
        guard isHeld else { return }
        saveSoon()
    }

    /// Makes an image or file available to other devices, in place of the oldest one.
    /// `read` is how it was when its contents were read: it may have been edited since.
    private func keepBlob(_ sha: String, _ file: URL, _ read: Storage.Blob? = nil, copied: Bool = false) {
        q.sync { hold(sha, file, read, copied: copied) }
    }

    /// The same, to call on `q`.
    private func hold(_ sha: String, _ file: URL, _ read: Storage.Blob? = nil, copied: Bool = false) {
        guard !left else { return }
        if copied, !blobs.contains(where: { $0.sha == sha }) { unsent.insert(sha) }
        let existing = blobs.last { $0.sha == sha && $0.path == file.path }
        blobs.removeAll { $0.sha == sha }
        let verified = read.flatMap { $0.sha == sha && $0.path == file.path ? $0 : nil } ?? existing ?? Storage.Blob(sha: sha, path: file.path)
        blobs.append(verified)
        blobs = blobs.suffix(Storage.keepBlobs)
        unsent.formIntersection(blobs.map(\.sha))
        disk.async { [self] in
            // A file that was sent again is older than its last clip, so its age alone doesn't tell.
            // Two places go by age, for one that was written a moment ago and isn't among these yet.
            // The group's newest clip stays too while something given to this Mac is newer: the others may ask for it.
            let (latest, held) = q.sync { ([newestClip, behind], blobs) }
            var keep = Set([sha] + latest.compactMap { $0?.sha256 })
            for b in held.reversed() where keep.count < Storage.keepBlobs - 2 { keep.insert(b.sha) }
            Storage.pruneBlobs(in: blobDir, keeping: keep)
        }
    }
}

/// How something ended, for the one who waits for it. That can be known before anyone waits: a
/// request of a task that was cancelled ends at once.
final class Ending<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var known: T?
    private var waiter: CheckedContinuation<T, Never>?

    /// To call once.
    func come(_ end: T) {
        let waiter = lock.withLock {
            known = end
            return self.waiter
        }
        waiter?.resume(returning: end)
    }

    /// To call once.
    func wait() async -> T {
        await withCheckedContinuation { c in
            let end = lock.withLock {
                if known == nil { waiter = c }
                return known
            }
            if let end { c.resume(returning: end) }
        }
    }
}

func constantTimeEqual(_ a: String, _ b: String) -> Bool {
    let x = Array(a.utf8), y = Array(b.utf8)
    guard x.count == y.count else { return false }
    return zip(x, y).reduce(0) { $0 | ($1.0 ^ $1.1) } == 0
}
