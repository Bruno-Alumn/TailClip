import CFNetwork
import Foundation

/// Connections made while something that was copied is still being read, so that the clip needn't
/// wait for them (docs/design/protocol.md, "Connecting early"). At most one for each address.
final class Early {
    /// Phones hang up on a connection that says nothing for 5 s.
    private static let hold: Duration = .seconds(4)
    /// How long a connection takes at most if nothing gets lost, even through a relay far away.
    static let usual: TimeInterval = 0.3

    private let lock = NSLock()
    private var all: [String: (id: UUID, begun: Date, made: Task<Connection?, Never>, isUp: Bool)] = [:]

    /// Has `connect` make a connection to `addr`, unless there is one or one is being made. It is
    /// closed if nobody takes it in time.
    func open(_ addr: String, connect: @escaping @Sendable (String) async -> Connection? = { try? await Connection(to: $0) }) {
        let id = UUID()
        lock.withLock {
            guard all[addr] == nil else { return }
            all[addr] = (id, Date(), Task {
                let made = await connect(addr), wait = made == nil ? .zero : Self.hold
                lock.withLock { if all[addr]?.id == id { all[addr]?.isUp = true } }
                Task { [weak self] in
                    try? await Task.sleep(for: wait)
                    self?.close(addr, id)
                }
                return made
            }, false)
        }
    }

    /// The connection to `addr`, for one request. One that is still being made has a head start, but
    /// its first packets may have been lost, and are only repeated after a second or two: so if it takes
    /// longer than usual, another try is made with `connect`, and the first that is there is it.
    func take(_ addr: String, connect: @escaping @Sendable (String) async -> Connection? = { try? await Connection(to: $0) }) async -> Connection? {
        guard let first = lock.withLock({ all.removeValue(forKey: addr) }) else { return nil }
        if first.isUp { return await first.made.value }
        let (tries, one) = AsyncStream.makeStream(of: Connection?.self)
        let second = Task { () -> Connection? in
            guard (try? await Task.sleep(for: .seconds(max(0, Self.usual + first.begun.timeIntervalSinceNow)))) != nil else { return nil }
            return await connect(addr)
        }
        for t in [first.made, second] { Task { one.yield(await t.value) } }
        var failed = 0
        for await made in tries {
            // Not if it hasn't begun yet.
            second.cancel()
            if made != nil { return made }
            failed += 1
            if failed == 2 { break }
        }
        return nil
    }

    private func close(_ addr: String, _ id: UUID) { lock.withLock { if all[addr]?.id == id { all[addr] = nil } } }

    func closeAll() { lock.withLock { all = [:] } }
}

/// One of them, or one for a clip with its file, closed when nobody has it any more. URLSession can't
/// send on a connection that is there already, and has no time limit for all of a request that
/// moves, so this speaks the little HTTP that a clip takes. A plain socket, because
/// Network.framework may go through a proxy, which must not get a clip.
final class Connection: Sendable {
    private static let queue = DispatchQueue(label: "tailclip.early", qos: .userInitiated, attributes: .concurrent)
    private static let maxHead = 64 * 1024
    private let socket: Int32

    private init(_ socket: Int32) { self.socket = socket }
    deinit { close(socket) }

