import Foundation
import Network

/// This Mac's node in the TailClip peer group: finds peers over Tailscale, keeps the
/// newest clip, pushes local copies, serves images and files to peers that fetch them.
final class Node {
    struct PeerState: Equatable {
        var info: PeerInfo
        var online: Bool
        var lastFail: Date?
    }

    let key: GroupKey
    private let token: String
    private let q = DispatchQueue(label: "tailclip.node")
    private let server = HTTPServer()
    private let session: URLSession
    private var monitor: NWPathMonitor?
    private var timer: DispatchSourceTimer?

    private(set) var me: PeerInfo
    private var clock: UInt64
    private var newestClip: Clip?
    private var peerMap: [String: PeerState] = [:]
    private var notTailClip: [String: Date] = [:]
    /// Images and files this Mac can hand out, by SHA-256.
    private var blobs: [String: URL] = [:]
    var hubURL: String? { didSet { save() } }

    /// Called on the main queue.
    var onReceived: (Clip) -> Void = { _ in }
    var onChange: () -> Void = {}

    init(key: GroupKey, name: String) {
        self.key = key
        token = key.requestToken
        let saved = Storage.loadState()
        me = PeerInfo(id: saved?.id ?? UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased(),
                      name: name, platform: platformName, version: appVersion)
        clock = saved?.clock ?? 0
        newestClip = saved?.newest
        hubURL = saved?.hubURL
        for p in saved?.peers ?? [] { peerMap[p.id] = PeerState(info: p, online: false) }
        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 3
        cfg.timeoutIntervalForResource = 600
        cfg.waitsForConnectivity = false
        session = URLSession(configuration: cfg)
        server.handler = { [weak self] r in self?.handle(r) ?? .notFound }
        save()
    }

    var newest: Clip? { q.sync { newestClip } }
    var peers: [PeerState] { q.sync { Array(peerMap.values) }.sorted { $0.info.name.localizedStandardCompare($1.info.name) == .orderedAscending } }
    var listening: Bool { server.boundIP != nil }

    func rename(_ name: String) {
        q.sync { me.name = name }
        save()
    }

    // MARK: lifecycle

    func start() {
        rebind()
        Task.detached { await self.discover() }
        // Rebind and look around whenever the network (or Tailscale) changes.
        let m = NWPathMonitor()
        m.pathUpdateHandler = { [weak self] _ in
            self?.q.asyncAfter(deadline: .now() + 1.5) {
                self?.rebind()
                Task.detached { await self?.discover(); await self?.catchUp() }
            }
        }
        m.start(queue: q)
        monitor = m
        // Tailscale gives no change notifications to apps; a slow round finds devices that just came online.
        let t = DispatchSource.makeTimerSource(queue: q)
        t.schedule(deadline: .now() + 60, repeating: 60, leeway: .seconds(15))
        t.setEventHandler { [weak self] in Task.detached { await self?.discover() } }
        t.resume()
        timer = t
    }

    func stop() {
        timer?.cancel()
        monitor?.cancel()
        server.stop()
    }

    private func rebind() {
        if let ip = Tailnet.localIP() {
            server.listen(on: ip)
            q.async { self.me.addr = "\(ip):\(peerPort)" }
        } else {
            server.stop()
            q.async { self.me.addr = "" }
        }
        changed()
    }

    private func save() {
        let s = q.sync { Storage.Saved(id: me.id, clock: clock, newest: newestClip, peers: peerMap.values.map(\.info), hubURL: hubURL) }
        Storage.saveState(s)
    }

    private func changed() { DispatchQueue.main.async { self.onChange() } }

    // MARK: serving

    private func handle(_ r: HTTPServer.Request) -> HTTPServer.Response {
        guard let t = r.headers["x-tailclip-key"], constantTimeEqual(t, token) else { return .unauthorized }
        if let h = r.headers["x-tailclip-peer"], let d = Data(base64urlNoPad: h), var info = try? JSONDecoder().decode(PeerInfo.self, from: d) {
            if let ip = r.remoteIP, !ip.hasPrefix("127.") { info.addr = "\(ip):\(peerPort)" }
            if !info.addr.isEmpty { learn(info, seen: true) }
        }
        let path = r.path.split(separator: "?").first.map(String.init) ?? r.path
        switch (r.method, path) {
        case ("GET", "/v1/hello"): return .json(hello())
        case ("GET", "/v1/newest"): return .json(newest)
        case ("POST", "/v1/clip"):
            guard let clip = try? JSONDecoder().decode(Clip.self, from: r.body) else { return HTTPServer.Response(status: 400) }
            let accepted = accept(clip, how: "received")
            return .json(PushReply(accepted: accepted, newest: accepted ? nil : newest))
        case ("GET", _) where path.hasPrefix("/v1/blob/"):
            let sha = String(path.dropFirst("/v1/blob/".count))
            guard let url = q.sync(execute: { blobs[sha] }), let data = try? Data(contentsOf: url, options: .mappedIfSafe) else { return .notFound }
            let mime = q.sync { newestClip?.sha256 == sha ? newestClip?.mime : nil } ?? "application/octet-stream"
            return HTTPServer.Response(status: 200, contentType: mime, body: data)
        default: return .notFound
        }
    }

