package io.github.brunoalumn.tailclip

import android.app.PendingIntent
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.util.Log
import kotlin.concurrent.thread

private const val TAG = "TailClipStart"

/** Starts syncing after a reboot or an app update, if the phone is paired. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        // Some phones announce a fast restart with an action of their own.
        if (intent.action !in STARTS || !Prefs(context).paired) return
        Log.i(TAG, "starting: ${intent.action?.substringAfterLast('.')}")
        // A fast restart may not count as one with Android.
        if (intent.action == FAST_RESTART) Prefs(context).tailscaleSwitchedOff = false
        Keeper.schedule(context)
        SyncService.tryStart(context)
    }

    private companion object {
        const val FAST_RESTART = "android.intent.action.QUICKBOOT_POWERON"
        val STARTS = setOf(Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED, FAST_RESTART)
    }
}

/**
 * Looks every quarter of an hour whether syncing still runs, and starts it if not. Android
 * restarts the service itself in most cases, but some phones close apps for good to save
 * battery, or leave out the announcement after a reboot. The job survives both.
 */
class Keeper : JobService() {
    override fun onStartJob(params: JobParameters): Boolean {
        if (!Prefs(this).paired) getSystemService(JobScheduler::class.java).cancel(JOB)
        else if (!SyncService.alive) {
            Log.i(TAG, "syncing had stopped; starting it again")
            SyncService.tryStart(this)
        } else SyncService.look?.invoke()
        Updates.alone(this)
        return false
    }

    override fun onStopJob(params: JobParameters) = false

    companion object {
        private const val JOB = 1

        fun schedule(ctx: Context) {
            val jobs = ctx.getSystemService(JobScheduler::class.java)
            // Scheduling it again would start its quarter of an hour over.
            if (jobs.getPendingJob(JOB) != null) return
            val job = JobInfo.Builder(JOB, ComponentName(ctx, Keeper::class.java))
                .setPeriodic(JobInfo.getMinPeriodMillis()).setPersisted(true).build()
            runCatching { jobs.schedule(job) }.onFailure { Log.w(TAG, "no regular check: ${it.message}") }
        }
    }
}

/** The Tailscale app on this phone. TailClip can see whether it's on and ask it to connect. */
object Tailscale {
    private const val APP = "com.tailscale.ipn"

    fun installed(ctx: Context) = ctx.packageManager.getLaunchIntentForPackage(APP) != null

    /** Asks Tailscale to connect. It does so without a screen if it has been set up on this phone. */
    fun connect(ctx: Context) {
        Log.i(TAG, "asking Tailscale to connect")
        ctx.sendBroadcast(CONNECT)
    }

    /** The same from a button outside the app. */
    fun connectButton(ctx: Context): PendingIntent = PendingIntent.getBroadcast(ctx, 2, CONNECT, PendingIntent.FLAG_IMMUTABLE)

    private val CONNECT get() = Intent("$APP.CONNECT_VPN").setClassName(APP, "$APP.IPNReceiver").addFlags(Intent.FLAG_INCLUDE_STOPPED_PACKAGES)

    /**
     * Whether Tailscale went away without anyone switching it off: the phone closed the whole
     * app, or it was updated, since `seenUp`. It doesn't come back by itself from either.
     * Someone who switches it off leaves the app as it was.
     */
    fun wasClosed(ctx: Context, seenUp: Long): Boolean = try {
        val app = ctx.packageManager.getPackageInfo(APP, 0)
        app.lastUpdateTime > seenUp || (app.applicationInfo?.flags ?: 0) and ApplicationInfo.FLAG_STOPPED != 0
    } catch (_: PackageManager.NameNotFoundException) {
        // In the middle of an update, or uninstalled; `installed` tells which when it's time to ask.
        true
    }

    /** Tailscale's own screen, or its download page if this phone doesn't have it. */
    fun screen(ctx: Context): Intent = ctx.packageManager.getLaunchIntentForPackage(APP)
        ?: Intent(Intent.ACTION_VIEW, Uri.parse("https://tailscale.com/download/android"))

    /** Android runs one VPN at a time: connecting Tailscale would switch this one off. */
    @Suppress("DEPRECATION")
    fun otherVpnOn(ctx: Context): Boolean {
        val cm = ctx.getSystemService(ConnectivityManager::class.java)
        return P2P.tailscaleIp() == null &&
            cm.allNetworks.any { cm.getNetworkCapabilities(it)?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true }
    }
}

/**
 * Gets the phone from "just started" to "connected". After a reboot TailClip is often up before
 * Tailscale, and Tailscale may not come up at all: Android starts it only if it is the phone's
 * always-on VPN, and phones that close TailClip to save battery close Tailscale along with it.
 */
