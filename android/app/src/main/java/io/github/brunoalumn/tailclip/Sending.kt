package io.github.brunoalumn.tailclip

import android.app.Activity
import android.app.Service
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.provider.OpenableColumns
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import android.app.PendingIntent
import android.util.Log
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.core.content.pm.ShortcutInfoCompat
import androidx.core.content.pm.ShortcutManagerCompat
import androidx.core.graphics.drawable.IconCompat
import java.io.FilterInputStream
import java.io.InputStream
import java.util.concurrent.Executors
import kotlin.concurrent.thread

private const val TAG = "TailClip"

/** What to send of a copy or a share that carries more than one thing. */
enum class Pick {
    Files, Text, Picture, Nothing;

    companion object {
        /**
         * Copied spreadsheet cells and slides carry a picture of themselves next to their text,
         * and the text is what someone wants to paste. The other way round, browsers add the
         * address to a copied picture. In a share, the text is the picture's caption.
         */
        fun of(files: Boolean, picture: Boolean, text: String?, shared: Boolean = false): Pick = when {
            files -> Files
            picture -> if (!shared && saysSomething(text)) Text else Picture
            text.isNullOrBlank() -> Nothing
            else -> Text
        }

        private val ADDRESS = Regex("""(?i)([a-z][a-z0-9+.-]*://|www\.|data:|blob:)\S+""")
        /** One line that starts like a path. With spaces in it, it has to end like a file name too. */
        private val PATH = Regex("""(~?/|[A-Za-z]:[\\/]|\\\\)(\S*|[^\r\n]*\.\w{1,5})""")

        /** More than blanks, one web address or one file path. */
        fun saysSomething(text: String?): Boolean {
            val t = text?.trim().orEmpty()
            return t.isNotEmpty() && !ADDRESS.matches(t) && !PATH.matches(t)
        }
    }
}

/** Sends text and files from this phone to its group and hub. Blocking; call off the main thread. */
object Outgoing {
    /** `later`: nobody answered, but it goes to each device once that is back. */
    class Result(val sent: Int, val error: String?, val later: Boolean = false)

    /** The peer node, started if Android had stopped the app since the last clip. */
    private fun node(ctx: Context): PeerNode? {
        P2P.node?.let { return it }
        if (Prefs(ctx).p2pKey == null) return null
        // Android can refuse this when the app isn't in front; the clip still goes out.
        runCatching { SyncService.start(ctx) }
        return P2P.start(ctx)
    }

    /** One of the group's devices, by the ID its share target has. */
    fun device(ctx: Context, id: String): PeerNode.PeerInfo? = node(ctx)?.peers?.value?.get(id)?.info

    private fun nobody(ctx: Context, to: PeerNode.PeerInfo?) =
        if (to == null) ctx.getString(R.string.err_no_peers) else ctx.getString(R.string.err_away, to.name)

    /** To the group and the hub, or `to` one device only. */
    fun sendText(ctx: Context, text: String, html: String? = null, to: PeerNode.PeerInfo? = null): Result = Busy.during {
        // What only one device gets is not what the others have.
        val latest = Prefs(ctx).latest.takeIf { to == null }
        val hub = Prefs(ctx).hub().takeIf { to == null }
        val node = node(ctx)
        if (text.length > PeerNode.MAX_TEXT) return Result(0, ctx.getString(R.string.err_text_too_long))
        if (hub == null && node == null) return Result(0, ctx.getString(R.string.err_not_paired))
        val sha = sha256(text)
        latest?.sending(sha)
        var later = false
        val error = if (hub == null) try {
            if (node!!.sendText(text, html, to)) null else nobody(ctx, to).also { later = to == null }
        } catch (_: PeerNode.TooLarge) {
            ctx.getString(R.string.err_text_too_long)
        } catch (e: PeerNode.TooOld) {
            errorText(ctx, e)
        } else {
            node?.let { n -> thread { runCatching { n.sendText(text, html) } } }
            try { hub.sendText(text); null } catch (e: Exception) { errorText(ctx, e) }
        }
        if (error != null) latest?.notSent(sha)
        return Result(if (error == null) 1 else 0, error, later)
    }

