package io.github.brunoalumn.tailclip

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.os.Environment
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.provider.MediaStore
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONObject
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URLEncoder
import kotlin.concurrent.thread
import kotlin.reflect.KMutableProperty0

private const val TAG = "TailClip"

enum class Conn { Idle, Connecting, Connected, Offline, Unauthorized }

data class SyncStatus(
    val conn: Conn = Conn.Idle,
    val peers: List<Peer> = emptyList(),
    val items: List<Clip> = emptyList(),
    val hubVersion: String? = null,
)

/** What the app's screens show. The sync service writes it; the UI only reads it. */
object SyncState {
    val status = MutableStateFlow(SyncStatus())
}

object Notifications {
    const val STATUS = "status"
    const val RECEIVED = "received"
    const val STATUS_ID = 1

    fun createChannels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(STATUS, ctx.getString(R.string.channel_status), NotificationManager.IMPORTANCE_MIN).apply {
                description = ctx.getString(R.string.channel_status_desc)
                setShowBadge(false)
            },
        )
        nm.createNotificationChannel(
            NotificationChannel(RECEIVED, ctx.getString(R.string.channel_received), NotificationManager.IMPORTANCE_DEFAULT).apply {
                description = ctx.getString(R.string.channel_received_desc)
            },
        )
    }

    fun canPost(ctx: Context) =
        ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    fun openApp(ctx: Context): PendingIntent = PendingIntent.getActivity(
        ctx, 0, Intent(ctx, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE,
    )

    /** Android doesn't let syncing start from the background. Takes the place of the status, which then replaces it again. */
    fun stopped(ctx: Context) {
        if (!canPost(ctx)) return
        val n = NotificationCompat.Builder(ctx, STATUS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(ctx.getString(R.string.status_stopped))
            .setContentIntent(openApp(ctx))
            .setSilent(true)
            .build()
        ctx.getSystemService(NotificationManager::class.java).notify(STATUS_ID, n)
    }

    fun received(ctx: Context, id: Int, title: String, text: String, open: PendingIntent) {
        if (!canPost(ctx)) return
        val n = NotificationCompat.Builder(ctx, RECEIVED)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(title)
            .setContentText(text)
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        ctx.getSystemService(NotificationManager::class.java).notify(id, n)
    }
}

/**
 * The content this phone last took or sent, by SHA-256, or "" if what it sent last reached nobody.
 * It keeps a clip that two sources bring from being applied twice, tells the Clipboard button
 * what the other devices already have, and stops a slow image from replacing something newer.
 */
class Latest(private val saved: KMutableProperty0<String>, private val now: () -> Long = { System.nanoTime() / 1_000_000 }) {
    /**
     * Whether to apply a clip that arrived. Peers bring each clip once, so from them the same
     * content again means someone copied it again. A hub brings its own copy of the same clip,
     * and two computers linked to one hub each make a peer clip of it, seconds apart.
     */
    fun take(sha: String, hub: Boolean): Boolean = synchronized(LOCK) {
        val twin = sha == lastTaken && now() - takenAt < TWINS_MS
        if (sha == saved.get() && (hub || twin)) return false
        saved.set(sha)
        lastTaken = sha
        takenAt = now()
        true
    }

    /** To call before sending: from here on, what came before is no longer the latest. */
    fun sending(sha: String) = synchronized(LOCK) { saved.set(sha) }

    /** Nobody took it: sending it again must work. Something newer that arrived meanwhile stays. */
    fun notSent(sha: String) = synchronized(LOCK) { if (saved.get() == sha) saved.set("") }

    private companion object {
        val LOCK = Any()
        const val TWINS_MS = 10_000L
        var lastTaken = ""
        var takenAt = 0L
    }
}

/** Applies clips that arrive from other devices to this phone. */
object Incoming {
    private const val AUTO_DOWNLOAD_MOBILE = 25L * 1024 * 1024
    private const val AUTO_DOWNLOAD_MAX = 150L * 1024 * 1024
    private val main = Handler(Looper.getMainLooper())

    /** Files saved this session, so opening one again doesn't download a copy. */
    private val saved = java.util.concurrent.ConcurrentHashMap<String, Uri>()

    /** By content: a clip that is copied again is a new clip with the same file. */
    private fun savedAs(clip: Clip) = clip.sha256.ifEmpty { clip.id }

    /** Where this clip was saved, unless the file has been deleted since. */
    fun saved(ctx: Context, clip: Clip): Uri? = saved[savedAs(clip)]?.takeIf { uri ->
        runCatching { ctx.contentResolver.openFileDescriptor(uri, "r")!!.close() }.isSuccess
    }

    fun isMine(prefs: Prefs, clip: Clip) = clip.platform == PLATFORM && clip.device == prefs.deviceName

    fun apply(ctx: Context, prefs: Prefs, clip: Clip, source: ClipSource) {
        if (isMine(prefs, clip) || clip.sha256.isEmpty()) return
        if (!prefs.latest.take(clip.sha256, prefs.hubPaired)) return
        if (clip.isText) {
            val text = clip.text ?: return
            if (prefs.autoCopy) main.post { setClipboard(ctx, ClipData.newPlainText("TailClip", text)) }
            return
        }
        val unmetered = !ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered
        val cap = if (unmetered || prefs.downloadOnMobile) AUTO_DOWNLOAD_MAX else AUTO_DOWNLOAD_MOBILE
        val name = clip.filename ?: "clip-${clip.id}"
        if (clip.size > cap) {
            Notifications.received(
                ctx, clip.id.hashCode(), ctx.getString(R.string.notif_file_waiting, name, clip.device),
                ctx.getString(R.string.notif_file_waiting_text), Notifications.openApp(ctx),
            )
            return
        }
        val uri = try {
            saveToDownloads(ctx, clip, source)
        } catch (e: Exception) {
            Log.w(TAG, "download failed: ${e.message}")
            return
        }
        val open = PendingIntent.getActivity(
            ctx, clip.id.hashCode(),
            Intent(Intent.ACTION_VIEW).setDataAndType(uri, clip.mime ?: "*/*")
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK),
            PendingIntent.FLAG_IMMUTABLE,
        )
        // An image that took a while must not replace something newer on the clipboard.
        if (clip.isImage && clip.sha256 == prefs.lastSha) {
            prefs.lastReceivedUri = uri.toString()
            main.post { setClipboard(ctx, ClipData.newUri(ctx.contentResolver, name, uri)) }
            Notifications.received(ctx, clip.id.hashCode(), ctx.getString(R.string.notif_image, clip.device), ctx.getString(R.string.notif_image_text), open)
        } else {
            Notifications.received(ctx, clip.id.hashCode(), ctx.getString(R.string.notif_file, name, clip.device), ctx.getString(R.string.notif_file_text), open)
        }
    }

    /** Android refuses clipboard text of about half a million characters and up, by throwing. */
    fun setClipboard(ctx: Context, data: ClipData): Boolean = try {
        ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(data)
        true
    } catch (e: RuntimeException) {
        Log.w(TAG, "the clipboard refused a clip: ${e.message}")
        false
    }

    /** Saves into Download/TailClip. Android renames it ("name (1).pdf") if the name is taken. */
    fun saveToDownloads(ctx: Context, clip: Clip, source: ClipSource): Uri =
        saved(ctx, clip) ?: source.read(clip).use { save(ctx, clip, it) }

    private fun save(ctx: Context, clip: Clip, data: InputStream): Uri {
        val cr = ctx.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, clip.filename?.let(PeerNode::safeFileName) ?: "clip-${clip.id}")
            put(MediaStore.Downloads.MIME_TYPE, clip.mime ?: "application/octet-stream")
            put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/TailClip")
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val uri = cr.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: error("couldn't create the file")
        try {
            cr.openOutputStream(uri)!!.use { data.copyTo(it) }
        } catch (e: Exception) {
            cr.delete(uri, null, null)
            throw e
        }
        cr.update(uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
        saved[savedAs(clip)] = uri
        return uri
    }
}

