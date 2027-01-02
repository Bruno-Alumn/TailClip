package io.github.brunoalumn.tailclip

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.net.ConnectivityManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.util.LruCache
import androidx.core.content.IntentCompat
import kotlinx.coroutines.flow.MutableStateFlow
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.nio.ByteBuffer
import java.security.MessageDigest
import kotlin.concurrent.thread

/**
 * Checks TailClip's GitHub releases for a newer app, and installs it when the user taps
 * Update. The download is checked against the release's own checksums, and Android only
 * replaces an app with one signed with the same key.
 */
object Updates {
    data class Available(val version: String, val apkUrl: String, val sumsUrl: String)

    const val APK_NAME = "tailclip-android.apk"
    private const val HOME = BuildConfig.UPDATE_HOME
    /** Names every file of the newest release. Unlike GitHub's API it isn't limited to 60 answers an hour for a whole network. */
    private const val LATEST = HOME + "latest/download/SHA256SUMS"
    private const val EVERY_MS = 6L * 60 * 60 * 1000
    private const val AGAIN_MS = 60L * 60 * 1000
    private const val MAX_BYTES = 200L * 1024 * 1024
    private const val TAG = "TailClip"

    val available = MutableStateFlow<Available?>(null)
    val checking = MutableStateFlow(false)
    val lastResult = MutableStateFlow<String?>(null)
    /** How much of the update has arrived, in percent, while it is being installed. */
    val installing = MutableStateFlow<Int?>(null)
    /** Installing didn't work, so the next tap opens the download in the browser. */
    val byHand = MutableStateFlow(false)

    /** Not kept for the next start: what was found then would be forgotten, and not looked for. */
    @Volatile private var checkedAt: Long? = null
    /** When an update last couldn't be downloaded. */
    @Volatile private var brokeOffAt: Long? = null

    fun check(ctx: Context, force: Boolean = false) {
        if (!force && checkedAt?.let { SystemClock.elapsedRealtime() - it < EVERY_MS } == true) return
        if (checking.value) return
        checking.value = true
        thread {
            try {
                val found = read(get(LATEST).inputStream.use { it.readBytes().toString(Charsets.UTF_8) })
                checkedAt = SystemClock.elapsedRealtime()
                val newer = found?.takeIf { compareVersions(it.version, BuildConfig.VERSION_NAME) > 0 }
                // One that couldn't be installed gets another chance.
                byHand.value = false
                available.value = newer
                lastResult.value = if (newer != null) null else ctx.getString(R.string.up_to_date)
            } catch (_: Exception) {
                lastResult.value = ctx.getString(R.string.update_check_failed)
            } finally {
                checking.value = false
            }
        }
    }

    /** The version is in the names of the other apps' files. */
    private val VERSIONED = Regex("(?m)^[0-9a-f]{64} [ *]TailClip-(?:Setup-)?(\\d+(?:\\.\\d+)*)(?:-|\\.dmg$)")

    /** The release whose checksums these are; null while it has no Android app. The addresses are made here: only this project's. */
    fun read(list: String): Available? {
        val version = VERSIONED.find(list)?.groupValues?.get(1) ?: return null
        checksum(APK_NAME, list) ?: return null
        val folder = "${HOME}download/v$version/"
        return Available(version, folder + APK_NAME, folder + "SHA256SUMS")
    }

    /** [name]'s SHA-256 in a SHA256SUMS file. */
    fun checksum(name: String, list: String): String? = list.lineSequence()
        .map { it.trim().split(Regex("\\s+\\*?"), 2) }
        .firstOrNull { it.size == 2 && it[1] == name && it[0].length == 64 }?.get(0)?.lowercase()

    private fun get(url: String): HttpURLConnection = (URL(url).openConnection() as HttpURLConnection).apply {
        connectTimeout = 10_000
        readTimeout = 15_000
        setRequestProperty("User-Agent", "TailClip-Android/${BuildConfig.VERSION_NAME}")
        if (responseCode != 200) throw java.io.IOException("status $responseCode")
    }

