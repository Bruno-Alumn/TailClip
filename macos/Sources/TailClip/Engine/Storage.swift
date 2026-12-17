import Darwin
import Foundation
import Security

/// Where TailClip keeps things: the group key in the Keychain, everything else in
/// Application Support, received files in ~/Downloads/TailClip.
enum Storage {
    static let service = "io.github.brunoalumn.tailclip"

    static var supportDir: URL {
        let d = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("TailClip", isDirectory: true)
        try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return d
    }

    static var blobDir: URL {
        let d = supportDir.appendingPathComponent("blobs", isDirectory: true)
        try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        return d
    }

    static var downloadsDir: URL {
        let d = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask)[0].appendingPathComponent("TailClip", isDirectory: true)
        try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        return d
    }

    // MARK: group key (Keychain)

    static func loadKey() -> GroupKey? {
        let q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
            kSecAttrAccount as String: "group-key", kSecReturnData as String: true,
        ]
        var out: AnyObject?
        guard SecItemCopyMatching(q as CFDictionary, &out) == errSecSuccess, let d = out as? Data else { return nil }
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
    }

    static var stateFile: URL { supportDir.appendingPathComponent("state.json") }

    static func loadState() -> Saved? {
        guard let d = try? Data(contentsOf: stateFile) else { return nil }
        return try? JSONDecoder().decode(Saved.self, from: d)
    }

    static func saveState(_ s: Saved) {
        guard let d = try? jsonEncoder.encode(s) else { return }
        try? d.write(to: stateFile, options: [.atomic])
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: stateFile.path)
    }

    /// A path in ~/Downloads/TailClip that doesn't overwrite a different file of the same
    /// name ("a.pdf", "a (2).pdf", ...). A file with the same bytes is reused.
    static func uniqueDownload(name: String, sha: String) -> (URL, exists: Bool) {
        let base = (name as NSString).deletingPathExtension
        let ext = (name as NSString).pathExtension
        for n in 1..<1000 {
            let file = n == 1 ? name : (ext.isEmpty ? "\(base) (\(n))" : "\(base) (\(n)).\(ext)")
            let url = downloadsDir.appendingPathComponent(file)
            guard FileManager.default.fileExists(atPath: url.path) else { return (url, false) }
            if let d = try? Data(contentsOf: url, options: .mappedIfSafe), d.sha256Hex == sha { return (url, true) }
        }
        return (downloadsDir.appendingPathComponent("\(UUID().uuidString)-\(name)"), false)
    }
}

/// What Tailscale says about this tailnet. TailClip only talks on Tailscale addresses.
enum Tailnet {
    struct Status {
        var selfIP: String?
        var selfName: String?
        /// Online devices of the same Tailscale user: (IPv4, host name).
        var online: [(String, String)]
    }

    /// The Tailscale CLI, wherever it's installed. A Finder-launched app has a minimal PATH.
    static let cli: String? = {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let candidates = [
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale", "\(home)/.local/bin/tailscale", "/usr/bin/tailscale",
        ]
        return candidates.first { FileManager.default.isExecutableFile(atPath: $0) }
    }()

    static func status() -> Status? {
        guard let cli else { return nil }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: cli)
        p.arguments = ["status", "--json"]
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = FileHandle.nullDevice
        do { try p.run() } catch { return nil }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        guard p.terminationStatus == 0,
              let v = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let me = v["Self"] as? [String: Any] else { return nil }
        func v4(_ n: [String: Any]) -> String? { (n["TailscaleIPs"] as? [String])?.first { $0.contains(".") } }
        let user = me["UserID"] as? Int
        var online: [(String, String)] = []
        for case let peer as [String: Any] in (v["Peer"] as? [String: Any] ?? [:]).values {
            guard peer["Online"] as? Bool == true, user != nil, peer["UserID"] as? Int == user, let ip = v4(peer) else { continue }
            online.append((ip, peer["HostName"] as? String ?? ""))
        }
        return Status(selfIP: v4(me), selfName: me["HostName"] as? String, online: online)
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
