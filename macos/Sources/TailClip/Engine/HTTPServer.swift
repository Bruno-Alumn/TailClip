import Foundation
import Network

/// A deliberately small HTTP/1.1 server for the peer protocol: one request per
/// connection, bodies up to `maxBody`, packed or not, nothing else.
final class HTTPServer {
    struct Request {
        var method: String
        var path: String
        var headers: [String: String]
        var body: Data
        /// The file that came after the JSON in the body, if one did.
        var file: Data?
        var remoteIP: String?
    }

    struct Response {
        var status: Int
        var contentType = "application/json"
        var body = Data()
        /// Sent in place of `body`: a file, from where the handle stands, and how many bytes.
        var file: (handle: FileHandle, count: Int)?
        /// Which part of a file this is.
        var range: String?

        static func json<T: Encodable>(_ v: T) -> Response { Response(status: 200, body: (try? jsonEncoder.encode(v)) ?? Data("null".utf8)) }
        static let unauthorized = refusal(401)
        static let notFound = refusal(404)
        static func refusal(_ status: Int) -> Response { Response(status: status, body: Data("{}".utf8)) }
    }

    static let maxBody = 16 * 1024 * 1024
    /// An answer can have the longest clip in it, and more.
    static let maxAnswer = maxBody + 64 * 1024
    /// A request's first line and headers together. Ours take a few hundred bytes.
    private let maxHead = 64 * 1024
    /// A connection that makes no progress for this long is closed.
    private let patience: TimeInterval
    private let queue = DispatchQueue(label: "tailclip.http")
    private let workQueue = DispatchQueue(label: "tailclip.http.work", qos: .userInitiated, attributes: .concurrent)
    /// Where requests are unpacked, handled and packed, without holding up other connections.
    private lazy var work: OperationQueue = {
        let q = OperationQueue()
        q.name = "tailclip.http.work"
        q.qualityOfService = .userInitiated
        q.underlyingQueue = workQueue
        q.maxConcurrentOperationCount = max(4, min(16, ProcessInfo.processInfo.activeProcessorCount))
        return q
    }()
    /// Where files are packed that are on their way.
    /// How many files are packed at once. Each takes a good part of a core; more than that go as they are.
    let packingTurns = DispatchSemaphore(value: 8)
    private let packing = DispatchQueue(label: "tailclip.packing", qos: .userInitiated, attributes: .concurrent)
    /// Guards `listener` and `ip`: the app asks from the main thread, the node moves the
    /// listener from its own queue, and a failure arrives on ours.
    private let lock = NSLock()
    private var listener: NWListener?
    private var ip: String?
    var boundIP: String? { lock.withLock { ip } }
    /// The port in use, once listening.
    var port: UInt16? { lock.withLock { listener?.port?.rawValue } }
    var handler: (Request) -> Response = { _ in .notFound }
    /// Asked once a request's headers are in, before its body is read: whether the sender
    /// holds the group's key. Anyone on the tailnet can connect; only the group gets a body read.
    var allows: ([String: String]) -> Bool = { _ in true }
    /// What this device takes, said with every answer.
    var accepts: () -> Accepts = { Accepts(deflate: true) }
    /// Called when the listener gave up by itself (its address went away, or the port is taken).
    var onFailure: () -> Void = {}
    /// Connections that haven't sent a whole request yet, oldest first (only on `queue`).
    /// Anyone on the tailnet can open one and say nothing, and each takes a file descriptor;
    /// a device of ours sends its request at once.
    private var waiting: [NWConnection] = []
    private let maxWaiting = 64

    init(patience: TimeInterval = 30) { self.patience = patience }

