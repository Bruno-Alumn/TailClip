package io.github.brunoalumn.tailclip

import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.File
import java.io.FileOutputStream
import java.io.FilterInputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.io.RandomAccessFile
import java.lang.ref.WeakReference
import java.net.DatagramSocket
import java.net.HttpRetryException
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.net.URL
import java.security.MessageDigest
import java.util.Base64
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import java.util.zip.Deflater
import java.util.zip.DeflaterOutputStream
import java.util.zip.Inflater
import java.util.zip.InflaterInputStream
import java.util.zip.ZipException
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import kotlin.concurrent.withLock

private const val TAG = "TailClipP2P"

/** What the peer node needs from the phone. The app backs it with Prefs, tests with memory. */
interface PeerStore {
    /** The group key, base64url. */
    val key: String
    val id: String
    val name: String
    var clock: Long
    var newest: String?
    var peers: String?

    /** The ID of the last text that was given to the app. Kept even if Android ends the app right after. */
    var lastApplied: String?

    /** IDs of the devices taken off the list, see [PeerNode.remove]. */
    var removed: Set<String>

    /** Where the images and files this phone can hand out are kept, named by their SHA-256. */
    val blobDir: File

    /** This phone's address on the tailnet, or null while Tailscale is off. */
    fun address(): InetAddress?

    /** The address of the device this phone joined through, from its invite. */
    val seed: String? get() = null

    /** The largest image or file, in bytes, that may come along with its clip: 0 if they aren't wanted right now. */
    val along: Long get() = 0

    /** Runs a transfer that the phone mustn't fall asleep in. */
    fun <T> awake(work: () -> T): T = work()
}

/**
 * The clips this phone last sent or received, newest first, so that an older one can be copied
 * again. In memory only: what was on the clipboard should not pile up on disk. Except the
 * pinned texts, which stay in the list until someone takes them off.
 */
class Recent {
    private class Entry(val clip: JSONObject, val textBytes: Int)

    private var entries = emptyList<Entry>()
    /** What to keep on disk, see [restore]. */
    var pinned = emptyList<JSONObject>()
        @Synchronized get
        private set

    /** The newest clip, the pinned ones, then the others. */
    val clips: List<JSONObject> @Synchronized get() {
        val newest = entries.take(1).map { it.clip }
        val kept = pinned.map { it.optString("sha256") }.toSet()
        return newest + pinned.filter { it.optString("sha256") != newest.firstOrNull()?.optString("sha256") } +
            entries.drop(1).map { it.clip }.filter { it.optString("sha256") !in kept }
    }

    /** Whether this very clip was here before, not only its content. */
    @Synchronized
    fun had(id: String) = entries.any { it.clip.optString("id") == id }

    /** Whether this is the last clip that goes on the clipboard. A file that isn't a picture doesn't. */
    @Synchronized
    fun isLastToPaste(id: String) = entries.firstOrNull { it.clip.optString("kind") != "file" }?.clip?.optString("id") == id

    /** Whether something with this content is or was here. */
    @Synchronized
    fun has(sha: String) = isPinned(sha) || entries.any { it.clip.optString("sha256") == sha }

    @Synchronized
    fun isPinned(sha: String) = pinned.any { it.optString("sha256") == sha }

    @Synchronized
    fun restore(clips: List<JSONObject>) { pinned = clips }

    /** Keeps a text above the others, or lets it go: then it is a recent clip like any other. False if it can't be pinned. */
    @Synchronized
    fun pin(sha: String, on: Boolean): Boolean {
        if (isPinned(sha) == on) return true
        val clip = clips.find { it.optString("sha256") == sha } ?: return false
        if (on) {
            if (textBytes(clip) !in 1..MAX_PINNED_BYTES || pinned.size >= MAX_PINNED) return false
            pinned = pinned + clip
        } else {
            pinned = pinned.filter { it.optString("sha256") != sha }
            if (entries.none { it.clip.optString("sha256") == sha }) entries = entries.take(1) + Entry(clip, textBytes(clip)) + entries.drop(1)
        }
        return true
    }

    private fun textBytes(clip: JSONObject) =
        if (clip.optString("kind", "text") == "text") utf8Size(clip.optString("text")) + utf8Size(clip.optString("html")) else 0

    /** Adds the newest clip. The same content again moves to the top. */
    @Synchronized
    fun add(clip: JSONObject) {
        val all = listOf(Entry(clip, textBytes(clip))) + entries.filter { it.clip.optString("sha256") != clip.optString("sha256") }
        var total = 0
        entries = all.take(MAX_CLIPS).filterIndexed { i, e -> total += e.textBytes; i == 0 || e.textBytes == 0 || total <= MAX_TEXT_BYTES }
    }

    /** Takes a clip off the list. Not the newest, which the other devices may still ask for, nor a pinned one: false then. */
    @Synchronized
    fun remove(sha: String): Boolean {
        if (isPinned(sha) || entries.drop(1).none { it.clip.optString("sha256") == sha }) return false
        entries = entries.filter { it.clip.optString("sha256") != sha }
        return true
    }

    /** Leaves only the newest, and what is pinned. Returns the SHA-256 of what went. */
    @Synchronized
    fun clear(): Set<String> {
        val gone = entries.drop(1).map { it.clip.optString("sha256") }
        entries = entries.take(1)
        return gone.filterNot(::has).toSet()
    }

    @Synchronized
    fun forget() { entries = emptyList(); pinned = emptyList() }

    companion object {
        const val MAX_CLIPS = 50
        /** All texts together. The newest stays, however long it is. */
        const val MAX_TEXT_BYTES = 4_000_000
        const val MAX_PINNED = 50
        /** One pinned text, with its formatting. */
        const val MAX_PINNED_BYTES = 100_000
    }
}

/** How many bytes a text takes, without making them: it can be megabytes. */
internal fun utf8Size(s: String): Int {
    var n = s.length
    // Two characters that make up one sign take four bytes together.
    for (c in s) if (c >= '\u0800' && !c.isSurrogate()) n += 2 else if (c >= '\u0080') n++
    return n
}

/** Clips on their way here or to other devices. An update that starts by itself waits for them. */
object Busy {
    private val count = AtomicInteger()
    val now get() = count.get() > 0

    inline fun <T> during(work: () -> T): T {
        begin()
        try { return work() } finally { end() }
    }

    fun begin() { count.incrementAndGet() }
    fun end() { count.decrementAndGet() }
}

/**
 * The phone's node in the peer group (docs/design/protocol.md): syncs with other devices
 * directly. The phone can't ask Tailscale who is online, so it learns peers from the
 * device it joined through and from gossip. No Android UI or clipboard in here.
 */
