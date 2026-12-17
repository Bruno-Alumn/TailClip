package io.github.brunoalumn.tailclip

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.util.Base64
import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.ServerSocket
import java.net.Socket
import java.net.URL
import java.util.UUID
import java.util.concurrent.Executors
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

private const val TAG = "TailClipP2P"

/**
 * Peer-to-peer mode (preview): the 1.0 protocol from `core/`, so the phone syncs with
 * other devices directly instead of through the hub. The phone can't ask Tailscale who
 * is online, so it learns peers from the device it joined through and from gossip.
 */
class P2PNode(private val ctx: Context) {
    data class PeerInfo(val id: String, val name: String, val platform: String, val addr: String, val version: String = "") {
        fun json() = JSONObject().put("id", id).put("name", name).put("platform", platform).put("addr", addr).put("version", version)

        companion object {
            fun from(o: JSONObject) = PeerInfo(o.optString("id"), o.optString("name"), o.optString("platform"), o.optString("addr"), o.optString("version"))
        }
    }

    data class Peer(val info: PeerInfo, val online: Boolean)

    private val prefs = Prefs(ctx)

    /** Without a hub, the screens and notification show the peer group's state. */
    private fun publish() {
        if (prefs.hubPaired) return
        val list = peers.value.values
        val clip = synchronized(lock) { newest }?.let { c ->
            Clip(
                id = c.optString("id"), kind = "text", text = c.optString("text"), filename = null, mime = null,
                size = c.optLong("size"), sha256 = c.optString("sha256"),
                device = c.optString("origin_name"), platform = if (c.optString("origin") == prefs.p2pId) PLATFORM else "",
                createdAt = c.optString("created_at"),
            )
        }
        val online = list.filter { it.online }
        SyncState.status.value = SyncState.status.value.copy(
            conn = if (online.isNotEmpty()) Conn.Connected else if (tailscaleIp() == null) Conn.Offline else Conn.Connecting,
            peers = online.map { Peer(it.info.name, it.info.platform, it.info.version) } +
                Peer(prefs.deviceName, PLATFORM, BuildConfig.VERSION_NAME),
            items = listOfNotNull(clip),
            hubVersion = null,
        )
        P2P.onChange?.invoke()
    }
    private val key: ByteArray = Base64.decode(prefs.p2pKey!!, Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP)
    private val token: String = hmacHex(key, "tailclip-p2p-v1 request")
    private val pool = Executors.newCachedThreadPool()
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var server: ServerSocket? = null
    @Volatile private var running = false
    private val lock = Any()

    val peers = MutableStateFlow<Map<String, Peer>>(emptyMap())
    private var clock: Long = prefs.p2pClock
    private var newest: JSONObject? = prefs.p2pNewest?.let { runCatching { JSONObject(it) }.getOrNull() }

    init {
        val saved = runCatching { JSONArray(prefs.p2pPeers ?: "[]") }.getOrDefault(JSONArray())
        peers.value = (0 until saved.length()).map { PeerInfo.from(saved.getJSONObject(it)) }.associate { it.id to Peer(it, false) }
        prefs.p2pSeed?.let { seed -> if (peers.value.values.none { it.info.addr == seed }) greetAsync(seed) }
    }

    private fun me(): PeerInfo {
        val ip = tailscaleIp()
        return PeerInfo(prefs.p2pId, prefs.deviceName, PLATFORM, ip?.let { "${it.hostAddress}:$PORT" } ?: "", BuildConfig.VERSION_NAME)
    }

    // ------------------------------------------------------------------ listening

