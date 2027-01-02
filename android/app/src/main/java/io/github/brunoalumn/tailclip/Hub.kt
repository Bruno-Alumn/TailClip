package io.github.brunoalumn.tailclip

import android.net.Uri
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.Proxy
import java.net.URL
import java.net.URLEncoder
import java.text.Normalizer

const val PLATFORM = "android"

data class Clip(
    val id: String,
    val kind: String,
    val text: String?,
    val filename: String?,
    val mime: String?,
    val size: Long,
    val sha256: String,
    val device: String,
    val platform: String,
    val createdAt: String,
    /** Above 0 if the file is a bundle: how many files and folders were copied together. */
    val items: Int = 0,
    /** The text with its formatting, if it has any. */
    val html: String? = null,
    /** It stays in the list, above the others. */
    val pinned: Boolean = false,
) {
    val isText get() = kind == "text"
    /** A file that is only fetched when someone asks for it. */
    val isLarge get() = !isText && size > PeerNode.MAX_UNASKED
    val isImage get() = kind == "image" && (mime ?: "").startsWith("image/") && mime != "image/svg+xml"

    /** An image or file's name to show. A bundle is called what was copied, not the ZIP file it travels as. */
    val title: String get() = (if (items > 0) filename?.removeSuffix(".zip") else filename) ?: kind

    /**
     * Whether every one of these words is in the text or the file's name, whatever its case.
     * Only looks at the start of a long text.
     */
    fun has(words: String): Boolean {
        // An "ü" can be stored as one character or as two.
        fun whole(s: String) = Normalizer.normalize(s, Normalizer.Form.NFC)
        val inside = whole(if (isText) text.orEmpty().take(10_000) else title)
        return whole(words).split(' ').all { inside.contains(it, ignoreCase = true) }
    }

    /**
     * The web address this clip consists of, if it's that and nothing else, for a button that
     * opens it. Only http and https: the text may come from anywhere, and other kinds start apps.
     */
    val link: String? get() = text?.takeIf { isText && it.length <= 8192 }?.trim()?.takeIf(LINK::matches)

    companion object {
        private val LINK = Regex("""https?://[\p{L}\p{N}\[][^\s\p{Cc}\p{Z}"<>\\`]*""", RegexOption.IGNORE_CASE)

        fun from(o: JSONObject) = Clip(
            id = o.getString("id"),
            kind = o.optString("kind", "text"),
            text = o.optStringOrNull("text"),
            filename = o.optStringOrNull("filename"),
            mime = o.optStringOrNull("mime"),
            size = o.optLong("size"),
            sha256 = o.optString("sha256"),
            device = o.optString("device"),
            platform = o.optString("platform"),
            createdAt = o.optString("created_at"),
        )
    }
}

data class Peer(val device: String, val platform: String, val version: String?)

fun JSONObject.optStringOrNull(key: String): String? =
    if (has(key) && !isNull(key)) getString(key) else null

fun parsePeers(a: JSONArray?): List<Peer> =
    (0 until (a?.length() ?: 0)).map {
        val p = a!!.getJSONObject(it)
        Peer(p.optString("device"), p.optString("platform"), p.optStringOrNull("version"))
    }

/** Where the bytes of an image or file come from: the hub, or another device. */
fun interface ClipSource {
    fun read(clip: Clip): InputStream

    /** The file on disk already, if this source keeps one, so a bundle needn't be copied to unpack it. */
    fun file(clip: Clip): File? = null
}

class HubError(val status: Int, message: String) : IOException(message)

/** Talks to a TailClip hub over its HTTP API. Every call blocks; use it off the main thread. */
class Hub(baseUrl: String, private val token: String, private val device: String) : ClipSource {
    val base = baseUrl.trimEnd('/')

    fun open(path: String, method: String = "GET", readTimeoutMs: Int = 30_000): HttpURLConnection {
        val url = URL(base + path)
        // With Tailscale off, whoever has a hub's address there on this network would get the token and
        // every copy. A hub on the home network is called as ever.
        if (!staysInside(url.host, InetAddress.getAllByName(url.host).toList(), { P2P.tailscaleIp()?.address })) throw IOException("Tailscale isn't carrying calls to the hub")
        // Straight to the hub, as for peers: a web proxy has no business seeing what was copied.
        val c = url.openConnection(Proxy.NO_PROXY) as HttpURLConnection
        // Wherever that leads, the token would go with it.
        c.instanceFollowRedirects = false
        c.requestMethod = method
        c.connectTimeout = 10_000
        c.readTimeout = readTimeoutMs
        c.setRequestProperty("X-TailClip-Token", token)
        c.setRequestProperty("X-TailClip-Platform", PLATFORM)
        c.setRequestProperty("X-TailClip-Version", BuildConfig.VERSION_NAME)
        return c
    }

