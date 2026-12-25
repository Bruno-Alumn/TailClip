import Compression
import Foundation

/// Packed bodies: raw DEFLATE (RFC 1951), which is what Apple calls `COMPRESSION_ZLIB`
/// (docs/design/protocol.md, "Packed bodies").
enum Packing {
    static let accept = "X-TailClip-Accept", encoding = "X-TailClip-Encoding"
    static let name = "deflate"
    /// JSON shorter than this goes as it is.
    static let least = 2_000

    struct TooMuch: Error {}
    struct Damaged: Error {}

    /// Whether whoever sent this value of `X-TailClip-Accept` can unpack.
    static func isAccepted(_ value: String?) -> Bool {
        value?.split(separator: ",").contains { $0.trimmingCharacters(in: .whitespaces).lowercased() == name } == true
    }

    /// Nil if it is short, or wouldn't get smaller.
    static func pack(_ json: Data) -> Data? {
        json.count < least ? nil : shrink(json, to: json.count - 1)
    }

    /// Nil if it takes more than `most` bytes.
    private static func shrink(_ d: Data, to most: Int) -> Data? {
        var out = Data(count: most)
        let n = out.withUnsafeMutableBytes { to in
            d.withUnsafeBytes { from in
                compression_encode_buffer(to.bindMemory(to: UInt8.self).baseAddress!, most, from.bindMemory(to: UInt8.self).baseAddress!, from.count, nil, COMPRESSION_ZLIB)
            }
        }
        return n == 0 ? nil : Data(out.prefix(n))
    }

    /// Stops as soon as there is more than `most`: a few kB can unpack to gigabytes.
    static func unpack(_ d: Data, atMost most: Int) throws -> Data {
        var out = Data()
        let flow = try PackFlow(packing: false)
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
        let long = 16_384, pieces = 4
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

/// Packs or unpacks what comes in piece by piece, without ever holding more than a piece of it.
final class PackFlow {
    private let stream = UnsafeMutablePointer<compression_stream>.allocate(capacity: 1)
    private let room = UnsafeMutableRawBufferPointer.allocate(byteCount: 64 * 1024, alignment: 16)
    /// The end of what was packed has come by.
    private(set) var ended = false

    init(packing: Bool) throws {
        guard compression_stream_init(stream, packing ? COMPRESSION_STREAM_ENCODE : COMPRESSION_STREAM_DECODE, COMPRESSION_ZLIB) == COMPRESSION_STATUS_OK else {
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

    /// Hands what comes out to `use`, which must not keep it. `last` ends what is packed; what is
    /// unpacked says itself where it ends, and nothing is to come after that.
    func feed(_ data: Data, last: Bool = false, _ use: (UnsafeRawBufferPointer) throws -> Void) throws {
        guard !ended || data.isEmpty else { throw Packing.Damaged() }
        try data.withUnsafeBytes { from in
            // It is never read when there is nothing, but it has to be somewhere.
            stream.pointee.src_ptr = from.bindMemory(to: UInt8.self).baseAddress ?? UnsafePointer(room.bindMemory(to: UInt8.self).baseAddress!)
            stream.pointee.src_size = from.count
            while !ended {
                let before = stream.pointee.src_size
                stream.pointee.dst_ptr = room.bindMemory(to: UInt8.self).baseAddress!
                stream.pointee.dst_size = room.count
                let status = compression_stream_process(stream, last ? Int32(COMPRESSION_STREAM_FINALIZE.rawValue) : 0)
                guard status != COMPRESSION_STATUS_ERROR else { throw Packing.Damaged() }
                ended = status == COMPRESSION_STATUS_END
                let made = room.count - stream.pointee.dst_size
                if made > 0 { try use(UnsafeRawBufferPointer(rebasing: room[..<made])) }
                // All taken in, and nothing that waits for room.
                if !last, !ended, stream.pointee.src_size == 0, stream.pointee.dst_size > 0 { return }
                guard ended || made > 0 || stream.pointee.src_size < before else { throw Packing.Damaged() }
            }
        }
    }
}