class Settler(
    private val tailscaleUp: () -> Boolean,
    /** Whether TailClip may turn Tailscale on: the setting, nobody switched it off, and no other VPN in its place. */
    private val mayConnect: () -> Boolean,
    private val connected: () -> Boolean,
    private val connect: () -> Unit,
    private val lookForDevices: () -> Unit,
    /** Whether Tailscale was closed since this moment, rather than switched off. */
    private val closedSince: (Long) -> Boolean = { false },
    /** Remembers whether a person switched Tailscale off, for when TailClip itself starts again. */
    private val switchedOff: (Boolean) -> Unit = {},
    /** Whether nobody can have switched Tailscale off when it went: the screen had been off for a while. */
    private val nobodyThere: () -> Boolean = { false },
    /** Whether to turn it on again for that reason at once: not within [AGAIN_MS] of the last time. */
    private val mayRevive: () -> Boolean = { true },
) {
    /** What became of Tailscale since the last look. */
    enum class Loss { None, Closed, MaybeSwitchedOff, SwitchedOffByNobody }

    // Once it has been on, whoever turns it off means it.
    private var hasBeenUp = false
    private var asked = 0
    /** When Tailscale was last seen on, or 0 once it was seen to be off. */
    private var seenUp = 0L
    /** The same moment, from when Tailscale went off until it's clear why. */
    private var lost = 0L
    private var lostToNobody = false

    /**
     * To call when a network came or went. After Closed, everything starts over with a new
     * Settler. After MaybeSwitchedOff, call [stillOff] in [SURE_MS]. What was switched off stays
     * off, also when the phone closes Tailscale later on.
     */
    @Synchronized
    fun networkChanged(): Loss {
        if (tailscaleUp()) { sawTailscale(); return Loss.None }
        val since = seenUp
        seenUp = 0
        if (since == 0L) return Loss.None
        lostToNobody = nobodyThere()
        if (closedSince(since) || lostToNobody && mayRevive()) return Loss.Closed
        lost = since
        return Loss.MaybeSwitchedOff
    }

    /**
     * Tailscale has been off for a while, and TailClip still runs: a person switched it off.
     * Phones that save battery close both within a moment, in either order, and then nobody did:
     * the answer is Closed, as from [networkChanged]. If nobody was there when it went off, it is
     * SwitchedOffByNobody, to try again once [AGAIN_MS] are over. What counts is that moment: someone
     * may put the phone away right after switching it off, or pick it up before this is called.
     */
    @Synchronized
    fun stillOff(): Loss {
        if (tailscaleUp()) { sawTailscale(); return Loss.None }
        val since = lost
        lost = 0
        if (since == 0L) return Loss.None
        if (closedSince(since)) return Loss.Closed
        if (lostToNobody) return Loss.SwitchedOffByNobody
        switchedOff(true)
        return Loss.MaybeSwitchedOff
    }

    private fun sawTailscale() {
        hasBeenUp = true
        seenUp = System.currentTimeMillis()
        lost = 0
        switchedOff(false)
    }

    /** One look at where things stand, and the next step. True once there is nothing left to do. */
    @Synchronized
    fun step(): Boolean {
        if (!tailscaleUp()) {
            if (hasBeenUp) return true
            if (asked < MAX_ASKS && mayConnect()) { asked++; connect() }
            return false
        }
        sawTailscale()
        if (connected()) return true
        lookForDevices()
        return false
    }

    /** Runs through [WAITS_MS]. Blocking; an interrupt ends it. */
    fun run(waitsMs: List<Long> = WAITS_MS) {
        try {
            for (wait in waitsMs) { Thread.sleep(wait); if (step()) return }
        } catch (_: InterruptedException) {
        }
    }

    companion object {
        /** Tailscale tells the person when it can't connect by itself. A few of those are enough. */
        const val MAX_ASKS = 3
        /** How long Tailscale is off before that counts as someone's choice. */
        const val SURE_MS = 15_000L
        /** How long the screen has been off before nobody can have touched the phone. */
        const val DARK_MS = 10_000L
        /** Something else than a person may switch it off each time, such as a routine. */
        const val AGAIN_MS = 3_600_000L
        val WAITS_MS = listOf(3_000L, 7_000L, 20_000L, 30_000L, 60_000L, 120_000L, 300_000L)
    }
}

/** Phones whose makers close or hold back apps in ways that Android's own battery setting doesn't cover. */
enum class Maker {
    Oppo, Samsung, Other, None;

    companion object {
        fun of(manufacturer: String = Build.MANUFACTURER): Maker = when (manufacturer.lowercase()) {
            "oppo", "realme", "oneplus" -> Oppo
            "samsung" -> Samsung
            "xiaomi", "vivo", "huawei", "honor", "meizu", "asus", "tecno", "infinix", "itel" -> Other
            else -> None
        }
    }
}
