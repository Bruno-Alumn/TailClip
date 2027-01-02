//! TailClip for Windows (and Linux): a tray app that syncs the clipboard peer to peer over
//! Tailscale, using tailclip-core. The UI is Slint (ui/app.slint).

#![cfg_attr(windows, windows_subsystem = "windows")]

mod clip;
#[cfg(not(windows))]
mod hypr;
#[cfg(not(windows))]
mod keys;
mod hub;
mod settings;
mod tray;
mod update;

use settings::{Settings, Source};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tailclip_core::{self as core, bundle, Clip, Event, GroupKey, Node};

slint::include_modules!();

pub const VERSION: &str = env!("TAILCLIP_VERSION");
pub const PLATFORM: &str = if cfg!(windows) { "windows" } else { "linux" };
/// What a recent clip says while its file is on its way.
const FETCHING: &str = "Fetching…";
/// The same for the latest one.
const COMING: &str = "Waiting for the device that has it";
/// Said about a clip that can't be pinned because so many are.
const PINS_FULL: &str = "You can pin up to 50 clips. Unpin one first.";
const NO_ROOM: &str = "Not enough space on this computer";
pub const REPO: &str = "Bruno-Alumn/TailClip";
/// Apps can write one copy in several steps. It's read once nothing has changed for this long.
const SETTLE: Duration = Duration::from_millis(50);
/// How long a clip from another device waits at most for a copy made here to be read, see
/// `Copies`. An app that hangs is given up on after 10 seconds.
const READ_FIRST: Duration = Duration::from_secs(15);
/// How often to look for devices that are away. Asking Tailscale starts a program on Windows.
const LOOK_EVERY: Duration = Duration::from_secs(if cfg!(windows) { 60 } else { 30 });

/// The clips before the newest one, for a tray menu: (what to show, the clip's SHA-256).
/// `update_tray` is called when they change; `App::copy_recent` copies one again and
/// `App::clear_recent` empties the list.
static IN_MENU: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// More than that would run off the screen.
const IN_MENU_AT_MOST: usize = 9;

#[cfg_attr(windows, allow(dead_code))]
pub fn recent_for_menu() -> Vec<(String, String)> {
    IN_MENU.lock().unwrap().clone()
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
    static SETTLING: slint::Timer = slint::Timer::default();
}

fn with_app(f: impl FnOnce(&Rc<App>)) {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        f(&app);
    }
}

