import Foundation

/// Talks to a 0.x TailClip hub, so this Mac keeps syncing with devices that haven't moved
/// to peer-to-peer yet. Goes away with the hub.
final class HubBridge {
    struct Item: Decodable {
        var id: String
        var kind: String
        var text: String?
        var filename: String?
        var mime: String?
        var size: UInt64
        var sha256: String
        var device: String
        var platform: String
    }

    let base: String
    private let token: String
    private let device: String
    private var task: Task<Void, Never>?
    private let session: URLSession
    private static let lookups = DispatchQueue(label: "tailclip.hub", qos: .utility, attributes: .concurrent)

    /// Follows no redirect: the token would go along to wherever it leads.
    private final class StayingThere: NSObject, URLSessionTaskDelegate {
        func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
            completionHandler(nil)
        }
    }

    /// Called on the main queue.
    var onItem: (Item) -> Void = { _ in }
    var onConnected: (Bool) -> Void = { _ in }

    /// Reads a pairing link like `http://100.x.y.z:8787/?token=abc`.
    static func parse(_ link: String) -> (base: String, token: String)? {
        guard let c = URLComponents(string: link.trimmingCharacters(in: .whitespacesAndNewlines)),
              let scheme = c.scheme, scheme.hasPrefix("http"), let host = c.host,
              let token = c.queryItems?.first(where: { $0.name == "token" })?.value, token.count >= 16 else { return nil }
        let base = "\(scheme)://\(host)\(c.port.map { ":\($0)" } ?? "")"
        // A name can be fine in a link and still not make an address, with a space in it for one.
        return URL(string: base) == nil ? nil : (base, token)
    }

    init(base: String, token: String, device: String) {
        self.base = base
        self.token = token
        self.device = device
        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 70
        // Straight to the hub, as for peers: a web proxy has no business seeing what was copied.
        cfg.connectionProxyDictionary = [:]
        session = URLSession(configuration: cfg, delegate: StayingThere(), delegateQueue: nil)
    }

    func start() {
        task = Task.detached { [weak self] in
            var backoff: UInt64 = 1
            while !Task.isCancelled, let self {
                do {
                    var r = try await self.request("/api/events?device=\(self.device.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? "")&platform=\(platformName)&version=\(appVersion)")
                    r.timeoutInterval = 70
                    let (bytes, resp) = try await self.session.bytes(for: r)
                    guard (resp as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.userAuthenticationRequired) }
                    DispatchQueue.main.async { self.onConnected(true) }
                    backoff = 1
                    var event = ""
                    for try await line in bytes.lines {
                        if line.hasPrefix("event:") { event = line.dropFirst(6).trimmingCharacters(in: .whitespaces) }
                        else if line.hasPrefix("data:"), event == "clip",
                                let item = try? JSONDecoder().decode(Item.self, from: Data(line.dropFirst(5).utf8)) {
                            DispatchQueue.main.async { self.onItem(item) }
                        }
                    }
                } catch {}
                DispatchQueue.main.async { self.onConnected(false) }
                try? await Task.sleep(nanoseconds: backoff * 1_000_000_000)
                backoff = min(backoff * 2, 30)
            }
        }
    }

    func stop() {
        task?.cancel()
        session.getAllTasks { $0.forEach { $0.cancel() } }
    }

    /// The session would stay for as long as the app runs. Only here, once nothing uses it any more:
    /// a request that was made on one that has ended would take the app down.
    deinit { session.invalidateAndCancel() }

    /// Fails for a hub that Tailscale should carry when it doesn't: with Tailscale off, whoever has that
    /// address on this network would get the token and every copy. A hub on the home network is called as ever.
    private func request(_ path: String) async throws -> URLRequest {
        guard let url = URL(string: base + path), let host = url.host else { throw URLError(.badURL) }
        let stays = await withCheckedContinuation { c in
            Self.lookups.async { c.resume(returning: Tailnet.hubStaysInside(host, found: Tailnet.addresses(of: host))) }
        }
        guard stays else { throw URLError(.cannotConnectToHost) }
        try Task.checkCancellation()
        var r = URLRequest(url: url)
        r.setValue(token, forHTTPHeaderField: "X-TailClip-Token")
        r.setValue(platformName, forHTTPHeaderField: "X-TailClip-Platform")
        return r
    }

    func sendText(_ text: String) async {
        guard var r = try? await request("/api/clip") else { return }
        r.httpMethod = "POST"
        r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        r.httpBody = try? JSONSerialization.data(withJSONObject: ["text": text, "device": device, "platform": platformName])
        _ = try? await session.data(for: r)
    }

    func sendFile(_ url: URL, name: String, mime: String, kind: String) async {
        // Not in a header, which can't hold every name: Macs are called "Anna’s MacBook".
        guard var r = try? await request("/api/clip?device=\(device.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? "")") else { return }
        r.httpMethod = "POST"
        r.setValue(mime, forHTTPHeaderField: "Content-Type")
        r.setValue(name.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? "file", forHTTPHeaderField: "X-TailClip-Filename")
        r.setValue(kind, forHTTPHeaderField: "X-TailClip-Kind")
        _ = try? await session.upload(for: r, fromFile: url)
    }

    func download(_ item: Item) async -> URL? {
        guard let r = try? await request("/api/files/\(item.id)"), let (tmp, resp) = try? await session.download(for: r) else { return nil }
        guard (resp as? HTTPURLResponse)?.statusCode == 200 else {
            try? FileManager.default.removeItem(at: tmp)
            return nil
        }
        return tmp
    }
}
