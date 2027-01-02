package io.github.brunoalumn.tailclip

import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.util.concurrent.ConcurrentHashMap

/** A peer's clip as the screens and notifications show it. */
fun JSONObject.toClip(myId: String) = Clip(
    id = optString("id"), kind = optString("kind", "text"), text = optStringOrNull("text"),
    filename = optStringOrNull("name"), mime = optStringOrNull("mime"), size = optLong("size"),
    sha256 = optString("sha256"), device = optString("origin_name"),
    platform = if (optString("origin") == myId) PLATFORM else "", createdAt = optString("created_at"),
    items = optInt("items"), html = optStringOrNull("html"),
)

/**
 * What to say about the group. `looking` until every device has had the time to answer once,
 * `invited` if there is one that is only known from its invite so far.
 */
fun groupState(online: Int, known: Int, onTailscale: Boolean, looking: Boolean, invited: Boolean = false) = when {
    online > 0 -> Conn.Connected
    !onTailscale -> Conn.Offline
    looking -> Conn.Connecting
    known == 0 && !invited -> Conn.Alone
    else -> Conn.NoneOnline
}

/** The phone's single peer node, alive while the sync service runs, and its ties to Android. */
object P2P {
    @Volatile var node: PeerNode? = null
        private set
    /** Lets the sync service refresh its notification when peers come and go. */
    @Volatile var onChange: (() -> Unit)? = null
    /** Goes up when a peer's image or file has arrived, for the thumbnails on screen. */
    val fetched = MutableStateFlow(0)

    /** Files from a sleeping device: worth asking again for a while. */
    private val RETRIES_MS = listOf(5_000L, 15_000L, 60_000L, 300_000L, 900_000L, 24 * 3_600_000L)
    private val publishing = Any()
    /** Outlives the node, which goes when the sync service restarts. */
    private val recent = Recent()
    /** Saves the pinned texts. */
    private var pins: Saver? = null
    private var asked = 0L
    private var askedPhones = true
    private var targets: ShareTargets? = null
    /** Nobody has had the time to answer yet since the phone is on Tailscale. */
    @Volatile private var looking = true
    /** That time is running. */
    @Volatile private var waiting = false
    private var prefs: Prefs? = null
    private val main = Handler(Looper.getMainLooper())

    /** The images and files that other devices can fetch. */
    private fun blobs(ctx: Context) = File(ctx.cacheDir, "blobs")

    private class Store(private val ctx: Context, private val prefs: Prefs) : PeerStore {
        override val key = prefs.p2pKey!!
        override val id get() = prefs.p2pId
        override val name get() = prefs.deviceName
        override var clock by prefs::p2pClock
        override var newest by prefs::p2pNewest
        override var peers by prefs::p2pPeers
        override var lastApplied by prefs::p2pLastApplied
        override var removed by prefs::p2pRemoved
        override val blobDir = blobs(ctx)
        override fun address() = tailscaleIp()
        override val seed get() = prefs.p2pSeed
        override val along get() = Incoming.along(ctx)