/// Runs `f` on the UI thread with the app.
fn on_ui(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

struct App {
    rt: tokio::runtime::Runtime,
    flyout: Flyout,
    settings_win: SettingsWindow,
    welcome: WelcomeWindow,
    tray: RefCell<Option<tray::Handle>>,
    #[cfg(windows)]
    pause_item: RefCell<Option<tray_icon::menu::MenuItem>>,
    firewall_blocked: Cell<bool>,
    node: RefCell<Option<Arc<Node>>>,
    /// There is a key of a group, and it couldn't be read.
    key_unread: Cell<bool>,
    settings: RefCell<Settings>,
    /// SHA-256 of the last clip put on (or taken from) this clipboard, so nothing echoes.
    /// Held while writing to the clipboard, so an older clip never lands on a newer one.
    last_sha: Arc<Mutex<String>>,
    /// To the thread that reads what was copied here.
    copied: mpsc::Sender<CopiedHere>,
    /// What `CHANGES` said at the last change the UI thread has heard of.
    /// With when it was, as a clip's stamp, and what `clip::watch` said of it.
    heard: Cell<(u64, u64, bool)>,
    /// Where the recent clips' files are on this computer, by the clips' SHA-256.
    files: RefCell<HashMap<String, Vec<PathBuf>>>,
    /// The clips before the newest one, as the panel shows them.
    recent: Rc<VecModel<RecentRow>>,
    /// What the pictures among them look like, by the clips' SHA-256.
    pictures: RefCell<HashMap<String, Preview>>,
    /// The pixel size those previews were made at, so moving to another scale makes them anew.
    picture_side: Cell<u32>,
    /// They are made one after another: a large one takes 100 MB while it is read.
    one_picture: Arc<tokio::sync::Mutex<()>>,
    /// Apps that something was copied in since TailClip started, the latest first.
    used_apps: RefCell<Vec<Source>>,
    /// Those to choose from in the settings.
    apps: Rc<VecModel<AppRow>>,
    /// The other devices, as the settings show them.
    peers: Rc<VecModel<PeerRow>>,
    /// What was typed into the panel to find one of them.
    search: RefCell<String>,
    /// What became of a recent clip that had to be fetched: (its SHA-256, what to show).
    recent_note: RefCell<Option<(String, &'static str)>>,
    /// Files that were left out of a clip made here because they can't be read: (the clip's
    /// SHA-256, how many).
    left_out: RefCell<Option<(String, usize)>>,
    /// Why what was copied last on this computer didn't go out, or not all of it.
    not_sent: RefCell<Option<String>>,
    /// The window in which the keys were pressed that opened the panel, to paste into. 0 if it
    /// was opened from the tray.
    pastes_into: Cell<isize>,
    /// Counts how often the panel was opened.
    openings: Cell<usize>,
    /// The large file that was asked for last, and what there is to say about it (its clip's
    /// SHA-256, the note).
    asked_for: RefCell<Option<(String, &'static str)>>,
    hub: RefCell<Option<hub::Hub>>,
    /// Hears the keys that open the panel, while that is on.
    #[cfg(not(windows))]
    keys: RefCell<Option<keys::Keys>>,
    /// Which one that is: what an earlier one still had to say doesn't count.
    #[cfg(not(windows))]
    keys_turn: Cell<u32>,
    hub_ok: Cell<bool>,
    /// The stamp of the hub's item that went on the clipboard last.
    from_hub: Cell<u64>,
    update: RefCell<Option<update::Found>>,
    /// The update is being downloaded or installed.
    updating: Cell<bool>,
    /// The update can't be installed from here, so it is offered as a download.
    update_by_hand: Cell<bool>,
    /// When this run last looked for an update, whether or not it got an answer.
    update_tried: Cell<Option<Instant>>,
    /// The time of the last answer, 0 for none. Not kept for the next start: what was found
    /// then would be forgotten, and not looked for.
    update_answered: Cell<i64>,
    /// When an update that installs itself last couldn't be downloaded.
    update_offline: Cell<Option<Instant>>,
    /// The newest image's thumbnail and the invite's QR code, by what they show: the panel
    /// refreshes every 30 s, and decoding a screenshot that often is real work. The thumbnail is
    /// None until it is made, or if it can't be.
    thumb: RefCell<Option<(String, Option<slint::Image>)>>,
    qr: RefCell<Option<(String, Option<slint::Image>)>>,
    flyout_hidden_at: Cell<Option<Instant>>,
    /// The panel has had focus since it was shown: only then does losing it close the panel.
    flyout_focused: Cell<bool>,
    /// The tray icon the panel belongs to: its middle, top and bottom.
    #[cfg(windows)]
    flyout_at: Cell<(f64, f64, f64)>,
    in_tray: RefCell<Option<InTray>>,
    /// What needs the user now. A click on its button does what that says, whatever else is wrong.
    notice: Cell<Notice>,
}

#[derive(Clone, Copy)]
enum Notice {
    Nothing,
    NoTailscale,
    TailscaleOff,
    TailscaleSilent,
    PortTaken,
    Firewall,
    Updating,
    Update,
    UpdateByHand,
}

impl Notice {
    /// The title, the text, and what the button says, if there is one.
    fn says(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Notice::Nothing => ("", "", ""),
            Notice::NoTailscale => ("Tailscale isn’t installed", "TailClip finds your other devices through Tailscale.", "Get Tailscale"),
            Notice::TailscaleOff => ("Tailscale is off", "Turn it on and TailClip reconnects by itself.", if cfg!(windows) { "Open Tailscale" } else { "" }),
            Notice::TailscaleSilent => ("Tailscale doesn’t answer", "TailClip connects by itself as soon as it does.", ""),
            Notice::PortTaken => ("This computer can’t receive clips", "Another app uses port 8788, or TailClip is open for another user of this computer.", ""),
            Notice::Firewall => ("Your other devices can’t reach this computer", "The firewall blocks TailClip, so this computer can send but not receive. Allow it once and TailClip works both ways.", "Allow…"),
            Notice::Updating => ("Updating TailClip", "It starts again by itself in a moment.", ""),
            Notice::Update => ("An update is available", "It takes a few seconds, and your settings stay as they are.", "Update and restart"),
            Notice::UpdateByHand => ("An update is available", "Download it and run it to update TailClip.", "Download"),
        }
    }
}

/// What the tray icon's tooltip and menu say.
/// State of a row's small preview picture.
#[derive(Clone)]
enum Preview {
    Pending,
    Failed,
    Ready(slint::Image),
}

#[derive(Clone, PartialEq)]
struct InTray {
    status: String,
    paused: bool,
    latest: Option<String>,
    /// It is a large file that waits to be asked for.
    waiting: Option<String>,
    /// Its file, while a large one is on its way, and how much of it is here, in tenths.
    arriving: Option<(String, u8)>,
    /// The latest clip is a web address.
    link: bool,
    /// Why what was copied last on this computer didn't go out, or not all of it.
    not_sent: Option<String>,
    /// A problem the user can fix from the menu: (what's wrong, the action).
    fix: Option<(String, String)>,
}

/// Something was copied on this computer, and where to send it.
struct CopiedHere {
    /// When, as the clip's stamp.
    stamp: u64,
    /// Heard of only when a clip arrived: nobody knows which was first.
    late: bool,
    node: Arc<Node>,
    hub: Option<hub::Hub>,
    sync_files: bool,
    /// Syncing is paused: nothing is sent.
    paused: bool,
    /// It was copied in this app, and what is copied there stays here.
    silent: Option<String>,
    /// What `CHANGES` said then.
    changes: u64,
}

/// The app that changed the clipboard last, if the system tells.
static SOURCE: Mutex<Option<Source>> = Mutex::new(None);

/// Goes up at once when another app changes the clipboard, also while syncing is paused.
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// The node whose clock says when that was.
static CLOCK: Mutex<Option<Arc<Node>>> = Mutex::new(None);

/// What is known of the last copy made here. It is on the clipboard as soon as someone makes it,
/// and takes a moment to be read and to become the newest clip. A clip from another device that
/// arrives in between waits, or it would replace a copy that nobody has seen.
struct Copies {
    /// What `CHANGES` said when the last copy that could be read was made.
    read: u64,
    /// The same for the last one that is dealt with: it is the newest clip, or never will be.
    settled: u64,
    /// When that was, as a clip's stamp.
    stamp: u64,
    /// Whether it belongs on the clipboard: not if it was nothing, or what was there before.
    stays: bool,
}

static COPIES: Mutex<Copies> = Mutex::new(Copies { read: 0, settled: 0, stamp: 0, stays: false });
/// Something in `COPIES` has changed.
static LOOKED_AT: Condvar = Condvar::new();

impl Copies {
    /// Whether a clip with this stamp has to wait. One that is newer than the copy only waits
    /// until that has been read, not for a large file to be hashed.
    fn keep_waiting(&self, stamp: u64) -> bool {
        let changes = CHANGES.load(Ordering::SeqCst);
        self.settled != changes && (self.read != changes || stamp <= self.stamp)
    }

    fn were_read(changes: u64, stamp: u64) {
        let mut c = COPIES.lock().unwrap();
        (c.read, c.stamp) = (changes, stamp);
        LOOKED_AT.notify_all();
    }

    fn are_settled(changes: u64, stamp: u64, stays: bool) {
        *COPIES.lock().unwrap() = Copies { read: changes, settled: changes, stamp, stays };
        LOOKED_AT.notify_all();
    }

    /// Waits for as long as a clip with this stamp has to, but not after `end`. Returns whether a
    /// newer copy belongs on the clipboard, or may do so. Not for the UI thread.
    fn wait(stamp: u64, end: Instant) -> bool {
        let mut c = COPIES.lock().unwrap();
        while c.keep_waiting(stamp) {
            let Some(left) = end.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()) else {
                return c.read == CHANGES.load(Ordering::SeqCst) && stamp < c.stamp;
            };
            c = LOOKED_AT.wait_timeout(c, left).unwrap().0;
        }
        c.stays && stamp < c.stamp
    }
}

/// Files that were waited for aren't wanted any more: syncing was paused, or files turned off.
static NO_FILES: AtomicBool = AtomicBool::new(false);

/// Clips on their way here or to other devices. An update that starts by itself waits for them.
static BUSY: AtomicUsize = AtomicUsize::new(0);

/// Counts as one of those for as long as it lives.
struct Busy;

impl Busy {
    fn new() -> Self {
        BUSY.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The images and files that are being fetched or waited for, by node and SHA-256.
static ON_THEIR_WAY: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// One of those, for as long as it lives.
struct OnItsWay(String);

impl OnItsWay {
    fn new(node: &Arc<Node>, sha: &str) -> Option<Self> {
        // One that was asked for in a group this computer has left doesn't count.
        let what = format!("{:p} {sha}", Arc::as_ptr(node));
        ON_THEIR_WAY.lock().unwrap().insert(what.clone()).then(|| Self(what))
    }

    fn has(node: &Arc<Node>, sha: &str) -> bool {
        ON_THEIR_WAY.lock().unwrap().contains(&format!("{:p} {sha}", Arc::as_ptr(node)))
    }
}

impl Drop for OnItsWay {
    fn drop(&mut self) {
        ON_THEIR_WAY.lock().unwrap().remove(&self.0);
    }
}

/// Has freed memory given back at once if it was a megabyte or more. glibc keeps such pieces for
/// the next time once one of up to 32 MB was freed, and after a few pictures and long texts
/// TailClip held 200 MB for as long as it ran.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn give_memory_back() {
    extern "C" {
        fn mallopt(what: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
    }
    const M_MMAP_THRESHOLD: std::ffi::c_int = -3;
    // SAFETY: takes two numbers and only sets a limit, under malloc's own lock.
    unsafe { mallopt(M_MMAP_THRESHOLD, 1 << 20) };
}

fn main() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    give_memory_back();
    if !single_instance() {
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("no async runtime");
    let last_sha = Arc::new(Mutex::new(String::new()));
    let (copied, copies) = mpsc::channel::<CopiedHere>();
    let last = Arc::clone(&last_sha);
    std::thread::spawn(move || {
        while let Ok(c) = copies.recv() {
            // Only what is on the clipboard now counts, however many changes led to it.
            share_copy(copies.try_iter().last().unwrap_or(c), &last);
        }
    });
    let (settings, unreadable) = Settings::load();
    if unreadable.is_some() {
        settings.save();
    }
    let app = Rc::new(App {
        rt,
        flyout: Flyout::new().expect("flyout"),
        settings_win: SettingsWindow::new().expect("settings"),
        welcome: WelcomeWindow::new().expect("welcome"),
        tray: RefCell::new(None),
        #[cfg(windows)]
        pause_item: RefCell::new(None),
        firewall_blocked: Cell::new(false),
        node: RefCell::new(None),
        key_unread: Cell::new(false),
        settings: RefCell::new(settings),
        last_sha,
        copied,
        heard: Cell::new((0, 0, false)),
        files: RefCell::default(),
        pictures: RefCell::default(),
        picture_side: Cell::new(0),
        one_picture: Arc::default(),
        recent: Rc::default(),
        used_apps: RefCell::default(),
        apps: Rc::default(),
        peers: Rc::default(),
        search: RefCell::default(),
        recent_note: RefCell::new(None),
        left_out: RefCell::new(None),
        not_sent: RefCell::new(None),
        pastes_into: Cell::new(0),
        openings: Cell::new(0),
        asked_for: RefCell::new(None),
        hub: RefCell::new(None),
        #[cfg(not(windows))]
        keys: RefCell::default(),
        #[cfg(not(windows))]
        keys_turn: Cell::new(0),
        hub_ok: Cell::new(false),
        from_hub: Cell::new(0),
        update: RefCell::new(None),
        updating: Cell::new(false),
        update_by_hand: Cell::new(false),
        update_tried: Cell::new(None),
        update_answered: Cell::new(0),
        update_offline: Cell::new(None),
        thumb: RefCell::new(None),
        qr: RefCell::new(None),
        flyout_hidden_at: Cell::new(None),
        flyout_focused: Cell::new(false),
        #[cfg(windows)]
        flyout_at: Cell::new((f64::NAN, 0.0, 0.0)),
        in_tray: RefCell::new(None),
        notice: Cell::new(Notice::Nothing),
    });
    APP.with(|a| *a.borrow_mut() = Some(Rc::clone(&app)));
    // Wayland compositors and docks match windows to the app (and its icon) by this ID.
    // Slint applies it to windows opened from now on.
    #[cfg(not(windows))]
    if let Err(e) = slint::set_xdg_app_id("tailclip") {
        tailclip_core::log(format!("app ID not set: {e}"));
    }

    #[cfg(not(windows))]
    app.each(|g| g.set_tray_hint("TailClip lives in your system tray, next to the clock. Click its icon to see the latest clip, or to add your phone and other computers.".into()));
    app.wire(&app.flyout.global::<AppState>());
    app.wire(&app.settings_win.global::<AppState>());
    app.wire(&app.welcome.global::<AppState>());
    app.flyout.global::<AppState>().set_recent(ModelRc::from(Rc::clone(&app.recent)));
    app.settings_win.global::<AppState>().set_apps(ModelRc::from(Rc::clone(&app.apps)));
    app.settings_win.global::<AppState>().set_peers(ModelRc::from(Rc::clone(&app.peers)));
    app.settings_win.global::<AppState>().set_knows_apps(cfg!(windows));
    app.show_apps();
    app.watch_flyout_focus();
    // A name that was typed counts without Enter too.
    app.settings_win.window().on_close_requested(|| {
        with_app(|a| {
            let typed = a.settings_win.global::<AppState>().get_typed_name();
            if !typed.is_empty() {
                a.rename(typed.to_string());
            }
        });
        slint::CloseRequestResponse::HideWindow
    });
    app.make_tray();
    clip::watch(|late| {
        // The time before anything else: a clip that arrives from here on may be newer.
        let change = CHANGES.fetch_add(1, Ordering::SeqCst) + 1;
        let stamp = CLOCK.lock().unwrap().as_ref().map_or(0, |n| n.stamp_now());
        // Now: the app may close, or another one come to the front.
        #[cfg(windows)]
        {
            *SOURCE.lock().unwrap() = clip::source();
        }
        on_ui(move |a| {
            a.heard.set(a.heard.get().max((change, stamp, late)));
            SETTLING.with(|t| t.start(slint::TimerMode::SingleShot, SETTLE, || with_app(|a| a.on_local_copy())));
            a.get_ready();
        });
    });

    if let Some(old) = unreadable {
        notify_unreadable("Settings", old);
    }
    app.hear_shortcut();
    #[cfg(not(windows))]
    std::thread::spawn(|| {
        if keys::available() {
            on_ui(|a| a.each(|g| g.set_keys_available(true)));
        }
    });

    // `TailClip --join <invite>`: joins without the welcome window (scripts and testing).
    let args: Vec<String> = std::env::args().collect();
    let join = args.iter().position(|a| a == "--join").and_then(|i| args.get(i + 1)).cloned();
    let key = core::load_key().unwrap_or_else(|e| {
        core::log(format!("couldn't read the group's key: {e}"));
        app.set_key_unread(true);
        None
    });
    match (key, join) {
        (Some(key), _) => app.start_node(key),
        (None, Some(link)) => app.join_group(link),
        (None, None) => show_centred(app.welcome.window()),
    }
    app.ask_name();
    // After an install or a move, point "Open at login" at this copy of the app.
    if login_item_enabled() {
        set_login_item(true);
    }
    app.refresh();
    match app.node.borrow().as_ref() {
        Some(node) => node.prune(&settings::blob_dir(), ""),
        None => core::prune_blobs(&settings::blob_dir(), None),
    }

    // Keeps "2 min ago" honest, and looks for an update when the last look was 6 hours ago.
    let timer = slint::Timer::default();
    app.check_updates(false);
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(30), || {
        with_app(|a| {
            a.look_for_key();
            a.refresh();
            a.check_updates(false);
            a.update_alone();
            #[cfg(windows)]
            a.keep_tray();
        })
    });

    let ended = slint::run_event_loop_until_quit();
    if let Some(node) = app.node.take() {
        node.flush();
    }
    Settings::flush();
    if let Err(e) = ended {
        // The compositor is gone. systemd starts TailClip again for the next one, if it's told.
        core::log(format!("the windows stopped working: {e}"));
        std::process::exit(1);
    }
    // Else it would only end once nothing is being fetched any more. A download can take minutes,
    // in which opening TailClip again would do nothing. What is short has time to finish.
    APP.with(|a| a.take());
    match Rc::try_unwrap(app) {
        Ok(App { rt, .. }) => rt.shutdown_timeout(Duration::from_secs(3)),
        Err(_) => core::log("something still holds on to the app"),
    }
}

/// Deletes the group's key, what is known of its devices and clips, and TailClip's own copies
/// of images and files. What it saved to Downloads stays.
fn forget_group(config: &Path, blobs: &Path) {
    if let Err(e) = core::delete_key(config) {
        core::log(format!("couldn't delete the group's key: {e}"));
    }
    core::forget_state(config);
    core::forget_unreadable(&config.join("group.key"));
    core::forget_unreadable(&config.join("group.json")); // What 0.29.2 called them.
    let _ = std::fs::remove_dir_all(blobs);
}

impl App {
    fn each(&self, f: impl Fn(&AppState)) {
        f(&self.flyout.global::<AppState>());
        f(&self.settings_win.global::<AppState>());
        f(&self.welcome.global::<AppState>());
    }

    fn wire(&self, g: &AppState) {
        g.on_copy_clip(|plain| with_app(|a| a.copy_clip(plain)));
        g.on_download(|| with_app(|a| a.download()));
        g.on_copy_recent(|sha, plain| with_app(|a| a.copy_recent(&sha, plain)));
        g.on_type_key(|key| {
            let mut typed = false;
            with_app(|a| typed = a.type_key(&key));
            typed
        });
        g.on_pin(|sha| with_app(|a| a.pin(&sha)));
        g.on_remove_recent(|sha| with_app(|a| a.remove_recent(&sha)));
        g.on_make_picture(|sha| with_app(|a| a.make_picture(&sha)));
        g.on_clear_recent(|| with_app(|a| a.clear_recent()));
        g.on_close_panel(|| with_app(|a| {
            let _ = a.flyout.hide();
        }));
        g.on_open_link(|| with_app(|a| a.open_link()));
        g.on_show_file(|| with_app(|a| a.show_file()));
        g.on_toggle_pause(|| with_app(|a| a.toggle_pause()));
        g.on_open_settings(|tab| with_app(|a| a.open_settings(tab)));
        g.on_quit(|| slint::quit_event_loop().unwrap_or_default());
        g.on_notice_clicked(|| with_app(|a| a.notice_clicked()));
        g.on_rename(|n| with_app(|a| a.rename(n.to_string())));
        g.on_set_login(|v| with_app(|a| a.set_login(v)));
        g.on_set_sync_files(|v| with_app(|a| a.set_sync_files(v)));
        g.on_set_auto_update(|v| with_app(|a| a.set_auto_update(v)));
        g.on_copy_invite(|| with_app(|a| a.copy_invite()));
        g.on_pair_hub(|l| with_app(|a| a.pair_hub(l.to_string())));
        g.on_unpair_hub(|| with_app(|a| a.unpair_hub()));
        g.on_leave_group(|| with_app(|a| a.leave_group()));
        g.on_set_shortcut(|which| with_app(|a| a.set_shortcut(which as usize)));
        g.on_set_sends(|id, sends| with_app(|a| a.set_sends(&id, sends)));
        g.on_set_paste(|v| with_app(|a| a.set_paste(v)));
        g.on_remove_device(|id| with_app(|a| a.remove_device(&id)));
        g.on_check_updates(|| with_app(|a| a.check_updates(true)));
        g.on_open_source(|| {
            let _ = open::that_detached(format!("https://github.com/{REPO}"));
        });
        g.on_create_group(|| with_app(|a| a.create_group()));
        g.on_join_group(|t| with_app(|a| a.join_group(t.to_string())));
        g.on_close_welcome(|| with_app(|a| {
            let _ = a.welcome.hide();
        }));
    }

    // ------------------------------------------------------------------ tray and flyout

    /// Linux: shows the panel under the pointer (where the tray icon was clicked), or hides it.
    #[cfg(not(windows))]
    fn toggle_flyout_here(&self) {
        if self.node.borrow().is_none() {
            return self.show_up();
        }
        if self.flyout.window().is_visible() {
            let _ = self.flyout.hide();
            return;
        }
        if self.flyout_hidden_at.get().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        self.flyout.invoke_start_over();
        self.before_showing();
        self.openings.set(self.openings.get() + 1);
        self.flyout_focused.set(false);
        // On Wayland every opening is a new window, and Slint tells a window its size limits
        // only when they change. Without them sway tiles the panel across the screen instead of
        // floating it, so one of them changes each time, by nothing that shows.
        self.flyout.set_reopened(!self.flyout.get_reopened());
        if let Err(e) = self.flyout.show() {
            tailclip_core::log(format!("couldn't open the panel: {e}"));
        }
        if hypr::available() {
            self.rt.spawn_blocking(|| hypr::place_under_pointer("TailClip"));
        }
    }

    /// Shows the flyout above (or below) the tray icon at `cx`, or hides it.
    #[cfg(windows)]
    fn toggle_flyout(&self, cx: f64, icon_top: f64, icon_bottom: f64) {
        if self.node.borrow().is_none() {
            return self.show_up();
        }
        if self.flyout.window().is_visible() {
            let _ = self.flyout.hide();
            return;
        }
        // A click on the icon first takes focus from the open flyout (hiding it); don't reopen.
        if self.flyout_hidden_at.get().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        self.flyout.invoke_start_over();
        let (_, top, _, bottom) = work_area();
        let scale = f64::from(self.flyout.window().scale_factor()).max(1.0);
        let avail = (bottom - top) / scale;
        let cap = if avail < 520.0 { 1 } else if avail < 640.0 { 2 } else { 4 };
        self.flyout.global::<AppState>().set_recent_rows_cap(cap);
        self.before_showing();
        self.pastes_into.set(0);
        self.openings.set(self.openings.get() + 1);
        let _ = self.flyout.show();
        self.flyout_at.set((cx, icon_top, icon_bottom));
        let size = self.flyout.window().size();
        self.place_flyout(size.width as f64, size.height as f64);
    }

    /// Puts the flyout, `w` by `h` pixels, next to the tray icon it was opened from and inside
    /// the screen.
    #[cfg(windows)]
    fn place_flyout(&self, w: f64, h: f64) {
        let (cx, icon_top, icon_bottom) = self.flyout_at.get();
        let (left, top, right, bottom) = work_area();
        let margin = 12.0 * self.flyout.window().scale_factor() as f64;
        // Opened from the tray's menu or a notification: at the bottom right.
        let no_icon = cx.is_nan();
        let cx = if no_icon { right - w / 2.0 - margin } else { cx };
        // The upper bound is kept above the lower one: `clamp` panics otherwise.
        let x = (cx - w / 2.0).clamp(left + margin, (right - w - margin).max(left + margin));
        let y = if icon_top >= bottom - 4.0 || icon_bottom > bottom || no_icon { bottom - h - margin } else if icon_bottom <= top + 4.0 { top + margin } else { bottom - h - margin };
        self.flyout.window().set_position(slint::PhysicalPosition::new(x as i32, y.max(top) as i32));
    }

    fn watch_flyout_focus(&self) {
        use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
        self.flyout.window().on_winit_window_event(|_w, ev| {
            match ev {
                // It grows and shrinks while open: a notice appears, the recent clips are cleared.
                #[cfg(windows)]
                WindowEvent::Resized(size) => with_app(|a| {
                    if a.flyout.window().is_visible() {
                        a.place_flyout(size.width as f64, size.height as f64);
                    }
                }),
                WindowEvent::Focused(true) => with_app(|a| a.flyout_focused.set(true)),
                // Wayland compositors can report "not focused" before the first focus.
                WindowEvent::Focused(false) => with_app(|a| {
                    if a.flyout_focused.replace(false) {
                        let _ = a.flyout.hide();
                        a.flyout_hidden_at.set(Some(Instant::now()));
                    }
                }),
                _ => {}
            }
            EventResult::Propagate
        });
    }

    /// Opens the panel after clicking a notification such as "Open TailClip to download it."
    pub(crate) fn open_flyout_from_notify(&self) {
        if self.node.borrow().is_none() {
            return self.show_up();
        }
        if !self.flyout.window().is_visible() {
            // The click may have taken the focus from the open panel, and so closed it.
            self.flyout_hidden_at.set(None);
            #[cfg(windows)]
            self.toggle_flyout(f64::NAN, 0.0, 0.0);
            #[cfg(not(windows))]
            self.toggle_flyout_here();
        }
    }

    fn open_settings(&self, tab: i32) {
        // Nothing there works before this computer is in a group.
        if self.node.borrow().is_none() {
            return self.show_up();
        }
        let _ = self.flyout.hide();
        self.each(|g| {
            g.set_settings_tab(tab);
            g.set_settings_opened(g.get_settings_opened().wrapping_add(1));
        });
        self.before_showing();
        show_centred(self.settings_win.window());
    }

    /// The app was started again while it runs.
    fn show_up(&self) {
        if self.node.borrow().is_some() {
            self.open_settings(0);
        } else {
            show_centred(self.welcome.window());
        }
    }

    // ------------------------------------------------------------------ state shown in the UI

    /// Shows the current state in the tray and in the windows that are open.
    fn refresh(&self) {
        self.show_state(self.in_sight());
    }

    fn in_sight(&self) -> bool {
        [self.flyout.window(), self.settings_win.window(), self.welcome.window()].iter().any(|w| w.is_visible())
    }

    /// Fills the windows, which aren't kept up to date while closed, and asks the other
    /// devices who is there now.
    fn before_showing(&self) {
        self.search.borrow_mut().clear();
        // It answered a key or a click that is long past.
        self.recent_note.borrow_mut().take_if(|(_, what)| *what == PINS_FULL);
        self.show_state(true);
        if let Some(n) = self.node.borrow().as_ref() {
            n.look_now();
        }
    }

    /// Something was typed while the panel is open: it finds a recent clip.
    fn type_key(&self, key: &str) -> bool {
        {
            let mut search = self.search.borrow_mut();
            match key.chars().next() {
                Some('\u{8}') if !search.is_empty() => drop(search.pop()),
                Some('\u{1b}') => search.clear(),
                // The arrows and function keys are private characters in Slint.
                Some(c) if !c.is_control() && !('\u{e000}'..='\u{f8ff}').contains(&c) && !(c == ' ' && search.is_empty()) => search.push_str(key),
                _ => return false,
            }
        }
        // From here on Enter means the first one found, not the row that was reached before.
        self.flyout.global::<AppState>().set_at(-1);
        self.show_state(true);
        true
    }

    fn show_state(&self, windows: bool) {
        let node = self.node.borrow().clone();
        let settings = self.settings.borrow().clone();
        let me = node.as_ref().map(|n| n.me());
        let (peers, newest) = match &node {
            Some(n) => {
                let st = n.state.lock().unwrap();
                let mut ps: Vec<core::Peer> = st.peers.values().cloned().collect();
                ps.sort_by_key(|p| p.info.name.to_lowercase());
                (ps, st.newest.clone())
            }
            None => (vec![], None),
        };
        // None while the newest clip's file is still on its way, or was never fetched.
        let newest_file = newest.as_ref().and_then(|c| self.files_of(c));
        let arriving = node.as_ref().zip(newest.as_ref()).and_then(|(n, c)| n.arriving(&c.sha256));
        let waiting = newest.as_ref().is_some_and(|c| self.can_download(c));
        let online = peers.iter().filter(|p| p.online).count();
        let listening = me.as_ref().is_some_and(|m| !m.addr.is_empty());
        // Tailscale takes a moment to say whether it is on.
        let unanswered = !listening && node.as_ref().is_some_and(|n| n.is_unanswered());
        let starting = !listening && !unanswered && node.as_ref().is_some_and(|n| n.is_starting());
        let has_tailscale = node.is_some() && !listening && !unanswered && !starting && core::has_tailscale();
        let port_taken = listening && node.as_ref().is_some_and(|n| n.port_taken());
        let status = if node.is_none() {
            if self.key_unread.get() { "Can’t read its key" } else { "Not set up" }.to_string()
        } else if starting || unanswered {
            "Connecting…".to_string()
        } else if !listening {
            if has_tailscale { "Tailscale is off" } else { "No Tailscale" }.to_string()
        } else if port_taken {
            "Can’t receive".to_string()
        } else {
            match online {
                0 if peers.is_empty() => "No other devices".into(),
                0 => "No devices online".into(),
                1 => "1 device".into(),
                n => format!("{n} devices"),
            }
        };
        let notice = if starting {
            Notice::Nothing
        } else if unanswered {
            Notice::TailscaleSilent
        } else if node.is_some() && !listening {
            if has_tailscale { Notice::TailscaleOff } else { Notice::NoTailscale }
        } else if port_taken {
            Notice::PortTaken
        } else if self.firewall_blocked.get() {
            Notice::Firewall
        } else if self.updating.get() {
            Notice::Updating
        } else if self.update.borrow().is_some() {
            if self.update_by_hand.get() { Notice::UpdateByHand } else { Notice::Update }
        } else {
            Notice::Nothing
        };
        self.notice.set(notice);
        let (notice_title, notice_text, notice_action) = notice.says();
        let in_tray = InTray {
            status: if settings.paused && node.is_some() { "Paused".into() } else { status.clone() },
            paused: settings.paused,
            latest: newest.as_ref().filter(|c| c.kind == "text" || newest_file.is_some()).map(core::one_line),
            waiting: newest.as_ref().filter(|_| waiting).map(|c| format!("{}, {}", core::one_line(c), file_size(c.size))),
            arriving: newest.as_ref().zip(arriving).map(|(c, percent)| (core::one_line(c), percent / 10)),
            link: newest.as_ref().is_some_and(|c| core::link(c).is_some()),
            not_sent: self.not_sent.borrow().clone(),
            fix: (!notice_action.is_empty()).then(|| (notice_title.to_string(), notice_action.to_string())),
        };
        let mut recent = node.as_ref().map(|n| n.recent()).unwrap_or_default();
        let first: Vec<_> = recent.drain(..usize::from(newest.is_some())).collect(); // The newest one is shown on its own.
        // Pinned ones come first, but leave room for the others.
        let pinned = recent.iter().filter(|c| c.pinned).take(IN_MENU_AT_MOST / 2);
        let in_menu: Vec<(String, String)> = pinned.chain(recent.iter().filter(|c| !c.pinned)).take(IN_MENU_AT_MOST).map(|c| (c.line.clone(), c.sha256.clone())).collect();
        let menu_changed = {
            let mut shown = IN_MENU.lock().unwrap();
            *shown != in_menu && { *shown = in_menu; true }
        };
        if menu_changed || self.in_tray.borrow().as_ref() != Some(&in_tray) {
            self.update_tray(&in_tray);
            *self.in_tray.borrow_mut() = Some(in_tray);
        }
        if !windows {
            return;
        }

        // The row someone has reached with the arrow keys, by what is in it: rows move when a clip arrives.
        let panel = self.flyout.global::<AppState>();
        let at = usize::try_from(panel.get_at()).ok().and_then(|i| slint::Model::row_data(&*self.recent, i)).map(|r| r.sha);
        let search = self.search.borrow().clone();
        if let Some(n) = node.as_ref().filter(|_| !search.is_empty()) {
            recent = n.find(&search);
        }
        let note = self.recent_note.borrow().clone();
        let fetching = |sha: &str| note.as_ref().is_some_and(|(s, what)| s == sha && *what == FETCHING);
        // It doesn't fit into a row.
        let gone = note_to_show(note.as_ref(), &first, &recent);
        let side = ((30.0 * self.flyout.window().scale_factor()).round() as u32).max(1);
        if self.picture_side.replace(side) != side {
            self.pictures.borrow_mut().clear();
        }
        // By place: what is reached in this list is looked up again below.
        show_rows(&self.recent, |_, _| true, recent.into_iter().map(|c| {
            let preview = self.pictures.borrow().get(&c.sha256).cloned();
            let img = match &preview { Some(Preview::Ready(img)) => Some(img.clone()), _ => None };
            RecentRow {
            has_picture: img.is_some(),
            wants_picture: preview.is_none() && c.kind == "image" && self.files.borrow().contains_key(&c.sha256),
            picture: img.unwrap_or_default(),
            from: if fetching(&c.sha256) { SharedString::new() } else { c.origin_name.into() },
            meta: match node.as_ref().and_then(|n| n.arriving(&c.sha256)) {
                _ if fetching(&c.sha256) => FETCHING.into(),
                Some(percent) => format!(" · {percent}% received").into(),
                None => format!(" · {}", relative_time(&c.created_at)).into(),
            },
            can_remove: node.as_ref().is_some_and(|n| n.can_remove(&c.sha256)),
            line: c.line.into(),
            sha: c.sha256.into(),
            pinned: c.pinned,
            can_pin: c.can_pin,
        } }).collect());
        if let Some(sha) = at {
            let now = slint::Model::iter(&*self.recent).position(|r| r.sha == sha);
            panel.set_at(now.map_or(-2, |i| i as i32));
        }

        show_rows(&self.peers, |a, b| a.id == b.id, peers
            .iter()
            .map(|p| PeerRow {
                id: p.info.id.clone().into(),
                name: p.info.name.clone().into(),
                kind: platform_label(&p.info.platform).into(),
                detail: p.info.version.clone().into(),
                online: p.online,
            })
            .collect());
        let asked_for = self.asked_for.borrow().as_ref().filter(|(sha, _)| newest.as_ref().is_some_and(|c| *sha == c.sha256)).map(|(_, note)| *note);
        let coming = node.as_ref().zip(newest.as_ref()).is_some_and(|(n, c)| OnItsWay::has(n, &c.sha256));
        let not_here = if newest_file.is_some() { None } else { why_not_here(asked_for, waiting, coming, &settings) };
        let picture = newest.as_ref().filter(|c| c.kind == "image").zip(newest_file.as_ref().and_then(|f| f.first()));
        let thumb = picture.and_then(|(c, p)| self.thumb_of(&c.sha256, p));
        let invite = node.as_ref().map(|n| core::invite_link(&n.key, &n.me().addr));
        let qr = invite.as_ref().and_then(|i| cached(&self.qr, i, |i| qr_image(i)));
        let hub_status = self
            .hub
            .borrow()
            .as_ref()
            .map(|h| format!("{} · {}", h.base.trim_start_matches("http://"), if self.hub_ok.get() { "connected" } else { "connecting" }))
            .unwrap_or_default();
        let name = me.as_ref().map(|m| m.name.clone()).or(settings.name.clone()).unwrap_or_default();
        let clip_text: SharedString = newest.as_ref().and_then(|c| c.text.as_deref()).unwrap_or_default().chars().take(600).collect::<String>().into();
        let at_login = login_item_enabled();
        let login_hint = if at_login { login_hint() } else { "" }.to_string();

        self.each(|g| {
            g.set_status_text(status.clone().into());
            g.set_status_ok(listening && !port_taken && online > 0);
            g.set_status_bad(node.is_some() && !starting && (!listening || port_taken));
            g.set_starting(starting);
            g.set_out_of_reach(matches!(notice, Notice::TailscaleOff | Notice::TailscaleSilent | Notice::NoTailscale | Notice::PortTaken | Notice::Firewall));
            g.set_paused(settings.paused);
            g.set_search(search.clone().into());
            g.set_has_clip(newest.is_some());
            if let Some(c) = &newest {
                g.set_clip_is_text(c.kind == "text");
                g.set_clip_pinned(first.iter().any(|r| r.pinned));
                g.set_clip_can_pin(first.iter().any(|r| r.can_pin));
                g.set_clip_is_link(core::link(c).is_some());
                g.set_clip_text(clip_text.clone());
                g.set_clip_name(c.title().into());
                g.set_clip_is_several(c.items.is_some_and(|n| n > 1));
                let left_out = self.left_out.borrow().as_ref().filter(|(sha, _)| *sha == c.sha256).map(|(_, n)| format!(" · {n} couldn’t be read"));
                g.set_clip_from(c.origin_name.clone().into());
                g.set_clip_meta(format!(" · {}{}", relative_time(&c.created_at), left_out.unwrap_or_default()).into());
                g.set_clip_is_arriving(arriving.is_some());
                // Under the name, where a long name of a device doesn't push it out.
                g.set_clip_detail(if c.kind == "text" { String::new() } else { detail(file_size(c.size), arriving, not_here) }.into());
                g.set_clip_has_file(newest_file.is_some());
                g.set_clip_can_download(waiting);
            }
            g.set_clip_has_thumb(thumb.is_some());
            if let Some(t) = &thumb {
                g.set_clip_thumb(t.clone());
            }
            g.set_recent_note(gone.clone().unwrap_or_default().into());
            g.set_not_sent(self.not_sent.borrow().clone().unwrap_or_default().into());
            g.set_paste(settings.paste);
            g.set_notice_title(notice_title.into());
            g.set_notice_text(notice_text.into());
            g.set_notice_action(notice_action.into());
            g.set_any_offline(peers.iter().any(|p| !p.online));
            g.set_device_name(name.clone().into());
            g.set_open_at_login(at_login);
            g.set_login_hint(login_hint.clone().into());
            g.set_sync_files(settings.sync_files);
            g.set_auto_update(settings.auto_update);
            g.set_can_auto_update(update::ALONE);
            if let Some(q) = &qr {
                g.set_invite_qr(q.clone());
            }
            g.set_hub_status(hub_status.clone().into());
            g.set_version(VERSION.into());
            g.set_update_available(self.update.borrow().is_some());
            g.set_update_action(if self.updating.get() { "Updating…" } else if self.update_by_hand.get() { "Download update" } else { "Update and restart" }.into());
            g.set_updating(self.updating.get());
        });
    }

    /// The thumbnail of a picture, by its SHA-256: a file can be edited and copied again. None the
    /// first time: decoding a large one takes a while, and the panel opens without it.
    fn thumb_of(&self, sha: &str, path: &Path) -> Option<slint::Image> {
        if let Some((_, made)) = self.thumb.borrow().as_ref().filter(|(of, _)| of == sha) {
            return made.clone();
        }
        *self.thumb.borrow_mut() = Some((sha.to_string(), None));
        let (sha, path, one) = (sha.to_string(), path.to_path_buf(), Arc::clone(&self.one_picture));
        self.rt.spawn(async move {
            let _one = one.lock().await;
            let Ok(Some(pixels)) = tokio::task::spawn_blocking(move || thumbnail(&path)).await else { return };
            on_ui(move |a| {
                // Unless another picture was copied by now.
                if let Some((_, made)) = a.thumb.borrow_mut().as_mut().filter(|(of, _)| *of == sha) {
                    *made = Some(slint::Image::from_rgba8(pixels));
                }
                a.refresh();
            });
        });
        None
    }

    /// Finds out what a picture in the list looks like. Its row shows it then.
    fn make_picture(&self, sha: &str) {
        let Some(file) = self.files.borrow().get(sha).and_then(|f| f.first().cloned()) else { return };
        let side = ((30.0 * self.flyout.window().scale_factor()).round() as u32).max(1);
        if self.picture_side.replace(side) != side {
            self.pictures.borrow_mut().clear();
        }
        if self.pictures.borrow().contains_key(sha) {
            return;
        }
        self.pictures.borrow_mut().insert(sha.to_string(), Preview::Pending);
        for i in 0..slint::Model::row_count(&*self.recent) {
            if let Some(mut row) = slint::Model::row_data(&*self.recent, i) {
                if row.sha == sha && row.wants_picture {
                    row.wants_picture = false;
                    slint::Model::set_row_data(&*self.recent, i, row);
                }
            }
        }
        let (sha, one, node) = (sha.to_string(), Arc::clone(&self.one_picture), self.node.borrow().clone());
        self.rt.spawn(async move {
            let _one = one.lock().await;
            let Some(clip) = node.as_ref().and_then(|n| n.recent_clip(&sha)) else { return };
            let of = sha.clone();
            // Another one may have been saved under its name since.
            let make = move || {
                let ok = std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() == clip.size && m.len() <= 200 << 20);
                (ok && core::sha256_file(&file).is_ok_and(|(s, _)| s == of)).then(|| small_picture(&file, side)).flatten()
            };
            let pixels = tokio::task::spawn_blocking(make).await.ok().flatten();
            on_ui(move |a| {
                // Unless it was taken off the list or the scale changed by now.
                if a.picture_side.get() == side {
                    if let Some(made) = a.pictures.borrow_mut().get_mut(&sha) {
                        *made = match pixels {
                            Some(p) => Preview::Ready(slint::Image::from_rgba8(p)),
                            None => Preview::Failed,
                        };
                    }
                    a.refresh();
                }
            });
        });
    }

    // ------------------------------------------------------------------ group

    fn start_node(&self, key: GroupKey) {
        let name = { let s = self.settings.borrow(); s.name.clone().or(s.tailscale_name.clone()) };
        let node = Node::open(key, name.unwrap_or_else(hostname));
        if let Some(old) = node.unreadable.clone() {
            notify_unreadable("Pinned texts or devices", old);
        }
        node.set_version(VERSION);
        node.take_files(most_along(&self.settings.borrow()), &settings::blob_dir());
        let mut events = node.events.subscribe();
        let n = Arc::clone(&node);
        self.rt.spawn(async move {
            while let Some(e) = n.next_event(&mut events).await {
                on_ui(move |a| match e {
                    Event::Received(c) => a.on_received(c),
                    Event::PeersChanged | Event::Arriving => a.refresh(),
                });
            }
        });
        self.rt.spawn(core::server::run(Arc::clone(&node), LOOK_EVERY, false));
        // The newest clip outlives a restart, and so does its file.
        let n = Arc::clone(&node);
        self.rt.spawn_blocking(move || {
            bundle::tidy(&settings::downloads_dir());
            let Some(c) = n.newest().filter(|c| c.kind != "text") else { return };
            let Some(blob) = n.local_blob(&c, &settings::blob_dir()) else {
                // It was still on its way when this computer or the app was switched off.
                if c.origin != n.me().id && is_recent(&c) && !c.is_large() {
                    on_ui(|a| a.apply(c));
                }
                return;
            };
            if let Some(path) = pasteable(&c, blob, None) {
                on_ui(move |a| {
                    a.keep_files(&c.sha256, path);
                    a.refresh();
                });
            }
        });
        *CLOCK.lock().unwrap() = Some(Arc::clone(&node));
        *self.node.borrow_mut() = Some(node);
        self.set_key_unread(false);
        self.rt.spawn_blocking(|| {
            let blocked = firewall_blocked();
            on_ui(move |a| {
                a.firewall_blocked.set(blocked);
                a.refresh();
            });
        });
        let (url, token) = { let s = self.settings.borrow(); (s.hub_url.clone(), s.hub_token.clone()) };
        if let (Some(url), Some(token)) = (url, token) {
            self.start_hub(url, token);
        }
        if !self.settings.borrow().login_offered {
            self.settings.borrow_mut().login_offered = true;
            self.settings.borrow().save();
            self.set_login(true);
        }
        self.refresh();
    }

    fn set_key_unread(&self, unread: bool) {
        self.key_unread.set(unread);
        self.each(|g| g.set_key_unread(unread));
    }

    fn create_group(&self) {
        if self.node.borrow().is_none() {
            self.enter_group(GroupKey::generate());
        }
    }

    /// Puts this computer into the group of `key`, unless it is in one. One whose key couldn't be read
    /// counts too, if it can be read by now, and the welcome window says so. Returns whether it is in
    /// the group of `key` then.
    fn enter_group(&self, key: GroupKey) -> bool {
        let wanted = key.to_b64();
        let running = self.node.borrow().as_ref().map(|n| n.key.clone());
        let now = match running {
            Some(key) => Ok(key),
            // Without its key on the disk, it would be out of the group after a restart.
            None => core::enter_group(key).inspect(|key| self.start_node(key.clone())),
        };
        self.each(|g| g.set_welcome_error(match &now {
            Ok(_) => SharedString::new(),
            Err(e) => format!("TailClip couldn’t save the key of the group: {e}").into(),
        }));
        let entered = now.as_ref().is_ok_and(|key| key.to_b64() == wanted);
        self.welcome.set_returned(now.is_ok() && !entered);
        entered
    }

    /// The group's key couldn't be read when the app started. That may be over: then this computer
    /// is back in its group. This doesn't hold up the window while something is typed there.
    fn look_for_key(&self) {
        if self.key_unread.get() {
            self.rt.spawn_blocking(|| {
                if let Ok(Some(key)) = core::load_key() {
                    on_ui(|a| {
                        if a.key_unread.get() {
                            let _ = a.welcome.hide();
                            a.start_node(key);
                        }
                    });
                }
            });
        }
    }

    fn join_group(&self, text: String) {
        let Some((key, seed)) = core::parse_invite(&text) else {
            self.each(|g| g.set_welcome_error("That isn’t a TailClip invite. Copy it again from another device’s Add a Device screen.".into()));
            return;
        };
        let entered = self.enter_group(key);
        if self.node.borrow().is_none() {
            return;
        }
        self.welcome.set_joined(entered);
        self.welcome.set_step(2);
        if let (Some(seed), Some(node), true) = (seed, self.node.borrow().clone(), entered) {
            self.rt.spawn_blocking(move || {
                let _ = node.greet(&seed);
            });
        }
    }

    fn leave_group(&self) {
        // It writes nothing after this, which would bring the files below back.
        if let Some(node) = self.node.take() {
            node.leave();
        }
        // The hub goes with the group, or the next group's copies would go there as well.
        self.unpair_hub();
        forget_group(&core::config_dir(), &settings::blob_dir());
        // Without a group there is nothing to open for. The next group turns it on again.
        if login_item_enabled() {
            set_login_item(false);
            self.settings.borrow_mut().login_offered = false;
            self.settings.borrow().save();
        }
        // The node keeps running until then; quitting is the clean way out.
        slint::quit_event_loop().unwrap_or_default();
    }

    fn remove_device(&self, id: &str) {
        if let Some(n) = self.node.borrow().as_ref() {
            n.remove(id);
        }
    }

    fn rename(&self, name: String) {
        let name: String = name.trim().chars().take(60).collect();
        if name.is_empty() {
            return;
        }
        self.settings.borrow_mut().name = Some(name.clone());
        self.settings.borrow().save();
        self.go_by(name);
    }

    /// Finds out what Tailscale calls this computer. Nothing waits for that: Tailscale can take
    /// seconds to answer.
    fn ask_name(&self) {
        if self.settings.borrow().name.is_some() {
            return;
        }
        self.rt.spawn_blocking(|| {
            let Some(name) = core::tailnet().and_then(|t| t.self_name) else { return };
            on_ui(|a| {
                let mut s = a.settings.borrow_mut();
                if s.name.is_none() && s.tailscale_name.as_ref() != Some(&name) {
                    s.tailscale_name = Some(name.clone());
                    s.save();
                    drop(s);
                    a.go_by(name);
                }
            });
        });
    }

    fn go_by(&self, name: String) {
        if let Some(n) = self.node.borrow().as_ref() {
            n.rename(&name);
        }
        // The hub tells copies made here from others by this computer's name.
        let hub = { let s = self.settings.borrow(); s.hub_url.clone().zip(s.hub_token.clone()) };
        let paired = self.hub.borrow().is_some();
        if let Some((url, token)) = hub.filter(|_| paired) {
            self.start_hub(url, token);
        }
        self.refresh();
    }

    fn copy_invite(&self) {
        if let Some(n) = self.node.borrow().as_ref() {
            // Written as our own clipboard change, so it isn't synced to other devices.
            let invite = core::invite_link(&n.key, &n.me().addr);
            let mut last = self.last_sha.lock().unwrap();
            *last = core::sha256_hex(invite.as_bytes());
            // It holds the group's key.
            put(&last, &self.last_sha, move || clip::write_text(&invite, None, true));
            self.each(|g| g.set_invite_copied(true));
            // Something else may be on the clipboard soon.
            slint::Timer::single_shot(Duration::from_secs(3), || with_app(|a| a.each(|g| g.set_invite_copied(false))));
        }
    }

    // ------------------------------------------------------------------ copying here → everywhere

    /// Something was copied, and is sent once the clipboard has settled: connects to the other
    /// devices meanwhile. Not for what stays here.
    fn get_ready(&self) {
        /// Someone is looking at what was copied. Its app may take long to answer.
        static LOOKING: AtomicBool = AtomicBool::new(false);
        let Some(node) = self.node.borrow().clone() else { return };
        let source = SOURCE.lock().unwrap().clone();
        // Without images and files, what was copied may be one, and stays here as well.
        let sends_all = !self.settings.borrow().paused && self.settings.borrow().sync_files;
        if !sends_all || self.is_silent(source.as_ref()) || LOOKING.swap(true, Ordering::SeqCst) {
            return;
        }
        std::thread::spawn(move || {
            if !clip::may_be_private() {
                node.get_ready();
            }
            LOOKING.store(false, Ordering::SeqCst);
        });
    }

    /// Whether what is copied in this app stays here.
    fn is_silent(&self, app: Option<&Source>) -> bool {
        app.is_some_and(|s| self.settings.borrow().silent_apps.iter().any(|a| a.id == s.id))
    }

    fn on_local_copy(&self) {
        let (changes, stamp, late) = self.heard.get();
        let Some(node) = self.node.borrow().clone() else { return Copies::are_settled(changes, 0, false) };
        // Copied before there was a node to tell the time.
        let stamp = if stamp == 0 { node.stamp_now() } else { stamp };
        let settings = self.settings.borrow();
        if settings.paused {
            // The last clip isn't on the clipboard any more, so it counts as news again.
            self.last_sha.lock().unwrap().clear();
        }
        let source = SOURCE.lock().unwrap().clone();
        let silent = source.clone().filter(|s| self.is_silent(Some(s))).map(|s| s.name);
        let _ = self.copied.send(CopiedHere { stamp, late, node, hub: self.hub.borrow().clone(), sync_files: settings.sync_files, paused: settings.paused, silent, changes });
        drop(settings);
        if let Some(app) = source {
            self.used(app);
        }
    }

    /// Something was copied in this app: it can be turned off now.
    fn used(&self, app: Source) {
        if self.used_apps.borrow().first() == Some(&app) {
            return;
        }
        let mut used = self.used_apps.borrow_mut();
        used.retain(|a| a.id != app.id);
        used.insert(0, app);
        used.truncate(8);
        drop(used);
        self.show_apps();
    }

    fn show_apps(&self) {
        show_rows(&self.apps, |a, b| a.id == b.id, app_rows(&self.settings.borrow().silent_apps, &self.used_apps.borrow()));
    }

    /// Whether what is copied in this app is sent from now on.
    fn set_sends(&self, id: &str, sends: bool) {
        let known = self.settings.borrow().silent_apps.iter().chain(self.used_apps.borrow().iter()).find(|a| a.id == id).cloned();
        let Some(app) = known else { return };
        self.settings.borrow_mut().silent_apps.retain(|a| a.id != id);
        if sends {
            // It stays in the list, for a second thought.
            self.used(app);
        } else {
            self.settings.borrow_mut().silent_apps.push(app);
        }
        self.settings.borrow().save();
        self.show_apps();
    }

    // ------------------------------------------------------------------ everywhere → here

    fn on_received(&self, c: Clip) {
        self.not_sent.take();
        self.apply(c);
        self.refresh();
    }

    fn apply(&self, c: Clip) {
        self.apply_until(c, Instant::now() + READ_FIRST, false);
    }

    /// Puts a clip on the clipboard, after what was copied here before it arrived has been read,
    /// or at `end`. `not_here` if that was newer and stays on the clipboard: if it is the newest
    /// clip by then, this one is only listed, but nobody hears of a password.
    fn apply_until(&self, c: Clip, end: Instant, not_here: bool) {
        let Some(node) = self.node.borrow().clone() else { return };
        let settings = self.settings.borrow().clone();
        if c.origin == node.me().id || settings.paused {
            return;
        }
        // One that was given to this computer alone goes nowhere else.
        let hub = self.hub.borrow().clone().filter(|_| c.to.is_none());
        {
            let mut last = self.last_sha.lock().unwrap();
            // Known already, or overtaken by something copied here since.
            if *last == c.sha256 || node.state.lock().unwrap().newest.as_ref().is_some_and(|n| n.id != c.id) {
                return;
            }
            if has_to_wait(c.stamp, end) {
                std::thread::spawn(move || {
                    let stays = Copies::wait(c.stamp, end);
                    on_ui(move |a| {
                        a.apply_until(c, end, not_here || stays);
                        a.refresh();
                    });
                });
                return;
            }
            if !not_here {
                last.clone_from(&c.sha256);
                if c.kind == "text" {
                    let (text, html) = (c.text.clone().unwrap_or_default(), c.html.clone());
                    put(&last, &self.last_sha, move || clip::write_text(&text, html.as_deref(), false));
                }
            }
        }
        if c.kind == "text" {
            if let Some(h) = hub {
                h.send(c, None);
            }
            return;
        }
        if !settings.sync_files {
            return;
        }
        if c.is_large() && self.files_of(&c).is_none() {
            return notify_waiting(&c);
        }
        self.fetch(c, false);
    }

    /// Whether a clip is a large file that isn't here, and nobody has asked for yet.
    fn can_download(&self, c: &Clip) -> bool {
        let coming = self.asked_for.borrow().as_ref().is_some_and(|(sha, note)| *sha == c.sha256 && *note == COMING);
        let node = self.node.borrow();
        c.is_large() && !coming && self.files_of(c).is_none() && node.as_ref().is_some_and(|n| c.origin != n.me().id && n.arriving(&c.sha256).is_none())
    }

    /// Fetches the newest clip's file, which is too large to come unasked.
    pub fn download(&self) {
        let newest = self.node.borrow().as_ref().and_then(|n| n.newest());
        let Some(c) = newest.filter(|c| self.can_download(c)) else { return };
        let room = settings::free_space().is_none_or(|free| free > c.size + 200_000_000);
        *self.asked_for.borrow_mut() = Some((c.sha256.clone(), if room { COMING } else { NO_ROOM }));
        self.refresh();
        if room {
            // It goes on the clipboard, unless something else is copied before it is here.
            self.last_sha.lock().unwrap().clone_from(&c.sha256);
            self.fetch(c, true);
        } else if !self.flyout.window().is_visible() {
            // Chosen from the tray menu: there is no panel to say it in.
            notify(format!("Couldn’t download {}", core::safe_file_name(c.title())), format!("{NO_ROOM}."), None);
        }
    }

    /// Fetches a clip's image or file and puts it on the clipboard. One that was `asked_for`
    /// ends up in Downloads in any case.
    fn fetch(&self, c: Clip, asked_for: bool) {
        let Some(node) = self.node.borrow().clone() else { return };
        // Sent again while this computer waits for the same file: who waits goes on, once.
        let Some(on_its_way) = OnItsWay::new(&node, &c.sha256) else { return };
        let hub = self.hub.borrow().clone().filter(|_| c.to.is_none());
        let last_sha = Arc::clone(&self.last_sha);
        self.rt.spawn(async move {
            let on_its_way = on_its_way;
            // The device that has it may have gone to sleep right after the copy.
            let dir = settings::blob_dir();
            let blob = if asked_for { node.fetch_blob_asked_for(&c, &dir).await } else { node.fetch_blob_patiently(&c, &dir).await };
            let sha = c.sha256.clone();
            let last = Arc::clone(&last_sha);
            let failed = move || {
                // It isn't on the clipboard: sent again, it counts as news.
                {
                    let mut last = last.lock().unwrap();
                    if *last == sha {
                        last.clear();
                    }
                }
                on_ui(move |a| {
                    a.asked_for.borrow_mut().take_if(|(s, _)| *s == sha);
                    a.refresh();
                })
            };
            let Some(blob) = blob else {
                drop(on_its_way);
                return failed();
            };
            if !asked_for && NO_FILES.load(Ordering::SeqCst) {
                return;
            }
            let busy = Busy::new();
            tokio::task::spawn_blocking(move || {
                let (_busy, _on_its_way) = (busy, on_its_way);
                let Some(dest) = save_download(&c, &blob, &node) else {
                    notify_unsaved(c.title(), &c.origin_name);
                    return failed();
                };
                // Not for the hub either once something newer was copied.
                let put = put_files(&dest, is_png(&c), &c.sha256, c.stamp, &last_sha);
                if put == Outcome::Overtaken {
                    if asked_for {
                        on_ui(move |a| {
                            notify_saved(&c, &dest[0]);
                            a.keep_files(&c.sha256, dest);
                            a.refresh();
                        });
                    }
                    return;
                }
                if let Some(h) = hub {
                    h.send(c.clone(), Some(if c.items.is_some() { blob } else { dest[0].clone() }));
                }
                on_ui(move |a| {
                    if put == Outcome::There { notify_received(&c, &dest[0]) } else { notify_saved(&c, &dest[0]) }
                    a.keep_files(&c.sha256, dest);
                    a.refresh();
                });
            });
        });
    }

    fn on_hub_item(&self, item: hub::Item) {
        let Some(node) = self.node.borrow().clone() else { return };
        // A peer's clip already went to the whole group directly. Its hub copy, which any of the
        // peers may have passed on, is there in case that didn't get through: not a text that did,
        // nor what was copied here, nor what something newer has replaced.
        let known = node.recent_clip(&item.sha256).filter(|c| is_from_peer(&node, &item) && c.to.is_none());
        let known = known.map(|c| (c.stamp, c.kind == "text" || c.origin == node.me().id || node.newest().is_some_and(|n| n.id != c.id)));
        // A hub doesn't say when something was copied, so it counts as copied when it arrives.
        let mut stamp = node.stamp_now();
        if let Some((copied, done)) = known.filter(|(copied, _)| stamp.saturating_sub(*copied) < 60_000) {
            if done {
                return;
            }
            stamp = copied;
        }
        self.apply_hub_item(item, stamp, Instant::now() + READ_FIRST, false);
    }

    /// As `apply_until`.
    fn apply_hub_item(&self, item: hub::Item, stamp: u64, end: Instant, not_here: bool) {
        let Some(node) = self.node.borrow().clone() else { return };
        let settings = self.settings.borrow().clone();
        if item.device == node.me().name || settings.paused {
            return;
        }
        if has_to_wait(stamp, end) {
            std::thread::spawn(move || {
                let stays = Copies::wait(stamp, end);
                on_ui(move |a| a.apply_hub_item(item, stamp, end, not_here || stays));
            });
            return;
        }
        self.not_sent.take();
        // A peer's clip isn't sent on again.
        let from_peer = is_from_peer(&node, &item);
        let text = (item.kind == "text").then(|| item.text.clone().unwrap_or_default());
        // Of several that waited, the last one ends up on the clipboard, whichever is first here.
        let not_here = not_here || self.from_hub.get() > stamp || node.newest().is_some_and(|n| n.stamp > stamp);
        {
            let mut last = self.last_sha.lock().unwrap();
            if *last == item.sha256 {
                return;
            }
            if !not_here {
                self.from_hub.set(stamp);
                last.clone_from(&item.sha256);
            }
            if let Some(t) = text.clone().filter(|_| !not_here) {
                put(&last, &self.last_sha, move || clip::write_text(&t, None, false));
            }
        }
        // Carry it into the peer group too, so new apps get what hub-only devices copy.
        let Some(h) = self.hub.borrow().clone() else { return };
        let last_sha = Arc::clone(&self.last_sha);
        if let Some(text) = text {
            self.rt.spawn_blocking(move || {
                let clip = {
                    // Unless something newer was copied by now.
                    let last = last_sha.lock().unwrap();
                    (!from_peer && (not_here || *last == item.sha256)).then(|| node.new_clip_since(stamp, Clip::text(text), None)).flatten()
                };
                on_ui(|a| a.refresh());
                if let Some(c) = clip {
                    h.overtaken_by(c.stamp);
                    node.push_all(&c);
                }
            });
            return;
        }
        if !settings.sync_files {
            return;
        }
        let busy = Busy::new();
        self.rt.spawn_blocking(move || {
            let _busy = busy;
            let name = item.filename.clone().unwrap_or_else(|| "clip".into());
            let dir = settings::downloads_dir();
            let (there, exists) = bundle::find_saved(&dir, &name, &item.sha256, item.size);
            let part = bundle::part_in(&dir);
            if !exists {
                match h.download(&item, &part) {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(e) => {
                        core::log(format!("couldn't save a file from the hub: {e}"));
                        return notify_unsaved(&name, &item.device);
                    }
                }
            }
            let mime = item.mime.clone().unwrap_or_else(|| "application/octet-stream".into());
            let kind = if item.kind == "image" { "image" } else { "file" };
            // A hub doesn't say so when a file is several, packed by another of the apps.
            let blob = settings::blob_dir().join(&item.sha256);
            let got = if exists { &there } else { &part };
            let several = (kind == "file" && bundle::is_ours(got) && std::fs::copy(got, &blob).is_ok())
                .then(|| bundle::unpack(got, &dir, true))
                .flatten();
            let items = several.as_ref().map(|f| f.len() as u32);
            let saved = match several {
                Some(files) => Ok((files, blob)),
                None if exists => Ok((vec![there.clone()], there)),
                None => bundle::move_in(&part, &dir, &name, &item.sha256).map(|dest| (vec![dest.clone()], dest)),
            };
            let _ = std::fs::remove_file(&part);
            let (files, dest) = match saved {
                Ok(s) => s,
                Err(e) => {
                    core::log(format!("couldn't save a file from the hub: {e}"));
                    return notify_unsaved(&name, &item.device);
                }
            };
            if !not_here && put_files(&files, kind == "image" && mime == "image/png", &item.sha256, stamp, &last_sha) == Outcome::Overtaken {
                return;
            }
            let size = dest.metadata().map(|m| m.len()).unwrap_or_default();
            // The clip before the panel is told: the file is shown with the clip it belongs to.
            let clip = {
                let last = last_sha.lock().unwrap();
                // As for text: what was copied here since stays the newest.
                let clip = Clip { items, ..Clip::file(kind, name, mime, item.sha256.clone(), size) };
                (!from_peer && (not_here || last.is_empty() || *last == item.sha256)).then(|| node.new_clip_since(stamp, clip, Some(&dest))).flatten()
            };
            on_ui(move |a| {
                a.keep_files(&item.sha256, files);
                a.refresh();
            });
            if let Some(c) = clip {
                h.overtaken_by(c.stamp);
                node.push_all(&c);
            }
        });
    }

    // ------------------------------------------------------------------ hub (until every device runs 1.0)

    fn pair_hub(&self, link: String) {
        let Some((url, token)) = hub::parse_link(&link) else {
            self.each(|g| g.set_hub_error("That isn’t a hub pairing link. It starts with http:// and ends with ?token=…".into()));
            return;
        };
        {
            let mut s = self.settings.borrow_mut();
            s.hub_url = Some(url.clone());
            s.hub_token = Some(token.clone());
            s.save();
        }
        self.each(|g| g.set_hub_error(SharedString::new()));
        self.start_hub(url, token);
    }

    fn start_hub(&self, url: String, token: String) {
        let Some(node) = self.node.borrow().clone() else { return };
        let h = hub::Hub::new(url, token, node.me().name, node);
        h.listen(|item| on_ui(move |a| a.on_hub_item(item)), |ok| on_ui(move |a| { a.hub_ok.set(ok); a.refresh(); }));
        // Pairing again, with this hub or another, takes the place of the listener before.
        if let Some(old) = self.hub.borrow_mut().replace(h) {
            old.stop();
        }
        self.refresh();
    }

    fn unpair_hub(&self) {
        {
            let mut s = self.settings.borrow_mut();
            s.hub_url = None;
            s.hub_token = None;
            s.save();
            Settings::flush();
            Settings::forget_unreadable();
        }
        // Nothing more is sent to the hub or taken from it.
        if let Some(h) = self.hub.borrow_mut().take() {
            h.stop();
        }
        self.hub_ok.set(false);
        self.refresh();
    }

    // ------------------------------------------------------------------ actions

    /// `plain` leaves out the formatting of a text.
    fn copy_clip(&self, plain: bool) {
        let Some(node) = self.node.borrow().clone() else { return };
        let Some(c) = node.newest() else { return };
        let _ = self.flyout.hide();
        self.not_sent.take();
        let mut last = self.last_sha.lock().unwrap();
        last.clone_from(&c.sha256);
        if c.kind == "text" {
            let (text, html) = (c.text.unwrap_or_default(), c.html.filter(|_| !plain));
            if put(&last, &self.last_sha, move || clip::write_text(&text, html.as_deref(), false)) {
                self.paste();
            }
        } else if let Some(f) = self.files_of(&c) {
            let last_sha = Arc::clone(&self.last_sha);
            self.rt.spawn_blocking(move || {
                let picture = is_png(&c).then(|| clip::picture(&f[0])).flatten();
                let last = last_sha.lock().unwrap();
                // Unless something else came in between.
                if *last == c.sha256 && put_picture_or_files(picture, &f, &last, &last_sha) {
                    on_ui(|a| a.paste());
                }
            });
        }
    }

    /// Opens the newest clip in the browser, if it's a web address.
    pub fn open_link(&self) {
        let newest = self.node.borrow().as_ref().and_then(|n| n.newest());
        if let Some(link) = newest.as_ref().and_then(core::link) {
            let _ = self.flyout.hide();
            if let Err(e) = open::that_detached(link) {
                core::log(format!("couldn't open the link: {e}"));
            }
        }
    }

    fn show_file(&self) {
        let newest = self.node.borrow().as_ref().and_then(|n| n.newest());
        if let Some(f) = newest.and_then(|c| self.files_of(&c)) {
            reveal(&f[0]);
        }
    }

    /// Copies one of the recent clips again: it goes on the clipboard here and becomes the
    /// newest clip everywhere. While paused, only on the clipboard, as with "Copy".
    pub fn copy_recent(&self, sha: &str, plain: bool) {
        let Some(node) = self.node.borrow().clone() else { return };
        let Some(mut c) = node.recent_clip(sha) else { return };
        c.html.take_if(|_| plain);
        self.not_sent.take();
        let newest = node.newest().map(|n| n.id);
        let to = CopiedHere { stamp: node.stamp_now(), late: false, node, hub: self.hub.borrow().clone(), sync_files: true, paused: self.settings.borrow().paused, silent: None, changes: 0 };
        let paused = to.paused;
        if c.kind == "text" {
            let _ = self.flyout.hide();
            let last = Arc::clone(&self.last_sha);
            // On the UI thread like every text, but the sending isn't.
            let mut last = last.lock().unwrap();
            last.clone_from(&c.sha256);
            let (text, html) = (c.text.clone().unwrap_or_default(), c.html.clone());
            if put(&last, &self.last_sha, move || clip::write_text(&text, html.as_deref(), false)) {
                self.paste();
            }
            if !paused {
                send_everywhere(to.node.new_clip_again(c), None, to);
            }
            return;
        }
        let noted = |note: &RefCell<Option<(String, &'static str)>>, what| note.borrow().as_ref().is_some_and(|(s, note)| s == sha && *note == what);
        if noted(&self.recent_note, FETCHING) || noted(&self.asked_for, COMING) {
            return;
        }
        *self.recent_note.borrow_mut() = Some((c.sha256.clone(), FETCHING));
        self.refresh();
        let (known, last_sha) = (self.files_of(&c).unwrap_or_default(), Arc::clone(&self.last_sha));
        let opening = self.openings.get();
        let (last_then, changes) = (last_sha.lock().unwrap().clone(), CHANGES.load(Ordering::SeqCst));
        self.rt.spawn_blocking(move || {
            let fetched = to.node.fetch_listed_result(&c, &known, &settings::blob_dir());
            // Taken off the list meanwhile: then it isn't wanted any more, here or on another device.
            let listed = || to.node.recent_clip(&c.sha256).is_some();
            let found = fetched.and_then(|(blob, from_known)| {
                // What was copied or saved is pasted as long as nothing in it has changed.
                let same = match c.items {
                    Some(_) => from_known || bundle::sha256(&known, &settings::blob_dir()).as_ref() == Some(&c.sha256),
                    None => from_known || known.first().is_some_and(|f| *f == blob || core::sha256_file(f).is_ok_and(|(s, _)| s == c.sha256)),
                };
                let files = if same { known } else if listed() { pasteable(&c, blob.clone(), Some(&to.node))? } else { return None };
                Some((blob, files))
            });
            if !listed() {
                on_ui(move |a| {
                    a.recent_note.borrow_mut().take_if(|(s, _)| *s == c.sha256);
                    a.refresh();
                });
                return;
            }
            let Some((blob, files)) = found else {
                on_ui(move |a| {
                    notify_gone(&c);
                    *a.recent_note.borrow_mut() = Some((c.sha256, "None of your devices that are on has it any more"));
                    a.refresh();
                });
                return;
            };
            let picture = is_png(&c).then(|| clip::picture(&files[0])).flatten();
            let mut last = last_sha.lock().unwrap();
            // Something newer came while it was fetched, or was copied here, a password even:
            // that stays.
            let current = listed() && to.node.newest().map(|n| n.id) == newest && *last == last_then && CHANGES.load(Ordering::SeqCst) == changes;
            let mut there = false;
            if current {
                last.clone_from(&c.sha256);
                there = put_picture_or_files(picture, &files, &last, &last_sha);
            }
            let sha = c.sha256.clone();
            if current && !paused {
                let path = if c.items.is_some() { blob } else { files[0].clone() };
                if let Some(clip) = to.node.listed_clip_again(c) {
                    send_everywhere(clip, Some((path, files.clone())), to);
                }
            }
            drop(last);
            on_ui(move |a| {
                // Unless another one is being fetched by now.
                a.recent_note.borrow_mut().take_if(|(s, _)| *s == sha);
                a.keep_files(&sha, files);
                // Someone who closed it while the file was fetched is doing something else, and may
                // have opened it again for that. Someone who removed the clip just now still uses it.
                let listed = a.node.borrow().as_ref().is_some_and(|n| n.recent_clip(&sha).is_some());
                if current && listed && a.flyout.window().is_visible() && a.openings.get() == opening {
                    let _ = a.flyout.hide();
                    if there {
                        a.paste();
                    }
                }
                a.refresh();
            });
        });
    }

    /// Pins a clip in the list, or unpins it. "" is the newest one.
    fn pin(&self, sha: &str) {
        if let Some(n) = self.node.borrow().as_ref() {
            if let Some(c) = n.recent().into_iter().find(|c| sha.is_empty() || c.sha256 == sha) {
                // Ctrl+P does nothing to a picture, a file or a very long text.
                if c.pinned || c.can_pin {
                    let done = n.pin(&c.sha256, !c.pinned) || c.pinned;
                    note_pin(&mut self.recent_note.borrow_mut(), c.sha256, done);
                }
            }
        }
        self.refresh();
    }

    /// Forgets one of the recent clips. If its row has the keyboard, the next one gets it, or the
    /// one above if it was the last.
    fn remove_recent(&self, sha: &str) {
        if !self.node.borrow().as_ref().is_some_and(|n| n.remove_recent(sha, &settings::blob_dir())) {
            return;
        }
        self.recent_note.borrow_mut().take_if(|(s, _)| s == sha);
        let panel = self.flyout.global::<AppState>();
        let (at, rows) = (panel.get_at(), slint::Model::row_count(&*self.recent) as i32);
        if rows > 1 && usize::try_from(at).ok().and_then(|i| slint::Model::row_data(&*self.recent, i)).is_some_and(|r| r.sha == sha) {
            panel.set_at(if at + 1 < rows { at + 1 } else { at - 1 });
        }
        self.forget_gone();
        self.refresh();
    }

    /// Forgets the recent clips except the newest one and what is pinned.
    pub fn clear_recent(&self) {
        if let Some(n) = self.node.borrow().as_ref() {
            n.clear_recent(&settings::blob_dir());
        }
        self.recent_note.take();
        self.forget_gone();
        self.refresh();
    }

    /// Where a clip's file is on this computer, or its files, once it was copied or fetched
    /// here. No other clip's file stands in for one that hasn't arrived. Never an empty list.
    fn files_of(&self, c: &Clip) -> Option<Vec<PathBuf>> {
        self.files.borrow().get(&c.sha256).cloned()
    }

    /// Remembers where a clip's files are, for as long as the clip is one of the recent ones.
    fn keep_files(&self, sha: &str, paths: Vec<PathBuf>) {
        self.asked_for.borrow_mut().take_if(|(s, _)| s == sha);
        self.files.borrow_mut().insert(sha.to_string(), paths);
        // A picture that couldn't be read where it was may be now.
        if matches!(self.pictures.borrow().get(sha), Some(Preview::Failed)) {
            self.pictures.borrow_mut().remove(sha);
        }
        self.forget_gone();
    }

    /// Forgets the files and pictures of clips that aren't in the list any more.
    fn forget_gone(&self) {
        let recent = self.node.borrow().as_ref().map(|n| n.recent()).unwrap_or_default();
        let listed = |sha: &String| recent.iter().any(|c| c.sha256 == *sha);
        self.files.borrow_mut().retain(|s, _| listed(s));
        self.pictures.borrow_mut().retain(|s, _| listed(s));
    }

    fn toggle_pause(&self) {
        let paused = !self.settings.borrow().paused;
        self.settings.borrow_mut().paused = paused;
        self.settings.borrow().save();
        self.want_files();
        self.refresh();
    }

    fn set_sync_files(&self, v: bool) {
        self.settings.borrow_mut().sync_files = v;
        self.settings.borrow().save();
        self.want_files();
    }

    /// Images and files are wanted from now on, or not any more.
    fn want_files(&self) {
        let most = most_along(&self.settings.borrow());
        NO_FILES.store(most == 0, Ordering::SeqCst);
        if let Some(n) = self.node.borrow().as_ref() {
            n.take_files(most, &settings::blob_dir());
        }
    }

    fn set_auto_update(&self, v: bool) {
        self.settings.borrow_mut().auto_update = v;
        self.settings.borrow().save();
    }

    /// The panel opens when these keys are pressed in any app.
    fn set_shortcut(&self, which: usize) {
        self.settings.borrow_mut().shortcut = which;
        self.settings.borrow().save();
        self.hear_shortcut();
    }

    fn hear_shortcut(&self) {
        #[cfg(windows)]
        {
            let which = self.settings.borrow().shortcut;
            let taken = !clip::shortcut(which, || on_ui(|a| a.toggle_panel()));
            self.each(|g| {
                g.set_shortcuts(ModelRc::new(VecModel::from(clip::SHORTCUTS.map(SharedString::from).to_vec())));
                g.set_shortcut(which as i32);
                g.set_shortcut_taken(taken);
            });
        }
        #[cfg(not(windows))]
        {
            // The one before it ends first: the desktop knows both by the same name.
            self.keys.take();
            let turn = self.keys_turn.get() + 1;
            self.keys_turn.set(turn);
            let on = self.settings.borrow().shortcut > 0;
            self.each(|g| {
                g.set_keys_on(on);
                g.set_keys_hint(if hypr::available() { KEYS_HINT_HYPRLAND } else if on { "Your desktop asks which keys to use." } else { KEYS_HINT }.into());
            });
            if on {
                self.keys.replace(Some(keys::listen(move |heard| on_ui(move |a| a.keys_said(turn, heard)))));
            }
        }
    }

    #[cfg(not(windows))]
    fn keys_said(&self, turn: u32, heard: keys::Heard) {
        if turn != self.keys_turn.get() {
            return;
        }
        let hint = match heard {
            keys::Heard::Pressed(token) => return self.toggle_panel_with(token),
            keys::Heard::Keys(_) if hypr::available() => KEYS_HINT_HYPRLAND.into(),
            keys::Heard::Keys(keys) if keys.is_empty() => "Choose the keys in your desktop’s settings.".into(),
            keys::Heard::Keys(keys) => format!("{keys}. You can change the keys in your desktop’s settings."),
            keys::Heard::Refused => return self.set_shortcut(0),
            keys::Heard::Failed(why) => {
                tailclip_core::log(format!("no keys from the desktop: {why}"));
                "Your desktop didn’t set up the keys. TailClip tries again when it next starts.".into()
            }
        };
        self.each(|g| {
            g.set_keys_available(true);
            g.set_keys_hint(hint.as_str().into());
        });
    }

    /// Opens or closes the panel. The token, from the desktop that heard the keys, lets the
    /// panel have the keyboard on Wayland. Slint takes it from here for its next window, which it
    /// makes later, and then clears it.
    #[cfg(not(windows))]
    fn toggle_panel_with(&self, token: Option<String>) {
        const TOKEN: &str = "XDG_ACTIVATION_TOKEN";
        if let Some(token) = token.filter(|t| !t.contains('\0') && std::env::var_os("WAYLAND_DISPLAY").is_some()) {
            std::env::set_var(TOKEN, token);
        }
        self.toggle_panel();
        if !self.flyout.window().is_visible() {
            std::env::remove_var(TOKEN);
        }
    }

    /// Opens the panel, or closes it, without a click on the tray icon.
    fn toggle_panel(&self) {
        #[cfg(windows)]
        {
            // One that is open without the keyboard gets it, and stays.
            if !self.flyout.window().is_visible() || self.flyout_focused.get() {
                let from = clip::window_in_front();
                // Where the tray icons are, as if one at the edge had been clicked.
                self.toggle_flyout(f64::NAN, f64::INFINITY, f64::INFINITY);
                self.pastes_into.set(from);
            } else {
                self.pastes_into.set(clip::window_in_front());
            }
            use slint::winit_030::WinitWindowAccessor;
            if self.flyout.window().is_visible() {
                self.flyout.window().with_winit_window(|w| w.focus_window());
            }
        }
        #[cfg(not(windows))]
        self.toggle_flyout_here();
    }

    fn set_paste(&self, v: bool) {
        self.settings.borrow_mut().paste = v;
        self.settings.borrow().save();
    }

    /// Pastes what is on the clipboard now into the app the panel was opened from, if the user
    /// wants that. Call it once the panel is closed.
    fn paste(&self) {
        let window = self.pastes_into.take();
        #[cfg(windows)]
        if window != 0 && self.settings.borrow().paste {
            clip::paste_into(window);
        }
        #[cfg(not(windows))]
        let _ = window;
    }

    fn set_login(&self, on: bool) {
        set_login_item(on);
        self.refresh();
    }

    fn notice_clicked(&self) {
        match self.notice.get() {
            // Asks for the password in the system's own dialog (polkit), not a terminal.
            Notice::Firewall => drop(self.rt.spawn_blocking(|| {
                let ok = open_firewall();
                on_ui(move |a| {
                    a.firewall_blocked.set(!ok && firewall_blocked());
                    a.refresh();
                });
            })),
            Notice::Update | Notice::UpdateByHand => self.install_update(),
            Notice::TailscaleOff => drop(open::that_detached("tailscale:")),
            Notice::NoTailscale => drop(open::that_detached("https://tailscale.com/download")),
            Notice::TailscaleSilent | Notice::PortTaken | Notice::Updating | Notice::Nothing => {}
        }
    }

    fn check_updates(&self, by_user: bool) {
        if self.updating.get() {
            return;
        }
        // Known already: the user's click installs it. The timer goes on looking, for a newer
        // one still, and so that one that couldn't be installed gets another chance.
        if by_user && self.update.borrow().is_some() {
            return self.install_update();
        }
        let now = chrono::Utc::now().timestamp();
        if !by_user && !update::check_due(now - self.update_answered.get(), self.update_tried.get().map(|t| t.elapsed())) {
            return;
        }
        self.update_tried.set(Some(Instant::now()));
        if self.update.borrow().is_none() {
            self.each(|g| g.set_update_note("Checking…".into()));
        }
        self.rt.spawn_blocking(move || {
            let found = update::latest();
            on_ui(move |a| {
                if a.updating.get() || (found.is_err() && a.update.borrow().is_some()) {
                    return;
                }
                let note = match &found {
                    Ok(Some(_)) => "",
                    Ok(None) => "You’re on the latest version.",
                    Err(_) => "Couldn’t check for updates.",
                };
                if found.is_ok() {
                    a.update_answered.set(now);
                }
                let found = found.ok().flatten();
                a.update_by_hand.set(found.as_ref().is_some_and(|f| !f.installable()));
                *a.update.borrow_mut() = found;
                a.each(|g| g.set_update_note(note.into()));
                a.refresh();
            });
        });
    }

    /// Installs the update that was found, if that is switched on and nobody is there to mind.
    fn update_alone(&self) {
        let Some(found) = self.update.borrow().clone() else { return };
        if !update::ALONE || self.updating.get() || self.update_by_hand.get() || self.in_sight() {
            return;
        }
        {
            let settings = self.settings.borrow();
            let offline = self.update_offline.get().map(|t| t.elapsed());
            if !settings.auto_update || !update::may_start_alone(&found.url, settings.auto_tried.as_deref(), offline, update::unused_for()) {
                return;
            }
        }
        // Someone may be waiting for a file at another device.
        let node = self.node.borrow().clone();
        self.install_update_when(move || {
            while BUSY.load(Ordering::SeqCst) > 0 || node.as_ref().is_some_and(|n| n.is_fetching()) {
                std::thread::sleep(Duration::from_secs(1));
            }
            // Someone came back during the download. The next quiet moment will do.
            if !update::is_unused() {
                return false;
            }
            // Written down before it starts, as the installer ends this process, and not earlier: a
            // download that was cut off by switching off says nothing about the update.
            let (url, (done, saved)) = (found.url.clone(), mpsc::channel());
            on_ui(move |a| {
                a.settings.borrow_mut().auto_tried = Some(url);
                a.settings.borrow().save();
                let _ = done.send(());
            });
            saved.recv().is_ok()
        });
    }

    fn install_update(&self) {
        self.install_update_when(|| true);
    }

    /// Installs the update that was found and starts it. If that doesn't work, the next click
    /// opens the download in the browser. `ready` waits for the moment to do it, or says that
    /// this isn't one.
    fn install_update_when(&self, ready: impl Fn() -> bool + Send + 'static) {
        let Some(found) = self.update.borrow().clone() else { return };
        if self.updating.get() {
            return;
        }
        if self.update_by_hand.get() {
            let _ = open::that_detached(&found.url);
            return;
        }
        self.updating.set(true);
        self.each(|g| g.set_update_note("".into()));
        self.refresh();
        let node = self.node.borrow().clone();
        // The installer may end this process.
        let ready = move || {
            let now = ready();
            if let Some(n) = node.as_ref().filter(|_| now) {
                n.flush();
            }
            if now {
                Settings::flush();
            }
            now
        };
        self.rt.spawn_blocking(move || {
            let done = update::install(&found, ready);
            on_ui(move |a| {
                match done {
                    Ok(()) => {
                        let _ = slint::quit_event_loop();
                        return;
                    }
                    Err(update::Failed::Cancelled) => {}
                    Err(update::Failed::Offline(e)) => {
                        core::log(format!("update: {e}"));
                        a.update_offline.set(Some(Instant::now()));
                        a.each(|g| g.set_update_note("Couldn’t download the update.".into()));
                    }
                    Err(update::Failed::Other(e)) => {
                        core::log(format!("update: {e}"));
                        a.update_by_hand.set(true);
                        a.each(|g| g.set_update_note("Couldn’t install the update.".into()));
                    }
                }
                a.updating.set(false);
                a.refresh();
            });
        });
    }
}

// ---------------------------------------------------------------------- clipboard work, off the UI thread

/// Reads what was copied on this computer and sends it everywhere.
fn share_copy(to: CopiedHere, last_sha: &Mutex<String>) {
    let (changes, mut stamp, late) = (to.changes, to.stamp, to.late.then(|| Arc::clone(&to.node)));
    if let Some(stays) = share_if_wanted(to, last_sha) {
        // One that isn't sent and may be the older one doesn't keep a clip off the clipboard.
        if late.is_some_and(|n| n.newest().is_none_or(|c| c.stamp != stamp)) {
            stamp = 0;
        }
        Copies::are_settled(changes, stamp, stays);
    }
}

/// Returns whether what was copied belongs on the clipboard, also if it isn't sent: not if it was
/// nothing, or nothing new. None if something else has been copied since.
fn share_if_wanted(to: CopiedHere, last_sha: &Mutex<String>) -> Option<bool> {
    // Tells the panel why it isn't sent, or not all of it.
    let not_sent = |why: Option<String>| {
        on_ui(move |a| {
            if a.not_sent.replace(why.clone()) != why {
                a.refresh();
            }
        })
    };
    not_sent(None);
    if to.paused {
        // GNOME brings a password back once the app it came from has closed, without its mark.
        // The clipboard code only knows it again if it has seen it, so it is read, and dropped.
        #[cfg(not(windows))]
        drop(clip::read());
        return Some(true);
    }
    // Not something to send, but the last clip isn't on the clipboard any more: it counts as
    // news again, and a file still on its way must not replace what was copied.
    // Unless a newer clip is there by now: it doesn't wait for a large file to be read.
    let before = last_sha.lock().unwrap().clone();
    let not_ours_to_send = || {
        let mut last = last_sha.lock().unwrap();
        if *last == before {
            last.clear();
        }
        Some(true)
    };
    // None if it's nothing new: what we put there ourselves, the same thing copied again, or
    // something that took so long to read that another device's clip is newer by now.
    let share = |clip: Clip, file: Option<&Path>| {
        // Held until this copy is the newest clip, so what arrives in between is judged against it.
        let mut last = last_sha.lock().unwrap();
        if *last == clip.sha256 {
            return None;
        }
        let clip = to.node.new_clip_since(to.stamp, clip, file)?;
        // Not if this computer alone was given something meanwhile: that is on the clipboard.
        if to.node.newest().is_some_and(|n| n.id == clip.id) {
            last.clone_from(&clip.sha256);
        }
        Some(clip)
    };
    if let Some(app) = &to.silent {
        not_sent(Some(format!("What you copied last stays on this computer: you turned off sending from {app}.")));
        return not_ours_to_send();
    }
    let changes = to.changes;
    let _busy = Busy::new();
    let copied = clip::read();
    // Something else is there by now, perhaps from an app that doesn't send. Its turn is next.
    if CHANGES.load(Ordering::SeqCst) != changes {
        return None;
    }
    Copies::were_read(changes, to.stamp);
    // Several files, or a folder, go together. If they are too much for that, the first file
    // still goes, as from versions that never sent more.
    let bundle = match &copied {
        Some(clip::Copied::Files(files)) if to.sync_files && (files.len() > 1 || files[0].is_dir()) => {
            if are_ours(files, &last_sha.lock().unwrap()) {
                return Some(false);
            }
            bundle::pack(files, &settings::blob_dir()).unwrap_or_else(|e| {
                core::log(format!("couldn't pack what was copied: {e}"));
                None
            })
        }
        _ => None,
    };
    let (clip, path) = match copied {
        Some(clip::Copied::Text(t, html)) => {
            if t.len() > core::MAX_TEXT {
                not_sent(Some("What you copied last wasn’t sent: a text can have up to 8 MB.".into()));
                return not_ours_to_send();
            }
            (share(Clip::rich(t, html), None), None)
        }
        Some(clip::Copied::Image(png)) if to.sync_files => {
            let sha = core::sha256_hex(&png);
            if *last_sha.lock().unwrap() == sha {
                return Some(false);
            }
            let path = settings::blob_dir().join(&sha);
            if std::fs::write(&path, &png).is_err() {
                return not_ours_to_send();
            }
            to.node.prune(&settings::blob_dir(), &sha);
            let name = chrono::Local::now().format("Screenshot %Y-%m-%d at %H.%M.%S.png").to_string();
            let clip = Clip::file("image", name, "image/png".into(), sha, png.len() as u64);
            (share(clip, Some(&path)), Some((path.clone(), vec![path])))
        }
        Some(clip::Copied::Files(files)) if to.sync_files => {
            if let Some(b) = bundle {
                to.node.prune(&settings::blob_dir(), &b.sha256);
                let Some(clip) = share(Clip::bundle(&b), Some(&b.path)) else {
                    on_ui(|a| a.refresh());
                    return Some(false);
                };
                if b.unreadable > 0 {
                    core::log(format!("{} files or folders can't be read and weren't sent", b.unreadable));
                    let sha = b.sha256.clone();
                    on_ui(move |a| *a.left_out.borrow_mut() = Some((sha, b.unreadable)));
                    notify_left_out(b.unreadable);
                }
                send_everywhere(clip, Some((b.path, files)), to);
                return Some(true);
            }
            // One that arrives everywhere, or one alone that others can ask for.
            let most = if files.len() == 1 { core::MAX_FILE } else { core::MAX_UNASKED };
            let too_much = (files.len() > 1 || files[0].is_dir()) && bundle::is_too_much(&files);
            let Some(f) = files.iter().find(|f| f.metadata().is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= most)).cloned() else {
                not_sent(Some(if too_much { format!("What you copied last wasn’t sent: {TOGETHER}") } else { why_not(&files[0]) }));
                return not_ours_to_send();
            };
            let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
            // Reading gigabytes takes a while. What is copied meanwhile takes over, and mustn't wait.
            let same = || CHANGES.load(Ordering::SeqCst) == changes;
            let Ok((sha, size)) = core::sha256_file_while(&f, same) else {
                if !same() {
                    return None;
                }
                not_sent(Some(why_not(&f)));
                return not_ours_to_send();
            };
            let mime = core::mime_for(&name).to_string();
            let kind = if mime.starts_with("image/") { "image" } else { "file" };
            let part = too_much.then(|| (sha.clone(), format!("Only “{name}” was sent: {TOGETHER}")));
            let clip = share(Clip::file(kind, name, mime, sha, size), Some(&f));
            // Or it was sent before.
            if let Some((_, why)) = part.filter(|(sha, _)| clip.is_some() || *last_sha.lock().unwrap() == *sha) {
                not_sent(Some(why));
            }
            (clip, Some((f.clone(), vec![f])))
        }
        // Emptied, or its app is gone or hangs.
        None => {
            not_ours_to_send();
            return Some(false);
        }
        _ => return not_ours_to_send(),
    };
    let news = clip.is_some();
    match clip {
        Some(clip) => send_everywhere(clip, path, to),
        None => on_ui(|a| a.refresh()),
    }
    Some(news)
}

const TOGETHER: &str = "files and folders can have up to 150 MB and 2,000 items together.";

/// Why a file that was copied alone wasn't sent.
fn why_not(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    match file.metadata() {
        Ok(m) if m.is_file() && m.len() > core::MAX_FILE => format!("“{name}” wasn’t sent: a file can have up to 2 GB."),
        Ok(m) if m.is_file() && m.len() == 0 => format!("“{name}” wasn’t sent: it’s empty."),
        Ok(m) if !m.is_file() => format!("“{name}” couldn’t be sent."),
        _ => format!("“{name}” wasn’t sent: TailClip can’t read it."),
    }
}

/// Sends a clip to the other devices and the hub, and shows it here.
/// `file` is what the hub gets, and where the clip's files are on this computer.
fn send_everywhere(clip: Clip, file: Option<(PathBuf, Vec<PathBuf>)>, to: CopiedHere) {
    // At the same time, so a hub or a device that doesn't answer holds up nobody else.
    if let Some(h) = to.hub {
        h.send(clip.clone(), file.as_ref().map(|(path, _)| path.clone()));
    }
    let node = to.node;
    let file = file.map(|(_, files)| (clip.sha256.clone(), files));
    let busy = Busy::new();
    std::thread::spawn(move || {
        let _busy = busy;
        node.push_all(&clip)
    });
    on_ui(move |a| {
        if let Some((sha, files)) = file {
            a.keep_files(&sha, files);
        }
        a.refresh();
    });
}

/// The files TailClip put on the clipboard last.
struct Put {
    /// The clip they came with.
    sha: String,
    files: Vec<PathBuf>,
    /// How they were then, see `bundle::state_of`.
    state: Option<Vec<(PathBuf, u64, SystemTime)>>,
}

static PUT: Mutex<Put> = Mutex::new(Put { sha: String::new(), files: Vec::new(), state: None });

fn write_files(paths: &[PathBuf], sha: &str) -> bool {
    *PUT.lock().unwrap() = Put { sha: sha.to_string(), files: paths.to_vec(), state: bundle::state_of(paths) };
    clip::write_files(paths)
}

/// Whether these are the files of the last clip, as TailClip put them there and unchanged since.
/// Packed again they may differ from what arrived: one of them is "a (2).pdf" here if there was
/// an "a.pdf".
fn are_ours(files: &[PathBuf], last_sha: &str) -> bool {
    let put = PUT.lock().unwrap();
    put.sha == last_sha && put.files == files && put.state.is_some() && put.state == bundle::state_of(files)
}

/// Whether a clip is from the last day: an older one isn't what someone still waits for.
fn is_recent(c: &Clip) -> bool {
    chrono::DateTime::parse_from_rfc3339(&c.created_at).is_ok_and(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_hours() < 24)
}

/// Saves a clip's file from TailClip's own folder in Downloads, under the clip's name, or the
/// files that were copied together. A bundle that can't be unpacked is saved as the ZIP it is.
fn save_download(c: &Clip, blob: &Path, node: &Node) -> Option<Vec<PathBuf>> {
    if let Some(files) = c.items.and_then(|_| bundle::unpack(blob, &settings::downloads_dir(), true)) {
        return Some(files);
    }
    let (dir, name) = (settings::downloads_dir(), c.name.as_deref().unwrap_or("clip"));
    // A large one isn't kept twice.
    let moves = c.is_large() && blob.starts_with(settings::blob_dir());
    let moved = if moves { bundle::move_in(blob, &dir, name, &c.sha256).ok() } else { None };
    let dest = match moved.map_or_else(|| bundle::copy_in(blob, &dir, name, &c.sha256), Ok) {
        Ok(dest) => dest,
        Err(e) => {
            core::log(format!("couldn't save a file: {e}"));
            return None;
        }
    };
    if moves {
        node.moved(&c.sha256, &dest);
        let _ = std::fs::remove_file(blob);
    }
    Some(vec![dest])
}

/// A clip's file where it can be pasted from. TailClip's own folder names files by their
/// hash, which is fine for a picture's contents but not for a file someone pastes; that one
/// has to be in Downloads, and is put there if `save` has the node that keeps track of it.
fn pasteable(c: &Clip, blob: PathBuf, save: Option<&Node>) -> Option<Vec<PathBuf>> {
    if is_png(c) || !blob.starts_with(settings::blob_dir()) {
        return Some(vec![blob]);
    }
    if let Some(node) = save {
        return save_download(c, &blob, node);
    }
    if let Some(files) = c.items.and_then(|_| bundle::unpack(&blob, &settings::downloads_dir(), false)) {
        return Some(files);
    }
    let size = blob.metadata().ok().map(|m| m.len());
    let (dest, exists) = bundle::find_saved(&settings::downloads_dir(), c.name.as_deref().unwrap_or("clip"), &c.sha256, size);
    exists.then(|| vec![dest])
}

/// The apps to choose from: the ones that were turned off and the ones used lately, by name.
fn app_rows(silent: &[Source], used: &[Source]) -> Vec<AppRow> {
    let row = |a: &Source, sends| AppRow { id: a.id.clone().into(), name: a.name.clone().into(), sends };
    let sending = used.iter().filter(|u| silent.iter().all(|s| s.id != u.id)).map(|a| row(a, true));
    let mut rows: Vec<_> = silent.iter().map(|a| row(a, false)).chain(sending).collect();
    rows.sort_by_key(|r| (r.name.to_lowercase(), r.id.clone()));
    rows
}

/// Brings a list in the panel up to date. Only rows that changed are touched, and one that is
/// still about the `same` thing moves with it, so the row under the pointer or with the keyboard
/// focus stays what it is.
fn show_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, same: fn(&T, &T) -> bool, rows: Vec<T>) {
    use slint::Model;
    let n = rows.len();
    for (i, row) in rows.into_iter().enumerate() {
        match (i..model.row_count()).find(|&j| model.row_data(j).is_some_and(|old| same(&old, &row))) {
            Some(j) => {
                (i..j).for_each(|_| { model.remove(i); });
                if model.row_data(i).as_ref() != Some(&row) {
                    model.set_row_data(i, row);
                }
            }
            None => model.insert(i, row),
        }
    }
    while model.row_count() > n {
        model.remove(model.row_count() - 1);
    }
}

