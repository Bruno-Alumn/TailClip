package io.github.brunoalumn.tailclip

import org.junit.Assert.assertEquals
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
        val b = of(known)!!
        assertEquals(listOf("a.txt", "Trip/Fotos/übersicht.txt", "Trip/notes.txt", "a (2).txt"), b.files.map { it.path })
        assertEquals(listOf("", "Trip/Fotos", "Trip", ""), b.files.map { it.folder })
        assertEquals(listOf("first", "1\n2\n3\n", "Zug um 9\n", "second"), b.files.map { e -> b.open(e).use { it.readBytes().decodeToString() } })
    }

    @Test
    fun `a damaged bundle is turned down`() {
        var turnedDown = 0
        for (i in known.indices) {
            val b = of(known.copyOf().also { it[i] = (it[i].toInt() xor 0x55).toByte() })
            if (b == null || runCatching { b.files.forEach { e -> b.open(e).use { it.readBytes() } } }.isFailure) turnedDown++
            assertNull("$i", of(known.copyOf(i)))
        }
        assertTrue("$turnedDown", turnedDown > 100)
    }

    @Test
    fun `a bundle cannot reach outside its folder`() {
        // The names in the sample, replaced by others of the same length.
        val latin = known.toString(Charsets.ISO_8859_1)
        assertNotNull(of(latin.toByteArray(Charsets.ISO_8859_1)))
        for (other in listOf("Trip/../../", "/tmp/xxxxx/", "Trip//mpty/", "Trip/fotos/", "Nope/empty/")) {
            assertNull(other, of(latin.replace("Trip/empty/", other).toByteArray(Charsets.ISO_8859_1)))
        }
    }
}
