package io.github.brunoalumn.tailclip

import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.file.Files
import java.security.SecureRandom
import java.util.Base64
import java.util.UUID
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.zip.Deflater
import java.util.zip.Inflater
import kotlin.concurrent.thread

/** A device on 127.0.0.1 that remembers its state in memory, as Prefs does on a phone. */
class TestDevice(override val key: String, override val name: String, private val timeoutMs: Int = 500) : PeerStore {
    override val id = name.lowercase()
    override var clock = 0L
    @Volatile override var newest: String? = null
    override var peers: String? = null
    override var lastApplied: String? = null
    override var removed = emptySet<String>()
    val dir: File = Files.createTempDirectory("tailclip-test").toFile()
    override val blobDir = File(dir, "blobs")
    override fun address(): InetAddress? = InetAddress.getByName("127.0.0.1")
    override var seed: String? = null
    override var along = 0L
        get() { broken?.let { throw it }; return field }
    /** What goes wrong whenever something is asked. */
    @Volatile var broken: Error? = null

    /** What the app was told to put on the clipboard or save. */
    val applied = CopyOnWriteArrayList<JSONObject>()
    /** The names of the images and files that were here by then. */
    val complete = CopyOnWriteArrayList<String>()
    private var port = 0
    lateinit var node: PeerNode

    init { wake() }

    val addr get() = node.me().addr
    val text get() = node.newest?.optString("text")

    /** Starts the node, or starts it again from what was saved, at the same address. */
    fun wake(): TestDevice {
        node = PeerNode(this, port, timeoutMs, onClip = { if (node.blob(it.optString("sha256")) != null) complete += it.getString("name"); applied += it })
        node.listen()
        port = addr.substringAfterLast(':').toInt()
        return this
    }

    fun sleep() = node.stop()
    fun sees(other: TestDevice) = node.peers.value[other.id]?.online == true
}

fun newKey(): String = Base64.getUrlEncoder().withoutPadding().encodeToString(ByteArray(32).also { SecureRandom().nextBytes(it) })

fun until(what: String, done: () -> Boolean) {
    // On a busy computer, that takes a while.
    repeat(600) { if (done()) return; Thread.sleep(50) }
    throw AssertionError("never happened: $what")
}

/** Raw DEFLATE, as packed bodies travel. */
fun deflated(data: ByteArray, level: Int = 6): ByteArray {
    val d = Deflater(level, true).apply { setInput(data); finish() }
    val out = ByteArrayOutputStream()
    val buf = ByteArray(8192)
    while (!d.finished()) out.write(buf, 0, d.deflate(buf))
    return out.toByteArray()
}

fun inflated(data: ByteArray): ByteArray {
    val i = Inflater(true).apply { setInput(data) }
    val out = ByteArrayOutputStream()
    val buf = ByteArray(8192)
    while (!i.finished()) out.write(buf, 0, i.inflate(buf).also { check(it > 0 || i.finished()) { "cut off" } })
    return out.toByteArray()
}

/** A request or an answer as it travelled. */
class Message(raw: ByteArray) {
    private val text = String(raw, Charsets.ISO_8859_1)
    val head = text.substringBefore("\r\n\r\n")
    /** Without the framing, still packed. */
    val body: ByteArray
    val size = raw.size

    init {
        var rest = text.substringAfter("\r\n\r\n", "")
        if (header("Transfer-Encoding") == "chunked") {
            val whole = StringBuilder()
            while (true) {
                // Nothing more, or half a chunk: the one who asked had hung up by then.
                val n = rest.substringBefore("\r\n", "").toIntOrNull(16) ?: break
                rest = rest.substringAfter("\r\n")
                if (n == 0) break
                whole.append(rest.take(n))
                rest = rest.drop(n + 2)
            }
            rest = whole.toString()
        }
        body = rest.toByteArray(Charsets.ISO_8859_1)
    }

    val status get() = head.split(' ')[1].toInt()
    fun header(name: String) = head.lines().find { it.startsWith("$name:", ignoreCase = true) }?.substringAfter(':')?.trim()
    val packed get() = header("X-TailClip-Encoding") == "deflate"
    /** The file after the JSON. */
    val along get() = header("X-TailClip-File")?.let { body.copyOfRange(body.size - it.toInt(), body.size) }
    val json get() = JSONObject(String(if (packed) inflated(body) else body.copyOf(body.size - (along?.size ?: 0))))
}

/** Stands in front of a device, passes everything on, and keeps what was said. */
class Relay(private val to: String) : AutoCloseable {
    private val server = ServerSocket(0, 50, InetAddress.getByName("127.0.0.1"))
    val addr = "127.0.0.1:${server.localPort}"
    private val done = CopyOnWriteArrayList<Pair<Message, Message>>()
    private val open = AtomicInteger()
    /** Every request with its answer. Whoever asked can be done before the connection is. */
    val calls: List<Pair<Message, Message>> get() { until("all is passed on") { open.get() == 0 }; return done }
    val last get() = calls.last()
    fun forget() { calls; done.clear() }

    init {
        thread(isDaemon = true) {
            while (true) {
                val here = try { server.accept() } catch (_: java.io.IOException) { break }
                open.incrementAndGet()
                thread(isDaemon = true) {
                    runCatching {
                        // Linux takes 2.7 MB that nobody reads otherwise: an answer that was hung up on would look whole.
                        here.sendBufferSize = 64 * 1024
                        Socket(to.substringBefore(':'), to.substringAfter(':').toInt()).use { there ->
                            val asked = ByteArrayOutputStream()
                            val asking = thread(isDaemon = true) { runCatching { pass(here, there, asked) } }
                            val answer = ByteArrayOutputStream()
                            // Whoever has all it needs of a packed answer hangs up, maybe before the last bytes of it.
                            runCatching { pass(there, here, answer) }
                            asking.join(1_000)
                            done += Message(asked.toByteArray()) to Message(answer.toByteArray())
                        }
                    }
                    open.decrementAndGet()
                }
            }
        }
    }

    private fun pass(from: Socket, to: Socket, kept: ByteArrayOutputStream) {
        val buf = ByteArray(64 * 1024)
        while (true) {
            val n = from.getInputStream().read(buf)
            if (n < 0) break
            kept.write(buf, 0, n)
            to.getOutputStream().write(buf, 0, n)
        }
        to.shutdownOutput()
    }

    override fun close() = server.close()
}

class PeerNodeTest {
    private val key = newKey()
    private val devices = mutableListOf<TestDevice>()
    private val escaped = CopyOnWriteArrayList<Throwable>()

    private fun device(name: String, key: String = this.key, timeoutMs: Int = 500) = TestDevice(key, name, timeoutMs).also { devices += it }

    /** Two devices that know each other and already share a clip. */
    private fun pair(): Pair<TestDevice, TestDevice> {
        val a = device("A"); val b = device("B")
        assertTrue(a.node.greet(b.addr))
        assertTrue(a.node.sendText("first"))
        assertEquals("first", b.text)
        until("first saved") { a.newest != null && b.newest != null }
        return a to b
    }

    // On a phone, an exception that escapes any thread ends the app.
    @Before fun watch() = Thread.setDefaultUncaughtExceptionHandler { _, e -> escaped += e }

    @After fun cleanUp() {
        devices.forEach { it.sleep(); it.dir.deleteRecursively() }
        assertEquals(emptyList<Throwable>(), escaped)
    }

    @Test fun `the request token matches the other engines`() {
        // The same vector is in core/src/lib.rs and macos/Tests/TailClipTests/ProtocolTests.swift.
        val token = PeerNode.requestToken(ByteArray(32) { it.toByte() })
        assertEquals("641d4c068f0248a04b8c7afd2fff0447a06cd9304daebc8b8cbd9b011a964b90", token)
    }

    @Test fun `a clip missed while asleep is handed over on the next hello`() {
        val (a, b) = pair()
        b.sleep()
        assertFalse(a.node.sendText("while B was asleep"))
        assertFalse(a.sees(b))
        b.wake()
        assertEquals("first", b.text)
        a.node.greet(b.addr)
        assertEquals("while B was asleep", b.text)
        assertEquals("while B was asleep", b.applied.last().getString("text"))
    }

    @Test fun `a device that wakes asks everyone it knows`() {
        val (a, b) = pair()
        b.sleep()
        a.node.sendText("while B was asleep")
        b.wake()
        b.node.catchUp("test")
        until("B caught up") { b.text == "while B was asleep" && b.sees(a) }
        a.sleep()
        b.node.catchUp("test")
        until("B noticed A left") { !b.sees(a) }
    }

    @Test fun `the device a phone joined through is asked until it answers`() {
        val a = device("A"); val b = device("B")
        b.node.sendText("copied on B")
        // B's computer was asleep when A scanned its invite.
        a.seed = b.addr
        b.sleep()
        a.node.catchUp("joined")
        until("A gave up on B for now") { !a.node.greet(a.seed!!) }
        assertEquals(emptySet<String>(), a.node.peers.value.keys)
        b.wake()
        a.node.catchUp("screen on")
        until("A found the device it joined through") { a.sees(b) && a.text == "copied on B" }
        // What it starts from is not news to paste.
        assertEquals(emptyList<JSONObject>(), a.applied)
        // From here on B is a peer like any other.
        b.sleep()
        // Asked again until then: an answer to an earlier hello may still be on its way.
        until("A noticed B left") { a.node.catchUp("screen on"); !a.sees(b) }
    }

    @Test fun `a device that just joined gets no old clip to paste`() {
        val (a, _) = pair()
        val c = device("C")
        a.node.greet(c.addr)
        assertNull(c.node.newest)
        c.node.greet(a.addr)
        assertEquals("first", c.text)
        assertEquals(emptyList<JSONObject>(), c.applied)
    }

    @Test fun `long text arrives and too long is refused before sending`() {
        val (a, b) = pair()
        // Every byte becomes two in JSON: the longest text that must still fit.
        assertTrue(a.node.sendText("\n".repeat(PeerNode.MAX_TEXT)))
        assertEquals(PeerNode.MAX_TEXT, b.text?.length)
        val refused = runCatching { a.node.sendText("é".repeat(PeerNode.MAX_TEXT / 2 + 1)) }
        assertTrue(refused.exceptionOrNull() is PeerNode.TooLarge)
        assertTrue(a.sees(b))
    }

    @Test fun `files survive a restart and come from whoever has them`() {
        val (a, b) = pair()
        val data = ByteArray(3_000_000) { (it % 251).toByte() }
        val (sha, reached) = a.node.sendFile(data.inputStream(), "photo.jpg", "image/jpeg")
        assertTrue(reached)
        val clip = b.applied.last()
        assertEquals("image", clip.getString("kind"))
        assertEquals("photo.jpg", clip.getString("name"))
        assertEquals(data.size.toLong(), clip.getLong("size"))
        assertEquals(sha, clip.getString("sha256"))

        // The sender restarts before anyone fetched the file.
        a.sleep(); a.wake()
        assertArrayEquals(data, b.node.fetchBlob(clip)?.readBytes())

        // The origin goes away; a device that only knows B still gets the file.
        a.sleep()
        val c = device("C")
        c.node.greet(b.addr)
        assertArrayEquals(data, c.node.fetchBlob(clip)?.readBytes())
    }

    @Test fun `a file is fetched once its device is back`() {
        val (a, b) = pair()
        a.node.sendFile("hello".byteInputStream(), "report.pdf", "application/pdf")
        val clip = b.applied.last()
        a.sleep()
        var got: File? = null
        val fetch = thread { got = b.node.fetchBlob(clip, List(20) { 300L }) }
        Thread.sleep(400)
        assertTrue(fetch.isAlive)
        a.wake()
        fetch.join(10_000)
        assertEquals("hello", got?.readText())

        // Without waiting for the next try, if the device says that it is back.
        a.node.sendFile("late".byteInputStream(), "late.pdf", "application/pdf")
        val late = b.applied.last()
        a.sleep()
        val soon = thread { got = b.node.fetchBlob(late, listOf(60_000L)) }
        until("B notices that A is gone") { !b.sees(a) }
        a.wake()
        a.node.greet(b.addr)
        soon.join(20_000)
        assertEquals("late", got?.readText())

        // Not on a network where a file that large isn't wanted, until the phone is on another.
        a.node.sendFile("large".byteInputStream(), "large.pdf", "application/pdf")
        val large = b.applied.last()
        a.sleep()
        var wifi = false
        got = null
        val held = thread { got = b.node.fetchBlob(large, listOf(60_000L)) { wifi } }
        until("B notices that A is gone") { !b.sees(a) }
        a.wake()
        a.node.greet(b.addr)
        Thread.sleep(300)
        assertTrue(held.isAlive && !Busy.now)
        wifi = true
        b.node.stir()
        held.join(20_000)
        assertEquals("large", got?.readText())

        // A newer clip ends the wait for an older file.
        a.node.sendFile("old".byteInputStream(), "old.pdf", "application/pdf")
        val old = b.applied.last()
        a.sleep()
        val started = System.currentTimeMillis()
        got = null
        val ended = thread { got = b.node.fetchBlob(old, listOf(60_000L)) }
        until("B notices that A is gone") { !b.sees(a) }
        b.node.sendText("newer")
        ended.join(20_000)
        assertFalse(ended.isAlive)
        assertNull(got)
        assertTrue(System.currentTimeMillis() - started < 30_000)

        // But not for one that someone asked for.
        a.wake()
        a.node.greet(b.addr)
        a.node.sendFile("asked for".byteInputStream(), "asked for.pdf", "application/pdf")
        val asked = b.applied.last()
        a.sleep()
        val wanted = thread { got = b.node.fetchBlob(asked, listOf(60_000L), asked = true) }
        until("B notices that A is gone") { !b.sees(a) }
        b.node.sendText("newer still")
        a.wake()
        a.node.greet(b.addr)
        wanted.join(20_000)
        assertEquals("asked for", got?.readText())
    }