/// Whether the hub has this from one of the group's devices.
fn is_from_peer(node: &Node, item: &hub::Item) -> bool {
    node.state.lock().unwrap().peers.values().any(|p| p.info.name == item.device)
}

/// Whether a clip with this stamp has to wait for what was copied here before it, see `Copies`.
/// To call with `last_sha` held, right before the clip is put on the clipboard.
fn has_to_wait(stamp: u64, end: Instant) -> bool {
    clip::catch_up();
    COPIES.lock().unwrap().keep_waiting(stamp) && Instant::now() < end
}

/// What became of files that were to go on the clipboard.
#[derive(PartialEq)]
enum Outcome {
    There,
    /// Something that stays on this computer was copied since, a password for one. The other
    /// devices never hear of that and still want the files.
    OnlySaved,
    /// A newer clip has come.
    Overtaken,
}

/// Puts files from another device on the clipboard, unless something newer was copied
/// while it was on its way.
fn put_files(paths: &[PathBuf], as_picture: bool, sha: &str, stamp: u64, last_sha: &Arc<Mutex<String>>) -> Outcome {
    let picture = as_picture.then(|| clip::picture(&paths[0])).flatten();
    let (end, mut newer) = (Instant::now() + READ_FIRST, false);
    let last = loop {
        let last = last_sha.lock().unwrap();
        if *last != sha {
            return if last.is_empty() { Outcome::OnlySaved } else { Outcome::Overtaken };
        }
        // A large file that is still being hashed: that isn't the newest clip yet.
        if newer {
            return Outcome::OnlySaved;
        }
        if !has_to_wait(stamp, end) {
            break last;
        }
        drop(last);
        newer = Copies::wait(stamp, end);
    };
    put_picture_or_files(picture, paths, &last, last_sha);
    Outcome::There
}

