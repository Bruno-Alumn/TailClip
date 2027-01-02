package io.github.brunoalumn.tailclip

import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.Base64

/**
 * Android's engine against a running `tailclipd` (the Rust engine). scripts/protocol-check.sh
 * starts the daemon and sets the environment; without it, this is skipped.
 */
class PeerCheckTest {
    private val daemon = System.getenv("TAILCLIP_CHECK_PEER").orEmpty()
    private val key = System.getenv("TAILCLIP_CHECK_KEY").orEmpty()

    private fun ask(path: String, body: JSONObject? = null): ByteArray? {
        val c = URL("http://$daemon$path").openConnection() as HttpURLConnection
        c.setRequestProperty("X-TailClip-Key", PeerNode.requestToken(Base64.getUrlDecoder().decode(key)))
        if (body != null) {
            c.doOutput = true
            c.setRequestProperty("Content-Type", "application/json")
            c.outputStream.use { it.write(body.toString().toByteArray()) }
        }
        return if (c.responseCode == 200) c.inputStream.use { it.readBytes() } else null
    }

    @Test fun `text, files and a missed clip go both ways`() {
        assumeTrue("run scripts/protocol-check.sh", daemon.isNotEmpty() && key.isNotEmpty())
        val phone = TestDevice(key, "Kotlin")
        try {
            assertTrue(phone.node.greet(daemon))

            // Android → Rust: text, then a file it fetches by itself.
            assertTrue(phone.node.sendText("from Kotlin, ünïcode ✓"))
            assertEquals("from Kotlin, ünïcode ✓", JSONObject(String(ask("/v1/newest")!!)).getString("text"))
            val data = ByteArray(2_000_000) { (it % 253).toByte() }
            val (sha, reached) = phone.node.sendFile(data.inputStream(), "from kotlin.bin", "application/octet-stream")
            assertTrue(reached)
            until("the daemon has the file") { ask("/v1/blob/$sha")?.contentEquals(data) == true }

            // Rust → Android.
            ask("/local/send", JSONObject().put("text", "from Rust, ünïcode ✓"))
            until("the phone has the text") { phone.text == "from Rust, ünïcode ✓" }
            assertEquals("from Rust, ünïcode ✓", phone.applied.last().getString("text"))
            ask("/local/send", JSONObject().put("text", "bold").put("html", "<b>bold</b>"))
            until("the phone has the formatting") { phone.node.newest?.optString("html") == "<b>bold</b>" }
            assertTrue(phone.node.sendText("italic ü", "<i>italic</i> ü"))
            assertEquals("<i>italic</i> ü", JSONObject(String(ask("/v1/newest")!!)).getString("html"))
            val theirs = File(phone.dir, "from rust.png").apply { writeBytes(data.copyOfRange(1, data.size)) }
            ask("/local/send", JSONObject().put("path", theirs.path))
            until("the phone has the image clip") { phone.node.newest?.optString("name") == "from rust.png" }
            assertEquals("image", phone.node.newest!!.getString("kind"))
            // The first half is here from an earlier try.
            File(phone.blobDir, phone.node.newest!!.getString("sha256") + ".part").writeBytes(theirs.readBytes().copyOf(1_000_000))
            assertArrayEquals(theirs.readBytes(), phone.node.fetchBlob(phone.node.newest!!)?.readBytes())

            // Several files together.
            val folder = File(phone.dir, "Ordner/in").apply { mkdirs() }
            File(folder, "ünten.bin").writeBytes(data.copyOf(300_000))
            ask("/local/send", JSONObject().put("paths", org.json.JSONArray(listOf(theirs.path, folder.parent))))
            until("the phone has the bundle's clip") { phone.node.newest?.optInt("items") == 2 }
            FileBundle.of(phone.node.fetchBlob(phone.node.newest!!)!!)!!.use { bundle ->
                assertEquals(listOf("from rust.png", "Ordner/in/ünten.bin"), bundle.files.map { it.path })
                assertArrayEquals(data.copyOf(300_000), bundle.open(bundle.files[1]).use { it.readBytes() })
            }

            // And from the phone, which the daemon unpacks into its folder.
            val sent = phone.node.sendFiles(listOf("eins.bin", "zwei.bin").map { n -> FileBundle.Source(n) { (n.toByteArray() + data).inputStream() } })!!
            assertTrue(sent.reached)
            val there = File(System.getenv("TAILCLIP_P2P_DIR"), "files")
            until("the daemon has both files") { listOf("eins.bin", "zwei.bin").all { n -> File(there, n).let { it.isFile && it.readBytes().contentEquals(n.toByteArray() + data) } } }

            // For one device alone, both ways. The group goes on with the clip both have.
            val everyones = JSONObject(String(ask("/v1/newest")!!)).getString("id")
            val rust = phone.node.peers.value.values.single().info
            assertTrue(phone.node.sendText("only for Rust", to = rust))
            assertEquals("only for Rust", JSONObject(String(ask("/local/status")!!)).getJSONObject("newest").getString("text"))
            ask("/local/send", JSONObject().put("text", "only for the phone").put("to", "Kotlin"))
            assertEquals("only for the phone", phone.text)
            assertEquals(everyones, JSONObject(String(ask("/v1/newest")!!)).getString("id"))
            val video = data.copyOf(500_000)
            assertTrue(phone.node.sendFile(video.inputStream(), "video.mp4", "video/mp4", rust).second)
            until("the daemon has the file it was given") { ask("/v1/blob/" + PeerNode.sha256Hex(video))?.contentEquals(video) == true }

            // What the phone missed while asleep comes to it, without the phone asking.
            phone.sleep()
            ask("/local/send", JSONObject().put("text", "while the phone slept"))
            assertNotEquals("while the phone slept", phone.text)
            phone.wake()
            until("the missed clip") { phone.text == "while the phone slept" }

            packed(phone)
            along(phone)
        } finally {
            phone.sleep()
            phone.dir.deleteRecursively()
        }
    }

