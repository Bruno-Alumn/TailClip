package io.github.brunoalumn.tailclip

import android.content.Context
import android.os.Build
import android.provider.Settings
import android.util.Log
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import org.json.JSONArray
import org.json.JSONObject
import kotlin.concurrent.thread

/**
 * Replaces a file in one step. The new text is on the disk before that: if the phone goes off in
 * between, the old one is still there.
 */
internal fun replace(file: File, text: String) {
    val new = File(file.path + ".tmp")
    try {
        FileOutputStream(new).use {
            it.write(text.toByteArray())
            it.fd.sync()
        }
        if (!new.renameTo(file)) throw IOException("couldn't replace ${file.name}")
    } catch (e: IOException) {
        new.delete()
        throw e
    }
}

/**
 * Saves with `write`, and if that fails, tries again until it is done: storage is full, and that
 * passes. `lock` is held while it writes.
 */
internal class Saver(private val lock: Any, private val firstWaitMs: Long = 5_000, private val write: () -> Unit) {
    /** What is on the disk isn't what should be there. */
    var failed = false
        private set
    /** How often that began. Each time, a thread tries again until it's over. */
    private var failures = 0

    fun save() = synchronized(lock) {
        val before = failed
        attempt()
        if (failed && !before) tryAgain(++failures)
    }

    /** There is nothing to save any more. */
    fun forget() = synchronized(lock) { failed = false }

    private fun tryAgain(failure: Int) {
        thread(isDaemon = true, name = "tailclip-save") {
            var wait = firstWaitMs
            while (true) {
                Thread.sleep(wait)
                wait = minOf(wait * 2, 300_000)
                synchronized(lock) {
                    if (failed && failures == failure) attempt()
                    if (!failed || failures != failure) return@thread
                }
            }
        }
    }

    private fun attempt() {
        failed = try {
            write()
            false
        } catch (e: IOException) {
            if (!failed) Log.w("TailClip", "couldn't save, trying again: ${e.message}")
            true
        }
    }
}

/**
 * Pairing and settings, in app-private storage. The token never leaves this file except
 * in requests to the hub; backups and device transfers exclude it (see data_extraction_rules).
 */
class Prefs(context: Context) {
    private val app = context.applicationContext
    private val sp = app.getSharedPreferences("tailclip", Context.MODE_PRIVATE)

    var hubUrl: String?
        get() = sp.getString("hub_url", null)
        set(v) = sp.edit().putString("hub_url", v).apply()

    var token: String?
        get() = sp.getString("token", null)
        set(v) = sp.edit().putString("token", v).apply()

    val hubPaired: Boolean get() = !hubUrl.isNullOrEmpty() && !token.isNullOrEmpty()

    /** Paired with a hub, or a member of a peer group (or both, during the move to 1.0). */
    val paired: Boolean get() = hubPaired || p2pKey != null

    /** Shown to your other devices. Defaults to the phone's own name ("Galaxy S24 Ultra"). */
    var deviceName: String
        get() = sp.getString("device_name", null) ?: defaultDeviceName()
        set(v) = sp.edit().putString("device_name", v.trim().take(60)).apply()

    /** Put text from other devices straight onto this phone's clipboard. */
    var autoCopy: Boolean
        get() = sp.getBoolean("auto_copy", true)
        set(v) = sp.edit().putBoolean("auto_copy", v).apply()

    /** Download files from other devices on mobile data too (otherwise Wi-Fi only above the cap). */
    var downloadOnMobile: Boolean
        get() = sp.getBoolean("download_on_mobile", false)
        set(v) = sp.edit().putBoolean("download_on_mobile", v).apply()

    /** Install updates without being asked, while the phone isn't in use. */
    var autoUpdate: Boolean
        get() = sp.getBoolean("auto_update", false)
        set(v) = sp.edit().putBoolean("auto_update", v).apply()

    /** The version last installed that way. One that didn't work isn't tried again. */
    var autoTried: String
        get() = sp.getString("auto_tried", "") ?: ""
        set(v) = sp.edit().putString("auto_tried", v).apply()

    /** Turn Tailscale on if it's off when the phone, or TailClip, has restarted. */
    var startTailscale: Boolean
        get() = sp.getBoolean("start_tailscale", true)
        set(v) = sp.edit().putBoolean("start_tailscale", v).apply()

    /**
     * Someone switched Tailscale off, and the phone hasn't restarted since. Kept as the number
     * of the restart, so that the next one ends it by itself.
     */
    var tailscaleSwitchedOff: Boolean
        get() = boots().let { it > 0 && sp.getInt("tailscale_off_boot", 0) == it }
        set(v) {
            val boot = if (v) boots() else 0
            if (sp.getInt("tailscale_off_boot", 0) != boot) sp.edit().putInt("tailscale_off_boot", boot).apply()
        }

    private fun boots() = Settings.Global.getInt(app.contentResolver, Settings.Global.BOOT_COUNT, 0)

    /** The start-up settings have been shown once. */
    var sawStartup: Boolean
        get() = sp.getBoolean("saw_startup", false)
        set(v) = sp.edit().putBoolean("saw_startup", v).apply()

    /** The peer group lives on the tailnet; a hub can also be on the home network. */
    val needsTailscale: Boolean get() = p2pKey != null || (hubPaired && Hub.onTailnet(hubUrl.orEmpty()))