/// Whether it is there now, as with `put`.
fn put_picture_or_files(picture: Option<clip::Picture>, files: &[PathBuf], sha: &str, last_sha: &Arc<Mutex<String>>) -> bool {
    match picture {
        Some(p) => put(sha, last_sha, move || clip::write_picture(&p)),
        None => {
            let (files, of) = (files.to_vec(), sha.to_string());
            put(sha, last_sha, move || write_files(&files, &of))
        }
    }
}

/// Puts something on the clipboard with `write`, which returns false while another app doesn't
/// let go of it: then it goes on trying for a while. `sha` is what `last_sha` says, which the
/// caller holds. Once it says something else, or another app has copied something, this is no
/// longer what belongs there. Returns whether it is there already.
fn put(sha: &str, last_sha: &Arc<Mutex<String>>, write: impl Fn() -> bool + Send + 'static) -> bool {
    let changes = CHANGES.load(Ordering::SeqCst);
    if write() {
        return true;
    }
    let (sha, last_sha) = (sha.to_string(), Arc::clone(last_sha));
    std::thread::spawn(move || {
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(250));
            let last = last_sha.lock().unwrap();
            if *last != sha || CHANGES.load(Ordering::SeqCst) != changes || write() {
                return;
            }
        }
        core::log("another app keeps the clipboard to itself; the last clip isn't on it");
        // Sent again, it counts as news.
        let mut last = last_sha.lock().unwrap();
        if *last == sha {
            last.clear();
        }
    });
    false
}

