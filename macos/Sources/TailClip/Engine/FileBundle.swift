import Foundation
import zlib

/// Several files, or a folder, as one clip: a ZIP file that every device can open, packed so
/// simply that each app reads and writes it without help (docs/design/protocol.md, "Several
/// files and folders"). The same as `core/src/bundle.rs`: the same files give the same bytes.
enum FileBundle {
    /// The most a bundle takes up, in bytes, as for a single file.
    static let maxBytes = maxUnasked
    /// The most files and folders in it.
    static let maxEntries = 2_000
    /// Files that systems leave in folders for themselves.
    private static let clutter: Set = [".DS_Store", "Thumbs.db", "desktop.ini"]

    struct Packed {
        var file: URL
        var contents: Node.Contents
        /// "Photos.zip", or "a.pdf and 2 more.zip".
        var name: String
        /// How many files and folders were copied, not counting what is in the folders.
        var items: UInt32
        /// How many files and folders were left out because they can't be read.
        var unreadable = 0
    }

    /// One file or folder of a bundle, by its path from the top, with "/" between folders.
    struct Entry: Equatable {
        var name: String
        var folder: Bool
        var size: UInt64
    }

    struct Stored {
        var entry: Entry
        var at: UInt64
        var crc: UInt32
    }

    private struct TooMuch: Error {}
    private struct Damaged: Error {}

    // MARK: packing

    /// Packs files and folders into `dir`, under the SHA-256 of the result. Nil if there is
    /// nothing to pack or too much of it.
    static func pack(_ urls: [URL], into dir: URL) -> Packed? {
        guard var made = packAside(urls, in: dir) else { return nil }
        let part = made.file
        defer { try? FileManager.default.removeItem(at: part) }
        made.file = dir.appendingPathComponent(made.contents.sha)
        return Darwin.rename(part.path, made.file.path) == 0 ? made : nil
    }

    /// The same, but the result stays under a name that nobody looks for. Whoever calls this moves it
    /// to its place or deletes it.
    static func packAside(_ urls: [URL], in dir: URL) -> Packed? {
        guard let all = try? collect(urls), !all.names.isEmpty else { return nil }
        let names = all.names, part = dir.appendingPathComponent("\(UUID().uuidString).part")
        guard (try? write(all.entries, to: part)) != nil, let contents = Node.Contents(part) else {
            try? FileManager.default.removeItem(at: part)
            return nil
        }
        let title = names.count == 1 ? names[0] : "\(names[0]) and \(names.count - 1) more"
        return Packed(file: part, contents: contents, name: title + ".zip", items: UInt32(names.count), unreadable: all.unreadable)
    }

    /// The SHA-256 of what `pack` would make of these. None of it stays in `dir`.
    static func sha(of urls: [URL], in dir: URL) -> String? {
        packAside(urls, in: dir).map { made in
            try? FileManager.default.removeItem(at: made.file)
            return made.contents.sha
        }
    }

    /// Whether `pack` turns these down because they are too large together, or too many.
    static func isTooMuch(_ urls: [URL]) -> Bool {
        do { _ = try collect(urls) } catch { return true }
        return false
    }

    private struct Collected {
        /// The names at the top.
        var names: [String] = []
        /// Everything to pack, with where it is on this Mac.
        var entries: [(Entry, URL)] = []
        /// What the ZIP file takes up.
        var bytes: UInt64 = 22
        var unreadable = 0
    }

    private static func collect(_ urls: [URL]) throws -> Collected {
        var all = Collected(), taken: Set<String> = []
        for url in urls {
            // What a link at the top points to was copied, but links inside folders are left out.
            let file = url.resolvingSymlinksInPath()
            // An app without its links and permissions wouldn't start.
            guard let kind = kind(of: file), !(kind.folder && file.pathExtension == "app"), canRead(file, &all) else { continue }
            // Two files of one name, from different folders.
            let name = freeName(url.lastPathComponent.precomposedStringWithCanonicalMapping, folder: kind.folder, &taken)
            try add(name, file, kind, to: &all)
            all.names.append(name)
        }
        return all
    }

    /// One file that belongs to someone else, or that macOS protects, must not keep back all the others.
    private static func canRead(_ url: URL, _ all: inout Collected) -> Bool {
        let f = open(url.path, O_RDONLY | O_NONBLOCK)
        if f >= 0 { close(f) } else { all.unreadable += 1 }
        return f >= 0
    }

    /// The name, or the next of "a (2).pdf", "a (3).pdf" that isn't taken, whatever its case.
    private static func freeName(_ name: String, folder: Bool, _ taken: inout Set<String>) -> String {
        var n = 1
        while !taken.insert(numbered(name, n, folder: folder).lowercased()).inserted { n += 1 }
        return numbered(name, n, folder: folder)
    }

