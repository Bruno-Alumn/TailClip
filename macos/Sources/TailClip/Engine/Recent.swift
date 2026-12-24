import Foundation

/// The last clips this Mac sent or received, newest first, so an older one can be copied
/// again. They are only kept in memory: they are gone when the app quits.
struct RecentClips {
    static let most = 10
    /// What the text clips may take together, in UTF-8 bytes. The newest clip may be longer.
    static let mostText = 4_000_000

    private(set) var clips: [Clip] = []

    /// Puts a clip on top. The same contents again only move up.
    mutating func add(_ clip: Clip) {
        clips.removeAll { $0.sha256 == clip.sha256 }
        clips.insert(clip, at: 0)
        var kept: [Clip] = []
        var textBytes = 0
        for c in clips.prefix(Self.most) {
            // Counted here: the size a clip states comes from another device.
            textBytes += c.text?.utf8.count ?? 0
            if kept.isEmpty || c.text == nil || textBytes <= Self.mostText { kept.append(c) }
        }
        clips = kept
    }

    /// Forgets all but the newest clip.
    mutating func clear() { clips = Array(clips.prefix(1)) }
}

extension Clip {
    /// The clip in one line, for a list. Looks only at the start: a text can be megabytes long,
    /// and a single character of it too, so this counts Unicode scalars.
    var line: String {
        guard isText else { return name.map { Self.start(of: $0, 200) }.flatMap { $0.isEmpty ? nil : $0 } ?? "File" }
        let words = Self.start(of: text ?? "", 2000).split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return words.isEmpty ? "Blank text" : Self.start(of: words, 200)
    }

    static func start(of s: String, _ count: Int) -> String { String(String.UnicodeScalarView(s.unicodeScalars.prefix(count))) }
}