// ---------------------------------------------------------------------- helpers

fn platform_label(p: &str) -> &'static str {
    match p {
        "macos" => "Mac",
        "windows" => "Windows",
        "linux" => "Linux",
        "android" => "Android",
        _ => "Device",
    }
}

fn relative_time(iso: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(iso) else { return String::new() };
    let (t, now) = (t.with_timezone(&chrono::Local), chrono::Local::now());
    time_ago((now - t).num_seconds(), t.naive_local(), now.naive_local())
}

/// `seconds` is apart: in the night when the clocks go back, they show the same hour twice.
fn time_ago(seconds: i64, t: chrono::NaiveDateTime, now: chrono::NaiveDateTime) -> String {
    match (seconds, (now.date() - t.date()).num_days()) {
        (s, _) if s < 45 => "just now".into(),
        (s, _) if s < 3600 => format!("{} min ago", (s / 60).max(1)),
        (_, 0) => t.format("%H:%M").to_string(),
        (_, 1) => t.format("yesterday, %H:%M").to_string(),
        _ => t.format("%b %-d").to_string(),
    }
}

/// Why the latest clip's image or file, which isn't here, can't be copied. None if it can be downloaded.
fn why_not_here(asked_for: Option<&'static str>, can_download: bool, coming: bool, settings: &Settings) -> Option<&'static str> {
    match asked_for {
        Some(note) => Some(note),
        None if can_download => None,
        None if coming => Some(COMING),
        None if settings.paused => Some("Syncing is paused"),
        None if !settings.sync_files => Some("Images and files are turned off in Settings"),
        None => Some("Not on this computer"),
    }
}

/// A file's size, how much of it is here, and what keeps it from being here.
fn detail(size: String, arriving: Option<u8>, not_here: Option<&str>) -> String {
    match (arriving, not_here) {
        (Some(percent), _) => format!("{percent}% of {size}"),
        (None, Some(why)) => format!("{size} · {why}"),
        _ => size,
    }
}

fn hostname() -> String {
    // Shells know $HOSTNAME but rarely export it, so ask Linux itself.
    let name = if cfg!(windows) { std::env::var("COMPUTERNAME").ok() } else { std::fs::read_to_string("/proc/sys/kernel/hostname").ok() };
    name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Computer".into())
}

/// Whether a clip can go on the clipboard as a picture; other image types go as a file.
fn is_png(c: &Clip) -> bool {
    c.kind == "image" && (c.mime.as_deref() == Some("image/png") || c.name.as_deref().is_some_and(|n| n.to_lowercase().ends_with(".png")))
}

/// The value made for `key`, made again only when the key changes.
fn cached<K: PartialEq + Clone, V: Clone>(slot: &RefCell<Option<(K, V)>>, key: &K, make: impl FnOnce(&K) -> V) -> V {
    if let Some((k, v)) = slot.borrow().as_ref() {
        if k == key {
            return v.clone();
        }
    }
    let v = make(key);
    *slot.borrow_mut() = Some((key.clone(), v.clone()));
    v
}

/// The largest image or file that may come along with its clip: none where they aren't fetched.
fn most_along(settings: &Settings) -> u64 {
    if settings.sync_files && !settings.paused { 1_000_000 } else { 0 }
}

/// A picture that fills the newest clip's square.
fn thumbnail(path: &Path) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    made_small(path, |p| p.thumbnail(88, 88).to_rgba8())
}