    private fun check(c: HttpURLConnection): HttpURLConnection {
        val code = c.responseCode
        if (code !in 200..299) {
            c.disconnect()
            throw HubError(code, if (code == 401) "The hub doesn't accept this phone's token" else "The hub answered $code")
        }
        return c
    }

    private fun json(c: HttpURLConnection): JSONObject =
        check(c).inputStream.use { JSONObject(it.readBytes().toString(Charsets.UTF_8)) }

    fun info(): JSONObject = json(open("/api/info"))

    fun history(): List<Clip> {
        val items = json(open("/api/history")).optJSONArray("items") ?: JSONArray()
        return (0 until items.length()).map { Clip.from(items.getJSONObject(it)) }
    }

    fun sendText(text: String): Clip {
        val c = open("/api/clip", "POST")
        c.doOutput = true
        c.setRequestProperty("Content-Type", "application/json")
        val body = JSONObject().put("text", text).put("device", device).put("platform", PLATFORM)
        c.outputStream.use { it.write(body.toString().toByteArray()) }
        return Clip.from(json(c).getJSONObject("item"))
    }

    /** Streams a file to the hub. `progress` gets bytes sent so far. */
    fun sendFile(input: InputStream, name: String, mime: String, size: Long, progress: (Long) -> Unit = {}): Clip {
        // Not in a header, which can't hold every name: with "Büro" no call would get out.
        val c = open("/api/clip?device=" + URLEncoder.encode(device, "UTF-8").replace("+", "%20"), "POST", readTimeoutMs = 120_000)
        c.doOutput = true
        if (size > 0) c.setFixedLengthStreamingMode(size) else c.setChunkedStreamingMode(64 * 1024)
        c.setRequestProperty("Content-Type", mime)
        c.setRequestProperty("X-TailClip-Filename", URLEncoder.encode(name, "UTF-8").replace("+", "%20"))
        c.setRequestProperty("X-TailClip-Kind", if (mime.startsWith("image/")) "image" else "file")
        c.outputStream.use { out -> copy(input, out, progress) }
        return Clip.from(json(c).getJSONObject("item"))
    }

    override fun read(clip: Clip): InputStream =
        check(open("/api/files/" + Uri.encode(clip.id), readTimeoutMs = 120_000)).inputStream

    fun fileBytes(clip: Clip, inline: Boolean = true): ByteArray {
        val c = check(open("/api/files/" + Uri.encode(clip.id) + if (inline) "?inline=1" else ""))
        return c.inputStream.use { it.readBytes() }
    }

    fun delete(id: String) {
        check(open("/api/items/" + Uri.encode(id), "DELETE")).disconnect()
    }

    private fun copy(input: InputStream, out: OutputStream, progress: (Long) -> Unit) {
        val buf = ByteArray(64 * 1024)
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            out.write(buf, 0, n)
            total += n
            progress(total)
        }
    }

    companion object {
        /** Whether a hub's address is one that only Tailscale reaches. */
        fun onTailnet(url: String): Boolean {
            val host = url.substringAfter("://").substringBefore('/').substringBefore(':').lowercase()
            val parts = host.split('.').map { it.toIntOrNull() }
            // A bare name can be MagicDNS, but home routers answer for names as well.
            return host.endsWith(".ts.net") || (parts.size == 4 && parts[0] == 100 && parts[1] in 64..127)
        }

        /**
         * Whether `host`, found at the addresses `found`, may be called: a Tailscale address only from the phone's own
         * address there, and a name of Tailscale's (`*.ts.net`) only if it leads to such an address.
         */
        fun staysInside(host: String, found: List<InetAddress>, me: () -> ByteArray?, sentFrom: (String) -> ByteArray? = PeerNode::sentFrom): Boolean {
            val named = host.trimEnd('.').endsWith(".ts.net", ignoreCase = true)
            // Which one is called isn't known, so it has to be fine for all of them.
            return found.isNotEmpty() && found.all {
                val ip = it.address
                when {
                    ip.size == 16 && ip.take(6) == TAILSCALE_V6 -> me() != null
                    PeerNode.inTailscaleRange(ip) -> PeerNode.staysInside("${it.hostAddress}:0", me, sentFrom)
                    else -> !named
                }
            }
        }

        /** fd7a:115c:a1e0::/48 */
        private val TAILSCALE_V6 = listOf(0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0).map { it.toByte() }

        /**
         * Reads a pairing link like `http://100.x.y.z:8787/?token=abc` (what the web app's
         * QR code and `tailclip pair` show) into the hub's address and token.
         */
        fun parsePairing(raw: String): Pair<String, String>? {
            val text = raw.trim()
            val match = Regex("""https?://[^\s"'<>]+""").find(text) ?: return null
            val uri = Uri.parse(match.value)
            val token = uri.getQueryParameter("token")?.trim()?.takeIf { it.length >= 16 } ?: return null
            val host = uri.host ?: return null
            val port = if (uri.port > 0) ":${uri.port}" else ""
            return "${uri.scheme}://$host$port" to token
        }
    }
}