    /** Starts (or restarts) listening on this phone's Tailscale address, if Tailscale is on. */
    fun listen() {
        running = true
        val ip = tailscaleIp()
        val current = server
        if (current != null && !current.isClosed && current.inetAddress == ip) return
        current?.close()
        if (ip == null) {
            Log.i(TAG, "no Tailscale address; not listening")
            return
        }
        val s = try {
            ServerSocket().apply { reuseAddress = true; bind(InetSocketAddress(ip, PORT), 16) }
        } catch (e: Exception) {
            Log.w(TAG, "can't listen on ${ip.hostAddress}: ${e.message}")
            return
        }
        server = s
        Log.i(TAG, "listening on ${ip.hostAddress}:$PORT")
        pool.execute {
            while (running && !s.isClosed) {
                val c = try { s.accept() } catch (_: Exception) { break }
                pool.execute { handle(c) }
            }
        }
    }

    fun stop() {
        running = false
        server?.close()
        server = null
    }

    private fun handle(sock: Socket) {
        sock.use { s ->
            s.soTimeout = 5_000
            val input = BufferedInputStream(s.getInputStream())
            val requestLine = readLine(input) ?: return
            val headers = HashMap<String, String>()
            while (true) {
                val line = readLine(input) ?: return
                if (line.isEmpty()) break
                val i = line.indexOf(':')
                if (i > 0) headers[line.substring(0, i).trim().lowercase()] = line.substring(i + 1).trim()
            }
            val len = headers["content-length"]?.toIntOrNull() ?: 0
            val body = ByteArray(len)
            var read = 0
            while (read < len) {
                val n = input.read(body, read, len - read)
                if (n < 0) break
                read += n
            }
            val (method, path) = requestLine.split(" ").let { (it.getOrNull(0) ?: "") to (it.getOrNull(1) ?: "") }
            val (status, reply) = if (!constantTimeEquals(headers["x-tailclip-key"] ?: "", token)) {
                401 to "{}"
            } else {
                headers["x-tailclip-peer"]?.let { h ->
                    runCatching {
                        val info = PeerInfo.from(JSONObject(String(Base64.decode(h, Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP))))
                        learn(info.copy(addr = "${s.inetAddress.hostAddress}:$PORT"), seen = true)
                    }
                }
                when {
                    method == "GET" && path.startsWith("/v1/hello") -> 200 to hello().toString()
                    method == "GET" && path.startsWith("/v1/newest") -> 200 to (synchronized(lock) { newest }?.toString() ?: "null")
                    method == "POST" && path.startsWith("/v1/clip") -> {
                        val clip = JSONObject(String(body, Charsets.UTF_8))
                        val accepted = accept(clip, "received")
                        200 to JSONObject().put("accepted", accepted).put("newest", if (accepted) JSONObject.NULL else (synchronized(lock) { newest } ?: JSONObject.NULL)).toString()
                    }
                    else -> 404 to "{}"
                }
            }
            val bytes = reply.toByteArray()
            val out = s.getOutputStream()
            out.write("HTTP/1.1 $status ${if (status == 200) "OK" else "Error"}\r\nContent-Type: application/json\r\nContent-Length: ${bytes.size}\r\nConnection: close\r\n\r\n".toByteArray())
            out.write(bytes)
            out.flush()
        }
    }

    private fun hello(): JSONObject = synchronized(lock) {
        JSONObject().put("me", me().json()).put("clock", clock).put("newest", newest ?: JSONObject.NULL)
            .put("peers", JSONArray(peers.value.values.map { it.info.json() }))
    }

    // ------------------------------------------------------------------ state

    private fun stampOf(c: JSONObject) = c.optLong("stamp")

    private fun isNewer(c: JSONObject, than: JSONObject?): Boolean {
        if (than == null) return true
        val a = stampOf(c); val b = stampOf(than)
        return if (a != b) a > b else c.optString("origin") > than.optString("origin")
    }

