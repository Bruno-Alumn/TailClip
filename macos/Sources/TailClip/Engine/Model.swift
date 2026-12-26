import CryptoKit
import Foundation

/// TailClip peer protocol v1 types (docs/design/protocol.md).
let peerPort: UInt16 = 8788
/// The longest text a device sends, in UTF-8 bytes. Longer text stays where it was copied.
let maxText = 8_000_000
/// The longest text that takes its formatting along, and the most HTML that may say. Apps make
/// the HTML when it is asked for, which holds up a spreadsheet with a hundred thousand cells.
let maxRichText = 200_000, maxHTML = 500_000
let platformName = "macos"
let appVersion = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "dev"

struct Clip: Codable, Equatable, Identifiable {
    var id: String
    var origin: String
    var originName: String
    var stamp: UInt64
    var kind: String
    var text: String?
    var name: String?
    var mime: String?
    var size: UInt64
    var sha256: String
    var createdAt: String
    /// Set if the file is a bundle: how many files and folders were copied together.
    var items: UInt32? = nil
    /// The text with its formatting, if it has any.
    var html: String? = nil
    /// Set if the clip was given to one device only: that device's ID. It is never passed on.
    var to: String? = nil

    enum CodingKeys: String, CodingKey {
        case id, origin, stamp, kind, text, name, mime, size, sha256, items, html, to
        case originName = "origin_name"
        case createdAt = "created_at"
    }

    /// Newer means a later stamp; ties go to the higher origin ID.
    func isNewer(than other: Clip?) -> Bool {
        guard let o = other else { return true }
        return place.isAfter(o.place)
    }

    /// Where a clip stands among all others, as it goes in `X-TailClip-Have`.
    struct Place {
        var stamp: UInt64
        var origin: String

        func isAfter(_ o: Place) -> Bool { stamp != o.stamp ? stamp > o.stamp : origin > o.origin }

        /// `<stamp>-<origin>`. Nil if the origin can't go in a header, or would make it so long that
        /// others turn the request down: it comes from another device.
        var header: String? { origin.utf8.count <= 200 && Self.isPlain(origin) ? "\(stamp)-\(origin)" : nil }

        fileprivate static func isPlain(_ s: String) -> Bool { s.utf8.allSatisfy { (0x20...0x7E).contains($0) } }
    }

    var place: Place { Place(stamp: stamp, origin: origin) }

    /// The clip for a device that has one at `theirs`: without what it wouldn't take anyway, if
    /// this one isn't newer.
    func forOne(at theirs: Place) -> Clip {
        guard !place.isAfter(theirs) else { return self }
        var c = self
        (c.text, c.html) = (nil, nil)
        return c
    }

    /// A text that came without its text says only which clip another device has.
    var isWhole: Bool { !isText || text != nil }

    var isText: Bool { kind == "text" }
    var isImage: Bool { kind == "image" }
    /// Goes on the clipboard as a picture; other image types go as a file.
    var isPNG: Bool { isImage && (mime == "image/png" || name?.lowercased().hasSuffix(".png") == true) }
    /// An image or file's name to show. A bundle is called what was copied, not the ZIP file it
    /// travels as.
    var title: String? { items != nil && name?.hasSuffix(".zip") == true ? name.map { String($0.dropLast(4)) } : name }
    var created: Date { ISO8601DateFormatter.lenient(createdAt) ?? Date() }
}

extension Clip.Place {
    init?(header: String) {
        // The first dash: an ID may have more of them.
        let parts = header.split(separator: "-", maxSplits: 1, omittingEmptySubsequences: false)
        guard parts.count == 2, !parts[1].isEmpty, Self.isPlain(String(parts[1])), let stamp = UInt64(parts[0]) else { return nil }
        self.init(stamp: stamp, origin: String(parts[1]))
    }
}

struct PeerInfo: Codable, Equatable, Hashable {
    var id: String
    var name: String
    var platform: String
    var addr: String = ""
    var version: String = ""

