package io.github.brunoalumn.tailclip

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.ActivityManager
import android.app.StatusBarManager
import android.content.ActivityNotFoundException
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.graphics.drawable.Icon
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.gestures.animateScrollBy
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.shape.ZeroCornerSize
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.outlined.InsertDriveFile
import androidx.compose.material.icons.automirrored.outlined.Notes
import androidx.compose.material.icons.filled.PushPin
import androidx.compose.material.icons.outlined.AttachFile
import androidx.compose.material.icons.outlined.Close
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.FileCopy
import androidx.compose.material.icons.outlined.FileDownload
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.OpenInNew
import androidx.compose.material.icons.outlined.PushPin
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.ScaffoldDefaults
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.text.DateFormat
import java.time.Instant
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.temporal.ChronoUnit
import java.util.Date
import kotlin.concurrent.thread

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        setContent { TailClipTheme { App() } }
    }

    override fun onPause() {
        Updates.shown(this, false)
        super.onPause()
    }

    override fun onResume() {
        super.onResume()
        if (Prefs(this).paired) {
            // Starting it again brings back its notification if that was swiped away, and does nothing else.
            if (!SyncService.alive || !Notifications.statusShown(this)) SyncService.start(this)
            // Someone who opens the app wants to see what's there now, not as of the last time the screen came on.
            thread { P2P.catchUp("opened") }
        }
        Updates.check(this)
        Updates.shown(this, true)
    }
}

private enum class Screen { Home, Settings }

@Composable
private fun App() {
    val ctx = LocalContext.current
    var paired by remember { mutableStateOf(Prefs(ctx).paired) }
    var screen by rememberSaveable { mutableStateOf(Screen.Home) }
    // What is being typed stays while Settings is open, or when dark mode starts the screen over.
    // Android ends an app that has too much to remember.
    val typed = rememberSaveable(saver = Saver<MutableState<String>, String>({ it.value.take(20_000) }, { mutableStateOf(it) })) { mutableStateOf("") }
    when {
        !paired -> PairScreen(onPaired = { paired = true; screen = Screen.Home })
        screen == Screen.Settings -> SettingsScreen(onBack = { screen = Screen.Home }, onUnpaired = { paired = false; screen = Screen.Home })
        else -> HomeScreen(typed, onSettings = { screen = Screen.Settings }, onPairAgain = {
            SyncService.stop(ctx)
            Prefs(ctx).unpairHub()
            Thumbs.clear()
            // Still in a peer group: Settings has the hub's Scan button.
            if (Prefs(ctx).paired) { SyncService.start(ctx); screen = Screen.Settings } else paired = false
        })
    }
}

// ---------------------------------------------------------------------------- pairing

@Composable
private fun PairScreen(onPaired: () -> Unit) {
    val ctx = LocalContext.current
    val res = LocalResources.current
    val scope = rememberCoroutineScope()
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var link by remember { mutableStateOf("") }
    val notifPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { onPaired() }

    fun pairWith(raw: String?) {
        // A peer-group invite (tailclip://join?...) joins without any hub.
        raw?.let { PeerNode.parseInvite(it) }?.let { (key, seed) ->
            val prefs = Prefs(ctx)
            prefs.p2pKey = key
            prefs.p2pSeed = seed
            SyncService.start(ctx)
            if (Build.VERSION.SDK_INT >= 33 && !Notifications.canPost(ctx)) notifPermission.launch(Manifest.permission.POST_NOTIFICATIONS) else onPaired()
            return
        }
        val parsed = raw?.let { Hub.parsePairing(it) }
        if (parsed == null) { error = res.getString(R.string.pair_not_a_link); return }
        val (url, token) = parsed
        busy = true; error = null
        scope.launch {
            val prefs = Prefs(ctx)
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    val hub = Hub(url, token, prefs.deviceName)
                    hub.info()
                    hub.history().firstOrNull()?.sha256
                }
            }
            busy = false
            result.onSuccess { head ->
                prefs.hubUrl = url
                prefs.token = token
                // Whatever is newest on the hub now isn't news; don't overwrite this phone's clipboard with it.
                prefs.lastSha = head ?: ""
                SyncService.start(ctx)
                if (Build.VERSION.SDK_INT >= 33 && !Notifications.canPost(ctx)) {
                    notifPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
                } else onPaired()
            }.onFailure { e ->
                error = if (e is HubError && e.status == 401) res.getString(R.string.pair_bad_token)
                else res.getString(R.string.pair_unreachable, url.removePrefix("http://"))
            }
        }
    }

    Scaffold { pad ->
        Column(
            Modifier.fillMaxSize().padding(pad).imePadding().verticalScroll(rememberScrollState()).padding(horizontal = 28.dp),
            verticalArrangement = Arrangement.Center,
        ) {
            Spacer(Modifier.height(40.dp))
            Image(painterResource(R.drawable.logo), null, Modifier.size(72.dp))
            Spacer(Modifier.height(24.dp))
            Text(stringResource(R.string.pair_title), style = MaterialTheme.typography.headlineMedium, fontWeight = FontWeight.SemiBold)
            Spacer(Modifier.height(12.dp))
            Text(stringResource(R.string.pair_body), style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.height(10.dp))
            Text(stringResource(R.string.pair_tailscale), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.height(32.dp))
            Button(
                onClick = {
                    val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
                    GmsBarcodeScanning.getClient(ctx, options).startScan()
                        .addOnSuccessListener { pairWith(it.rawValue) }
                        .addOnFailureListener { error = res.getString(R.string.pair_scan_failed) }
                },
                enabled = !busy,
                modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp),
            ) {
                Icon(Icons.Outlined.QrCodeScanner, null)
                Spacer(Modifier.width(10.dp))
                Text(stringResource(R.string.pair_scan))
            }
            Spacer(Modifier.height(10.dp))
            Spacer(Modifier.height(20.dp))
            OutlinedTextField(
                value = link, onValueChange = { link = it; error = null },
                label = { Text(stringResource(R.string.pair_link_label)) },
                placeholder = { Text("tailclip://join?…") },
                singleLine = true, enabled = !busy,
                modifier = Modifier.fillMaxWidth(),
                keyboardOptions = KeyboardOptions(keyboardType = androidx.compose.ui.text.input.KeyboardType.Uri, imeAction = ImeAction.Go),
                keyboardActions = KeyboardActions(onGo = { pairWith(link) }),
                trailingIcon = {
                    if (link.isBlank()) IconButton(onClick = {
                        val clip = ctx.getSystemService(ClipboardManager::class.java).primaryClip
                        link = clip?.getItemAt(0)?.coerceToText(ctx)?.toString()?.trim().orEmpty()
                        error = if (link.isEmpty()) res.getString(R.string.clipboard_empty) else null
                    }) { Icon(Icons.Outlined.ContentPaste, stringResource(R.string.pair_paste)) }
                    else TextButton(onClick = { pairWith(link) }, enabled = !busy) { Text(stringResource(R.string.pair_connect)) }
                },
            )
            Spacer(Modifier.height(20.dp))
            if (busy) Row(verticalAlignment = Alignment.CenterVertically) {
                CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                Spacer(Modifier.width(10.dp))
                Text(stringResource(R.string.pair_checking), color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            error?.let { Text(it, Modifier.semantics { liveRegion = LiveRegionMode.Assertive }, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium) }
            Spacer(Modifier.height(40.dp))
        }
    }
}

/** What the button for an update says. While it downloads, a tap does nothing. */
@Composable
private fun updateAction(installing: Int?, byHand: Boolean): String = when {
    installing != null -> stringResource(R.string.update_installing, installing)
    byHand -> stringResource(R.string.update_download)
    else -> stringResource(R.string.update_install)
}