class PeerNode(
    private val store: PeerStore,
    private val port: Int = PORT,
    private val requestTimeoutMs: Int = 5_000,
    /** A clip from another device that is news here. Called off the main thread. */
    private val onClip: (JSONObject) -> Unit = {},
    private val onChange: () -> Unit = {},
    val recent: Recent = Recent(),
) {
    data class PeerInfo(val id: String, val name: String, val platform: String, val addr: String, val version: String = "") {
        fun json(): JSONObject = JSONObject().put("id", id).put("name", name).put("platform", platform).put("addr", addr).put("version", version)

        companion object {
            fun from(o: JSONObject) = PeerInfo(o.optString("id"), o.optString("name"), o.optString("platform"), o.optString("addr"), o.optString("version"))
        }
    }

    data class Peer(val info: PeerInfo, val online: Boolean)

    class TooLarge : IOException("larger than $MAX_FILE bytes")

    /** That device runs a version from before [GIVES] and can't take a clip for itself alone. */
    class TooOld(val device: String) : IOException("$device is too old")

    // 0.4.1 skipped stray characters in a pasted invite's key and saved them with it.
    private val token: String = requestToken(Base64.getUrlDecoder().decode(store.key.filter { it in KEY_CHARS }))
    private val pool = Executors.newCachedThreadPool()
    /** Ends calls that get no answer in time. Its thread is only there while there are any. */
    private val alarm = ScheduledThreadPoolExecutor(1).apply { removeOnCancelPolicy = true; setKeepAliveTime(1, TimeUnit.SECONDS); allowCoreThreadTimeOut(true) }
    @Volatile private var server: ServerSocket? = null
    private var accepting: Future<*>? = null
    @Volatile private var running = false
    private val lock = Any()
    /** Held while the newest clip is written. Taken before `lock`, never while holding it. */
    private val saving = Any()

    /** Wakes whoever waits for a file, see [stir]. */
    private val waiting = ReentrantLock()
    private val stirred = waiting.newCondition()
    private var stirs = 0

    /** What a device can take: packed bodies, and files of up to so many bytes along with their clip. */
    private class Accepts(val packed: Boolean, val file: Long)

    /** By the device's ID, as it said last. */
    private val abilities = ConcurrentHashMap<String, Accepts>()

    /** When a file took too long to go along to a device, by its ID. */
    private val tooSlow = ConcurrentHashMap<String, Long>()

    /** When a device was heard from last, by its ID. */
    private val lastHeard = ConcurrentHashMap<String, Long>()

    /** This phone has left the group: what is still on its way must not stay here. */
    @Volatile private var hasLeft = false

    /** The devices whose files this phone waits for, by ID. The same one can be there twice. */
    private val awaited = CopyOnWriteArrayList<String>()

    val peers = MutableStateFlow<Map<String, Peer>>(emptyMap())
    /** What was copied, received or given to this phone last. */
    private var newestClip: JSONObject? = store.newest?.let { runCatching { JSONObject(it) }.getOrNull() }
    private var clock: Long = maxOf(store.clock, newestClip?.optLong("stamp") ?: 0L)
    /** The group's newest clip, while `newestClip` is one that was given to this phone only. */
    private var behind: JSONObject? = null
    /** The newest clip that every device has: the one to compare and hand over. */
    private val shared get() = if (newestClip?.has("to") == true) behind else newestClip
    /** The clip that the store has. To use with `saving` held. */
    private var onDisk = newestClip
    /** The clip and serialized JSON waiting to be written. To use with `lock` held. */
    private var pendingClip: JSONObject? = null
    private var pendingJson: String? = null
    private val newestSaver = Saver(saving) { flushNewest() }
    private val saveScheduled = AtomicBoolean()
    /** Held while the last text that was applied is noted. */
    private val noting = Any()

    init {
        val saved = runCatching { JSONArray(store.peers ?: "[]") }.getOrDefault(JSONArray())
        peers.value = (0 until saved.length()).mapNotNull { saved.optJSONObject(it) }.map(PeerInfo::from)
            .filter { it.id.isNotEmpty() }.associate { it.id to Peer(it, false) }
        newestClip?.let(recent::add)
        store.blobDir.mkdirs()
        // Left over from downloads that were cut short. The newest clip's goes on where it stopped.
        val sha = newestClip?.optString("sha256").orEmpty().ifEmpty { "none" }
        store.blobDir.listFiles { f -> f.name.endsWith(".part") && !f.name.startsWith(sha) }?.forEach { it.delete() }
    }

    val newest: JSONObject? get() = synchronized(lock) { newestClip }

    fun me(): PeerInfo {
        // The address we listen on, if we do: every request asks, and looking it up is slow.
        val s = server?.takeIf { !it.isClosed }
        val ip = s?.inetAddress ?: store.address()
        return PeerInfo(store.id, store.name, PLATFORM, ip?.let { "${it.hostAddress}:${s?.localPort ?: port}" } ?: "", BuildConfig.VERSION_NAME)
    }

    // ------------------------------------------------------------------ listening

    /** Starts (or restarts) listening on this phone's Tailscale address, if Tailscale is on. */
    @Synchronized
    fun listen() {
        running = true
        val ip = store.address()
        val current = server
        if (current != null && !current.isClosed && current.inetAddress == ip) return
        hangUp()
        if (ip == null) {
            Log.i(TAG, "no Tailscale address; not listening")
            return
        }
        val s = try {
            ServerSocket().apply { reuseAddress = true; bind(InetSocketAddress(ip, port), 16) }
        } catch (e: IOException) {
            Log.w(TAG, "can't listen on ${ip.hostAddress}: ${e.message}")
            return
        }
        server = s
        // Whatever once ran at our own address under another identity is no peer.
        val here = me().addr
        synchronized(lock) {
            val others = peers.value.filterValues { it.info.addr != here }
            if (others.size < peers.value.size) { peers.value = others; savePeers() }
        }
        Log.i(TAG, "listening on ${ip.hostAddress}:${s.localPort}")
        accepting = pool.submit {
            // Closing on the way out lets the next listen() start over.
            s.use {
                while (running && !s.isClosed) {
                    val c = try { s.accept() } catch (_: IOException) { break }
                    pool.execute {
                        // A device can go silent, hang up or send nonsense at any point. That
                        // ends its connection; an exception escaping here would end the app.
                        // So would running out of memory or stack, with JSON that is long or nested deeply.
                        try { c.use(::handle) } catch (e: Throwable) { Log.i(TAG, "dropped a connection: ${e.javaClass.simpleName}") }
                    }
                }
            }
        }
    }

    @Synchronized
    fun stop() {
        // An answer that is still on its way must not bring a clip back after leaving the group.
        // One that is here already, and not on the disk yet, would be news again after a restart.
        synchronized(saving) {
            newestSaver.forget()
            val (last, json) = synchronized(lock) {
                val clip = shared.takeIf { running && !hasLeft }
                running = false
                val cached = pendingJson?.takeIf { pendingClip === clip }
                pendingClip = null
                pendingJson = null
                clip to cached
            }
            if (last != null && last !== onDisk) {
                try {
                    store.newest = json ?: last.toString()
                    onDisk = last
                } catch (e: IOException) {
                    Log.w(TAG, "couldn't save newest clip on stop: ${e.message}")
                }
            }
        }
        stir()
        hangUp()
    }

    /** Stops, and deletes the group's images and files, and the copies of this phone's own. */
    fun leave() {
        hasLeft = true
        stop()
        store.blobDir.listFiles()?.forEach { it.delete() }
    }

    /**
     * Stops listening. On Linux a closed socket keeps its port, and can still take a call, until
     * the thread waiting on it has let go: wait for that, or listening again right away fails.
     */
    private fun hangUp() {
        server?.close()
        server = null
        runCatching { accepting?.get(1, TimeUnit.SECONDS) }
        accepting = null
    }

    /** `from`: how much of the file the other device has already. */
    private class Reply(val status: Int, val json: String = "{}", val file: File? = null, val mime: String = "application/json", val from: Long = 0)

    private fun handle(s: Socket) {
        s.soTimeout = requestTimeoutMs
        val input = BufferedInputStream(s.getInputStream())
        // A computer may connect while it is still reading what was copied, and then have nothing to say.
        val request = (try { readLine(input) } catch (_: SocketTimeoutException) { null } ?: return).split(" ")
        val headers = HashMap<String, String>()
        while (true) {
            val line = readLine(input) ?: return
            if (line.isEmpty()) break
            if (headers.size >= 100) return
            val i = line.indexOf(':')
            if (i > 0) headers[line.substring(0, i).trim().lowercase()] = line.substring(i + 1).trim()
        }
        // What it says can stand still for a while on its way. Only the start has to come at once.
        s.soTimeout = 6 * requestTimeoutMs
        val length = headers["content-length"].let { if (it == null) 0 else it.toLongOrNull() }
        val accepts = accepts(headers["x-tailclip-accept"])
        // So much of the body is a file, after the JSON.
        val file = headers["x-tailclip-file"]?.let { n -> n.takeIf { it.isNotEmpty() && it.all { c -> c in '0'..'9' } }?.toLongOrNull() ?: -1 }
        val reply = when {
            // Before reading the body, so only the group can make the phone hold one.
            !constantTimeEquals(headers["x-tailclip-key"] ?: "", token) -> Reply(401)
            // Not a number: where the body ends isn't known.
            length == null -> Reply(400)
            length !in 0..MAX_BODY -> Reply(413)
            file != null && (file !in 0..length || "x-tailclip-encoding" in headers) -> Reply(400).also { Along(input, length).skip() }
            else -> {
                val body = try { body(input, (length - (file ?: 0)).toInt(), headers["x-tailclip-encoding"]) } catch (_: ZipException) { "" }
                val news = headers["x-tailclip-peer"]?.let { learnCaller(it, s.inetAddress, accepts) } == true
                val along = file?.let { Along(input, it) }
                try {
                    if (body == null) Reply(413)
                    else answer(request.getOrElse(0) { "" }, request.getOrElse(1) { "" }.substringBefore('?'), body, headers, along)
                        .also { along?.skip() }
                } finally {
                    if (news) onChange()
                }
            }
        }
        send(s, reply, accepts.packed)
    }

    /** Reads what came with a request. Null if it unpacks to more than a device takes. Throws a ZipException if it can't be unpacked. */
    private fun body(input: InputStream, length: Int, encoding: String?): String? {
        val bytes = ByteArray(length)
        DataInputStream(input).readFully(bytes)
        return when (encoding) {
            null -> String(bytes, Charsets.UTF_8)
            DEFLATE -> try { unpack(ByteArrayInputStream(bytes), length.toLong(), MAX_BODY) } catch (_: EOFException) { throw ZipException("ends early") }
            else -> throw ZipException("packed some other way")
        }
    }

    /** A file that comes after its clip's JSON. */
    private class Along(private val input: InputStream, val size: Long) {
        private var left = size

        /** Like an InputStream's, but throws if the connection breaks off. */
        fun read(buf: ByteArray): Int {
            if (left == 0L) return -1
            val n = input.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
            if (n < 0) throw EOFException()
            left -= n
            return n
        }

        /** Reads what nobody wanted. Hanging up on it could take the answer down as well. */
        fun skip() { val buf = ByteArray(16 * 1024); while (read(buf) >= 0) Unit }
    }

    /**
     * Writes the file that came along to the disk, next to where it will be. Null if it isn't the
     * clip's, or isn't wanted: then it's fetched like any other. Throws if the connection breaks off.
     */
    private fun stage(clip: JSONObject, along: Along): File? {
        val sha = clip.optString("sha256")
        if (clip.optString("kind", "text") == "text" || along.size != clip.optLong("size") || along.size > store.along || !SHA256.matches(sha) || blob(sha) != null) return null
        store.blobDir.mkdirs()
        val part = File(store.blobDir, "$sha.${UUID.randomUUID()}.part")
        var right = false
        try {
            val digest = MessageDigest.getInstance("SHA-256")
            // No space left, for one: the clip is taken without it.
            val out = try { part.outputStream() } catch (_: IOException) { return null }
            out.use {
                val buf = ByteArray(64 * 1024)
                while (true) {
                    val n = along.read(buf)
                    if (n < 0) break
                    digest.update(buf, 0, n)
                    try { out.write(buf, 0, n) } catch (_: IOException) { return null }
                }
            }
            right = hex(digest.digest()) == sha
        } finally {
            if (!right) part.delete()
        }
        return part.takeIf { right }
    }

    /** Has `take` take a clip, and the file that came along, if one did. */
    private fun <T> withFile(clip: JSONObject, along: Along?, take: (File?) -> T): T {
        val file = along?.let { stage(clip, it) }
        // It is still there if the clip was turned down.
        try { return take(file) } finally { if (file != null && !file.delete()) blob(clip.optString("sha256"))?.let(::clearOut) }
    }

    /** Puts a file that came along, if one did, where it will be looked for, once its clip is taken. */
    private fun settle(clip: JSONObject, file: File?) {
        // One that is here already is as good as new: the clean-up goes by age.
        if (file == null) { blob(clip.optString("sha256"))?.setLastModified(System.currentTimeMillis()); return }
        file.setLastModified(System.currentTimeMillis())
        if (!file.renameTo(File(store.blobDir, clip.optString("sha256")))) Log.i(TAG, "couldn't keep a file that came along")
    }

    private fun learnCaller(header: String, from: InetAddress, accepts: Accepts): Boolean {
        val info = runCatching { PeerInfo.from(JSONObject(String(Base64.getUrlDecoder().decode(header)))) }.getOrNull() ?: return false
        abilities[info.id] = accepts
        // Trust the address the request came from over the one it claims.
        return learn(if (from.isLoopbackAddress) info else info.copy(addr = "${from.hostAddress}:$PORT"), seen = true)
    }

    /** Notes what a device can take, from its answer. */
    private fun heard(id: String, c: HttpURLConnection) { abilities[id] = accepts(c.getHeaderField(ACCEPT)) }

    /** What this phone can take. */
    private fun accepting() = store.along.let { if (it > 0) "$DEFLATE, $FILE_WORD$it" else DEFLATE }

    private fun answer(method: String, path: String, body: String, headers: Map<String, String>, along: Along?): Reply = when {
        method == "GET" && path == "/v1/hello" -> Reply(200, hello(headers["x-tailclip-have"]?.let(::parseHave)).toString())
        method == "GET" && path == "/v1/newest" -> Reply(200, newestFor(null).toString())
        method == "GET" && path.startsWith("/v1/blob/") -> {
            val sha = path.removePrefix("/v1/blob/")
            val mime = newest?.takeIf { it.optString("sha256") == sha }?.optStringOrNull("mime")
            // "bytes=1000-": the device has the first 1000 from an earlier try.
            val from = headers["range"]?.takeIf { it.startsWith("bytes=") && it.endsWith("-") }?.drop(6)?.dropLast(1)?.toULongOrNull() ?: 0u
            val file = blob(sha)
            if (file == null) Reply(404)
            else if (from > 0u && from >= file.length().toULong()) Reply(416)
            else Reply(if (from > 0u) 206 else 200, file = file, mime = mime?.filter { c -> c in ' '..'~' } ?: "application/octet-stream", from = from.toLong())
        }
        method == "POST" && path == "/v1/clip" -> {
            val clip = clip(body)
            if (clip == null) Reply(400) else {
                val json = body.takeUnless { clip.has("to") }
                val accepted = withFile(clip, along) { accept(clip, "received", json, it) }
                Reply(200, JSONObject().put("accepted", accepted).put("newest", if (accepted) JSONObject.NULL else newestFor(clip)).toString())
            }
        }
        method == "POST" && path == "/v1/give" -> {
            val clip = clip(body)
            if (clip == null) Reply(400) else {
                withFile(clip, along) { acceptGiven(clip, it) }
                Reply(200, JSONObject().put("accepted", true).put("newest", JSONObject.NULL).toString())
            }
        }
        else -> Reply(404)
    }

    /** The clip a device sent, or null if it isn't one. */
    private fun clip(json: String) = runCatching { JSONObject(json) }.getOrNull()?.takeIf { it.optString("id").isNotEmpty() && isWhole(it) }

    /** Answers a request, packed if the caller `unpacks` and it is worth it. */
    private fun send(s: Socket, r: Reply, unpacks: Boolean) {
        val reason = mapOf(200 to "OK", 206 to "Partial Content", 416 to "Range Not Satisfiable", 400 to "Bad Request", 401 to "Unauthorized", 404 to "Not Found", 413 to "Content Too Large")[r.status]
        val short = if (unpacks) pack(r.json) else null
        val json = short ?: r.json.toByteArray()
        val packing = r.file != null && unpacks && shrinks(r.file, r.from)
        val size = r.file?.length() ?: json.size.toLong()
        val head = buildString {
            append("HTTP/1.1 ${r.status} $reason\r\nContent-Type: ${r.mime}\r\n")
            if (packing || short != null) append("$ENCODING: $DEFLATE\r\n")
            // How long a file gets isn't known before all of it is packed.
            append(if (packing) "Transfer-Encoding: chunked\r\n" else "Content-Length: ${size - r.from}\r\n")
            if (r.from > 0) append("Content-Range: bytes ${r.from}-${size - 1}/$size\r\n")
            append("$ACCEPT: ${accepting()}\r\nConnection: close\r\n\r\n")
        }
        // Small answers go out in one piece, and long ones aren't copied for it.
        val out = BufferedOutputStream(s.getOutputStream(), if (r.file != null) 64 * 1024 else 8 * 1024)
        // In two parts, or without this, the second would wait for the other side to confirm the first.
        s.tcpNoDelay = true
        out.write(head.toByteArray())
        if (r.file != null) Busy.during { store.awake { closingIfStuck(s::close) { moved ->
            r.file.inputStream().use { from ->
                from.channel.position(r.from)
                if (packing) Chunks(out).let { packFile(from, it, moved = moved); it.end() } else {
                    val buf = ByteArray(64 * 1024)
                    while (true) { val n = from.read(buf); if (n < 0) break; out.write(buf, 0, n); moved() }
                }
            }
            out.flush()
        } } } else write(json, out, s::close)
        out.flush()
    }

    /** Writes a request or an answer. A long one doesn't get away at once, if the other device takes it at all. */
    private fun write(json: ByteArray, out: OutputStream, hangUp: () -> Unit) {
        if (json.size <= LONG_ANSWER) return out.write(json)
        closingIfStuck(hangUp) { moved ->
            for (i in json.indices step PIECE) { out.write(json, i, minOf(PIECE, json.size - i)); moved() }
            out.flush()
        }
    }

    /**
     * Hangs up on a device that stops taking what it gets: writing to it would wait for as long as it
     * likes, and with a file keep the phone awake. `work` calls `moved` with each piece.
     */
    private fun closingIfStuck(hangUp: () -> Unit, work: (moved: () -> Unit) -> Unit) {
        val patience = TimeUnit.MILLISECONDS.toNanos(6L * requestTimeoutMs)
        val last = AtomicLong(System.nanoTime())
        val done = CountDownLatch(1)
        pool.execute {
            while (!done.await(requestTimeoutMs.toLong(), TimeUnit.MILLISECONDS)) {
                if (System.nanoTime() - last.get() > patience) { Log.i(TAG, "a device stopped taking what it gets"); hangUp(); break }
            }
        }
        try { work { last.set(System.nanoTime()) } } finally { done.countDown() }
    }

    /** `has` is the clip that the caller would name in a hello of its own. */
    private fun hello(has: JSONObject?): JSONObject = synchronized(lock) {
        JSONObject().put("me", me().json()).put("clock", clock).put("newest", newestFor(has))
            .put("peers", JSONArray(peers.value.values.map { it.info.json() }))
    }

    /** The group's newest clip, without what it says if the other device `has` it, or something newer. */
    private fun newestFor(has: JSONObject?): Any {
        val newest = synchronized(lock) { shared } ?: return JSONObject.NULL
        if (has == null || isNewer(newest, has)) return newest
        return JSONObject().also { for (k in newest.keys()) if (k != "text" && k != "html") it.put(k, newest.get(k)) }
    }

    // ------------------------------------------------------------------ state

    /**
     * Takes a clip if it's newer than the group's newest here, and tells the app about it.
     * `json` is the clip as it came, if it came by itself, and `file` one that came along.
     */
    fun accept(clip: JSONObject, how: String, json: String? = null, file: File? = null): Boolean {
        clip.remove("to")
        val firstEver: Boolean
        var given: JSONObject?
        synchronized(lock) {
            if (!running) return false
            seen(clip.optLong("stamp"))
            if (!isWhole(clip) || !isNewer(clip, shared)) return false
            firstEver = shared == null
            settle(clip, file)
            recent.add(clip)
            // Something was given to this phone since: that stays on the clipboard.
            given = newestClip?.takeIf { it.has("to") && !isNewer(clip, it) }
            if (given != null) { behind = clip; recent.add(given) } else { newestClip = clip; behind = null }
        }
        if (given != null) { save(clip, json); onChange(); return true }
        stir()
        // The clipboard first: someone may be waiting to paste. The disk and the screen can follow.
        // Just joined: what we caught up on is the starting point, not news to paste.
        if (!(firstEver && how.startsWith("caught up")) && clip.optString("origin") != store.id) apply(clip)
        save(clip, json)
        Log.i(TAG, "$how: ${clip.optString("kind")} from ${clip.optString("origin_name")} (t=${clip.optLong("stamp")})")
        onChange()
        return true
    }

    /** One more than the clock, unless it is at its end: it must never go back. */
    private fun afterClock() = if (clock == Long.MAX_VALUE) clock else clock + 1

    /** Notes a stamp from another device. To call with the lock held. */
    private fun seen(stamp: Long) { if (running && stamp > clock) { clock = stamp; store.clock = stamp } }

    /** Keeps a clip for the next start, off the request thread and coalescing rapid updates. */
    private fun save(clip: JSONObject, json: String?) {
        synchronized(lock) {
            if (!running || shared !== clip) return
            pendingClip = clip
            pendingJson = json
        }
        if (saveScheduled.compareAndSet(false, true)) {
            pool.execute {
                try {
                    while (true) {
                        saveScheduled.set(false)
                        newestSaver.save()
                        val more = synchronized(saving) {
                            !newestSaver.failed && synchronized(lock) { running && !hasLeft && shared != null && shared !== onDisk }
                        }
                        if (!more || !saveScheduled.compareAndSet(false, true)) break
                    }
                } catch (e: Throwable) {
                    Log.w(TAG, "couldn't save newest clip: ${e.javaClass.simpleName}")
                }
            }
        }
    }

    /** Writes the current group clip to the store. To call with `saving` held. */
    private fun flushNewest() {
        val (clip, json) = synchronized(lock) {
            val last = shared.takeIf { running && !hasLeft } ?: return
            if (last === onDisk) return
            last to (pendingJson?.takeIf { pendingClip === last } ?: last.toString())
        }
        store.newest = json
        onDisk = clip
        synchronized(lock) { if (pendingClip === clip) { pendingClip = null; pendingJson = null } }
    }

    /**
     * Gives a clip to the app. Android can end the app before a long text is on the disk. It comes
     * again after that, and must not replace what was copied on the phone since. Files take longer
     * to fetch than their clip takes to save.
     */
    private fun apply(clip: JSONObject) {
        if (clip.optString("kind", "text") == "text") {
            val id = clip.optString("id")
            if (id.isNotEmpty() && store.lastApplied == id) return
            // Of two at once, the older one can be the last to get here.
            synchronized(noting) { if (newest === clip) store.lastApplied = id }
        }
        onClip(clip)
    }

    /** Takes a clip that another device gave to this phone only. */
    private fun acceptGiven(clip: JSONObject, file: File?) {
        synchronized(lock) {
            // The sender didn't hear that it had arrived, and tried again.
            if (!running || recent.had(clip.optString("id"))) return
            settle(clip, file)
            clock = maxOf(clip.optLong("stamp"), afterClock())
            store.clock = clock
            behind = shared
            newestClip = clip.put("stamp", clock).put("to", store.id)
            recent.add(clip)
        }
        stir()
        apply(clip)
        Log.i(TAG, "given: ${clip.optString("kind")} from ${clip.optString("origin_name")}")
        onChange()
    }

    /**
     * Takes a device that is away off the list. The others in the group may still name it; it
     * comes back only by being heard from itself.
     */
    fun remove(id: String) {
        synchronized(lock) {
            if (peers.value[id]?.online != false) return
            peers.value -= id
            abilities.remove(id)
            tooSlow.remove(id)
            store.removed += id
            savePeers()
        }
        onChange()
    }

    /** Returns whether that is news for the screen, which can wait until a clip that came along is on the clipboard. */
    private fun learn(told: PeerInfo, seen: Boolean): Boolean {
        // An address that can't be called must not take the place of one that can.
        val info = if (isPeerAddress(told.addr)) told else told.copy(addr = "")
        if (info.id.isEmpty() || info.id == store.id) return false
        if (info.addr.isNotEmpty() && info.addr == me().addr) return false
        val old: Peer?
        val merged: Peer
        synchronized(lock) {
            // An answer that comes after leaving the group must not bring its devices back.
            if (!running) return false
            if (seen) lastHeard[info.id] = System.nanoTime()
            if (info.id in store.removed) {
                if (!seen) return false
                store.removed -= info.id
            }
            // One address is one device: a device seen at an address replaces older identities there.
            // Gossip that puts another identity at a known address is old news, from before one of them moved.
            if (seen && info.addr.isNotEmpty()) {
                peers.value = peers.value.filter { (id, p) -> id == info.id || p.info.addr != info.addr }
            } else if (info.addr.isNotEmpty() && peers.value.values.any { it.info.id != info.id && it.info.addr == info.addr }) {
                return false
            }
            old = peers.value[info.id]
            merged = Peer(
                info.copy(addr = info.addr.ifEmpty { old?.info?.addr ?: "" }, version = info.version.ifEmpty { old?.info?.version ?: "" }),
                online = seen || (old?.online ?: false),
            )
            if (old == merged) return false
            peers.value = peers.value + (info.id to merged)
            savePeers()
        }
        if (seen && old?.online != true) stir()
        if (old == null && seen) Log.i(TAG, "found ${info.name} (${info.platform}) at ${info.addr}")
        return true
    }

    private fun savePeers() {
        store.peers = JSONArray(peers.value.values.map { it.info.json() }).toString()
    }

    /**
     * A call to a device that was made at `asked` has failed. If the device was heard from since,
     * that is old news: it has come back while the call waited for it.
     */
    private fun markOffline(id: String, asked: Long = System.nanoTime()) {
        synchronized(lock) {
            if (lastHeard[id]?.let { it - asked > 0 } == true) return
            val p = peers.value[id]?.takeIf { it.online } ?: return
            peers.value = peers.value + (id to p.copy(online = false))
        }
        onChange()
    }

    /**
     * A device is there, as something shows that is about nothing else: what is known of it may have
     * changed since that began, and it may have been taken off the list. `heard`: a call to it that
     * was made before this and fails is old news, see [markOffline]. Returns whether it was offline.
     */
    private fun isBack(id: String, heard: Boolean): Boolean {
        synchronized(lock) {
            val p = peers.value[id]?.takeIf { running } ?: return false
            if (heard) lastHeard[id] = System.nanoTime()
            if (p.online) return false
            peers.value = peers.value + (id to p.copy(online = true))
        }
        onChange()
        return true
    }

    // ------------------------------------------------------------------ talking to peers

    /** A clip as it travels, made once for all that get it. */
    private class Body(val clip: JSONObject) {
        val json = clip.toString()
        val plain by lazy { json.toByteArray() }
        val packed by lazy { pack(json) }
    }

    /** The last one, for as long as it is on its way: several devices can have missed the same long text. */
    private var travelling = WeakReference<Body>(null)
    private fun body(clip: JSONObject) = synchronized(sending) {
        travelling.get()?.takeIf { it.clip === clip } ?: Body(clip).also { travelling = WeakReference(it) }
    }
    private val sending = Any()

    /** Held while a long answer to a hello is read. */
    private val longAnswers = ReentrantLock()
    @Volatile private var longAnswer: Arriving? = null

    /** How far an answer is. Ends one that takes too long: the read timeout alone starts again with every byte. */
    private class Arriving(private val size: Long) {
        private val started = System.nanoTime()
        @Volatile private var here = 0L

        fun of(from: InputStream) = object : FilterInputStream(from) {
            override fun read() = super.read().also { came(if (it >= 0) 1 else 0) }
            override fun read(b: ByteArray, off: Int, len: Int) = super.read(b, off, len).also { came(it) }
        }

        private fun came(n: Int) {
            if (n > 0) here += n
            val most = ANSWER_MS + (if (size in 0..MAX_ANSWER) size else MAX_ANSWER) / SLOWEST
            if (System.nanoTime() - started > TimeUnit.MILLISECONDS.toNanos(most)) throw IOException("too slow")
        }

        /** Whether it will be here within so many milliseconds of its start, if it goes on like this. */
        fun isInTime(ms: Long) = here.toDouble() * ms >= size.toDouble() * (System.nanoTime() - started) / 1_000_000
    }

    private fun open(addr: String, path: String, method: String = "GET"): HttpURLConnection {
        if (hasLeft) throw IOException("this phone has left the group")
        if (!isPeerAddress(addr) || !staysInside(addr, { store.address()?.address })) throw IOException("Tailscale isn't carrying calls to $addr")
        // Straight to the device: a proxy set for the Wi-Fi network can't reach the tailnet.
        val c = URL("http://$addr$path").openConnection(Proxy.NO_PROXY) as HttpURLConnection
        c.requestMethod = method
        // Wherever that leads, the group's key would go with it.
        c.instanceFollowRedirects = false
        c.connectTimeout = 3_000
        c.readTimeout = 5_000
        // A kept connection can lead to a device that has gone since; 0.4.1 computers keep them.
        c.setRequestProperty("Connection", "close")
        c.setRequestProperty("X-TailClip-Key", token)
        c.setRequestProperty(ACCEPT, accepting())
        c.setRequestProperty("X-TailClip-Peer", Base64.getUrlEncoder().withoutPadding().encodeToString(me().json().toString().toByteArray()))
        return c
    }

    /**
     * Waits for a device that a clip goes to or a file comes from, until it is closed. If nothing comes from
     * it for a while, a hello on the side tells whether it is only slow. If it doesn't answer that either, it is `lost`:
     * shown as offline, until it answers the next one, or something comes after all. What is on its way keeps its time.
     */
    private inner class Awaited(private val p: PeerInfo, private val lost: () -> Unit = {}) : AutoCloseable {
        private var last = System.nanoTime()
        private var over = false
        /**
         * Whoever waits for a file is told once this is over: the device was offline until something
         * came from it, or a file has arrived from it.
         */
        private var tells = false
        private var patience = ASIDE_MS
        private var next = askIn(QUIET_MS)

        private fun askIn(ms: Long): Future<*> = alarm.schedule({ pool.execute(::ask) }, ms, TimeUnit.MILLISECONDS)

        private fun ask() {
            val since = synchronized(this) {
                // After leaving the group, the others must not hear of this phone.
                if (over || !running) return
                val left = QUIET_MS - TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - last)
                if (left > 0) { next = askIn(left); return }
                last
            }
            val asked = System.nanoTime()
            val answers = isThere(p.addr, patience)
            // It may well take longer the next time.
            if (answers) patience = maxOf(ASIDE_MS, 2 * TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - asked))
            synchronized(this) {
                if (over) return
                if (last == since) { if (!answers) { markOffline(p.id, asked); lost() } else if (isBack(p.id, heard = false)) stir() }
                next = askIn(QUIET_MS)
            }
        }

        /** Something came from it. */
        @Synchronized fun heard() {
            last = System.nanoTime()
            if (isBack(p.id, heard = true)) tells = true
        }

        /**
         * Whether the file is here that was fetched. Any other can be asked for then, also one that timed
         * out while this one came. Without it, the device has to say hello first, as if it were still
         * away: two files that never get here would call for each other without a pause otherwise.
         */
        @Synchronized fun fetched(all: Boolean) {
            if (tells && !all) markOffline(p.id)
            tells = all
        }

        /** Tells whoever waits for a file. Not before: one that always breaks off would be asked for without a pause. */
        @Synchronized override fun close() {
            over = true
            next.cancel(false)
            if (tells && peers.value[p.id]?.online == true) stir()
        }
    }

    /** Whether a device answers at all. */
    private fun isThere(addr: String, withinMs: Long): Boolean = try {
        val c = open(addr, "/v1/hello")
        c.connectTimeout = withinMs.toInt()
        c.readTimeout = withinMs.toInt()
        // Never needs the clip body; a max stamp tells the peer to omit text and html.
        c.setRequestProperty("X-TailClip-Have", "${Long.MAX_VALUE}-${store.id}")
        (within(2 * withinMs, c) { c.responseCode } != 401).also { c.disconnect() }
    } catch (_: Exception) { false }

    /** Hangs up if `work`, which must not read a body, takes longer. */
    private fun <T> within(ms: Long, c: HttpURLConnection, work: () -> T): T {
        val end = alarm.schedule({ c.disconnect() }, ms, TimeUnit.MILLISECONDS)
        try { return work() } finally { end.cancel(false) }
    }

    /** Whether what a device answered with came packed. */
    private fun isPacked(c: HttpURLConnection): Boolean = when (c.getHeaderField(ENCODING)) {
        null -> false
        DEFLATE -> true
        else -> throw IOException("packed some other way")
    }

    private fun json(c: HttpURLConnection, progress: Arriving = Arriving(c.contentLengthLong)): JSONObject {
        val packed = isPacked(c)
        val length = c.contentLengthLong
        return JSONObject(progress.of(c.inputStream).use { if (packed) unpack(it, length, MAX_ANSWER) else read(it, length + 1, MAX_ANSWER) } ?: throw IOException("too long"))
    }

    /**
     * Says hello to a peer: learns it and the peers it knows, and whichever of the two has
     * the older clip gets the newer one.
     */
    fun greet(addr: String): Boolean = greet(addr, patient = true) {}

    /** `patient` waits for a long text that another device is sending already. `answered` is called as soon as that device turns out to have what this one has, or something newer. */
    private fun greet(addr: String, patient: Boolean, answered: () -> Unit): Boolean = try {
        val c = open(addr, "/v1/hello")
        val mine = synchronized(lock) { shared }
        mine?.let(::have)?.let { c.setRequestProperty("X-TailClip-Have", it) }
        if (within(2 * ANSWER_MS, c) { c.responseCode } != 200) { c.disconnect(); false }
        // An older version answers like that every time: there is nothing to wait for.
        else if (!patient || c.contentLengthLong <= LONG_ANSWER || !accepts(c.getHeaderField(ACCEPT)).packed) {
            met(addr, c, answered = answered)?.let(::handOver)
            true
        }
        else if (synchronized(lock) { shared } === mine && longAnswers.tryLock()) {
            answered()
            try { met(addr, c, Arriving(c.contentLengthLong).also { longAnswer = it }) } finally { longAnswers.unlock() }?.let(::handOver)
            true
        } else {
            // Most likely the same text. Asked again once it is here, this device leaves it out.
            c.disconnect()
            // Unless that one is slow: this device may be faster.
            val second = requestTimeoutMs / 5L
            while (synchronized(lock) { shared } === mine) {
                if (longAnswers.tryLock(second, TimeUnit.MILLISECONDS)) { longAnswers.unlock(); break }
                if (longAnswer?.isInTime(IN_TIME * second) != true) break
            }
            greet(addr, patient = false, answered)
        }
    } catch (e: Throwable) {
        // Unreachable, or an answer that isn't TailClip's, or more than there is memory or stack for.
        false
    }

    /** Takes what a device answered to a hello. `answered` is as for `greet`. Returns that device if its newest clip is older than ours. */
    private fun met(addr: String, c: HttpURLConnection, progress: Arriving = Arriving(c.contentLengthLong), answered: () -> Unit = {}): PeerInfo? {
        val h = json(c, progress)
        val info = PeerInfo.from(h.getJSONObject("me")).let { if (isPeerAddress(it.addr)) it else it.copy(addr = addr) }
        heard(info.id, c)
        var news = learn(info, seen = true)
        h.optJSONArray("peers")?.let { a -> for (i in 0 until a.length()) a.optJSONObject(i)?.let { news = learn(PeerInfo.from(it), seen = false) || news } }
        val theirs = h.optJSONObject("newest")
        theirs?.let { accept(it, "caught up from ${info.name}") }
        if (news) onChange()
        synchronized(lock) { seen(h.optLong("clock")) }
        // Without any clip, it has only just joined: it takes its first one as a starting point,
        // from its own hello.
        val mine = synchronized(lock) { shared }
        if (theirs != null && mine != null && isNewer(mine, theirs)) return info
        // One that is behind, or has nothing at all, can't know what else is new.
        if (theirs != null || mine == null) answered()
        return null
    }

    /** Sends our newest clip to a device that was away when it came. */
    private fun handOver(to: PeerInfo) { synchronized(lock) { shared }?.let { post(to, "/v1/clip", body(it)) } }

    /**
     * Asks every known peer for news: on start, when the network returns, when the screen
     * turns on, when the app is opened. The device this phone joined through is asked too
     * until it has answered: it may have been out of reach when the invite was scanned, and
     * until then nobody else knows this phone.
     */
    fun catchUp(reason: String, whom: Whom = Whom.Everyone) {
        onChange()
        val all = peers.value.values.map { it.info }.filter { it.addr.isNotEmpty() }
        val (phones, computers) = all.partition { it.platform == PLATFORM }
        // Each hello wakes a phone.
        val (now, later) = when (whom) {
            Whom.Everyone -> all to emptyList()
            Whom.Phones -> phones to emptyList()
            Whom.ComputersFirst -> if (computers.isEmpty()) all to emptyList() else phones.partition { it.id in awaited }.let { (waitedFor, rest) -> computers + waitedFor to rest }
        }
        Log.i(TAG, "catching up ($reason) with ${now.size} of ${all.size} peers")
        val answered = CountDownLatch(1)
        fun ask(p: PeerInfo, counts: () -> Unit = {}, failed: () -> Unit = {}) = pool.execute {
            val asked = System.nanoTime()
            if (!greet(p.addr, patient = true, counts)) { markOffline(p.id, asked); failed() }
        }
        val asked = AtomicBoolean()
        fun askLater() { if (!asked.getAndSet(true)) for (p in later) ask(p) }
        for (p in now) {
            if (p.platform == PLATFORM) { ask(p); continue }
            var counted = false
            // A long answer can still break off.
            ask(p, { counted = true; answered.countDown() }) { if (counted) askLater() }
        }
        store.seed?.takeIf { seed -> whom != Whom.Phones && all.none { it.addr == seed } }?.let { seed -> pool.execute { greet(seed) } }
        if (later.isNotEmpty()) pool.execute { if (!answered.await(1, TimeUnit.SECONDS)) askLater() }
    }

    /** Who to ask for news. With `ComputersFirst`, other phones only if no computer answers, or if one of them has a file this phone waits for. */
    enum class Whom { Everyone, ComputersFirst, Phones }

    /** Returns what the peer answered, or 0 if it didn't. `lost` is called when it has been silent for so long that it is shown as offline. It may still answer. */
    private fun post(p: PeerInfo, path: String, body: Body, along: File? = null, asked: Long = System.nanoTime(), lost: () -> Unit = {}): Int = try {
        val started = System.currentTimeMillis()
        val can = abilities[p.id]
        val slow = tooSlow[p.id]?.let { System.nanoTime() - it < TimeUnit.MINUTES.toNanos(SLOW_MIN) } == true
        val file = along?.takeIf { can != null && it.length() <= can.file && !slow }
        val packed = if (file == null && can?.packed == true) body.packed else null
        // Counted as it is without packing, or a long text wouldn't outlast a pause that it would otherwise.
        val time = body.plain.size / 100
        // Once it has taken a call. Until then, connecting has a limit of its own.
        var awaited: Awaited? = null
        val c = try {
            deliver(p, path, body, packed, file, time) { if (awaited == null) awaited = Awaited(p, lost) }.also { if (it.responseCode != 401) awaited?.heard() }
        } finally { awaited?.close() }
        c.responseCode.also { code ->
            if (code == 200) {
                val reply = json(c)
                Log.i(TAG, "sent to ${p.name} in ${System.currentTimeMillis() - started} ms")
                if (isBack(p.id, heard = true)) stir()
                reply.optJSONObject("newest")?.let { accept(it, "${p.name} had newer") }
            } else {
                Log.i(TAG, "${p.name} turned the clip down ($code)")
                c.disconnect()
                if (code == 401) markOffline(p.id, asked)
            }
        }
    } catch (e: Throwable) {
        Log.i(TAG, "couldn't reach ${p.name}: ${e.javaClass.simpleName}")
        markOffline(p.id, asked)
        0
    }

    /** Posts a clip, `packed` or with its `file` if there is one, and as it is if that doesn't work. Throws if there is no answer. `time` is how many ms longer than a short one it may take. */
    private fun deliver(p: PeerInfo, path: String, body: Body, packed: ByteArray?, file: File?, time: Int, connected: () -> Unit): HttpURLConnection {
        val c = post(p, path, packed ?: body.plain, packed != null, file, time, connected = connected)
        // An older version may be there since, it can't read this after all, or the file takes too long.
        if (c != null && (packed == null && file == null || c.responseCode !in 400..499 || c.responseCode == 401 || c.responseCode == 413)) return c
        c?.disconnect()
        // What is left of the file may still be in front of it.
        return post(p, path, body.plain, false, null, time, before = if (c == null) LEFT_OVER_MS else 0, connected)!!
    }

    /** Hands a body over, and a file after it, and waits for the answer. Null if that failed with a file on it. `before` is how many ms longer it has to take the call, because of what an earlier try left on the way. */
    private fun post(p: PeerInfo, path: String, body: ByteArray, packed: Boolean, file: File?, time: Int, before: Int = 0, connected: () -> Unit): HttpURLConnection? {
        val c = open(p.addr, path, "POST")
        val size = body.size + (file?.length() ?: 0)
        c.doOutput = true
        c.setFixedLengthStreamingMode(size)
        c.setRequestProperty("Content-Type", "application/json")
        if (packed) c.setRequestProperty(ENCODING, DEFLATE)
        if (file != null) c.setRequestProperty(FILE, "${file.length()}")
        c.connectTimeout += before
        // A long text on a slow connection is still on its way after it has been handed over.
        c.readTimeout = REPLY_MS + time
        c.connect()
        // While it was made.
        if (hasLeft) { c.disconnect(); throw IOException("this phone has left the group") }
        connected()
        val started = System.nanoTime()
        fun send(): Int {
            c.outputStream.use { out -> write(body, out, c::disconnect); file?.inputStream()?.use { it.copyTo(out, 64 * 1024) } }
            return c.responseCode
        }
        try {
            // The clip shouldn't wait for long, and nothing else ends a write that goes on slowly or is stuck.
            if (file != null) within(ALONG_MS, c, ::send) else send()
        } catch (e: IOException) {
            // Java makes an exception of a 401 here.
            if (file == null || e is HttpRetryException) throw e
            if (System.nanoTime() - started >= TimeUnit.MILLISECONDS.toNanos(ALONG_MS)) tooSlow[p.id] = System.nanoTime()
            c.disconnect()
            return null
        }
        heard(p.id, c)
        return c
    }

    /**
     * Makes a clip of something from this phone and sends it to every peer. Returns true as
     * soon as one has it, while the others still get theirs, or false once nobody took it.
     * Given `to` one device only, it leaves alone what this phone and the others go by. `new` is
     * its file, if no other device can have that yet: a small one goes along. `again` is the clip in
     * the list that it was made from, by SHA-256: if that was taken off the list meanwhile, nobody gets it.
     */
    private fun share(sha: String, size: Long, to: PeerInfo?, new: File? = null, again: String? = null, fill: JSONObject.() -> Unit): Boolean {
        // In one step: it is off the list before this, or the newest after it, which can't be taken off.
        val clip = synchronized(coming) {
            if (again == null || recent.has(again)) synchronized(lock) {
                // While the file was read, or the one before it was sent.
                if (hasLeft) return false
                clock = maxOf(System.currentTimeMillis(), afterClock())
                store.clock = clock
                JSONObject().put("id", UUID.randomUUID().toString().replace("-", "")).put("origin", store.id)
                    .put("origin_name", store.name).put("stamp", clock).put("size", size).put("sha256", sha)
                    .put("created_at", java.time.Instant.now().toString()).apply(fill)
                    .also { if (to != null) it.put("to", to.id) else { newestClip = it; behind = null; recent.add(it) } }
            } else null
        }
        if (clip == null) return false
        val body = body(clip)
        val along = new?.takeIf { size in 1..MAX_ALONG }
        if (to != null) given += sha else given -= sha
        // What each device answered, or 0 as soon as it is shown as offline: it may still get the clip, but nobody waits for that.
        val answers = LinkedBlockingQueue<Pair<String, Int>>()
        fun send(p: PeerInfo, path: String) = pool.execute { answers += p.id to post(p, path, body, along) { answers += p.id to 0 } }
        if (to != null) {
            send(to, "/v1/give")
            return when (answers.take().second) {
                200 -> true
                404 -> throw TooOld(to.name)
                else -> false
            }
        }
        val waiting = peers.value.values.map { it.info }.filter { it.addr.isNotEmpty() }.onEach { send(it, "/v1/clip") }.mapTo(HashSet()) { it.id }
        // While it is on its way.
        save(clip, body.json)
        stir()
        onChange()
        while (waiting.isNotEmpty()) {
            val (id, answer) = answers.take()
            if (answer == 200) return true
            waiting -= id
        }
        return false
    }

    /**
     * Sends text to every peer, or `to` one, with its formatting unless that is too long.
     * Blocking; returns whether a device has it. For `again` see `share`.
     */
    fun sendText(text: String, html: String? = null, to: PeerInfo? = null, again: String? = null): Boolean {
        val bytes = text.toByteArray()
        if (bytes.size > MAX_TEXT) throw TooLarge()
        return share(sha256Hex(bytes), bytes.size.toLong(), to, again = again) {
            put("kind", "text").put("text", text)
            if (!html.isNullOrEmpty() && bytes.size <= MAX_RICH_TEXT && utf8Size(html) <= MAX_HTML) put("html", html)
        }
    }

    /**
     * Keeps a copy of an image or file for peers to fetch, and announces it. Blocking; returns its
     * SHA-256 and whether a device knows. `announcing` gets the SHA-256 before anyone else does.
     * For `again` see `share`.
     */
    fun sendFile(input: InputStream, name: String, mime: String, to: PeerInfo? = null, again: String? = null, announcing: (String) -> Unit = {}): Pair<String, Boolean> {
        val kept = store(input, MAX_FILE, again) ?: throw TooLarge()
        val sha = kept.file.name
        if (!kept.wanted) return sha to false
        announcing(sha)
        val kind = if (mime.startsWith("image/")) "image" else "file"
        return sha to share(sha, kept.file.length(), to, kept.new, again) { put("kind", kind).put("name", name).put("mime", mime) }
    }

    /** What became of files sent together. */
    class Together(val file: File, val packed: FileBundle.Packed, val reached: Boolean)

    /** Like `sendFile`, for several files as one clip. Null if they are too much for that; then nothing was sent. */
    fun sendFiles(files: List<FileBundle.Source>, to: PeerInfo? = null, again: String? = null, announcing: (String) -> Unit = {}): Together? {
        store.blobDir.mkdirs()
        val part = File.createTempFile("blob", ".part", store.blobDir)
        try {
            val packed = FileBundle.pack(files, part) ?: return null
            val kept = keep(part, hash(part), again)
            val file = kept.file
            if (!kept.wanted) return Together(file, packed, false)
            announcing(file.name)
            return Together(file, packed, share(file.name, file.length(), to, kept.new, again) {
                put("kind", "file").put("name", packed.name).put("mime", "application/zip").put("items", packed.items)
            })
        } finally {
            part.delete()
        }
    }

    /**
     * Makes an earlier clip the newest one everywhere, as if it had just been copied here.
     * Blocking; returns whether a device has it, or null if its image or file is nowhere to be found.
     */
    fun sendAgain(clip: JSONObject): Boolean? {
        val kind = clip.optString("kind")
        if (kind == "text") return sendText(clip.optString("text"), clip.optStringOrNull("html"), again = clip.optString("sha256"))
        val file = fetchBlob(clip, emptyList(), asked = true) ?: return null
        synchronized(coming) {
            if (!recent.has(file.name)) return null
            // As good as new: the clean-up goes by age.
            file.setLastModified(System.currentTimeMillis())
        }
        return share(file.name, file.length(), null, again = file.name) { put("kind", kind).put("name", clip.optString("name")).put("mime", clip.optString("mime")).putOpt("items", clip.opt("items")) }
    }

    // ------------------------------------------------------------------ images and files

    /** An image or file this phone holds, by SHA-256. */
    fun blob(sha: String): File? = if (SHA256.matches(sha)) File(store.blobDir, sha).takeIf { it.isFile } else null

    /**
     * Holds an image or file of the list once more, from where it was `saved`, if it is still the same
     * there: this phone's own copy of an older one makes way for newer ones, and fetching it from another
     * device would take longer. Blocking; returns whether it is held.
     */
    fun holdAgain(clip: JSONObject, saved: List<FileBundle.Source>): Boolean {
        val sha = clip.optString("sha256")
        if (blob(sha) != null) return true
        var part: File? = null
        try {
            store.blobDir.mkdirs()
            part = File.createTempFile("blob", ".part", store.blobDir)
            val found = if (!clip.isNull("items")) FileBundle.pack(saved, part)?.let { hash(part) }
            else saved.singleOrNull()?.open()?.use { copy(it, part, clip.optLong("size")) }
            return found == sha && keep(part, sha, again = sha).wanted
        } catch (_: IOException) {
            return false
        } finally {
            part?.delete()
        }
    }

    /** Copies a stream into the blob folder. Null if it's longer than `limit`. For `again` see `keep`. */
    private fun store(input: InputStream, limit: Long, again: String?): Kept? {
        store.blobDir.mkdirs()
        val part = File.createTempFile("blob", ".part", store.blobDir)
        try {
            return copy(input, part, limit)?.let { keep(part, it, again) }
        } finally {
            part.delete()
        }
    }

    /** Copies a stream into a file. Returns its SHA-256, or null if it's longer than `limit`. */
    private fun copy(input: InputStream, to: File, limit: Long): String? {
        val digest = MessageDigest.getInstance("SHA-256")
        var size = 0L
        to.outputStream().use { out ->
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                size += n
                if (size > limit) return null
                digest.update(buf, 0, n)
                out.write(buf, 0, n)
            }
        }
        return hex(digest.digest())
    }

    private fun hash(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { from ->
            val buf = ByteArray(64 * 1024)
            while (true) digest.update(buf, 0, from.read(buf).also { if (it < 0) break })
        }
        return hex(digest.digest())
    }

    /** A file in its place, named by its SHA-256, if it is `wanted`. `new` is the same, unless it was sent or received before. */
    private class Kept(val file: File, val new: File?, val wanted: Boolean = true)

    /**
     * Gives a finished file its place among those for other devices. `again` is the clip in the list
     * that it was made from: if that was taken off the list meanwhile, the place stays as it is.
     */
    private fun keep(part: File, sha: String, again: String? = null): Kept = synchronized(coming) {
        val file = File(store.blobDir, sha)
        // In one step: a removal after this finds it in its place.
        if (again != null && !recent.has(again)) return Kept(file, null, wanted = false)
        val known = file.exists() || recent.has(sha)
        if (!part.renameTo(file)) throw IOException("couldn't keep the file")
        file.setLastModified(System.currentTimeMillis())
        clearOut(file)
        if (hasLeft) file.delete()
        Kept(file, file.takeUnless { known })
    }

    /** Makes room after `file` came. */
    private fun clearOut(file: File) {
        // The newest few stay for devices that haven't fetched them yet, and so does all of
        // an album being shared right now.
        val album = System.currentTimeMillis() - KEEP_ALL_MS
        store.blobDir.listFiles { f -> f.name.endsWith(".part") && f.lastModified() < System.currentTimeMillis() - KEEP_PART_MS }?.forEach { it.delete() }
        // The newest clip's stays too: a device that was away until now asks for it.
        store.blobDir.listFiles { f -> f != file && !f.name.endsWith(".part") }.orEmpty().map { Triple(it, isLatest(it.name), it.lastModified()) }
            .sortedWith(compareBy({ !it.second }, { -it.third })).filterIndexed { i, (f, latest, day) -> !latest && (i >= KEEP_BLOBS - 1 || f.length() > MAX_UNASKED) && day < album }.forEach { it.first.delete() }
    }

    /**
     * An image or file that is being fetched or waited for. Once its clip is taken off the list, it
     * is `off`: what is here of it goes, and nobody gets it.
     */
    private class Coming(val sha: String) {
        @Volatile var off = false
        /** The answer that is being read. Synchronized on `this` with `off` checks. */
        var from: HttpURLConnection? = null
    }
    private val coming = mutableListOf<Coming>()

    private inline fun <T> coming(clip: JSONObject, fetch: (Coming) -> T): T {
        val it = Coming(clip.optString("sha256"))
        synchronized(coming) { coming += it }
        try { return fetch(it) } finally { synchronized(coming) { coming -= it } }
    }

    /** Fetches an announced image or file: from its origin first, then from anyone who has it. */
    fun fetchBlob(clip: JSONObject): File? = coming(clip) { fetchBlob(clip, it) }

    private fun fetchBlob(clip: JSONObject, it: Coming): File? = Busy.during { store.awake { fetch(clip, it) } }

    private fun fetch(clip: JSONObject, coming: Coming): File? {
        val sha = clip.optString("sha256")
        if (!SHA256.matches(sha)) return null
        // After a power cut, a file can be there without all that was written to it.
        synchronized(this.coming) {
            if (coming.off) return null
            blob(sha)?.takeIf { it.length() == clip.optLong("size") }?.also {
                // As good as new: the clean-up goes by age.
                it.setLastModified(System.currentTimeMillis())
            }
        }?.let { return it }
        val sources = peers.value.values.filter { it.info.addr.isNotEmpty() }
            .sortedWith(compareBy({ it.info.id != clip.optString("origin") }, { !it.online }))
        store.blobDir.mkdirs()
        // What an earlier try left behind, under a name of its own meanwhile: the same file may
        // be on its way for two reasons at once.
        val left = File(store.blobDir, "$sha.part")
        val part = File(store.blobDir, "$sha.${UUID.randomUUID()}.part")
        leftover(sha)?.let {
            // Not left over any more, though nothing is written to it before a device answers.
            it.setLastModified(System.currentTimeMillis())
            it.renameTo(part)
        }
        try {
            if (sources.any { !coming.off && fetch(clip, sha, it.info, part, coming) } && !hasLeft) {
                // In one step: whoever calls it off finds it in its place, or it never gets there.
                synchronized(this.coming) { if (!coming.off) return keep(part, sha).file }
            }
        } finally {
            arriving.update { it - sha }
            if (hasLeft || coming.off || part.length() <= left.length() || !part.renameTo(left)) part.delete()
        }
        return null
    }

    /**
     * What there is of a file that didn't arrive whole: left by a try that ended, or by an app that
     * was closed in the middle of one. A download that is going on writes at least every 30 seconds.
     */
    private fun leftover(sha: String): File? {
        val ended = System.currentTimeMillis() - 60_000
        return store.blobDir.listFiles { f -> f.name.startsWith(sha) && f.name.endsWith(".part") && (f.name == "$sha.part" || f.lastModified() < ended) }?.maxByOrNull { it.length() }
    }

    /** How much of the large files that are on their way is here, in percent, by SHA-256. */
    val arriving = MutableStateFlow<Map<String, Int>>(emptyMap())

    /** Fetches what is missing of a clip's file into `part`. Returns whether it is all there, and the right one. */
    private fun fetch(clip: JSONObject, sha: String, p: PeerInfo, part: File, coming: Coming): Boolean =
        Awaited(p).use { awaited -> fetch(clip, sha, p, part, coming, awaited).also { awaited.fetched(it) } }

    private fun fetch(clip: JSONObject, sha: String, p: PeerInfo, part: File, coming: Coming, awaited: Awaited): Boolean {
        val size = clip.optLong("size")
        var here = part.length().takeIf { it < size } ?: 0
        // Read once, on its way to the disk, unless an earlier try left some of it there.
        var digest: MessageDigest? = null
        val asked = System.nanoTime()
        var answered = false
        var active: HttpURLConnection? = null
        try {
            val c = open(p.addr, "/v1/blob/$sha")
            c.readTimeout = 30_000
            synchronized(coming) {
                if (coming.off) return false
                coming.from = c
                active = c
            }
            if (here > 0) c.setRequestProperty("Range", "bytes=$here-")
            val code = c.responseCode
            if (coming.off) { c.disconnect(); return false }
            answered = true
            if (code != 401) awaited.heard()
            heard(p.id, c)
            when (code) {
                206 -> if (here == 0L || c.getHeaderField("Content-Range")?.startsWith("bytes $here-") != true) { c.disconnect(); return false }
                // The whole file: nothing was here, or that device is older than 0.16.
                200 -> here = 0
                416 -> { c.disconnect(); part.delete(); return false }
                else -> { c.disconnect(); return false }
            }
            val packed = isPacked(c)
            c.inputStream.let { if (packed) Unpacking(it, size - here) else it }.use { from ->
                val out = try { FileOutputStream(part, here > 0) } catch (_: IOException) { return false }
                if (here == 0L) digest = MessageDigest.getInstance("SHA-256")
                out.use {
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        val n = from.read(buf)
                        if (n < 0) break
                        if (coming.off) { c.disconnect(); return false }
                        awaited.heard()
                        // More than was announced, or, most likely, no space left.
                        if (here + n > size || runCatching { out.write(buf, 0, n) }.isFailure) { part.delete(); return false }
                        digest?.update(buf, 0, n)
                        here += n
                        val percent = (here * 100 / size).toInt()
                        if (size >= LARGE && arriving.value[sha] != percent) arriving.update { it + (sha to percent) }
                    }
                }
            }
            if (here < size) throw IOException("cut off")
        } catch (e: ZipException) {
            // Not cut off, but wrong: nor can what came before it be trusted.
            Log.i(TAG, "can't unpack the file from ${p.name}: ${e.message}")
            part.delete()
            return false
        } catch (e: Exception) {
            // Hung up on by this phone: that says nothing about the device.
            if (coming.off) return false
            // Out of reach, or its address, another device's word, isn't one.
            // So that its next hello counts as coming back.
            markOffline(p.id, if (answered) System.nanoTime() else asked)
            Log.i(TAG, "couldn't get the file from ${p.name}: ${e.javaClass.simpleName}")
            return false
        } finally {
            active?.let { c -> synchronized(coming) { if (coming.from === c) coming.from = null } }
        }
        val right = (digest?.let { hex(it.digest()) } ?: hash(part)) == sha
        if (!right) part.delete()
        return right
    }

    /**
     * Fetches an announced image or file, trying again after each of `waitsMs`: the device
     * that has it may be asleep or still reconnecting. Also tries as soon as a device comes
     * back. Stops once a newer clip arrives, but not for the same file sent again or for something
     * that was given to this phone only, nor if someone `asked` for this one in the list: then
     * nothing is fetched if it was taken off the list just before this. Skips a try while it isn't
     * `allowed`.
     */
    fun fetchBlob(clip: JSONObject, waitsMs: List<Long>, asked: Boolean = false, allowed: () -> Boolean = { true }): File? {
        coming(clip) { coming ->
            val seen = waiting.withLock { stirs }
            // Called off before this, nothing would wake it later.
            if (coming.off || asked && !recent.has(coming.sha)) return null
            fetchBlob(clip, coming)?.let { return it }
            val origin = clip.optString("origin")
            awaited += origin
            try { return await(clip, coming, seen, waitsMs, asked, allowed) } finally { awaited -= origin }
        }
    }

    private fun await(clip: JSONObject, coming: Coming, since: Int, waitsMs: List<Long>, asked: Boolean, allowed: () -> Boolean): File? {
        var seen = since
        for (wait in waitsMs) {
            var left = TimeUnit.MILLISECONDS.toNanos(wait)
            while (true) {
                val again = waiting.withLock {
                    while (stirs == seen && left > 0) left = stirred.awaitNanos(left)
                    (stirs != seen).also { seen = stirs }
                }
                if (!running || coming.off || !asked && !isLatest(clip.optString("sha256"))) return null
                if (allowed()) fetchBlob(clip, coming)?.let { return it }
                if (!again) break
            }
        }
        return null
    }

    /** Whether it is the newest clip here or in the group. */
    private fun isLatest(sha: String) = synchronized(lock) { listOfNotNull(newestClip, behind).any { it.optString("sha256") == sha } }

    /**
     * Leaves only the newest clip in the list, and what is pinned. Then deletes this phone's copies
     * of the images and files that went, so that no other device gets them any more. What was sent to
     * one device only isn't in the list, and stays: that device may still be about to fetch it. What
     * isn't in the list yet but was written a moment ago is about to be. Blocking.
     */
    fun clearRecent() {
        val (gone, ended, now) = synchronized(coming) {
            val gone = recent.clear()
            val ended = coming.filter { !isLatest(it.sha) && !recent.has(it.sha) }.onEach { synchronized(it) { it.off = true } }
            Triple(gone, ended, System.currentTimeMillis())
        }
        end(ended)
        sweep(gone, now) { true }
    }

    /**
     * Forgets one of the recent clips, and deletes this phone's copy of its file. If that is on its
     * way, it ends. False if it can't be removed. Blocking.
     */
    fun removeRecent(sha: String): Boolean {
        // In one step: what was fetched is in its place by now, or never gets there.
        val (ended, now) = synchronized(coming) {
            if (!recent.remove(sha)) return false
            coming.filter { it.sha == sha }.onEach { synchronized(it) { it.off = true } } to System.currentTimeMillis()
        }
        end(ended)
        sweep(setOf(sha), now) { it == sha }
        return true
    }

    /** Ends what was called off: a device that went silent could hold it up for half a minute. Not waited for. */
    private fun end(called: List<Coming>) {
        if (called.isEmpty()) return
        // For who waits for a device that has it.
        stir()
        called.forEach { item ->
            val c = synchronized(item) { item.from } ?: return@forEach
            pool.execute { runCatching { c.disconnect() } }
            // If removal landed just before `responseCode` opened its socket, an early `disconnect()`
            // can be ignored; retry briefly until `fetch` clears `from`.
            for (delayMs in longArrayOf(50, 250, 1000)) {
                runCatching {
                    alarm.schedule({
                        if (synchronized(item) { item.from === c }) pool.execute { runCatching { c.disconnect() } }
                    }, delayMs, TimeUnit.MILLISECONDS)
                }
            }
        }
    }

    /** Deletes the copies that are `over`, by their SHA-256, unless they are needed: those that are `gone` from the list since `now`, and older ones. */
    private fun sweep(gone: Set<String>, now: Long, over: (String) -> Boolean) {
        store.blobDir.listFiles()?.forEach { f ->
            val sha = f.name.substringBefore('.')
            val settled = if (f.name in gone || f.name == "$sha.part") 0 else 60_000
            // Copied or received once more meanwhile, it stays. In one step: whoever wants it finds it, or that it is gone.
            if (SHA256.matches(sha) && over(sha)) synchronized(coming) {
                if (sha !in given && !isLatest(sha) && !recent.has(sha) && f.lastModified() + settled <= now) f.delete()
            }
        }
    }

    /** The images and files that were sent to one device only, by SHA-256. */
    private val given = ConcurrentHashMap.newKeySet<String>()

    /** Deletes this phone's own copy of a file. */
    fun drop(sha: String) { blob(sha)?.delete() }

    /** Something has changed for those who wait for a file: a device is back, or a newer clip has taken over. */
    fun stir() = waiting.withLock { stirs++; stirred.signalAll() }

    companion object {
        const val PORT = 8788
        /** The first version that takes a clip for itself alone. */
        const val GIVES = "0.22.0"

        /** The longest text a device sends, in UTF-8 bytes. */
        const val MAX_TEXT = 8_000_000
        /** The longest file name to save under, in bytes: some file systems stop at 255. */
        const val MAX_NAME = 200
        /** The longest text that takes its formatting along, and the most HTML that may say. */
        const val MAX_RICH_TEXT = 200_000
        const val MAX_HTML = 500_000
        private const val MAX_BODY = 16L * 1024 * 1024
        /** The longest clip a device takes, and what a hello says besides. */
        private const val MAX_ANSWER = MAX_BODY + 64 * 1024
        const val MAX_FILE = 2_000_000_000L
        /** The largest file that goes along with its clip. */
        const val MAX_ALONG = 1_000_000L
        /** How long that may take before the clip goes without it, and for how many minutes the next ones do as well. */
        private const val ALONG_MS = 5_000L
        /** How long a device has to answer once a clip was handed over. Whether it is there at all shows sooner, see [Awaited]. */
        private const val REPLY_MS = 15_000
        private const val SLOW_MIN = 10L
        /** How much longer the device has to take the call after that: what is left of the file may still be in front of it. */
        private const val LEFT_OVER_MS = 10_000
        /** How long a device may say nothing while a clip goes to it or a file comes from it, before it is asked whether it is still there. */
        private const val QUIET_MS = 2_000L
        /** How long it has to answer that. A slow connection that is full of what is on its way takes some seconds even for this, and drops packets. */
        private const val ASIDE_MS = 8_000L
        /** The largest file that is fetched without being asked for. */
        const val MAX_UNASKED = 150_000_000L

        /** Fewer than on a computer: storage on a phone is tighter. */
        private const val KEEP_BLOBS = 5
        private const val KEEP_ALL_MS = 15 * 60_000L
        /** Nobody goes on with a download after this. */
        private const val KEEP_PART_MS = 24 * 3_600_000L
        /** Smaller files are here before anyone could read how far they are. */
        private const val LARGE = 5_000_000L
        /**
         * An answer has so long to come, and a millisecond more for so many bytes: 1 kB/s. Several devices
         * may be sending the same long text over one slow connection. Its head has twice that, with the connection.
         */
        private const val ANSWER_MS = 5_000L
        private const val SLOWEST = 1L
        /** An answer to a hello with a long text in it, in bytes as it travels. */
        private const val LONG_ANSWER = 64 * 1024L
        /** How many seconds it may take before others are asked for the same. */
        private const val IN_TIME = 15
        private const val HEX = "0123456789abcdef"
        private val SHA256 = Regex("[0-9a-f]{64}")
        private val KEY_CHARS = (('A'..'Z') + ('a'..'z') + ('0'..'9') + '-' + '_').toSet()

        /**
         * `tailclip://join?k=<group key>&p=<ip:port>`, shown under Add a Device on a computer.
         * A pasted one may have been wrapped onto several lines on its way here.
         */
        fun parseInvite(raw: String): Pair<String, String?>? {
            val q = raw.filterNot(Char::isWhitespace).takeIf { it.startsWith("tailclip://join?") }?.substringAfter('?') ?: return null
            val parts = q.split('&').mapNotNull { it.split('=', limit = 2).takeIf { p -> p.size == 2 } }.associate { it[0] to it[1] }
            val k = parts["k"]?.takeIf { runCatching { Base64.getUrlDecoder().decode(it).size == 32 }.getOrDefault(false) } ?: return null
            return k to parts["p"]?.takeIf { it.isNotEmpty() }
        }

        /**
         * Whether `addr` can be another device's: an IPv4 address of Tailscale's, or this device itself in
         * tests, and a port, written the one usual way. Addresses come from other devices, and the
         * group's key goes along with every call: never to a name, or to a device outside Tailscale.
         */
        fun isPeerAddress(addr: String): Boolean {
            val parts = addr.split(':')
            val port = parts.getOrNull(1)?.toIntOrNull()?.takeIf { it in 1..65535 } ?: return false
            val ip = parts[0].split('.').map { it.toUByteOrNull() ?: return false }
            // Written out again it is the same, so nothing else was in there.
            if (ip.size != 4 || "${ip.joinToString(".")}:$port" != addr) return false
            return ip[0].toInt() == 127 || inTailscaleRange(ip.toUByteArray().toByteArray())
        }

        /**
         * Whether a call to `addr` stays inside Tailscale, given the phone's own address there
         * and the one it would send from. With Tailscale off, or to a device that has left the
         * tailnet, a call to a Tailscale address goes out over whatever network there is:
         * whoever answers there would get the clip, and could answer with one.
         */
        fun staysInside(addr: String, me: () -> ByteArray?, sentFrom: (String) -> ByteArray? = ::sentFrom): Boolean {
            val to = addr.substringBefore(':')
            val b = to.split('.').map { it.toUByteOrNull()?.toByte() ?: return true }
            if (b.size != 4 || !inTailscaleRange(b.toByteArray())) return true
            // Where nothing can be sent at all, nothing leaks either.
            val from = sentFrom(to) ?: return true
            return me().contentEquals(from)
        }

        /** 100.64.0.0/10. A mobile carrier may hand out the same addresses. */
        fun inTailscaleRange(ip: ByteArray) = ip.size == 4 && ip[0].toInt() == 100 && ip[1].toInt() and 0xc0 == 64

        /** The IPv4 address this phone would send from to reach `ip`, a numeric one. Asking sends nothing. */
        fun sentFrom(ip: String): ByteArray? = runCatching {
            DatagramSocket().use { s ->
                s.connect(InetSocketAddress(ip, 9))
                s.localAddress.takeUnless { it.isAnyLocalAddress }?.address?.takeIf { it.size == 4 }
            }
        }.getOrNull()

        // ------------------------------------------------------------ packed bodies

        private const val ACCEPT = "X-TailClip-Accept"
        private const val ENCODING = "X-TailClip-Encoding"
        private const val DEFLATE = "deflate"
        private const val FILE = "X-TailClip-File"
        private const val FILE_WORD = "file="
        /** Anything shorter fits into a packet or two as it is. */
        private const val WORTH_PACKING = 2_000
        /** How much of a file is packed to see if it's worth it: three pieces of this many bytes. */
        private const val SAMPLE = 16 * 1024
        private const val PIECE = 16 * 1024

        /** A list with commas; what isn't known is skipped. */
        private fun accepts(said: String?): Accepts {
            val words = said.orEmpty().split(',').map(String::trim)
            return Accepts(DEFLATE in words, words.firstNotNullOfOrNull { w -> w.takeIf { it.startsWith(FILE_WORD) }?.drop(FILE_WORD.length)?.toLongOrNull() } ?: 0)
        }

        /** Packs what `write` writes, the fastest way: the others take a phone three times as long to save a tenth more. */
        private fun <T : OutputStream> packed(out: T, write: (OutputStream) -> Unit): T {
            val d = Deflater(Deflater.BEST_SPEED, true)
            try {
                DeflaterOutputStream(out, d, 32 * 1024).also(write).finish()
            } finally {
                d.end()
            }
            return out
        }

        /**
         * Packs a file on its way `to` another device, except where packing would only hold it up: then it
         * goes into blocks that DEFLATE leaves as they are. Whoever unpacks it needn't know. `stores` says
         * after each piece whether the next one is stored, see `Choice.after`.
         */
        internal fun packFile(from: InputStream, to: OutputStream, stores: (Int, Int, Long, Long) -> Boolean = Choice()::after, moved: () -> Unit = {}) {
            val d = Deflater(Deflater.BEST_SPEED, true)
            val piece = ByteArray(BLOCK_HEAD + 0xFFFF)
            val room = ByteArray(32 * 1024)
            var storing = false
            var sent = 0
            var waited = 0L
            fun send(bytes: ByteArray, size: Int) {
                val start = System.nanoTime()
                if (size > 0) to.write(bytes, 0, size)
                waited += System.nanoTime() - start
                sent += size
            }
            fun squeeze(flush: Int) { do { val n = d.deflate(room, 0, room.size, flush).also { send(room, it) } } while (n == room.size) }
            /** To start at a whole byte. */
            fun store(size: Int, last: Boolean) {
                for ((i, b) in intArrayOf(if (last) 1 else 0, size, size shr 8, size.inv(), size.inv() shr 8).withIndex()) piece[i] = b.toByte()
                send(piece, BLOCK_HEAD + size)
            }
            try {
                while (true) {
                    val start = System.nanoTime()
                    sent = 0
                    waited = 0
                    val n = from.read(piece, BLOCK_HEAD, 0xFFFF)
                    if (n < 0) break
                    if (storing) store(n, last = false) else { d.setInput(piece, BLOCK_HEAD, n); squeeze(Deflater.NO_FLUSH) }
                    val was = storing
                    storing = stores(n, sent, System.nanoTime() - start - waited, waited)
                    if (storing && !was) {
                        // Everything so far, up to a whole byte. What is stored passes by the packer, so
                        // that has to start afresh after it.
                        squeeze(Deflater.SYNC_FLUSH)
                        d.reset()
                    }
                    moved()
                }
                if (storing) store(0, last = true) else { d.finish(); squeeze(Deflater.NO_FLUSH) }
            } finally {
                d.end()
            }
        }

        /** What is in front of a stored block: whether it is the last, and its size, twice. */
        private const val BLOCK_HEAD = 5

        /**
         * Whether the next piece of a file is packed or stored (docs/design/protocol.md, "Packed bodies").
         * Goes by how long things took, so it does what is faster on this phone, to that device, right
         * now, and packs if it makes little difference. Times are in nanoseconds.
         */
        internal class Choice {
            private var storing = false
            /** Since it was decided last. */
            private var read = 0L
            private var sent = 0L
            private var busy = 0L
            private var waited = 0L
            /** How many bytes were packed in a nanosecond when that didn't have to wait. */
            private var rate = 0.0
            /** How much must have been sent without a wait before storing is tried. */
            private var trial = SWALLOWED

            /**
             * `read` bytes of the file became `sent`, which took `busy`, and the connection didn't take them
             * for as long as `waited`. Returns whether to store the next piece.
             */
            fun after(read: Int, sent: Int, busy: Long, waited: Long): Boolean {
                this.read += read
                this.sent += sent
                this.busy += busy
                this.waited += waited
                if (storing) {
                    val took = this.busy + this.waited
                    if (took < WATCH) return true
                    // Only worth its bytes if it is a good deal faster.
                    storing = this.read.toDouble() / took >= 1.25 * rate
                } else if (this.waited * 8 <= this.busy) {
                    if (this.sent < trial) return false
                    // The connection would take more. Whether it takes it all is only known by trying.
                    rate = this.read.toDouble() / this.busy
                    storing = true
                    // Trying costs something on a connection that isn't that fast, so ever more rarely.
                    trial *= 2
                }
                this.read = 0
                this.sent = 0
                this.busy = 0
                this.waited = 0
                return storing
            }

            private companion object {
                /** What buffers may take in on the way, however slow the connection behind them is. */
                const val SWALLOWED = 8_000_000L
                /** How long storing is watched before it is judged, again and again. */
                const val WATCH = 100_000_000L
            }
        }

        /** JSON as it goes to a device that can unpack it, or null if it is better sent plain. */
        private fun pack(json: String): ByteArray? {
            val size = utf8Size(json)
            if (size !in WORTH_PACKING..MAX_BODY) return null
            return packed(ByteArrayOutputStream(size / 3)) { out ->
                // In pieces: a text can be so long that there isn't room for its bytes as well.
                val text = out.writer()
                for (i in json.indices step PIECE) text.write(json, i, minOf(PIECE, json.length - i))
                text.flush()
            }.toByteArray().takeIf { it.size < size }
        }

        /** Whether what comes after the first `from` bytes of a file gets much shorter: photos, films and ZIP files don't. */
        private fun shrinks(file: File, from: Long): Boolean = RandomAccessFile(file, "r").use { f ->
            val left = f.length() - from
            if (left < WORTH_PACKING) return false
            val piece = minOf(SAMPLE.toLong(), left / 3).toInt()
            val sample = ByteArray(3 * piece)
            for (i in 0..2) { f.seek(from + (left - piece) / 2 * i); f.readFully(sample, i * piece, piece) }
            packed(ByteArrayOutputStream()) { it.write(sample) }.size() < sample.size / 5 * 4
        }

        /** Frames what is written to it, for an answer whose length isn't known when it starts. */
        private class Chunks(private val out: OutputStream) : OutputStream() {
            override fun write(b: Int) = write(byteArrayOf(b.toByte()), 0, 1)

            override fun write(b: ByteArray, off: Int, len: Int) {
                if (len == 0) return
                out.write("${len.toString(16)}\r\n".toByteArray())
                out.write(b, off, len)
                out.write("\r\n".toByteArray())
            }

            fun end() = out.write("0\r\n\r\n".toByteArray())
        }

        /** The bytes that were packed, `size` at most. Throws a ZipException if they weren't. */
        private class Unpacking(from: InputStream, size: Long) : InflaterInputStream(from, Inflater(true), 16 * 1024) {
            /** Hardly anything gets longer by packing, but pieces with nothing in them could come for ever. */
            private var left = size + size / 8 + 64 * 1024

            override fun fill() {
                super.fill()
                left -= len
                if (left < 0) throw ZipException("goes on for too long")
            }

            override fun close() { try { super.close() } finally { inf.end() } }
        }

        /** Unpacks JSON that took `length` bytes, if known. Null if there are more than `most` of it. */
        private fun unpack(from: InputStream, length: Long, most: Long): String? =
            // About three times as long, as a rule.
            Unpacking(from, most).use { read(it, length * 4, most) }

        /** Reads text of about so many bytes. Null if there are more than `most`. */
        private fun read(from: InputStream, about: Long, most: Long): String? {
            var buf = ByteArray(about.coerceIn(8 * 1024, most + 1).toInt())
            var size = 0
            while (true) {
                val n = from.read(buf, size, buf.size - size)
                if (n < 0) return String(buf, 0, size, Charsets.UTF_8)
                size += n
                if (size > most) return null
                if (size == buf.size) buf = buf.copyOf(minOf(2L * size, most + 1).toInt())
            }
        }

        /** What `X-TailClip-Have` says about a clip. Null if its origin, another device's word, doesn't go in a header, or not with the rest. */
        private fun have(clip: JSONObject) = clip.optString("origin").takeIf { it.length <= 200 && it.all { c -> c in '!'..'~' } }?.let { "${clip.optLong("stamp")}-$it" }

        /** As much of a clip as it takes to compare it, or null if that makes no sense. */
        private fun parseHave(have: String) = have.substringBefore('-', "").toLongOrNull()?.let { JSONObject().put("stamp", it).put("origin", have.substringAfter('-')) }

        /**
         * Whether a clip has all that one has to have: other devices can't read a hello with one that
         * hasn't, or with something else in its place. A text that comes without its text is only there to be compared.
         */
        private fun isWhole(c: JSONObject) = listOf("id", "origin", "origin_name", "kind", "sha256", "created_at").all { c.opt(it) is String } &&
            listOf("text", "html", "name", "mime", "to").all { c.isNull(it) || c.opt(it) is String } &&
            listOf("stamp", "size").all { isCount(c.opt(it)) } && (c.isNull("items") || isCount(c.opt("items")) && c.optLong("items") <= 0xFFFFFFFF) &&
            (c.optString("kind") != "text" || !c.isNull("text"))

        private fun isCount(n: Any?) = (n is Int || n is Long) && (n as Number).toLong() >= 0

        /** Newer means a later stamp; ties go to the higher origin ID. */
        fun isNewer(c: JSONObject, than: JSONObject?): Boolean {
            if (than == null) return true
            val a = c.optLong("stamp"); val b = than.optLong("stamp")
            return if (a != b) a > b else c.optString("origin") > than.optString("origin")
        }

        /** A file name from another device, made safe to save under: its last path component, at most 200 bytes. */
        fun safeFileName(name: String): String {
            var s = name.substringAfterLast('/').map { if (it.isISOControl() || isUnseen(it)) '_' else it }.joinToString("")
            if (s.toByteArray().size > MAX_NAME) {
                val ext = s.substringAfterLast('.', "").let { if (it.isEmpty() || it.toByteArray().size > 20) "" else ".$it" }
                s = s.removeSuffix(ext)
                while (s.toByteArray().size > MAX_NAME - ext.toByteArray().size) s = s.dropLast(if (s.last().isLowSurrogate()) 2 else 1)
                s += ext
            }
            return if (s in listOf("", ".", "..")) "clip" else s
        }

        /**
         * What can't be seen in a name, or turns the direction of the text around, so that "exe" stands
         * where "txt" would. Not the two that join and part letters: Persian and many emoji need them.
         */
        private fun isUnseen(c: Char) = when (c) {
            '\u00AD', '\u061C', '\u180E', '\u200B', '\u200E', '\u200F', in '\u2028'..'\u202E', in '\u2060'..'\u206F', '\uFEFF' -> true
            else -> false
        }

        /** What goes in `X-TailClip-Key`; derived, so the key itself never travels. */
        fun requestToken(key: ByteArray): String {
            val mac = Mac.getInstance("HmacSHA256")
            mac.init(SecretKeySpec(key, "HmacSHA256"))
            return hex(mac.doFinal("tailclip-p2p-v1 request".toByteArray()))
        }

        fun sha256Hex(data: ByteArray): String = hex(MessageDigest.getInstance("SHA-256").digest(data))

        private fun hex(b: ByteArray) = buildString(2 * b.size) { for (x in b) append(HEX[x.toInt() shr 4 and 15]).append(HEX[x.toInt() and 15]) }

        private fun constantTimeEquals(a: String, b: String) = MessageDigest.isEqual(a.toByteArray(), b.toByteArray())

        private fun readLine(input: BufferedInputStream): String? {
            val buf = ByteArrayOutputStream()
            while (true) {
                val b = input.read()
                if (b < 0) return null
                if (b == '\n'.code) return buf.toString("ISO-8859-1").trimEnd('\r')
                buf.write(b)
                if (buf.size() > 8192) return null
            }
        }
    }
}