/// The middle of a picture for its row in the list, `side` pixels wide and high. Its corners are
/// round already: drawn without a graphics card, a picture isn't cut to the shape it is in.
fn small_picture(path: &Path, side: u32) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    use image::{imageops, GenericImageView};
    made_small(path, |p| {
        let (w, h) = p.dimensions();
        let most = w.min(h);
        let mut small = imageops::thumbnail(&*imageops::crop_imm(p, (w - most) / 2, (h - most) / 2, most, most), side, side);
        let (side, round) = (side as f32, side as f32 * 4.0 / 30.0);
        for (x, y, pixel) in small.enumerate_pixels_mut() {
            // How far it is into a corner, seen from the middle of that corner's circle.
            let into = |at: u32| (round - (at as f32 + 0.5).min(side - at as f32 - 0.5)).max(0.0);
            pixel.0[3] = (pixel.0[3] as f32 * (round + 0.5 - into(x).hypot(into(y))).clamp(0.0, 1.0)) as u8;
        }
        small
    })
}

fn made_small(path: &Path, shrink: impl FnOnce(&image::DynamicImage) -> image::RgbaImage) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    use image::{metadata::Orientation, DynamicImage, ImageDecoder};
    // Screenshots copied here are stored under their hash, so the name says nothing.
    let mut file = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    // Cameras save a photo that was taken upright lying down, with a note to turn it.
    let turned = file.orientation().unwrap_or(Orientation::NoTransforms);
    if file.total_bytes() > 512 << 20 {
        return None;
    }
    let mut small = DynamicImage::from(shrink(&DynamicImage::from_decoder(file).ok()?));
    small.apply_orientation(turned);
    let small = small.to_rgba8();
    let (w, h) = small.dimensions();
    Some(slint::SharedPixelBuffer::clone_from_slice(small.as_raw(), w, h))
}

