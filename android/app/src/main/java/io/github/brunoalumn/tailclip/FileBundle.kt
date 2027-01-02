package io.github.brunoalumn.tailclip

import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.CharacterCodingException
import java.util.zip.CRC32

/**
 * Several files, or a folder, sent as one clip: a ZIP file packed as docs/design/protocol.md
 * says under "Several files and folders". Phones send files this way, but no folders.
 */
class FileBundle private constructor(private val file: RandomAccessFile, val files: List<Entry>) : Closeable {
    /** A file, by its path from the top of the bundle. */
    class Entry(val path: String, val size: Long, internal val at: Long, internal val crc: Long) {
        val name get() = path.substringAfterLast('/')
        /** The folder it is in, or "" at the top. */
        val folder get() = path.substringBeforeLast('/', "")
    }

    override fun close() = file.close()

    /** A file's bytes. Throws at their end if they aren't what was packed. */
    fun open(e: Entry): InputStream = object : InputStream() {
        private val channel = file.channel
        private var pos = e.at
        private var left = e.size
        private val sum = CRC32()
        private val one = ByteArray(1)

        override fun read(): Int = if (read(one, 0, 1) < 0) -1 else one[0].toInt() and 0xFF

        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (off < 0 || len < 0 || len > b.size - off) throw IndexOutOfBoundsException()
            if (len == 0) return 0
            if (left == 0L) {
                if (sum.value != e.crc) throw IOException("${e.name} is damaged")
                return -1
            }
            val n = channel.read(ByteBuffer.wrap(b, off, minOf(len.toLong(), left).toInt()), pos)
            if (n < 0) throw IOException("the bundle ends early")
            pos += n
            left -= n
            sum.update(b, off, n)
            return n
        }
    }

    /** A file to pack: its name, and its bytes once they are needed. */
    class Source(val name: String, val open: () -> InputStream)

    /** What `pack` made: its name, like "a.jpg and 2 more.zip", how many files are in it, and how many couldn't be read. */
    data class Packed(val name: String, val items: Int, val unreadable: Int)

    /** Not one of the files could be read. */
    class Unreadable : IOException("can't read what was shared")

    companion object {
        private const val MAX_ENTRIES = 2_000
        /** The most a bundle takes up, in bytes, as for a single file. */
        private const val MAX_BYTES = PeerNode.MAX_UNASKED

        /**
         * Packs files into `to`, in this order, to the same bytes as on a computer. Null if they
         * are too much for one bundle. A file that can't be read is left out: a photo that is only
         * in the cloud, for one. Throws [Unreadable] if that is all of them.
         */
        fun pack(files: List<Source>, to: File): Packed? {
            if (files.size !in 1..MAX_ENTRIES) return null
            val taken = mutableSetOf<String>()
            val list = ByteArrayOutputStream()
            var first = ""
            var at = 0L
            var bytes = 22L
            var count = 0
            RandomAccessFile(to, "rw").use { out ->
                out.setLength(0)
                for (f in files) {
                    val clean = PeerNode.safeFileName(f.name)
                    val name = generateSequence(1) { it + 1 }.map { numbered(clean, it) }.first { it.lowercase() !in taken }
                    val path = name.toByteArray()
                    // With its two headers, which carry its name.
                    val around = 76L + 2 * path.size
                    // The checksum and size are only known once the file has been read.
                    out.seek(at + 30 + path.size)
                    val sum = CRC32()
                    var size = 0L
                    val from = reading(f.open) ?: continue
                    val whole = from.use {
                        val buf = ByteArray(64 * 1024)
                        while (true) {
                            val n = reading { from.read(buf) } ?: return@use false
                            if (n < 0) break
                            size += n
                            if (bytes + around + size > MAX_BYTES) return null
                            sum.update(buf, 0, n)
                            out.write(buf, 0, n)
                        }
                        true
                    }
                    // The next file takes its place.
                    if (!whole) continue
                    if (bytes + around > MAX_BYTES) return null
                    bytes += around + size
                    count++
                    taken += name.lowercase()
                    first = first.ifEmpty { name }
                    // Version 2.0, names in UTF-8, not compressed, and a date that is always the same.
                    fun head(b: ByteBuffer) = b.putShort(20).putShort(0x0800).putShort(0).putShort(0).putShort(0x0021)
                        .putInt(sum.value.toInt()).putInt(size.toInt()).putInt(size.toInt()).putShort(path.size.toShort()).putShort(0)
                    out.seek(at)
                    out.write(head(little(30).putInt(0x04034B50)).array())
                    out.write(path)
                    // Made on a Unix system, as a file that everyone may read.
                    list.write(head(little(46).putInt(0x02014B50).putShort(0x0314)).putShort(0).putShort(0).putShort(0).putInt(0x81A4 shl 16).putInt(at.toInt()).array())
                    list.write(path)
                    at += 30 + path.size + size
                }
                out.seek(at)
                out.write(list.toByteArray())
                out.write(little(22).putInt(0x06054B50).putInt(0).putShort(count.toShort()).putShort(count.toShort()).putInt(list.size()).putInt(at.toInt()).putShort(0).array())
                out.setLength(out.filePointer)
            }
            if (count == 0) throw Unreadable()
            return Packed(if (count == 1) "$first.zip" else "$first and ${count - 1} more.zip", count, files.size - count)
        }

        /** Null if the app that shared a file fails to hand it over, in whatever way. */
        fun <T : Any> reading(what: () -> T?): T? = try {
            what()
        } catch (_: IOException) {
            null
        } catch (_: RuntimeException) {
            null
        }

        /**
         * Whether a ZIP file was packed by TailClip, for one that comes without a clip's `items`:
         * from a hub. Its first header is always the same, down to the date.
         */
        fun isOurs(zip: File): Boolean = zip.inputStream().use { f ->
            val head = ByteArray(14)
            f.read(head) == head.size && ByteBuffer.wrap(head) == little(14).putInt(0x04034B50).putShort(20).putShort(0x0800).putShort(0).putShort(0).putShort(0x0021).flip()
        }

        private fun little(size: Int) = ByteBuffer.allocate(size).order(ByteOrder.LITTLE_ENDIAN)

        /** "a.pdf", then "a (2).pdf", "a (3).pdf". */
        private fun numbered(name: String, n: Int): String {
            val dot = name.lastIndexOf('.').takeIf { it > 0 } ?: name.length
            return if (n == 1) name else "${name.take(dot)} ($n)${name.drop(dot)}"
        }

        /** Null if it isn't packed as described: it came from another device. */
        fun of(zip: File): FileBundle? {
            val file = try {
                RandomAccessFile(zip, "r")
            } catch (_: IOException) {
                return null
            }
            return try {
                list(file)?.let { FileBundle(file, it) } ?: run { file.close(); null }
            } catch (_: IOException) {
                try { file.close() } catch (_: Throwable) {}
                null
            } catch (t: Throwable) {
                try { file.close() } catch (_: Throwable) {}
                throw t
            }
        }

        private fun list(zip: RandomAccessFile): List<Entry>? {
            fun bytes(at: Long, n: Int): ByteBuffer {
                val b = ByteArray(n)
                zip.seek(at)
                zip.readFully(b)
                return ByteBuffer.wrap(b).order(ByteOrder.LITTLE_ENDIAN)
            }
            fun ByteBuffer.u16(i: Int) = getShort(i).toInt() and 0xFFFF
            fun ByteBuffer.u32(i: Int) = getInt(i).toLong() and 0xFFFFFFFFL
            val end = zip.length() - 22
            if (end < 0) return null
            val tail = bytes(end, 22)
            val count = tail.u16(10)
            val length = tail.u32(12)
            val start = tail.u32(16)
            if (tail.u32(0) != 0x06054B50L || start + length != end || count !in 1..MAX_ENTRIES || length > 10_000_000) return null
            val list = bytes(start, length.toInt())
            val files = mutableListOf<Entry>()
            val names = mutableSetOf<String>()
            val folders = mutableSetOf<String>()
            var i = 0
            var at = 0L
            repeat(count) {
                if (i + 46 > length || list.u32(i) != 0x02014B50L) return null
                val size = list.u32(i + 20)
                val long = list.u16(i + 28)
                // Not compressed, nothing extra, and one after the other: so what comes out is
                // never more than what came in.
                if (list.u16(i + 10) != 0 || list.u32(i + 24) != size || list.u16(i + 30) != 0 || list.u16(i + 32) != 0 ||
                    list.u32(i + 42) != at || i + 46 + long > length
                ) return null
                val name = try {
                    Charsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(list.array(), i + 46, long)).toString()
                } catch (_: CharacterCodingException) {
                    return null
                }
                val folder = name.endsWith('/')
                val parts = name.removeSuffix("/").split('/')
                if ("" in parts || (folder && size != 0L)) return null
                val path = parts.joinToString("/", transform = PeerNode::safeFileName)
                // Every folder is listed before what is in it.
                if (!names.add(path.lowercase()) || (parts.size > 1 && path.substringBeforeLast('/') !in folders)) return null
                if (folder) folders += path else files += Entry(path, size, at + 30 + long, list.u32(i + 16))
                i += 46 + long
                at += 30 + long + size
            }
            return files.takeIf { at == start && i.toLong() == length }
        }
    }
}