    /// Nil for what is neither a file nor a folder: a link, for one.
    private static func kind(of url: URL) -> (folder: Bool, size: UInt64)? {
        // Asked of the system itself: FileManager looks up a lot more, for each of 2,000 files.
        var s = stat()
        guard lstat(url.path, &s) == 0 else { return nil }
        switch s.st_mode & S_IFMT {
        case S_IFDIR: return (true, 0)
        case S_IFREG: return (false, UInt64(s.st_size))
        default: return nil
        }
    }

    private static func add(_ name: String, _ url: URL, _ kind: (folder: Bool, size: UInt64), to all: inout Collected) throws {
        // With its two headers, which carry its name.
        all.bytes += kind.size + 76 + 2 * UInt64(name.utf8.count + (kind.folder ? 1 : 0))
        guard all.bytes <= maxBytes, all.entries.count < maxEntries, name.utf8.count <= 4_000 else { throw TooMuch() }
        all.entries.append((Entry(name: name, folder: kind.folder, size: kind.size), url))
        guard kind.folder else { return }
        // In a fixed order, whatever the file system's is.
        let inside = ((try? FileManager.default.contentsOfDirectory(atPath: url.path)) ?? []).filter { !clutter.contains($0) }
            .map { (own: $0, name: $0.precomposedStringWithCanonicalMapping) }.sorted { $0.name.utf8.lexicographicallyPrecedes($1.name.utf8) }
        var taken: Set<String> = []
        for (own, called) in inside {
            let child = url.appendingPathComponent(own)
            guard let kind = self.kind(of: child), canRead(child, &all) else { continue }
            // Some disks can have an "a" next to an "A".
            try add("\(name)/\(freeName(called, folder: kind.folder, &taken))", child, kind, to: &all)
        }
    }

    /// "a.pdf", then "a (2).pdf", "a (3).pdf".
    static func numbered(_ name: String, _ n: Int, folder: Bool) -> String {
        guard n > 1 else { return name }
        guard !folder, let dot = name.lastIndex(of: "."), dot > name.startIndex else { return "\(name) (\(n))" }
        return "\(name[..<dot]) (\(n))\(name[dot...])"
    }

    private static func write(_ entries: [(Entry, URL)], to file: URL) throws {
        guard FileManager.default.createFile(atPath: file.path, contents: nil) else { throw CocoaError(.fileWriteUnknown) }
        let out = try FileHandle(forWritingTo: file)
        defer { try? out.close() }
        var at: UInt64 = 0, list = Data()
        for (e, url) in entries {
            let name = Data((e.folder ? e.name + "/" : e.name).utf8)
            func head(_ crc: UInt32, _ size: UInt32) -> Data {
                // Version 2.0, names in UTF-8, not compressed, and a date that is always the same.
                var h = Data()
                for v in [20, 0x0800, 0, 0, 0x0021] as [UInt16] { h.append(v) }
                for v in [crc, size, size] { h.append(v) }
                h.append(UInt16(name.count))
                h.append(0 as UInt16)
                return h
            }
            let around = at + UInt64(list.count) + 76 + 2 * UInt64(name.count) + 22
            guard around <= maxBytes else { throw TooMuch() }
            try out.write(contentsOf: Data("PK\u{3}\u{4}".utf8) + head(0, 0) + name)
            var crc: UInt32 = 0, size: UInt64 = 0
            if !e.folder {
                try pieces(of: url) { piece in
                    size += UInt64(piece.count)
                    guard size <= maxBytes - around else { throw TooMuch() } // It grew while it was packed.
                    crc = checksum(piece, from: crc)
                    try out.write(contentsOf: piece)
                }
                try out.seek(toOffset: at + 4)
                try out.write(contentsOf: head(crc, UInt32(size)))
                try out.seekToEnd()
            }
            list += Data("PK\u{1}\u{2}".utf8)
            list.append(0x0314 as UInt16) // Made on a Unix system, for the modes below.
            list += head(crc, UInt32(size)) + Data(count: 6)
            list.append((e.folder ? 0o40755 << 16 | 0x10 : 0o100644 << 16) as UInt32)
            list.append(UInt32(at))
            list += name
            at += 30 + UInt64(name.count) + size
        }
        var end = list + Data("PK\u{5}\u{6}\0\0\0\0".utf8)
        for _ in 0..<2 { end.append(UInt16(entries.count)) }
        end.append(UInt32(list.count))
        end.append(UInt32(at))
        end.append(0 as UInt16)
        try out.write(contentsOf: end)
    }

    private static func pieces(of url: URL, _ use: (Data) throws -> Void) throws {
        let from = try FileHandle(forReadingFrom: url)
        defer { try? from.close() }
        while try autoreleasepool(invoking: {
            guard let piece = try from.read(upToCount: 1 << 20), !piece.isEmpty else { return false }
            try use(piece)
            return true
        }) {}
    }