    /// Listens on `ip` only. Calling again with a new address moves the listener.
    func listen(on ip: String, port: UInt16 = peerPort) {
        lock.withLock {
            if self.ip == ip, listener != nil { return }
            close()
            // Without `noDelay`, the end of a reply waits for the other side to confirm its start.
            let tcp = NWProtocolTCP.Options()
            tcp.noDelay = true
            let params = NWParameters(tls: nil, tcp: tcp)
            params.allowLocalEndpointReuse = true
            params.requiredLocalEndpoint = .hostPort(host: NWEndpoint.Host(ip), port: NWEndpoint.Port(rawValue: port)!)
            guard let l = try? NWListener(using: params) else { Log.info("can't listen on \(ip)"); return }
            l.newConnectionHandler = { [weak self] c in self?.accept(c) }
            l.stateUpdateHandler = { [weak self, weak l] s in
                switch s {
                case .ready: Log.info("listening on \(ip):\(l?.port?.rawValue ?? port)")
                // `waiting` is what an address that is gone by now gives. It may never recover.
                case .failed(let e), .waiting(let e):
                    Log.info("listener failed: \(e)")
                    // Forgotten at once, so the next look at the network starts a new one. Not
                    // if it has been replaced already: that one is fine.
                    guard let self, let l else { return }
                    let wasOurs = self.lock.withLock {
                        guard self.listener === l else { return false }
                        self.close()
                        return true
                    }
                    if wasOurs { self.onFailure() }
                default: break
                }
            }
            l.start(queue: queue)
            listener = l
            self.ip = ip
        }
    }

    func stop() { lock.withLock { close() } }

    /// With `lock` held.
    private func close() {
        listener?.cancel()
        listener = nil
        ip = nil
    }

    /// A request whose body may still be on its way.
    private struct Head {
        var request: Request
        /// Where the body starts in what was received, and how long it is.
        var bodyStart: Int
        var length: Int
    }

    private enum Parsed {
        case incomplete
        case refused(Int)
        case head(Head)
    }

    private func accept(_ c: NWConnection) {
        // Whoever has kept us waiting longest makes room, so a crowd that says nothing
        // can neither use up what the app may have open nor keep the group's devices out.
        if waiting.count >= maxWaiting { waiting.removeFirst().cancel() }
        waiting.append(c)
        c.stateUpdateHandler = { [weak self, weak c] state in
            if case .cancelled = state { self?.waiting.removeAll { $0 === c } }
        }
        c.start(queue: queue)
        let watchdog = Watchdog(c, patience: patience, queue: queue)
        var buf = Data()
        var head: Head?
        func readMore() {
            c.receive(minimumIncompleteLength: 1, maximumLength: 256 * 1024) { [weak self] data, _, done, err in
                guard let self else { c.cancel(); return }
                watchdog.progress()
                if let data { buf.append(data) }
                if head == nil {
                    let parsed = self.parseHead(buf, from: c.endpoint)
                    if case .incomplete = parsed {} else { self.waiting.removeAll { $0 === c } }
                    switch parsed {
                    case .incomplete: break
                    case .refused(let status): return self.send(.refusal(status), on: c, watchdog)
                    case .head(let h):
                        // Before the body is read, so only the group can make this Mac hold one,
                        // and none longer than a clip can be.
                        guard self.allows(h.request.headers) else { return self.send(.unauthorized, on: c, watchdog) }
                        guard h.length <= Self.maxBody else { return self.send(.refusal(413), on: c, watchdog) }
                        buf.reserveCapacity(h.bodyStart + h.length)
                        head = h
                    }
                }
                if var h = head, buf.count - h.bodyStart >= h.length {
                    h.request.body = buf.subdata(in: h.bodyStart..<(h.bodyStart + h.length))
                    buf = Data()
                    let req = h.request
                    self.work.addOperation { [weak self] in
                        guard let self, c.state != .cancelled else { c.cancel(); return }
                        self.process(req, on: c, watchdog)
                    }
                } else if done || err != nil {
                    c.cancel()
                } else {
                    readMore()
                }
            }
        }
        readMore()
    }

    /// Unpacks the request body if needed, runs the handler, and starts sending the response.
    /// Runs on `work` so CPU and disk work on one connection never stalls other connections.
    private func process(_ request: Request, on c: NWConnection, _ watchdog: Watchdog) {
        var req = request
        if let stated = req.headers[Packing.file.lowercased()] {
            let body = req.body
            // Digits only: `Int` takes a sign as well.
            guard stated.utf8.allSatisfy({ (0x30...0x39).contains($0) }), let count = Int(stated), count <= body.count,
                  req.headers[Packing.encoding.lowercased()] == nil else { return send(.refusal(400), on: c, watchdog) }
            (req.body, req.file) = (body.dropLast(count), body.suffix(count))
        }
        if let packed = req.headers[Packing.encoding.lowercased()] {
            do {
                guard packed.lowercased() == Packing.name else { throw Packing.Damaged() }
                req.body = try Packing.unpack(req.body, atMost: Self.maxBody)
            } catch { return send(.refusal(error is Packing.TooMuch ? 413 : 400), on: c, watchdog) }
        }
        send(handler(req), packed: Accepts(req.headers[Packing.accept.lowercased()]).deflate, on: c, watchdog)
    }

