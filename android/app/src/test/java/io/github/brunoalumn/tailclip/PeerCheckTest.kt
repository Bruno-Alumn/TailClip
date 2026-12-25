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
            val bundle = FileBundle.of(phone.node.fetchBlob(phone.node.newest!!)!!)!!
            assertEquals(listOf("from rust.png", "Ordner/in/ünten.bin"), bundle.files.map { it.path })
            assertArrayEquals(data.copyOf(300_000), bundle.open(bundle.files[1]).use { it.readBytes() })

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
        } finally {
            phone.sleep()
            phone.dir.deleteRecursively()
        }
    }
}
