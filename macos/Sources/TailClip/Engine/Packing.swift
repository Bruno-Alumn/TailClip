import Compression
import Foundation
import zlib

/// What a device can take, as it says in `X-TailClip-Accept`.
struct Accepts: Equatable {
    /// The largest file that goes along with its clip.
    static let mostAlong = 1_000_000

    /// Packed bodies.
    var deflate = false
    /// The largest file it takes along with a clip.
    var file = 0

    init(deflate: Bool = false, file: Int = 0) { (self.deflate, self.file) = (deflate, file) }

    /// Words it doesn't know are for others.
    init(_ header: String?) {
        for word in (header ?? "").split(separator: ",") {
            let word = word.trimmingCharacters(in: .whitespaces).lowercased()
            if word == Packing.name { deflate = true }
            if word.hasPrefix("file="), let most = Int(word.dropFirst(5)), most >= 0 { file = most }
        }
    }

    var header: String { [deflate ? Packing.name : nil, file > 0 ? "file=\(file)" : nil].compactMap { $0 }.joined(separator: ", ") }
}

/// Packed bodies: raw DEFLATE (RFC 1951), docs/design/protocol.md, "Packed bodies".
enum Packing {
    static let accept = "X-TailClip-Accept", encoding = "X-TailClip-Encoding"
    /// How many bytes of a file follow the JSON in this body.
    static let file = "X-TailClip-File"
    static let name = "deflate"
    /// JSON shorter than this goes as it is.
    static let least = 2_000

    struct TooMuch: Error {}
    struct Damaged: Error {}

    /// Nil if it is short, or wouldn't get smaller.
    static func pack(_ json: Data) -> Data? {
        json.count < least ? nil : shrink(json, to: json.count - 1)
    }

    /// Nil if it takes more than `most` bytes.
    private static func shrink(_ d: Data, to most: Int) -> Data? {
        var out = Data()
        do {
            try Packer().feed(d, last: true) { piece in
                guard out.count + piece.count <= most else { throw TooMuch() }
                out.append(contentsOf: piece)
            }
        } catch { return nil }
        return out
    }

    /// Stops as soon as there is more than `most`: a few kB can unpack to gigabytes.
    static func unpack(_ d: Data, atMost most: Int) throws -> Data {
        var out = Data()
        let flow = try Unpacker()
        try flow.feed(d) { piece in
            guard out.count + piece.count <= most else { throw TooMuch() }
            out.append(contentsOf: piece)
        }
        guard flow.ended else { throw Damaged() }
        return out
    }

    /// Whether packing the next `count` bytes of a file is worth it, going by pieces from all over
    /// them. Leaves the file where it stands. Photos, films and ZIP files of them don't shrink.
    static func pays(_ file: FileHandle, _ count: Int) -> Bool {
        guard count >= least, let start = try? file.offset() else { return false }
        let long = 4_096, pieces = 4
        var sample = Data()
        for i in 0..<pieces {
            let at = max(0, count - long) * i / (pieces - 1)
            guard (try? file.seek(toOffset: start + UInt64(at))) != nil, let d = try? file.read(upToCount: min(long, count)) else { break }
            sample += d
            if count <= long { break }
        }
        guard (try? file.seek(toOffset: start)) != nil, !sample.isEmpty else { return false }
        return shrink(sample, to: sample.count * 4 / 5) != nil
    }
}

/// Packs what comes in piece by piece, without ever holding more than a piece of it.
final class Packer {
    /// zlib keeps its address.
    private let stream = UnsafeMutablePointer<z_stream>.allocate(capacity: 1)
    private let room = UnsafeMutableRawBufferPointer.allocate(byteCount: 64 * 1024, alignment: 16)

    init() {
        stream.initialize(to: z_stream())
        // A negative window means no wrapper. Level 2 keeps up with a good network; what Apple's
        // Compression framework does takes three times as long, to save another seventh.
        deflateInit2_(stream, 2, Z_DEFLATED, -15, 8, Z_DEFAULT_STRATEGY, ZLIB_VERSION, Int32(MemoryLayout<z_stream>.size))
    }

    deinit {
        deflateEnd(stream)
        stream.deallocate()
        room.deallocate()
    }

    /// Hands what comes out to `use`, which must not keep it: nothing for a while, if it packs
    /// well. `last` ends it.
    func feed(_ data: Data, last: Bool = false, _ use: (UnsafeRawBufferPointer) throws -> Void) throws {
        try feed(data, last ? Z_FINISH : Z_NO_FLUSH, use)
    }

    /// Hands over what is still in here, up to a whole byte, and starts afresh.
    func pause(_ use: (UnsafeRawBufferPointer) throws -> Void) throws {
        try feed(Data(), Z_SYNC_FLUSH, use)
        deflateReset(stream)
    }

    private func feed(_ data: Data, _ flush: Int32, _ use: (UnsafeRawBufferPointer) throws -> Void) throws {
        try data.withUnsafeBytes { from in
            stream.pointee.next_in = UnsafeMutablePointer(mutating: from.bindMemory(to: Bytef.self).baseAddress)
            stream.pointee.avail_in = uInt(from.count)
            var status = Z_OK
            repeat {
                stream.pointee.next_out = room.bindMemory(to: Bytef.self).baseAddress
                stream.pointee.avail_out = uInt(room.count)
                status = deflate(stream, flush)
                // Z_BUF_ERROR only says that there was nothing left to do.
                guard [Z_OK, Z_STREAM_END, Z_BUF_ERROR].contains(status) else { throw Packing.Damaged() }
                let made = room.count - Int(stream.pointee.avail_out)
                if made > 0 { try use(UnsafeRawBufferPointer(rebasing: room[..<made])) }
            } while flush == Z_FINISH ? status != Z_STREAM_END : stream.pointee.avail_out == 0
        }
    }
}

