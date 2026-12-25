import Foundation

/// The last clips this Mac sent or received, newest first, so an older one can be copied
/// again. They are only kept in memory: they are gone when the app quits.
struct RecentClips {
    static let most = 50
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
            textBytes += (c.text?.utf8.count ?? 0) + (c.html?.utf8.count ?? 0)
            if kept.isEmpty || c.text == nil || textBytes <= Self.mostText { kept.append(c) }
        }
        clips = kept
    }

    /// Forgets all but the newest clip.
    mutating func clear() { clips = Array(clips.prefix(1)) }
}

extension Clip {
    /// Whether every one of these words is in the text or the file's name, whatever its case.
    /// Only looks at the start of a long text.
    func has(_ words: String) -> Bool {
        let inside = (isText ? Self.start(of: text ?? "", 10_000) : title ?? "").lowercased()
        return words.lowercased().split(whereSeparator: \.isWhitespace).allSatisfy { inside.contains($0) }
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

    static func start(of s: String, _ count: Int) -> String { String(String.UnicodeScalarView(s.unicodeScalars.prefix(count))) }
}