/**
 * Keeps one connection to the hub's event stream open, so clips from other devices
 * arrive while the app is closed. Runs as a foreground service with a quiet notification.
 */
class SyncService : Service() {
    @Volatile private var running = false
    @Volatile private var sleeping = false
    private var worker: Thread? = null
    @Volatile private var settler: Settler? = null
    private var settling: Thread? = null
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var conn: HttpURLConnection? = null
    private var netCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile private var shownStatus = ""

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Before anything else: Android ends an app that was started this way and doesn't show itself.
        try {
            startForeground(
                Notifications.STATUS_ID, statusNotification(SyncState.status.value),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
            )
        } catch (e: IllegalStateException) {
            // Android won't have it from the background right now. The regular check tries again.
            Log.w(TAG, "can't run in the background: ${e.message}")
            stopSelf()
            Notifications.stopped(this)
            return START_NOT_STICKY
        }
        val prefs = Prefs(this)
        if (!prefs.paired) {
            stopSelf()
            return START_NOT_STICKY
        }
        if (intent?.action == ACTION_RECONNECT) conn?.disconnect()
        if (!running) {
            running = true
            alive = true
            Keeper.schedule(this)
            worker = thread(name = "tailclip-events") { loop() }
            watchNetwork()
            P2P.onChange = { updateNotification() }
            thread(name = "tailclip-p2p-start") { P2P.start(this) }
            registerReceiver(screenOn, android.content.IntentFilter(Intent.ACTION_SCREEN_ON))
            if (prefs.needsTailscale) settle(prefs)
        }
        return START_STICKY
    }

    /** From the main thread. */
    private fun settle(prefs: Prefs) {
        settling?.interrupt()
        val s = newSettler(prefs)
        settler = s
        settling = thread(name = "tailclip-settle") { s.run() }
    }

    private fun newSettler(prefs: Prefs) = Settler(
        tailscaleUp = { P2P.tailscaleIp() != null },
        mayConnect = { prefs.startTailscale && !prefs.tailscaleSwitchedOff && Tailscale.installed(this) && !Tailscale.otherVpnOn(this) },
        connected = { SyncState.status.value.conn == Conn.Connected },
        connect = { Tailscale.connect(this) },
        lookForDevices = {
            if (sleeping) worker?.interrupt()
            P2P.catchUp("still looking", always = true)
        },
        closedSince = { Tailscale.wasClosed(this, it) },
        switchedOff = { prefs.tailscaleSwitchedOff = it },
    )

    private val screenOn = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            // Android may have held back pushes while the phone dozed; ask peers for news.
            thread { P2P.catchUp("screen on") }
        }
    }

    override fun onDestroy() {
        runCatching { unregisterReceiver(screenOn) }
        P2P.stop()
        P2P.onChange = null
        running = false
        alive = false
        main.removeCallbacks(networkChanged)
        main.removeCallbacks(stillOff)
        settling?.interrupt()
        conn?.disconnect()
        worker?.interrupt()
        netCallback?.let { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(it) }
        SyncState.status.update { it.copy(conn = Conn.Idle) }
        super.onDestroy()
    }

    /** Retry straight away when a network (or Tailscale) comes up instead of waiting out the backoff. */
    private fun watchNetwork() {
        val cm = getSystemService(ConnectivityManager::class.java)
        // Android starts by announcing the network there already is. The start has just asked everyone.
        val known = cm.activeNetwork
        val cb = object : ConnectivityManager.NetworkCallback() {
            private var first = true

            override fun onAvailable(network: Network) {
                val news = !first || network != known
                first = false
                if (!news) return
                if (sleeping) worker?.interrupt()
                look()
            }

            // Nothing took its place: the devices that were connected no longer are.
            override fun onLost(network: Network) = look()

            /** Networks come and go in quick succession. Once, when that has settled. */
            private fun look() {
                main.removeCallbacks(networkChanged)
                main.postDelayed(networkChanged, 1_500)
            }
        }
        cm.registerDefaultNetworkCallback(cb)
        netCallback = cb
    }

    private val networkChanged = Runnable {
        thread {
            when (settler?.networkChanged()) {
                Settler.Loss.Closed -> {
                    Log.i(TAG, "Tailscale was closed")
                    main.post { if (running) settle(Prefs(this)) }
                }
                Settler.Loss.MaybeSwitchedOff -> main.post {
                    main.removeCallbacks(stillOff)
                    if (running) main.postDelayed(stillOff, Settler.SURE_MS)
                }
                else -> Unit
            }
            P2P.catchUp("network", always = true)
        }
    }

    private val stillOff = Runnable { thread { settler?.stillOff() } }

    private fun loop() {
        var backoff = 1_000L
        while (running) {
            val prefs = Prefs(this)
            // In a peer group without a hub, the peer node does all the work.
            val hub = prefs.hub() ?: break
            if (SyncState.status.value.conn != Conn.Unauthorized) setConn(Conn.Connecting)
            try {
                val path = "/api/events?device=" + URLEncoder.encode(prefs.deviceName, "UTF-8") +
                    "&platform=$PLATFORM&version=${BuildConfig.VERSION_NAME}"
                // The hub sends a keepalive every 20 s, so a silent minute means the link is gone.
                val c = hub.open(path, readTimeoutMs = 65_000)
                conn = c
                when (val code = c.responseCode) {
                    200 -> Unit
                    401 -> { setConn(Conn.Unauthorized); c.disconnect(); backoff = 60_000; throw HubError(401, "unauthorized") }
                    else -> throw HubError(code, "hub answered $code")
                }
                c.inputStream.bufferedReader().use { reader ->
                    var event = ""
                    val data = StringBuilder()
                    while (running) {
                        val line = reader.readLine() ?: break
                        when {
                            line.isEmpty() -> {
                                if (data.isNotEmpty()) dispatch(prefs, hub, event, data.toString())
                                event = ""; data.setLength(0)
                                backoff = 1_000L
                            }
                            line.startsWith(":") -> Unit
                            line.startsWith("event:") -> event = line.substring(6).trim()
                            line.startsWith("data:") -> data.append(line.substring(5).trim())
                        }
                    }
                }
            } catch (e: Exception) {
                if (!running) break
                Log.i(TAG, "event stream: ${e.javaClass.simpleName}")
            } finally {
                conn?.disconnect()
                conn = null
            }
            if (!running) break
            if (SyncState.status.value.conn != Conn.Unauthorized) setConn(Conn.Offline)
            try {
                sleeping = true
                Thread.sleep(backoff)
            } catch (_: InterruptedException) {
                backoff = 1_000L
            } finally {
                sleeping = false
            }
            backoff = (backoff * 2).coerceAtMost(30_000L)
        }
    }

    private fun dispatch(prefs: Prefs, hub: Hub, event: String, data: String) {
        try {
            when (event) {
                "hello" -> {
                    val o = JSONObject(data)
                    SyncState.status.update {
                        it.copy(conn = Conn.Connected, peers = parsePeers(o.optJSONArray("peers")), hubVersion = o.optStringOrNull("version"))
                    }
                    updateNotification()
                    // Catch up on what arrived while this phone was offline.
                    // The hub repeats its latest on every connection, also after this phone has gone on to something else.
                    o.optJSONObject("latest")?.let(Clip::from)?.takeIf { it.id != prefs.hubLatest }?.let {
                        prefs.hubLatest = it.id
                        Incoming.apply(this, prefs, it, hub)
                    }
                    refreshHistory(hub)
                }
                "clip" -> {
                    val clip = Clip.from(JSONObject(data))
                    prefs.hubLatest = clip.id
                    SyncState.status.update { s -> s.copy(items = (listOf(clip) + s.items.filter { it.id != clip.id }).take(50)) }
                    Incoming.apply(this, prefs, clip, hub)
                }
                "peers" -> {
                    SyncState.status.update { it.copy(peers = parsePeers(org.json.JSONArray(data))) }
                    updateNotification()
                }
                "delete" -> {
                    val id = JSONObject(data).optString("id")
                    SyncState.status.update { s -> s.copy(items = s.items.filter { it.id != id }) }
                }
                "clear" -> SyncState.status.update { it.copy(items = emptyList()) }
            }
        } catch (e: Exception) {
            Log.w(TAG, "couldn't handle $event: ${e.message}")
        }
    }

    private fun refreshHistory(hub: Hub) {
        try {
            val items = hub.history()
            SyncState.status.update { it.copy(items = items) }
        } catch (_: Exception) {
        }
    }

    private fun setConn(c: Conn) {
        if (SyncState.status.value.conn == c) return
        SyncState.status.update { it.copy(conn = c) }
        updateNotification()
    }

    /** From any thread. One at a time, so that the newest status is the one that stays up. */
    @Synchronized
    private fun updateNotification() {
        if (!running) return
        // Every clip and hello leads here, and the text is nearly always the same.
        val status = SyncState.status.value
        if (statusText(status) == shownStatus) return
        getSystemService(NotificationManager::class.java).notify(Notifications.STATUS_ID, statusNotification(status))
    }

    private fun statusText(s: SyncStatus): String {
        val others = s.peers.count { !(it.platform == PLATFORM && it.device == Prefs(this).deviceName) }
        return when (s.conn) {
            Conn.Connected -> if (others == 0) getString(R.string.status_connected_alone)
                else resources.getQuantityString(R.plurals.status_connected, others, others)
            Conn.Unauthorized -> getString(R.string.status_unauthorized)
            Conn.Offline -> getString(if (Prefs(this).needsTailscale && P2P.tailscaleIp() == null) R.string.status_tailscale_off else R.string.status_offline)
            else -> getString(R.string.status_connecting)
        }
    }

    private fun statusNotification(s: SyncStatus): Notification {
        val text = statusText(s)
        shownStatus = text
        return NotificationCompat.Builder(this, Notifications.STATUS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(text)
            .setContentIntent(Notifications.openApp(this))
            .setOngoing(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_MIN)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .build()
    }

    companion object {
        const val ACTION_RECONNECT = "io.github.brunoalumn.tailclip.RECONNECT"

        fun start(ctx: Context, reconnect: Boolean = false) {
            val i = Intent(ctx, SyncService::class.java)
            if (reconnect) i.action = ACTION_RECONNECT
            ContextCompat.startForegroundService(ctx, i)
        }

        /** Whether the service runs in this process. */
        @Volatile var alive = false
            private set

        /** The same with nobody looking: Android may refuse it, and then the regular check tries again. */
        fun tryStart(ctx: Context) {
            runCatching { start(ctx) }.onFailure {
                Log.w(TAG, "couldn't start syncing: ${it.message}")
                Notifications.stopped(ctx)
            }
        }

        fun stop(ctx: Context) {
            ctx.stopService(Intent(ctx, SyncService::class.java))
        }
    }
}