    /** A device `on` knows that answers one request with `answer`, and hangs up once `enough`. Returns what it was sent. */
    private fun answering(on: TestDevice, answer: ByteArray, enough: () -> Boolean = { true }): () -> String {
        val server = java.net.ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))
        var asked = ""
        val t = thread {
            server.use { it.accept() }.use { s ->
                val input = s.getInputStream().bufferedReader()
                asked = generateSequence { input.readLine()?.ifEmpty { null } }.joinToString("\n")
                s.getOutputStream().write(answer)
                until("enough", enough)
            }
        }
        on.node.peers.value = mapOf("half" to PeerNode.Peer(PeerNode.PeerInfo("half", "Half", "linux", "127.0.0.1:${server.localPort}", ""), true))
        return { t.join(10_000); asked }
    }

    @Test fun `a file that was cut off goes on where it stopped`() {
        val (a, b) = pair()
        val data = ByteArray(6_000_000) { (it % 251).toByte() }
        val half = 3_000_000
        a.node.sendFile(data.inputStream(), "film.mov", "video/quicktime")
        val clip = b.applied.last()
        val sha = clip.getString("sha256")
        val left = File(b.blobDir, "$sha.part")
        fun whole(body: ByteArray) = "HTTP/1.1 200 OK\r\nContent-Length: ${data.size}\r\nConnection: close\r\n\r\n".toByteArray() + body

        // The connection breaks halfway. What came is kept, and the device counts as offline.
        var asked = answering(b, whole(data.copyOf(half))) { b.node.arriving.value == mapOf(sha to 50) }
        assertNull(b.node.fetchBlob(clip))
        assertFalse(asked().contains("Range:"))
        assertArrayEquals(data.copyOf(half), left.readBytes())
        assertEquals(listOf(false), b.node.peers.value.values.map { it.online })
        assertEquals("nothing is on its way any more", emptyMap<String, Int>(), b.node.arriving.value)

        // The phone restarts, and the next device has the rest.
        b.sleep(); b.wake()
        b.node.peers.value = emptyMap()
        b.node.greet(a.addr)
        assertArrayEquals(data, b.node.fetchBlob(clip)?.readBytes())
        assertEquals(listOf(sha), b.blobDir.list()!!.toList())

        // Asked for exactly that; and one that knows no better sends it all.
        val rest = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes $half-${data.size - 1}/${data.size}\r\nContent-Length: ${data.size - half}\r\nConnection: close\r\n\r\n".toByteArray() + data.copyOfRange(half, data.size)
        for ((answer, name) in listOf(rest to "part", whole(data) to "0f.part")) {
            b.node.blob(sha)!!.delete()
            // The second as an app leaves it that is closed in the middle of a download.
            File(b.blobDir, "$sha.$name").apply { writeBytes(data.copyOf(half)); setLastModified(System.currentTimeMillis() - 90_000) }
            asked = answering(b, answer)
            assertArrayEquals(data, b.node.fetchBlob(clip)?.readBytes())
            assertTrue(asked(), asked().contains("Range: bytes=$half-"))
        }

        // What was left isn't the start of this file: it goes, and the next try starts over.
        b.node.blob(sha)!!.delete()
        left.writeBytes(ByteArray(half) { 7 })
        b.node.peers.value = emptyMap()
        b.node.greet(a.addr)
        assertNull(b.node.fetchBlob(clip))
        assertFalse(left.exists())
        assertArrayEquals(data, b.node.fetchBlob(clip)?.readBytes())

        // Other ways to ask get the whole file, and one for more than there is gets nothing.
        for ((range, expected) in listOf("bytes=5999999-" to 206, "bytes=6000000-" to 416, "bytes=18446744073709551615-" to 416, "bytes=18446744073709551616-" to 200,
            "bytes=0-" to 200, "bytes=-5" to 200, "bytes=5-3" to 200, "bytes=1-2,4-5" to 200, "pages=1-" to 200)) {
            val c = java.net.URL("http://${a.addr}/v1/blob/$sha").openConnection() as java.net.HttpURLConnection
            c.setRequestProperty("X-TailClip-Key", PeerNode.requestToken(Base64.getUrlDecoder().decode(key)))
            c.setRequestProperty("Range", range)
            assertEquals(range, expected, c.responseCode)
            c.disconnect()
        }
    }

    /** Each says how far it is, and one that ends says nothing about the other. */
    @Test fun `two large files on their way at once both say how far they are`() {
        val b = device("B")
        val files = listOf(10_000_000, 20_000_000).map { ByteArray(it) }
        val clips = files.map { clipOf(it) }
        val (one, two) = clips.map { it.getString("sha256") }
        Held(b).use { held ->
            val calls = clips.mapIndexed { i, clip ->
                val fetching = thread { b.node.fetchBlob(clip) }
                val (_, s) = held.next()
                s.getOutputStream().write("HTTP/1.1 200 OK\r\nContent-Length: ${files[i].size}\r\nConnection: close\r\n\r\n".toByteArray() + files[i].copyOf(files[i].size / 2))
                until("half of it is here") { b.node.arriving.value[clip.getString("sha256")] == 50 }
                fetching to s
            }
            assertEquals(mapOf(one to 50, two to 50), b.node.arriving.value)
            for ((i, left) in listOf(mapOf(two to 50), emptyMap()).withIndex()) {
                val (fetching, s) = calls[i]
                s.getOutputStream().write(files[i], files[i].size / 2, files[i].size / 2)
                s.close()
                fetching.join(20_000)
                assertEquals(left, b.node.arriving.value)
            }
        }
    }

    @Test fun `a file that lost its end in a power cut is fetched again`() {
        val (a, b) = pair()
        a.node.sendFile("the whole file".byteInputStream(), "a.pdf", "application/pdf")
        val clip = b.applied.last()
        val file = b.node.fetchBlob(clip)!!
        file.writeText("")
        assertEquals("the whole file", b.node.fetchBlob(clip)?.readText())
    }

    /** A device `on` knows. The next request it gets is held until `then`, which gets what was asked and the connection. */
    private inner class Held(on: TestDevice) : AutoCloseable {
        private val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
        val info = PeerNode.PeerInfo("held", "Held", "linux", "127.0.0.1:${server.localPort}")
        init { server.soTimeout = 30_000; on.node.peers.value = mapOf(info.id to PeerNode.Peer(info, true)) }

        fun next(): Pair<String, Socket> {
            val s = server.accept()
            val got = ByteArrayOutputStream()
            fun head() = String(got.toByteArray(), Charsets.ISO_8859_1)
            while ("\r\n\r\n" !in head()) got.write(s.getInputStream().read())
            repeat(head().lines().find { it.startsWith("Content-Length:", ignoreCase = true) }?.substringAfter(':')?.trim()?.toInt() ?: 0) { s.getInputStream().read() }
            return head() to s
        }

        /** Java itself asks once more for what it only gets. None of that is left for `next`. */
        fun hangUpUntil(done: Thread) {
            server.soTimeout = 300
            while (runCatching { server.accept().close() }.isSuccess || done.isAlive) { }
            server.soTimeout = 30_000
        }

        fun isLeftAlone(ms: Int): Boolean { server.soTimeout = ms; return runCatching { server.accept().close() }.isFailure }

        /** What that device says hello with. */
        fun hello(to: TestDevice) = ask(to, "GET /v1/hello", "X-TailClip-Peer: ${Base64.getUrlEncoder().encodeToString(info.json().toString().toByteArray())}")
        override fun close() = server.close()
    }

    private fun clipOf(data: ByteArray) = JSONObject().put("created_at", "").put("id", UUID.randomUUID().toString()).put("origin", "held").put("origin_name", "Held").put("stamp", 1)
        .put("kind", "file").put("name", "f").put("mime", "x/y").put("size", data.size).put("sha256", PeerNode.sha256Hex(data))

    @Test fun `what one fetch goes on with is not taken by another`() {
        val b = device("B")
        val data = some(100_000, 1)
        val half = data.size / 2
        val clip = clipOf(data)
        // Left hours ago.
        File(b.blobDir, "${clip.getString("sha256")}.part").apply { writeBytes(data.copyOf(half)); setLastModified(System.currentTimeMillis() - 7_200_000) }
        Held(b).use { held ->
            val got = CopyOnWriteArrayList<File>()
            fun fetch() = thread { b.node.fetchBlob(clip)?.let { got += it } }
            // The device takes a while to answer, and meanwhile the same file is asked for once more.
            val first = fetch()
            val (rest, one) = held.next()
            assertTrue(rest, "Range: bytes=$half-" in rest)
            val second = fetch()
            val (all, two) = held.next()
            assertFalse("that is taken", "Range:" in all)
            one.use { it.getOutputStream().write(answer("206 Partial Content", data.copyOfRange(half, data.size), "Content-Range: bytes $half-${data.size - 1}/${data.size}")) }
            first.join(20_000)
            assertEquals(1, got.size)
            assertArrayEquals(data, got[0].readBytes())
            two.use { it.getOutputStream().write(answer("200 OK", data)) }
            second.join(20_000)
            assertEquals(2, got.size)
            assertEquals(listOf(clip.getString("sha256")), b.blobDir.list()!!.toList())
        }
    }

    @Test fun `a call that failed is old news once the device was heard from`() {
        val b = device("B")
        Held(b).use { held ->
            for (saysHello in listOf(true, false)) {
                val calls = listOf<Pair<String, () -> Unit>>("push" to { b.node.sendText("hi") }, "catch up" to { b.node.catchUp("test") }, "fetch" to { b.node.fetchBlob(clipOf(some(10, 2))) })
                for ((what, call) in calls) {
                    held.hello(b)
                    val calling = thread { call() }
                    val (_, waiting) = held.next()
                    if (saysHello) held.hello(b)
                    waiting.close()
                    held.hangUpUntil(calling)
                    if (saysHello) Thread.sleep(200) else until("$what: it is gone") { !b.node.peers.value["held"]!!.online }
                    assertEquals(what, saysHello, b.node.peers.value["held"]!!.online)
                }
            }
        }
    }

    @Test fun `running out of memory or stack ends a call and not the app`() {
        val (a, b) = pair()
        // Android's JSON parser, unlike the one here, goes as deep as what it reads. This is asked for in every call.
        for (e in listOf(StackOverflowError(), OutOfMemoryError())) {
            b.broken = e
            assertFalse(a.node.greet(b.addr))
            b.node.catchUp("test")
            until("B's call has ended") { !b.sees(a) }
            assertFalse(b.node.sendText("hi"))
            b.broken = null
            assertTrue(a.node.greet(b.addr))
        }
    }

    @Test fun `an address that isn't one is harmless`() {
        val b = device("B")
        for (bad in listOf("[", "127.0.0.1:99999", "127.0.0.1:99999999999", "127.0.0.1:1/ x", "127.0.0.1:-7", "a b:1", "%:1")) {
            via(b, "bad", bad)
            assertFalse(bad, b.node.greet(bad))
            assertFalse(bad, b.node.sendText("hi"))
            assertNull(bad, b.node.fetchBlob(clipOf(some(10, 4))))
        }
    }

    @Test fun `a hub hears who sent a file, whatever the phone is called`() {
        val (addr, asked) = scripted(answer("200 OK", """{"item":{"id":"1","kind":"file"}}""".toByteArray()))
        Hub("http://$addr", "token", "Büro’s S24").sendFile("hi".byteInputStream(), "a.txt", "text/plain", 2)
        val head = asked.single().head
        // Android turns down a header with anything but ASCII in it, and the call with it.
        assertTrue(head, head.startsWith("POST /api/clip?device=B%C3%BCro%E2%80%99s%20S24 "))
        assertTrue(head, head.all { it.code < 128 } && !head.contains("X-TailClip-Device"))
    }

    @Test fun `what was cleared is gone for the others too`() {
        val a = device("A"); val b = device("B")
        assertTrue(a.node.greet(b.addr))
        fun send(name: String, to: PeerNode.PeerInfo? = null) = a.node.sendFile(name.byteInputStream(), name, "x/y", to).first
        fun put(name: String, minutesAgo: Int = 0) = name.also { File(a.blobDir, it).apply { writeText("x"); setLastModified(System.currentTimeMillis() - minutesAgo * 60_000) } }
        fun status(sha: String) = ask(a, "GET /v1/blob/$sha").status
        val old = send("old")
        // For one device, which may still be about to fetch it.
        val given = send("given", a.node.peers.value["b"]!!.info)
        val newest = send("newest")
        // From before a restart, so it isn't in the list; and one that is about to be sent.
        put("cd".repeat(32), minutesAgo = 2)
        val coming = put("ef".repeat(32))
        // Half of a file that nobody waits for, and one that still arrives.
        put("$old.part")
        val arriving = put("${"ab".repeat(32)}.0123.part")
        assertEquals(listOf(200, 200, 200), listOf(old, given, newest).map(::status))
        a.node.clearRecent()
        assertEquals(listOf("newest"), a.recent)
        assertEquals(listOf(404, 200, 200), listOf(old, given, newest).map(::status))
        assertEquals(setOf(given, newest, coming, arriving), a.files)
    }

    @Test fun `one recent clip can be removed`() {
        val (a, _) = pair()
        fun send(name: String) = a.node.sendFile(name.byteInputStream(), name, "x/y", null).first
        fun status(sha: String) = ask(a, "GET /v1/blob/$sha").status
        val (secret, other) = send("secret") to send("other")
        for (text in listOf("password", "address", "newest")) a.node.sendText(text)
        fun sha(text: String) = a.node.recent.clips.first { it.optString("text") == text }.optString("sha256")
        assertTrue(a.node.recent.pin(sha("address"), true))
        for (stays in listOf(sha("newest"), sha("address"), "ab".repeat(32))) assertFalse(a.node.removeRecent(stays))
        for (gone in listOf(sha("password"), secret)) {
            assertTrue(a.node.removeRecent(gone))
            assertFalse("it is gone already", a.node.removeRecent(gone))
        }
        assertEquals(listOf("newest", "address", "other", "first"), a.recent)
        assertEquals(listOf(404, 200), listOf(secret, other).map(::status))
        assertEquals(setOf(other), a.files)
        // Unpinned, it can go. Sent again, a clip is back.
        val address = sha("address")
        assertTrue(a.node.recent.pin(address, false) && a.node.removeRecent(address))
        a.node.sendText("password")
        assertEquals(listOf("password", "newest", "other", "first"), a.recent)
    }

    @Test fun `a clip that is removed while its file comes stays away`() {
        val b = device("B")
        val data = some(300_000, 3)
        Held(b).use { held ->
            // Whether the rest comes, or the device that has the file is waited for.
            for (waits in listOf(false, true)) {
                val clip = clipOf(data).put("id", "f$waits").put("stamp", System.currentTimeMillis() + 1)
                b.node.recent.add(clip)
                b.node.recent.add(JSONObject().put("id", "n$waits").put("kind", "text").put("text", "newer").put("sha256", PeerNode.sha256Hex("newer".toByteArray())))
                var got: File? = File("nothing yet")
                val coming = thread { got = if (waits) b.node.fetchBlob(clip, listOf(60_000L), asked = true) else b.node.fetchBlob(clip) }
                val (head, s) = held.next()
                assertTrue(head, "/v1/blob/" in head)
                val all = answer("200 OK", data)
                if (waits) s.use { it.getOutputStream().write(answer("404 Not Found", ByteArray(0))) } else s.getOutputStream().run { write(all, 0, 100_000); flush() }
                Thread.sleep(300)
                assertTrue(b.node.removeRecent(clip.optString("sha256")))
                if (!waits) runCatching { s.getOutputStream().write(all, 100_000, all.size - 100_000) }
                coming.join(10_000)
                assertFalse("it still waits", coming.isAlive)
                s.close()
                assertNull(got)
                assertEquals(emptyList<String>(), b.blobDir.list().orEmpty().toList())
            }
        }
    }

    @Test fun `a clip that was removed is not fetched or sent again`() {
        val (a, b) = pair()
        a.node.sendFile("photo".byteInputStream(), "photo.png", "image/png")
        val photo = a.node.newest!!
        val sha = photo.getString("sha256")
        a.node.sendText("newer")
        // Removed while it is read once more, from Downloads.
        val read = object : java.io.ByteArrayInputStream("photo".toByteArray()) {
            override fun read(to: ByteArray, off: Int, len: Int) = super.read(to, off, len).also { if (it < 0) assertTrue(a.node.removeRecent(sha)) }
        }
        assertEquals(sha to false, a.node.sendFile(read, "photo.png", "image/png", again = sha))
        assertNull(a.node.blob(sha))
        // Or just before that, though its bytes are at hand.
        File(a.blobDir, sha).writeText("photo")
        assertNull(a.node.sendAgain(photo))
        assertNull(a.node.fetchBlob(photo, listOf(60_000L), asked = true))
        assertEquals(listOf("newer", "first"), a.recent)
        assertEquals("newer", b.text)
        // B still has it in its list.
        assertEquals(sha to true, b.node.sendFile("photo".byteInputStream(), "photo.png", "image/png", again = sha))
        assertEquals("photo.png", a.applied.last().getString("name"))
        // Or after that, just before the others are told. A text neither.
        assertTrue(a.node.sendText("newest"))
        assertEquals(sha to false, a.node.sendFile("photo".byteInputStream(), "photo.png", "image/png", again = sha) { assertTrue(a.node.removeRecent(it)) })
        assertNull(a.node.blob(sha))
        val text = a.node.recent.clips.first { it.optString("text") == "newer" }
        assertTrue(a.node.removeRecent(text.getString("sha256")))
        assertEquals(false, a.node.sendAgain(text))
        assertEquals(listOf("newest", "first"), a.recent)
        assertEquals("newest", b.text)
        assertEquals(true, a.node.sendAgain(a.node.recent.clips.last()))
        assertEquals("first", b.text)
    }

    @Test fun `what was saved is held again without asking another device`() {
        val a = device("A")
        fun saved(vararg files: Pair<String, String>, read: () -> Unit = {}) = files.map { (name, bytes) -> FileBundle.Source(name) { read(); bytes.byteInputStream() } }
        val sea = arrayOf("sea.jpg" to "sea", "sky.jpg" to "sky")
        a.node.sendFile("photo".byteInputStream(), "photo.png", "image/png")
        a.node.sendFiles(saved(*sea))
        val (together, alone) = a.node.recent.clips
        a.node.sendText("newer")
        // The name it got there doesn't matter, unless it was packed with others.
        for ((clip, there, edited) in listOf(Triple(alone, arrayOf("photo (1).png" to "photo"), "photo.png" to "phot0"), Triple(together, sea, "sea.jpg" to "see"))) {
            val sha = clip.getString("sha256")
            // Its place was taken by newer ones.
            assertTrue(a.node.blob(sha)!!.delete())
            assertFalse(a.node.holdAgain(clip, emptyList()))
            assertFalse(a.node.holdAgain(clip, saved(edited, *there.drop(1).toTypedArray())))
            assertFalse(a.node.holdAgain(clip, saved(*there) { throw FileBundle.Unreadable() }))
            assertNull(a.node.blob(sha))
            assertTrue(a.node.holdAgain(clip, saved(*there)))
            assertEquals(sha, PeerNode.sha256Hex(a.node.blob(sha)!!.readBytes()))
            assertTrue("it is there", a.node.holdAgain(clip, emptyList()))
            // Taken off the list while it is read, it isn't.
            assertTrue(a.node.blob(sha)!!.delete())
            assertFalse(a.node.holdAgain(clip, saved(*there) { a.node.removeRecent(sha) }))
        }
        assertEquals(listOf("newer"), a.recent)
        assertEquals(emptyList<String>(), a.blobDir.list()!!.toList())
    }

    @Test fun `nothing of the group stays after leaving it`() {
        val b = device("B")
        val data = some(100_000, 3)
        b.node.sendFile("mine".byteInputStream(), "mine.pdf", "application/pdf")
        Held(b).use { held ->
            var got: File? = null
            val coming = thread { got = runCatching { b.node.fetchBlob(clipOf(data)) }.getOrNull() }
            val (_, file) = held.next()
            val greeting = thread { b.node.greet(held.info.addr) }
            val (_, hello) = held.next()
            assertEquals(1, b.blobDir.list()!!.size)
            b.node.leave()
            assertEquals(emptyList<String>(), b.blobDir.list()!!.toList())
            // As Prefs does.
            b.peers = null; b.newest = null; b.clock = 0
            // Nor does what was on its way.
            file.use { it.getOutputStream().write(answer("200 OK", data)) }
            hello.use { it.getOutputStream().write(answer("200 OK", JSONObject().put("me", held.info.json()).put("clock", 99).put("newest", clipOf(data)).put("peers", JSONArray()).toString().toByteArray())) }
            coming.join(20_000)
            greeting.join(20_000)
            assertNull(got)
            assertEquals(emptyList<String>(), b.blobDir.list()!!.toList())
            // Nor is anything sent that was still being read, or was next.
            assertFalse(b.node.sendFile("late".byteInputStream(), "late.pdf", "application/pdf").second)
            assertFalse(b.node.sendText("late"))
            assertFalse(b.node.greet(held.info.addr))
            assertTrue(held.isLeftAlone(300))
            assertEquals(emptyList<String>(), b.blobDir.list()!!.toList())
            assertEquals(listOf("mine.pdf"), b.node.recent.clips.map { it.optString("name") })
            assertNull("its devices", b.peers)
            assertNull(b.newest)
            assertEquals(0L, b.clock)
        }
    }

    @Test fun `wrong bytes and hashes that aren't one are never kept`() {
        val (a, b) = pair()
        a.node.sendFile("hello".byteInputStream(), "report.pdf", "application/pdf")
        val clip = b.applied.last()
        val before = b.dir.walk().toList()
        assertNull(b.node.fetchBlob(JSONObject(clip.toString()).put("sha256", "../../escaped")))
        assertNull(b.node.fetchBlob(JSONObject(clip.toString()).put("size", 4)))
        a.node.blob(clip.getString("sha256"))!!.writeText("jello")
        assertNull(b.node.fetchBlob(clip))
        assertEquals(before, b.dir.walk().toList())
        assertNull(a.node.blob("../state"))
    }

    @Test fun `old files are cleared out but not an album being shared`() {
        val (a, _) = pair()
        fun kept() = a.blobDir.listFiles()!!.size
        repeat(8) { a.node.sendFile("photo $it".byteInputStream(), "$it.jpg", "image/jpeg") }
        assertEquals(8, kept())
        a.blobDir.listFiles()!!.forEach { it.setLastModified(System.currentTimeMillis() - 3_600_000) }
        a.node.sendFile("another".byteInputStream(), "x.jpg", "image/jpeg")
        assertEquals(5, kept())

        // What a device that was away until now asks for is still here, whatever was fetched since.
        val newest = a.node.newest!!.getString("sha256")
        a.blobDir.listFiles()!!.forEach { it.setLastModified(System.currentTimeMillis() - 7_200_000) }
        repeat(6) { i -> File(a.blobDir, "$i".repeat(64)).apply { writeText("x"); setLastModified(System.currentTimeMillis() - 3_600_000) } }
        val c = clipOf("older".toByteArray())
        Held(a).use { held ->
            val fetching = thread { a.node.fetchBlob(c) }
            held.next().second.use { it.getOutputStream().write("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nolder".toByteArray()) }
            fetching.join(20_000)
        }
        assertNotNull(a.node.blob(c.getString("sha256")))
        assertNotNull(a.node.blob(newest))
    }

    private val TestDevice.recent get() = node.recent.clips.map { it.optString("text").ifEmpty { it.optString("name") } }

    @Test fun `recent clips are the last fifty, sent or received, each once`() {
        val (a, b) = pair()
        b.node.sendText("from B")
        a.node.sendFile("hello".byteInputStream(), "report.pdf", "application/pdf")
        a.node.sendText("first")
        val all = listOf("first", "report.pdf", "from B")
        assertEquals(all, a.recent)
        assertEquals(all, b.recent)
        repeat(52) { a.node.sendText("text $it") }
        assertEquals((51 downTo 2).map { "text $it" }, b.recent)
        b.node.recent.clear()
        assertEquals(listOf("text 51"), b.recent)

        // A phone that starts again, or has just joined, begins with the newest.
        a.sleep(); a.wake()
        assertEquals(listOf("text 51"), a.recent)
        val c = device("C")
        c.node.greet(a.addr)
        assertEquals(listOf("text 51"), c.recent)
    }

    @Test fun `a pinned text stays above the others until it is taken off`() {
        fun clip(text: String) = JSONObject().put("id", UUID.randomUUID().toString()).put("kind", "text").put("text", text).put("sha256", text)
        val r = Recent()
        fun texts() = r.clips.map { it.getString("text") }
        for (t in listOf("address", "one", "reply", "two")) r.add(clip(t))
        assertTrue(r.pin("address", true) && r.pin("reply", true))
        assertEquals(listOf("two", "address", "reply", "one"), texts())
        // Copied again it is the newest, and back in its place after the next copy.
        r.add(clip("reply"))
        assertEquals(listOf("reply", "address", "two", "one"), texts())
        r.add(clip("three"))
        assertEquals(listOf("three", "address", "reply", "two", "one"), texts())
        r.clear()
        repeat(60) { r.add(clip("later $it")) }
        assertEquals(listOf("later 59", "address", "reply"), texts().take(3))
        // After a restart, and off the list again.
        val again = Recent().apply { restore(r.pinned); add(clip("newest")) }
        assertTrue(again.pin("address", false))
        assertEquals(listOf("newest", "reply", "address"), again.clips.map { it.getString("text") })
        // Only texts, not too long, and not too many.
        r.add(clip("x".repeat(Recent.MAX_PINNED_BYTES + 1)))
        assertFalse(r.pin(r.clips[0].getString("sha256"), true))
        r.add(clip("photo").put("kind", "image"))
        assertFalse(r.pin("photo", true))
        repeat(Recent.MAX_PINNED) { r.add(clip("p$it")); assertEquals(it < Recent.MAX_PINNED - 2, r.pin("p$it", true)) }
    }

    @Test fun `recent texts share four megabytes and the newest always stays`() {
        val a = device("A")
        fun send(c: Char, mb: Int) = a.node.sendText(c.toString().repeat(mb * 1_000_000))
        fun kept() = a.recent.joinToString("") { it.take(1) }
        send('1', 1); send('2', 2); send('3', 1)
        assertEquals("321", kept())
        a.node.sendFile("x".byteInputStream(), "file", "application/pdf")
        send('4', 1)
        assertEquals("4f32", kept())
        send('5', 7)
        assertEquals("5f", kept())
        send('6', 1)
        assertEquals("6f", kept())
    }

    @Test fun `formatting goes along, also when an earlier clip is copied again`() {
        val (a, b) = pair()
        a.node.sendText("bold", "<b>bold</b>")
        assertEquals("<b>bold</b>", b.applied.last().toClip(b.id).html)
        a.node.sendText("plain", "")
        assertNull(b.applied.last().toClip(b.id).html)
        b.node.sendAgain(b.node.recent.clips[1])
        assertEquals("<b>bold</b>", a.applied.last().toClip(a.id).html)
        // Too much of it: the text alone, which is what matters.
        a.node.sendText("short", "x".repeat(PeerNode.MAX_HTML + 1))
        assertEquals("short", b.text)
        assertNull(b.node.newest!!.toClip(b.id).html)
        a.node.sendText("x".repeat(PeerNode.MAX_RICH_TEXT + 1), "<b>x</b>")
        assertNull(b.node.newest!!.toClip(b.id).html)
    }

    @Test fun `an earlier clip copied again is the newest everywhere`() {
        val (a, b) = pair()
        b.node.sendFile("hello".byteInputStream(), "photo.png", "image/png")
        b.node.sendText("second")
        val photo = a.node.recent.clips[1]
        assertNull(a.node.blob(photo.getString("sha256")))
        assertEquals(true, a.node.sendAgain(a.node.recent.clips[2]))
        assertEquals(listOf("first", "second", "photo.png"), b.recent)
        assertEquals("first", b.applied.last().getString("text"))
        // The picture comes from B, and goes out as A's.
        assertEquals(true, a.node.sendAgain(photo))
        val again = b.applied.last()
        for (k in listOf("kind", "name", "mime", "size", "sha256")) assertEquals(photo.get(k), again.get(k))
        assertEquals(a.id, again.getString("origin"))
        assertEquals(listOf("photo.png", "first", "second"), a.recent)

        // Nobody has the file any more: nothing changes.
        b.node.sendFile("gone".byteInputStream(), "gone.pdf", "application/pdf")
        b.node.blob(b.node.newest!!.getString("sha256"))!!.delete()
        b.node.sendText("last")
        assertNull(a.node.sendAgain(a.node.recent.clips[1]))
        assertEquals("last", a.text)
        assertEquals("last", b.text)
    }

    @Test fun `the same content copied again is news to the others, and nobody's own clip comes back`() {
        val (a, b) = pair()
        b.node.sendText("A")
        b.sleep()
        assertFalse(a.node.sendText("C"))
        b.wake()
        b.node.catchUp("test")
        until("B has C") { b.text == "C" }
        b.node.sendText("A")
        assertEquals(listOf("A", "A"), a.applied.map { it.getString("text") })
        val before = a.applied.size
        a.node.greet(b.addr); b.node.greet(a.addr); a.node.sendText("mine"); a.node.greet(b.addr)
        assertEquals(before, a.applied.size)
    }

    @Test fun `a clip given to one device stays there and the group goes on`() {
        val (a, b) = pair()
        val c = device("C")
        assertTrue(c.node.greet(b.addr))
        until("A knows C") { a.node.greet(b.addr); a.node.peers.value["c"] != null }
        val toB = a.node.peers.value["b"]!!.info
        assertTrue(a.node.sendText("for B", "<b>for B</b>", toB))
        assertEquals("for B", b.text)
        assertEquals(listOf("for B", "b"), b.applied.last().let { listOf(it.getString("text"), it.getString("to")) })
        // The sender goes on as if nothing had happened, and nobody hears of it from B.
        assertEquals("first", a.text)
        assertEquals(listOf("first"), a.node.recent.clips.map { it.getString("text") })
        c.node.greet(b.addr)
        assertEquals("first", c.text)
        assertEquals("first", JSONObject(b.newest!!).getString("text"))

        // A file comes from the sender.
        val data = ByteArray(200_000) { it.toByte() }
        assertTrue(a.node.sendFile(data.inputStream(), "a.bin", "application/octet-stream", toB).second)
        assertArrayEquals(data, b.node.fetchBlob(b.node.newest!!)?.readBytes())

        // One the group got before that is taken, and doesn't replace what B was given.
        val before = JSONObject(b.newest!!).put("id", "x").put("stamp", b.node.newest!!.getLong("stamp") - 1).put("text", "before").put("sha256", "x")
        assertTrue(b.node.accept(before, "received"))
        assertEquals("a.bin", b.node.newest!!.getString("name"))
        assertEquals(listOf("a.bin", "before"), b.node.recent.clips.take(2).map { it.optStringOrNull("text") ?: it.getString("name") })
        until("before saved") { b.newest?.let { JSONObject(it).optString("text") } == "before" }
        assertEquals("before", JSONObject(b.newest!!).getString("text"))

        // The next copy anywhere takes over.
        assertTrue(a.node.sendText("for all"))
        until("B has it too, not only C") { b.text == "for all" }
        b.sleep()
        assertFalse(a.node.sendText("gone", to = toB))
        assertEquals("for all", a.text)
    }

    @Test fun `the share sheet offers devices that can take something for themselves`() {
        fun peer(name: String, platform: String, version: String) = PeerNode.PeerInfo(name.lowercase(), name, platform, "100.64.0.1:8788", version)
        val all = listOf(peer("Tablet", "android", "0.22.0"), peer("Old PC", "windows", "0.21.0"), peer("office", "linux", "0.23.1"), peer("New", "macos", ""), peer("Mac", "macos", "1.0.0"))
        assertEquals(listOf("Mac", "office", "Tablet"), ShareTargets.pick(all).map { it.name })
        assertEquals("a device that moves is the same target", ShareTargets.pick(all), ShareTargets.pick(all.map { it.copy(addr = "100.64.0.2:8788") }))
    }

    @Test fun `an answer that comes after leaving the group brings nothing back`() {
        val (a, b) = pair()
        b.node.sendText("late")
        val late = b.node.newest!!
        a.sleep()
        a.newest = null
        a.node.recent.forget()
        assertFalse(a.node.accept(JSONObject(late.toString()).put("stamp", Long.MAX_VALUE), "caught up from B"))
        assertNull(a.newest)
        assertEquals(emptyList<String>(), a.recent)
    }

    @Test fun `sending is done once one device has it, whoever else is slow`() {
        val (a, b) = pair()
        // It takes the connection and never answers, like a computer that just went to sleep.
        java.net.ServerSocket(0, 8, InetAddress.getByName("127.0.0.1")).use { silent ->
            val c = PeerNode.PeerInfo("c", "C", "linux", "127.0.0.1:${silent.localPort}")
            b.peers = JSONArray(listOf(a.node.me().json(), c.json())).toString()
            b.sleep(); b.wake()
            val started = System.nanoTime()
            assertTrue(b.node.sendText("quick"))
            assertTrue((System.nanoTime() - started) / 1_000_000 < 2_000)
            assertEquals("quick", a.text)
        }
    }

    @Test fun `restarting listens again at once`() {
        val (a, b) = pair()
        repeat(100) { a.sleep(); a.wake(); assertTrue("restart $it", b.node.greet(a.addr)) }
    }

    @Test fun `a phone is not its own peer`() {
        val (a, b) = pair()
        // Another TailClip that ran at this address before, known from back then.
        val old = PeerNode.PeerInfo("old", "Old", "android", a.addr)
        a.peers = JSONArray(listOf(b.node.me().json(), old.json())).toString()
        a.sleep(); a.wake()
        assertEquals(setOf("b"), a.node.peers.value.keys)
        assertFalse(a.peers!!.contains("old"))
    }

    /** B has moved, and C is where it was. D hasn't heard of that, and names B's old address. */
    @Test fun `old news doesn't put two devices at one address`() {
        val (a, b) = pair()
        val c = device("C")
        assertTrue(a.node.greet(c.addr))
        val news = JSONObject().put("me", PeerNode.PeerInfo("d", "D", "linux", "").json()).put("clock", 0).put("newest", JSONObject.NULL)
            .put("peers", JSONArray(listOf(PeerNode.PeerInfo("b", "B", "android", c.addr).json())))
        assertTrue(a.node.greet(scripted(answer("200 OK", news.toString().toByteArray())).first))
        assertEquals(b.addr, a.node.peers.value["b"]?.info?.addr)
        assertEquals(c.addr, a.node.peers.value["c"]?.info?.addr)
    }

    @Test fun `a clock at its end stays there`() {
        val a = device("A")
        fun text(id: String, stamp: Long) = JSONObject().put("created_at", "").put("id", id).put("origin", "z").put("origin_name", "Z").put("stamp", stamp).put("kind", "text").put("text", id).put("size", 5).put("sha256", id)
        for (c in listOf(text("last", Long.MAX_VALUE), text("later", 5))) assertEquals(200, ask(a, "POST /v1/give", body = c.toString().toByteArray()).status)
        assertEquals("later", a.text)
        assertEquals(Long.MAX_VALUE, a.clock)
        a.node.sendText("mine")
        assertEquals(Long.MAX_VALUE, a.clock)
    }

    @Test fun `a removed device comes back only by itself`() {
        val (a, b) = pair()
        val c = device("C")
        assertTrue(c.node.greet(a.addr) && c.node.greet(b.addr))
        a.node.remove("b")
        assertTrue("it is online", a.sees(b))
        b.sleep()
        a.node.catchUp("test")
        until("A notices that B is gone") { !a.sees(b) }
        a.node.remove("b")
        assertEquals(setOf("c"), a.node.peers.value.keys)
        // C still names it.
        assertTrue(a.node.greet(c.addr))
        a.sleep(); a.wake()
        assertTrue(a.node.greet(c.addr))
        assertEquals(setOf("c"), a.node.peers.value.keys)
        b.wake()
        assertTrue(b.node.greet(a.addr))
        assertTrue(a.sees(b))
        assertEquals(emptySet<String>(), a.removed)
    }

    @Test fun `saved state that makes no sense doesn't stop the phone`() {
        val (a, b) = pair()
        a.sleep()
        a.peers = """[7, "x", {}, {"name": "nobody"}, ${b.node.me().json()}]"""
        a.newest = "{\"id\": "
        a.wake()
        assertEquals(setOf("b"), a.node.peers.value.keys)
        assertNull(a.node.newest)
        a.node.catchUp("test")
        until("A is back in step") { a.sees(b) && a.text == "first" }
        a.sleep()
        a.peers = "nothing like a list"
        a.wake()
        assertEquals(emptySet<String>(), a.node.peers.value.keys)
    }

    @Test fun `a key that 0_4_1 saved with stray characters still opens the group`() {
        val a = device("A")
        // Its decoder skipped what isn't base64, so a pasted invite could leave these behind.
        val b = device("B", key.take(10) + " \n" + key.drop(10) + "=")
        assertTrue(b.node.greet(a.addr))
        assertTrue(a.sees(b))
    }

    @Test fun `a proxy set on the phone is not asked the way to a peer`() {
        val names = listOf("http.proxyHost", "http.proxyPort", "http.nonProxyHosts")
        val before = names.associateWith { System.getProperty(it) }
        try {
            // Nothing listens there, as with a Wi-Fi proxy that can't see the tailnet.
            System.setProperty("http.proxyHost", "127.0.0.1")
            System.setProperty("http.proxyPort", "9")
            System.setProperty("http.nonProxyHosts", "")
            val (a, b) = pair()
            a.node.sendFile("hello".byteInputStream(), "report.pdf", "application/pdf")
            assertEquals("hello", b.node.fetchBlob(b.applied.last())?.readText())
        } finally {
            before.forEach { (name, value) -> if (value == null) System.clearProperty(name) else System.setProperty(name, value) }
        }
    }

    /** The same addresses are in core/src/lib.rs and TailnetTests.swift. */
    @Test fun `only a Tailscale address and a port is another device's`() {
        for (good in listOf("100.64.0.1:8788", "100.127.255.254:1", "100.100.1.2:65535", "127.0.0.1:8788", "127.0.0.2:9")) assertTrue(good, PeerNode.isPeerAddress(good))
        for (bad in listOf(
            "", ":", "100.64.0.1", "100.64.0.1:", "100.64.0.1:0", "100.64.0.1:65536", "100.64.0.1:+80", "100.64.0.1:-7", "100.64.0.1:08788", "100.64.0.1:8788 ",
            " 100.64.0.1:8788", "100.64.0.1:8788\n", "100.64.0.1:٨٧٨٨", "100.64.0.+1:8788", "100.64.0.01:8788", "100.64.1:8788", "100.64.0.1.1:8788", "100.64.0.256:8788",
            "100.64.0.1:8788@example.com", "100.64.0.1:8788/x", "100.64.0.1:8788?x", "100.64.0.1:8788#x", "100.64.0.1:80:80", "a@100.64.0.1:8788",
            "example.com:8788", "phone.tail1234.ts.net:8788", "localhost:8788", "192.168.1.9:8788", "10.0.0.5:8788", "8.8.8.8:80", "0.0.0.0:8788", "169.254.169.254:80",
            "100.63.255.255:8788", "100.128.0.1:8788", "[::1]:8788", "[fd7a:115c:a1e0::2]:8788", "1681915905:8788", "0x64.64.0.1:8788",
        )) assertFalse(bad, PeerNode.isPeerAddress(bad))
    }

    @Test fun `nothing is sent to a Tailscale address over another network`() {
        fun ip(s: String) = InetAddress.getByName(s).address
        val peer = "100.64.0.2:8788"
        val me = { ip("100.64.0.1") }
        // Tailscale is up: the call leaves from the phone's Tailscale address.
        assertTrue(PeerNode.staysInside(peer, me) { ip("100.64.0.1") })
        // Tailscale is off, or the device left the tailnet: it would leave by Wi-Fi, or by a
        // mobile network, which can use the same range.
        for (other in listOf("192.168.1.20", "10.0.0.5", "100.128.0.1", "100.100.1.1")) {
            assertFalse(other, PeerNode.staysInside(peer, me) { ip(other) })
            assertFalse(other, PeerNode.staysInside(peer, { null }) { ip(other) })
        }
        // No network at all: the call fails by itself. Tests on this computer never ask.
        assertTrue(PeerNode.staysInside(peer, me) { null })
        assertTrue(PeerNode.staysInside("127.0.0.1:8788", me) { throw AssertionError("asked") })
        assertTrue(PeerNode.staysInside("not an address", me) { throw AssertionError("asked") })
    }

    @Test fun `a hub is only called through Tailscale if that is where it is`() {
        fun ip(s: String) = InetAddress.getByName(s)
        fun stays(host: String, vararg found: String, me: String?, from: String?) =
            Hub.staysInside(host, found.map(::ip), { me?.let { ip(it).address } }) { from?.let { ip(it).address } }
        for (host in listOf("100.64.0.9", "hub", "hub.tail1234.ts.net", "HUB.tail1234.TS.net.")) {
            assertTrue(host, stays(host, "100.64.0.9", me = "100.64.0.1", from = "100.64.0.1"))
            assertFalse(host, stays(host, "100.64.0.9", me = null, from = "192.168.1.20"))
        }
        assertTrue(stays("hub.tail1234.ts.net", "100.64.0.9", "fd7a:115c:a1e0::9", me = "100.64.0.1", from = "100.64.0.1"))
        assertFalse(stays("[fd7a:115c:a1e0::9]", "fd7a:115c:a1e0::9", me = null, from = null))
        // A name of Tailscale's that leads somewhere else is not that hub.
        assertFalse(stays("hub.tail1234.ts.net", "192.168.1.5", me = "100.64.0.1", from = "100.64.0.1"))
        assertFalse(stays("hub.tail1234.ts.net.", "100.64.0.9", "203.0.113.5", me = "100.64.0.1", from = "100.64.0.1"))
        // On the home network it is called as ever.
        assertTrue(stays("192.168.1.5", "192.168.1.5", me = null, from = "192.168.1.20"))
        assertFalse(stays("nowhere", me = "100.64.0.1", from = "100.64.0.1"))
    }

    @Test fun `a hub's token goes nowhere else`() {
        val (elsewhere, asked) = scripted(answer("200 OK", "{}".toByteArray()))
        val (hub, _) = scripted(answer("302 Found", ByteArray(0), "Location: http://$elsewhere/"))
        assertEquals(302, (runCatching { Hub("http://$hub", "token", "Phone").info() }.exceptionOrNull() as HubError).status)
        assertEquals(0, asked.size)
    }

    @Test fun `a device outside the group gets nothing`() {
        val (a, _) = pair()
        val stranger = device("Stranger", newKey())
        assertFalse(stranger.node.greet(a.addr))
        assertNull(stranger.node.newest)
        assertNull(a.node.peers.value[stranger.id])
    }

    @Test fun `broken connections don't take the app down`() {
        val (a, b) = pair()
        val port = a.addr.substringAfterLast(':').toInt()
        val token = PeerNode.requestToken(Base64.getUrlDecoder().decode(key))
        /** The status line a raw request gets, or null if the connection is just closed. */
        fun raw(request: String): String? = Socket("127.0.0.1", port).use { s ->
            s.soTimeout = 5_000
            s.getOutputStream().write(request.toByteArray())
            runCatching { s.getInputStream().bufferedReader().readLine() }.getOrNull()
        }
        Socket("127.0.0.1", port).use { it.setSoLinger(true, 0) }
        assertNull(raw(""))
        assertNull(raw("\u0000\u0001nonsense"))
        assertNull(raw("GET /v1/hello HTTP/1.1\r\n" + (0..200).joinToString("") { "X-$it: x\r\n" } + "\r\n"))
        assertEquals("HTTP/1.1 401 Unauthorized", raw("POST /v1/clip HTTP/1.1\r\nContent-Length: 2000000000\r\n\r\n"))
        val auth = "X-TailClip-Key: $token\r\nX-TailClip-Peer: %%%\r\n"
        assertEquals("HTTP/1.1 413 Content Too Large", raw("POST /v1/clip HTTP/1.1\r\n${auth}Content-Length: 2000000000\r\n\r\n"))
        assertEquals("HTTP/1.1 413 Content Too Large", raw("POST /v1/clip HTTP/1.1\r\n${auth}Content-Length: -5\r\n\r\n"))
        for (bad in listOf("x", "", "99999999999999999999")) assertEquals("HTTP/1.1 400 Bad Request", raw("POST /v1/clip HTTP/1.1\r\n${auth}Content-Length: $bad\r\n\r\n"))
        assertNull(raw("POST /v1/clip HTTP/1.1\r\n${auth}Content-Length: 50\r\n\r\n{\"id\":"))
        assertEquals("HTTP/1.1 400 Bad Request", raw("POST /v1/clip HTTP/1.1\r\n${auth}Content-Length: 6\r\n\r\n{\"id\":"))
        assertEquals("HTTP/1.1 404 Not Found", raw("GET /v1/blob/../../state HTTP/1.1\r\n$auth\r\n"))
        assertEquals("first", a.text)
        assertTrue(b.node.sendText("still there"))
        assertEquals("still there", a.text)
    }

    @Test fun `the same node can listen again after its socket closed`() {
        val (a, b) = pair()
        a.sleep(); a.wake()
        a.sleep()
        assertFalse(b.node.greet(a.addr))
        a.node.listen()
        assertTrue(b.node.greet(a.addr))
    }

    @Test fun `a peer keeps the version it told us`() {
        val (a, b) = pair()
        assertEquals(BuildConfig.VERSION_NAME, a.node.peers.value[b.id]?.info?.version)
        a.node.sendText("again")
        assertEquals(BuildConfig.VERSION_NAME, a.node.peers.value[b.id]?.info?.version)
    }

    @Test fun `file names from other devices are safe`() {
        assertEquals("report.pdf", PeerNode.safeFileName("report.pdf"))
        assertEquals("authorized_keys", PeerNode.safeFileName("../../.ssh/authorized_keys"))
        assertEquals("Müller – 請求書.pdf", PeerNode.safeFileName("Müller – 請求書.pdf"))
        assertEquals("a_b", PeerNode.safeFileName("a\u0000b"))
        // Joined by, and parted by, a character that can't be seen.
        for (name in listOf("👨\u200D👩\u200D👧 trip.png", "می\u200Cخواهم.txt")) assertEquals(name, PeerNode.safeFileName(name))
        assertEquals("invoice_fdp.exe", PeerNode.safeFileName("invoice\u202Efdp.exe"))
        assertEquals("a_b_c_d_.txt", PeerNode.safeFileName("a\u200Bb\u2066c\uFEFFd\u0000.txt"))
        for (bad in listOf("", ".", "..", "a/", "a/..")) assertEquals("clip", PeerNode.safeFileName(bad))
        for (c in listOf("é", "🙂")) {
            val long = PeerNode.safeFileName(c.repeat(300) + ".pdf")
            assertTrue(long.endsWith("$c.pdf"))
            assertTrue(long.toByteArray().size in 190..200)
        }
    }

    @Test fun `invites are checked`() {
        assertEquals(key to "127.0.0.1:8788", PeerNode.parseInvite(" tailclip://join?k=$key&p=127.0.0.1:8788\n"))
        assertNotNull(PeerNode.parseInvite("tailclip://join?k=$key"))
        // Wrapped onto two lines by whatever it was pasted from.
        assertEquals(key to "127.0.0.1:8788", PeerNode.parseInvite("tailclip://join?k=${key.take(20)}\n  ${key.drop(20)}&p=127.0.0.1:8788"))
        assertNull(PeerNode.parseInvite("tailclip://join?k=${key.dropLast(1)}!"))
        assertNull(PeerNode.parseInvite("tailclip://join?k=short"))
        assertNull(PeerNode.parseInvite("https://example.com/?k=$key"))
    }

    @Test
    fun `waiting for a file goes on when it is sent again or this phone is given something`() {
        val (a, b) = device("A") to device("B")
        a.node.greet(b.addr); a.node.sendText("first")
        lateinit var file: File
        fun film() = a.node.sendFile("film".byteInputStream(), "film.mov", "video/quicktime") { file = a.node.blob(it)!!; file.writeText("flim") }
        film()
        until("announced") { b.applied.last().optString("name") == "film.mov" }
        val clip = b.applied.last()
        var got: File? = null
        val waits = thread { got = b.node.fetchBlob(clip, listOf(300L, 300L, 300L, 300L, 300L, 20_000L)) }
        Thread.sleep(200)
        film()
        until("announced again") { b.applied.last().let { it.optString("name") == "film.mov" && it.optString("id") != clip.optString("id") } }
        a.node.sendText("only you", to = a.node.peers.value["b"]!!.info)
        until("given") { b.text == "only you" }
        Thread.sleep(200)
        assertTrue("still waiting", waits.isAlive)
        file.writeText("film")
        waits.join(10_000)
        assertEquals("film", got?.readText())

        // Something newer for all ends it.
        a.node.sendFile("tune".byteInputStream(), "tune.mp3", "audio/mpeg") { a.node.blob(it)!!.writeText("tuna") }
        until("announced") { b.applied.last().optString("name") == "tune.mp3" }
        val over = thread { b.node.fetchBlob(b.applied.last(), listOf(20_000L)) }
        Thread.sleep(200)
        a.node.sendText("newer")
        over.join(10_000)
        assertFalse(over.isAlive)
    }

    @Test
    fun `a device that stops taking a file doesn't keep the phone awake`() {
        val a = device("A")
        val (sha, _) = a.node.sendFile(ByteArray(60_000_000).inputStream(), "x.bin", "application/octet-stream")
        Socket("127.0.0.1", a.addr.substringAfter(':').toInt()).use { s ->
            s.getOutputStream().write("GET /v1/blob/$sha HTTP/1.1\r\nX-TailClip-Key: ${PeerNode.requestToken(Base64.getUrlDecoder().decode(key))}\r\n\r\n".toByteArray())
            s.getInputStream().read()
            assertTrue(Busy.now)
            until("let go") { !Busy.now }
        }
    }

    @Test fun `a device that stops taking a long text isn't waited for for ever`() {
        val text = "a long text ".repeat(600_000)
        // It is there, but whatever took its calls is frozen.
        ServerSocket().use { frozen ->
            frozen.receiveBufferSize = 16 * 1024
            frozen.bind(InetSocketAddress("127.0.0.1", 0))
            val a = device("A")
            via(a, "b", "127.0.0.1:${frozen.localPort}")
            val sending = thread(isDaemon = true) { assertFalse(a.node.sendText(text)) }
            sending.join(20_000)
            assertFalse(sending.isAlive)
            assertFalse(a.node.peers.value["b"]!!.online)
        }
        // Nor if it asked for the text.
        val b = device("B")
        b.node.sendText(text)
        Socket().use { s ->
            s.receiveBufferSize = 16 * 1024
            s.connect(InetSocketAddress("127.0.0.1", b.addr.substringAfter(':').toInt()))
            s.getOutputStream().write("GET /v1/newest HTTP/1.1\r\nX-TailClip-Key: ${PeerNode.requestToken(Base64.getUrlDecoder().decode(key))}\r\n\r\n".toByteArray())
            s.getInputStream().read()
            Thread.sleep(6_000)
            var got = 0
            runCatching { val buf = ByteArray(64 * 1024); while (true) got += s.getInputStream().read(buf).also { if (it < 0) return@runCatching } }
            assertTrue("$got bytes", got < text.length)
        }
    }

    /** `on` reaches the other devices through `addr`. */
    private fun via(on: TestDevice, id: String, addr: String) {
        on.node.peers.value = mapOf(id to PeerNode.Peer(PeerNode.PeerInfo(id, id, "linux", addr), true))
    }

    /** Asks a device for something, header by header. */
    private fun ask(d: TestDevice, line: String, vararg headers: String, body: ByteArray = ByteArray(0)): Message =
        Socket("127.0.0.1", d.addr.substringAfter(':').toInt()).use { s ->
            s.soTimeout = 10_000
            val auth = "X-TailClip-Key: ${PeerNode.requestToken(Base64.getUrlDecoder().decode(key))}"
            s.getOutputStream().write((listOf("$line HTTP/1.1", auth, "Content-Length: ${body.size}") + headers).joinToString("\r\n", postfix = "\r\n\r\n").toByteArray() + body)
            Message(s.getInputStream().readBytes())
        }

    /** A device that answers one request after another as it is told to. */
    private fun scripted(vararg answers: ByteArray): Pair<String, List<Message>> {
        val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
        val asked = CopyOnWriteArrayList<Message>()
        thread(isDaemon = true) {
            server.use {
                for (a in answers) server.accept().use { s ->
                    val got = ByteArrayOutputStream()
                    fun whole() = String(got.toByteArray(), Charsets.ISO_8859_1).let { t ->
                        val length = t.lines().find { it.startsWith("Content-Length:", ignoreCase = true) }?.substringAfter(':')?.trim()?.toInt() ?: 0
                        "\r\n\r\n" in t && t.substringAfter("\r\n\r\n").length >= length
                    }
                    val buf = ByteArray(64 * 1024)
                    while (!whole()) { val n = s.getInputStream().read(buf); if (n < 0) break; got.write(buf, 0, n) }
                    asked += Message(got.toByteArray())
                    s.getOutputStream().write(a)
                }
            }
        }
        return "127.0.0.1:${server.localPort}" to asked
    }

    private fun answer(status: String, body: ByteArray, vararg headers: String) =
        (listOf("HTTP/1.1 $status", "Content-Length: ${body.size}", "Connection: close") + headers).joinToString("\r\n", postfix = "\r\n\r\n").toByteArray() + body

    private val unpacks = "X-TailClip-Accept: deflate"
    private val isPacked = "X-TailClip-Encoding: deflate"
    private val took = JSONObject().put("accepted", true).put("newest", JSONObject.NULL).toString().toByteArray()
    private val long = (1..2_000).joinToString("\n") { "line $it, ünïcode ✓" }

    @Test fun `long texts travel packed both ways and short ones as they are`() {
        val a = device("A"); val b = device("B")
        Relay(b.addr).use { wire ->
            via(a, "b", wire.addr)
            assertTrue(a.node.sendText(long))
            assertEquals("not before B has said that it can", false, wire.last.first.packed)
            assertTrue(a.node.sendText("$long again", "<b>$long</b>"))
            assertEquals("$long again", b.text)
            assertEquals("<b>$long</b>", b.node.newest!!.getString("html"))
            assertTrue(wire.last.first.packed)
            assertTrue("${wire.last.first.size} bytes", wire.last.first.size < long.length / 2)
            until("A saved") { a.newest?.let { JSONObject(it).optString("text") } == "$long again" }
            assertEquals(JSONObject(a.newest!!).toString(), wire.last.first.json.toString())
            // It is packed in pieces, and one ends in the middle of a sign, whichever way they fall.
            for (start in listOf("", "x")) {
                assertTrue(a.node.sendText(start + "🙂".repeat(50_000)))
                assertTrue(wire.last.first.packed)
                assertEquals(start + "🙂".repeat(50_000), b.text)
            }

            // The answer to a hello.
            a.node.stop()
            assertFalse(b.node.sendText("$long from B"))
            a.wake()
            via(a, "b", wire.addr)
            assertTrue(a.node.greet(wire.addr))
            assertEquals("$long from B", a.text)
            assertTrue(wire.last.second.packed)
            assertTrue("${wire.last.second.size} bytes", wire.last.second.size < long.length / 2)

            via(a, "b", wire.addr)
            assertTrue(a.node.sendText("short"))
            assertFalse(wire.last.first.packed)
            assertEquals("short", b.text)
            // Both say it every time.
            for ((asked, answered) in wire.calls) for (m in listOf(asked, answered)) assertEquals("deflate", m.header("X-TailClip-Accept"))
        }
    }

    @Test fun `a file that shrinks travels packed and others don't`() {
        val (a, b) = pair()
        val log = long.repeat(20).toByteArray()
        val noise = ByteArray(300_000).also { java.util.Random(1).nextBytes(it) }
        Relay(a.addr).use { wire ->
            for ((data, packed) in listOf(log to true, noise to false, "short ".repeat(200).toByteArray() to false, ByteArray(0) to false)) {
                a.node.sendFile(data.inputStream(), "x", "application/octet-stream")
                via(b, "a", wire.addr)
                assertArrayEquals(data, b.node.fetchBlob(b.applied.last())?.readBytes())
                assertEquals(packed, wire.last.second.packed)
                assertEquals(packed, wire.last.second.header("Content-Length") == null)
                if (packed) assertTrue(wire.last.second.size < data.size / 2)

                // The rest of it, packed by itself.
                b.node.blob(PeerNode.sha256Hex(data))!!.delete()
                if (data.size < 10) continue
                val half = data.size / 2
                File(b.blobDir, PeerNode.sha256Hex(data) + ".part").writeBytes(data.copyOf(half))
                assertArrayEquals(data, b.node.fetchBlob(b.applied.last())?.readBytes())
                val (asked, rest) = wire.last
                assertEquals("bytes=$half-", asked.header("Range"))
                assertEquals(206, rest.status)
                assertEquals("bytes $half-${data.size - 1}/${data.size}", rest.header("Content-Range"))
                assertArrayEquals(data.copyOfRange(half, data.size), if (rest.packed) inflated(rest.body) else rest.body)
                assertEquals(packed, rest.packed)
            }
        }
    }

    @Test fun `a device from before packing gets and sends everything plain`() {
        val (a, b) = pair()
        a.node.sendText(long)
        // It asks: as before, with nothing left out and its length in front.
        for (path in listOf("/v1/hello", "/v1/newest")) {
            val answer = ask(a, "GET $path")
            assertFalse(answer.packed)
            assertEquals(answer.body.size, answer.header("Content-Length")!!.toInt())
            assertEquals(long, answer.json.let { it.optJSONObject("newest") ?: it }.getString("text"))
        }
        val (sha, _) = a.node.sendFile(long.byteInputStream(), "log.txt", "text/plain")
        assertArrayEquals(long.toByteArray(), ask(a, "GET /v1/blob/$sha").also { assertFalse(it.packed); assertNotNull(it.header("Content-Length")) }.body)
        // It is asked, and sent something, without a word that it can unpack. B could before.
        val hello = JSONObject().put("me", b.node.me().json()).put("clock", 0).put("newest", JSONObject.NULL).put("peers", JSONArray())
        val (addr, asked) = scripted(answer("200 OK", hello.toString().toByteArray()), answer("200 OK", took))
        assertTrue(a.node.greet(addr))
        via(a, "b", addr)
        assertTrue(a.node.sendText("$long plain"))
        assertFalse(asked.last().packed)
        assertEquals("$long plain", asked.last().json.getString("text"))
    }

    @Test fun `a packed body that is turned down is sent once more as it is`() {
        val (a, _) = pair()
        fun sent(vararg answers: ByteArray): List<Message> {
            val (addr, asked) = scripted(answer("200 OK", took, unpacks), *answers)
            via(a, "b", addr)
            a.node.sendText("short")
            a.node.sendText(long)
            return asked.drop(1)
        }
        var asked = sent(answer("400 Bad Request", "{}".toByteArray(), unpacks), answer("200 OK", took))
        assertEquals(listOf(true, false), asked.map { it.packed })
        assertEquals(asked[0].json.toString(), asked[1].json.toString())
        assertTrue("it is still there", a.node.peers.value["b"]!!.online)
        // Not when that wouldn't help, and only once.
        assertEquals(listOf(true), sent(answer("413 Content Too Large", "{}".toByteArray(), unpacks), answer("200 OK", took)).map { it.packed })
        assertEquals(listOf(true), sent(answer("401 Unauthorized", "{}".toByteArray(), unpacks), answer("200 OK", took)).map { it.packed })
        asked = sent(answer("400 Bad Request", "{}".toByteArray(), unpacks), answer("400 Bad Request", "{}".toByteArray()), answer("200 OK", took))
        assertEquals(listOf(true, false), asked.map { it.packed })
    }

    @Test fun `a packed file that was cut off goes on where it stopped`() {
        val (a, b) = pair()
        val data = long.repeat(40).toByteArray()
        a.node.sendFile(data.inputStream(), "log.txt", "text/plain")
        val clip = b.applied.last()
        val left = File(b.blobDir, clip.getString("sha256") + ".part")
        val chunked = arrayOf("Transfer-Encoding: chunked", isPacked, unpacks)
        fun chunks(body: ByteArray, vararg headers: String) = (listOf("HTTP/1.1 ${headers[0]}") + headers.drop(1) + chunked).joinToString("\r\n", postfix = "\r\n\r\n").toByteArray() +
            body.toList().chunked(5_000).map { "${it.size.toString(16)}\r\n".toByteArray() + it.toByteArray() + "\r\n".toByteArray() }.fold(ByteArray(0), ByteArray::plus)
        val packed = deflated(data)

        val (cut, first) = scripted(chunks(packed.copyOf(packed.size / 2), "200 OK"))
        via(b, "a", cut)
        assertNull(b.node.fetchBlob(clip))
        assertNull(first[0].header("Range"))
        assertFalse(b.node.peers.value["a"]!!.online)
        val here = left.length().toInt()
        assertTrue("$here bytes", here in packed.size..<data.size)
        assertArrayEquals("unpacked, for whichever device has the rest", data.copyOf(here), left.readBytes())

        // The same in the middle of a part that was only stored.
        left.delete()
        val stored = ByteArrayOutputStream().also { PeerNode.packFile(data.inputStream(), it, { _, _, _, _ -> true }) }.toByteArray()
        via(b, "a", scripted(chunks(stored.copyOf(stored.size / 2), "200 OK")).first)
        assertNull(b.node.fetchBlob(clip))
        assertTrue("${left.length()} bytes", left.length() in stored.size / 3..<data.size)
        assertArrayEquals(data.copyOf(left.length().toInt()), left.readBytes())
        left.writeBytes(data.copyOf(here))

        val (whole, second) = scripted(chunks(deflated(data.copyOfRange(here, data.size)), "206 Partial Content", "Content-Range: bytes $here-${data.size - 1}/${data.size}") + "0\r\n\r\n".toByteArray())
        via(b, "a", whole)
        assertArrayEquals(data, b.node.fetchBlob(clip)?.readBytes())
        assertEquals("bytes=$here-", second[0].header("Range"))
    }

    @Test fun `packed and stored blocks take turns`() {
        // The same bytes in the tests of all three engines: packed, nothing, stored, and packed again
        // from scratch. The last block is empty.
        val mixed = "4a54c8c9cc4b55c84f534854c8c94fd70151c8025c00000000ffff001000efff73746f7265642061732069742069730a4a54c8c9cc4b55c84f534854c8c94fd70151c8025c00000000ffff010000ffff"
        val text = "a line of a log, a line of a log\n"
        assertEquals("${text}stored as it is\n$text", String(inflated(mixed.chunked(2).map { it.toInt(16).toByte() }.toByteArray())))

        val piece = 0xFFFF
        val data = "line after line of a log\n".repeat(20_000).toByteArray() + ByteArray(500_000).also { SecureRandom().nextBytes(it) }
        // Changes at every piece, never, at once, and in between.
        for (turns in listOf(listOf(true, false), listOf(false), listOf(true), listOf(false, false, true, true, true))) {
            for (size in listOf(0, 1, piece - 1, piece, piece + 1, data.size)) {
                val out = ByteArrayOutputStream()
                var i = 0
                PeerNode.packFile(data.inputStream(0, size), out, { _, _, _, _ -> turns[i++ % turns.size] })
                assertTrue("$turns, $size: ${out.size()}", out.size() <= size + size / 8 + 64 * 1024)
                assertArrayEquals("$turns, $size", data.copyOf(size), inflated(out.toByteArray()))
            }
        }
    }

    /**
     * Sends 400 MB over a connection that takes `link` MB/s, and `buffer` MB at once, with a packer that
     * does `pack` MB/s and makes a third of it. Returns the seconds and MB that took, and how often
     * it changed its mind.
     */
    private fun sentOver(link: Double, buffer: Double, pack: Double, size: Int = 400): Triple<Double, Double, Int> {
        val choice = PeerNode.Companion.Choice()
        var storing = false
        var turns = 0
        var (time, sent, waiting) = listOf(0.0, 0.0, 0.0)
        repeat(size * 20) {
            val busy = 0.05 / if (storing) 3_000.0 else pack
            val out = if (storing) 0.05 else 0.05 / 3
            waiting = maxOf(0.0, waiting - link * busy) + out
            val waited = maxOf(0.0, waiting - buffer) / link
            waiting -= waited * link
            time += busy + waited
            sent += out
            val next = choice.after(50_000, (out * 1e6).toInt(), (busy * 1e9).toLong(), (waited * 1e9).toLong())
            if (next != storing) turns++
            storing = next
        }
        return Triple(time + waiting / link, sent, turns)
    }

    @Test fun `a file is packed unless that holds it up`() {
        for (buffer in listOf(0.2, 4.0)) for (pack in listOf(15.0, 30.0, 90.0)) {
            for (link in listOf(0.5, 2.5, 0.8 * pack / 3)) {
                val (time, sent, _) = sentOver(link, buffer, pack)
                assertTrue("$buffer $pack $link: $time s, $sent MB", sent < 1.05 * 400 / 3 && time < 1.06 * 400 / 3 / link)
            }
            // Between the two, it makes little difference, but trying mustn't cost much, or go on.
            for (part in listOf(0.4, 0.6, 0.8, 1.0, 1.2)) {
                val (time, _, turns) = sentOver(part * pack, buffer, pack)
                assertTrue("$buffer $pack $part: $time s, $turns turns", turns <= 10 && time < 1.07 * 400 / pack)
            }
            val (time, _, turns) = sentOver(1_000.0, buffer, pack)
            assertTrue("$buffer $pack: $time s, $turns turns", turns == 1 && time < 0.25 * 400 / pack)
        }
        // Nothing is tried with a file that soon is through.
        assertEquals(0, sentOver(1_000.0, 4.0, 60.0, size = 20).third)
    }

    @Test fun `what unpacks to too much or isn't packed is never kept`() {
        val (a, b) = pair()
        // 32 MB in as many kilobytes, and twice what a device takes.
        val zeros = ByteArray(32 * 1024 * 1024)
        val bomb = deflated(zeros)
        assertTrue(bomb.size < 100_000)
        val clip = """{"id": "x", "stamp": ${Long.MAX_VALUE}, "origin": "x", "text": """" + "x".repeat(3_000) + "\"}"
        for (path in listOf("clip", "give")) {
            fun post(body: ByteArray, vararg headers: String) = ask(a, "POST /v1/$path", *headers, body = body).status
            assertEquals(413, post(bomb, isPacked))
            assertEquals(400, post("not packed at all".toByteArray(), isPacked))
            assertEquals(400, post(deflated(clip.toByteArray()).let { it.copyOf(it.size / 2) }, isPacked))
            assertEquals(400, post(deflated(clip.toByteArray()), "X-TailClip-Encoding: br"))
        }
        assertEquals("first", a.text)
        // As an answer.
        val (addr, _) = scripted(answer("200 OK", bomb, isPacked))
        assertFalse(a.node.greet(addr))

        val file = "x".repeat(5_000).toByteArray()
        a.node.sendFile(file.inputStream(), "x.txt", "text/plain")
        val want = b.applied.last()
        for (body in listOf(bomb, "not packed at all".toByteArray(), deflated(file.copyOf(4_999) + 1))) {
            via(b, "a", scripted(answer("200 OK", body, isPacked)).first)
            assertNull(b.node.fetchBlob(want))
            assertEquals(emptyList<String>(), b.blobDir.list()!!.toList())
        }
    }

    @Test fun `a hello leaves out what the caller has`() {
        val (a, b) = pair()
        a.node.sendText(long, "<b>$long</b>")
        until("A saved") { a.newest?.let { JSONObject(it).optString("text") } == long }
        val clip = JSONObject(a.newest!!)
        fun newest(have: String?) = (if (have == null) ask(a, "GET /v1/hello") else ask(a, "GET /v1/hello", "X-TailClip-Have: $have")).json.getJSONObject("newest")
        val (stamp, origin) = clip.getLong("stamp") to clip.getString("origin")
        for (have in listOf("$stamp-$origin", "${stamp + 1}-", "$stamp-$origin-later")) {
            val lean = newest(have)
            assertEquals(have, clip.keys().asSequence().toSet() - setOf("text", "html"), lean.keys().asSequence().toSet())
            for (k in lean.keys()) assertEquals(clip.get(k), lean.get(k))
        }
        // It has something older, or it isn't clear what.
        for (have in listOf(null, "${stamp - 1}-z", "$stamp-", "$stamp", "-$origin", "x-$origin", "")) assertEquals("$have", clip.toString(), newest(have).toString())
        assertEquals("and A still has it", long, a.text)

        Relay(a.addr).use { wire ->
            assertTrue(b.node.greet(wire.addr))
            assertEquals("$stamp-$origin", wire.last.first.header("X-TailClip-Have"))
            assertTrue("${wire.last.second.size} bytes", wire.last.second.size < 1_000)
            assertEquals(long, b.text)
            until("B saved") { b.newest?.let { JSONObject(it).optString("text") } == long }
            assertEquals(clip.toString(), JSONObject(b.newest!!).toString())

            // One that has nothing says so by leaving the header out.
            val c = device("C")
            assertTrue(c.node.greet(wire.addr))
            assertNull(wire.last.first.header("X-TailClip-Have"))
            assertEquals(long, c.text)
        }

        // So does the answer to a clip that isn't news.
        val again = ask(a, "POST /v1/clip", body = clip.toString().toByteArray()).json
        assertFalse(again.getBoolean("accepted"))
        assertEquals(clip.getString("id"), again.getJSONObject("newest").getString("id"))
        assertTrue(again.getJSONObject("newest").isNull("text"))
        val older = ask(a, "POST /v1/clip", body = JSONObject(clip.toString()).put("stamp", 1).toString().toByteArray()).json
        assertEquals(long, older.getJSONObject("newest").getString("text"))
    }

    @Test fun `what was given to one device doesn't hide what the group has`() {
        val (a, b) = pair()
        b.sleep()
        assertFalse(a.node.sendText("missed"))
        b.wake()
        // Newer than anything the group has, and only here.
        a.node.sendText("for B", to = b.node.me())
        assertEquals("for B", b.text)
        assertTrue(b.node.greet(a.addr))
        until("B saved missed") { b.newest?.let { JSONObject(it).optString("text") } == "missed" }
        assertEquals("missed", JSONObject(b.newest!!).getString("text"))
        assertEquals("for B", b.text)
    }

    @Test fun `a text without its text is never taken`() {
        val (a, _) = pair()
        val before = a.newest
        val hollow = JSONObject().put("created_at", "").put("id", "x").put("origin", "z").put("origin_name", "Z").put("stamp", Long.MAX_VALUE - 1).put("kind", "text").put("size", 5).put("sha256", "x")
        for (clip in listOf(hollow, JSONObject(hollow.toString()).put("text", JSONObject.NULL), JSONObject(hollow.toString()).apply { remove("kind") })) {
            for (path in listOf("clip", "give")) assertEquals(400, ask(a, "POST /v1/$path", body = clip.toString().toByteArray()).status)
            val hello = JSONObject().put("me", PeerNode.PeerInfo("z", "Z", "linux", "").json()).put("clock", 0).put("newest", clip).put("peers", JSONArray())
            assertTrue(a.node.greet(scripted(answer("200 OK", hello.toString().toByteArray())).first))
        }
        assertEquals(before, a.newest)
        assertEquals("first", a.text)
        assertEquals(emptyList<JSONObject>(), a.applied)
    }

    /** The other devices couldn't read this phone's hello for as long as it had such a clip. */
    @Test fun `a clip that lacks something isn't taken`() {
        val (a, _) = pair()
        fun clip() = clipOf(some(5, 1)).put("stamp", Long.MAX_VALUE - 1)
        for (without in listOf("id", "origin", "origin_name", "stamp", "kind", "size", "sha256", "created_at")) {
            for (path in listOf("clip", "give")) assertEquals(without, 400, ask(a, "POST /v1/$path", body = clip().apply { remove(without) }.toString().toByteArray()).status)
        }
        for (path in listOf("clip", "give")) for ((what, wrong) in listOf("size" to -1, "size" to 5.5, "stamp" to 5.5, "stamp" to "5", "name" to 7, "html" to JSONObject(), "items" to -1, "items" to 5_000_000_000)) {
            assertEquals("$what $wrong", 400, ask(a, "POST /v1/$path", body = clip().put(what, wrong).toString().toByteArray()).status)
        }
        assertEquals("first", a.text)
        assertEquals(200, ask(a, "POST /v1/clip", body = clip().put("items", 2).put("html", JSONObject.NULL).toString().toByteArray()).status)
        assertEquals("f", a.node.newest!!.optString("name"))
    }

    @Test fun `a long text that several devices have comes from one of them`() {
        // As patient as a real one: at a tenth of that, a busy computer is too slow, and it asks the others.
        val phone = device("Phone", timeoutMs = 5_000)
        phone.node.sendText("old")
        val pcs = listOf("X", "Y", "Z").map(::device)
        for (d in pcs.drop(1)) pcs[0].node.greet(d.addr)
        // Long on its way, too: it hardly shrinks. With twice as much, a slow computer takes too long to pack it.
        val text = Base64.getEncoder().encodeToString(ByteArray(2_000_000).also { java.util.Random(1).nextBytes(it) })
        assertTrue(pcs[0].node.sendText(text))
        until("all have it") { pcs.all { it.text == text } }
        val wires = pcs.map { Relay(it.addr) }
        try {
            phone.node.peers.value = pcs.zip(wires).associate { (d, w) -> d.id to PeerNode.Peer(PeerNode.PeerInfo(d.id, d.name, "linux", w.addr), true) }
            phone.node.catchUp("test")
            fun hellos() = wires.flatMap { it.calls }.map { it.second }
            until("the others were asked again, and left it out") { hellos().count { it.size < 5_000 && it.json.getJSONObject("newest").isNull("text") } == 2 }
            assertEquals(text, phone.text)
            assertEquals(1, phone.applied.size)
            assertEquals(1, hellos().count { it.size > 1_000_000 })
            assertTrue(phone.node.peers.value.values.all { it.online })
        } finally {
            wires.forEach { it.close() }
        }

        // One that has begun to answer and hardly goes on isn't waited for.
        val late = device("Late")
        val head = "HTTP/1.1 200 OK\r\nContent-Length: 5000000\r\n$unpacks\r\n\r\n".toByteArray()
        ServerSocket(0, 5, InetAddress.getByName("127.0.0.1")).use { slow ->
            val stuck = thread { late.node.greet("127.0.0.1:${slow.localPort}") }
            slow.accept().use { s ->
                s.getOutputStream().write(head)
                thread { runCatching { repeat(60) { s.getOutputStream().write(' '.code); Thread.sleep(500) } } }
                Thread.sleep(200)
                assertTrue(late.node.greet(pcs[0].addr))
                assertEquals(text, late.text)
                assertTrue(stuck.isAlive)
            }
            stuck.join(10_000)
        }
    }

    @Test fun `a clip is on the clipboard before it is on the disk and the screen`() {
        val saved = device("Saved")
        val order = CopyOnWriteArrayList<String>()
        val store = object : PeerStore by saved {
            override var newest: String?
                get() = saved.newest
                set(v) { order += "disk"; saved.newest = v }
        }
        lateinit var node: PeerNode
        var leave = false
        node = PeerNode(store, 0, onClip = { order += "clipboard"; if (leave) { node.stop(); saved.newest = null } }, onChange = { order += "screen" })
        node.listen()
        val b = device("B")
        try {
            assertTrue(b.node.greet(node.me().addr))
            b.node.sendText("first")
            until("first on disk") { saved.newest?.let { JSONObject(it).optString("text") } == "first" }
            order.clear()
            // The device is back, which is news for the screen as well.
            node.peers.value = node.peers.value.mapValues { it.value.copy(online = false) }
            b.node.sendText("second")
            until("second on disk") { "disk" in order }
            assertEquals("clipboard", order.first())
            assertEquals(setOf("clipboard", "disk", "screen"), order.toSet())
            assertEquals("second", JSONObject(saved.newest!!).getString("text"))
            // Left the group at that very moment: nothing comes back.
            leave = true
            b.node.sendText("third")
            assertNull(saved.newest)
        } finally {
            node.stop()
        }
    }

    @Test fun `a clip for all is saved as one, whatever it says`() {
        val (a, b) = pair()
        val clip = JSONObject(b.newest!!).put("id", "x").put("stamp", b.node.newest!!.getLong("stamp") + 1).put("text", "for all").put("to", "someone")
        assertEquals(200, ask(a, "POST /v1/clip", body = clip.toString().toByteArray()).status)
        until("for all saved") { a.newest?.let { JSONObject(it).optString("text") } == "for all" }
        assertEquals("for all", JSONObject(a.newest!!).getString("text"))
        assertFalse(JSONObject(a.newest!!).has("to"))
    }

    private fun TestDevice.send(data: ByteArray, name: String, to: TestDevice? = null) = node.sendFile(data.inputStream(), name, "image/png", to?.node?.me())
    private fun some(bytes: Int, seed: Long) = ByteArray(bytes).also { java.util.Random(seed).nextBytes(it) }
    private val TestDevice.files get() = blobDir.list()!!.toSet()

    @Test fun `a small file comes with its clip`() {
        val a = device("A"); val b = device("B").apply { along = 1_000_000 }
        Relay(b.addr).use { wire ->
            assertTrue(a.node.greet(wire.addr))
            assertEquals("deflate, file=1000000", wire.last.second.header("X-TailClip-Accept"))
            for ((name, to) in listOf("all.png" to null, "given.png" to b)) {
                via(a, "b", wire.addr)
                // The largest one, and through the peer that the wire leads to.
                val data = some(1_000_000, name.length.toLong())
                val (sha, reached) = a.node.sendFile(data.inputStream(), name, "image/png", to?.let { a.node.peers.value["b"]!!.info })
                assertTrue(reached)
                assertEquals(if (to == null) "POST /v1/clip HTTP/1.1" else "POST /v1/give HTTP/1.1", wire.last.first.head.lines()[0])
                assertArrayEquals(data, wire.last.first.along)
                assertEquals(name, b.applied.last().getString("name"))
                assertEquals("before the app hears of it", name, b.complete.last())
                assertArrayEquals(data, b.node.blob(sha)!!.readBytes())
                assertArrayEquals(data, b.node.fetchBlob(b.applied.last())?.readBytes())
            }
            // Several files as one.
            via(a, "b", wire.addr)
            val sent = a.node.sendFiles(listOf("one", "two").map { n -> FileBundle.Source(n) { n.byteInputStream() } })!!
            assertArrayEquals(sent.file.readBytes(), wire.last.first.along)
            assertEquals(sent.packed.name, b.complete.last())
            assertEquals("nothing was fetched", 0, wire.calls.count { "/v1/blob/" in it.first.head })
        }
        // They are cleared out like others.
        b.blobDir.listFiles()!!.forEach { it.setLastModified(System.currentTimeMillis() - 3_600_000) }
        a.node.greet(b.addr)
        repeat(4) { a.send(some(100, 100L + it), "$it.png") }
        assertEquals(5, b.files.size)
        assertEquals("3.png", b.complete.last())
    }

    @Test fun `only a small file that is new goes along to who takes it`() {
        val a = device("A"); val b = device("B").apply { along = 1_000 }
        Relay(b.addr).use { wire ->
            /** How many bytes went along. */
            fun sent(data: ByteArray): Int? { via(a, "b", wire.addr); a.send(data, "x.png"); assertEquals("x.png", wire.last.first.json.getString("name")); return wire.last.first.along?.size }
            assertNull("B hasn't said yet that it takes any", sent(some(1_000, 1)))
            assertEquals(1_000, sent(some(1_000, 2)))
            assertNull("sent before", sent(some(1_000, 2)))
            a.node.drop(PeerNode.sha256Hex(some(1_000, 2)))
            assertNull("sent before, and gone since", sent(some(1_000, 2)))
            assertNull(sent(some(1_001, 3)))
            assertNull(sent(ByteArray(0)))
            b.node.greet(a.addr)
            b.send(some(500, 4), "from B.png")
            assertEquals("from B.png", a.applied.last().getString("name"))
            assertNull("received before", sent(some(500, 4)))
            assertEquals(1, sent(some(1, 5)))
            // B doesn't want any now, as on a mobile network, and says so with its next answer.
            b.along = 0
            sent(some(10, 6))
            assertNull(sent(some(10, 7)))
        }
        // Never more than a million, whatever the other takes.
        b.along = 5_000_000
        a.node.greet(b.addr)
        a.send(some(1_000_001, 8), "large.png")
        assertEquals("large.png", b.applied.last().getString("name"))
        assertFalse("large.png" in b.complete)
    }

    @Test fun `a clip whose file isn't wanted after all goes without`() {
        val takes = "X-TailClip-Accept: deflate, file=1000000"
        val a = device("A")
        var seed = 0L
        /** The sizes of what went along with each try. */
        fun tries(vararg answers: ByteArray): List<Int?> {
            val (addr, asked) = scripted(answer("200 OK", took, takes), *answers)
            via(a, "b", addr)
            a.node.sendText("short ${seed++}")
            a.send(some(5_000, seed), "x.png")
            assertTrue(asked.drop(1).none { it.packed })
            assertEquals(1, asked.drop(1).map { it.json.toString() }.toSet().size)
            return asked.drop(1).map { it.along?.size }
        }
        val nothing = "{}".toByteArray()
        for (first in listOf(answer("400 Bad Request", nothing, takes), answer("422 Unprocessable Content", nothing, takes), ByteArray(0))) {
            assertEquals(listOf(5_000, null), tries(first, answer("200 OK", took)))
            assertTrue("it is still there", a.node.peers.value["b"]!!.online)
        }
        // Only once, and not when that wouldn't help.
        assertEquals(listOf(5_000, null), tries(answer("400 Bad Request", nothing, takes), answer("400 Bad Request", nothing), answer("200 OK", took)))
        for (status in listOf("413 Content Too Large", "401 Unauthorized", "500 Internal Server Error")) assertEquals(status, listOf(5_000), tries(answer(status, nothing, takes), answer("200 OK", took)))

        // The connection breaks off in the middle of the file.
        ServerSocket(0, 5, InetAddress.getByName("127.0.0.1")).use { server ->
            val addr = "127.0.0.1:${server.localPort}"
            val asked = CopyOnWriteArrayList<String>()
            fun one(work: (Socket) -> Unit) = server.accept().use { s ->
                val input = s.getInputStream()
                val head = StringBuilder()
                while (!head.endsWith("\r\n\r\n")) head.append(input.read().toChar())
                asked += head.toString()
                work(s)
            }
            val b = thread {
                one { it.getInputStream().readNBytes(10_000); it.setSoLinger(true, 0) }
                one { s -> s.getInputStream().readNBytes(100); s.getOutputStream().write(answer("200 OK", took)) }
            }
            // It said before what it takes.
            via(a, "b", scripted(answer("200 OK", took, takes)).first)
            a.node.sendText("short")
            via(a, "b", addr)
            assertTrue(a.send(some(1_000_000, 99), "cut.png").second)
            b.join(10_000)
            assertEquals(listOf(true, false), asked.map { "X-TailClip-File: 1000000" in it })
            assertTrue(a.node.peers.value["b"]!!.online)
        }
    }

    @Test fun `a clip whose file takes too long goes without`() {
        /** A device that takes a connection and does nothing with it, and the same `again` or an answer to the next, `afterMs`. Returns what each began with. */
        fun slow(again: Boolean, afterMs: Long = 0): Pair<String, List<String>> {
            val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
            val asked = CopyOnWriteArrayList<String>()
            thread(isDaemon = true) {
                val open = mutableListOf<Socket>()
                while (true) {
                    val s = server.accept().also { open += it }
                    val head = StringBuilder()
                    while (!head.endsWith("\r\n\r\n")) head.append(s.getInputStream().read().toChar())
                    // It only asks whether anyone is there.
                    if (head.startsWith("GET /v1/hello ")) { if (!again) s.use { it.getOutputStream().write(answer("200 OK", "{}".toByteArray())) }; continue }
                    asked += head.toString()
                    if (asked.size > 1 && !again) { s.getInputStream().readNBytes(100); if (asked.size == 2) Thread.sleep(afterMs); s.getOutputStream().write(answer("200 OK", took, "X-TailClip-Accept: deflate, file=1000000")); s.close() }
                }
            }
            return "127.0.0.1:${server.localPort}" to asked
        }
        val failed = CopyOnWriteArrayList<Throwable>()
        // More than fits on the way, so that writing it gets stuck, and less than that, for all and for one.
        val all = listOf(1_000_000 to false, 1_000_000 to true, 1_000 to false, 1_000 to true).mapIndexed { i, (size, give) ->
            val a = device("A$i")
            thread {
                runCatching {
                    // The rest of it is still on its way when the clip goes again. However small it is.
                    val late = 6_000L
                    val (addr, asked) = slow(again = false, late)
                    via(a, "b", scripted(answer("200 OK", took, "X-TailClip-Accept: deflate, file=1000000")).first)
                    a.node.sendText("short")
                    via(a, "b", addr)
                    val to = a.node.peers.value["b"]!!.info.takeIf { give }
                    val started = System.nanoTime()
                    assertTrue(a.node.sendFile(some(size, 1).inputStream(), "x.png", "image/png", to).second)
                    assertTrue("nobody waits for long", (System.nanoTime() - started) / 1_000_000 < 9_000 + late)
                    assertTrue(a.node.peers.value["b"]!!.online)
                    // Nor does the next one go along.
                    assertTrue(a.node.sendFile(some(1_000, 2).inputStream(), "y.png", "image/png", to).second)
                    assertEquals(listOf(true, false, false), asked.map { "X-TailClip-File" in it })
                }.onFailure { failed += it }
            }
        } + thread {
            runCatching {
                // One that doesn't take it either way is away.
                val c = device("C")
                val (addr, asked) = slow(again = true)
                via(c, "b", scripted(answer("200 OK", took, "X-TailClip-Accept: deflate, file=1000000")).first)
                c.node.sendText("short")
                via(c, "b", addr)
                assertFalse(c.send(some(1_000, 3), "silent.png").second)
                assertFalse(c.node.peers.value["b"]!!.online)
                assertEquals(listOf(true, false), asked.map { "X-TailClip-File" in it })
            }.onFailure { failed += it }
        }
        all.forEach { it.join(30_000) }
        failed.firstOrNull()?.let { throw it }
    }

    @Test fun `a file that comes along is kept only if all is right`() {
        val (a, b) = pair()
        b.along = 1_000
        val data = some(500, 1)
        val sha = PeerNode.sha256Hex(data)
        var stamp = b.node.newest!!.getLong("stamp")
        fun clip(change: JSONObject.() -> Unit = {}) = JSONObject().put("created_at", "").put("id", "id${++stamp}").put("origin", "a").put("origin_name", "A").put("stamp", stamp)
            .put("kind", "image").put("name", "x.png").put("mime", "image/png").put("size", data.size).put("sha256", sha).apply(change)
        fun post(clip: JSONObject, count: String = "${data.size}", vararg more: String, path: String = "clip", file: ByteArray = data) =
            ask(b, "POST /v1/$path", "X-TailClip-File: $count", *more, body = clip.toString().toByteArray() + file)
        for (path in listOf("clip", "give")) {
            val before = b.node.newest.toString()
            for (count in listOf("", "x", "-1", "+6", "6.0", "100000", "99999999999999999999999")) assertEquals(count, 400, post(clip(), count, path = path).status)
            assertEquals(400, post(clip(), "${data.size}", isPacked, path = path).status)
            assertEquals("nor is the JSON cut in the wrong place", 400, post(clip(), "${data.size + 1}", path = path).status)
            assertEquals(before, b.node.newest.toString())
            assertEquals(emptySet<String>(), b.files)

            /** The clip is taken, and its file isn't. */
            fun without(what: String, clip: JSONObject, file: ByteArray = data) {
                assertEquals(what, 200, post(clip, "${file.size}", path = path, file = file).status)
                assertEquals(what, clip.getString("id"), b.node.newest!!.getString("id"))
                assertEquals(what, emptySet<String>(), b.files)
            }
            without("another file", clip(), data.reversedArray())
            without("too short", clip(), data.copyOf(499))
            without("none", clip(), ByteArray(0))
            without("not a hash", clip { put("sha256", "../../../escaped") })
            without("a text", clip { put("kind", "text").put("text", "x") })
            for (most in listOf(499L, 0L)) { b.along = most; without("more than wanted", clip()) }
            b.along = 1_000
        }
        assertEquals(emptyList<String>(), b.complete)
        assertFalse(File(b.dir, "../escaped").exists())

        // A clip that is late, or from a stranger, leaves nothing behind, and nothing has to go for it.
        val long = System.currentTimeMillis() - 3_600_000
        val here = (1..7).map { i -> some(9, i.toLong()).let { File(b.blobDir, PeerNode.sha256Hex(it)).apply { writeBytes(it); setLastModified(long + i * 1_000) } } }
        assertFalse(post(clip { put("stamp", 1) }).json.getBoolean("accepted"))
        assertEquals(here.map { it.name }.toSet(), b.files)
        // The oldest is announced again: it stays, as the group's newest, when something is given to this phone.
        assertEquals(200, post(clip { put("size", 9).put("sha256", here[0].name) }, "0", file = ByteArray(0)).status)
        assertEquals(200, post(clip(), path = "give").status)
        assertEquals((here.takeLast(3) + here[0]).map { it.name }.toSet() + sha, b.files)
        b.blobDir.listFiles()!!.forEach { it.delete() }
        runCatching { post(clip(), "${data.size}", "X-TailClip-Key: wrong") }
        assertEquals(emptySet<String>(), b.files)
        // Nor does one that breaks off in the file: it isn't taken either.
        val cut = clip()
        Socket("127.0.0.1", b.addr.substringAfter(':').toInt()).use { s ->
            val body = cut.toString().toByteArray() + data
            s.getOutputStream().write("POST /v1/clip HTTP/1.1\r\nX-TailClip-Key: ${PeerNode.requestToken(Base64.getUrlDecoder().decode(key))}\r\nX-TailClip-File: 500\r\nContent-Length: ${body.size}\r\n\r\n".toByteArray() + body.copyOf(body.size - 100))
            until("B has begun with it") { b.files.isNotEmpty() }
            s.shutdownOutput()
            assertEquals(-1, s.getInputStream().read())
        }
        until("nothing is left") { b.files.isEmpty() }
        assertFalse(b.node.newest!!.getString("id") == cut.getString("id"))

        // With everything right it is there, and one that is here already is left alone.
        assertTrue(post(clip()).json.getBoolean("accepted"))
        assertEquals(setOf(sha), b.files)
        assertEquals(200, post(clip()).status)
        assertEquals(setOf(sha), b.files)
        assertArrayEquals(data, b.node.blob(sha)!!.readBytes())
        // Given twice, since the first answer got lost: taken once.
        val twice = clip()
        val heard = b.applied.size
        repeat(2) { assertEquals(200, post(twice, path = "give").status) }
        assertEquals(heard + 1, b.applied.size)
    }

    @Test fun `a connection opened early costs nothing if nobody uses it`() {
        val (a, b) = pair()
        val port = b.addr.substringAfterLast(':').toInt()
        var changes = 0
        val node = PeerNode(b, 0, requestTimeoutMs = 500, onChange = { changes++ })
        node.listen()
        try {
            val there = node.me().addr.substringAfterLast(':').toInt()
            Socket("127.0.0.1", there).close()
            // Nor does one that says nothing for too long: it is closed without a word.
            Socket("127.0.0.1", there).use { assertEquals(-1, it.getInputStream().read()) }
            assertEquals(0, changes)
        } finally {
            node.stop()
        }
        // One that is used after a while is as good as any.
        Socket("127.0.0.1", port).use { s ->
            Thread.sleep(300)
            s.getOutputStream().write("GET /v1/hello HTTP/1.1\r\nX-TailClip-Key: ${PeerNode.requestToken(Base64.getUrlDecoder().decode(key))}\r\n\r\n".toByteArray())
            assertEquals("first", Message(s.getInputStream().readBytes()).json.getJSONObject("newest").getString("text"))
        }
        assertTrue(a.sees(b))
    }

    @Test fun `only its screen turned on, so a phone asks the computers first`() {
        val phone = device("Phone"); val other = device("Other")
        /** A computer that answers a hello after so long. */
        fun computer(id: String, afterMs: Long, newest: JSONObject? = null): Pair<PeerNode.PeerInfo, AtomicInteger> {
            val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
            val info = PeerNode.PeerInfo(id, id, "linux", "127.0.0.1:${server.localPort}")
            val hello = JSONObject().put("me", info.json()).put("clock", 0).put("newest", newest ?: JSONObject.NULL).put("peers", JSONArray())
            val asked = AtomicInteger()
            thread(isDaemon = true) {
                while (true) server.accept().use { s ->
                    asked.incrementAndGet()
                    val input = s.getInputStream().bufferedReader()
                    while (input.readLine()?.isNotEmpty() == true) Unit
                    Thread.sleep(afterMs)
                    runCatching { s.getOutputStream().write(answer("200 OK", hello.toString().toByteArray())) }
                }
            }
            return info to asked
        }
        Relay(other.addr).use { wire ->
            val tablet = PeerNode.PeerInfo("other", "Other", "android", wire.addr)
            fun knows(vararg all: PeerNode.PeerInfo) { phone.node.peers.value = all.associate { it.id to PeerNode.Peer(it, true) } }
            fun screenOn() = phone.node.catchUp("screen on", PeerNode.Whom.ComputersFirst)

            // One computer answers, if not both: the other phone sleeps on.
            val (quick, asked) = computer("quick", 0)
            val (slow, askedToo) = computer("slow", 2_500)
            knows(quick, slow, tablet)
            screenOn()
            Thread.sleep(1_500)
            assertEquals(listOf(1, 1, 0), listOf(asked.get(), askedToo.get(), wire.calls.size))
            // Everything else asks everyone.
            phone.node.catchUp("opened")
            until("the other phone was asked") { wire.calls.size == 1 }

            // No computer answers within a second, or one is gone, or has just woken as well and is behind, or has just joined.
            phone.node.sendText("old")
            val old = JSONObject(phone.node.newest!!.toString())
            phone.node.sendText("newer")
            for (away in listOf(slow, computer("behind", 0, old).first, computer("empty", 0).first, PeerNode.PeerInfo("gone", "Gone", "linux", "127.0.0.1:1"))) {
                val before = wire.calls.size
                knows(away, tablet)
                screenOn()
                Thread.sleep(600)
                assertEquals("not yet, with ${away.id}", before, wire.calls.size)
                // On a busy computer it can have missed the text, which then follows at once.
                until("the other phone was asked, with ${away.id}") { wire.calls.size > before }
            }
            // One has begun with a long answer, and it breaks off.
            ServerSocket(0, 5, InetAddress.getByName("127.0.0.1")).use { server ->
                val before = wire.calls.size
                knows(PeerNode.PeerInfo("cut", "Cut", "linux", "127.0.0.1:${server.localPort}"), tablet)
                screenOn()
                server.accept().use { s ->
                    s.getInputStream().read(ByteArray(8_192))
                    s.getOutputStream().write("HTTP/1.1 200 OK\r\nContent-Length: 5000000\r\n$unpacks\r\n\r\n{".toByteArray())
                    Thread.sleep(1_300)
                    assertEquals("not yet", before, wire.calls.size)
                }
                until("the other phone was asked") { wire.calls.size == before + 1 }
            }
            // There is none.
            var before = wire.calls.size
            knows(tablet)
            screenOn()
            Thread.sleep(600)
            assertEquals(before + 1, wire.calls.size)

            // The phone waits for a file from the other one, and for as long as it does.
            knows(quick, tablet)
            val clip = JSONObject().put("created_at", "").put("id", "x").put("origin", "other").put("origin_name", "Other").put("stamp", Long.MAX_VALUE - 1).put("kind", "file").put("name", "x").put("size", 5).put("sha256", "0".repeat(64))
            assertTrue(phone.node.accept(clip, "test"))
            val waits = thread { phone.node.fetchBlob(clip, listOf(60_000L)) }
            until("it has looked for the file once") { wire.calls.any { "/v1/blob/" in it.first.head } }
            Thread.sleep(200)
            fun hellos() = wire.calls.count { "/v1/hello" in it.first.head }
            before = hellos()
            knows(quick, tablet)
            screenOn()
            Thread.sleep(600)
            assertEquals(before + 1, hellos())
            phone.node.sendText("newer")
            waits.join(10_000)
            assertFalse(waits.isAlive)
            before = hellos()
            knows(computer("in step", 0, JSONObject(phone.node.newest!!.toString())).first, tablet)
            screenOn()
            Thread.sleep(1_300)
            assertEquals(before, hellos())
        }
    }

    @Test fun `a long text is waited for as long as it comes fast enough`() {
        val text = Base64.getEncoder().encodeToString(some(900_000, 1))
        val pc = device("PC")
        pc.node.sendText(text)
        val body = JSONObject().put("me", PeerNode.PeerInfo("slow", "Slow", "linux", "").json()).put("clock", 0).put("newest", pc.node.newest).put("peers", JSONArray()).toString().toByteArray()
        // A second is a fifth of the time a device gets to answer: 100 ms here.
        for ((takesMs, asksTheOther) in listOf(900L to false, 6_000L to true)) {
            val phone = device("Phone $takesMs")
            ServerSocket(0, 5, InetAddress.getByName("127.0.0.1")).use { server ->
                val slow = thread { phone.node.greet("127.0.0.1:${server.localPort}") }
                val sends = thread {
                    server.accept().use { s ->
                        s.getOutputStream().write("HTTP/1.1 200 OK\r\nContent-Length: ${body.size}\r\n$unpacks\r\n\r\n".toByteArray())
                        val pieces = 60
                        val piece = body.size / pieces + 1
                        for (i in 0 until pieces) {
                            if (phone.text == text) break
                            Thread.sleep(takesMs / pieces)
                            s.getOutputStream().write(body, i * piece, minOf(piece, body.size - i * piece))
                        }
                    }
                }
                Thread.sleep(100)
                Relay(pc.addr).use { wire ->
                    assertTrue(phone.node.greet(wire.addr))
                    assertEquals(text, phone.text)
                    assertEquals("$takesMs ms", asksTheOther, wire.last.second.size > 100_000)
                }
                sends.join(10_000); slow.join(10_000)
            }
        }
    }

    @Test fun `packed pieces of nothing don't go on for ever`() {
        val (a, b) = pair()
        a.node.sendFile("x".repeat(5_000).byteInputStream(), "x.txt", "text/plain")
        val clip = b.applied.last()
        // An empty block, over and over: 40 MB of them, if nobody hangs up.
        val nothing = ByteArray(100_000) { i -> if (i % 5 < 3) 0 else -1 }
        for (what in listOf("file", "hello")) ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
            var sent = 0L
            val t = thread {
                server.accept().use { s ->
                    s.getInputStream().read(ByteArray(8_192))
                    s.getOutputStream().write("HTTP/1.1 200 OK\r\n$isPacked\r\nConnection: close\r\n\r\n".toByteArray())
                    runCatching { repeat(400) { s.getOutputStream().write(nothing); sent += nothing.size } }
                }
            }
            val addr = "127.0.0.1:${server.localPort}"
            if (what == "file") { via(b, "a", addr); assertNull(b.node.fetchBlob(clip)) } else assertFalse(b.node.greet(addr))
            t.join(10_000)
            assertTrue("$what: $sent bytes", sent < if (what == "file") 8_000_000 else 30_000_000)
        }
        assertEquals(emptyList<String>(), b.blobDir.list()!!.toList())
        assertEquals("x.txt", b.node.newest!!.getString("name"))
    }

    @Test fun `a hello with the longest clip in it is read, and no longer one`() {
        val (a, b) = pair()
        fun hello(size: Int): ByteArray {
            val clip = JSONObject().put("created_at", "").put("id", "x").put("origin", "z").put("origin_name", "Z").put("stamp", Long.MAX_VALUE - 1).put("kind", "text").put("size", 5).put("sha256", "x").put("text", "")
            val rest = JSONObject().put("me", PeerNode.PeerInfo("z", "Z", "linux", "").json()).put("clock", 0).put("newest", clip).put("peers", JSONArray()).toString()
            return rest.replace("\"text\":\"\"", "\"text\":\"" + "x".repeat(size - rest.length) + "\"").toByteArray()
        }
        // The clip alone can be as long as a body, 16 MiB.
        val body = 16 * 1024 * 1024
        for ((d, packed) in listOf(a to true, b to false)) {
            fun answer(size: Int) = hello(size).let { if (packed) answer("200 OK", deflated(it), isPacked) else answer("200 OK", it) }
            assertFalse(d.node.greet(scripted(answer(body + 70_000)).first))
            assertEquals("first", d.text)
            assertTrue(d.node.greet(scripted(answer(body + 60_000)).first))
            assertTrue(d.text!!.length > body)
        }

        // One without an end: 60 MB, if nobody hangs up.
        ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
            var sent = 0
            val t = thread {
                server.accept().use { s ->
                    s.getInputStream().read(ByteArray(8_192))
                    s.getOutputStream().write("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"x\": \"".toByteArray())
                    val piece = ByteArray(100_000) { 'x'.code.toByte() }
                    runCatching { repeat(600) { s.getOutputStream().write(piece); sent += piece.size } }
                }
            }
            assertFalse(a.node.greet("127.0.0.1:${server.localPort}"))
            t.join(10_000)
            assertTrue("$sent bytes", sent < 40_000_000)
        }
    }

    @Test fun `nobody is sent on to another address`() {
        val (a, b) = pair()
        a.node.sendFile("hello".byteInputStream(), "report.pdf", "application/pdf")
        val clip = b.applied.last()
        ServerSocket(0, 5, InetAddress.getByName("127.0.0.1")).use { elsewhere ->
            elsewhere.soTimeout = 200
            for (status in listOf("301 Moved Permanently", "302 Found", "303 See Other", "307 Temporary Redirect", "308 Permanent Redirect")) {
                fun sentOn() = scripted(answer(status, ByteArray(0), "Location: http://127.0.0.1:${elsewhere.localPort}/")).first.also { via(b, "a", it) }
                assertFalse(b.node.greet(sentOn()))
                sentOn(); assertNull(b.node.fetchBlob(clip))
                sentOn(); assertFalse(b.node.sendText("for A $status"))
                assertTrue(status, runCatching { elsewhere.accept() }.isFailure)
            }
        }
    }

    @Test fun `a clip that was applied isn't applied again after a restart`() {
        val saved = device("Saved"); val b = device("B")
        b.node.greet(saved.addr)
        b.node.sendText("first")
        saved.sleep()
        var alive = true
        val store = object : PeerStore by saved {
            override var newest: String?
                get() = saved.newest
                set(v) { if (alive) saved.newest = v }
        }
        val applied = CopyOnWriteArrayList<String>()
        fun start(onClip: (PeerNode) -> Unit = {}): PeerNode {
            lateinit var node: PeerNode
            node = PeerNode(store, 0, onClip = { applied += it.getString("text"); onClip(node) })
            node.listen()
            assertTrue(node.greet(b.addr))
            return node
        }
        // Android ends the app when a text is on the clipboard, and not on the disk yet.
        var node = start { alive = false }
        b.node.sendText("second")
        node.stop()
        assertEquals("first", JSONObject(saved.newest!!).getString("text"))
        alive = true
        node = start()
        assertEquals("second", node.newest!!.getString("text"))
        until("second saved") { saved.newest?.let { JSONObject(it).optString("text") } == "second" }
        assertEquals("second", JSONObject(saved.newest!!).getString("text"))
        assertEquals(listOf("second"), applied)
        // The same copied again is news.
        b.node.sendText("second")
        assertEquals(listOf("second", "second"), applied)
        node.stop()

        // The service ends at that moment: the clip is saved all the same.
        node = start { it.stop() }
        b.node.sendText("third")
        assertEquals("third", applied.last())
        assertEquals("third", JSONObject(saved.newest!!).getString("text"))
        node.stop()
    }

    @Test fun `of two texts at once, the newer one counts as applied`() {
        val saved = device("Saved"); val b = device("B")
        b.node.greet(saved.addr)
        b.node.sendText("first")
        saved.sleep()
        val older = JSONObject(saved.newest!!).put("id", "older").put("stamp", b.node.newest!!.getLong("stamp") + 1).put("text", "older")
        val newer = JSONObject(older.toString()).put("id", "newer").put("stamp", older.getLong("stamp") + 1).put("text", "newer")
        val store = object : PeerStore by saved {
            // Android ends the app before one of them is on the disk.
            override var newest: String?
                get() = saved.newest
                set(_) = Unit
        }
        val applied = CopyOnWriteArrayList<String>()
        lateinit var node: PeerNode
        var meanwhile: Thread? = null
        val slow = object : PeerStore by store {
            override var lastApplied: String?
                get() {
                    // The newer one comes while the older one is looked into.
                    if (meanwhile == null) meanwhile = thread { node.accept(JSONObject(newer.toString()), "test") }.also { it.join(5_000) }
                    return saved.lastApplied
                }
                set(v) { saved.lastApplied = v }
        }
        node = PeerNode(slow, 0, onClip = { applied += it.getString("text") })
        node.listen()
        node.accept(older, "test")
        assertEquals("newer", node.newest!!.getString("text"))
        node.stop()

        node = PeerNode(store, 0, onClip = { applied += it.getString("text") })
        node.listen()
        assertEquals("first", node.newest!!.getString("text"))
        assertTrue(node.accept(newer, "test"))
        assertEquals(1, applied.count { it == "newer" })
        node.stop()
    }

    @Test fun `a text that comes slowly is taken all the same`() {
        val (a, b) = pair()
        val text = Base64.getEncoder().encodeToString(some(22_000, 1))
        val clip = JSONObject(b.newest!!).put("id", "x").put("stamp", b.node.newest!!.getLong("stamp") + 1).put("text", text)
        val body = JSONObject().put("me", PeerNode.PeerInfo("slow", "Slow", "linux", "").json()).put("clock", 0).put("newest", clip).put("peers", JSONArray()).toString().toByteArray()
        ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
            // 3 kB/s: what is left of a slow connection when several devices answer at once.
            thread(isDaemon = true) {
                runCatching {
                    server.accept().use { s ->
                        s.getInputStream().read(ByteArray(8_192))
                        s.getOutputStream().write("HTTP/1.1 200 OK\r\nContent-Length: ${body.size}\r\n\r\n".toByteArray())
                        for (i in body.indices step 1_000) { Thread.sleep(333); s.getOutputStream().write(body, i, minOf(1_000, body.size - i)) }
                    }
                }
            }
            assertTrue(a.node.greet("127.0.0.1:${server.localPort}"))
            assertEquals(text, a.text)
        }
    }

    @Test fun `an origin that is too long for a header stays out of it`() {
        val (a, b) = pair()
        Relay(b.addr).use { wire ->
            for ((i, length) in listOf(200, 201, 9_000).withIndex()) {
                val clip = JSONObject(a.newest!!).put("id", "x$i").put("origin", "z".repeat(length)).put("stamp", a.node.newest!!.getLong("stamp") + 1)
                assertTrue(a.node.accept(clip, "test"))
                assertTrue("$length", a.node.greet(wire.addr))
                assertEquals("$length", length <= 200, wire.calls.first { it.first.head.startsWith("GET") }.first.header("X-TailClip-Have") != null)
                wire.forget()
            }
        }
    }

    @Test fun `a device that answers byte by byte isn't listened to for ever`() {
        val (a, _) = pair()
        fun watching() = Thread.getAllStackTraces().values.any { all -> all.any { "ScheduledThreadPoolExecutor" in it.className } }
        val starts = listOf("HTTP/1.1 200 OK\r\nX: ", "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n{", "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n$isPacked\r\n\r\n")
        val calls = starts.map { start ->
            val server = ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))
            thread(isDaemon = true) {
                runCatching {
                    server.accept().use { s ->
                        s.getInputStream().read(ByteArray(8_192))
                        s.getOutputStream().write(start.toByteArray())
                        // Empty blocks, where it is packed.
                        repeat(60) { i -> Thread.sleep(500); s.getOutputStream().write(if (isPacked in start) (if (i % 5 < 3) 0 else 255) else ' '.code) }
                    }
                }
            }
            thread { assertFalse(a.node.greet("127.0.0.1:${server.localPort}")) }
        }
        val end = System.nanoTime() + 13_000_000_000
        for ((start, call) in starts.zip(calls)) {
            call.join(maxOf(1, (end - System.nanoTime()) / 1_000_000))
            assertFalse(start, call.isAlive)
        }
        until("nobody watches them any more") { !watching() }
    }

    @Test fun `the bytes of a text are counted without making them`() {
        for (s in listOf("", "plain", "ünïcode ✓", "🙂 and 請求書", "\u007f\u0080\u07ff\u0800\uffff")) assertEquals(s, s.toByteArray().size, utf8Size(s))
    }

    /** A device that `answers` whatever it is asked but hellos. Those it answers after `helloMs`, or never. */
    private fun busy(helloMs: () -> Long?, answers: (OutputStream) -> Unit): String {
        val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
        thread(isDaemon = true) {
            while (true) {
                val s = server.accept()
                thread(isDaemon = true) {
                    runCatching {
                        val input = s.getInputStream()
                        val head = StringBuilder()
                        while (!head.endsWith("\r\n\r\n")) head.append(input.read().toChar())
                        input.readNBytes(head.lines().find { it.startsWith("Content-Length:", ignoreCase = true) }?.substringAfter(':')?.trim()?.toInt() ?: 0)
                        if (!head.startsWith("GET /v1/hello ")) s.use { answers(it.getOutputStream()) }
                        else helloMs()?.let { ms -> Thread.sleep(ms); s.use { it.getOutputStream().write(answer("200 OK", "{}".toByteArray(), unpacks)) } }
                    }
                }
            }
        }
        return "127.0.0.1:${server.localPort}"
    }

    @Test fun `only a device that goes silent over something long is offline, until it goes on`() {
        val failed = CopyOnWriteArrayList<Throwable>()
        fun TestDevice.shows() = node.peers.value["b"]!!.online
        fun TestDevice.untilLost() {
            val since = System.nanoTime()
            until("it is shown as offline") { !shows() }
            assertTrue("no more than a slow connection takes", (System.nanoTime() - since) / 1_000_000 > 5_000)
        }
        fun side(name: String, work: (TestDevice) -> Unit): Thread {
            val a = device(name)
            return thread { runCatching { work(a) }.onFailure { failed += it } }
        }
        val text = "a long text ".repeat(250_000)
        val all = listOf(
            side("text") { a ->
                var helloMs: Long? = null
                var answered = false
                via(a, "b", busy({ helloMs }) { out ->
                    a.untilLost()
                    helloMs = 0
                    until("it answers again, though not to the text yet") { a.shows() }
                    out.write(answer("200 OK", took))
                    answered = true
                })
                assertFalse("nobody waits for what may never get there", a.node.sendText(text))
                until("the text is there after all") { answered }
                Thread.sleep(500)
                assertTrue(a.shows())
            },
            side("file") { a ->
                val data = some(200_000, 5)
                via(a, "b", busy({ null }) { out ->
                    val whole = answer("200 OK", data)
                    out.write(whole, 0, 100_000)
                    // What is known about it can change meanwhile.
                    a.node.peers.value = mapOf("b" to PeerNode.Peer(a.node.peers.value["b"]!!.info.copy(name = "New name", addr = "127.0.0.1:9"), true))
                    a.untilLost()
                    out.write(whole, 100_000, whole.size - 100_000)
                })
                val clip = JSONObject().put("created_at", "").put("id", "x").put("origin", "b").put("origin_name", "B").put("stamp", 5).put("kind", "file").put("name", "x").put("size", data.size).put("sha256", PeerNode.sha256Hex(data))
                assertArrayEquals(data, a.node.fetchBlob(clip)?.readBytes())
                assertTrue(a.shows())
                assertEquals("New name" to "127.0.0.1:9", a.node.peers.value["b"]!!.info.run { name to addr })
            },
            // The connection is full of the text, so that even a short answer takes seconds. The text has the
            // time that one of its length takes, not that of the few bytes it packs to.
            side("slow") { a ->
                via(a, "b", scripted(answer("200 OK", took, unpacks)).first)
                a.node.sendText("short")
                val always = AtomicInteger()
                via(a, "b", busy({ 2_500 }) { out ->
                    repeat(110) { Thread.sleep(100); if (a.shows()) always.incrementAndGet() }
                    out.write(answer("200 OK", took))
                })
                assertTrue(a.node.sendText(text))
                assertEquals(110, always.get())
                assertTrue(a.shows())
            },
        )
        all.forEach { it.join(60_000) }
        failed.firstOrNull()?.let { throw it }
    }

    @Test fun `a short text outlasts a pause like a long one`() {
        val failed = CopyOnWriteArrayList<Throwable>()
        val all = listOf(7, 12).map { pause ->
            val a = device("A$pause")
            thread {
                runCatching {
                    // Nothing gets through for so many seconds, as on a train.
                    val end = System.nanoTime() + pause * 1_000_000_000L
                    fun left() = maxOf(0, (end - System.nanoTime()) / 1_000_000)
                    val clips = AtomicInteger()
                    via(a, "b", busy({ left() }) { out -> clips.incrementAndGet(); Thread.sleep(left()); out.write(answer("200 OK", took)) })
                    val sent = a.node.sendText("on its way")
                    // One that says nothing at all for 10 s may have gone.
                    if (pause < 10) assertTrue(sent && a.node.peers.value["b"]!!.online)
                    until("it is online again") { left() == 0L && a.node.peers.value["b"]!!.online }
                    // Nor is it given up now.
                    Thread.sleep(1_000)
                    assertTrue(a.node.peers.value["b"]!!.online)
                    assertEquals(1, clips.get())
                }.onFailure { failed += it }
            }
        }
        all.forEach { it.join(60_000) }
        failed.firstOrNull()?.let { throw it }
    }

    @Test fun `a frozen device is offline soon, and nobody waits for it any longer`() {
        val failed = CopyOnWriteArrayList<Throwable>()
        val all = listOf(false, true).map { give ->
            val a = device("A$give")
            thread {
                runCatching {
                    // The system still takes its calls, and nobody answers them.
                    via(a, "b", busy({ null }) { Thread.sleep(60_000) })
                    val started = System.nanoTime()
                    assertFalse(a.node.sendText("short", to = a.node.peers.value["b"]!!.info.takeIf { give }))
                    val took = (System.nanoTime() - started) / 1_000_000
                    assertTrue("$took ms", took in 5_000..20_000)
                    assertFalse(a.node.peers.value["b"]!!.online)
                }.onFailure { failed += it }
            }
        }
        all.forEach { it.join(60_000) }
        failed.firstOrNull()?.let { throw it }
    }

    @Test fun `a text that waits for its answer holds up no newer one`() {
        val a = device("A")
        val clips = AtomicInteger()
        via(a, "b", busy({ 0 }) { out -> if (clips.incrementAndGet() == 1) Thread.sleep(7_000); out.write(answer("200 OK", took)) })
        val older = thread { a.node.sendText("older") }
        until("it is on its way") { clips.get() == 1 }
        val started = System.nanoTime()
        assertTrue(a.node.sendText("newer"))
        assertTrue((System.nanoTime() - started) / 1_000_000 < 4_000)
        older.join(30_000)
        assertEquals("newer", a.text)
        assertTrue(a.node.peers.value["b"]!!.online)
        assertEquals(2, clips.get())
    }

    /**
     * A disk that can't be read any more cuts its file off at the same place each time, and a file that
     * was changed since is wrong each time. Neither calls for the other.
     */
    @Test fun `files that never get here aren't asked for without a pause`() {
        val b = device("B")
        val data = List(4) { some(2_000, it + 1L) }
        val (cut, wrong, missing, good) = data.mapIndexed { i, d -> clipOf(d).put("stamp", i + 1) }
        Held(b).use { held ->
            val asked = CopyOnWriteArrayList<Int>()
            thread(isDaemon = true) {
                runCatching {
                    while (true) {
                        val (head, s) = held.next()
                        val n = data.indexOfFirst { PeerNode.sha256Hex(it) in head }
                        asked += n
                        s.use { it.getOutputStream().write(when (n) {
                            0 -> answer("200 OK", data[0]).let { a -> a.copyOf(a.size - 1_000) }
                            1 -> answer("200 OK", some(2_000, 9))
                            2 -> answer("404 Not Found", ByteArray(0))
                            else -> answer("200 OK", data[3])
                        }) }
                    }
                }
            }
            fun times(n: Int) = asked.count { it == n }
            val others = listOf(wrong, missing).onEach { b.node.recent.add(it) }.map { thread(isDaemon = true) { b.node.fetchBlob(it, listOf(60_000L), asked = true) } }
            b.node.accept(cut, "test")
            var got: File? = null
            val tries = thread(isDaemon = true) { got = b.node.fetchBlob(cut, listOf(400L, 400L, 400L)) }
            tries.join(20_000)
            assertFalse("asked $asked", tries.isAlive)
            assertNull(got)
            // Java itself may ask once more.
            assertTrue("asked $asked", times(0) in 4..8 && times(1) <= 2 && times(2) <= 2)

            // A file that does get here shows that the device is there, whether it counted as online or not.
            for (online in listOf(true, false)) {
                b.node.peers.value = mapOf("held" to PeerNode.Peer(held.info, online))
                b.node.drop(good.getString("sha256"))
                val before = times(2)
                assertNotNull(b.node.fetchBlob(good))
                until("the one that waits was told") { times(2) > before }
            }
            assertTrue(others.all { it.isAlive })
        }
    }

    @Test fun `a device that turns down the key is not online`() {
        val b = device("B")
        Held(b).use { held ->
            fun refuse(work: () -> Unit) {
                val calling = thread { work() }
                held.next().second.use { it.getOutputStream().write(answer("401 Unauthorized", ByteArray(0))) }
                held.hangUpUntil(calling)
                assertFalse(b.node.peers.value["held"]!!.online)
            }
            refuse { b.node.sendText("a long text ".repeat(250_000)) }
            refuse { b.node.fetchBlob(clipOf(some(100, 1))) }
        }
    }

    @Test fun `a phone that has left the group asks nobody whether they are there`() {
        val b = device("B")
        Held(b).use { held ->
            val fetching = thread { b.node.fetchBlob(clipOf(some(100_000, 1))) }
            val (_, waiting) = held.next()
            b.node.leave()
            assertTrue(held.isLeftAlone(4_000))
            waiting.close()
            held.close()
            fetching.join(20_000)
        }
    }

    @Test fun `a long text may stand still on its way here`() {
        val a = device("A", timeoutMs = 2_000)
        val clip = JSONObject().put("created_at", "").put("id", "x").put("origin", "b").put("origin_name", "B").put("stamp", 5).put("kind", "text").put("text", long).put("size", long.length).put("sha256", "x").toString().toByteArray()
        Socket("127.0.0.1", a.addr.substringAfter(':').toInt()).use { s ->
            s.soTimeout = 20_000
            val auth = "X-TailClip-Key: ${PeerNode.requestToken(Base64.getUrlDecoder().decode(key))}"
            s.getOutputStream().write("POST /v1/clip HTTP/1.1\r\n$auth\r\nContent-Length: ${clip.size}\r\n\r\n".toByteArray() + clip.copyOf(1_000))
            Thread.sleep(3_000)
            s.getOutputStream().write(clip.copyOfRange(1_000, clip.size))
            assertEquals(200, Message(s.getInputStream().readBytes()).status)
        }
        assertEquals(long, a.text)
    }

    @Test fun `holdAgain returns false instead of throwing when blob storage is unwritable`() {
        val a = device("A")
        val data = "hello".toByteArray()
        a.node.sendFile(data.inputStream(), "note.txt", "text/plain")
        val clip = a.node.newest!!
        // Replace blobDir with a regular file so File.createTempFile throws IOException.
        a.blobDir.deleteRecursively()
        a.blobDir.writeText("blocked")
        val src = FileBundle.Source("note.txt") { data.inputStream() }
        assertFalse(a.node.holdAgain(clip, listOf(src)))
    }

    @Test fun `liveness probes omit clip bodies`() {
        val a = device("A")
        val have = CopyOnWriteArrayList<String>()
        val probe = CountDownLatch(1)
        val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
        val t = thread(isDaemon = true) {
            server.use {
                while (true) {
                    val s = try { server.accept() } catch (_: IOException) { break }
                    thread(isDaemon = true) {
                        runCatching {
                            s.use {
                                val input = it.getInputStream()
                                val head = StringBuilder()
                                while (!head.endsWith("\r\n\r\n")) head.append(input.read().toChar())
                                val text = head.toString()
                                val length = text.lines().find { l -> l.startsWith("Content-Length:", ignoreCase = true) }?.substringAfter(':')?.trim()?.toInt() ?: 0
                                input.readNBytes(length)
                                if (text.startsWith("GET /v1/hello ")) {
                                    text.lines().find { l -> l.startsWith("X-TailClip-Have:", ignoreCase = true) }?.substringAfter(':')?.trim()?.let(have::add)
                                    it.getOutputStream().write(answer("200 OK", "{}".toByteArray()))
                                    probe.countDown()
                                } else {
                                    probe.await(10, TimeUnit.SECONDS)
                                    it.getOutputStream().write(answer("200 OK", took))
                                }
                            }
                        }
                    }
                }
            }
        }
        try {
            via(a, "b", "127.0.0.1:${server.localPort}")
            assertTrue(a.node.sendText("first"))
            assertTrue("liveness probe arrived", probe.await(10, TimeUnit.SECONDS))
            assertEquals("${Long.MAX_VALUE}-${a.id}", have.firstOrNull())
            val b = device("B")
            b.node.sendText(long, "<b>$long</b>")
            val newest = ask(b, "GET /v1/hello", "X-TailClip-Have: ${have.first()}").json.getJSONObject("newest")
            assertTrue(newest.isNull("text"))
            assertTrue(newest.isNull("html"))
        } finally {
            server.close()
            t.join(5_000)
        }
    }

    @Test fun `an in-flight post does not revert a concurrent peer rename`() {
        val a = device("A")
        val arrived = CountDownLatch(1)
        val release = CountDownLatch(1)
        val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
        val t = thread(isDaemon = true) {
            server.use {
                it.accept().use { s ->
                    val input = s.getInputStream()
                    val head = StringBuilder()
                    while (!head.endsWith("\r\n\r\n")) head.append(input.read().toChar())
                    val length = head.toString().lines().find { l -> l.startsWith("Content-Length:", ignoreCase = true) }?.substringAfter(':')?.trim()?.toInt() ?: 0
                    input.readNBytes(length)
                    arrived.countDown()
                    release.await(10, TimeUnit.SECONDS)
                    s.getOutputStream().write(answer("200 OK", took))
                }
            }
        }
        try {
            val oldInfo = PeerNode.PeerInfo("b", "Old B", "linux", "127.0.0.1:${server.localPort}", "0.31.0")
            a.node.peers.value = mapOf("b" to PeerNode.Peer(oldInfo, true))
            val sent = AtomicBoolean()
            val sending = thread { sent.set(a.node.sendText("hello")) }
            assertTrue(arrived.await(10, TimeUnit.SECONDS))
            val updated = PeerNode.PeerInfo("b", "Renamed B", "linux", "127.0.0.1:9", "0.32.0")
            a.node.peers.value = mapOf("b" to PeerNode.Peer(updated, false))
            release.countDown()
            sending.join(10_000)
            assertTrue(sent.get())
            val peer = a.node.peers.value["b"]!!
            assertEquals(updated, peer.info)
            assertTrue(peer.online)
        } finally {
            release.countDown()
            server.close()
            t.join(5_000)
        }
    }

    @Test fun `removing a peer clears its capabilities and an in-flight post does not resurrect it`() {
        val a = device("A")
        val arrived = CountDownLatch(1)
        val release = CountDownLatch(1)
        val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
        val t = thread(isDaemon = true) {
            server.use {
                it.accept().use { s ->
                    val input = s.getInputStream()
                    val head = StringBuilder()
                    while (!head.endsWith("\r\n\r\n")) head.append(input.read().toChar())
                    val length = head.toString().lines().find { l -> l.startsWith("Content-Length:", ignoreCase = true) }?.substringAfter(':')?.trim()?.toInt() ?: 0
                    input.readNBytes(length)
                    arrived.countDown()
                    release.await(10, TimeUnit.SECONDS)
                    s.getOutputStream().write(answer("200 OK", took, unpacks))
                }
            }
        }
        try {
            via(a, "b", "127.0.0.1:${server.localPort}")
            val sending = thread { a.node.sendText("hello") }
            assertTrue(arrived.await(10, TimeUnit.SECONDS))
            a.node.peers.value = mapOf("b" to a.node.peers.value["b"]!!.copy(online = false))
            a.node.remove("b")
            assertNull(a.node.peers.value["b"])
            release.countDown()
            sending.join(10_000)
            assertNull("in-flight post must not resurrect a removed peer", a.node.peers.value["b"])
        } finally {
            release.countDown()
            server.close()
            t.join(5_000)
        }

        val (c, d) = pair()
        d.sleep()
        c.node.catchUp("test")
        until("C notices D is offline") { !c.sees(d) }
        c.node.remove(d.id)
        d.wake()
        Relay(d.addr).use { wire ->
            via(c, d.id, wire.addr)
            assertTrue(c.node.sendText(long))
            assertFalse("capabilities were cleared on remove", wire.last.first.packed)
        }
    }

    @Test fun `a bundle from a local file source is read without a temporary copy`() {
        val dir = Files.createTempDirectory("tailclip-zip").toFile()
        try {
            val cache = File(dir, "cache").apply { mkdirs() }
            val local = File(dir, "blob")
            val packed = FileBundle.pack(
                listOf(FileBundle.Source("a.txt") { "alpha".byteInputStream() }, FileBundle.Source("b.txt") { "beta".byteInputStream() }),
                local,
            )!!
            val clip = Clip("1", "file", null, packed.name, "application/zip", local.length(), PeerNode.sha256Hex(local.readBytes()), "PC", "linux", "", items = packed.items)

            val localSource = object : ClipSource {
                override fun read(clip: Clip) = throw AssertionError("must not read stream when local file exists")
                override fun file(clip: Clip) = local
            }
            val names = Incoming.withZip(clip, localSource, cache) { zip ->
                assertEquals(local, zip)
                assertEquals(emptyList<String>(), cache.list()!!.toList())
                FileBundle.of(zip)!!.use { it.files.map { f -> f.path } }
            }
            assertEquals(listOf("a.txt", "b.txt"), names)
            assertTrue("local blob is preserved", local.isFile)

            val streamSource = ClipSource { local.inputStream() }
            val fallbackNames = Incoming.withZip(clip, streamSource, cache) { zip ->
                assertEquals(cache, zip.parentFile)
                assertTrue(zip != local)
                FileBundle.of(zip)!!.use { it.files.map { f -> f.path } }
            }
            assertEquals(listOf("a.txt", "b.txt"), fallbackNames)
            assertEquals("temp zip deleted", emptyList<String>(), cache.list()!!.toList())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test fun `newest clip persistence runs off the request thread, coalesces bursts, and tolerates disk failures`() {
        val saved = device("Saved")
        val firstWriteStarted = CountDownLatch(1)
        val allowWrite = CountDownLatch(1)
        val written = CopyOnWriteArrayList<String>()
        val fail = AtomicBoolean()
        val store = object : PeerStore by saved {
            override var newest: String?
                get() = saved.newest
                set(v) {
                    if (fail.get()) throw IOException("no space left")
                    if (v != null && written.isEmpty()) {
                        firstWriteStarted.countDown()
                        allowWrite.await(10, TimeUnit.SECONDS)
                    }
                    if (v != null) written += JSONObject(v).getString("text")
                    saved.newest = v
                }
        }
        val node = PeerNode(store, 0)
        node.listen()
        val b = device("B")
        try {
            assertTrue(b.node.greet(node.me().addr))
            val started = System.nanoTime()
            assertTrue(b.node.sendText("m1"))
            assertTrue("request did not block on disk", (System.nanoTime() - started) / 1_000_000 < 2_000)
            assertTrue(firstWriteStarted.await(5, TimeUnit.SECONDS))
            for (i in 2..6) assertTrue(b.node.sendText("m$i"))
            allowWrite.countDown()
            until("latest clip persisted") { saved.newest?.let { JSONObject(it).optString("text") } == "m6" }
            assertTrue("coalesced writes: $written", written.size < 6)
            assertEquals("m6", written.last())

            fail.set(true)
            assertTrue(b.node.sendText("during-full"))
            assertEquals("during-full", node.newest!!.getString("text"))
            Thread.sleep(100)
            fail.set(false)
            assertTrue(b.node.sendText("after-full"))
            until("recovered after disk full") { saved.newest?.let { JSONObject(it).optString("text") } == "after-full" }

            fail.set(true)
            assertTrue(b.node.sendText("on-stop"))
        } finally {
            allowWrite.countDown()
            node.stop()
        }
    }

    @Test fun `fetching an aged cached blob refreshes its timestamp so cleanup keeps it`() {
        val (a, _) = pair()
        val data = "aged cached blob".toByteArray()
        val agedSha = a.node.sendFile(data.inputStream(), "aged.bin", "application/octet-stream").first
        val agedClip = a.node.newest!!
        val others = (1..5).map { i -> a.node.sendFile("other $i".byteInputStream(), "$i.bin", "application/octet-stream").first }

        val now = System.currentTimeMillis()
        val agedFile = a.node.blob(agedSha)!!
        agedFile.setLastModified(now - 7_200_000)
        others.forEach { a.node.blob(it)!!.setLastModified(now - 3_600_000) }

        val fetched = a.node.fetchBlob(agedClip)
        assertEquals(agedFile, fetched)
        assertTrue("timestamp refreshed", agedFile.lastModified() > System.currentTimeMillis() - 60_000)

        // Trigger clearOut with enough newer blobs that an unrefreshed aged blob would be evicted.
        repeat(5) { i -> a.node.sendFile("newer $i".byteInputStream(), "n$i.bin", "application/octet-stream") }
        assertNotNull("aged blob preserved by clearOut", a.node.blob(agedSha))
        assertArrayEquals(data, a.node.blob(agedSha)!!.readBytes())
        assertTrue("older untouched blobs were cleared out", others.any { a.node.blob(it) == null })
    }

    @Test fun `clock initializes to at least the saved newest clip stamp after crash`() {
        val saved = device("Saved")
        val futureStamp = System.currentTimeMillis() + 600_000L
        val clip = JSONObject()
            .put("id", "ahead")
            .put("origin", "other")
            .put("origin_name", "Other")
            .put("stamp", futureStamp)
            .put("kind", "text")
            .put("text", "from future")
            .put("size", 11)
            .put("sha256", PeerNode.sha256Hex("from future".toByteArray()))
            .put("created_at", "")
        saved.newest = clip.toString()
        saved.clock = 1L // Simulate SharedPreferences.apply() lost on process kill.

        val restarted = PeerNode(saved, 0)
        restarted.listen()
        try {
            restarted.sendText("local after restart")
            assertTrue("clock must not regress behind saved newest clip", restarted.newest!!.getLong("stamp") > futureStamp)
        } finally {
            restarted.stop()
        }
    }

    @Test fun `fetchBlob respects metered allowed gate and wakes immediately on leave`() {
        val a = device("A")
        val data = "gated payload".toByteArray()
        val sha = PeerNode.sha256Hex(data)
        val clip = JSONObject()
            .put("id", "g1")
            .put("origin", "b")
            .put("origin_name", "B")
            .put("stamp", System.currentTimeMillis() + 10)
            .put("kind", "file")
            .put("name", "g.bin")
            .put("size", data.size)
            .put("sha256", sha)
            .put("created_at", "")

        val calls = AtomicInteger()
        val serve = AtomicBoolean(false)
        val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
        val t = thread(isDaemon = true) {
            server.use {
                while (true) {
                    val s = try { it.accept() } catch (_: IOException) { break }
                    runCatching {
                        s.use {
                            val input = it.getInputStream()
                            val head = StringBuilder()
                            while (!head.endsWith("\r\n\r\n")) head.append(input.read().toChar())
                            calls.incrementAndGet()
                            if (serve.get()) it.getOutputStream().write(answer("200 OK", data))
                            else it.getOutputStream().write(answer("404 Not Found", ByteArray(0)))
                        }
                    }
                }
            }
        }
        try {
            via(a, "b", "127.0.0.1:${server.localPort}")
            assertTrue(a.node.accept(clip, "test"))
            val unmetered = AtomicBoolean(false)
            var got: File? = null
            val fetching = thread { got = a.node.fetchBlob(clip, listOf(60_000L), allowed = { unmetered.get() }) }
            until("initial attempt ran") { calls.get() >= 1 }
            Thread.sleep(150)
            val beforeStir = calls.get()
            serve.set(true)
            a.node.stir()
            Thread.sleep(200)
            assertEquals("must not fetch while allowed() is false", beforeStir, calls.get())

            unmetered.set(true)
            a.node.stir()
            fetching.join(5_000)
            assertFalse("fetch should finish promptly once allowed", fetching.isAlive)
            assertArrayEquals(data, got?.readBytes())
        } finally {
            server.close()
            t.join(5_000)
        }

        // Parked asked=true fetch must exit promptly when leave() is called.
        val b = device("B")
        via(b, "off", "127.0.0.1:1")
        b.node.recent.add(clip)
        var afterLeave: File? = File("sentinel")
        val started = System.nanoTime()
        val waiting = thread { afterLeave = b.node.fetchBlob(clip, listOf(60_000L), asked = true) }
        Thread.sleep(200)
        b.node.leave()
        waiting.join(3_000)
        assertFalse("leave() must wake parked fetchBlob", waiting.isAlive)
        assertNull(afterLeave)
        assertTrue((System.nanoTime() - started) / 1_000_000 < 4_000)
    }

    @Test fun `compareVersions treats pre-releases as older than final release`() {
        assertTrue(compareVersions("1.0.0", "1.0.0-rc1") > 0)
        assertTrue(compareVersions("1.0.0-rc1", "1.0.0") < 0)
        assertEquals(0, compareVersions("1.0.0-rc1", "1.0.0-rc2"))
        assertEquals(0, compareVersions("0.35.0", "0.35.0"))
        assertTrue(compareVersions("0.35.0", "0.34.0") > 0)
    }

    @Test fun `removing a clip right as a slow peer accepts aborts download promptly`() {
        val a = device("A")
        val data = "never answered".toByteArray()
        val sha = PeerNode.sha256Hex(data)
        val clip = JSONObject()
            .put("id", "slow-cancel")
            .put("origin", "b")
            .put("origin_name", "B")
            .put("stamp", System.currentTimeMillis() + 5)
            .put("kind", "file")
            .put("name", "slow.bin")
            .put("size", data.size)
            .put("sha256", sha)
            .put("created_at", "")
        a.node.accept(clip, "test")
        // Make clip a recent (removable) clip by sending a newer text clip.
        a.node.sendText("newer")

        val accepted = CountDownLatch(1)
        val release = CountDownLatch(1)
        val server = ServerSocket(0, 5, InetAddress.getByName("127.0.0.1"))
        val t = thread(isDaemon = true) {
            server.use {
                runCatching {
                    it.accept().use { s ->
                        accepted.countDown()
                        release.await(15, TimeUnit.SECONDS)
                    }
                }
            }
        }
        try {
            via(a, "b", "127.0.0.1:${server.localPort}")
            var got: File? = File("sentinel")
            val fetching = thread { got = a.node.fetchBlob(clip, emptyList(), asked = true) }
            assertTrue(accepted.await(5, TimeUnit.SECONDS))
            val before = System.nanoTime()
            assertTrue(a.node.removeRecent(sha))
            fetching.join(4_000)
            assertFalse("removed download must not wait 30s timeout", fetching.isAlive)
            assertNull(got)
            assertTrue((System.nanoTime() - before) / 1_000_000 < 4_000)
        } finally {
            release.countDown()
            server.close()
            t.join(5_000)
        }
    }
}
