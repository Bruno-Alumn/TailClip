package io.github.brunoalumn.tailclip

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SendingTest {
    @Test
    fun `a file whose name is taken too often gets the time in it`() {
        assertTrue(Incoming.withTime("a.tar.gz", 0).matches(Regex("""a\.tar 19(69|70)\d{4}-\d{9}\.gz""")))
        assertTrue(Incoming.withTime(".profile", 0).startsWith(".profile 19"))
        assertTrue(Incoming.withTime("notes", 0).startsWith("notes 19"))
        // The time has to survive being cut to the longest name there may be.
        val long = Incoming.withTime(PeerNode.safeFileName("é".repeat(150) + ".pdf"), 0)
        assertTrue(long.matches(Regex("é+ [0-9]{8}-[0-9]{9}[.]pdf")))
        assertEquals(long, PeerNode.safeFileName(long))
    }

    @Test
    fun `text wins over a picture of it, and files win over both`() {
        assertEquals(Pick.Text, Pick.of(files = false, picture = true, "Q1\t1,200\nQ2\t1,350"))
        assertEquals(Pick.Picture, Pick.of(files = false, picture = true, "https://example.com/cat.png"))
        assertEquals(Pick.Picture, Pick.of(files = false, picture = true, " \n"))
        assertEquals(Pick.Picture, Pick.of(files = false, picture = true, null))
        assertEquals("a shared photo's caption", Pick.Picture, Pick.of(files = false, picture = true, "Look at this", shared = true))
        assertEquals(Pick.Files, Pick.of(files = true, picture = false, "two files"))
        assertEquals(Pick.Text, Pick.of(files = false, picture = false, "https://example.com"))
        assertEquals(Pick.Nothing, Pick.of(files = false, picture = false, "  "))
        assertEquals(Pick.Nothing, Pick.of(files = false, picture = false, null))
    }

    @Test
    fun `an address or a path alone says nothing`() {
        for (t in listOf(
            "https://example.com/a?b=c#d", " HTTP://EXAMPLE.COM \n", "www.example.com/x.png", "content://media/external/images/1",
            "file:///sdcard/a.png", "data:image/png;base64,iVBORw0KGgo=", "/sdcard/DCIM/a.png", "~/Pictures/My Cat.png",
            "/Users/me/My Pictures/cat 1.jpeg", "C:\\Users\\me\\My Pictures\\cat.png", "\\\\nas\\photos\\cat.png", "", " ",
        )) assertFalse(t, Pick.saysSomething(t))
        for (t in listOf(
            "Total", "42", "see https://example.com", "https://example.com\nhttps://example.org", "/shrug not a path",
            "/a/b.png\n/a/c.png", "Note: read this", "and/or", "www", "12:30",
        )) assertTrue(t, Pick.saysSomething(t))
    }

    private var saved = ""
    private var clock = 100_000L * (1 + System.nanoTime() % 1_000)
    private var given = ""
    private val latest = Latest(this::saved, this::given) { clock }

    @Test
    fun `a file that isn't a picture doesn't take the clipboard from a text`() {
        val recent = Recent()
        fun comes(id: String, kind: String) = recent.add(org.json.JSONObject().put("id", id).put("kind", kind).put("sha256", id))
        assertFalse(recent.isLastToPaste("a"))
        comes("a", "text"); comes("b", "text"); comes("c", "file"); comes("d", "file")
        assertFalse(recent.isLastToPaste("a"))
        assertTrue(recent.isLastToPaste("b"))
        assertFalse(recent.isLastToPaste("d"))
        comes("e", "image")
        assertFalse(recent.isLastToPaste("b"))
        assertTrue(recent.isLastToPaste("e"))
    }

    @Test
    fun `of two clips that arrive together the newer one ends up on the clipboard`() {
        var newest = "A"
        val mainThread = mutableListOf<Runnable>()
        val clipboard = mutableListOf<String>()
        fun arrives(clip: String) {
            val isNewest = { newest == clip }
            if (latest.take(clip, hub = false, isNewest)) Incoming.onMain(isNewest, mainThread::add) { clipboard += clip }
        }
        // The main thread is busy until both are here.
        arrives("A")
        newest = "B"
        arrives("B")
        mainThread.forEach { it.run() }
        assertEquals(listOf("B"), clipboard)

        // The older one's thread is the slower one.
        mainThread.clear(); clipboard.clear()
        newest = "D"
        arrives("D")
        arrives("C")
        mainThread.forEach { it.run() }
        assertEquals(listOf("D"), clipboard)
        assertEquals("a picture that is on its way waits for this", "D", saved)
    }

    @Test
    fun `a clip copied again elsewhere is applied, whatever this phone sent in between`() {
        assertTrue(latest.take("A", hub = false))
        // While sending C, and once nobody took it.
        latest.sending("C")
        assertTrue(latest.take("A", hub = true))
        latest.sending("C"); latest.notSent("C")
        assertEquals("C can be sent again", "", saved)
        assertTrue(latest.take("A", hub = true))
        // Between peers the same content is always a new copy: the phone's own clipboard may have moved on.
        clock += 11_000
        assertTrue(latest.take("A", hub = false))
    }

    @Test
    fun `two computers that both pass on a hub's clip bring it once`() {
        assertTrue(latest.take("A", hub = false))
        clock += 2_000
        assertFalse(latest.take("A", hub = false))
        // Unless something else came in between.
        latest.sending("C")
        assertTrue(latest.take("A", hub = false))
    }

    @Test
    fun `a clip that the hub and a peer both bring is applied once`() {
        assertTrue(latest.take("A", hub = true))
        assertFalse(latest.take("A", hub = true))
        latest.sending("C")
        assertFalse("what this phone sent comes back", latest.take("C", hub = true))
    }

    @Test
    fun `what this phone alone was given can still go to the others`() {
        latest.comes("A", given = true)
        assertTrue(latest.take("A", hub = false))
        assertTrue("also after a restart", Latest(this::saved, this::given).onlyHere)
        latest.sending("A")
        assertFalse("everyone has it now", latest.onlyHere)
        latest.comes("B", given = true); latest.take("B", hub = false)
        latest.comes("C", given = false); latest.take("C", hub = false)
        assertFalse(latest.onlyHere)
    }

    @Test
    fun `a failed send leaves what arrived meanwhile alone`() {
        latest.sending("C")
        latest.take("B", hub = false)
        latest.notSent("C")
        assertEquals("B", saved)
    }
}