fn qr_image(text: &str) -> Option<slint::Image> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let n = code.width();
    let scale = 4usize;
    let quiet = 2usize;
    let size = (n + 2 * quiet) * scale;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(size as u32, size as u32);
    let px = buf.make_mut_slice();
    for (i, p) in px.iter_mut().enumerate() {
        let (x, y) = (i % size / scale, i / size / scale);
        let dark = x >= quiet && y >= quiet && x < n + quiet && y < n + quiet && code[(x - quiet, y - quiet)] == qrcode::Color::Dark;
        let v = if dark { 0 } else { 255 };
        *p = slint::Rgba8Pixel { r: v, g: v, b: v, a: 255 };
    }
    Some(slint::Image::from_rgba8(buf))
}

// ---------------------------------------------------------------------- per-platform bits

/// Whether the system started the app at login, and not the user.
fn in_background() -> bool {
    std::env::args().any(|a| a == "--background")
}

/// `tailclip-app --panel` opens the panel of the TailClip that runs already, for a shortcut set up
/// in the settings of a desktop that `keys` can't ask for one.
#[cfg(not(windows))]
fn asks_for_panel() -> bool {
    std::env::args().any(|a| a == "--panel")
}

/// Whether this is the only TailClip running. If not, the one that runs already is asked to
/// show itself: someone who starts the app again is looking for it.
#[cfg(windows)]
fn single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    unsafe {
        let show = CreateEventW(std::ptr::null(), 0, 0, wide("Local\\TailClipShow").as_ptr());
        CreateMutexW(std::ptr::null(), 0, wide("Local\\TailClipApp").as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !in_background() {
                AllowSetForegroundWindow(ASFW_ANY);
                SetEvent(show);
            }
            return false;
        }
        let show = show as usize;
        std::thread::spawn(move || {
            while WaitForSingleObject(show as HANDLE, INFINITE) == WAIT_OBJECT_0 {
                on_ui(|a| a.show_up());
            }
        });
    }
    true
}

#[cfg(not(windows))]
fn single_instance() -> bool {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = PathBuf::from(dir).join("tailclip-app.sock");
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(_) => {
            if let Ok(mut running) = UnixStream::connect(&path) {
                if !in_background() {
                    let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
                    let _ = running.write_all(if asks_for_panel() { format!("open{token}") } else { "show".into() }.as_bytes());
                }
                return false;
            }
            // Left behind by a crash.
            let _ = std::fs::remove_file(&path);
            match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(_) => return true,
            }
        }
    };
    std::thread::spawn(move || {
        for asks in listener.incoming().flatten() {
            let _ = asks.set_read_timeout(Some(Duration::from_secs(1)));
            let mut what = String::new();
            if asks.take(4096).read_to_string(&mut what).is_ok() {
                if what == "show" {
                    on_ui(|a| a.show_up());
                } else if let Some(token) = what.strip_prefix("open").map(str::to_string) {
                    on_ui(|a| a.toggle_panel_with(Some(token).filter(|t| !t.is_empty())));
                }
            }
        }
    });
    true
}

#[cfg(not(windows))]
const KEYS_HINT: &str = "From any app: choose a clip with the arrow keys or type to find it, press Enter, and paste. Your desktop asks which keys to use.";

/// Hyprland doesn't ask, and has no settings but its configuration.
#[cfg(not(windows))]
const KEYS_HINT_HYPRLAND: &str = "From any app, with the keys you give it in Hyprland’s configuration:\nbind = CTRL ALT, V, global, tailclip:panel";

#[cfg(not(windows))]
const FIREWALL_RULE: &str = r#"rule family="ipv4" source address="100.64.0.0/10" port port="8788" protocol="tcp" accept"#;

/// Whether firewalld is running and doesn't let Tailscale devices reach TailClip's port.
#[cfg(not(windows))]
fn firewall_blocked() -> bool {
    let ok = |args: &[&str]| std::process::Command::new("firewall-cmd").args(args).output().map(|o| o.status.success()).unwrap_or(false);
    ok(&["--state"]) && !ok(&[&format!("--query-rich-rule={FIREWALL_RULE}")]) && !ok(&["--query-port=8788/tcp"])
}

/// Opens TailClip's port to Tailscale addresses only. firewalld asks for the password
/// through the desktop's polkit agent.
#[cfg(not(windows))]
fn open_firewall() -> bool {
    let run = |args: &[&str]| std::process::Command::new("firewall-cmd").args(args).status().map(|s| s.success()).unwrap_or(false);
    let rule = format!("--add-rich-rule={FIREWALL_RULE}");
    run(&["--permanent", &rule]) && run(&[&rule])
}

#[cfg(windows)]
fn firewall_blocked() -> bool {
    false
}

#[cfg(windows)]
fn open_firewall() -> bool {
    true
}

/// Shows a window in the middle of the screen, and all of it. Windows would place it where the
/// one before it was, a bit lower each time, and on a low screen that reaches below the taskbar.
fn show_centred(window: &slint::Window) {
    #[cfg(windows)]
    let opened = !window.is_visible();
    if let Err(e) = window.show() {
        core::log(format!("couldn't open a window: {e}"));
    }
    #[cfg(windows)]
    if opened {
        use slint::winit_030::{winit::dpi, WinitWindowAccessor};
        let (left, top, right, bottom) = work_area();
        window.with_winit_window(|w| {
            let (outer, inner) = (w.outer_size(), w.inner_size());
            let frame = outer.height.saturating_sub(inner.height);
            let height = outer.height.min((bottom - top) as u32);
            if height < outer.height {
                let _ = w.request_inner_size(dpi::PhysicalSize::new(inner.width, height - frame));
            }
            let middle = |from: f64, to: f64, size: u32| (from + (to - from - size as f64) / 2.0).max(from) as i32;
            w.set_outer_position(dpi::PhysicalPosition::new(middle(left, right, outer.width), middle(top, bottom, height)));
        });
    }
}

#[cfg(windows)]
fn work_area() -> (f64, f64, f64, f64) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA};
    let mut r = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut RECT as *mut _, 0);
    }
    (r.left as f64, r.top as f64, r.right as f64, r.bottom as f64)
}



#[cfg(windows)]
fn login_item_enabled() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
        .and_then(|k| k.get_value::<String, _>("TailClip"))
        .is_ok()
}

#[cfg(windows)]
fn set_login_item(on: bool) {
    let Ok((key, _)) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run") else { return };
    if on {
        if let Ok(exe) = std::env::current_exe() {
            let _ = key.set_value("TailClip", &format!("\"{}\" --background", exe.display()));
        }
    } else {
        let _ = key.delete_value("TailClip");
    }
}

#[cfg(not(windows))]
fn config_home() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"))
}

/// Sessions managed by systemd (Hyprland with uwsm, GNOME, KDE) start TailClip as a user
/// service tied to the graphical session; others get an XDG autostart entry.
#[cfg(not(windows))]
fn systemd_session() -> bool {
    std::process::Command::new("systemctl").args(["--user", "is-active", "--quiet", "graphical-session.target"]).status().map(|s| s.success()).unwrap_or(false)
}

/// What is left to do for "Open at login": sway and Hyprland start nothing by themselves unless
/// something like uwsm runs them.
#[cfg(not(windows))]
fn login_hint() -> &'static str {
    static HINT: std::sync::OnceLock<&str> = std::sync::OnceLock::new();
    HINT.get_or_init(|| {
        let on = |v: &str| std::env::var_os(v).is_some();
        match (on("SWAYSOCK"), on("HYPRLAND_INSTANCE_SIGNATURE")) {
            (false, false) => "",
            _ if systemd_session() => "",
            (true, _) => "Sway starts no apps by itself. Add this line to its config: exec tailclip-app --background",
            _ => "Hyprland starts no apps by itself. Add this line to its config: exec-once = tailclip-app --background",
        }
    })
}

#[cfg(windows)]
fn login_hint() -> &'static str {
    ""
}

#[cfg(not(windows))]
fn login_item_enabled() -> bool {
    config_home().join("systemd/user/graphical-session.target.wants/tailclip.service").exists()
        || config_home().join("autostart/tailclip.desktop").is_file()
}

#[cfg(not(windows))]
fn set_login_item(on: bool) {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "tailclip".into());
    let unit = config_home().join("systemd/user/tailclip.service");
    let desktop = config_home().join("autostart/tailclip.desktop");
    let systemctl = |args: &[&str]| {
        let _ = std::process::Command::new("systemctl").arg("--user").args(args).status();
    };
    if !on {
        systemctl(&["disable", "tailclip.service"]);
        let _ = std::fs::remove_file(&unit);
        let _ = std::fs::remove_file(&desktop);
        return;
    }
    if systemd_session() {
        let _ = std::fs::create_dir_all(unit.parent().unwrap());
        let _ = std::fs::write(
            &unit,
            format!(
                "[Unit]\nDescription=TailClip clipboard sync\nPartOf=graphical-session.target\nAfter=graphical-session.target\n\n\
                 [Service]\nKillMode=process\nExecStart={exe} --background\nRestart=on-failure\nRestartSec=3\n\n\
                 [Install]\nWantedBy=graphical-session.target\n"
            ),
        );
        systemctl(&["daemon-reload"]);
        systemctl(&["enable", "tailclip.service"]);
    } else {
        let _ = std::fs::create_dir_all(desktop.parent().unwrap());
        let _ = std::fs::write(&desktop, format!("[Desktop Entry]\nType=Application\nName=TailClip\nExec={exe} --background\nIcon=tailclip\nX-GNOME-Autostart-enabled=true\n"));
    }
}

/// Says that a recent clip can't be copied again: chosen from the tray menu, there is no
/// panel to say it in.
fn notify_gone(c: &Clip) {
    let name = core::safe_file_name(c.title());
    notify(format!("Couldn’t copy {name}"), "None of your devices that are on has it any more.", None);
}

/// Says that a file arrived and got no further.
fn notify_unsaved(name: &str, from: &str) {
    let name = core::safe_file_name(name);
    notify(format!("Couldn’t save {name} from {from}"), format!("Check the free space, and that TailClip may write to {}.", settings::downloads_name()), None);
}

#[derive(Clone)]
pub(crate) enum NotifyClick {
    Reveal(PathBuf),
    OpenPanel,
}

/// Says that a file is there to be asked for.
fn notify_waiting(c: &Clip) {
    let name = core::safe_file_name(c.title());
    notify(format!("{name} from {}, {}", c.origin_name, file_size(c.size)), "Open TailClip to download it.", Some(NotifyClick::OpenPanel));
}

/// Says that a file has arrived, but not on the clipboard: something else is there by now.
fn notify_saved(c: &Clip, file: &Path) {
    let name = core::safe_file_name(c.title());
    notify(format!("{name} from {}", c.origin_name), format!("Saved to {}.", settings::downloads_name()), Some(NotifyClick::Reveal(file.to_path_buf())));
}

/// Says that something is gone, and where the file is that it was in.
fn notify_unreadable(what: &str, old: PathBuf) {
    // One that couldn't be kept yet is moved out of the way by what is saved next.
    let there = old.to_string_lossy().contains("unreadable").then_some(NotifyClick::Reveal(old));
    notify("TailClip couldn’t read all it had saved".into(), format!("{what} may be missing. The old file was kept."), there);
}

/// "1.2 GB", as the other apps count.
fn file_size(bytes: u64) -> String {
    let (n, unit) = match bytes {
        0..1_000 => return format!("{bytes} bytes"),
        // What would be rounded up to 1000 is one of the next unit.
        1_000..=999_000 => (bytes as f64 / 1e3, "KB"),
        999_001..=999_000_000 => (bytes as f64 / 1e6, "MB"),
        _ => (bytes as f64 / 1e9, "GB"),
    };
    // Rounded up: a file just over 150 MB isn't one that comes by itself.
    if n < 10.0 { format!("{n:.1} {unit}") } else { format!("{:.0} {unit}", n.ceil()) }
}

/// Says that not everything that was copied has been sent.
fn notify_left_out(n: usize) {
    notify(if n == 1 { "One item wasn’t sent".into() } else { format!("{n} items weren’t sent") }, "TailClip isn’t allowed to read them. The rest is on your other devices.", None);
}

/// Says that an image or file has arrived, as the system's own notification. A click shows it
/// in its folder.
fn notify_received(c: &Clip, file: &Path) {
    let name = core::safe_file_name(c.title());
    let (title, body) = if is_png(c) {
        (format!("Image from {}", c.origin_name), "It’s on your clipboard, ready to paste.".into())
    } else {
        (format!("{name} from {}", c.origin_name), format!("Saved to {} and ready to paste.", settings::downloads_name()))
    };
    notify(title, body, Some(NotifyClick::Reveal(file.to_path_buf())));
}

#[cfg(not(windows))]
fn notify(title: String, body: impl Into<String>, action: Option<NotifyClick>) {
    let body = body.into();
    std::thread::spawn(move || {
        if let Err(e) = notifications::show(&title, &body, action) {
            tailclip_core::log(format!("no notification: {e}"));
        }
    });
}

/// The desktop's notifications, over D-Bus.
#[cfg(not(windows))]
mod notifications {
    use super::{on_ui, reveal, HashMap, Mutex, NotifyClick};
    use zbus::blocking::{Connection, MessageIterator};

    const NAME: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    /// One connection for all notifications: the desktop tells only the one that sent a
    /// notification about a click on it.
    static SESSION: Mutex<Option<Session>> = Mutex::new(None);

    struct Session {
        bus: Connection,
        /// What a click on each notification that is still there does, by the notification's number.
        clicks: HashMap<u32, NotifyClick>,
    }

    pub fn show(title: &str, body: &str, action: Option<NotifyClick>) -> zbus::Result<()> {
        // Held until the notification has its number, so that no click comes before that.
        let mut session = SESSION.lock().unwrap();
        if session.is_none() {
            *session = Some(connect()?);
        }
        let Some(Session { bus, clicks }) = session.as_mut() else { return Ok(()) };
        // Clicking the notification itself is the action called "default".
        let actions = match &action {
            Some(NotifyClick::Reveal(_)) => vec!["default", "Show"],
            Some(NotifyClick::OpenPanel) => vec!["default", "Open"],
            None => vec![],
        };
        let hints = HashMap::<&str, zbus::zvariant::Value>::new();
        let answer = bus.call_method(Some(NAME), PATH, Some(NAME), "Notify", &("TailClip", 0u32, "tailclip", title, body, actions, hints, -1i32))?;
        if let Some(action) = action {
            clicks.insert(answer.body().deserialize()?, action);
        }
        Ok(())
    }

    /// Connects, and hears of clicks from then on.
    fn connect() -> zbus::Result<Session> {
        let bus = Connection::session()?;
        let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(NAME)?.path(PATH)?.build();
        let signals = MessageIterator::for_match_rule(rule, &bus, None)?;
        std::thread::spawn(move || {
            for signal in signals.flatten() {
                let (header, body) = (signal.header(), signal.body());
                let gone = |id: u32| SESSION.lock().unwrap().as_mut().and_then(|s| s.clicks.remove(&id));
                match header.member().map(|m| m.as_str()) {
                    Some("ActionInvoked") => {
                        if let Some(action) = body.deserialize::<(u32, String)>().ok().and_then(|(id, _)| gone(id)) {
                            match action {
                                NotifyClick::Reveal(file) => reveal(&file),
                                NotifyClick::OpenPanel => on_ui(|a| a.open_flyout_from_notify()),
                            }
                        }
                    }
                    Some("NotificationClosed") => {
                        let _ = body.deserialize::<(u32, u32)>().map(|(id, _)| gone(id));
                    }
                    _ => {}
                }
            }
            // The session bus is gone. The next notification connects again.
            *SESSION.lock().unwrap() = None;
        });
        Ok(Session { bus, clicks: HashMap::new() })
    }
}

/// On the tray icon, which Windows shows like any notification, and keeps back while someone
/// presents or plays a game.
#[cfg(windows)]
fn notify(title: String, body: impl Into<String>, action: Option<NotifyClick>) {
    let body = body.into();
    on_ui(move |a| {
        if let Some(tray) = a.tray.borrow().as_ref() {
            tray::notify(tray, &title, &body, action);
        }
    });
}

fn reveal(path: &std::path::Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The quotes belong around the path alone. With all of it in quotes, as `arg` does for
        // a name with a space, Explorer opens Documents. No path on Windows has a quote in it.
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(not(windows))]
    if let Some(dir) = path.parent() {
        let _ = open::that_detached(dir);
    }
}