// ---------------------------------------------------------------------------- home

/** Up to so many clips can be seen at a glance. More can be searched. */
private const val MANY = 6

/** Between the parts of the home screen. */
private val GAP = 12.dp

/** Where nothing may lie. Below, what scrolls goes on behind the system's bar, and ends above it. */
@Composable
private fun aboveAndBeside() = ScaffoldDefaults.contentWindowInsets.only(WindowInsetsSides.Top + WindowInsetsSides.Horizontal)

@Composable
private fun barBelow() = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()

@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
private fun HomeScreen(typed: MutableState<String>, onSettings: () -> Unit, onPairAgain: () -> Unit) {
    val ctx = LocalContext.current
    val status by SyncState.status.collectAsStateWithLifecycle()
    val update by Updates.available.collectAsStateWithLifecycle()
    val updateResult by Updates.lastResult.collectAsStateWithLifecycle()
    val installing by Updates.installing.collectAsStateWithLifecycle()
    val byHand by Updates.byHand.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val prefs = remember { Prefs(ctx) }

    // What was said before is over. Otherwise each would wait for its turn, 4 seconds long.
    fun say(msg: String) = scope.launch {
        snackbar.currentSnackbarData?.dismiss()
        snackbar.showSnackbar(msg)
    }

    // On a phone on its side, the keyboard leaves about as much room as the bar takes.
    val cramped = WindowInsets.isImeVisible && LocalConfiguration.current.screenHeightDp < 480
    Scaffold(
        topBar = {
            if (!cramped) TopAppBar(
                title = { Text(stringResource(R.string.app_name), fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                actions = {
                    StatusChip(status, prefs.deviceName)
                    IconButton(onClick = onSettings) { Icon(Icons.Outlined.Settings, stringResource(R.string.settings)) }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        snackbarHost = { SnackbarHost(snackbar, Modifier.windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Bottom))) },
        contentWindowInsets = aboveAndBeside(),
    ) { pad ->
        var search by rememberSaveable { mutableStateOf("") }
        val list = rememberLazyListState()
        // The keyboard leaves no room below the field, so what is found has to move up.
        LaunchedEffect(search) {
            if (search.isNotEmpty()) list.layoutInfo.visibleItemsInfo.find { it.key == "search" }?.let { list.animateScrollBy(it.offset.toFloat()) }
        }
        // Without the field there is nothing to see of it, and it would hide clips once the field is back.
        val searchable = status.items.size > MANY
        LaunchedEffect(searchable) { if (!searchable) search = "" }
        LazyColumn(
            Modifier.fillMaxSize().padding(pad).imePadding(), list,
            contentPadding = androidx.compose.foundation.layout.PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = 32.dp - GAP + barBelow()),
        ) {
            // The earlier clips are items of their own, so that only those on screen are built. They
            // lie against each other, which is why the space between the others is not the list's.
            fun part(key: String? = null, content: @Composable () -> Unit) = item(key) { Box(Modifier.padding(bottom = GAP)) { content() } }
            if (status.conn == Conn.Unauthorized) part {
                Notice(stringResource(R.string.unauth_title), stringResource(R.string.unauth_body), stringResource(R.string.pair_again), onAction = onPairAgain)
            }
            update?.let { u ->
                part {
                    val body = updateResult ?: stringResource(if (byHand) R.string.update_body_by_hand else R.string.update_body)
                    Notice(stringResource(R.string.update_title, u.version), body, updateAction(installing, byHand), enabled = installing == null) { Updates.install(ctx) }
                }
            }
            part { SetupHints(onSettings) }
            part { Composer(typed, onSent = { say(it) }) }
            val items = status.items
            if (items.isEmpty() && (status.conn == Conn.Connecting || status.conn == Conn.Idle)) {
                part {
                    Row(Modifier.fillMaxWidth().padding(vertical = 48.dp), horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
                        CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                        Spacer(Modifier.width(10.dp))
                        Text(stringResource(R.string.status_connecting), color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            } else if (items.isEmpty()) {
                part { EmptyState(status.conn) }
            } else {
                part { SectionTitle(stringResource(R.string.latest)) }
                part { LatestCard(items.first(), canPin = !prefs.hubPaired, ::say) }
                if (items.size > 1) {
                    part {
                        val hasUnpinned = items.drop(1).any { !it.pinned }
                        Row(verticalAlignment = Alignment.Bottom) {
                            Box(Modifier.weight(1f)) { SectionTitle(stringResource(R.string.recent)) }
                            // A hub keeps its own history. Large enough for a finger; the text stays level with the title.
                            val clear = stringResource(R.string.clear_recent)
                            val cleared = stringResource(R.string.cleared_recent)
                            if (!prefs.hubPaired && hasUnpinned) Box(
                                Modifier.clip(CircleShape).clickable(role = Role.Button) { search = ""; P2P.clearRecent(prefs); say(cleared) }
                                    .defaultMinSize(48.dp, 48.dp).padding(horizontal = 12.dp),
                                contentAlignment = Alignment.BottomCenter,
                            ) { Text(stringResource(R.string.clear), Modifier.semantics { contentDescription = clear }, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary) }
                        }
                    }
                    if (searchable) part("search") {
                        OutlinedTextField(
                            value = search, onValueChange = { search = it }, modifier = Modifier.fillMaxWidth(), singleLine = true, shape = CircleShape,
                            placeholder = { Text(stringResource(R.string.search_clips)) },
                            leadingIcon = { Icon(Icons.Outlined.Search, null) },
                            trailingIcon = { if (search.isNotEmpty()) IconButton(onClick = { search = "" }) { Icon(Icons.Outlined.Close, stringResource(R.string.clear_search)) } },
                        )
                    }
                    val found = items.drop(1).filter { !searchable || it.has(search.trim()) }
                    // A row stays what it is when others come and go, for TalkBack too. Two that are the same would end the app.
                    val keys = HashSet<String>().let { had -> found.mapIndexed { i, c -> if (had.add(c.sha256)) "clip ${c.sha256}" else "dup $i" } }
                    if (found.isEmpty()) part {
                        Text(
                            stringResource(R.string.nothing_found), Modifier.fillMaxWidth().padding(vertical = 24.dp).semantics { liveRegion = LiveRegionMode.Polite },
                            color = MaterialTheme.colorScheme.onSurfaceVariant, textAlign = androidx.compose.ui.text.style.TextAlign.Center,
                        )
                    } else items(found.size, key = { keys[it] }, contentType = { "clip" }) { i ->
                        // Together they look like one card.
                        val card = MaterialTheme.shapes.medium
                        val top = if (i == 0) card.topStart else ZeroCornerSize
                        val bottom = if (i == found.lastIndex) card.bottomStart else ZeroCornerSize
                        Surface(
                            Modifier.fillMaxWidth().padding(bottom = if (i == found.lastIndex) GAP else 0.dp),
                            shape = card.copy(top, top, bottom, bottom), color = MaterialTheme.colorScheme.surfaceContainerLowest,
                        ) {
                            Column {
                                if (i > 0) HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                                ClipRow(found[i], again = !prefs.hubPaired, scope, ::say)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun StatusChip(s: SyncStatus, me: String) {
    val dark = isSystemInDarkTheme()
    val others = s.peers.count { !(it.platform == PLATFORM && it.device == me) }
    val (color, label) = when (s.conn) {
        Conn.Connected -> (if (dark) OkGreenDark else OkGreenLight) to
            if (others == 0) stringResource(R.string.chip_connected) else pluralStringResource(R.plurals.chip_devices, others, others)
        Conn.Unauthorized -> MaterialTheme.colorScheme.error to stringResource(R.string.chip_signed_out)
        Conn.Offline -> MaterialTheme.colorScheme.error to stringResource(R.string.chip_offline)
        Conn.NoneOnline -> MaterialTheme.colorScheme.onSurfaceVariant to stringResource(R.string.none_online)
        Conn.Alone -> MaterialTheme.colorScheme.onSurfaceVariant to stringResource(R.string.no_others)
        else -> MaterialTheme.colorScheme.onSurfaceVariant to stringResource(R.string.chip_connecting)
    }
    Surface(shape = CircleShape, color = MaterialTheme.colorScheme.surfaceContainerLowest, modifier = Modifier.padding(end = 4.dp)) {
        Row(Modifier.padding(horizontal = 12.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.size(8.dp).clip(CircleShape).background(color))
            Spacer(Modifier.width(8.dp))
            Text(label, style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
    }
}

@Composable
private fun SectionTitle(text: String) {
    Text(
        text, style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(start = 4.dp, top = 8.dp).semantics { heading() },
    )
}

@Composable
private fun Notice(title: String, body: String, action: String, enabled: Boolean = true, onAction: () -> Unit) {
    Card(Modifier.fillMaxWidth(), colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.primaryContainer)) {
        Column(Modifier.padding(16.dp)) {
            Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
            Spacer(Modifier.height(4.dp))
            Text(body, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Spacer(Modifier.height(12.dp))
            Button(onClick = onAction, enabled = enabled) { Text(action) }
        }
    }
}

/** Asks for what background sync needs, one item at a time, and disappears once done. */
@Composable
private fun SetupHints(onSettings: () -> Unit) {
    val ctx = LocalContext.current
    val activity = LocalActivity.current
    var tick by remember { mutableIntStateOf(0) }
    var refusedOnceBefore by remember { mutableStateOf(false) }
    val notifLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        tick++
        // After two refusals Android no longer shows its question and answers no by itself.
        // What's left then is the switch in its own settings.
        if (!granted && !refusedOnceBefore && !refusedNotificationsOnce(activity)) {
            open(ctx, Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, ctx.packageName))
        }
    }
    LifecycleResumed { tick++ }
    @Suppress("UNUSED_EXPRESSION") tick
    val needsNotif = Build.VERSION.SDK_INT >= 33 && !Notifications.canPost(ctx)
    val prefs = remember { Prefs(ctx) }
    val tailscaleOff = tailscaleOff(prefs)
    val needsBattery = !ctx.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(ctx.packageName)
    when {
        // Without it, nothing is synced. The others can wait.
        tailscaleOff -> TailscaleOffNotice()
        needsNotif -> Notice(stringResource(R.string.hint_notif_title), stringResource(R.string.hint_notif_body), stringResource(R.string.allow)) {
            refusedOnceBefore = refusedNotificationsOnce(activity)
            notifLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        needsBattery -> Notice(stringResource(R.string.hint_battery_title), stringResource(R.string.hint_battery_body), stringResource(R.string.allow)) {
            requestBatteryExemption(ctx)
        }
        !prefs.sawStartup && prefs.needsTailscale -> Notice(stringResource(R.string.hint_startup_title), stringResource(R.string.hint_startup_body), stringResource(R.string.hint_startup_show)) {
            prefs.sawStartup = true
            onSettings()
        }
    }
}

/** Whether syncing waits for Tailscale to be turned on. Looks again every other second while on screen. */
@Composable
private fun tailscaleOff(prefs: Prefs): Boolean {
    val owner = androidx.lifecycle.compose.LocalLifecycleOwner.current
    val off by produceState(false, owner) {
        owner.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            while (true) {
                value = withContext(Dispatchers.IO) { prefs.needsTailscale && P2P.tailscaleIp() == null }
                delay(2_000)
            }
        }
    }
    return off
}

@Composable
private fun TailscaleOffNotice() {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val installed = Tailscale.installed(ctx)
    var turningOn by remember { mutableStateOf(false) }
    Notice(
        stringResource(if (installed) R.string.ts_off_title else R.string.ts_missing_title),
        stringResource(R.string.ts_off_body),
        stringResource(if (!installed) R.string.ts_get else if (turningOn) R.string.ts_turning_on else R.string.ts_turn_on),
        enabled = !turningOn,
    ) {
        if (!installed) open(ctx, Tailscale.screen(ctx))
        else scope.launch {
            turningOn = true
            try {
                Tailscale.connect(ctx)
                // Signed out, or never allowed to connect: only its own screen can help. This ends
                // with the notice, which goes away once Tailscale is on.
                delay(5_000)
                open(ctx, Tailscale.screen(ctx))
            } finally {
                turningOn = false
            }
        }
    }
}

/** True between the first refusal of notifications and the second: Android will ask once more. */
private fun refusedNotificationsOnce(activity: Activity?): Boolean =
    Build.VERSION.SDK_INT >= 33 && activity?.shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS) == true

@SuppressLint("BatteryLife")
fun requestBatteryExemption(ctx: Context) {
    // Not every Android has the question itself; they all have the list of apps.
    if (!open(ctx, Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${ctx.packageName}")))) {
        open(ctx, Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
    }
}

/** Opens another app's screen. False if this phone has none for it. */
private fun open(ctx: Context, intent: Intent): Boolean = try {
    ctx.startActivity(intent)
    true
} catch (_: ActivityNotFoundException) {
    false
}

@Composable
private fun LifecycleResumed(onResume: () -> Unit) {
    val owner = androidx.lifecycle.compose.LocalLifecycleOwner.current
    androidx.compose.runtime.DisposableEffect(owner) {
        val obs = androidx.lifecycle.LifecycleEventObserver { _, e -> if (e == androidx.lifecycle.Lifecycle.Event.ON_RESUME) onResume() }
        owner.lifecycle.addObserver(obs)
        onDispose { owner.lifecycle.removeObserver(obs) }
    }
}

@Composable
private fun Composer(typed: MutableState<String>, onSent: (String) -> Unit) {
    val ctx = LocalContext.current
    val res = LocalResources.current
    val scope = rememberCoroutineScope()
    var text by typed
    var sending by remember { mutableStateOf(false) }

    fun finish(r: Outgoing.Result, clearText: Boolean) {
        sending = false
        if ((r.error == null || r.later) && clearText) text = ""
        onSent(r.error ?: res.getQuantityString(R.plurals.sent_items, r.sent, r.sent))
    }

    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isEmpty()) return@rememberLauncherForActivityResult
        sending = true
        scope.launch { finish(withContext(Dispatchers.IO) { Outgoing.sendUris(ctx, uris) }, false) }
    }

    fun sendText() {
        val t = text.trim()
        if (t.isEmpty() || sending) return
        sending = true
        scope.launch { finish(withContext(Dispatchers.IO) { Outgoing.sendText(ctx, t) }, true) }
    }

    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLowest)) {
        Column(Modifier.padding(12.dp)) {
            OutlinedTextField(
                value = text, onValueChange = { text = it },
                placeholder = { Text(stringResource(R.string.composer_hint)) },
                minLines = 2, maxLines = 6,
                modifier = Modifier.fillMaxWidth(),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Default),
                keyboardActions = KeyboardActions(),
            )
            Spacer(Modifier.height(8.dp))
            // With large letters, not all of it fits in one line.
            FlowRow(itemVerticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = {
                    sending = true
                    Outgoing.sendClipboard(ctx) { msg -> scope.launch { sending = false; onSent(msg) } }
                }, enabled = !sending) {
                    Icon(Icons.Outlined.ContentPaste, null, Modifier.size(18.dp))
                    Spacer(Modifier.width(6.dp))
                    Text(stringResource(R.string.send_clipboard))
                }
                TextButton(onClick = { picker.launch(arrayOf("*/*")) }, enabled = !sending) {
                    Icon(Icons.Outlined.AttachFile, null, Modifier.size(18.dp))
                    Spacer(Modifier.width(6.dp))
                    Text(stringResource(R.string.add_files))
                }
                Box(Modifier.weight(1f), contentAlignment = Alignment.CenterEnd) {
                    val sendingDesc = stringResource(R.string.sending)
                    if (sending) CircularProgressIndicator(
                        Modifier.padding(end = 4.dp).size(20.dp).semantics { contentDescription = sendingDesc },
                        strokeWidth = 2.dp,
                    )
                    else Button(onClick = ::sendText, enabled = text.isNotBlank()) { Text(stringResource(R.string.send), maxLines = 1, softWrap = false) }
                }
            }
        }
    }
}

@Composable
private fun EmptyState(conn: Conn) {
    Column(Modifier.fillMaxWidth().padding(vertical = 48.dp, horizontal = 24.dp), horizontalAlignment = Alignment.CenterHorizontally) {
        val (title, body) = when (conn) {
            Conn.Offline -> R.string.empty_offline_title to R.string.empty_offline_body
            Conn.NoneOnline, Conn.Alone -> R.string.empty_title to R.string.empty_none_online
            else -> R.string.empty_title to R.string.empty_body
        }
        Text(
            stringResource(title),
            style = MaterialTheme.typography.titleMedium,
        )
        Spacer(Modifier.height(6.dp))
        Text(
            stringResource(body),
            style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = androidx.compose.ui.text.style.TextAlign.Center,
        )
    }
}

// ---------------------------------------------------------------------------- clips

/** Copies a clip's text and says so. */
private fun copyText(ctx: Context, clip: Clip, say: (String) -> Unit) {
    val ok = Incoming.setText(ctx, clip.text.orEmpty(), clip.html)
    say(ctx.getString(if (ok) R.string.copied else R.string.copy_too_long))
}

/**
 * Puts an earlier clip on this phone's clipboard, and makes it the newest one on every device,
 * as if it had been copied again now.
 */
private suspend fun copyAgain(ctx: Context, clip: Clip, say: (String) -> Unit) {
    val prefs = Prefs(ctx)
    if (clip.isText) {
        val ok = Incoming.setText(ctx, clip.text.orEmpty(), clip.html)
        say(ctx.getString(if (ok) R.string.copied else R.string.copy_too_long))
        if (ok) withContext(Dispatchers.IO) { P2P.sendAgain(prefs, clip) }
        return
    }
    // Other apps can only paste a file they can open, and Downloads is where they can.
    val uris = save(ctx, clip, say) ?: return
    val data = withContext(Dispatchers.IO) { Incoming.clipData(ctx, clip.title, uris) }
    // Taken off the list meanwhile, it isn't wanted any more, here or on another device.
    if (!P2P.has(clip)) return
    Incoming.setClipboard(ctx, data)
    say(ctx.getString(R.string.copied))
    // The copy kept for other devices may be gone while the one in Downloads is still there, as it was or edited.
    withContext(Dispatchers.IO) {
        val reached = P2P.sendAgain(prefs, clip, Outgoing.sources(ctx, uris)) ?: (P2P.has(clip) && Outgoing.sendUris(ctx, uris, again = clip.sha256).error == null)
        // Only then does the Clipboard button have nothing left to send.
        if (reached) prefs.lastReceivedUri = uris.joinToString("\n")
    }
}

/** Pins a text in the list, or takes it off, and says so. */
private suspend fun pin(ctx: Context, clip: Clip, say: (String) -> Unit) {
    val done = withContext(Dispatchers.IO) { P2P.pin(Prefs(ctx), clip, !clip.pinned) }
    say(ctx.getString(if (!done) R.string.cant_pin else if (clip.pinned) R.string.unpinned else R.string.pinned))
}

/** Takes a clip off the list, and says so. */
private suspend fun remove(ctx: Context, clip: Clip, say: (String) -> Unit) {
    if (withContext(Dispatchers.IO) { P2P.remove(Prefs(ctx), clip) }) say(ctx.getString(R.string.removed))
}

/** The files that are being saved, by SHA-256. A second tap must not fetch one twice. */
private val saving = java.util.concurrent.ConcurrentHashMap.newKeySet<String>()

/** Saves an image or file into Download/TailClip, or says why it can't be had. */
private suspend fun save(ctx: Context, clip: Clip, say: (String) -> Unit): List<Uri>? {
    // It is kept twice while it is on its way to Downloads.
    val room = !clip.isLarge || withContext(Dispatchers.IO) { Incoming.saved(ctx, clip) != null || ctx.cacheDir.usableSpace > 2 * clip.size }
    if (!room) { say(ctx.getString(R.string.err_no_room)); return null }
    if (!saving.add(clip.sha256)) { say(ctx.getString(R.string.on_its_way)); return null }
    var why: Throwable? = null
    val uris = withContext(Dispatchers.IO) {
        try {
            (Prefs(ctx).hub() ?: P2P.source(clip))?.let { runCatching { Incoming.saveToDownloads(ctx, clip, it) }.onFailure { e -> why = e }.getOrNull() }.also {
                if (it != null) P2P.saved(Prefs(ctx), clip)
                // Nobody waits in front of the screen for minutes.
                if (it != null && clip.isLarge && !inFront()) Incoming.notifySaved(ctx, clip, it)
            }
        } finally {
            saving.remove(clip.sha256)
        }
    }
    if (uris == null && (Prefs(ctx).hubPaired || P2P.has(clip))) say(if (why?.let(Incoming::isFull) == true) ctx.getString(R.string.err_no_room) else whyMissing(ctx))
    return uris
}

private fun inFront(): Boolean =
    ActivityManager.RunningAppProcessInfo().also(ActivityManager::getMyMemoryState).importance == ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND

/** Why an image or file couldn't be had. */
private fun whyMissing(ctx: Context) =
    ctx.getString(if (!Prefs(ctx).hubPaired && P2P.anyoneOnline) R.string.err_file_gone else R.string.err_offline)

/** Saves a file clip into Download/TailClip and opens it. */
private suspend fun saveAndOpen(ctx: Context, clip: Clip, say: (String) -> Unit) {
    val uris = save(ctx, clip, say) ?: return
    say(ctx.getString(R.string.saved_to_downloads))
    try {
        ctx.startActivity(Incoming.viewer(ctx, clip, uris))
    } catch (_: Exception) {
    }
}

private fun openLink(ctx: Context, link: String, say: (String) -> Unit) {
    // A browser only listens for a lower-case http or https.
    val intent = Intent(Intent.ACTION_VIEW, Uri.parse(link).normalizeScheme()).addCategory(Intent.CATEGORY_BROWSABLE)
    if (!open(ctx, intent)) say(ctx.getString(R.string.no_browser))
}

@Composable
private fun clipIcon(clip: Clip): ImageVector = when {
    clip.isText -> Icons.AutoMirrored.Outlined.Notes
    clip.items == 1 -> Icons.Outlined.Folder
    clip.items > 1 -> Icons.Outlined.FileCopy
    else -> Icons.AutoMirrored.Outlined.InsertDriveFile
}

@Composable
// A row shows another clip once a new one arrives; the picture must not stay behind.
private fun Thumb(clip: Clip, size: Int) = key(clip.id) {
    val ctx = LocalContext.current
    val px = with(androidx.compose.ui.platform.LocalDensity.current) { size.dp.roundToPx() }
    val fetched by P2P.fetched.collectAsStateWithLifecycle()
    val bmp by produceState(Thumbs.cached(clip.id), clip.id, fetched) {
        if (value == null && clip.isImage) value = withContext(Dispatchers.IO) { Thumbs.load(ctx, clip, px) }
    }
    Box(
        Modifier.size(size.dp).clip(RoundedCornerShape(12.dp)).background(MaterialTheme.colorScheme.surfaceContainer),
        contentAlignment = Alignment.Center,
    ) {
        val b = bmp
        if (b != null) Image(b.asImageBitmap(), null, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
        else if (!clip.isText && !clip.isImage && clip.items == 0) Text(extOf(clip), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, fontWeight = FontWeight.SemiBold)
        else Icon(clipIcon(clip), null, tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

private fun extOf(clip: Clip): String =
    clip.filename?.substringAfterLast('.', "")?.takeIf { it.length in 1..5 }?.uppercase() ?: "FILE"

private val NOTHING = MutableStateFlow<Map<String, Int>>(emptyMap())

/** With `alone`, TalkBack stops here once. In a row that is one stop already, it is read with the rest. */
@Composable
private fun MetaLine(clip: Clip, alone: Boolean = true) {
    val ctx = LocalContext.current
    val arriving by (P2P.node?.arriving ?: NOTHING).collectAsStateWithLifecycle()
    val me = remember { Prefs(ctx) }
    // The time goes on while the clip stays the same.
    val owner = androidx.lifecycle.compose.LocalLifecycleOwner.current
    val time by produceState(relativeTime(ctx, clip.createdAt), clip.createdAt) {
        owner.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            while (true) { value = relativeTime(ctx, clip.createdAt); delay(20_000) }
        }
    }
    val from = if (Incoming.isMine(me, clip)) stringResource(R.string.this_phone) else clip.device
    val parts = buildList {
        if (!clip.isText) add(arriving[clip.sha256]?.let { stringResource(R.string.arriving, it, fmtSize(clip.size)) } ?: fmtSize(clip.size))
        add(time)
    }
    // A long name is shortened, not what comes after it.
    Row(if (alone) Modifier.semantics(mergeDescendants = true) {} else Modifier) {
        val (style, color) = MaterialTheme.typography.bodySmall to MaterialTheme.colorScheme.onSurfaceVariant
        Text(from, Modifier.weight(1f, fill = false), style = style, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Text(parts.joinToString("") { " · $it" }, style = style, color = color, maxLines = 1)
    }
}

@Composable
private fun LatestCard(clip: Clip, canPin: Boolean, say: (String) -> Unit) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    var truncated by remember(clip.id) { mutableStateOf(false) }
    var readingAll by remember(clip.id) { mutableStateOf(false) }
    val fullText = clip.text.orEmpty()
    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLowest)) {
        Column(Modifier.padding(16.dp)) {
            if (clip.isText) {
                // Laying out megabytes of text to show ten lines would freeze the screen.
                SelectionContainer {
                    Text(
                        fullText.take(2_000),
                        style = MaterialTheme.typography.bodyLarge.copy(fontSize = 17.sp, lineHeight = 25.sp),
                        maxLines = 10,
                        overflow = TextOverflow.Ellipsis,
                        onTextLayout = { truncated = it.hasVisualOverflow || fullText.length > 2_000 },
                    )
                }
                if (truncated) {
                    TextButton(onClick = { readingAll = true }, modifier = Modifier.padding(top = 2.dp)) {
                        Text(stringResource(R.string.show_all))
                    }
                }
            } else Row(verticalAlignment = Alignment.CenterVertically) {
                Thumb(clip, if (clip.isImage) 72 else 52)
                Spacer(Modifier.width(14.dp))
                Text(clip.title, style = MaterialTheme.typography.titleMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            Spacer(Modifier.height(10.dp))
            MetaLine(clip)
            Spacer(Modifier.height(10.dp))
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End, verticalAlignment = Alignment.CenterVertically) {
                if (clip.isText) {
                    if (canPin) {
                        FilledTonalIconButton(onClick = { scope.launch { pin(ctx, clip, say) } }) {
                            Icon(if (clip.pinned) Icons.Filled.PushPin else Icons.Outlined.PushPin, stringResource(if (clip.pinned) R.string.unpin else R.string.pin), Modifier.size(20.dp))
                        }
                        Spacer(Modifier.width(8.dp))
                    }
                    clip.link?.let { link ->
                        FilledTonalIconButton(onClick = { openLink(ctx, link, say) }) {
                            Icon(Icons.Outlined.OpenInNew, stringResource(R.string.open_link), Modifier.size(20.dp))
                        }
                        Spacer(Modifier.width(8.dp))
                    }
                    Button(onClick = { copyText(ctx, clip, say) }) {
                        Icon(Icons.Outlined.ContentCopy, null, Modifier.size(18.dp)); Spacer(Modifier.width(8.dp)); Text(stringResource(R.string.copy))
                    }
                } else {
                    if (canPin) {
                        FilledTonalIconButton(onClick = { scope.launch { copyAgain(ctx, clip, say) } }) {
                            Icon(Icons.Outlined.ContentCopy, stringResource(R.string.copy), Modifier.size(20.dp))
                        }
                        Spacer(Modifier.width(8.dp))
                    }
                    Button(onClick = { scope.launch { saveAndOpen(ctx, clip, say) } }) {
                        Icon(Icons.Outlined.FileDownload, null, Modifier.size(18.dp)); Spacer(Modifier.width(8.dp)); Text(stringResource(R.string.save))
                    }
                }
            }
        }
    }
    if (readingAll) {
        // In pieces, so that a clip of several MB can still be scrolled.
        val chunks = remember(clip.id) { inPieces(fullText) }
        AlertDialog(
            onDismissRequest = { readingAll = false },
            title = { Text(stringResource(R.string.latest)) },
            text = {
                SelectionContainer {
                    LazyColumn(Modifier.heightIn(max = 420.dp)) {
                        items(chunks.size) { i ->
                            Text(chunks[i], style = MaterialTheme.typography.bodyMedium)
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = { readingAll = false }) { Text(stringResource(R.string.close)) }
            },
            dismissButton = {
                TextButton(onClick = { copyText(ctx, clip, say) }) { Text(stringResource(R.string.copy)) }
            },
        )
    }
}

/**
 * An earlier clip. With `again`, copying it also makes it the newest on every device; a hub's history is only for this phone.
 * `scope` is the screen's: a file that is being saved must still open after its row was scrolled away.
 */
@Composable
private fun ClipRow(clip: Clip, again: Boolean, scope: CoroutineScope, say: (String) -> Unit) {
    val ctx = LocalContext.current
    val act: () -> Unit = {
        if (clip.isText && again) scope.launch { copyAgain(ctx, clip, say) }
        else if (clip.isText) copyText(ctx, clip, say)
        else scope.launch { saveAndOpen(ctx, clip, say) }
    }
    // Closed again when the row shows another clip: nobody should remove one they didn't hold.
    var menu by remember(clip.id) { mutableStateOf(false) }
    val pinLabel = stringResource(if (clip.pinned) R.string.unpin else R.string.pin)
    val removeLabel = stringResource(R.string.remove_clip)
    val pinnedState = stringResource(R.string.pinned_state)
    Row(
        Modifier.fillMaxWidth().semantics {
            if (clip.pinned) stateDescription = pinnedState
            if (again) {
                customActions = buildList {
                    if (clip.isText) add(CustomAccessibilityAction(pinLabel) { scope.launch { pin(ctx, clip, say) }; true })
                    if (!clip.pinned) add(CustomAccessibilityAction(removeLabel) { scope.launch { remove(ctx, clip, say) }; true })
                }
            }
        }.combinedClickable(
            onClick = act, onClickLabel = stringResource(if (clip.isText) R.string.copy else R.string.save),
            onLongClickLabel = if (again) stringResource(R.string.more) else null,
            onLongClick = if (again) { { menu = true } } else null,
        ).padding(horizontal = 14.dp, vertical = 10.dp).heightIn(min = 52.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Thumb(clip, 44)
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            Text(
                if (clip.isText) clip.text.orEmpty().take(500).trim().replace('\n', ' ') else clip.title,
                style = MaterialTheme.typography.bodyLarge, maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
            MetaLine(clip, alone = false)
        }
        clip.link?.let { link ->
            IconButton(onClick = { openLink(ctx, link, say) }) {
                Icon(Icons.Outlined.OpenInNew, stringResource(R.string.open_link), tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(20.dp))
            }
        }
        if (clip.pinned) IconButton(onClick = { scope.launch { pin(ctx, clip, say) } }) {
            Icon(Icons.Filled.PushPin, stringResource(R.string.unpin), tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(20.dp))
        }
        if (again && !clip.isText) IconButton(onClick = { scope.launch { copyAgain(ctx, clip, say) } }) {
            Icon(Icons.Outlined.ContentCopy, stringResource(R.string.copy), tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(20.dp))
        }
        Icon(
            if (clip.isText) Icons.Outlined.ContentCopy else Icons.Outlined.FileDownload, null,
            tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(start = 8.dp).size(20.dp),
        )
        DropdownMenu(menu, onDismissRequest = { menu = false }, offset = DpOffset(14.dp, 0.dp)) {
            if (clip.isText) DropdownMenuItem(
                text = { Text(stringResource(if (clip.pinned) R.string.unpin else R.string.pin)) },
                leadingIcon = { Icon(Icons.Outlined.PushPin, null) },
                onClick = { menu = false; scope.launch { pin(ctx, clip, say) } },
            )
            if (!clip.pinned) DropdownMenuItem(
                text = { Text(stringResource(R.string.remove_clip)) },
                leadingIcon = { Icon(Icons.Outlined.Delete, null) },
                onClick = { menu = false; scope.launch { remove(ctx, clip, say) } },
            )
        }
    }
}

fun fmtSize(n: Long): String {
    val units = listOf("B", "KB", "MB", "GB")
    var v = n.toDouble()
    var i = 0
    // As the computers count, and Android itself.
    while (v >= 1000 && i < units.size - 1) { v /= 1000; i++ }
    return if (i > 0 && v < 10) String.format(java.util.Locale.getDefault(), "%.1f %s", v, units[i]) else "${v.toLong()} ${units[i]}"
}

fun relativeTime(ctx: Context, iso: String): String {
    val t = runCatching { OffsetDateTime.parse(iso).toInstant() }.getOrNull() ?: return ""
    val secs = ChronoUnit.SECONDS.between(t, Instant.now())
    val zone = ZoneId.systemDefault()
    val days = ChronoUnit.DAYS.between(t.atZone(zone).toLocalDate(), Instant.now().atZone(zone).toLocalDate())
    val time = DateFormat.getTimeInstance(DateFormat.SHORT).format(Date.from(t))
    return when {
        secs < 45 -> ctx.getString(R.string.just_now)
        secs < 3600 -> ctx.getString(R.string.min_ago, (secs / 60).coerceAtLeast(1))
        days == 0L -> time
        days == 1L -> ctx.getString(R.string.yesterday_at, time)
        else -> DateFormat.getDateInstance(DateFormat.MEDIUM).format(Date.from(t))
    }
}

// ---------------------------------------------------------------------------- settings

/** The name to save for this phone, or null if there is nothing new to save. */
fun newName(typed: String, now: String): String? = typed.trim().takeIf { it.isNotEmpty() && it != now }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SettingsScreen(onBack: () -> Unit, onUnpaired: () -> Unit) {
    val ctx = LocalContext.current
    val res = LocalResources.current
    val prefs = remember { Prefs(ctx) }
    var name by remember { mutableStateOf(prefs.deviceName) }
    var autoCopy by remember { mutableStateOf(prefs.autoCopy) }
    var onMobile by remember { mutableStateOf(prefs.downloadOnMobile) }
    var autoUpdate by remember { mutableStateOf(prefs.autoUpdate) }
    val checking by Updates.checking.collectAsStateWithLifecycle()
    val result by Updates.lastResult.collectAsStateWithLifecycle()
    val update by Updates.available.collectAsStateWithLifecycle()
    val installing by Updates.installing.collectAsStateWithLifecycle()
    val byHand by Updates.byHand.collectAsStateWithLifecycle()
    // Android only tells when it is asked to add it.
    var tileAdded by remember { mutableStateOf(false) }
    var tick by remember { mutableIntStateOf(0) }
    LifecycleResumed { tick++ }

    fun saveName(leaving: Boolean = false) {
        newName(name, prefs.deviceName)?.let { prefs.deviceName = it; SyncService.start(ctx, reconnect = true) }
        // Emptied, it waits: the new name may be copied from another app.
        if (!leaving) name = prefs.deviceName
    }
    // Android can end the app from here on, and a change to dark mode starts the screen over.
    LifecycleEventEffect(Lifecycle.Event.ON_PAUSE) { saveName(leaving = true) }
    BackHandler { saveName(); onBack() }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.settings)) },
                navigationIcon = { IconButton(onClick = { saveName(); onBack() }) { Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.back)) } },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        contentWindowInsets = aboveAndBeside(),
    ) { pad ->
        Column(Modifier.fillMaxSize().padding(pad).imePadding().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp).padding(bottom = barBelow())) {
            Group(stringResource(R.string.set_this_phone)) {
                Column(Modifier.padding(16.dp)) {
                    OutlinedTextField(
                        value = name, onValueChange = { name = it.take(60) },
                        label = { Text(stringResource(R.string.set_name)) },
                        supportingText = { Text(stringResource(R.string.set_name_help)) },
                        singleLine = true, modifier = Modifier.fillMaxWidth(),
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                        keyboardActions = KeyboardActions(onDone = { saveName() }),
                    )
                }
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                SwitchRow(stringResource(R.string.set_autocopy), stringResource(R.string.set_autocopy_help), autoCopy) { autoCopy = it; prefs.autoCopy = it }
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                SwitchRow(stringResource(R.string.set_mobile), stringResource(R.string.set_mobile_help), onMobile) { onMobile = it; prefs.downloadOnMobile = it }
            }
            @Suppress("UNUSED_EXPRESSION") tick
            Group(stringResource(R.string.set_background)) {
                val exempt = ctx.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(ctx.packageName)
                ActionRow(
                    stringResource(R.string.set_battery),
                    stringResource(if (exempt) R.string.set_battery_ok else R.string.set_battery_help),
                    if (exempt) null else stringResource(R.string.allow),
                ) { requestBatteryExemption(ctx) }
                if (Build.VERSION.SDK_INT >= 33) {
                    HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                    ActionRow(
                        stringResource(R.string.set_tile), stringResource(if (tileAdded) R.string.set_tile_ok else R.string.set_tile_help),
                        if (tileAdded) null else stringResource(R.string.add), live = tileAdded,
                    ) {
                        ctx.getSystemService(StatusBarManager::class.java).requestAddTileService(
                            ComponentName(ctx, SendTileService::class.java), res.getString(R.string.tile_label),
                            Icon.createWithResource(ctx, R.drawable.ic_notification), ContextCompat.getMainExecutor(ctx),
                        ) { if (it == StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_ADDED || it == StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_ALREADY_ADDED) tileAdded = true }
                    }
                }
            }
            if (prefs.needsTailscale) Group(stringResource(R.string.set_startup)) { StartupSettings(prefs) }
            Group(stringResource(R.string.set_p2p)) { P2PSettings(onUnpaired) }
            Group(stringResource(R.string.set_hub)) {
                var unpairingHub by remember { mutableStateOf(false) }
                if (prefs.hubPaired) {
                    ActionRow(prefs.hubUrl.orEmpty().removePrefix("http://"), stringResource(R.string.set_hub_help), stringResource(R.string.set_unpair)) {
                        unpairingHub = true
                    }
                } else {
                    HubPairRow(onPaired = { tick++ })
                }
                if (unpairingHub) AlertDialog(
                    onDismissRequest = { unpairingHub = false },
                    title = { Text(stringResource(R.string.hub_unpair_title)) },
                    text = { Text(stringResource(R.string.hub_unpair_body)) },
                    confirmButton = {
                        TextButton(onClick = {
                            unpairingHub = false
                            SyncService.stop(ctx)
                            prefs.unpairHub()
                            Thumbs.clear()
                            if (prefs.paired) { SyncService.start(ctx); tick++ } else onUnpaired()
                        }) { Text(stringResource(R.string.set_unpair)) }
                    },
                    dismissButton = { TextButton(onClick = { unpairingHub = false }) { Text(stringResource(android.R.string.cancel)) } },
                )
            }
            Group(stringResource(R.string.set_about)) {
                ActionRow(
                    stringResource(R.string.version, BuildConfig.VERSION_NAME),
                    when {
                        checking -> stringResource(R.string.checking)
                        update != null -> result ?: stringResource(R.string.update_title, update!!.version)
                        else -> result ?: stringResource(R.string.set_about_help)
                    },
                    if (update != null) updateAction(installing, byHand) else stringResource(R.string.check),
                    live = checking || result != null, enabled = !checking && installing == null,
                ) { if (update != null) Updates.install(ctx) else Updates.check(ctx, force = true) }
                if (Updates.CAN_BE_ALONE) {
                    HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                    SwitchRow(stringResource(R.string.set_auto_update), stringResource(R.string.set_auto_update_help), autoUpdate) { autoUpdate = it; prefs.autoUpdate = it }
                }
                HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                Row(
                    Modifier.fillMaxWidth().clickable { open(ctx, Intent(Intent.ACTION_VIEW, Uri.parse("https://github.com/Bruno-Alumn/TailClip"))) }.padding(16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(stringResource(R.string.set_source), Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
                    Icon(Icons.Outlined.OpenInNew, null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(20.dp))
                }
            }
            Spacer(Modifier.height(32.dp))
        }
    }
}

/** A long text in pieces that end where a line does, or else between two words, and never inside a character. */
internal fun inPieces(text: String, most: Int = 4_000): List<String> = buildList {
    var at = 0
    while (at < text.length) {
        val end = minOf(at + most, text.length)
        if (end == text.length) { add(text.substring(at)); break }
        val line = text.lastIndexOf('\n', end - 1)
        if (line >= at) { add(text.substring(at, line)); at = line + 1; continue }
        val space = text.lastIndexOf(' ', end - 1)
        val cut = if (space > at) space + 1 else if (text[end - 1].isHighSurrogate() && end - 1 > at) end - 1 else end
        add(text.substring(at, cut))
        at = cut
    }
}

/** Pairs with a hub while already in a peer group, so both run side by side until 1.0. */
@Composable
private fun HubPairRow(onPaired: () -> Unit) {
    val ctx = LocalContext.current
    val res = LocalResources.current
    val scope = rememberCoroutineScope()
    var note by remember { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }
    var pasting by remember { mutableStateOf(false) }
    var link by remember { mutableStateOf("") }

    fun pair(raw: String?) {
        val parsed = raw?.let { Hub.parsePairing(it) }
        if (parsed == null) { note = res.getString(R.string.pair_not_a_link); return }
        val (url, token) = parsed
        busy = true
        note = res.getString(R.string.pair_checking)
        scope.launch {
            val prefs = Prefs(ctx)
            val r = withContext(Dispatchers.IO) { runCatching { Hub(url, token, prefs.deviceName).let { it.info(); it.history().firstOrNull()?.sha256 } } }
            busy = false
            r.onSuccess { head ->
                prefs.hubUrl = url; prefs.token = token; prefs.lastSha = head ?: ""
                SyncService.stop(ctx); SyncService.start(ctx)
                note = res.getString(R.string.set_hub_paired)
                onPaired()
            }.onFailure { e ->
                note = if (e is HubError && e.status == 401) res.getString(R.string.pair_bad_token)
                else res.getString(R.string.pair_unreachable, url.removePrefix("http://"))
            }
        }
    }

    ActionRow(
        stringResource(R.string.set_no_hub),
        note ?: stringResource(R.string.set_no_hub_help),
        stringResource(R.string.pair_scan_short),
        live = note != null,
        enabled = !busy,
    ) {
        val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
        GmsBarcodeScanning.getClient(ctx, options).startScan()
            .addOnSuccessListener { pair(it.rawValue) }
            .addOnFailureListener { note = res.getString(R.string.pair_scan_failed) }
    }
    Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, bottom = 12.dp), horizontalArrangement = Arrangement.End) {
        TextButton(onClick = { link = ""; pasting = true }, enabled = !busy) { Text(stringResource(R.string.pair_paste_link)) }
    }
    if (pasting) AlertDialog(
        onDismissRequest = { pasting = false },
        title = { Text(stringResource(R.string.hub_link_label)) },
        text = {
            OutlinedTextField(
                value = link, onValueChange = { link = it },
                placeholder = { Text("http://100.x.y.z:8787/?token=…") },
                singleLine = true, modifier = Modifier.fillMaxWidth(),
                keyboardOptions = KeyboardOptions(keyboardType = androidx.compose.ui.text.input.KeyboardType.Uri, imeAction = ImeAction.Go),
                keyboardActions = KeyboardActions(onGo = { if (link.isNotBlank()) { pasting = false; pair(link) } }),
            )
        },
        confirmButton = {
            TextButton(onClick = { pasting = false; pair(link) }, enabled = link.isNotBlank()) { Text(stringResource(R.string.pair_connect)) }
        },
        dismissButton = { TextButton(onClick = { pasting = false }) { Text(stringResource(android.R.string.cancel)) } },
    )
}

/** The phone's group: join it with the code from Add a Device on a computer, see who's reachable. */
@Composable
private fun P2PSettings(onUnpaired: () -> Unit) {
    val ctx = LocalContext.current
    val res = LocalResources.current
    val prefs = remember { Prefs(ctx) }
    var joined by remember { mutableStateOf(prefs.p2pKey != null) }
    var leaving by remember { mutableStateOf(false) }
    var pasting by remember { mutableStateOf(false) }
    var inviteText by remember { mutableStateOf("") }
    var note by remember { mutableStateOf<String?>(null) }
    val node = P2P.node
    val peers by (node?.peers ?: kotlinx.coroutines.flow.MutableStateFlow(emptyMap())).collectAsStateWithLifecycle()

    fun joinWith(raw: String?) {
        val invite = raw?.let { PeerNode.parseInvite(it) }
        if (invite == null) { note = res.getString(R.string.p2p_bad_invite); return }
        prefs.p2pKey = invite.first
        prefs.p2pSeed = invite.second
        joined = true
        note = null
        Thread { P2P.start(ctx) }.start()
    }

    if (!joined) {
        ActionRow(stringResource(R.string.p2p_title), note ?: stringResource(R.string.p2p_help), stringResource(R.string.p2p_join), live = note != null) {
            val options = GmsBarcodeScannerOptions.Builder().setBarcodeFormats(Barcode.FORMAT_QR_CODE).build()
            GmsBarcodeScanning.getClient(ctx, options).startScan()
                .addOnSuccessListener { joinWith(it.rawValue) }
                .addOnFailureListener { note = res.getString(R.string.pair_scan_failed) }
        }
        Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, bottom = 12.dp), horizontalArrangement = Arrangement.End) {
            TextButton(onClick = { inviteText = ""; pasting = true }) { Text(stringResource(R.string.pair_paste_link)) }
        }
        if (pasting) AlertDialog(
            onDismissRequest = { pasting = false },
            title = { Text(stringResource(R.string.pair_link_label)) },
            text = {
                OutlinedTextField(
                    value = inviteText, onValueChange = { inviteText = it },
                    placeholder = { Text("tailclip://join?…") },
                    singleLine = true, modifier = Modifier.fillMaxWidth(),
                    keyboardOptions = KeyboardOptions(keyboardType = androidx.compose.ui.text.input.KeyboardType.Uri, imeAction = ImeAction.Go),
                    keyboardActions = KeyboardActions(onGo = { if (inviteText.isNotBlank()) { pasting = false; joinWith(inviteText) } }),
                )
            },
            confirmButton = {
                TextButton(onClick = { pasting = false; joinWith(inviteText) }, enabled = inviteText.isNotBlank()) { Text(stringResource(R.string.p2p_join)) }
            },
            dismissButton = { TextButton(onClick = { pasting = false }) { Text(stringResource(android.R.string.cancel)) } },
        )
    } else {
        val online = peers.values.count { it.online }
        ActionRow(
            stringResource(R.string.p2p_title),
            when {
                tailscaleOff(prefs) -> stringResource(if (Tailscale.installed(ctx)) R.string.p2p_no_tailscale else R.string.p2p_missing_tailscale)
                peers.isEmpty() -> stringResource(R.string.none_online)
                else -> pluralStringResource(R.plurals.p2p_peers, peers.size, online, peers.size)
            },
            stringResource(R.string.p2p_leave),
        ) { leaving = true }
        for (p in peers.values.sortedBy { it.info.name.lowercase() }) {
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            DeviceRow(p) { node?.remove(p.info.id) }
        }
        if (peers.values.any { !it.online }) Text(
            stringResource(R.string.p2p_remove_help),
            Modifier.padding(start = 16.dp, end = 16.dp, bottom = 16.dp),
            style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    if (leaving) AlertDialog(
        onDismissRequest = { leaving = false },
        title = { Text(stringResource(R.string.p2p_leave_title)) },
        text = { Text(stringResource(R.string.p2p_leave_body)) },
        confirmButton = {
            TextButton(onClick = {
                leaving = false
                P2P.leave(ctx, prefs)
                joined = false
                if (!prefs.paired) { SyncService.stop(ctx); onUnpaired() }
            }) { Text(stringResource(R.string.p2p_leave)) }
        },
        dismissButton = { TextButton(onClick = { leaving = false }) { Text(stringResource(android.R.string.cancel)) } },
    )
}

/** One of the other devices in the group. One that is away can be taken off the list. */
@Composable
private fun DeviceRow(p: PeerNode.Peer, onRemove: () -> Unit) {
    val kind = when (p.info.platform) { "macos" -> "Mac"; "windows" -> "Windows"; "linux" -> "Linux"; PLATFORM -> "Android"; else -> "" }
    val state = stringResource(if (p.online) R.string.p2p_online else R.string.chip_offline)
    val remove = stringResource(R.string.p2p_remove_named, p.info.name)
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).semantics(mergeDescendants = true) {}) {
            Text(p.info.name, style = MaterialTheme.typography.bodyLarge)
            Text(
                listOf(state, kind, p.info.version).filter { it.isNotEmpty() }.joinToString(" · "),
                style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (!p.online) TextButton(onClick = onRemove, Modifier.semantics { contentDescription = remove }) { Text(stringResource(R.string.p2p_remove)) }
    }
}

/** What gets TailClip and Tailscale running after a restart, and keeps them so. */
@Composable
private fun StartupSettings(prefs: Prefs) {
    val ctx = LocalContext.current
    var turnOn by remember { mutableStateOf(prefs.startTailscale) }
    SwitchRow(stringResource(R.string.set_ts_start), stringResource(R.string.set_ts_start_help), turnOn) { turnOn = it; prefs.startTailscale = it }
    HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
    ActionRow(stringResource(R.string.set_always_on), stringResource(R.string.set_always_on_help), stringResource(R.string.open)) {
        open(ctx, Intent(Settings.ACTION_VPN_SETTINGS))
    }
    val appInfo = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${ctx.packageName}"))
    val (title, help, page) = when (Maker.of()) {
        Maker.Oppo -> Triple(R.string.set_oppo, R.string.set_oppo_help, appInfo)
        Maker.Samsung -> Triple(R.string.set_samsung, R.string.set_samsung_help, Intent(Intent.ACTION_POWER_USAGE_SUMMARY))
        Maker.Other -> Triple(R.string.set_autostart, R.string.set_autostart_help, appInfo)
        Maker.None -> return
    }
    HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
    ActionRow(stringResource(title), stringResource(help), stringResource(R.string.open)) {
        if (!open(ctx, page)) open(ctx, appInfo)
    }
}

@Composable
private fun Group(title: String, content: @Composable () -> Unit) {
    SectionTitle(title)
    Spacer(Modifier.height(6.dp))
    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceContainerLowest)) { content() }
    Spacer(Modifier.height(12.dp))
}

@Composable
private fun SwitchRow(title: String, help: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    // The whole row is the switch, so TalkBack stops once and reads the title, the help and on or off together.
    Row(
        Modifier.fillMaxWidth().toggleable(value = checked, role = Role.Switch, onValueChange = onChange).padding(16.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(title, style = MaterialTheme.typography.bodyLarge)
            Text(help, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Spacer(Modifier.width(16.dp))
        Switch(checked = checked, onCheckedChange = null)
    }
}

@Composable
private fun ActionRow(title: String, help: String, action: String?, live: Boolean = false, enabled: Boolean = true, onAction: () -> Unit) {
    val words: @Composable (Modifier) -> Unit = { modifier ->
        Column(modifier) {
            Text(title, style = MaterialTheme.typography.bodyLarge)
            // `live`: it says what became of a tap, and TalkBack reads it out.
            Text(help, if (live) Modifier.semantics { liveRegion = LiveRegionMode.Polite } else Modifier, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
    // With large letters, a button beside them would leave room for two words in a line.
    if (action != null && androidx.compose.ui.platform.LocalDensity.current.fontScale >= 1.5f) Column(Modifier.fillMaxWidth().padding(16.dp)) {
        words(Modifier)
        Spacer(Modifier.height(8.dp))
        FilledTonalButton(onClick = onAction, enabled = enabled) { Text(action) }
    } else Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
        words(Modifier.weight(1f))
        if (action != null) {
            Spacer(Modifier.width(12.dp))
            FilledTonalButton(onClick = onAction, enabled = enabled) { Text(action) }
        }
    }
}
