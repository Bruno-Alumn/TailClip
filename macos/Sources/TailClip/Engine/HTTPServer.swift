import Foundation
import Network

/// A deliberately small HTTP/1.1 server for the peer protocol: one request per
/// connection, bodies up to `maxBody`, nothing else.
final class HTTPServer {
    struct Request {
        var method: String
        var path: String
        var headers: [String: String]
        var body: Data
        var remoteIP: String?
    }

    struct Response {
        var status: Int
        var contentType = "application/json"
        var body = Data()

        static func json<T: Encodable>(_ v: T) -> Response { Response(status: 200, body: (try? jsonEncoder.encode(v)) ?? Data("null".utf8)) }
        static let unauthorized = Response(status: 401, body: Data("{}".utf8))
        static let notFound = Response(status: 404, body: Data("{}".utf8))
    }

    private let maxBody = 16 * 1024 * 1024
    private let queue = DispatchQueue(label: "tailclip.http")
    private var listener: NWListener?
    private(set) var boundIP: String?
    var handler: (Request) -> Response = { _ in .notFound }

    /// Listens on `ip:8788` only. Calling again with a new address moves the listener.
    func listen(on ip: String) {
        if boundIP == ip, listener != nil { return }
        stop()
        let params = NWParameters.tcp
        params.allowLocalEndpointReuse = true
        params.requiredLocalEndpoint = .hostPort(host: NWEndpoint.Host(ip), port: NWEndpoint.Port(rawValue: peerPort)!)
        guard let l = try? NWListener(using: params) else { Log.info("can't listen on \(ip)"); return }
        l.newConnectionHandler = { [weak self] c in self?.accept(c) }
        l.stateUpdateHandler = { [weak self] s in
            switch s {
            case .ready: Log.info("listening on \(ip):\(peerPort)")
            case .failed(let e):
                Log.info("listener failed: \(e)")
                self?.queue.asyncAfter(deadline: .now() + 5) { self?.boundIP = nil; self?.listener = nil }
            default: break
            }
        }
        l.start(queue: queue)
        listener = l
        boundIP = ip
    }

    func stop() {
        listener?.cancel()
        listener = nil
        boundIP = nil
    }

    private func accept(_ c: NWConnection) {
        c.start(queue: queue)
        var buf = Data()
        func readMore() {
            c.receive(minimumIncompleteLength: 1, maximumLength: 256 * 1024) { [weak self] data, _, done, err in
                guard let self else { c.cancel(); return }
                if let data { buf.append(data) }
                if let req = self.parse(&buf, remote: c.endpoint) {
                    let resp = self.handler(req)
                    self.send(resp, on: c)
                } else if done || err != nil || buf.count > self.maxBody + 64 * 1024 {
                    c.cancel()
                } else {
                    readMore()
                }
            }
        }
        readMore()
        // Don't let a silent client hold a connection forever.
        queue.asyncAfter(deadline: .now() + 15) { if c.state != .cancelled { c.cancel() } }
    }

    private func parse(_ buf: inout Data, remote: NWEndpoint) -> Request? {
        guard let end = buf.range(of: Data("\r\n\r\n".utf8)) else { return nil }
        guard let head = String(data: buf[..<end.lowerBound], encoding: .isoLatin1) else { return nil }
        var lines = head.components(separatedBy: "\r\n")
        let first = lines.removeFirst().split(separator: " ")
        guard first.count >= 2 else { return nil }
        var headers: [String: String] = [:]
        for l in lines {
            guard let i = l.firstIndex(of: ":") else { continue }
            headers[l[..<i].trimmingCharacters(in: .whitespaces).lowercased()] = l[l.index(after: i)...].trimmingCharacters(in: .whitespaces)
        }
        let len = min(Int(headers["content-length"] ?? "0") ?? 0, maxBody)
        let bodyStart = end.upperBound
        guard buf.count - bodyStart >= len else { return nil }
        var ip: String?
        if case let .hostPort(host, _) = remote {
            switch host {
            case .ipv4(let a): ip = "\(a)"
            case .ipv6(let a): ip = "\(a)".replacingOccurrences(of: "::ffff:", with: "")
            case .name(let n, _): ip = n
            @unknown default: break
            }
        }
        return Request(method: String(first[0]), path: String(first[1]), headers: headers,
                       body: buf.subdata(in: bodyStart..<(bodyStart + len)), remoteIP: ip?.components(separatedBy: "%").first)
    }

    private func send(_ r: Response, on c: NWConnection) {
        let reason = r.status == 200 ? "OK" : (r.status == 401 ? "Unauthorized" : "Not Found")
        var out = Data("HTTP/1.1 \(r.status) \(reason)\r\nContent-Type: \(r.contentType)\r\nContent-Length: \(r.body.count)\r\nConnection: close\r\n\r\n".utf8)
        out.append(r.body)
        c.send(content: out, completion: .contentProcessed { _ in c.cancel() })
    }
}

enum Log {
    static func info(_ s: String) {
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss.SSS"
        FileHandle.standardError.write(Data("\(f.string(from: Date())) \(s)\n".utf8))
    }
}