    /// Closes a connection whose other end went silent. A large file on a slow link takes
    /// minutes, so only a pause counts, not the total time.
    private final class Watchdog {
        private weak var connection: NWConnection?
        private let patience: TimeInterval
        private let queue: DispatchQueue
        private var last = DispatchTime.now()

        init(_ c: NWConnection, patience: TimeInterval, queue: DispatchQueue) {
            connection = c
            self.patience = patience
            self.queue = queue
            check()
        }

        func progress() { last = .now() }

        private func check() {
            queue.asyncAfter(deadline: last + patience) {
                guard let c = self.connection, c.state != .cancelled else { return }
                if DispatchTime.now() >= self.last + self.patience { c.cancel() } else { self.check() }
            }
        }
    }

    /// Reads the request line and headers from what has arrived so far.
    private func parseHead(_ buf: Data, from remote: NWEndpoint) -> Parsed {
        guard let end = buf.range(of: Data("\r\n\r\n".utf8)) else { return buf.count > maxHead ? .refused(431) : .incomplete }
        guard end.lowerBound <= maxHead else { return .refused(431) }
        guard let text = String(data: buf[..<end.lowerBound], encoding: .isoLatin1) else { return .refused(400) }
        var lines = text.components(separatedBy: "\r\n")
        let first = lines.removeFirst().split(separator: " ")
        guard first.count >= 2 else { return .refused(400) }
        var headers: [String: String] = [:]
        for l in lines {
            guard let i = l.firstIndex(of: ":") else { continue }
            headers[l[..<i].trimmingCharacters(in: .whitespaces).lowercased()] = l[l.index(after: i)...].trimmingCharacters(in: .whitespaces)
        }
        // A length that isn't a count of bytes must not be taken for one: a negative one
        // would name a body that ends before it starts.
        var length = 0
        if let stated = headers["content-length"] {
            guard let n = Int(stated), n >= 0 else { return .refused(400) }
            length = n
        }
        var ip: String?
        if case let .hostPort(host, _) = remote {
            switch host {
            case .ipv4(let a): ip = "\(a)"
            case .ipv6(let a): ip = "\(a)".replacingOccurrences(of: "::ffff:", with: "")
            case .name(let n, _): ip = n
            @unknown default: break
            }
        }
        let request = Request(method: String(first[0]), path: String(first[1]), headers: headers, body: Data(),
                              remoteIP: ip?.components(separatedBy: "%").first)
        return .head(Head(request: request, bodyStart: end.upperBound, length: length))
    }