    /**
     * To the group and the hub, or `to` one device only. `again` is the clip in the list that it is, by
     * SHA-256: that goes to the group, or to nobody if it was taken off the list meanwhile.
     */
    fun sendUris(ctx: Context, uris: List<Uri>, to: PeerNode.PeerInfo? = null, again: String? = null, progress: (Int) -> Unit = {}): Result = Busy.during {
        val latest = Prefs(ctx).latest.takeIf { to == null }
        val hub = Prefs(ctx).hub().takeIf { to == null && again == null }
        val node = node(ctx)
        if (hub == null && node == null) return Result(0, ctx.getString(R.string.err_not_paired))
        if (node != null && uris.size > 1) sendTogether(ctx, node, hub, uris, to, again)?.let { return it }
        var sent = 0
        var unreadable = 0
        for ((i, uri) in uris.withIndex()) {
            progress(i)
            // Not known until the whole file has been read.
            var sha = ""
            val sending = { s: String -> sha = s; latest?.sending(s); Unit }
            val error = try {
                val (name, size) = nameAndSize(ctx, uri)
                val mime = ctx.contentResolver.getType(uri)
                    ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase())
                    ?: "application/octet-stream"
                val reached = node != null && open(ctx, uri).use { node.sendFile(it, name, mime, to, again, sending) }.second
                if (hub != null) {
                    val clip = open(ctx, uri).use { hub.sendFile(it, name, mime, size) }
                    if (node == null) sending(clip.sha256)
                    null
                } else if (reached) null else nobody(ctx, to)
            } catch (_: FileBundle.Unreadable) {
                // It must not keep back the others.
                unreadable++
                continue
            } catch (e: Exception) {
                errorText(ctx, e)
            }
            if (error != null) { latest?.notSent(sha); return Result(sent, error) }
            sent++
        }
        return Result(sent, leftOut(ctx, sent, unreadable))
    }

    /** The bytes of something another app shared. That app decides what goes wrong, and how. */
    private fun open(ctx: Context, uri: Uri): InputStream {
        val from = FileBundle.reading { ctx.contentResolver.openInputStream(uri) } ?: throw FileBundle.Unreadable()
        return object : FilterInputStream(from) {
            override fun read(b: ByteArray, off: Int, len: Int) = FileBundle.reading { super.read(b, off, len) } ?: throw FileBundle.Unreadable()
        }
    }

    /** Files that are read once they are needed. */
    fun sources(ctx: Context, uris: List<Uri>) = uris.map { uri -> FileBundle.Source(nameAndSize(ctx, uri).first) { open(ctx, uri) } }

    /** What to say about files that couldn't be read; null if there are none. */
    private fun leftOut(ctx: Context, sent: Int, unreadable: Int): String? = when {
        unreadable == 0 -> null
        sent == 0 -> ctx.getString(R.string.err_unreadable)
        else -> ctx.resources.getQuantityString(R.plurals.err_partly, unreadable, sent, unreadable)
    }

    /** Sends files as one clip, so that all of them can be pasted at once. Null if they are too much for that. */
    private fun sendTogether(ctx: Context, node: PeerNode, hub: Hub?, uris: List<Uri>, to: PeerNode.PeerInfo?, again: String?): Result? {
        val latest = Prefs(ctx).latest.takeIf { to == null }
        var sha = ""
        var packed = FileBundle.Packed("", 0, 0)
        val error = try {
            val sent = node.sendFiles(sources(ctx, uris), to, again) { sha = it; latest?.sending(it) } ?: return null
            packed = sent.packed
            // The hub gets the same file: devices that use both can tell that it is one clip.
            if (hub != null) sent.file.inputStream().use { hub.sendFile(it, packed.name, "application/zip", sent.file.length()) }
            if (hub != null || sent.reached) null else nobody(ctx, to)
        } catch (e: Exception) {
            errorText(ctx, e)
        }
        if (error != null) { latest?.notSent(sha); return Result(0, error) }
        return Result(packed.items, leftOut(ctx, packed.items, packed.unreadable))
    }

    /** Sends the part of a copy or a share that says the most. `html` is the text with its formatting. */
    fun send(ctx: Context, uris: List<Uri>, text: String?, html: String?, nothing: Int, shared: Boolean = false, to: PeerNode.PeerInfo? = null): Result {
        val picture = uris.size == 1 && runCatching { ctx.contentResolver.getType(uris[0]) }.getOrNull()?.startsWith("image/") == true
        return when (Pick.of(files = uris.isNotEmpty() && !picture, picture, text, shared)) {
            Pick.Files, Pick.Picture -> sendUris(ctx, uris, to)
            Pick.Text -> sendText(ctx, text!!, html, to)
            Pick.Nothing -> Result(0, ctx.getString(nothing))
        }
    }

    fun nameAndSize(ctx: Context, uri: Uri): Pair<String, Long> {
        var name = uri.lastPathSegment?.substringAfterLast('/') ?: "file"
        var size = -1L
        // A file that is gone, or not ours to read, says so when it is opened.
        FileBundle.reading {
            ctx.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    c.getString(0)?.let { name = it }
                    if (!c.isNull(1)) size = c.getLong(1)
                }
            }
        }
        return name to size
    }

    fun errorText(ctx: Context, e: Exception): String = when {
        e is HubError && e.status == 401 -> ctx.getString(R.string.err_unauthorized)
        e is HubError && e.status == 413 -> ctx.getString(R.string.err_too_large)
        e is FileBundle.Unreadable -> ctx.getString(R.string.err_unreadable)
        e is PeerNode.TooOld -> ctx.getString(R.string.err_too_old, e.device)
        e is PeerNode.TooLarge -> ctx.getString(R.string.err_too_large_peers)
        Incoming.isFull(e) -> ctx.getString(R.string.err_no_room)
        else -> ctx.getString(R.string.err_offline)
    }

    /**
     * Sends what another app shared: to everyone, or to the device with the ID `only`. Returns what
     * to say about it, and whether something went wrong. `begins` is called with that device's name.
     */
    fun share(ctx: Context, uris: List<Uri>, text: String?, html: String?, only: String?, begins: (String) -> Unit): Said {
        val to = only?.let { device(ctx, it) }
        if (to != null) begins(to.name)
        // Never to everyone what was meant for one.
        val r = if (only != null && to == null) Result(0, ctx.getString(R.string.err_device_gone))
            else send(ctx, uris, text, html, R.string.nothing_to_send, shared = true, to)
        if (to != null) runCatching { ShortcutManagerCompat.reportShortcutUsed(ctx, to.id) }
        return Said(r.error ?: sentTo(ctx, to) ?: ctx.resources.getQuantityString(R.plurals.sent_items, r.sent, r.sent), r.error != null)
    }

    class Said(val text: String, val failed: Boolean)

    /** Password managers mark what they copy as sensitive; those never leave the phone. */
    fun isSensitive(desc: ClipDescription?): Boolean =
        desc?.extras?.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE) == true ||
            desc?.extras?.getBoolean("android.content.extra.IS_SENSITIVE") == true

    /**
     * Sends what's on the clipboard. Android only lets the app in front read it, so call
     * this from a visible activity once its window has focus. `to` is the ID of the only device
     * to get it.
     */
    fun sendClipboard(ctx: Context, to: String? = null, done: (String) -> Unit) {
        val cm = ctx.getSystemService(ClipboardManager::class.java)
        val clip = cm.primaryClip
        if (clip == null || clip.itemCount == 0) { done(ctx.getString(R.string.clipboard_empty)); return }
        if (isSensitive(clip.description)) { done(ctx.getString(R.string.clipboard_sensitive)); return }
        thread {
            val only = to?.let { device(ctx, it) ?: return@thread done(ctx.getString(R.string.err_device_gone)) }
            val uris = (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).uri }.filter { it.scheme == "content" }
            val item = clip.getItemAt(0)
            // Asked for the text of a file, Android would read the whole file.
            val text = (if (uris.isEmpty()) item.coerceToText(ctx) else item.text)?.toString()
            // What arrived from another device is already everywhere; don't send it back.
            val prefs = Prefs(ctx)
            val synced = if (only != null || prefs.latest.onlyHere) false
                else if (uris.isNotEmpty()) uris.joinToString("\n") == prefs.lastReceivedUri
                else !text.isNullOrEmpty() && sha256(text) == prefs.lastSha
            if (synced) done(ctx.getString(R.string.clipboard_already_synced))
            else done(send(ctx, uris, text, item.htmlText, R.string.clipboard_empty, to = only).error ?: sentTo(ctx, only) ?: ctx.getString(R.string.sent_clipboard))
        }
    }
}

