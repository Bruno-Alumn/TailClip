package io.github.brunoalumn.tailclip

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface

/** A peer's clip as the screens and notifications show it. */
fun JSONObject.toClip(myId: String) = Clip(
    id = optString("id"), kind = optString("kind", "text"), text = optStringOrNull("text"),
    filename = optStringOrNull("name"), mime = optStringOrNull("mime"), size = optLong("size"),
    sha256 = optString("sha256"), device = optString("origin_name"),
    platform = if (optString("origin") == myId) PLATFORM else "", createdAt = optString("created_at"),
)

/** The phone's single peer node, alive while the sync service runs, and its ties to Android. */
object P2P {
    @Volatile var node: PeerNode? = null
        private set
    /** Lets the sync service refresh its notification when peers come and go. */
    @Volatile var onChange: (() -> Unit)? = null
    /** Goes up when a peer's image or file has arrived, for the thumbnails on screen. */
    val fetched = MutableStateFlow(0)

    /** Files from a sleeping device: worth asking again for a while. */
    private val RETRIES_MS = listOf(5_000L, 15_000L, 60_000L, 300_000L, 900_000L)

    private class Store(private val ctx: Context, private val prefs: Prefs) : PeerStore {
        override val key = prefs.p2pKey!!
        override val id get() = prefs.p2pId
        override val name get() = prefs.deviceName
        override var clock by prefs::p2pClock
        override var newest by prefs::p2pNewest
        override var peers by prefs::p2pPeers
        override val blobDir = File(ctx.cacheDir, "blobs")
        override fun address() = tailscaleIp()
    }

    /** Starts the node if this phone is in a group. Blocking; call off the main thread. */
    @Synchronized
    fun start(context: Context): PeerNode? {
        val ctx = context.applicationContext
        val prefs = Prefs(ctx)
        if (prefs.p2pKey == null) return null
        val n = node ?: PeerNode(
            Store(ctx, prefs),
            onClip = { c ->
                kotlin.concurrent.thread(name = "tailclip-incoming") {
                    // Of two clips at once, only the newer one belongs on the clipboard.
                    if (node?.newest?.optString("id") == c.optString("id")) Incoming.apply(ctx, prefs, c.toClip(prefs.p2pId), source(c, RETRIES_MS))
                }
            },
            onChange = { publish(prefs) },
        ).also { node = it }
        n.listen()
        prefs.p2pSeed?.let { seed -> if (n.peers.value.values.none { it.info.addr == seed }) n.greetAsync(seed) }
        n.catchUp("start")
        return n
    }

    @Synchronized
    fun stop() {
        node?.stop()
        node = null
    }

    /** Where the bytes of a peer's image or file come from. */
    private fun source(clip: JSONObject, retriesMs: List<Long>) = ClipSource {
        val file = node?.fetchBlob(clip, retriesMs) ?: throw IOException("no device has the file")
        fetched.update { it + 1 }
        file.inputStream()
    }

    /** The same for a clip on screen: the newest one, asked for once. */
    fun source(clip: Clip): ClipSource? = node?.newest?.takeIf { it.optString("id") == clip.id }?.let { source(it, emptyList()) }

    /** Without a hub, the screens and notification show the peer group's state. */
    private fun publish(prefs: Prefs) {
        if (prefs.hubPaired) return
        val n = node ?: return
        val online = n.peers.value.values.filter { it.online }
        SyncState.status.value = SyncState.status.value.copy(
            conn = if (online.isNotEmpty()) Conn.Connected else if (tailscaleIp() == null) Conn.Offline else Conn.Connecting,
            peers = online.map { Peer(it.info.name, it.info.platform, it.info.version) } +
                Peer(prefs.deviceName, PLATFORM, BuildConfig.VERSION_NAME),
            items = listOfNotNull(n.newest?.toClip(prefs.p2pId)),
            hubVersion = null,
        )
        onChange?.invoke()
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
}