    private func hello() -> Hello {
        q.sync { Hello(me: me, clock: clock, newest: newestClip, peers: peerMap.values.map(\.info)) }
    }

    // MARK: state

    /// Keeps a clip if it's newer than ours, then tells the app (which applies it to the clipboard).
    /// A device that has never held a clip (just joined) takes what it catches up on as
    /// its starting point instead of pasting it: it isn't news to anyone.
    @discardableResult
    func accept(_ clip: Clip, how: String) -> Bool {
        let (isNew, firstEver): (Bool, Bool) = q.sync {
            clock = max(clock, clip.stamp)
            guard clip.isNewer(than: newestClip) else { return (false, false) }
            let first = newestClip == nil
            newestClip = clip
            return (true, first)
        }
        guard isNew else { return false }
        Log.info("\(how): \(clip.kind) from \(clip.originName)")
        save()
        let apply = !(firstEver && how.hasPrefix("caught up"))
        DispatchQueue.main.async { if apply { self.onReceived(clip) }; self.onChange() }
        return true
    }

    func learn(_ info: PeerInfo, seen: Bool) {
        let mine = q.sync { me }
        guard !info.id.isEmpty, info.id != mine.id, info.addr.isEmpty || info.addr != mine.addr else { return }
        let changedAny: Bool = q.sync {
            // One address is one device: a device seen at an address replaces any older
            // identity there (an app reinstalled, or a test daemon replaced by the app).
            if seen, !info.addr.isEmpty {
                for (id, p) in peerMap where id != info.id && p.info.addr == info.addr { peerMap[id] = nil }
            } else if !info.addr.isEmpty, peerMap[info.id] == nil, peerMap.values.contains(where: { $0.info.addr == info.addr }) {
                return false
            }
            let old = peerMap[info.id]
            var merged = PeerState(info: info, online: seen || (old?.online ?? false), lastFail: old?.lastFail)
            if merged.info.addr.isEmpty { merged.info.addr = old?.info.addr ?? "" }
            if merged.info.version.isEmpty { merged.info.version = old?.info.version ?? "" }
            if old == merged { return false }
            if old == nil, seen { Log.info("found \(info.name) (\(info.platform)) at \(info.addr)") }
            peerMap[info.id] = merged
            return true
        }
        if changedAny { save(); changed() }
    }

    private func markOffline(_ id: String) {
        q.sync {
            if peerMap[id]?.online == true { Log.info("lost \(peerMap[id]!.info.name)") }
            peerMap[id]?.online = false
            peerMap[id]?.lastFail = Date()
        }
        changed()
    }

    func forgetAll() {
        q.sync { peerMap = [:]; newestClip = nil; clock = 0; blobs = [:] }
        save()
        changed()
    }

    // MARK: talking to peers

    private func request(_ addr: String, _ path: String, method: String = "GET", body: Data? = nil, timeout: TimeInterval = 3) -> URLRequest {
        var r = URLRequest(url: URL(string: "http://\(addr)\(path)")!, timeoutInterval: timeout)
        r.httpMethod = method
        r.setValue(token, forHTTPHeaderField: "X-TailClip-Key")
        r.setValue((try? jsonEncoder.encode(q.sync { me }))?.base64urlNoPad, forHTTPHeaderField: "X-TailClip-Peer")
        if let body { r.httpBody = body; r.setValue("application/json", forHTTPHeaderField: "Content-Type") }
        return r
    }

    /// Says hello: learns the peer and those it knows, and catches up if it has something newer.
    @discardableResult
    func greet(_ addr: String) async -> Bool {
        guard let (data, resp) = try? await session.data(for: request(addr, "/v1/hello")),
              (resp as? HTTPURLResponse)?.statusCode == 200,
              let h = try? JSONDecoder().decode(Hello.self, from: data) else { return false }
        var info = h.me
        if info.addr.isEmpty { info.addr = addr }
        learn(info, seen: true)
        for p in h.peers { learn(p, seen: false) }
        q.sync { clock = max(clock, h.clock) }
        if let c = h.newest { accept(c, how: "caught up from \(info.name)") }
        return true
    }

    /// One discovery round: greet online Tailscale devices we haven't heard from.
    func discover() async {
        guard let net = Tailnet.status() else { await catchUp(); return }
        let online = Set(net.online.map(\.0))
        let (candidates, gone): ([String], [String]) = q.sync {
            var c: [String] = []
            for ip in online {
                let addr = "\(ip):\(peerPort)"
                if peerMap.values.contains(where: { $0.online && $0.info.addr == addr }) { continue }
                if let t = notTailClip[addr], Date().timeIntervalSince(t) < 300 { continue }
                c.append(addr)
            }
            // Phones don't show as online to `tailscale status` reliably; they're only dropped when a push fails.
            let g = peerMap.values.filter { p in
                p.online && p.info.platform != "android" && !online.contains(where: { ip in p.info.addr.hasPrefix("\(ip):") })
            }.map(\.info.id)
            return (c, g)
        }
        for id in gone { markOffline(id) }
        await withTaskGroup(of: Void.self) { g in
            for addr in candidates {
                g.addTask {
                    if !(await self.greet(addr)) { self.q.sync { self.notTailClip[addr] = Date() } }
                }
            }
        }
    }