    /// Fails with `.cannotConnectToHost` if it can't be made within `limit` seconds or would leave
    /// Tailscale, and with `.badURL` if `addr` isn't an IPv4 address and a port.
    convenience init(to addr: String, limit: TimeInterval = 3) async throws {
        let made: Result<Int32, URLError> = await Self.aside {
            let parts = addr.split(separator: ":")
            var to = sockaddr_in()
            to.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            to.sin_family = sa_family_t(AF_INET)
            guard parts.count == 2, let port = UInt16(parts[1]), inet_pton(AF_INET, String(parts[0]), &to.sin_addr) == 1 else { return .failure(URLError(.badURL)) }
            guard Tailnet.staysInside(addr) else { return .failure(URLError(.cannotConnectToHost)) }
            to.sin_port = port.bigEndian
            let s = Darwin.socket(AF_INET, SOCK_STREAM, 0)
            guard s >= 0 else { return .failure(URLError(.cannotConnectToHost)) }
            // A device that hangs up must not end the app, and the end of a clip must not wait
            // until its start is confirmed.
            var on: Int32 = 1, failed: Int32 = 0, size = socklen_t(MemoryLayout<Int32>.size)
            setsockopt(s, SOL_SOCKET, SO_NOSIGPIPE, &on, size)
            setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &on, size)
            _ = fcntl(s, F_SETFL, O_NONBLOCK)
            let begun = withUnsafePointer(to: &to) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(s, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) }
            } == 0 || errno == EINPROGRESS || errno == EINTR  // It goes on after a signal, too.
            guard begun, Self.wait(s, for: POLLOUT, until: Date() + limit), getsockopt(s, SOL_SOCKET, SO_ERROR, &failed, &size) == 0, failed == 0 else {
                Darwin.close(s)
                return .failure(URLError(.cannotConnectToHost))
            }
            return .success(s)
        }
        try self.init(made.get())
    }

    /// The answer to a request. Fails if there was none, or not a plain and whole one: the request
    /// is then to be made again in the usual way. `r`'s time limit is for each step of sending it, and
    /// for the answer, which gets longer if there is a lot of it. `all` seconds are for everything.
    func send(_ r: URLRequest, within all: TimeInterval = .infinity) async throws -> (Data, URLResponse) {
        guard let url = r.url, let host = url.host, let port = url.port else { throw URLError(.badURL) }
        let body = r.httpBody ?? Data(), limit = r.timeoutInterval, last = all.isFinite ? Date() + all : .distantFuture
        let headers = (r.allHTTPHeaderFields ?? [:]).map { "\($0): \($1)\r\n" }.joined()
        let request = Data("\(r.httpMethod ?? "GET") \(url.path) HTTP/1.1\r\nHost: \(host):\(port)\r\nConnection: close\r\nContent-Length: \(body.count)\r\n\(headers)\r\n".utf8) + body
        return try await Self.aside { [self] in
            Result {
                try write(request, limit, last)
                return try answer(limit, last, from: url)
            }
        }.get()
    }

    private func write(_ all: Data, _ limit: TimeInterval, _ last: Date) throws {
        try all.withUnsafeBytes { all in
            var done = 0
            while done < all.count {
                guard Self.wait(socket, for: POLLOUT, until: min(Date() + limit, last)) else { throw tooLate() }
                let n = Darwin.send(socket, all.baseAddress! + done, all.count - done, 0)
                if n > 0 { done += n } else if errno != EAGAIN, errno != EINTR { throw URLError(.networkConnectionLost) }
            }
        }
    }

    private func answer(_ limit: TimeInterval, _ last: Date, from url: URL) throws -> (Data, URLResponse) {
        let end = Date() + limit
        var all = Data(), piece = Data(count: 64 * 1024), response: HTTPURLResponse?, start = 0, length = 0
        while true {
            guard Self.wait(socket, for: POLLIN, until: min(end + Double(all.count) / 100_000, last)) else { throw tooLate() }
            let n = piece.withUnsafeMutableBytes { recv(socket, $0.baseAddress, $0.count, 0) }
            if n < 0, errno == EAGAIN || errno == EINTR { continue }
            guard n > 0 else { throw URLError(.networkConnectionLost) }
            all += piece.prefix(n)
            if response == nil {
                guard let blank = all.range(of: Data("\r\n\r\n".utf8)) else {
                    if all.count > Self.maxHead { throw URLError(.badServerResponse) }
                    continue
                }
                let head = CFHTTPMessageCreateEmpty(nil, false).takeRetainedValue(), bytes = [UInt8](all[..<blank.upperBound])
                guard CFHTTPMessageAppendBytes(head, bytes, bytes.count), CFHTTPMessageIsHeaderComplete(head),
                      let fields = CFHTTPMessageCopyAllHeaderFields(head)?.takeRetainedValue() as? [String: String],
                      let r = HTTPURLResponse(url: url, statusCode: CFHTTPMessageGetResponseStatusCode(head), httpVersion: nil, headerFields: fields), r.statusCode >= 200,
                      r.value(forHTTPHeaderField: "Transfer-Encoding") == nil,
                      let count = r.value(forHTTPHeaderField: "Content-Length").flatMap({ Int($0) }), (0...HTTPServer.maxAnswer).contains(count) else { throw URLError(.badServerResponse) }
                (response, start, length) = (r, blank.upperBound, count)
            }
            if let response, all.count - start >= length { return (all.subdata(in: start..<start + length), response) }
        }
    }

    /// What isn't sent by now is dropped, or it would be in front of the next try.
    private func tooLate() -> URLError {
        var drop = linger(l_onoff: 1, l_linger: 0)
        setsockopt(socket, SOL_SOCKET, SO_LINGER, &drop, socklen_t(MemoryLayout<linger>.size))
        return URLError(.timedOut)
    }

    private static func wait(_ socket: Int32, for what: Int32, until end: Date) -> Bool {
        var p = pollfd(fd: socket, events: Int16(what), revents: 0)
        while true {
            let n = poll(&p, 1, Int32(max(0, min(end.timeIntervalSinceNow, 86_400)) * 1000))
            // A signal that came in between says nothing about the connection.
            if n >= 0 || errno != EINTR { return n > 0 }
        }
    }

    private static func aside<T: Sendable>(_ work: @escaping @Sendable () -> T) async -> T {
        await withCheckedContinuation { c in queue.async { c.resume(returning: work()) } }
    }
}
