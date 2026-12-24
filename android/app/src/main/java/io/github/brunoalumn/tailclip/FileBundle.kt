package io.github.brunoalumn.tailclip

import java.io.File
import java.io.FilterInputStream
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.CharacterCodingException
import java.util.zip.CRC32

/**
 * Several files, or a folder, that a computer sent as one clip: a ZIP file packed as
 * docs/design/protocol.md says under "Several files and folders". Phones only unpack them.
 */
class FileBundle private constructor(private val zip: File, val files: List<Entry>) {
    /** A file, by its path from the top of the bundle. */
    class Entry(val path: String, val size: Long, internal val at: Long, internal val crc: Long) {
        val name get() = path.substringAfterLast('/')
        /** The folder it is in, or "" at the top. */
        val folder get() = path.substringBeforeLast('/', "")
    }

    /** A file's bytes. Throws at their end if they aren't what was packed. */
    fun open(e: Entry): InputStream {
        val from = zip.inputStream()
        try {
            var skipped = 0L
            while (skipped < e.at) skipped += from.skip(e.at - skipped).also { if (it <= 0) throw IOException("the bundle ends early") }
        } catch (x: IOException) {
            from.close()
            throw x
        }
        return object : FilterInputStream(from) {
            private var left = e.size
            private val sum = CRC32()

            override fun read(): Int = ByteArray(1).let { if (read(it, 0, 1) < 0) -1 else it[0].toInt() and 0xFF }

            override fun read(b: ByteArray, off: Int, len: Int): Int {
                if (len == 0) return 0
                if (left == 0L) {
                    if (sum.value != e.crc) throw IOException("${e.name} is damaged")
                    return -1
                }
                val n = super.read(b, off, minOf(len.toLong(), left).toInt())
                if (n < 0) throw IOException("the bundle ends early")
                left -= n
                sum.update(b, off, n)
                return n
            }
        }
    }

    companion object {
        private const val MAX_ENTRIES = 2_000

        /** Null if it isn't packed as described: it came from another device. */
        fun of(zip: File): FileBundle? = try {
            RandomAccessFile(zip, "r").use(::list)?.let { FileBundle(zip, it) }
        } catch (_: IOException) {
            null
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
