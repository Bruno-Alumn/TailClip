package io.github.brunoalumn.tailclip

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.DownloadManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Environment
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.system.ErrnoException
import android.system.OsConstants
import android.provider.MediaStore
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONObject
import java.io.File
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URLEncoder
import kotlin.concurrent.thread
import kotlin.reflect.KMutableProperty0

private const val TAG = "TailClip"

/** `NoneOnline`: every device was asked, and none answered. `Alone`: there are no others. */
enum class Conn { Idle, Connecting, Connected, NoneOnline, Alone, Offline, Unauthorized }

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
    private const val UPDATE_ID = 2
    private const val SHARED_ID = 4
    const val SENDING_ID = 3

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

    fun statusShown(ctx: Context) =
        ctx.getSystemService(NotificationManager::class.java).activeNotifications.any { it.id == STATUS_ID }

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

    /** While something that was shared is on its way out. Android shows it only if that takes a while. */
    fun sending(ctx: Context, what: String): android.app.Notification = NotificationCompat.Builder(ctx, STATUS)
        .setSmallIcon(R.drawable.ic_notification)
        .setContentTitle(ctx.getString(R.string.sending))
        .setContentText(what)
        .setContentIntent(openApp(ctx))
        .setProgress(0, 0, true)
        .setOngoing(true)
        .setSilent(true)
        .build()

    /** Android wants to ask before it installs an update, and may only do so with the app in front. */
    fun updateReady(ctx: Context, version: String) =
        received(ctx, UPDATE_ID, ctx.getString(R.string.notif_update, version), ctx.getString(R.string.notif_update_text), openApp(ctx))

    /** Why something that was shared didn't go out as it should. By now the person does something else. */
    fun notSent(ctx: Context, why: String) = received(ctx, SHARED_ID, ctx.getString(R.string.notif_shared), why, openApp(ctx))

    fun received(ctx: Context, id: Int, title: String, text: String, open: PendingIntent) {
        if (!canPost(ctx)) return
        val n = NotificationCompat.Builder(ctx, RECEIVED)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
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
class Latest(private val saved: KMutableProperty0<String>, private val given: KMutableProperty0<String>, private val now: () -> Long = { System.nanoTime() / 1_000_000 }) {
    /**
     * Whether to apply a clip that arrived. Peers bring each clip once, so from them the same
     * content again means someone copied it again. A hub brings its own copy of the same clip,
     * and two computers linked to one hub each make a peer clip of it, seconds apart. Of two clips
     * that arrive together, each on a thread of its own, the older one can get here last: not
     * unless it `isNewest`.
     */
    fun take(sha: String, hub: Boolean, isNewest: () -> Boolean = { true }): Boolean = synchronized(LOCK) {
        if (!isNewest()) return false
        val twin = sha == lastTaken && now() - takenAt < TWINS_MS
        if (sha == saved.get() && (hub || twin)) return false
        saved.set(sha)
        lastTaken = sha
        takenAt = now()
        true
    }

    /** To call before [take]: whether this one was given to this phone alone. */
    fun comes(sha: String, given: Boolean) = synchronized(LOCK) { this.given.set(if (given) sha else "") }

    /** The file that is on its way is the latest again. */
    fun arrivesAgain(sha: String) = synchronized(LOCK) { saved.set(sha) }

    /** Whether the others don't have the latest: this phone was given it. */
    val onlyHere: Boolean get() = synchronized(LOCK) { given.get().isNotEmpty() && given.get() == saved.get() }

    /** To call before sending: from here on, what came before is no longer the latest. */
    fun sending(sha: String) = synchronized(LOCK) { saved.set(sha); given.set("") }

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
    private const val ALONG_MOBILE = 300_000L
    private val main = Handler(Looper.getMainLooper())

    /** Files saved this session, so opening one again doesn't download a copy. */
    private val saved = java.util.concurrent.ConcurrentHashMap<String, List<Uri>>()

    /** By content: a clip that is copied again is a new clip with the same file. */
    private fun savedAs(clip: Clip) = clip.sha256.ifEmpty { clip.id }

    /** Where this clip's files were saved, unless one has been deleted since. */
    fun saved(ctx: Context, clip: Clip): List<Uri>? = saved[savedAs(clip)]?.takeIf { uris ->
        uris.all { runCatching { ctx.contentResolver.openFileDescriptor(it, "r")!!.close() }.isSuccess }
    }

    /** Opens what was saved: the file, or the phone's list of downloads if there are several. */
    fun viewer(ctx: Context, clip: Clip, uris: List<Uri>): Intent {
        val one = uris.singleOrNull() ?: return Intent(DownloadManager.ACTION_VIEW_DOWNLOADS)
        val mime = if (clip.items > 0) ctx.contentResolver.getType(one) else clip.mime
        return Intent(Intent.ACTION_VIEW).setDataAndType(one, mime ?: "*/*").addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }

    fun clipData(ctx: Context, label: String, uris: List<Uri>): ClipData =
        ClipData.newUri(ctx.contentResolver, label, uris[0]).apply { uris.drop(1).forEach { addItem(ctx.contentResolver, ClipData.Item(it)) } }

    fun isMine(prefs: Prefs, clip: Clip) = clip.platform == PLATFORM && clip.device == prefs.deviceName

    /**
     * False if the clip's file couldn't be fetched. `again` is for one that was cut off the last
     * time: it counts as taken already. `isNewest` tells whether nothing newer has come or was
     * sent since.
     */
    fun apply(ctx: Context, prefs: Prefs, clip: Clip, source: ClipSource, again: Boolean = false, isNewest: () -> Boolean = { true }): Boolean {
        if (isMine(prefs, clip) || clip.sha256.isEmpty()) return true
        if (!(again && clip.sha256 == prefs.lastSha) && !prefs.latest.take(clip.sha256, prefs.hubPaired, isNewest)) return true
        if (clip.isText) {
            val text = clip.text ?: return true
            if (prefs.autoCopy) onMain(isNewest) {
                if (!setText(ctx, text, clip.html)) Notifications.received(
                    ctx, clip.id.hashCode(), ctx.getString(R.string.notif_text, clip.device), ctx.getString(R.string.notif_text_too_long), Notifications.openApp(ctx),
                )
            }
            return true
        }
        val name = clip.title
        if (clip.size > largest(ctx, prefs)) {
            Notifications.received(
                ctx, clip.id.hashCode(), ctx.getString(R.string.notif_file_waiting, name, clip.device),
                ctx.getString(R.string.notif_file_waiting_text), Notifications.openApp(ctx),
            )
            return true
        }
        val uris = try {
            saveToDownloads(ctx, clip, source)
        } catch (e: Exception) {
            Log.w(TAG, "download failed: ${e.message}")
            if (isFull(e)) Notifications.received(
                ctx, clip.id.hashCode(), ctx.getString(R.string.notif_file, name, clip.device), ctx.getString(R.string.err_no_room), Notifications.openApp(ctx),
            )
            return false
        }
        // An image that took a while must not replace something newer on the clipboard.
        if (clip.isImage && clip.sha256 == prefs.lastSha) {
            prefs.lastReceivedUri = uris[0].toString()
            onMain(isNewest) { setClipboard(ctx, clipData(ctx, name, uris)) }
            Notifications.received(ctx, clip.id.hashCode(), ctx.getString(R.string.notif_image, clip.device), ctx.getString(R.string.notif_image_text), opening(ctx, clip, uris))
        } else notifySaved(ctx, clip, uris)
        return true
    }

    /** Writes to the clipboard once the main thread gets to it, unless something newer is there or on its way by then. */
    internal fun onMain(isNewest: () -> Boolean, post: (Runnable) -> Unit = { main.post(it) }, write: () -> Unit) =
        post(Runnable { if (isNewest()) write() })

    private fun opening(ctx: Context, clip: Clip, uris: List<Uri>) = PendingIntent.getActivity(
        ctx, clip.id.hashCode(), viewer(ctx, clip, uris).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), PendingIntent.FLAG_IMMUTABLE,
    )

    /** Says that a file is in Downloads. A tap opens it. */
    fun notifySaved(ctx: Context, clip: Clip, uris: List<Uri>) =
        Notifications.received(ctx, clip.id.hashCode(), ctx.getString(R.string.notif_file, clip.title, clip.device), ctx.getString(R.string.notif_file_text), opening(ctx, clip, uris))

    /** The size of the largest file to fetch without asking, on the network the phone is on. */
    fun largest(ctx: Context, prefs: Prefs): Long {
        val metered = ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered
        return if (metered && !prefs.downloadOnMobile) AUTO_DOWNLOAD_MOBILE else PeerNode.MAX_UNASKED
    }

    /** The same for one that comes along with its clip, before the phone could say no. No setting keeps files that small from being fetched. */
    fun along(ctx: Context): Long =
        if (ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered) ALONG_MOBILE else PeerNode.MAX_ALONG

    /**
     * Puts text on the clipboard, with its formatting if Android takes that much. It says that it
     * is plain text too: some apps don't look at anything else.
     */
    fun setText(ctx: Context, text: String, html: String?): Boolean {
        val kinds = arrayOf(ClipDescription.MIMETYPE_TEXT_PLAIN, ClipDescription.MIMETYPE_TEXT_HTML)
        return !html.isNullOrEmpty() && setClipboard(ctx, ClipData("TailClip", kinds, ClipData.Item(text, html))) ||
            setClipboard(ctx, ClipData.newPlainText("TailClip", text))
    }

    /** Android refuses clipboard text of about half a million characters and up, by throwing. */
    fun setClipboard(ctx: Context, data: ClipData): Boolean = try {
        ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(data)
        true
    } catch (e: RuntimeException) {
        Log.w(TAG, "the clipboard refused a clip: ${e.message}")
        false
    }

    /**
     * Saves into Download/TailClip, and unpacks what was copied together. Android renames a file
     * ("name (1).pdf") if the name is taken. Never returns an empty list.
     */
    fun saveToDownloads(ctx: Context, clip: Clip, source: ClipSource): List<Uri> {
        saved(ctx, clip)?.let { return it }
        fun whole(from: InputStream) = listOf(from.use { save(ctx, clip.filename ?: "clip-${clip.id}", clip.mime ?: "application/octet-stream", "", it) })
        // Waiting for the file can take a day. An update may start by itself then, but not later.
        val uris = if (clip.items == 0 && clip.mime != "application/zip") {
            val from = source.read(clip)
            Busy.during { whole(from) }
        } else {
            withZip(clip, source, ctx.cacheDir) { zip ->
                // A hub doesn't say so when a file is several, packed by another of the apps.
                (if (clip.items > 0 || FileBundle.isOurs(zip)) unpack(ctx, zip) else null) ?: whole(zip.inputStream())
            }
        }
        saved[savedAs(clip)] = uris
        return uris
    }

    /**
     * Runs `use` on the bundle file: straight on the source's own verified file when it has one,
     * or on a temporary copy of its stream otherwise.
     */
    internal fun <T> withZip(clip: Clip, source: ClipSource, cacheDir: File, use: (File) -> T): T {
        val local = source.file(clip)?.takeIf { it.isFile }
        if (local != null) return Busy.during { use(local) }
        val from = source.read(clip)
        return Busy.during {
            val zip = File.createTempFile(TEMPORARY, ".zip", cacheDir)
            try {
                from.use { zip.outputStream().use(it::copyTo) }
                use(zip)
            } finally {
                zip.delete()
            }
        }
    }

    private const val TEMPORARY = "bundle"

    /** Removes what was left behind when Android ended the app in the middle of unpacking. */
    fun tidy(ctx: Context) {
        val old = System.currentTimeMillis() - 3_600_000
        ctx.cacheDir.listFiles { f -> f.name.startsWith(TEMPORARY) && f.name.endsWith(".zip") && f.lastModified() < old }?.forEach { it.delete() }
    }

    /** One after the other: a folder's name is free until its first file is saved. */
    private val unpacking = Any()

    /** Null if it isn't a bundle after all, or is one with nothing but empty folders. Then it's saved as the ZIP it is. */
    private fun unpack(ctx: Context, zip: File): List<Uri>? = synchronized(unpacking) {
        FileBundle.of(zip)?.use { bundle ->
            if (bundle.files.isEmpty()) return@use null
            // A folder keeps its name, or gets a new one if there is one of that name: its files
            // must not end up between others.
            val taken = mutableSetOf<String>()
            val folders = mutableMapOf<String, String>()
            for (top in bundle.files.mapNotNull { it.folder.substringBefore('/').ifEmpty { null } }.distinct()) {
                val free = freeFolder(ctx, top, taken) ?: return@use null
                taken += free.lowercase()
                folders[top] = free
            }
            val done = mutableListOf<Uri>()
            try {
                for (f in bundle.files) {
                    val top = f.folder.substringBefore('/')
                    val folder = if (top.isEmpty()) "" else "/" + folders[top] + f.folder.removePrefix(top)
                    val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(f.name.substringAfterLast('.', "").lowercase()) ?: "application/octet-stream"
                    done += bundle.open(f).use { save(ctx, f.name, mime, folder, it) }
                }
            } catch (e: Exception) {
                done.forEach { runCatching { ctx.contentResolver.delete(it, null, null) } }
                throw e
            }
            done
        }
    }

    /** "Photos", or "Photos (2)" if this app saved a folder of that name before. */
    private fun freeFolder(ctx: Context, name: String, taken: Set<String>): String? = (1..999).map { if (it == 1) name else "$name ($it)" }.firstOrNull { n ->
        n.lowercase() !in taken && (ctx.contentResolver.query(
            MediaStore.Downloads.EXTERNAL_CONTENT_URI, arrayOf(MediaStore.Downloads._ID),
            // Compared as a range: a name can hold the signs that LIKE takes for something else.
            "${MediaStore.Downloads.RELATIVE_PATH} >= ? AND ${MediaStore.Downloads.RELATIVE_PATH} < ?",
            arrayOf("${Environment.DIRECTORY_DOWNLOADS}/TailClip/$n/", "${Environment.DIRECTORY_DOWNLOADS}/TailClip/${n}0"), null,
        )?.use { it.count == 0 } ?: true)
    }

    /** "a.pdf" as "a 20261225-081500123.pdf". */
    fun withTime(name: String, at: Long): String {
        val time = java.time.format.DateTimeFormatter.ofPattern("yyyyMMdd-HHmmssSSS").withZone(java.time.ZoneId.systemDefault()).format(java.time.Instant.ofEpochMilli(at))
        val dot = name.lastIndexOf('.').takeIf { it > 0 } ?: name.length
        val end = " $time${name.drop(dot)}"
        var stem = name.take(dot)
        // Cut off here: from a name that is too long, the time would go first.
        while (stem.isNotEmpty() && (stem + end).toByteArray().size > PeerNode.MAX_NAME) stem = stem.dropLast(if (stem.last().isLowSurrogate()) 2 else 1)
        return stem + end
    }

    /** Whether something couldn't be written because the phone's storage is full. */
    fun isFull(e: Throwable) = generateSequence(e) { it.cause }.take(9).any { it is ErrnoException && it.errno == OsConstants.ENOSPC }

    /** `folder` is "" or a path that starts with "/", inside Download/TailClip. */
    private fun save(ctx: Context, name: String, mime: String, folder: String, data: InputStream): Uri {
        val cr = ctx.contentResolver
        fun values(name: String) = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, PeerNode.safeFileName(name))
            put(MediaStore.Downloads.MIME_TYPE, mime)
            put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/TailClip" + folder)
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        fun create(name: String) = cr.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values(name)) ?: error("couldn't create the file")
        // Android finds another name for a file 31 times, and then gives up.
        val uri = try { create(name) } catch (e: RuntimeException) {
            Log.w(TAG, "no name left for a file: ${e.message}")
            create(withTime(name, System.currentTimeMillis()))
        }
        try {
            cr.openOutputStream(uri)!!.use { data.copyTo(it) }
        } catch (e: Exception) {
            cr.delete(uri, null, null)
            throw e
        }
        cr.update(uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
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
            look = ::againIfDue
            Keeper.schedule(this)
            worker = thread(name = "tailclip-events") { loop() }
            watchNetwork()
            P2P.onChange = { updateNotification() }
            thread(name = "tailclip-p2p-start") { P2P.start(this) }
            if (!getSystemService(PowerManager::class.java).isInteractive) darkSince = SystemClock.elapsedRealtime()
            registerReceiver(screen, IntentFilter(Intent.ACTION_SCREEN_ON).apply { addAction(Intent.ACTION_SCREEN_OFF) })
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
        nobodyThere = { nobodyThere },
        mayRevive = {
            val now = SystemClock.elapsedRealtime()
            (revivedAt?.let { now - it < Settler.AGAIN_MS } != true).also { if (it) revivedAt = now }
        },
    )

    /** When the screen went off, or null while it's on. */
    @Volatile private var darkSince: Long? = null
    /**
     * Whether the screen had been off for a while when a network came or went. A phone that sleeps
     * only looks into it later, and that may be when someone turns the screen on.
     */
    @Volatile private var lostInTheDark = false
    /** The same for the change that is being looked into, also once someone is back. */
    @Volatile private var nobodyThere = false
    private fun isDark(now: Long) = darkSince?.let { now - it >= Settler.DARK_MS } == true
    /** When Tailscale was last turned on again because it went off with nobody there. */
    @Volatile private var revivedAt: Long? = null
    /** When to turn it on once more. Android's timers stand still while a phone sleeps. */
    @Volatile private var againAt: Long? = null

    private fun againIfDue() {
        val due = againAt?.let { SystemClock.elapsedRealtime() >= it } == true
        if (due) main.post(tryAgain)
    }

    private val screen = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_SCREEN_OFF) { darkSince = SystemClock.elapsedRealtime(); return }
            darkSince = null
            againIfDue()
            // Android may have held back pushes while the phone dozed; ask peers for news.
            thread { P2P.catchUp("screen on", onlyScreen = true) }
        }
    }

    override fun onDestroy() {
        runCatching { unregisterReceiver(screen) }
        P2P.stop()
        P2P.onChange = null
        running = false
        alive = false
        look = null
        main.removeCallbacks(networkChanged)
        main.removeCallbacks(stillOff)
        main.removeCallbacks(tryAgain)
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
            private var free: Boolean? = null

            // Under Tailscale, going from mobile data to Wi-Fi is no new network, only this.
            override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                val now = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                if (now && free == false) thread { P2P.unmetered() }
                free = now
            }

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
                if (isDark(SystemClock.elapsedRealtime())) lostInTheDark = true
                main.removeCallbacks(networkChanged)
                main.postDelayed(networkChanged, 1_500)
            }
        }
        cm.registerDefaultNetworkCallback(cb)
        netCallback = cb
    }

    private val networkChanged = Runnable {
        thread {
            nobodyThere = lostInTheDark
            lostInTheDark = false
            when (settler?.networkChanged()) {
                Settler.Loss.Closed -> startOver()
                Settler.Loss.MaybeSwitchedOff -> main.post {
                    main.removeCallbacks(stillOff)
                    if (running) main.postDelayed(stillOff, Settler.SURE_MS)
                }
                else -> Unit
            }
            updateNotification()
            P2P.catchUp("network", always = true)
        }
    }

    private val stillOff = Runnable {
        thread {
            when (settler?.stillOff()) {
                Settler.Loss.Closed -> startOver()
                Settler.Loss.SwitchedOffByNobody -> {
                    val now = SystemClock.elapsedRealtime()
                    val at = (revivedAt ?: 0) + Settler.AGAIN_MS
                    againAt = at
                    main.post { if (running) main.postDelayed(tryAgain, (at - now).coerceAtLeast(0)) }
                }
                else -> Unit
            }
        }
    }

    /** Tailscale went off twice within an hour, with nobody there. */
    private val tryAgain = Runnable { onceMore() }

    private fun onceMore() {
        main.removeCallbacks(tryAgain)
        if (againAt == null) return
        againAt = null
        // Someone may have turned it on in the meantime.
        if (P2P.tailscaleIp() != null) return
        revivedAt = SystemClock.elapsedRealtime()
        startOver()
    }

    private fun startOver() {
        Log.i(TAG, "Tailscale was closed")
        main.post { if (running) settle(Prefs(this)) }
    }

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
            // Also between two tries: the button that turns it on must not come and go.
            else -> getString(when {
                Prefs(this).needsTailscale && P2P.tailscaleIp() == null -> R.string.status_tailscale_off
                s.conn == Conn.Offline -> R.string.status_offline
                s.conn == Conn.NoneOnline -> R.string.none_online
                s.conn == Conn.Alone -> R.string.no_others
                else -> R.string.status_connecting
            })
        }
    }

    private val sendClipboard by lazy {
        PendingIntent.getActivity(this, 1, Intent(this, SendClipboardActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK), PendingIntent.FLAG_IMMUTABLE)
    }

    private fun statusNotification(s: SyncStatus): Notification {
        val text = statusText(s)
        shownStatus = text
        return NotificationCompat.Builder(this, Notifications.STATUS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(text)
            .setContentIntent(Notifications.openApp(this))
            .apply { if (text == getString(R.string.status_tailscale_off) && Tailscale.installed(this@SyncService)) addAction(0, getString(R.string.ts_notif_turn_on), Tailscale.connectButton(this@SyncService)) }
            .addAction(0, getString(R.string.tile_label), sendClipboard)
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

        /** For the regular check, which also runs while the phone sleeps: does what is due by now. */
        @Volatile var look: (() -> Unit)? = null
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