/** What to say once a device alone has got something; null if it went to all. */
private fun sentTo(ctx: Context, to: PeerNode.PeerInfo?) = to?.let { ctx.getString(R.string.sent_to, it.name) }

/**
 * The group's devices in the share sheet, each to send something to that one alone. Held on the
 * launcher, TailClip's icon offers the same for what is on the clipboard. Both show the name only:
 * a share sheet would prefer a long label, and cut it off.
 */
class ShareTargets(private val ctx: Context) {
    private var shown: List<PeerNode.PeerInfo>? = null

    /** Called whenever anything changes in the group, which is often. */
    @Synchronized
    fun show(peers: List<PeerNode.PeerInfo>) {
        val best = pick(peers)
        if (best == shown) return
        val targets = best.mapIndexed { i, p ->
            ShortcutInfoCompat.Builder(ctx, p.id)
                .setShortLabel(p.name)
                .setIcon(IconCompat.createWithResource(ctx, if (p.platform == PLATFORM) R.mipmap.ic_to_phone else R.mipmap.ic_to_computer))
                .setCategories(setOf(CATEGORY))
                .setRank(i)
                .setIntent(Intent(Intent.ACTION_VIEW).setClass(ctx, SendClipboardActivity::class.java).putExtra(SendClipboardActivity.TO, p.id))
                .build()
        }
        // Android only allows so many changes in the background. The next one gets another chance.
        if (runCatching { ShortcutManagerCompat.setDynamicShortcuts(ctx, targets) }.getOrDefault(false)) shown = best
    }