    private static func checksum(_ d: Data, from crc: UInt32 = 0) -> UInt32 {
        d.withUnsafeBytes { UInt32(truncatingIfNeeded: crc32(uLong(crc), $0.bindMemory(to: Bytef.self).baseAddress, uInt($0.count))) }
    }

    // MARK: unpacking

    /// What a bundle holds. Throws if it isn't packed as described: it came from another device.
    static func read(_ zip: Data) throws -> [Stored] {
        guard zip.count >= 22 else { throw Damaged() }
        let end = zip.count - 22
        let count = Int(zip.u16(end + 10)), length = Int(zip.u32(end + 12)), start = Int(zip.u32(end + 16))
        guard zip.u32(end) == 0x0605_4B50, start + length == end, (1...maxEntries).contains(count) else { throw Damaged() }
        var found: [Stored] = [], names: Set<String> = [], folders: Set<String> = [], i = start, at = 0
        for _ in 0..<count {
            guard i + 46 <= end, zip.u32(i) == 0x0201_4B50 else { throw Damaged() }
            let size = Int(zip.u32(i + 20)), long = Int(zip.u16(i + 28))
            // Not compressed, nothing extra, and one after the other: so what comes out is never
            // more than what came in.
            guard zip.u16(i + 10) == 0, zip.u32(i + 24) == size, zip.u16(i + 30) == 0, zip.u16(i + 32) == 0, zip.u32(i + 42) == at, i + 46 + long <= end,
                  let name = String(bytes: zip[zip.startIndex + i + 46 ..< zip.startIndex + i + 46 + long], encoding: .utf8) else { throw Damaged() }
            // As Unicode scalars: Swift takes a "/" with an accent on it for another character.
            let folder = name.unicodeScalars.last == "/"
            let parts = (folder ? name.unicodeScalars.dropLast() : name.unicodeScalars[...]).split(separator: "/", omittingEmptySubsequences: false)
            guard !parts.contains(where: \.isEmpty) else { throw Damaged() }
            let clean = parts.map { Storage.safeFileName(String($0)) }.joined(separator: "/")
            // What follows here goes by Swift's characters, so the two have to agree.
            guard clean.split(separator: "/", omittingEmptySubsequences: false).count == parts.count else { throw Damaged() }
            // Every folder is listed before what is in it.
            guard !(folder && size != 0), names.insert(clean.lowercased()).inserted, parts.count == 1 || folders.contains((clean as NSString).deletingLastPathComponent) else { throw Damaged() }
            if folder { folders.insert(clean) }
            found.append(Stored(entry: Entry(name: clean, folder: folder, size: UInt64(size)), at: UInt64(at + 30 + long), crc: zip.u32(i + 16)))
            i += 46 + long
            at += 30 + long + size
            guard at <= start else { throw Damaged() }
        }
        guard at == start, i == end else { throw Damaged() }
        return found
    }

    /// Puts what a bundle holds into `dir`, next to what is there: nothing is overwritten, and
    /// what an earlier unpacking left and is still the same is used again. Returns the files and
    /// folders at its top. Without `save` only finds them. Nil if the bundle is damaged or
    /// something can't be saved; then nothing is left behind.
    static func unpack(_ file: URL, into dir: URL, save: Bool = true) -> [URL]? {
        guard let zip = try? Data(contentsOf: file, options: .mappedIfSafe), let entries = try? read(zip) else { return nil }
        var tops: [[Stored]] = []
        for e in entries {
            if let top = tops.last?.first, e.entry.name.hasPrefix(top.entry.name + "/") { tops[tops.count - 1].append(e) }
            else if e.entry.name.contains("/") { return nil }
            else { tops.append([e]) }
        }
        // Everything is unpacked aside first, so a full disk leaves no half of it.
        let aside = dir.appendingPathComponent(".\(UUID().uuidString).part"), files = FileManager.default
        defer { try? files.removeItem(at: aside) }
        var found: [URL] = [], moves: [(from: URL, i: Int)] = []
        for (i, top) in tops.enumerated() {
            let name = top[0].entry.name
            guard let (to, there) = Storage.placing.withLock({ room(for: top, in: dir, besides: found) }) else { return nil }
            if !there {
                guard save else { return nil }
                let from = aside.appendingPathComponent("\(i)")
                do {
                    try files.createDirectory(at: aside, withIntermediateDirectories: true)
                    for e in top { try put(e, from: zip, at: URL(fileURLWithPath: from.path + e.entry.name.dropFirst(name.count))) }
                } catch { return nil }
                moves.append((from, i))
            }
            found.append(to)
        }
        return moveAll(moves, tops, to: dir, &found) ? found : nil
    }