    /** What the daemon says it takes, in its last answer. */
    private fun takes(wire: Relay) = wire.last.second.header("X-TailClip-Accept").orEmpty().split(',').map(String::trim)

    /** Small files that come with their clip. A daemon from before 0.28 sends and gets none that way, and they are fetched. */
    private fun along(phone: TestDevice) = Relay(daemon).use { wire ->
        // From here on the phone wants them, and says so.
        phone.along = 1_000_000
        assertTrue(phone.node.greet(wire.addr))
        val new = "file=1000000" in takes(wire)
        val rust = phone.node.peers.value.values.single { it.info.name == "Rust" }.info
        for (to in listOf(null, rust)) {
            val what = if (to == null) "all" else "one"
            val data = ByteArray(1_000_000).also { java.util.Random(what.hashCode().toLong()).nextBytes(it) }

            // Android → Rust.
            val (sha, reached) = phone.node.sendFile(data.inputStream(), "kotlin $what.png", "image/png", to)
            assertTrue(reached)
            val (asked, answered) = wire.calls.last { it.first.head.startsWith("POST /v1/") }
            assertEquals(200, answered.status)
            assertEquals(if (new) data.size else null, asked.along?.size)
            until("the daemon has the file") { ask("/v1/blob/$sha")?.contentEquals(data) == true }

            // Rust → Android.
            val name = "rust $what.png"
            val theirs = File(phone.dir, name).apply { writeBytes(data.reversedArray()) }
            ask("/local/send", JSONObject().put("path", theirs.path).apply { if (to != null) put("to", "Kotlin") })
            until("the phone has the clip") { phone.applied.lastOrNull()?.optString("name") == name }
            assertEquals(new, name in phone.complete)
            assertArrayEquals(theirs.readBytes(), phone.node.fetchBlob(phone.applied.last())?.readBytes())
        }
    }

    /** What travels packed, and what a hello leaves out. A daemon from before 0.28 does neither, and gets everything plain. */
    private fun packed(phone: TestDevice) = Relay(daemon).use { wire ->
        assertTrue(phone.node.greet(wire.addr))
        val new = "deflate" in takes(wire)
        val long = (1..2_000).joinToString("\n") { "line $it, ünïcode ✓" }
        fun calls(start: String) = wire.calls.filter { it.first.head.startsWith(start) }

        // Android → Rust.
        assertTrue(phone.node.sendText(long, "<b>$long</b>"))
        val sent = calls("POST /v1/clip").single()
        assertEquals(new, sent.first.packed)
        assertEquals(200, sent.second.status)
        JSONObject(String(ask("/v1/newest")!!)).let { assertEquals(listOf(long, "<b>$long</b>"), listOf(it.getString("text"), it.getString("html"))) }

        // Both have it now.
        assertTrue(phone.node.greet(wire.addr))
        val (asked, answered) = calls("GET /v1/hello").last()
        val clip = phone.node.newest!!
        assertEquals("${clip.getLong("stamp")}-${clip.getString("origin")}", asked.header("X-TailClip-Have"))
        val named = answered.json.getJSONObject("newest")
        assertEquals(clip.getString("id"), named.getString("id"))
        assertEquals(new, named.isNull("text") && named.isNull("html"))
        assertEquals(long, phone.text)

        // Rust → Android: sent, and as the answer to a device that has nothing yet.
        ask("/local/send", JSONObject().put("text", "$long from Rust"))
        until("the phone has the long text") { phone.text == "$long from Rust" }
        val other = TestDevice(key, "Newcomer")
        try {
            assertTrue(other.node.greet(wire.addr))
            assertEquals(new, calls("GET /v1/hello").last().second.packed)
            assertEquals("$long from Rust", other.text)
        } finally {
            other.sleep()
            other.dir.deleteRecursively()
        }

        // Files, whole and the second half.
        val log = long.repeat(30).toByteArray()
        val (sha, _) = phone.node.sendFile(log.inputStream(), "from kotlin.log", "text/plain")
        until("the daemon has the log") { ask("/v1/blob/$sha")?.contentEquals(log) == true }
        val theirs = File(phone.dir, "from rust.log").apply { writeBytes(log + 1) }
        ask("/local/send", JSONObject().put("path", theirs.path))
        until("the phone has the log's clip") { phone.node.newest?.optString("name") == "from rust.log" }
        val file = phone.node.newest!!
        for (half in listOf(0, log.size / 2)) {
            phone.node.drop(file.getString("sha256"))
            if (half > 0) File(phone.blobDir, file.getString("sha256") + ".part").writeBytes(log.copyOf(half))
            assertArrayEquals(theirs.readBytes(), phone.node.fetchBlob(file)?.readBytes())
            val got = calls("GET /v1/blob").last().second
            assertEquals(if (half > 0) 206 else 200, got.status)
            assertEquals(new, got.packed)
        }
    }
}
