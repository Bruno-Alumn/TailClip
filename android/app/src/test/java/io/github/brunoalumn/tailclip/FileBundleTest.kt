package io.github.brunoalumn.tailclip

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class FileBundleTest {
    @get:Rule val dir = TemporaryFolder()

    /** What the Rust and Mac engines pack in their tests. */
    private val known = File("../../docs/design/bundle.zip").readBytes()

    private fun of(bytes: ByteArray) = FileBundle.of(dir.newFile().apply { writeBytes(bytes) })

    @Test
    fun `a computer's bundle is read`() {
        of(known)!!.use { b ->
            assertEquals(listOf("a.txt", "Trip/Fotos/übersicht.txt", "Trip/notes.txt", "a (2).txt"), b.files.map { it.path })
            assertEquals(listOf("", "Trip/Fotos", "Trip", ""), b.files.map { it.folder })
            assertEquals(listOf("first", "1\n2\n3\n", "Zug um 9\n", "second"), b.files.map { e -> b.open(e).use { it.readBytes().decodeToString() } })
        }
    }

    private fun source(name: String, bytes: ByteArray) = FileBundle.Source(name) { bytes.inputStream() }

    @Test
    fun `files packed here give the same bytes as on a computer`() {
        val zip = dir.newFile()
        val files = listOf(source("ä.txt", "first".toByteArray()), source("Ä.txt", "second".toByteArray()), source("x/leer", ByteArray(0)))
        assertEquals(FileBundle.Packed("ä.txt and 2 more.zip", 3, 0), FileBundle.pack(files, zip))
        // The Rust engine's test has the same files and the same SHA-256.
        assertEquals("91396efce6ab838cf24081ac3b987e19f2d9974e1eed0f5fc0f6f4004eede494", PeerNode.sha256Hex(zip.readBytes()))
        FileBundle.of(zip)!!.use { b ->
            assertEquals(listOf("ä.txt", "Ä (2).txt", "leer"), b.files.map { it.path })
            assertEquals(listOf("first", "second", ""), b.files.map { e -> b.open(e).use { it.readBytes().decodeToString() } })
        }
    }

    @Test
    fun `a file that cannot be read is left out`() {
        val gone = FileBundle.Source("a.txt") { throw java.io.FileNotFoundException() }
        val forbidden = FileBundle.Source("b.txt") { throw SecurityException() }
        val cut = FileBundle.Source("a.txt") { java.io.SequenceInputStream("a longer start".byteInputStream(), object : java.io.InputStream() { override fun read() = throw java.io.IOException() }) }
        val (one, two) = dir.newFile() to dir.newFile()
        assertEquals(FileBundle.Packed("a.txt and 1 more.zip", 2, 3), FileBundle.pack(listOf(gone, source("a.txt", byteArrayOf(1)), forbidden, source("c", byteArrayOf(2)), cut), one))
        FileBundle.pack(listOf(source("a.txt", byteArrayOf(1)), source("c", byteArrayOf(2))), two)
        assertTrue("as if they had never been there", one.readBytes().contentEquals(two.readBytes()))
        assertTrue(runCatching { FileBundle.pack(listOf(gone, cut), one) }.exceptionOrNull() is FileBundle.Unreadable)
    }

    @Test
    fun `a bundle is known by its first bytes`() {
        assertTrue(FileBundle.isOurs(File("../../docs/design/bundle.zip")))
        val other = known.copyOf().also { it[8] = 8 }
        assertTrue(!FileBundle.isOurs(dir.newFile().apply { writeBytes(other) }) && !FileBundle.isOurs(dir.newFile()))
    }

    @Test
    fun `too much is not packed`() {
        val zip = dir.newFile()
        assertNull(FileBundle.pack(emptyList(), zip))
        assertNull(FileBundle.pack(List(2_001) { source("a", ByteArray(0)) }, zip))
        val big = ByteArray(75_000_001)
        assertNull(FileBundle.pack(listOf(source("a", big), source("b", big)), zip))
        // What is around the files counts too: whoever gets it goes by the size of the ZIP.
        val most = 150_000_000 - 22 - 76 - 2
        assertNull(FileBundle.pack(listOf(source("a", ByteArray(most + 1))), zip))
        FileBundle.pack(listOf(source("a", ByteArray(most))), zip)
        assertEquals(150_000_000L, zip.length())
    }

    @Test
    fun `a damaged bundle is turned down`() {
        var turnedDown = 0
        for (i in known.indices) {
            val b = of(known.copyOf().also { it[i] = (it[i].toInt() xor 0x55).toByte() })
            if (b == null || b.use { runCatching { it.files.forEach { e -> it.open(e).use { s -> s.readBytes() } } }.isFailure }) turnedDown++
            of(known.copyOf(i)).use { assertNull("$i", it) }
        }
        assertTrue("$turnedDown", turnedDown > 100)
    }

    @Test
    fun `a bundle cannot reach outside its folder`() {
        // The names in the sample, replaced by others of the same length.
        val latin = known.toString(Charsets.ISO_8859_1)
        of(latin.toByteArray(Charsets.ISO_8859_1)).use { assertNotNull(it) }
        for (other in listOf("Trip/../../", "/tmp/xxxxx/", "Trip//mpty/", "Trip/fotos/", "Nope/empty/")) {
            of(latin.replace("Trip/empty/", other).toByteArray(Charsets.ISO_8859_1)).use { assertNull(other, it) }
        }
    }

    @Test
    fun `a bundle stays readable after its file is unlinked`() {
        val zip = dir.newFile()
        val body = ByteArray(100_000) { (it % 251).toByte() }
        val files = listOf(source("a.txt", "first".toByteArray()), source("b.bin", body), source("empty", ByteArray(0)))
        assertNotNull(FileBundle.pack(files, zip))
        FileBundle.of(zip)!!.use { b ->
            assertTrue(zip.delete())
            assertFalse(zip.exists())
            assertEquals(listOf("a.txt", "b.bin", "empty"), b.files.map { it.path })
            assertEquals("first", b.open(b.files[0]).use { it.readBytes().decodeToString() })
            assertArrayEquals(body, b.open(b.files[1]).use { it.readBytes() })
            assertArrayEquals(ByteArray(0), b.open(b.files[2]).use { it.readBytes() })
        }
    }

    private fun craftZip(
        entries: List<Triple<ByteArray, ByteArray, Int>>,
        method: Int = 0,
        uncompOverride: Long? = null,
        extraLen: Int = 0,
        commentLen: Int = 0,
        countOverride: Int? = null,
        eocdTrailing: ByteArray = ByteArray(0),
    ): ByteArray {
        val out = java.io.ByteArrayOutputStream()
        fun u16(b: java.io.ByteArrayOutputStream, v: Int) { b.write(v and 0xFF); b.write((v shr 8) and 0xFF) }
        fun u32(b: java.io.ByteArrayOutputStream, v: Long) { repeat(4) { b.write(((v shr (it * 8)) and 0xFF).toInt()) } }
        val cd = java.io.ByteArrayOutputStream()
        for ((name, payload, mode) in entries) {
            val at = out.size().toLong()
            val crc = java.util.zip.CRC32().apply { update(payload) }.value
            val comp = payload.size.toLong()
            val uncomp = uncompOverride ?: comp
            out.write("PK\u0003\u0004".toByteArray())
            for (v in intArrayOf(20, 0x0800, method, 0, 0x0021)) u16(out, v)
            u32(out, crc); u32(out, comp); u32(out, uncomp)
            u16(out, name.size); u16(out, 0)
            out.write(name); out.write(payload)

            cd.write("PK\u0001\u0002".toByteArray()); u16(cd, 0x0314)
            for (v in intArrayOf(20, 0x0800, method, 0, 0x0021)) u16(cd, v)
            u32(cd, crc); u32(cd, comp); u32(cd, uncomp)
            u16(cd, name.size); u16(cd, extraLen); u16(cd, commentLen)
            cd.write(ByteArray(4)); u32(cd, mode.toLong()); u32(cd, at)
            cd.write(name); cd.write(ByteArray(extraLen + commentLen))
        }
        val cdStart = out.size().toLong()
        val cdBytes = cd.toByteArray()
        out.write(cdBytes)
        out.write("PK\u0005\u0006\u0000\u0000\u0000\u0000".toByteArray())
        val count = countOverride ?: entries.size
        u16(out, count); u16(out, count)
        u32(out, cdBytes.size.toLong()); u32(out, cdStart)
        u16(out, eocdTrailing.size); out.write(eocdTrailing)
        return out.toByteArray()
    }

    @Test
    fun `adversarial zip entries are rejected explicitly`() {
        val ok = Triple("ok.txt".toByteArray(), "hi".toByteArray(), 0)
        of(craftZip(listOf(ok))).use { assertNotNull(it) }

        val badCases = listOf(
            "deflate method" to craftZip(listOf(ok), method = 8),
            "uncomp != comp" to craftZip(listOf(ok), uncompOverride = 999L),
            "extraLen != 0" to craftZip(listOf(ok), extraLen = 4),
            "commentLen != 0" to craftZip(listOf(ok), commentLen = 4),
            "count == 0" to craftZip(listOf(ok), countOverride = 0),
            "count > MAX_ENTRIES" to craftZip(listOf(ok), countOverride = 2001),
            "folder nonzero size" to craftZip(listOf(Triple("dir/".toByteArray(), "hi".toByteArray(), 0))),
            "invalid utf8" to craftZip(listOf(Triple(byteArrayOf(-1, -2, '.'.code.toByte(), 't'.code.toByte()), "hi".toByteArray(), 0))),
            "eocd trailing" to craftZip(listOf(ok), eocdTrailing = "tail".toByteArray()),
            "duplicate after sanitization" to craftZip(listOf(Triple("clip".toByteArray(), "a".toByteArray(), 0), Triple("..".toByteArray(), "b".toByteArray(), 0))),
        )
        for ((label, bytes) in badCases) {
            of(bytes).use { assertNull(label, it) }
        }
    }

    @Test
    fun `bundle open InputStream contract and folder-only bundle`() {
        // Folder-only bundle parses cleanly with zero files.
        of(craftZip(listOf(Triple("emptyDir/".toByteArray(), ByteArray(0), 0)))).use { b ->
            assertNotNull(b)
            assertTrue(b!!.files.isEmpty())
        }

        // Single-byte read(), len==0, out-of-bounds, and CRC check at EOF.
        val zip = dir.newFile()
        val payload = "hello stream".toByteArray()
        assertNotNull(FileBundle.pack(listOf(source("s.txt", payload)), zip))
        FileBundle.of(zip)!!.use { b ->
            b.open(b.files[0]).use { s ->
                assertEquals(0, s.read(ByteArray(4), 0, 0))
                assertTrue(runCatching { s.read(ByteArray(4), 3, 2) }.exceptionOrNull() is IndexOutOfBoundsException)
                val collected = java.io.ByteArrayOutputStream()
                while (true) {
                    val ch = s.read()
                    if (ch < 0) break
                    collected.write(ch)
                }
                assertArrayEquals(payload, collected.toByteArray())
            }
        }
    }

    @Test
    fun `a long text is cut between lines and words, and nothing of it gets lost`() {
        assertEquals(emptyList<String>(), inPieces(""))
        assertEquals(listOf("short\ntext"), inPieces("short\ntext"))
        assertEquals(listOf("one", "two", "three"), inPieces("one\ntwo\nthree", 5))
        assertEquals(listOf("one ", "two ", "three"), inPieces("one two three", 5))
        // One emoji is two characters to Kotlin.
        val smileys = "\uD83D\uDE00".repeat(5)
        assertEquals(smileys, inPieces(smileys, 3).joinToString(""))
        assertTrue(inPieces(smileys, 3).none { it.last().isHighSurrogate() })
    }
}