    /// Where the files and folders of `top` are, or would go, and whether they are there. Looking
    /// again would take another clip's for them, if they came in between.
    private static func room(for top: [Stored], in dir: URL, besides found: [URL?]) -> (to: URL, there: Bool)? {
        let (name, folder) = (top[0].entry.name, top[0].entry.folder)
        for n in 1..<1_000 {
            let to = dir.appendingPathComponent(numbered(name, n, folder: folder), isDirectory: folder)
            // Most disks take "a" and "A" for the same name.
            if found.contains(where: { $0?.lastPathComponent.lowercased() == to.lastPathComponent.lowercased() }) { continue }
            if (try? FileManager.default.attributesOfItem(atPath: to.path)) == nil { return (to, false) }
            if holds(to, top) { return (to, true) }
        }
        return nil
    }

    /// Moves what was unpacked aside to where it was `found` that it goes, or to the next free
    /// name. All of it or nothing.
    static func moveAll(_ moves: [(from: URL, i: Int)], _ tops: [[Stored]], to dir: URL, _ found: inout [URL]) -> Bool {
        Storage.placing.lock()
        defer { Storage.placing.unlock() }
        var moved: [URL] = []
        next: for (from, i) in moves {
            for _ in 0..<1_000 {
                do {
                    try Storage.moveNew(from, found[i])
                    moved.append(found[i])
                    continue next
                } catch {
                    // Another clip's file of that name came first: the next name, then.
                    let others = found.enumerated().map { $0.offset == i ? nil : $0.element }
                    guard (error as? POSIXError)?.code == .EEXIST, let (to, there) = room(for: tops[i], in: dir, besides: others) else { break }
                    found[i] = to
                    // Not one of `moved`: it is another clip's, too.
                    if there { continue next }
                }
            }
            for u in moved { try? FileManager.default.removeItem(at: u) }
            return false
        }
        return true
    }

    /// Whether a ZIP file was packed by TailClip, for one that comes without `Clip.items`: from a
    /// hub. Its first header is always the same, down to the date.
    static func isOurs(_ zip: URL) -> Bool {
        guard let f = try? FileHandle(forReadingFrom: zip) else { return false }
        defer { try? f.close() }
        return (try? f.read(upToCount: 14)) == Data([0x50, 0x4B, 3, 4, 20, 0, 0, 8, 0, 0, 0, 0, 0x21, 0])
    }

    /// Removes what unpacking left in `dir` when the Mac or the app ended in the middle of it.
    static func tidy(_ dir: URL) {
        for u in (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: [.contentModificationDateKey])) ?? [] {
            let name = u.lastPathComponent
            guard name.hasPrefix("."), name.hasSuffix(".part"), UUID(uuidString: String(name.dropFirst().dropLast(5))) != nil,
                  // Another copy of the app may be at it right now.
                  let changed = try? u.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate, changed.timeIntervalSinceNow < -3600 else { continue }
            try? FileManager.default.removeItem(at: u)
        }
    }

    private static func put(_ e: Stored, from zip: Data, at url: URL) throws {
        if e.entry.folder { return try FileManager.default.createDirectory(at: url, withIntermediateDirectories: false) }
        let from = zip.startIndex + Int(e.at)
        let bytes = zip[from ..< from + Int(e.entry.size)]
        guard checksum(bytes) == e.crc else { throw Damaged() }
        try bytes.write(to: url, options: .withoutOverwriting)
    }

    /// Whether a file or folder is just what the bundle holds under this name.
    private static func holds(_ url: URL, _ top: [Stored]) -> Bool {
        guard let kind = kind(of: url), kind.folder == top[0].entry.folder, kind.size == top[0].entry.size else { return false }
        var there = Collected()
        guard (try? add(top[0].entry.name, url, kind, to: &there)) != nil, there.entries.count == top.count else { return false }
        let want = Dictionary(top.map { ($0.entry.name, $0) }, uniquingKeysWith: { a, _ in a })
        return there.entries.allSatisfy { e, url in
            guard let w = want[e.name], w.entry == e else { return false }
            if e.folder { return true }
            var crc: UInt32 = 0
            return (try? pieces(of: url) { crc = checksum($0, from: crc) }) != nil && crc == w.crc
        }
    }
}

private extension Data {
    mutating func append<T: FixedWidthInteger>(_ v: T) { Swift.withUnsafeBytes(of: v.littleEndian) { append(contentsOf: $0) } }
    func u16(_ i: Int) -> UInt16 { UInt16(self[startIndex + i]) | UInt16(self[startIndex + i + 1]) << 8 }
    func u32(_ i: Int) -> UInt32 { UInt32(u16(i)) | UInt32(u16(i + 2)) << 16 }
}