    init(id: String, name: String, platform: String, addr: String = "", version: String = "") {
        self.id = id; self.name = name; self.platform = platform; self.addr = addr; self.version = version
    }

    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        platform = try c.decodeIfPresent(String.self, forKey: .platform) ?? ""
        addr = try c.decodeIfPresent(String.self, forKey: .addr) ?? ""
        version = try c.decodeIfPresent(String.self, forKey: .version) ?? ""
    }
}

struct Hello: Codable {
    var me: PeerInfo
    var clock: UInt64
    var newest: Clip?
    var peers: [PeerInfo]
}

struct PushReply: Codable {
    var accepted: Bool
    var newest: Clip?
}

/// The secret every device in a TailClip group shares.
struct GroupKey: Equatable {
    let bytes: Data

    static func generate() -> GroupKey {
        GroupKey(bytes: SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) })
    }

    init(bytes: Data) { self.bytes = bytes }

    init?(base64url s: String) {
        var b = s.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        while b.count % 4 != 0 { b += "=" }
        guard let d = Data(base64Encoded: b), d.count == 32 else { return nil }
        bytes = d
    }

    var base64url: String {
        bytes.base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    /// What goes in `X-TailClip-Key`; derived, so the key itself never travels.
    var requestToken: String {
        let mac = HMAC<SHA256>.authenticationCode(for: Data("tailclip-p2p-v1 request".utf8), using: SymmetricKey(data: bytes))
        return Data(mac).hex
    }
}

struct Invite: Equatable {
    var key: GroupKey
    var peer: String?

    /// `tailclip://join?k=<key>&p=<ip:port>`
    init?(_ raw: String) {
        // A mail or a chat may have broken it into lines.
        let s = raw.filter { !$0.isWhitespace }
        guard s.hasPrefix("tailclip://join?"), let comps = URLComponents(string: s) else { return nil }
        var k: GroupKey?
        for item in comps.queryItems ?? [] {
            if item.name == "k", let v = item.value { k = GroupKey(base64url: v) }
            if item.name == "p", let v = item.value, !v.isEmpty { peer = v }
        }
        guard let key = k else { return nil }
        self.key = key
    }

    init(key: GroupKey, peer: String?) { self.key = key; self.peer = peer }

    var link: String { "tailclip://join?k=\(key.base64url)&p=\(peer ?? "")" }
}

/// For a device, or a clip.
func newID() -> String { UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased() }

/// Hybrid logical clock: now in milliseconds, but never behind the last stamp seen.
func tick(_ last: UInt64) -> UInt64 {
    let now = UInt64(Date().timeIntervalSince1970 * 1000)
    return max(now, last == .max ? last : last + 1)
}

/// The largest file a device sends.
let maxFile: UInt64 = 2_000_000_000
/// The largest that is fetched without being asked for.
let maxUnasked: UInt64 = 150_000_000

extension Clip {
    /// A file that is only fetched when someone asks for it.
    var isLarge: Bool { !isText && size > maxUnasked }
}

/// Whether this is a SHA-256 as clips carry it, and so safe to use as a file name.
func isSha256(_ s: String) -> Bool {
    s.utf8.count == 64 && s.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
}

extension Data {
    var hex: String { map { String(format: "%02x", $0) }.joined() }
    var sha256Hex: String { Data(SHA256.hash(data: self)).hex }

    var base64urlNoPad: String {
        base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    init?(base64urlNoPad s: String) {
        var b = s.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        while b.count % 4 != 0 { b += "=" }
        self.init(base64Encoded: b)
    }
}

extension ISO8601DateFormatter {
    // Making one takes longer than all else there is to do for a short clip.
    private static let exact = with([.withInternetDateTime, .withFractionalSeconds]), plain = with([.withInternetDateTime])

    private static func with(_ options: Options) -> ISO8601DateFormatter {
        let f = ISO8601DateFormatter()
        f.formatOptions = options
        return f
    }

    static func lenient(_ s: String) -> Date? { exact.date(from: s) ?? plain.date(from: s) }
    static func now() -> String { exact.string(from: Date()) }
}

let jsonEncoder: JSONEncoder = {
    let e = JSONEncoder()
    e.outputFormatting = [.sortedKeys]
    return e
}()
