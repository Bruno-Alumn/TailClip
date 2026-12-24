package io.github.brunoalumn.tailclip

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.LruCache
import kotlinx.coroutines.flow.MutableStateFlow
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import kotlin.concurrent.thread

/** Checks TailClip's GitHub releases for a newer app. Installing stays a tap the user makes. */
object Updates {
    data class Available(val version: String, val apkUrl: String, val pageUrl: String)

    const val APK_NAME = "tailclip-android.apk"
    private const val API = "https://api.github.com/repos/Bruno-Alumn/TailClip/releases/latest"
    private const val EVERY_MS = 6L * 60 * 60 * 1000

    val available = MutableStateFlow<Available?>(null)
    val checking = MutableStateFlow(false)
    val lastResult = MutableStateFlow<String?>(null)

    fun check(ctx: Context, force: Boolean = false) {
        val prefs = Prefs(ctx)
        if (!force && System.currentTimeMillis() - prefs.lastUpdateCheck < EVERY_MS) return
        if (checking.value) return
        checking.value = true
        thread {
            try {
                val c = URL(API).openConnection() as HttpURLConnection
                c.connectTimeout = 10_000
                c.readTimeout = 15_000
                c.setRequestProperty("Accept", "application/vnd.github+json")
                c.setRequestProperty("User-Agent", "TailClip-Android/${BuildConfig.VERSION_NAME}")
                val o = c.inputStream.use { JSONObject(it.readBytes().toString(Charsets.UTF_8)) }
                val tag = o.getString("tag_name").removePrefix("v")
                val assets = o.optJSONArray("assets")
                val apk = (0 until (assets?.length() ?: 0)).map { assets!!.getJSONObject(it) }
                    .firstOrNull { it.optString("name") == APK_NAME }?.optString("browser_download_url")
                prefs.lastUpdateCheck = System.currentTimeMillis()
                if (apk != null && compareVersions(tag, BuildConfig.VERSION_NAME) > 0) {
                    available.value = Available(tag, apk, o.optString("html_url"))
                    lastResult.value = null
                } else {
                    available.value = null
                    lastResult.value = ctx.getString(R.string.up_to_date)
                }
            } catch (_: Exception) {
                lastResult.value = ctx.getString(R.string.update_check_failed)
            } finally {
                checking.value = false
            }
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
    return 0
}

/** Small thumbnails of image clips, from the hub or a file a peer sent, kept in memory. */
object Thumbs {
    private val cache = LruCache<String, Bitmap>(40)

    fun cached(id: String): Bitmap? = cache.get(id)

    fun load(ctx: Context, clip: Clip, sizePx: Int): Bitmap? {
        cache.get(clip.id)?.let { return it }
        val hub = Prefs(ctx).hub()
        if (hub == null) {
            P2P.node?.blob(clip.sha256)?.path?.let { path -> return decode(clip, sizePx) { BitmapFactory.decodeFile(path, it) } }
            // Only the latest few are kept for other devices; what arrived is in Downloads too.
            val uri = Incoming.saved(ctx, clip) ?: return null
            return decode(clip, sizePx) { o -> runCatching { ctx.contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, o) } }.getOrNull() }
        }
        val bytes = try { hub.fileBytes(clip) } catch (_: Exception) { return null }
        return decode(clip, sizePx) { BitmapFactory.decodeByteArray(bytes, 0, bytes.size, it) }
    }

    private fun decode(clip: Clip, sizePx: Int, read: (BitmapFactory.Options) -> Bitmap?): Bitmap? {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        read(bounds)
        var sample = 1
        while (bounds.outWidth / (sample * 2) >= sizePx && bounds.outHeight / (sample * 2) >= sizePx) sample *= 2
        val bmp = read(BitmapFactory.Options().apply { inSampleSize = sample }) ?: return null
        cache.put(clip.id, bmp)
        return bmp
    }
}