/// What the panel says after a clip was pinned or unpinned, or couldn't be pinned. Any change
/// ends the note about too many pins: it may be another clip that made room.
fn note_pin(note: &mut Option<(String, &'static str)>, sha: String, done: bool) {
    if done {
        note.take_if(|(s, what)| *s == sha || *what == PINS_FULL);
    } else {
        *note = Some((sha, PINS_FULL));
    }
}

/// The note under the list, with the clip it is about: the latest one, which the list leaves out, or one
/// of the others. None about one that is gone, nor while a file is fetched, which its own row says.
fn note_to_show(note: Option<&(String, &'static str)>, latest: &[core::Recent], recent: &[core::Recent]) -> Option<String> {
    let (sha, what) = note.filter(|(_, what)| *what != FETCHING)?;
    latest.iter().chain(recent).find(|c| c.sha256 == *sha).map(|c| format!("{}: {what}", c.line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_about_too_many_pins_shows_for_the_latest_clip_too() {
        let clip = |line: &str| core::Recent { sha256: format!("sha of {line}"), kind: "text".into(), line: line.into(), origin_name: "Desk".into(), created_at: String::new(), pinned: false, can_pin: true };
        let (latest, recent) = ([clip("new")], [clip("old")]);
        let mut note = None;
        for line in ["new", "old"] {
            note_pin(&mut note, format!("sha of {line}"), false);
            assert_eq!(note_to_show(note.as_ref(), &latest, &recent), Some(format!("{line}: {PINS_FULL}")));
        }
        note_pin(&mut note, "sha of one that is gone".into(), false);
        assert_eq!(note_to_show(note.as_ref(), &latest, &recent), None);
        assert_eq!(note_to_show(Some(&("sha of old".into(), FETCHING)), &latest, &recent), None);
        assert_eq!(note_to_show(None, &latest, &recent), None);
    }

    #[test]
    fn the_note_about_too_many_pins_goes_once_another_clip_is_unpinned() {
        let mut note = None;
        note_pin(&mut note, "a".into(), false);
        assert_eq!(note, Some(("a".to_string(), PINS_FULL)));
        note_pin(&mut note, "b".into(), true);
        assert_eq!(note, None);
        // What is said about another clip for another reason stays.
        note = Some(("a".into(), FETCHING));
        note_pin(&mut note, "b".into(), true);
        assert_eq!(note, Some(("a".to_string(), FETCHING)));
    }

    #[test]
    fn a_clip_waits_for_a_copy_that_is_not_read_yet() {
        let (soon, waits) = (|| Instant::now() + Duration::from_secs(30), |stamp| COPIES.lock().unwrap().keep_waiting(stamp));
        assert!(!waits(5) && !Copies::wait(5, soon()), "nothing was copied");

        let copy = CHANGES.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(waits(5) && waits(15), "nobody knows yet which is newer");
        assert!(!Copies::wait(5, Instant::now() + Duration::from_millis(20)), "but not for ever");
        Copies::were_read(copy, 10);
        assert!(waits(5) && !waits(15), "a newer clip doesn't wait for a large file");
        assert!(Copies::wait(5, Instant::now()), "nor does an older one replace it");
        let older = std::thread::spawn(move || Copies::wait(5, soon()));
        Copies::are_settled(copy, 10, true);
        assert!(older.join().unwrap(), "the copy is newer");
        assert!(!Copies::wait(15, soon()));

        // The last clip once more, from a clipboard manager, or nothing at all.
        let again = CHANGES.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(waits(15));
        Copies::are_settled(again, 20, false);
        assert!(!waits(15) && !Copies::wait(15, soon()));

        // Something else was copied before that one was dealt with: its turn is next.
        let first = CHANGES.fetch_add(2, Ordering::SeqCst) + 1;
        Copies::are_settled(first, 30, true);
        assert!(waits(25) && waits(35));
        Copies::are_settled(first + 1, 40, true);
        assert!(!waits(25) && Copies::wait(25, soon()));
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn large_pieces_of_memory_go_back_to_the_system() {
        give_memory_back();
        // What the process holds, in kB.
        let held = || -> usize {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:")).unwrap();
            line.trim().trim_end_matches(" kB").parse().unwrap()
        };
        let given_back = || {
            let piece = std::hint::black_box(vec![1u8; 30_000_000]);
            let before = held();
            drop(piece);
            before.saturating_sub(held()) > 20_000
        };
        // Twice in a row, as only the second is kept without it. Tried again if other tests got in between.
        assert!((0..5).any(|_| given_back() && given_back()));
    }

    #[test]
    fn nothing_that_was_copied_stays_on_disk_after_leaving() {
        let dir = std::env::temp_dir().join(format!("tailclip-leave-{}", std::process::id()));
        let (config, blobs, own) = (dir.join("p2p"), dir.join("blobs"), dir.join("report.pdf"));
        for d in [&config, &blobs] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&own, "the user's").unwrap();
        let node = tailclip_core::Node::open_in(config.clone(), GroupKey::generate(), "here".into());
        let mut clip = core::Clip::text("a clip".into());
        clip.stamp = 1;
        clip.origin = "other".into();
        let sha = clip.sha256.clone();
        assert!(node.accept(clip, "test"));
        assert!(node.pin(&sha, true));
        std::fs::write(config.join("group.key"), "key").unwrap();
        for kept in ["state.json", "newest.json", "pinned.json", "group.key", "group.json"]
            .iter()
            .flat_map(|f| core::unreadable(&config.join(f)))
        {
            std::fs::write(kept, "a pinned text, or a key").unwrap();
        }
        std::fs::write(blobs.join("0123"), "a picture").unwrap();
        node.flush();
        assert!(config.join("state.json").exists());
        assert!(config.join("newest.json").exists());
        assert!(config.join("pinned.json").exists());

        forget_group(&config, &blobs);
        assert_eq!(std::fs::read_dir(&config).unwrap().count(), 0);
        assert!(!blobs.exists(), "copies stay after leaving");
        assert!(own.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn files_come_along_only_where_they_are_fetched() {
        let most = |sync_files, paused| most_along(&Settings { sync_files, paused, ..Default::default() });
        assert_eq!([most(true, false), most(true, true), most(false, false), most(false, true)], [1_000_000, 0, 0, 0]);
    }

    #[test]
    fn says_why_an_image_or_file_is_not_here() {
        let (on, off) = (Settings { sync_files: true, ..Default::default() }, Settings { sync_files: false, ..Default::default() });
        let paused = Settings { sync_files: true, paused: true, ..Default::default() };
        assert_eq!(why_not_here(None, false, true, &on), Some("Waiting for the device that has it"));
        assert_eq!(why_not_here(None, false, false, &off), Some("Images and files are turned off in Settings"));
        assert_eq!(why_not_here(None, false, false, &paused), Some("Syncing is paused"));
        assert_eq!(why_not_here(None, false, false, &on), Some("Not on this computer"));
        assert_eq!(why_not_here(None, true, false, &on), None, "there is a button for it");
        assert_eq!(why_not_here(Some(NO_ROOM), true, false, &on), Some(NO_ROOM));
        assert_eq!(detail("2 MB".into(), None, None), "2 MB");
        assert_eq!(detail("2 MB".into(), None, Some(COMING)), "2 MB · Waiting for the device that has it");
        assert_eq!(detail("200 MB".into(), Some(45), Some(COMING)), "45% of 200 MB");
    }

    /// Someone on "Remove" of one device must not end up on another's when a device comes or goes.
    #[test]
    fn a_row_moves_with_its_device() {
        use slint::Model;
        let shown = VecModel::from(vec![("b", 0), ("c", 0), ("d", 0)]);
        let told = Rc::new(RefCell::new(vec![]));
        struct Told(Rc<RefCell<Vec<String>>>);
        impl slint::private_unstable_api::re_exports::ModelChangeListener for Told {
            fn row_changed(self: std::pin::Pin<&Self>, i: usize) { self.0.borrow_mut().push(format!("changed {i}")); }
            fn row_added(self: std::pin::Pin<&Self>, i: usize, n: usize) { self.0.borrow_mut().push(format!("added {i} {n}")); }
            fn row_removed(self: std::pin::Pin<&Self>, i: usize, n: usize) { self.0.borrow_mut().push(format!("removed {i} {n}")); }
            fn reset(self: std::pin::Pin<&Self>) { self.0.borrow_mut().push("reset".into()); }
        }
        let listener = Box::pin(slint::private_unstable_api::re_exports::ModelChangeListenerContainer::new(Told(Rc::clone(&told))));
        shown.model_tracker().attach_peer(listener.as_ref().model_peer());
        let show = |rows: &[(&'static str, i32)]| {
            show_rows(&shown, |a, b| a.0 == b.0, rows.to_vec());
            assert_eq!(shown.iter().collect::<Vec<_>>(), rows);
            told.take().join(", ")
        };
        assert_eq!(show(&[("a", 0), ("b", 0), ("c", 0), ("d", 0)]), "added 0 1");
        assert_eq!(show(&[("a", 0), ("b", 0), ("c", 1), ("d", 0)]), "changed 2");
        assert_eq!(show(&[("b", 0), ("d", 0)]), "removed 0 1, removed 1 1");
        assert_eq!(show(&[("d", 0), ("b", 0)]), "removed 0 1, added 1 1", "renamed");
        assert_eq!(show(&[]), "removed 1 1, removed 0 1");
    }

    #[test]
    fn a_small_file_is_not_said_to_have_a_megabyte() {
        assert_eq!([999_000, 999_500, 999_999_999].map(file_size), ["999 KB", "1.0 MB", "1.0 GB"]);
        assert_eq!([0, 999, 3_200, 48_000, 1_300_000, 121_600_000, 1_840_000_000].map(file_size), ["0 bytes", "999 bytes", "3.2 KB", "48 KB", "1.3 MB", "122 MB", "1.8 GB"]);
    }

    #[test]
    fn tells_yesterday_from_today() {
        let at = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        let ago = |s, now| time_ago((at(now) - at(s)).num_seconds(), at(s), at(now));
        assert_eq!(ago("2026-12-26 09:01", "2026-12-26 09:00"), "just now");
        assert_eq!(ago("2026-12-26 08:20", "2026-12-26 09:00"), "40 min ago");
        assert_eq!(ago("2026-12-26 00:05", "2026-12-26 09:00"), "00:05");
        assert_eq!(ago("2026-12-25 18:00", "2026-12-26 09:00"), "yesterday, 18:00", "less than a day, but not today");
        assert_eq!(ago("2026-12-24 18:00", "2026-12-26 09:00"), "Dec 24");
        assert_eq!(time_ago(600, at("2026-10-25 02:55"), at("2026-10-25 02:05")), "10 min ago", "the clocks went back");
    }

    #[test]
    fn lists_the_apps_by_name_and_each_once() {
        let app = |id: &str, name: &str| Source { id: id.into(), name: name.into() };
        let (chat, mail, old) = (app("chat.exe", "Chat"), app("mail.exe", "mail"), app("chat.exe", "Old Chat"));
        let rows = app_rows(&[chat], &[mail, old]);
        assert_eq!(rows.iter().map(|r| (r.name.as_str(), r.sends)).collect::<Vec<_>>(), [("Chat", false), ("mail", true)]);
    }

    #[test]
    fn says_why_a_file_was_not_sent() {
        let dir = std::env::temp_dir().join(format!("tailclip-why-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.txt");
        std::fs::File::create(&empty).unwrap();
        assert_eq!(why_not(&empty), "“empty.txt” wasn’t sent: it’s empty.");
        assert_eq!(why_not(&dir.join("gone")), "“gone” wasn’t sent: TailClip can’t read it.");
        assert!(why_not(&dir).ends_with("couldn’t be sent."));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn clip(kind: &str, name: &str, mime: &str) -> Clip {
        Clip {
            id: String::new(),
            origin: String::new(),
            origin_name: String::new(),
            stamp: 1,
            kind: kind.into(),
            text: None,
            html: None,
            name: Some(name.into()),
            mime: Some(mime.into()),
            size: 1,
            items: None,
            to: None,
            sha256: String::new(),
            created_at: String::new(),
        }
    }

    #[test]
    fn only_png_goes_on_the_clipboard_as_a_picture() {
        assert!(is_png(&clip("image", "Screenshot", "image/png")));
        assert!(is_png(&clip("image", "SHOT.PNG", "application/octet-stream")));
        assert!(!is_png(&clip("image", "photo.jpg", "image/jpeg")));
        assert!(!is_png(&clip("file", "photo.png", "image/png")));
    }

    #[test]
    fn files_that_were_changed_are_not_what_arrived() {
        let dir = std::env::temp_dir().join(format!("tailclip-ours-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Trip")).unwrap();
        std::fs::write(dir.join("Trip/a"), "1").unwrap();
        let files = vec![dir.join("Trip")];
        *PUT.lock().unwrap() = Put { sha: "x".into(), files: files.clone(), state: bundle::state_of(&files) };
        assert!(are_ours(&files, "x"));
        assert!(!are_ours(&files, "y"));
        assert!(!are_ours(&[dir.join("Trip/a")], "x"));
        std::fs::write(dir.join("Trip/a"), "12").unwrap();
        assert!(!are_ours(&files, "x"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_clip_of_today_is_still_waited_for() {
        let made = |hours| is_recent(&Clip { created_at: (chrono::Utc::now() - chrono::TimeDelta::hours(hours)).to_rfc3339(), ..clip("file", "a", "") });
        assert!(made(0) && made(23));
        assert!(!made(25) && !is_recent(&clip("file", "a", "")));
    }

    #[test]
    fn a_picture_stored_under_its_hash_has_a_preview() {
        use image::ImageFormat::{Bmp, Gif, Jpeg, Png, WebP};
        let path = std::env::temp_dir().join(format!("tailclip-thumb-{}", std::process::id()));
        for kind in [Png, Jpeg, Gif, WebP, Bmp] {
            image::RgbImage::from_pixel(60, 40, image::Rgb([220, 20, 20])).save_with_format(&path, kind).unwrap();
            let (small, card) = (small_picture(&path, 30), thumbnail(&path));
            let _ = std::fs::remove_file(&path);
            for (made, size) in [(small, (30, 30)), (card, (88, 59))] {
                let made = made.unwrap_or_else(|| panic!("no preview of {kind:?}"));
                let middle = made.as_slice()[made.as_slice().len() / 2 + made.width() as usize / 2];
                assert!((made.width(), made.height()) == size && middle.r > 180 && middle.g < 60 && middle.a == 255, "{kind:?}: {}x{}, {middle:?}", made.width(), made.height());
            }
        }
    }

    #[test]
    fn a_photo_that_was_taken_upright_is_shown_upright() {
        use image::{codecs::jpeg::JpegEncoder, ImageEncoder, Rgb, RgbImage};
        let path = std::env::temp_dir().join(format!("tailclip-upright-{}", std::process::id()));
        // The camera saves it lying down: what was up is on the left, and a note says so.
        let lying = RgbImage::from_fn(400, 200, |x, _| if x < 200 { Rgb([220, 20, 20]) } else { Rgb([20, 200, 20]) });
        let mut to = JpegEncoder::new(std::fs::File::create(&path).unwrap());
        to.set_exif_metadata(b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0".to_vec()).unwrap();
        lying.write_with_encoder(to).unwrap();
        let (small, card) = (small_picture(&path, 30).unwrap(), thumbnail(&path).unwrap());
        std::fs::write(&path, "no picture").unwrap();
        let broken = small_picture(&path, 30).is_some() || thumbnail(&path).is_some();
        let _ = std::fs::remove_file(&path);
        assert!(!broken);
        assert_eq!((small.width(), small.height(), card.width(), card.height()), (30, 30, 44, 88));
        for p in [&small, &card] {
            let at = |x: u32, y: u32| p.as_slice()[(y * p.width() + x) as usize];
            let (up, down) = (at(p.width() / 2, 4), at(p.width() / 2, p.height() - 5));
            assert!(up.r > 180 && up.g < 60 && down.g > 160 && down.r < 60, "{up:?} {down:?}");
        }
        let alpha = |x: u32, y: u32| small.as_slice()[(y * 30 + x) as usize].a;
        assert_eq!([alpha(0, 0), alpha(29, 0), alpha(0, 29), alpha(29, 29), alpha(15, 0), alpha(0, 15), alpha(4, 4)], [0, 0, 0, 0, 255, 255, 255], "round corners");
    }

    #[test]
    fn a_list_is_brought_up_to_date_row_by_row() {
        use slint::Model;
        let model = VecModel::<i32>::default();
        for rows in [vec![1, 2, 3], vec![4, 1, 2, 3], vec![4], vec![], vec![7, 8]] {
            show_rows(&model, |_, _| true, rows.clone());
            assert_eq!(model.iter().collect::<Vec<_>>(), rows);
        }
    }

    #[test]
    fn a_cached_value_is_made_once_per_key() {
        let (slot, made) = (RefCell::new(None), Cell::new(0));
        let get = |k: &str| cached(&slot, &k.to_string(), |k| { made.set(made.get() + 1); k.len() });
        assert_eq!((get("a"), get("a"), get("bb"), get("bb")), (1, 1, 2, 2));
        assert_eq!(made.get(), 2);
    }

    #[test]
    fn platform_label_relative_time_and_why_not_edge_cases() {
        assert_eq!(platform_label("macos"), "Mac");
        assert_eq!(platform_label("windows"), "Windows");
        assert_eq!(platform_label("linux"), "Linux");
        assert_eq!(platform_label("android"), "Android");
        assert_eq!(platform_label("unknown"), "Device");
        assert_eq!(relative_time("not-a-timestamp"), "");

        let big = std::env::temp_dir().join(format!("tailclip-whynot-{}.bin", std::process::id()));
        std::fs::File::create(&big).unwrap().set_len(core::MAX_FILE + 1).unwrap();
        let msg = why_not(&big);
        let _ = std::fs::remove_file(&big);
        assert!(msg.contains("2 GB"), "{msg}");
    }
}