    /** Takes a clip if it's newer than ours, and puts its text on the clipboard. */
    fun accept(clip: JSONObject, how: String): Boolean {
        val firstEver: Boolean
        synchronized(lock) {
            clock = maxOf(clock, stampOf(clip))
            prefs.p2pClock = clock
            if (!isNewer(clip, newest)) return false
            firstEver = newest == null
            newest = clip
            prefs.p2pNewest = clip.toString()
        }
        publish()
        Log.i(TAG, "$how: clip from ${clip.optString("origin_name")} (t=${stampOf(clip)})")
        val text = clip.optString("text")
        // Just joined: what we caught up on is the starting point, not news to paste.
        if (firstEver && how.startsWith("caught up")) return true
        if (clip.optString("origin") != prefs.p2pId && text.isNotEmpty() && prefs.autoCopy) {
            prefs.lastSha = clip.optString("sha256")
            main.post { ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("TailClip", text)) }
        }
        return true
    }

    private fun learn(info: PeerInfo, seen: Boolean) {
        if (info.id.isEmpty() || info.id == prefs.p2pId) return
        var added = false
        synchronized(lock) {
            // One address is one device: a device seen at an address replaces older identities there.
            if (seen && info.addr.isNotEmpty()) {
                peers.value = peers.value.filter { (id, p) -> id == info.id || p.info.addr != info.addr }
            } else if (info.addr.isNotEmpty() && peers.value[info.id] == null && peers.value.values.any { it.info.addr == info.addr }) {
                return
            }
            val old = peers.value[info.id]
            val merged = Peer(
                info.copy(addr = info.addr.ifEmpty { old?.info?.addr ?: "" }),
                online = seen || (old?.online ?: false),
            )
            if (old != merged) {
                added = old == null
                peers.value = peers.value + (info.id to merged)
                prefs.p2pPeers = JSONArray(peers.value.values.map { it.info.json() }).toString()
            }
        }
        if (added && seen) Log.i(TAG, "found ${info.name} (${info.platform}) at ${info.addr}")
        publish()
    }

    private fun markOffline(id: String) {
        synchronized(lock) { peers.value[id]?.let { peers.value = peers.value + (id to it.copy(online = false)) } }
        publish()
    }

    // ------------------------------------------------------------------ talking to peers

    private fun open(addr: String, path: String, method: String = "GET"): HttpURLConnection {
        val c = URL("http://$addr$path").openConnection() as HttpURLConnection
        c.requestMethod = method
        c.connectTimeout = 3_000
        c.readTimeout = 5_000
        c.setRequestProperty("X-TailClip-Key", token)
        c.setRequestProperty("X-TailClip-Peer", Base64.encodeToString(me().json().toString().toByteArray(), Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP))
        return c
    }

    /** Says hello to a peer: learns it and the peers it knows, and catches up if it has something newer. */
    fun greet(addr: String): Boolean = try {
        val c = open(addr, "/v1/hello")
        if (c.responseCode != 200) { c.disconnect(); false } else {
            val h = JSONObject(c.inputStream.use { it.readBytes().toString(Charsets.UTF_8) })
            val info = PeerInfo.from(h.getJSONObject("me")).let { if (it.addr.isEmpty()) it.copy(addr = addr) else it }
            learn(info, seen = true)
            h.optJSONArray("peers")?.let { a -> for (i in 0 until a.length()) learn(PeerInfo.from(a.getJSONObject(i)), seen = false) }
            h.optJSONObject("newest")?.let { accept(it, "caught up from ${info.name}") }
            true
        }
    } catch (e: Exception) {
        false
    }

    private fun greetAsync(addr: String) = pool.execute { greet(addr) }

    /** Asks every known peer for news: on start, when the network returns, when the screen turns on. */
    fun catchUp(reason: String) {
        publish()
        val all = peers.value.values.map { it.info }.filter { it.addr.isNotEmpty() }
        Log.i(TAG, "catching up ($reason) with ${all.size} peers")
        for (p in all) pool.execute { if (!greet(p.addr)) markOffline(p.id) }
    }

    /** Copies text "from this phone" to every peer. Blocking; returns how many took it. */
    fun sendText(text: String): Int {
        val clip = synchronized(lock) {
            clock = maxOf(System.currentTimeMillis(), clock + 1)
            prefs.p2pClock = clock
            JSONObject().put("id", UUID.randomUUID().toString().replace("-", "")).put("origin", prefs.p2pId)
                .put("origin_name", prefs.deviceName).put("stamp", clock).put("kind", "text").put("text", text)
                .put("size", text.toByteArray().size).put("sha256", sha256(text)).put("created_at", java.time.Instant.now().toString())
                .also { newest = it; prefs.p2pNewest = it.toString() }
        }
        publish()
        val targets = peers.value.values.map { it.info }.filter { it.addr.isNotEmpty() }
        val results = targets.map { p ->
            pool.submit<Boolean> {
                val t = System.currentTimeMillis()
                try {
                    val c = open(p.addr, "/v1/clip", "POST")
                    c.doOutput = true
                    c.setRequestProperty("Content-Type", "application/json")
                    c.outputStream.use { it.write(clip.toString().toByteArray()) }
                    val ok = c.responseCode == 200
                    c.inputStream.use { it.readBytes() }
                    Log.i(TAG, "sent to ${p.name} in ${System.currentTimeMillis() - t} ms")
                    ok
                } catch (e: Exception) {
                    Log.i(TAG, "couldn't reach ${p.name}: ${e.javaClass.simpleName}")
                    markOffline(p.id)
                    false
                }
            }
        }
        return results.count { runCatching { it.get() }.getOrDefault(false) }
    }

    companion object {
        const val PORT = 8788

        /** `tailclip://join?k=<group key>&p=<ip:port>` from `tailclipd invite`. */
        fun parseInvite(raw: String): Pair<String, String?>? {
            val q = raw.trim().takeIf { it.startsWith("tailclip://join?") }?.substringAfter('?') ?: return null
            val parts = q.split('&').mapNotNull { it.split('=', limit = 2).takeIf { p -> p.size == 2 } }.associate { it[0] to it[1] }
            val k = parts["k"]?.takeIf { runCatching { Base64.decode(it, Base64.URL_SAFE or Base64.NO_PADDING).size == 32 }.getOrDefault(false) } ?: return null
            return k to parts["p"]?.takeIf { it.isNotEmpty() }
        }

        /**
         * This phone's Tailscale address. Only the VPN interface (tun) counts: mobile carriers
         * also hand out addresses in 100.64.0.0/10, and listening there would expose the port
         * to the carrier's network.
         */
        fun tailscaleIp(): InetAddress? = runCatching {
            NetworkInterface.getNetworkInterfaces().toList()
                .filter { it.isUp && it.name.startsWith("tun") }
                .flatMap { it.inetAddresses.toList() }
                .firstOrNull { a -> a is Inet4Address && a.address[0].toInt() and 0xff == 100 && (a.address[1].toInt() and 0xc0) == 64 }
        }.getOrNull()

        private fun hmacHex(key: ByteArray, msg: String): String {
            val mac = Mac.getInstance("HmacSHA256")
            mac.init(SecretKeySpec(key, "HmacSHA256"))
            return mac.doFinal(msg.toByteArray()).joinToString("") { "%02x".format(it) }
        }

        private fun constantTimeEquals(a: String, b: String) = java.security.MessageDigest.isEqual(a.toByteArray(), b.toByteArray())

        private fun readLine(input: BufferedInputStream): String? {
            val buf = ByteArrayOutputStream()
            while (true) {
                val b = input.read()
                if (b < 0) return if (buf.size() == 0) null else buf.toString("ISO-8859-1")
                if (b == '\n'.code) return buf.toString("ISO-8859-1").trimEnd('\r')
                buf.write(b)
                if (buf.size() > 8192) return null
            }
        }
    }
}

/** The phone's single node, alive while the sync service runs. */
object P2P {
    @Volatile var node: P2PNode? = null
    /** Lets the sync service refresh its notification when peers come and go. */
    @Volatile var onChange: (() -> Unit)? = null

    fun start(ctx: Context) {
        if (Prefs(ctx).p2pKey == null) return
        val n = node ?: P2PNode(ctx.applicationContext).also { node = it }
        n.listen()
        n.catchUp("start")
    }

    fun stop() {
        node?.stop()
        node = null
    }
}