    companion object {
        /** The same as in res/xml/shortcuts.xml. */
        private const val CATEGORY = "io.github.brunoalumn.tailclip.DEVICE"

        /** Computers first, no more than a share sheet has room for, and none that can't take it. */
        fun pick(peers: List<PeerNode.PeerInfo>) = peers
            .filter { it.name.isNotBlank() && it.addr.isNotEmpty() && compareVersions(it.version, PeerNode.GIVES) >= 0 }
            .sortedWith(compareBy({ it.platform == PLATFORM }, { it.name.lowercase() }, { it.id })).take(4)
            .map { it.copy(addr = "", version = "") }
    }
}

fun sha256(text: String): String =
    java.security.MessageDigest.getInstance("SHA-256").digest(text.toByteArray()).joinToString("") { "%02x".format(it) }

/** Says how a send went, for long enough to read: why it failed takes a sentence or two. */
private fun toast(ctx: Context, msg: String) =
    Toast.makeText(ctx, msg, if (msg.length > 40) Toast.LENGTH_LONG else Toast.LENGTH_SHORT).show()

/**
 * "Share to TailClip" from any app: text, links, photos and files, and TailClip in the menu over
 * selected text. To all devices, or to the one that was tapped in the share sheet.
 */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (!Prefs(this).paired) {
            Toast.makeText(this, R.string.err_not_paired, Toast.LENGTH_LONG).show()
            startActivity(Intent(this, MainActivity::class.java))
            finish(); return
        }
        val uris: List<Uri> = when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(intent.parcelable(Intent.EXTRA_STREAM))
            Intent.ACTION_SEND_MULTIPLE -> intent.parcelableList(Intent.EXTRA_STREAM)
            else -> emptyList()
        }
        val selected = intent.action == Intent.ACTION_PROCESS_TEXT
        val text = intent.getCharSequenceExtra(if (selected) Intent.EXTRA_PROCESS_TEXT else Intent.EXTRA_TEXT)?.toString()
        val html = intent.getStringExtra(Intent.EXTRA_HTML_TEXT)
        val only = intent.getStringExtra(Intent.EXTRA_SHORTCUT_ID)
        if (only == null) Toast.makeText(this, R.string.sending, Toast.LENGTH_SHORT).show()
        // Files take a while. This window lies over the app they come from, which would seem to be
        // stuck, and once it is closed Android takes back the right to read them.
        if (uris.isNotEmpty() && SendingService.start(this, uris, text, html, only)) return finish()
        val app = applicationContext
        thread {
            val said = Outgoing.share(app, uris, text, html, only) { name -> runOnUiThread { toast(app, app.getString(R.string.sending_to, name)) } }
            runOnUiThread { toast(app, said.text); finish() }
        }
    }
}

/**
 * Sends the files another app shared while the phone goes on to something else. The right to read
 * them, which that app gave, lasts until this says that it is done with them. If Android ends the
 * app in the middle, it starts this again with the same files.
 */
