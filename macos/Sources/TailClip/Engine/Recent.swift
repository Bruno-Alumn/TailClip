import Foundation

/// The last clips this Mac sent or received, newest first, so an older one can be copied
/// again. They are only kept in memory: they are gone when the app quits.
struct RecentClips {
    static let most = 50
    /// What the text clips may take together, in UTF-8 bytes. The newest clip may be longer.
    static let mostText = 4_000_000

    /// How many texts can be pinned, and how long each can be with its formatting.
    static let mostPinned = 50
    static let mostPinnedText = 100_000

    private var latest: [Clip] = []
    /// Texts that stay in the list until they are taken off. These are on disk.
    private(set) var pinned: [Clip] = []

    /// What a list shows: the newest clip, the pinned ones, then the others.
    var clips: [Clip] {
        let newest = latest.prefix(1)
        let kept = Set(pinned.map(\.sha256))
        return newest + pinned.filter { $0.sha256 != newest.first?.sha256 } + latest.dropFirst().filter { !kept.contains($0.sha256) }
    }

    /// Whether this very clip was here before, not only its contents.
    func had(_ id: String) -> Bool { latest.contains { $0.id == id } }

    init(pinned: [Clip] = []) { self.pinned = pinned }

    func isPinned(_ sha: String) -> Bool { pinned.contains { $0.sha256 == sha } }

    /// Whether it is a text that isn't too long to be kept on disk and read each time the app starts.
    static func canPin(_ c: Clip) -> Bool { c.isText && (c.text?.utf8.count ?? 0) + (c.html?.utf8.count ?? 0) <= mostPinnedText }

    /// Keeps a text above the others and after a restart, on this Mac only. Or lets it go: then it
    /// is a recent clip like any other.
    mutating func pin(_ sha: String, _ on: Bool) {
        guard isPinned(sha) != on, let c = clips.first(where: { $0.sha256 == sha }) else { return }
        if on {
            if Self.canPin(c), pinned.count < Self.mostPinned { pinned.append(c) }
        } else {
            pinned.removeAll { $0.sha256 == sha }
            if !latest.contains(where: { $0.sha256 == sha }) { latest.insert(c, at: min(1, latest.count)) }
        }
    }

    /// Puts a clip on top. The same contents again only move up.
    mutating func add(_ clip: Clip) {
        latest.removeAll { $0.sha256 == clip.sha256 }
        latest.insert(clip, at: 0)
        var kept: [Clip] = []
        var textBytes = 0
        for c in latest.prefix(Self.most) {
            // Counted here: the size a clip states comes from another device.
            textBytes += (c.text?.utf8.count ?? 0) + (c.html?.utf8.count ?? 0)
            if kept.isEmpty || c.text == nil || textBytes <= Self.mostText { kept.append(c) }
        }
        latest = kept
    }

    /// Forgets all but the newest clip and what is pinned.
    mutating func clear() { latest = Array(latest.prefix(1)) }
}

extension Clip {
    /// Whether every one of these words is in the text or the file's name, whatever its case.
    /// Only looks at the start of a long text.
    func has(_ words: String) -> Bool {
        var inside = isText ? Self.start(of: text ?? "", 10_000) : title ?? ""
        lazy var lowered = inside.lowercased()
        return words.lowercased().split(whereSeparator: \.isWhitespace).allSatisfy { word in
            word.utf8.allSatisfy { $0 < 0x80 } ? Self.contains(&inside, Array(word.utf8)) : lowered.contains(word)
        }
    }

    /// Whether a word in lowercase ASCII is in a text. Goes by the bytes: this runs over every
    /// clip at each key that is pressed, and Swift's own way takes many times as long.
    private static func contains(_ s: inout String, _ word: [UInt8]) -> Bool {
        s.withUTF8 { b in
            func lower(_ i: Int) -> UInt8 { (0x41...0x5A).contains(b[i]) ? b[i] | 0x20 : b[i] }
            guard b.count >= word.count else { return false }
            return (0...b.count - word.count).contains { at in word.indices.allSatisfy { lower(at + $0) == word[$0] } }
        }
    }

    /// The clip in one line, for a list. Looks only at the start: a text can be megabytes long,
    /// and a single character of it too, so this counts Unicode scalars.
    var line: String {
        guard isText else { return title.map { Self.start(of: $0, 200) }.flatMap { $0.isEmpty ? nil : $0 } ?? "File" }
        let words = Self.start(of: text ?? "", 2000).split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return words.isEmpty ? "Blank text" : Self.start(of: words, 200)
    }

    /// The web address this clip consists of, if it's that and nothing else, for a button that
    /// opens it. Only http and https: the text may come from anywhere, and other kinds start apps.
    var link: URL? {
        guard isText, let text, text.utf8.count <= 8192 else { return nil }
        let s = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard s.range(of: #"^https?://[\p{L}\p{N}\[][^\s\p{Cc}"<>\\`]*$"#, options: [.regularExpression, .caseInsensitive]) != nil else { return nil }
        return URL(string: s)
    }

    static func start(of s: String, _ count: Int) -> String {
        let all = s.unicodeScalars
        return String(all[..<(all.index(all.startIndex, offsetBy: count, limitedBy: all.endIndex) ?? all.endIndex)])
    }
}