    /** Before Android 12 every update is a question. */
    val CAN_BE_ALONE = Build.VERSION.SDK_INT >= 31

    /**
     * To call now and then: looks for an update, and installs the one that was found if the user
     * wants that and isn't using the phone. Each version once.
     */
    fun alone(ctx: Context) {
        val prefs = Prefs(ctx)
        if (!CAN_BE_ALONE || !prefs.autoUpdate) return
        check(ctx)
        val u = available.value ?: return
        if (byHand.value || installing.value != null || prefs.autoTried == u.version) return
        if (inUse(ctx)) return
        if (brokeOffAt?.let { SystemClock.elapsedRealtime() - it < AGAIN_MS } == true) return
        // As for files from other devices: someone pays for this connection by the megabyte.
        if (ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered && !prefs.downloadOnMobile) return
        install(ctx, alone = true)
    }

    private fun inUse(ctx: Context) = inFront || ctx.getSystemService(PowerManager::class.java).isInteractive

    /**
     * Downloads the update and hands it to Android, which asks the user where it has to. One that
     * starts by itself (`alone`) waits until no clip is on its way, and for another time if someone is
     * back by then.
     */
    fun install(ctx: Context, alone: Boolean = false) {
        val app = ctx.applicationContext
        val u = available.value ?: return
        if (byHand.value) {
            runCatching { ctx.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(u.apkUrl))) }
            return
        }
        if (!installing.compareAndSet(null, 0)) return
        lastResult.value = null
        thread {
            val installer = app.packageManager.packageInstaller
            var id = -1
            try {
                val want = checksum(APK_NAME, get(u.sumsUrl).inputStream.use { it.readBytes().toString(Charsets.UTF_8) })
                    // Files are added to a release one after another, the list last.
                    ?: throw java.io.IOException("no checksum for the update yet")
                val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
                    setAppPackageName(app.packageName)
                    // An app that installed itself before may update itself without another question.
                    if (Build.VERSION.SDK_INT >= 31) setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
                }
                id = installer.createSession(params)
                installer.openSession(id).use { session ->
                    val c = get(u.apkUrl)
                    val size = c.contentLengthLong
                    val sha = MessageDigest.getInstance("SHA-256")
                    session.openWrite(APK_NAME, 0, size).use { out ->
                        c.inputStream.use { from ->
                            val part = ByteArray(1 shl 16)
                            var got = 0L
                            while (true) {
                                val n = from.read(part)
                                if (n < 0) break
                                got += n
                                if (got > MAX_BYTES) throw SecurityException("the update is too large")
                                sha.update(part, 0, n)
                                out.write(part, 0, n)
                                if (size > 0) installing.value = (got * 100 / size).toInt().coerceIn(0, 100)
                            }
                        }
                        session.fsync(out)
                    }
                    if (sha.digest().joinToString("") { "%02x".format(it) } != want) throw SecurityException("the update arrived damaged")
                    while (alone && Busy.now) Thread.sleep(1_000)
                    if (alone && inUse(app)) {
                        session.abandon()
                        brokeOffAt = SystemClock.elapsedRealtime()
                        installing.value = null
                        return@thread
                    }
                    // Written down before it starts, as the update ends this app, and not earlier: a
                    // download that was cut off says nothing about the update.
                    if (alone) Prefs(app).autoTried = u.version
                    val answer = Intent(app, UpdateReceiver::class.java)
                    val flags = PendingIntent.FLAG_UPDATE_CURRENT or if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
                    session.commit(PendingIntent.getBroadcast(app, id, answer, flags).intentSender)
                }
            } catch (e: Exception) {
                if (id >= 0) runCatching { installer.abandonSession(id) }
                if (e is java.io.IOException) brokeOffAt = SystemClock.elapsedRealtime()
                // Without a connection the browser couldn't download it either.
                failed(app, e.toString(), again = e is java.io.IOException)
            }
        }
    }

    /** Android's question whether to install, for when the user is back: from the background nothing may open. */
    private var question: Intent? = null
    @Volatile private var inFront = false

    /** The app came to the front, or left it. Both, and [ask], on the main thread. */
    fun shown(ctx: Context, inFront: Boolean) {
        this.inFront = inFront
        if (inFront) question?.let { ask(ctx, it) }
    }

    fun ask(ctx: Context, what: Intent) {
        question = what.takeUnless { inFront }
        if (!inFront) { available.value?.let { Notifications.updateReady(ctx, it.version) }; return }
        // The question can be left unanswered, so the button works again.
        installing.value = null
        if (runCatching { ctx.startActivity(what.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }.isFailure) failed(ctx, "can't ask to install", again = false)
    }

    fun failed(ctx: Context, why: String, again: Boolean) {
        Log.w(TAG, "update: $why")
        if (!again) byHand.value = true
        lastResult.value = ctx.getString(R.string.update_failed)
        installing.value = null
    }
}