    /// `packed`: the other device can unpack, so what gets smaller that way is sent packed.
    private func send(_ r: Response, packed: Bool = false, on c: NWConnection, _ watchdog: Watchdog) {
        let reasons = [200: "OK", 206: "Partial Content", 416: "Range Not Satisfiable", 400: "Bad Request", 401: "Unauthorized", 404: "Not Found", 413: "Content Too Large", 431: "Request Header Fields Too Large"]
        // A file's type comes from the device it was copied on. Nothing in it may start a line of its own.
        let type = r.contentType.filter { ($0.asciiValue ?? 0) >= 0x20 && $0.asciiValue != 0x7F }
        let accepts = self.accepts().header
        func head(_ length: String, packed: Bool) -> Data {
            Data("HTTP/1.1 \(r.status) \(reasons[r.status] ?? "Error")\r\nContent-Type: \(type.isEmpty ? "application/octet-stream" : type)\r\n\(length)\(r.range.map { "\r\nContent-Range: \($0)" } ?? "")\(packed ? "\r\n\(Packing.encoding): \(Packing.name)" : "")\r\n\(Packing.accept): \(accepts)\r\nConnection: close\r\n\r\n".utf8)
        }
        if packed, let file = r.file, Packing.pays(file.handle, file.count), let turn = Turn(packingTurns) {
            return sendPacked(file, turn, after: head("Transfer-Encoding: chunked", packed: true), on: c, watchdog)
        }
        if let file = r.file {
            // Piece by piece off `queue`: a file can be 2 GB, and each piece that is through shows
            // the watchdog that the other end is there. If a file has become shorter meanwhile, or
            // its disk is gone, the other device notices that some of it is missing.
            let io = packing
            func sendFile(_ head: Data, left: Int) {
                let most = min(left, Self.piece)
                let piece = (try? file.handle.read(upToCount: most)) ?? Data()
                guard !piece.isEmpty || left == 0 else { return c.cancel() }
                c.send(content: head + piece, completion: .contentProcessed { err in
                    watchdog.progress()
                    if err != nil || piece.count == left { c.cancel() } else { io.async { sendFile(Data(), left: left - piece.count) } }
                })
            }
            return sendFile(head("Content-Length: \(file.count)", packed: false), left: file.count)
        }
        let small = packed ? Packing.pack(r.body) : nil, body = small ?? r.body
        func sendBody(_ head: Data, left: Int) {
            let most = min(left, Self.piece)
            let piece = Data(body.suffix(left).prefix(most))
            c.send(content: head + piece, completion: .contentProcessed { err in
                watchdog.progress()
                if err != nil || piece.count == left { c.cancel() } else { sendBody(Data(), left: left - piece.count) }
            })
        }
        sendBody(head("Content-Length: \(body.count)", packed: small != nil), left: body.count)
    }

    private static let piece = 256 * 1024

    /// Sends a file packed. How long that gets isn't known before, so it goes in chunks that each
    /// say their own length. Without the empty one at the end, the other device knows that some
    /// of it is missing.
    private func sendPacked(_ file: (handle: FileHandle, count: Int), _ turn: Turn, after head: Data, on c: NWConnection, _ watchdog: Watchdog) {
        let packer = FilePacker()
        var choice = Choice()
        func next(_ head: Data, left: Int) {
            // Aside: packing takes a while, and other devices want their answers meanwhile.
            packing.async {
                // Until the last piece is sent, or the connection is gone.
                defer { withExtendedLifetime(turn) {} }
                let start = DispatchTime.now(), before = left
                var out = head, left = left
                do {
                    // What packs well fills no packet for a while.
                    while left > 0, out.count < 64 * 1024 {
                        try autoreleasepool {
                            let piece = try file.handle.read(upToCount: min(left, Self.piece)) ?? Data()
                            guard !piece.isEmpty else { throw Packing.Damaged() }
                            left -= piece.count
                            var small = Data()
                            try packer.feed(piece, last: left == 0) { small.append(contentsOf: $0) }
                            // An empty chunk would be the end.
                            if !small.isEmpty { out += Data("\(String(small.count, radix: 16))\r\n".utf8) + small + Data("\r\n".utf8) }
                        }
                    }
                } catch { return c.cancel() }
                if left == 0 { out += Data("0\r\n\r\n".utf8) }
                let ready = DispatchTime.now(), size = out.count
                c.send(content: out, completion: .contentProcessed { err in
                    watchdog.progress()
                    choice.after(read: before - left, sent: size, busy: start.distance(to: ready).seconds, waited: ready.distance(to: .now()).seconds)
                    packer.stores = choice.stores
                    if err != nil || left == 0 { c.cancel() } else { next(Data(), left: left) }
                })
            }
        }
        next(head, left: file.count)
    }
}

/// One of a few turns, given back once nobody has it any more.
private final class Turn: Sendable {
    private let turns: DispatchSemaphore

    /// Nil if they are all taken.
    init?(_ turns: DispatchSemaphore) {
        guard turns.wait(timeout: .now()) == .success else { return nil }
        self.turns = turns
    }

    deinit { turns.signal() }
}

private extension DispatchTimeInterval {
    var seconds: Double { if case .nanoseconds(let n) = self { Double(n) / 1e9 } else { 0 } }
}

enum Log {
    private static let f: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss.SSS"
        return f
    }()

    static func info(_ s: String) {
        FileHandle.standardError.write(Data("\(f.string(from: Date())) \(s)\n".utf8))
    }
}