        /** With the screen off, the phone falls asleep in the middle of a large file otherwise. */
        override fun <T> awake(work: () -> T): T {
            val lock = ctx.getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "TailClip:transfer")
            lock.acquire(AWAKE_MS)
            try { return work() } finally { if (lock.isHeld) lock.release() }
        }
    }

    private const val AWAKE_MS = 30 * 60_000L
    /** How long a device may take to answer a hello. */
    private const val ANSWER_MS = 10_000L

    /** Starts the node if this phone is in a group. Blocking; call off the main thread. */
    @Synchronized
    fun start(context: Context): PeerNode? {
        val ctx = context.applicationContext
        val prefs = Prefs(ctx)
        if (prefs.p2pKey == null) return null
        // What couldn't be saved yet is only here.
        if (node == null && pins?.failed != true) recent.restore(prefs.p2pPinned)
        val shown = targets ?: ShareTargets(ctx).also { targets = it }
        val n = node ?: try {
            PeerNode(
                Store(ctx, prefs),
                onClip = { take(ctx, prefs, it) },
                onChange = { publish(prefs); node?.let { n -> shown.show(n.peers.value.values.map { it.info }) } },
                recent = recent,
            )
        } catch (e: IllegalArgumentException) {
            // A saved key that isn't one. Thrown on, it would end the app every time it starts.
            Log.w("TailClipP2P", "can't use the saved group key: ${e.message}")
            return null
        }
        val new = node == null
        if (new) { onItsWay = ConcurrentHashMap.newKeySet(); looking = true; this.prefs = prefs }
        node = n
        n.listen()
        if (new) {
            Incoming.tidy(ctx)
            // Cut off when Android ended the app, or the phone was switched off.
            // 0.21 and earlier noted the clip's ID.
            n.newest?.takeIf { prefs.awaited.isNotEmpty() && prefs.awaited in listOf(it.optString("sha256"), it.optString("id")) }?.let { take(ctx, prefs, it, again = true) }
        }
        asked = SystemClock.elapsedRealtime()
        askedPhones = true
        n.catchUp("start")
        startWaiting(prefs)
        return n
    }

    /** The images and files that this node is fetching, or waits to fetch, by SHA-256. */
    @Volatile private var onItsWay = ConcurrentHashMap.newKeySet<String>()

    private fun take(ctx: Context, prefs: Prefs, c: JSONObject, again: Boolean = false) {
        val id = c.optString("id")
        val onItsWay = onItsWay
        kotlin.concurrent.thread(name = "tailclip-incoming") {
            // Of two clips at once, only the newer one belongs on the clipboard.
            if (node == null) return@thread
            // Asked again before each step. A node that has stopped since doesn't know of a newer one.
            val isNewest = { node?.newest.let { it == null || it.optString("id") == id } || recent.isLastToPaste(id) }
            if (!isNewest()) return@thread
            val sha = c.optString("sha256")
            if (!again) prefs.latest.comes(sha, given = c.has("to"))
            if (c.optString("kind") != "text") {
                prefs.awaited = sha
                // Sent again while this phone waits for the same file: who waits goes on, once.
                if (!onItsWay.add(sha)) { prefs.latest.arrivesAgain(sha); return@thread }
            }
            try {
                // The phone may have left the Wi-Fi by the time the file can be had.
                val from = source(c, RETRIES_MS) { c.optLong("size") <= Incoming.largest(ctx, prefs) }
                if (Incoming.apply(ctx, prefs, c.toClip(prefs.p2pId), from, again, isNewest) && prefs.awaited == sha) prefs.awaited = ""
            } finally {
                onItsWay.remove(sha)
            }
        }
    }


    /**
     * Listens at the phone's current address and asks every device for news. Blocking; call
     * off the main thread. Nothing happens once the node has been stopped.
     *
     * Waking the phone with the app in front asks for this twice in the same moment. The
     * second time would only fetch the same answers, so it waits out a few seconds, unless
     * the network has just changed and the earlier answers no longer count (`always`).
     *
     * If `onlyScreen` turned on, other phones are left to sleep, as long as a computer answers.
     */
    @Synchronized
    fun catchUp(reason: String, always: Boolean = false, onlyScreen: Boolean = false) {
        val n = node ?: return
        n.listen()
        val now = SystemClock.elapsedRealtime()
        val soon = !always && now - asked < 3_000
        if (soon && (askedPhones || onlyScreen)) return
        asked = now
        askedPhones = !onlyScreen
        prefs?.let(::startWaiting)
        n.catchUp(reason, if (onlyScreen) PeerNode.Whom.ComputersFirst else if (soon) PeerNode.Whom.Phones else PeerNode.Whom.Everyone)
    }

    /** The devices were just asked: says so if none has answered in the time they get. */
    private fun startWaiting(prefs: Prefs) {
        if (!looking || waiting || tailscaleIp() == null) return
        waiting = true
        main.postDelayed({ stopWaiting(); looking = false; kotlin.concurrent.thread(name = "tailclip-looked") { publish(prefs) } }, ANSWER_MS)
    }

    private fun stopWaiting() {
        main.removeCallbacksAndMessages(null)
        waiting = false
    }

    /** The phone no longer pays for data: files too large for a mobile network can be fetched. */
    fun unmetered() { node?.stir() }

    @Synchronized
    fun stop() {
        stopWaiting()
        node?.stop()
        node = null
    }

    /** Leaves the group and forgets what came from it. All in one go: a `start` in between would join it again. */
    @Synchronized
    fun leave(ctx: Context, prefs: Prefs) {
        node?.leave()
        node = null
        // Also if nothing was running.
        blobs(ctx).deleteRecursively()
        prefs.leaveP2P()
        Thumbs.clear()
        recent.forget()
        pins?.forget()
        targets?.show(emptyList())
        if (!prefs.hubPaired) SyncState.status.value = SyncStatus()
    }

    /** Pins a text in the list, or takes it off. Blocking. False if it can't be pinned. */
    @Synchronized
    fun pin(prefs: Prefs, clip: Clip, on: Boolean): Boolean {
        val done = recent.pin(clip.sha256, on)
        (pins ?: Saver(this) { prefs.savePinned(recent.pinned) }.also { pins = it }).save()
        publish(prefs)
        return done
    }

    /** Takes a clip off this phone's list. Blocking. False if it can't be removed. */
    fun remove(prefs: Prefs, clip: Clip): Boolean {
        val done = node?.removeRecent(clip.sha256) ?: recent.remove(clip.sha256)
        if (done) Thumbs.evict(clip.id)
        publish(prefs)
        return done
    }

    /** Empties the list of recent clips down to the newest and what is pinned, and deletes TailClip's copies of their files. */
    fun clearRecent(prefs: Prefs) {
        kotlin.concurrent.thread(name = "tailclip-clear") {
            node?.clearRecent() ?: recent.clear()
            Thumbs.clear()
            publish(prefs)
        }
    }

    /**
     * Makes a clip on screen the newest one everywhere. `saved` is its image or file, or its files, in
     * Downloads. Blocking; whether a device has it, or null if its image or file is nowhere to be found.
     */
    fun sendAgain(prefs: Prefs, clip: Clip, saved: List<FileBundle.Source> = emptyList()): Boolean? {
        val c = find(clip) ?: return null
        // What is in Downloads isn't fetched a second time. A large one that was edited there is sent as it is now.
        if (!clip.isText && node?.holdAgain(c, saved) != true && clip.isLarge) return null
        prefs.latest.sending(clip.sha256)
        val reached = node?.sendAgain(c)
        if (reached != true) prefs.latest.notSent(clip.sha256)
        return reached
    }

    /** Whether a clip is still in the list, and wasn't taken off it meanwhile. */
    fun has(clip: Clip) = recent.has(clip.sha256)

    private fun find(clip: Clip) = recent.clips.find { it.optString("id") == clip.id }

    /** Where the bytes of a peer's image or file come from. */
    private fun source(raw: JSONObject, retriesMs: List<Long>, asked: Boolean = false, allowed: () -> Boolean = { true }) = object : ClipSource {
        private fun fetch(): File {
            val file = node?.fetchBlob(raw, retriesMs, asked, allowed) ?: throw IOException("no device has the file")
            fetched.update { it + 1 }
            return file
        }
        override fun read(clip: Clip) = fetch().inputStream()
        override fun file(clip: Clip) = fetch()
    }

    /** The same for a clip on screen. A large file goes on after the connection was gone for a moment. */
    fun source(clip: Clip): ClipSource? = find(clip)?.let { source(it, if (clip.isLarge) listOf(5_000, 15_000, 60_000) else emptyList(), asked = true) }

    /** A large file that is in Downloads now isn't kept a second time, unless it came from this phone: the others get it here. */
    fun saved(prefs: Prefs, clip: Clip) { if (clip.isLarge && !Incoming.isMine(prefs, clip)) node?.drop(clip.sha256) }

    val anyoneOnline: Boolean get() = node?.peers?.value?.values?.any { it.online } == true

    /** Without a hub, the screens and notification show the peer group's state. */
    private fun publish(prefs: Prefs) {
        if (prefs.hubPaired) return
        // One at a time: of two that overlap, the older view of the peers could be the one that stays.
        synchronized(publishing) {
            val n = node ?: return
            val peers = n.peers.value.values
            val online = peers.filter { it.online }
            val onTailscale = tailscaleIp() != null
            // Back on it, they are asked anew.
            if (!onTailscale) { stopWaiting(); looking = true }
            SyncState.status.value = SyncState.status.value.copy(
                conn = groupState(online.size, peers.size, onTailscale, looking, invited = prefs.p2pSeed != null && prefs.p2pRemoved.isEmpty()),
                peers = online.map { Peer(it.info.name, it.info.platform, it.info.version) } +
                    Peer(prefs.deviceName, PLATFORM, BuildConfig.VERSION_NAME),
                items = prefs.p2pId.let { me -> recent.clips.map { it.toClip(me).copy(pinned = recent.isPinned(it.optString("sha256"))) } },
                hubVersion = null,
            )
        }
        onChange?.invoke()
    }

    /**
     * This phone's Tailscale address. Only the VPN interface (tun) counts: mobile carriers
     * also hand out addresses in 100.64.0.0/10, and listening there would expose the port
     * to the carrier's network.
     */
    fun tailscaleIp(): InetAddress? = runCatching {
        NetworkInterface.getNetworkInterfaces().toList()
            .filter { it.name.startsWith("tun") && it.isUp }
            .flatMap { it.inetAddresses.toList() }
            .firstOrNull { a -> a is Inet4Address && a.address[0].toInt() and 0xff == 100 && (a.address[1].toInt() and 0xc0) == 64 }
    }.getOrNull()
}