/** What Android says about the update being installed. When it worked, this app is replaced and started again by [BootReceiver]. */
class UpdateReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val question = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_INTENT, Intent::class.java)
                if (question == null) Updates.failed(context, "no question to install", again = false) else Updates.ask(context, question)
            }
            PackageInstaller.STATUS_SUCCESS, PackageInstaller.STATUS_FAILURE_ABORTED -> Updates.installing.value = null
            else -> Updates.failed(context, "status $status, ${intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE)}", again = false)
        }
    }
}

/** "0.10.0" > "0.9.1". Pre-releases ("1.0.0-rc1") count as older than the release. */
fun compareVersions(a: String, b: String): Int {
    fun parts(v: String) = v.substringBefore('-').split('.').map { it.toIntOrNull() ?: 0 }
    val pa = parts(a)
    val pb = parts(b)
    for (i in 0 until maxOf(pa.size, pb.size)) {
        val d = (pa.getOrElse(i) { 0 }) - (pb.getOrElse(i) { 0 })
        if (d != 0) return d
    }
    val preA = '-' in a
    val preB = '-' in b
    return when {
        preA == preB -> 0
        preA -> -1
        else -> 1
    }
}

/** Small thumbnails of image clips, from the hub or a file a peer sent, kept in memory. */
object Thumbs {
    private val cache = LruCache<String, Bitmap>(40)

    fun cached(id: String): Bitmap? = cache.get(id)

    fun evict(id: String) { cache.remove(id) }

    fun clear() { cache.evictAll() }

    private fun decode(source: ImageDecoder.Source, sizePx: Int): Bitmap? = runCatching {
        // Unlike BitmapFactory, it turns a photo that was taken upright: cameras save those lying down.
        ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
            val w = info.size.width
            val h = info.size.height
            if (w > 0 && h > 0) {
                val minAxis = minOf(w, h)
                val maxAxis = maxOf(w, h)
                val maxDim = maxOf(sizePx * 4, 1024)
                val scale = minOf(1f, sizePx.toFloat() / minAxis, maxDim.toFloat() / maxAxis)
                val tw = (w * scale).toInt().coerceAtLeast(1)
                val th = (h * scale).toInt().coerceAtLeast(1)
                if (tw < w || th < h) decoder.setTargetSize(tw, th)
            }
        }
    }.getOrNull()

    fun load(ctx: Context, clip: Clip, sizePx: Int): Bitmap? {
        cache.get(clip.id)?.let { return it }
        val hub = Prefs(ctx).hub()
        val small = if (hub != null) {
            val bytes = try { hub.fileBytes(clip) } catch (_: Exception) { return null }
            decode(ImageDecoder.createSource(ByteBuffer.wrap(bytes)), sizePx)
        } else {
            // Only the latest few are kept for other devices; what arrived is in Downloads too.
            P2P.node?.blob(clip.sha256)?.let { decode(ImageDecoder.createSource(it), sizePx) }
                ?: Incoming.saved(ctx, clip)?.first()?.let { decode(ImageDecoder.createSource(ctx.contentResolver, it), sizePx) }
        } ?: return null
        cache.put(clip.id, small)
        return small
    }
}