    /// Asks every known peer for news.
    func catchUp() async {
        let all = q.sync { peerMap.values.filter { !$0.info.addr.isEmpty } }
        await withTaskGroup(of: Void.self) { g in
            for p in all { g.addTask { if !(await self.greet(p.info.addr)) { self.markOffline(p.info.id) } } }
        }
    }

    // MARK: sharing

    /// Makes a clip from something copied on this Mac and pushes it to every peer.
    @discardableResult
    func share(kind: String, text: String? = nil, file: URL? = nil, name: String? = nil, mime: String? = nil) -> Clip? {
        var size: UInt64 = 0
        var sha = ""
        if let text {
            let d = Data(text.utf8)
            size = UInt64(d.count)
            sha = d.sha256Hex
        } else if let file, let d = try? Data(contentsOf: file, options: .mappedIfSafe) {
            size = UInt64(d.count)
            sha = d.sha256Hex
            q.sync { blobs[sha] = file; trimBlobs() }
        } else { return nil }
        let clip: Clip = q.sync {
            clock = tick(clock)
            let c = Clip(id: UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased(), origin: me.id, originName: me.name,
                         stamp: clock, kind: kind, text: text, name: name, mime: mime, size: size, sha256: sha, createdAt: ISO8601DateFormatter.now())
            newestClip = c
            return c
        }
        save()
        changed()
        Task.detached { await self.push(clip) }
        return clip
    }

    private func push(_ clip: Clip) async {
        let targets = q.sync { peerMap.values.filter { !$0.info.addr.isEmpty }.map(\.info) }
        let body = try? jsonEncoder.encode(clip)
        await withTaskGroup(of: Void.self) { g in
            for p in targets {
                g.addTask {
                    let started = Date()
                    guard let (data, resp) = try? await self.session.data(for: self.request(p.addr, "/v1/clip", method: "POST", body: body)),
                          (resp as? HTTPURLResponse)?.statusCode == 200 else {
                        self.markOffline(p.id)
                        return
                    }
                    self.learn(p, seen: true)
                    Log.info("sent to \(p.name) in \(Int(Date().timeIntervalSince(started) * 1000)) ms")
                    if let reply = try? JSONDecoder().decode(PushReply.self, from: data), let newer = reply.newest {
                        self.accept(newer, how: "\(p.name) had newer")
                    }
                }
            }
        }
    }

    /// Fetches an image or file announced by a clip, from its origin first, then anyone.
    func fetchBlob(_ clip: Clip) async -> URL? {
        let dest = Storage.blobDir.appendingPathComponent(clip.sha256)
        if let d = try? Data(contentsOf: dest, options: .mappedIfSafe), d.sha256Hex == clip.sha256 {
            q.sync { blobs[clip.sha256] = dest }
            return dest
        }
        let sources = q.sync { () -> [String] in
            let all = peerMap.values.filter { !$0.info.addr.isEmpty }
            return (all.filter { $0.info.id == clip.origin } + all.filter { $0.info.id != clip.origin }).map(\.info.addr)
        }
        for addr in sources {
            guard let (tmp, resp) = try? await session.download(for: request(addr, "/v1/blob/\(clip.sha256)", timeout: 30)),
                  (resp as? HTTPURLResponse)?.statusCode == 200,
                  let d = try? Data(contentsOf: tmp, options: .mappedIfSafe), d.sha256Hex == clip.sha256 else { continue }
            try? FileManager.default.removeItem(at: dest)
            try? FileManager.default.moveItem(at: tmp, to: dest)
            q.sync { blobs[clip.sha256] = dest; trimBlobs() }
            return dest
        }
        return nil
    }

    /// Keeps the 20 most recent blobs servable; older ones are deleted from the cache.
    private func trimBlobs() {
        guard blobs.count > 20 else { return }
        let dir = Storage.blobDir.path
        let sorted = blobs.sorted {
            let a = (try? FileManager.default.attributesOfItem(atPath: $0.value.path)[.modificationDate] as? Date) ?? .distantPast
            let b = (try? FileManager.default.attributesOfItem(atPath: $1.value.path)[.modificationDate] as? Date) ?? .distantPast
            return a > b
        }
        for (sha, url) in sorted.dropFirst(20) {
            blobs[sha] = nil
            if url.path.hasPrefix(dir) { try? FileManager.default.removeItem(at: url) }
        }
    }
}

func constantTimeEqual(_ a: String, _ b: String) -> Bool {
    let x = Array(a.utf8), y = Array(b.utf8)
    guard x.count == y.count else { return false }
    return zip(x, y).reduce(0) { $0 | ($1.0 ^ $1.1) } == 0
}