class SendingService : Service() {
    private val main = Handler(Looper.getMainLooper())
    /** One after another: being done with one means being done with those before it. */
    private val queue = Executors.newSingleThreadExecutor()

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val clip = intent?.clipData
        val uris = clip?.let { c -> (0 until c.itemCount).mapNotNull { c.getItemAt(it).uri } }.orEmpty()
        try {
            val what = resources.getQuantityString(R.plurals.files, uris.size, uris.size)
            startForeground(Notifications.SENDING_ID, Notifications.sending(this, what), ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } catch (e: IllegalStateException) {
            // Started again after Android ended the app, and not allowed to in the background.
            Log.w(TAG, "can't send in the background: ${e.message}")
            Notifications.notSent(this, getString(R.string.err_cut_off))
            stopSelf(startId)
            return START_NOT_STICKY
        }
        if (intent == null || uris.isEmpty()) { stopSelf(startId); return START_NOT_STICKY }
        queue.execute {
            val lock = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "TailClip:share")
            lock.acquire(AWAKE_MS)
            try {
                val said = Outgoing.share(this, uris, intent.getStringExtra(Intent.EXTRA_TEXT), intent.getStringExtra(Intent.EXTRA_HTML_TEXT), intent.getStringExtra(Intent.EXTRA_SHORTCUT_ID)) { name ->
                    main.post { toast(this, getString(R.string.sending_to, name)) }
                }
                main.post { toast(this, said.text) }
                if (said.failed) Notifications.notSent(this, said.text)
            } finally {
                if (lock.isHeld) lock.release()
                main.post { stopSelf(startId) }
            }
        }
        return START_REDELIVER_INTENT
    }

    override fun onDestroy() {
        queue.shutdown()
        super.onDestroy()
    }

    companion object {
        private const val AWAKE_MS = 30 * 60_000L

        /**
         * False if Android doesn't let this app hand on the right to read these, or wouldn't show
         * how it went: without notifications, an app may only say something while it is in front.
         */
        fun start(ctx: Context, uris: List<Uri>, text: String?, html: String?, only: String?): Boolean = Notifications.canPost(ctx) && try {
            val clip = ClipData("shared", arrayOf("*/*"), ClipData.Item(uris[0])).apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
            val intent = Intent(ctx, SendingService::class.java).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                .putExtra(Intent.EXTRA_TEXT, text).putExtra(Intent.EXTRA_HTML_TEXT, html).putExtra(Intent.EXTRA_SHORTCUT_ID, only)
            intent.clipData = clip
            ctx.startForegroundService(intent) != null
        } catch (e: RuntimeException) {
            Log.w(TAG, "sending from the window: ${e.message}")
            false
        }
    }
}

/**
 * Invisible activity the Quick Settings tile, the notification and the icon's menu open: it can
 * read the clipboard once it has focus.
 */
class SendClipboardActivity : Activity() {
    private var sent = false

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || sent) return
        sent = true
        val app = applicationContext
        Outgoing.sendClipboard(this, intent.getStringExtra(TO)) { msg ->
            runOnUiThread {
                toast(app, msg)
                finish()
            }
        }
    }

    companion object {
        /** The ID of the only device to send to. */
        const val TO = "to"
    }
}

/** Quick Settings tile: one tap sends whatever you just copied. */
class SendTileService : TileService() {
    override fun onStartListening() {
        qsTile?.apply {
            state = if (Prefs(this@SendTileService).paired) Tile.STATE_INACTIVE else Tile.STATE_UNAVAILABLE
            icon = Icon.createWithResource(this@SendTileService, R.drawable.ic_notification)
            updateTile()
        }
    }

    override fun onClick() {
        val i = Intent(this, SendClipboardActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= 34) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, i, PendingIntent.FLAG_IMMUTABLE))
        } else {
            @Suppress("DEPRECATION", "StartActivityAndCollapseDeprecated")
            startActivityAndCollapse(i)
        }
    }
}

@Suppress("DEPRECATION")
inline fun <reified T : android.os.Parcelable> Intent.parcelable(key: String): T? =
    if (Build.VERSION.SDK_INT >= 33) getParcelableExtra(key, T::class.java) else getParcelableExtra(key)

@Suppress("DEPRECATION")
inline fun <reified T : android.os.Parcelable> Intent.parcelableList(key: String): List<T> =
    (if (Build.VERSION.SDK_INT >= 33) getParcelableArrayListExtra(key, T::class.java) else getParcelableArrayListExtra(key)) ?: emptyList()