/// Packs a file on its way to another device, except where packing would only hold it up: then it
/// goes into blocks that DEFLATE leaves as they are. Whoever unpacks it needn't know.
final class FilePacker {
    private let packer = Packer()
    private var isStoring = false
    /// Whether the next piece is stored. `Choice` knows when that is better.
    var stores = false

    /// Hands what comes out to `use`, which must not keep it. `last` ends it.
    func feed(_ data: Data, last: Bool, _ use: (UnsafeRawBufferPointer) throws -> Void) throws {
        // What is stored passes by the packer, so that has to start afresh after it.
        if stores, !isStoring { try packer.pause(use) }
        isStoring = stores
        guard isStoring else { return try packer.feed(data, last: last, use) }
        try data.withUnsafeBytes { all in
            for start in stride(from: 0, to: all.count, by: 0xFFFF) {
                let block = UnsafeRawBufferPointer(rebasing: all[start..<min(start + 0xFFFF, all.count)])
                try Self.head(UInt16(block.count), last: false).withUnsafeBytes(use)
                try use(block)
            }
        }
        if last { try Self.head(0, last: true).withUnsafeBytes(use) }
    }

    private static func head(_ size: UInt16, last: Bool) -> [UInt8] {
        [last ? 1 : 0, UInt8(size & 0xFF), UInt8(size >> 8), UInt8(~size & 0xFF), UInt8(~size >> 8)]
    }
}

/// Whether the next piece of a file is packed or stored (docs/design/protocol.md, "Packed
/// bodies"). Goes by how long things took, so it does what is faster on this Mac, to that device,
/// right now, and packs if it makes little difference. Times are in seconds.
struct Choice {
    /// What buffers may take in on the way, however slow the connection behind them is.
    private static let swallowed = 8_000_000
    /// How long storing is watched before it is judged, again and again.
    private static let watch = 0.1

    private(set) var stores = false
    /// Since it was decided last.
    private var read = 0, sent = 0, busy = 0.0, waited = 0.0
    /// How many bytes were packed in a second when that didn't have to wait.
    private var rate = 0.0
    /// How much must have been sent without a wait before storing is tried.
    private var trial = swallowed

    /// `read` bytes of the file became `sent`, which took `busy`, and the connection didn't take
    /// them for as long as `waited`.
    mutating func after(read: Int, sent: Int, busy: Double, waited: Double) {
        self.read += read
        self.sent += sent
        self.busy += busy
        self.waited += waited
        if stores {
            let took = self.busy + self.waited
            guard took >= Self.watch else { return }
            // Only worth its bytes if it is a good deal faster.
            stores = Double(self.read) / took >= 1.25 * rate
        } else if self.waited * 8 <= self.busy {
            guard self.sent >= trial else { return }
            // The connection would take more. Whether it takes it all is only known by trying.
            rate = Double(self.read) / self.busy
            stores = true
            // Trying costs something on a connection that isn't that fast, so ever more rarely.
            trial *= 2
        }
        (self.read, self.sent, self.busy, self.waited) = (0, 0, 0, 0)
    }
}

/// Unpacks what comes in piece by piece, without ever holding more than a piece of it.
final class Unpacker {
    private let stream = UnsafeMutablePointer<compression_stream>.allocate(capacity: 1)
    private let room = UnsafeMutableRawBufferPointer.allocate(byteCount: 64 * 1024, alignment: 16)
    /// The end of what was packed has come by.
    private(set) var ended = false

    init() throws {
        // What Apple calls ZLIB has no wrapper either.
        guard compression_stream_init(stream, COMPRESSION_STREAM_DECODE, COMPRESSION_ZLIB) == COMPRESSION_STATUS_OK else {
            stream.deallocate()
            room.deallocate()
            throw Packing.Damaged()
        }
    }

    deinit {
        compression_stream_destroy(stream)
        stream.deallocate()
        room.deallocate()
    }

    /// Hands what comes out to `use`, which must not keep it. What was packed says itself where it
    /// ends, and nothing is to come after that.
    func feed(_ data: Data, _ use: (UnsafeRawBufferPointer) throws -> Void) throws {
        guard !ended || data.isEmpty else { throw Packing.Damaged() }
        try data.withUnsafeBytes { from in
            guard let start = from.bindMemory(to: UInt8.self).baseAddress else { return }
            (stream.pointee.src_ptr, stream.pointee.src_size) = (start, from.count)
            while !ended {
                let before = stream.pointee.src_size
                stream.pointee.dst_ptr = room.bindMemory(to: UInt8.self).baseAddress!
                stream.pointee.dst_size = room.count
                let status = compression_stream_process(stream, 0)
                guard status != COMPRESSION_STATUS_ERROR else { throw Packing.Damaged() }
                ended = status == COMPRESSION_STATUS_END
                let made = room.count - stream.pointee.dst_size
                if made > 0 { try use(UnsafeRawBufferPointer(rebasing: room[..<made])) }
                // All taken in, and nothing that waits for room.
                if !ended, stream.pointee.src_size == 0, stream.pointee.dst_size > 0 { return }
                guard ended || made > 0 || stream.pointee.src_size < before else { throw Packing.Damaged() }
            }
        }
    }
}