    /** See [Latest], which is how to change it. */
    var lastSha: String
        get() = sp.getString("last_sha", "") ?: ""
        set(v) = sp.edit().putString("last_sha", v).apply()
    private var givenSha: String
        get() = sp.getString("given_sha", "") ?: ""
        set(v) = sp.edit().putString("given_sha", v).apply()
    val latest = Latest(this::lastSha, this::givenSha)

    /** The SHA-256 of the group's image or file that is on its way here, so that a restart doesn't lose it. */
    var awaited: String
        get() = sp.getString("awaited", "") ?: ""
        set(v) = sp.edit().putString("awaited", v).apply()

    /** The ID of the newest clip the hub has told this phone about. */
    var hubLatest: String?
        get() = sp.getString("hub_latest", null)
        set(v) = sp.edit().putString("hub_latest", v).apply()

    /** The file this phone last put on its clipboard from another device. */
    var lastReceivedUri: String
        get() = sp.getString("last_received_uri", "") ?: ""
        set(v) = sp.edit().putString("last_received_uri", v).apply()


    // The peer group (see P2P.kt). The group key is as secret as the hub token.
    var p2pKey: String?
        get() = sp.getString("p2p_key", null)
        set(v) = sp.edit().putString("p2p_key", v).apply()
    var p2pSeed: String?
        get() = sp.getString("p2p_seed", null)
        set(v) = sp.edit().putString("p2p_seed", v).apply()
    val p2pId: String
        get() = sp.getString("p2p_id", null) ?: java.util.UUID.randomUUID().toString().replace("-", "").also {
            sp.edit().putString("p2p_id", it).apply()
        }
    var p2pClock: Long
        get() = sp.getLong("p2p_clock", 0)
        set(v) = sp.edit().putLong("p2p_clock", v).apply()

    /**
     * The newest clip. In a file of its own: copied text can be megabytes, and Android reads
     * all the preferences when the app starts and writes all of them when one changes.
     * Like the preferences, it is never backed up.
     */
    private val newestFile by lazy { File(app.noBackupFilesDir, "p2p-newest.json") }
    var p2pNewest: String?
        // 0.4.1 and earlier kept it in the preferences: moved over the first time it's read.
        get() = runCatching { newestFile.readBytes().toString(Charsets.UTF_8) }.getOrNull()
            ?: sp.getString("p2p_newest", null)?.also { p2pNewest = it }
        set(v) {
            try {
                if (v == null) newestFile.delete() else File(newestFile.path + ".tmp").let { it.writeText(v); it.renameTo(newestFile) }
            } catch (_: IOException) {
                // Storage is full. After a restart the phone gets this clip from its peers again.
            }
            if (sp.contains("p2p_newest")) sp.edit().remove("p2p_newest").apply()
        }

    /** In a file as well: what goes to the preferences is only on the disk a while later. */
    private val lastAppliedFile by lazy { File(app.noBackupFilesDir, "p2p-last-applied") }
    var p2pLastApplied: String?
        get() = runCatching { lastAppliedFile.readText() }.getOrNull()
        set(v) {
            // If storage is full, so be it.
            runCatching { if (v == null) lastAppliedFile.delete() else lastAppliedFile.writeText(v) }
        }

    /** The pinned texts, a JSON array. In a file of its own for the same reasons. */
    private val pinnedFile by lazy { File(app.noBackupFilesDir, "p2p-pinned.json") }
    val p2pPinned: List<JSONObject>
        get() = runCatching { JSONArray(pinnedFile.readText()) }.getOrNull()?.let { a -> (0 until a.length()).mapNotNull(a::optJSONObject) }.orEmpty()

    /** Throws if they can't be saved, as when storage is full. */
    fun savePinned(v: List<JSONObject>) {
        if (v.isNotEmpty()) replace(pinnedFile, JSONArray(v).toString())
        else if (!pinnedFile.delete() && pinnedFile.exists()) throw IOException("couldn't delete ${pinnedFile.name}")
    }

    var p2pPeers: String?
        get() = sp.getString("p2p_peers", null)
        set(v) = sp.edit().putString("p2p_peers", v).apply()
    var p2pRemoved: Set<String>
        get() = sp.getStringSet("p2p_removed", null).orEmpty().toSet()
        set(v) = sp.edit().putStringSet("p2p_removed", v).apply()

    fun leaveP2P() {
        sp.edit().remove("p2p_key").remove("p2p_seed").remove("p2p_clock").remove("p2p_newest").remove("p2p_peers").remove("p2p_removed").apply()
        p2pNewest = null
        p2pLastApplied = null
        runCatching { savePinned(emptyList()) }
    }

    fun hub(): Hub? {
        val url = hubUrl ?: return null
        val tok = token ?: return null
        return Hub(url, tok, deviceName)
    }

    /** Forgets the hub. The phone stays in its peer group. */
    fun unpairHub() {
        sp.edit().remove("hub_url").remove("token").remove("last_sha").remove("hub_latest").apply()
    }

    private fun defaultDeviceName(): String =
        Settings.Global.getString(app.contentResolver, Settings.Global.DEVICE_NAME)
            ?.takeIf { it.isNotBlank() }
            ?: Build.MODEL
}
