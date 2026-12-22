//! TailClip for Windows (and Linux): a tray app that syncs the clipboard peer to peer over
//! Tailscale, using tailclip-core. The UI is Slint (ui/app.slint).

#![cfg_attr(windows, windows_subsystem = "windows")]

mod clip;
#[cfg(not(windows))]
mod hypr;
mod hub;
mod settings;
mod tray;

use settings::Settings;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tailclip_core::{self as core, Clip, Event, GroupKey, Node};

slint::include_modules!();

pub const VERSION: &str = env!("TAILCLIP_VERSION");
pub const PLATFORM: &str = if cfg!(windows) { "windows" } else { "linux" };
const REPO: &str = "Bruno-Alumn/TailClip";
/// Apps can write one copy in several steps. It's read once nothing has changed for this long.
const SETTLE: Duration = Duration::from_millis(50);
/// How often to look for devices that are away. Asking Tailscale starts a program on Windows.
const LOOK_EVERY: Duration = Duration::from_secs(if cfg!(windows) { 60 } else { 30 });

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
    firewall_blocked: Cell<bool>,
    node: RefCell<Option<Arc<Node>>>,
    settings: RefCell<Settings>,
    /// SHA-256 of the last clip put on (or taken from) this clipboard, so nothing echoes.
    /// Held while writing to the clipboard, so an older clip never lands on a newer one.
    last_sha: Arc<Mutex<String>>,
    /// To the thread that reads what was copied here.
    copied: mpsc::Sender<CopiedHere>,
    /// A clip's file on this computer: (the clip's SHA-256, where the file is).
    newest_file: RefCell<Option<(String, PathBuf)>>,
    hub: RefCell<Option<hub::Hub>>,
    hub_ok: Cell<bool>,
    update_url: RefCell<Option<String>>,
    /// The newest image's thumbnail and the invite's QR code, by what they show: the panel
    /// refreshes every 30 s, and decoding a screenshot that often is real work.
    thumb: RefCell<Option<(PathBuf, Option<slint::Image>)>>,
    qr: RefCell<Option<(String, Option<slint::Image>)>>,
    flyout_hidden_at: Cell<Option<Instant>>,
    /// The panel has had focus since it was shown: only then does losing it close the panel.
    flyout_focused: Cell<bool>,
    in_tray: RefCell<Option<InTray>>,
}

/// What the tray icon's tooltip and menu say.
#[derive(Clone, PartialEq)]
struct InTray {
    status: String,
    paused: bool,
    latest: Option<String>,
    /// A problem the user can fix from the menu: (what's wrong, the action).
    fix: Option<(String, String)>,
}

/// Something was copied on this computer, and where to send it.
struct CopiedHere {
    node: Arc<Node>,
    hub: Option<hub::Hub>,
    sync_files: bool,
}

fn main() {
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
    let app = Rc::new(App {
        rt,
        flyout: Flyout::new().expect("flyout"),
        settings_win: SettingsWindow::new().expect("settings"),
        welcome: WelcomeWindow::new().expect("welcome"),
        tray: RefCell::new(None),
        firewall_blocked: Cell::new(false),
        node: RefCell::new(None),
        settings: RefCell::new(Settings::load()),
        last_sha,
        copied,
        newest_file: RefCell::new(None),
        hub: RefCell::new(None),
        hub_ok: Cell::new(false),
        update_url: RefCell::new(None),
        thumb: RefCell::new(None),
        qr: RefCell::new(None),
        flyout_hidden_at: Cell::new(None),
        flyout_focused: Cell::new(false),
        in_tray: RefCell::new(None),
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
    app.watch_flyout_focus();
    app.make_tray();
    clip::watch(|| SETTLING.with(|t| t.start(slint::TimerMode::SingleShot, SETTLE, || with_app(|a| a.on_local_copy()))));

    // `TailClip --join <invite>`: joins without the welcome window (scripts and testing).
    let args: Vec<String> = std::env::args().collect();
    let join = args.iter().position(|a| a == "--join").and_then(|i| args.get(i + 1)).cloned();
    match (core::load_key(), join) {
        (Some(key), _) => app.start_node(key),
        (None, Some(link)) => app.join_group(link),
        (None, None) => {
            let _ = app.welcome.show();
        }
    }
    // After an install or a move, point "Open at login" at this copy of the app.
    if login_item_enabled() {
        set_login_item(true);
    }
    app.refresh();
    core::prune_blobs(&settings::blob_dir(), app.node.borrow().as_ref().and_then(|n| n.newest()).map(|c| c.sha256).as_deref());

    // Keeps "2 min ago" honest, and looks for an update when the last look was 6 hours ago.
    let timer = slint::Timer::default();
    app.check_updates(false);
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(30), || {
        with_app(|a| {
            a.refresh();
            a.check_updates(false);
        })
    });

    let _ = slint::run_event_loop_until_quit();
}

impl App {
    fn each(&self, f: impl Fn(&AppState)) {
        f(&self.flyout.global::<AppState>());
        f(&self.settings_win.global::<AppState>());
        f(&self.welcome.global::<AppState>());
    }

    fn wire(&self, g: &AppState) {
        g.on_copy_clip(|| with_app(|a| a.copy_clip()));
        g.on_show_file(|| with_app(|a| a.show_file()));
        g.on_toggle_pause(|| with_app(|a| a.toggle_pause()));
        g.on_open_settings(|tab| with_app(|a| a.open_settings(tab)));
        g.on_quit(|| slint::quit_event_loop().unwrap_or_default());
        g.on_notice_clicked(|| with_app(|a| a.notice_clicked()));
        g.on_rename(|n| with_app(|a| a.rename(n.to_string())));
        g.on_set_login(|v| with_app(|a| a.set_login(v)));
        g.on_set_sync_files(|v| with_app(|a| a.set_sync_files(v)));
        g.on_copy_invite(|| with_app(|a| a.copy_invite()));
        g.on_pair_hub(|l| with_app(|a| a.pair_hub(l.to_string())));
        g.on_unpair_hub(|| with_app(|a| a.unpair_hub()));
        g.on_leave_group(|| with_app(|a| a.leave_group()));
        g.on_check_updates(|| with_app(|a| a.check_updates(true)));
        g.on_open_source(|| {
            let _ = open::that(format!("https://github.com/{REPO}"));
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
        if self.flyout.window().is_visible() {
            let _ = self.flyout.hide();
            return;
        }
        if self.flyout_hidden_at.get().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        self.before_showing();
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
        if self.flyout.window().is_visible() {
            let _ = self.flyout.hide();
            return;
        }
        // A click on the icon first takes focus from the open flyout (hiding it); don't reopen.
        if self.flyout_hidden_at.get().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        self.before_showing();
        let _ = self.flyout.show();
        let size = self.flyout.window().size();
        let (w, h) = (size.width as f64, size.height as f64);
        let (left, top, right, bottom) = work_area();
        let margin = 12.0 * self.flyout.window().scale_factor() as f64;
        let cx = if cx.is_nan() { right - w / 2.0 - margin } else { cx };
        // The upper bound is kept above the lower one: `clamp` panics otherwise.
        let x = (cx - w / 2.0).clamp(left + margin, (right - w - margin).max(left + margin));
        let y = if icon_top >= bottom - 4.0 || icon_bottom > bottom || cx.is_nan() { bottom - h - margin } else if icon_bottom <= top + 4.0 { top + margin } else { bottom - h - margin };
        self.flyout.window().set_position(slint::PhysicalPosition::new(x as i32, y as i32));
    }

    fn watch_flyout_focus(&self) {
        use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
        self.flyout.window().on_winit_window_event(|_w, ev| {
            match ev {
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

    fn open_settings(&self, tab: i32) {
        let _ = self.flyout.hide();
        self.each(|g| g.set_settings_tab(tab));
        self.before_showing();
        let _ = self.settings_win.show();
    }

    // ------------------------------------------------------------------ state shown in the UI

    /// Shows the current state in the tray and in the windows that are open.
    fn refresh(&self) {
        let open = [self.flyout.window(), self.settings_win.window(), self.welcome.window()].iter().any(|w| w.is_visible());
        self.show_state(open);
    }

    /// Fills the windows, which aren't kept up to date while closed, and asks the other
    /// devices who is there now.
    fn before_showing(&self) {
        self.show_state(true);
        if let Some(n) = self.node.borrow().as_ref() {
            n.look_now();
        }
    }

    fn show_state(&self, windows: bool) {
        let node = self.node.borrow().clone();
        let settings = self.settings.borrow().clone();
        let me = node.as_ref().map(|n| n.me());
        let (peers, newest) = match &node {
            Some(n) => {
                let st = n.state.lock().unwrap();
                let mut ps: Vec<core::Peer> = st.peers.values().cloned().collect();
                ps.sort_by(|a, b| a.info.name.to_lowercase().cmp(&b.info.name.to_lowercase()));
                (ps, st.newest.clone())
            }
            None => (vec![], None),
        };
        // None while the newest clip's file is still on its way, or was never fetched.
        let newest_file = newest.as_ref().and_then(|c| self.file_of(c));
        let online = peers.iter().filter(|p| p.online).count();
        let listening = me.as_ref().is_some_and(|m| !m.addr.is_empty());
        let status = if node.is_none() {
            "Not set up".to_string()
        } else if !listening {
            "Tailscale is off".to_string()
        } else {
            match online {
                0 => "No other devices".into(),
                1 => "1 device".into(),
                n => format!("{n} devices"),
            }
        };
        let (notice_title, notice_text, notice_action) = if node.is_some() && !listening {
            ("Tailscale is off", "Turn it on and TailClip reconnects by itself.", if cfg!(windows) { "Open Tailscale" } else { "" })
        } else if self.firewall_blocked.get() {
            ("Your other devices can’t reach this computer", "The firewall blocks TailClip, so this computer can send but not receive. Allow it once and TailClip works both ways.", "Allow…")
        } else if self.update_url.borrow().is_some() {
            ("An update is available", "Download it and run it to update TailClip.", "Download")
        } else {
            ("", "", "")
        };
        let in_tray = InTray {
            status: if settings.paused { "Paused".into() } else { status.clone() },
            paused: settings.paused,
            latest: newest.as_ref().filter(|c| c.kind == "text" || newest_file.is_some()).map(one_line),
            fix: (!notice_action.is_empty()).then(|| (notice_title.to_string(), notice_action.to_string())),
        };
        if self.in_tray.borrow().as_ref() != Some(&in_tray) {
            self.update_tray(&in_tray);
            *self.in_tray.borrow_mut() = Some(in_tray);
        }
        if !windows {
            return;
        }

        let rows: Vec<PeerRow> = peers
            .iter()
            .map(|p| PeerRow {
                name: p.info.name.clone().into(),
                kind: platform_label(&p.info.platform).into(),
                detail: p.info.version.clone().into(),
                online: p.online,
            })
            .collect();
        let thumb = newest
            .as_ref()
            .filter(|c| c.kind == "image")
            .and(newest_file.as_ref())
            .and_then(|p| cached(&self.thumb, p, |p| thumbnail(p)));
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

        self.each(|g| {
            g.set_status_text(status.clone().into());
            g.set_status_ok(listening && online > 0);
            g.set_status_bad(node.is_some() && !listening);
            g.set_paused(settings.paused);
            g.set_has_clip(newest.is_some());
            if let Some(c) = &newest {
                g.set_clip_is_text(c.kind == "text");
                g.set_clip_text(clip_text.clone());
                g.set_clip_name(c.name.clone().unwrap_or_default().into());
                g.set_clip_meta(format!("{} · {}", c.origin_name, relative_time(&c.created_at)).into());
                g.set_clip_has_file(newest_file.is_some());
            }
            g.set_clip_has_thumb(thumb.is_some());
            if let Some(t) = &thumb {
                g.set_clip_thumb(t.clone());
            }
            g.set_notice_title(notice_title.into());
            g.set_notice_text(notice_text.into());
            g.set_notice_action(notice_action.into());
            g.set_peers(ModelRc::new(VecModel::from(rows.clone())));
            g.set_device_name(name.clone().into());
            g.set_open_at_login(at_login);
            g.set_sync_files(settings.sync_files);
            if let Some(q) = &qr {
                g.set_invite_qr(q.clone());
            }
            g.set_hub_status(hub_status.clone().into());
            g.set_version(VERSION.into());
            g.set_update_available(self.update_url.borrow().is_some());
        });
    }

    // ------------------------------------------------------------------ group

    fn start_node(&self, key: GroupKey) {
        let name = self.settings.borrow().name.clone().or_else(|| core::tailnet().and_then(|t| t.self_name)).unwrap_or_else(hostname);
        let node = Node::open(key, name);
        node.set_version(VERSION);
        let mut events = node.events.subscribe();
        let n = Arc::clone(&node);
        self.rt.spawn(async move {
            while let Some(e) = n.next_event(&mut events).await {
                on_ui(move |a| match e {
                    Event::Received(c) => a.on_received(c),
                    Event::PeersChanged => a.refresh(),
                });
            }
        });
        self.rt.spawn(core::server::run(Arc::clone(&node), LOOK_EVERY, false));
        *self.node.borrow_mut() = Some(node);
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

    fn create_group(&self) {
        let key = GroupKey::generate();
        let _ = core::save_key(&key);
        self.start_node(key);
    }

    fn join_group(&self, text: String) {
        let Some((key, seed)) = core::parse_invite(&text) else {
            self.each(|g| g.set_welcome_error("That isn’t a TailClip invite. Copy it again from another device’s Add a Device screen.".into()));
            return;
        };
        let _ = core::save_key(&key);
        self.start_node(key);
        self.each(|g| {
            g.set_welcome_error(SharedString::new());
        });
        self.welcome.set_step(2);
        if let (Some(seed), Some(node)) = (seed, self.node.borrow().clone()) {
            self.rt.spawn_blocking(move || {
                let _ = node.greet(&seed);
            });
        }
    }

    fn leave_group(&self) {
        let _ = std::fs::remove_file(core::config_dir().join("group.key"));
        let _ = std::fs::remove_file(core::config_dir().join("state.json"));
        // The node keeps running until restart; quitting is the clean way out.
        slint::quit_event_loop().unwrap_or_default();
    }

    fn rename(&self, name: String) {
        let name: String = name.trim().chars().take(60).collect();
        if name.is_empty() {
            return;
        }
        self.settings.borrow_mut().name = Some(name.clone());
        self.settings.borrow().save();
        if let Some(n) = self.node.borrow().as_ref() {
            n.rename(&name);
        }
        self.refresh();
    }

    fn copy_invite(&self) {
        if let Some(n) = self.node.borrow().as_ref() {
            // Written as our own clipboard change, so it isn't synced to other devices.
            let invite = core::invite_link(&n.key, &n.me().addr);
            let mut last = self.last_sha.lock().unwrap();
            *last = core::sha256_hex(invite.as_bytes());
            clip::write_text(&invite);
            self.each(|g| g.set_invite_copied(true));
        }
    }

    // ------------------------------------------------------------------ copying here → everywhere

    fn on_local_copy(&self) {
        let Some(node) = self.node.borrow().clone() else { return };
        let settings = self.settings.borrow();
        if !settings.paused {
            let _ = self.copied.send(CopiedHere { node, hub: self.hub.borrow().clone(), sync_files: settings.sync_files });
        } else {
            // The last clip isn't on the clipboard any more, so it counts as news again.
            self.last_sha.lock().unwrap().clear();
        }
    }

    // ------------------------------------------------------------------ everywhere → here

    fn on_received(&self, c: Clip) {
        self.apply(c);
        self.refresh();
    }

    fn apply(&self, c: Clip) {
        let Some(node) = self.node.borrow().clone() else { return };
        let settings = self.settings.borrow().clone();
        if c.origin == node.me().id || settings.paused {
            return;
        }
        let hub = self.hub.borrow().clone();
        {
            let mut last = self.last_sha.lock().unwrap();
            // Known already, or overtaken by something copied here since.
            if *last == c.sha256 || node.newest().is_some_and(|n| n.id != c.id) {
                return;
            }
            last.clone_from(&c.sha256);
            if c.kind == "text" {
                clip::write_text(c.text.as_deref().unwrap_or_default());
            }
        }
        if c.kind == "text" {
            if let Some(h) = hub {
                self.rt.spawn_blocking(move || h.send_text(c.text.as_deref().unwrap_or_default()));
            }
            return;
        }
        if !settings.sync_files || c.size > 150_000_000 {
            return;
        }
        let last_sha = Arc::clone(&self.last_sha);
        self.rt.spawn(async move {
            // The device that has it may have gone to sleep right after the copy.
            let waits = [5, 15, 60, 300, 900].map(Duration::from_secs);
            let Some(blob) = node.fetch_blob_retrying(&c, &settings::blob_dir(), &waits).await else { return };
            tokio::task::spawn_blocking(move || {
                let name = c.name.clone().unwrap_or_else(|| "clip".into());
                let (dest, exists) = settings::unique_download(&name, &c.sha256);
                if !exists && std::fs::copy(&blob, &dest).is_err() {
                    return;
                }
                if put_file(&dest, is_png(&c), &c.sha256, &last_sha) {
                    let (c, dest) = (c.clone(), dest.clone());
                    on_ui(move |a| {
                        *a.newest_file.borrow_mut() = Some((c.sha256.clone(), dest));
                        notify_received(&c);
                        a.refresh();
                    });
                }
                // Last: a hub that is slow or off mustn't hold up the paste.
                if let Some(h) = hub {
                    h.send_file(&dest, &name, c.mime.as_deref().unwrap_or("application/octet-stream"), &c.kind);
                }
            });
        });
    }

    fn on_hub_item(&self, item: hub::Item) {
        let Some(node) = self.node.borrow().clone() else { return };
        let settings = self.settings.borrow().clone();
        if item.device == node.me().name || settings.paused {
            return;
        }
        // A peer's clip already went to the whole group directly; apply its hub copy here
        // (in case the direct push didn't get through) but don't send it on again.
        let from_peer = node.state.lock().unwrap().peers.values().any(|p| p.info.name == item.device);
        let text = (item.kind == "text").then(|| item.text.clone().unwrap_or_default());
        {
            let mut last = self.last_sha.lock().unwrap();
            if *last == item.sha256 {
                return;
            }
            last.clone_from(&item.sha256);
            if let Some(t) = &text {
                clip::write_text(t);
            }
        }
        // Carry it into the peer group too, so new apps get what hub-only devices copy.
        if let Some(text) = text {
            self.rt.spawn_blocking(move || {
                if !from_peer {
                    node.push_all(&node.new_text_clip(text));
                }
                on_ui(|a| a.refresh());
            });
            return;
        }
        if !settings.sync_files {
            return;
        }
        let Some(h) = self.hub.borrow().clone() else { return };
        let last_sha = Arc::clone(&self.last_sha);
        self.rt.spawn_blocking(move || {
            let name = item.filename.clone().unwrap_or_else(|| "clip".into());
            let (dest, exists) = settings::unique_download(&name, &item.sha256);
            if !exists && h.download(&item, &dest).is_none() {
                return;
            }
            let mime = item.mime.clone().unwrap_or_else(|| "application/octet-stream".into());
            let kind = if item.kind == "image" { "image" } else { "file" };
            let put = put_file(&dest, kind == "image" && mime == "image/png", &item.sha256, &last_sha);
            // The clip before the panel is told: the file is shown with the clip it belongs to.
            let clip = if from_peer { None } else { node.new_file_clip(kind, &dest, name, mime).ok() };
            if put {
                let (sha, dest) = (item.sha256.clone(), dest.clone());
                on_ui(move |a| {
                    *a.newest_file.borrow_mut() = Some((sha, dest));
                    a.refresh();
                });
            }
            if let Some(c) = clip {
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
        let name = self.node.borrow().as_ref().map(|n| n.me().name).unwrap_or_else(hostname);
        let h = hub::Hub::new(url, token, name);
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
        }
        // Nothing more is sent to the hub or taken from it.
        if let Some(h) = self.hub.borrow_mut().take() {
            h.stop();
        }
        self.hub_ok.set(false);
        self.refresh();
    }

    // ------------------------------------------------------------------ actions

    fn copy_clip(&self) {
        let Some(node) = self.node.borrow().clone() else { return };
        let Some(c) = node.newest() else { return };
        let _ = self.flyout.hide();
        self.last_sha.lock().unwrap().clone_from(&c.sha256);
        if c.kind == "text" {
            clip::write_text(&c.text.unwrap_or_default());
        } else if let Some(f) = self.file_of(&c) {
            let last_sha = Arc::clone(&self.last_sha);
            self.rt.spawn_blocking(move || put_file(&f, is_png(&c), &c.sha256, &last_sha));
        }
    }

    fn show_file(&self) {
        let newest = self.node.borrow().as_ref().and_then(|n| n.newest());
        if let Some(f) = newest.and_then(|c| self.file_of(&c)) {
            reveal(&f);
        }
    }

    /// Where a clip's file is on this computer, if it is the one that was last copied or
    /// fetched. The file of the clip before must not stand in for one that hasn't arrived.
    fn file_of(&self, c: &Clip) -> Option<PathBuf> {
        self.newest_file.borrow().as_ref().filter(|(sha, _)| *sha == c.sha256).map(|(_, path)| path.clone())
    }

    fn toggle_pause(&self) {
        let paused = !self.settings.borrow().paused;
        self.settings.borrow_mut().paused = paused;
        self.settings.borrow().save();
        self.refresh();
    }

    fn set_sync_files(&self, v: bool) {
        self.settings.borrow_mut().sync_files = v;
        self.settings.borrow().save();
    }

    fn set_login(&self, on: bool) {
        set_login_item(on);
        self.refresh();
    }

    fn notice_clicked(&self) {
        if self.firewall_blocked.get() {
            // Asks for the password in the system's own dialog (polkit), not a terminal.
            self.rt.spawn_blocking(|| {
                let ok = open_firewall();
                on_ui(move |a| {
                    a.firewall_blocked.set(!ok && firewall_blocked());
                    a.refresh();
                });
            });
        } else if let Some(url) = self.update_url.borrow().clone() {
            let _ = open::that(url);
        } else if cfg!(windows) {
            let _ = open::that("tailscale:");
        }
    }

    fn check_updates(&self, by_user: bool) {
        if let Some(url) = self.update_url.borrow().clone() {
            // Known already. The user's click opens it; the timer has nothing to add.
            if by_user {
                let _ = open::that(url);
            }
            return;
        }
        let now = chrono::Utc::now().timestamp();
        if !by_user && now - self.settings.borrow().last_update_check < 6 * 3600 {
            return;
        }
        self.settings.borrow_mut().last_update_check = now;
        self.settings.borrow().save();
        self.each(|g| g.set_update_note("Checking…".into()));
        self.rt.spawn_blocking(move || {
            let found = latest_release();
            on_ui(move |a| {
                let note = match &found {
                    Ok(Some(_)) => "",
                    Ok(None) => "You’re on the latest version.",
                    Err(_) => "Couldn’t check for updates.",
                };
                *a.update_url.borrow_mut() = found.ok().flatten();
                a.each(|g| g.set_update_note(note.into()));
                a.refresh();
            });
        });
    }
}

// ---------------------------------------------------------------------- clipboard work, off the UI thread

/// Reads what was copied on this computer and sends it everywhere.
fn share_copy(to: CopiedHere, last_sha: &Mutex<String>) {
    // Held until this copy is the newest clip, so what arrives in between is judged against it.
    // None if it's nothing new: what we put there ourselves, or the same thing copied again.
    let is_news = |sha: &str| {
        let mut last = last_sha.lock().unwrap();
        (*last != sha).then(|| {
            *last = sha.to_string();
            last
        })
    };
    let file = |path: PathBuf, kind: &str, name: String, mime: String, sha: String, size: u64| {
        (to.node.new_hashed_file_clip(kind, &path, name, mime, sha, size), Some(path))
    };
    let (clip, path) = match clip::read() {
        Some(clip::Copied::Text(t)) => {
            if t.len() > core::MAX_TEXT {
                return;
            }
            let Some(_last) = is_news(&core::sha256_hex(t.as_bytes())) else { return };
            (to.node.new_text_clip(t), None)
        }
        Some(clip::Copied::Image(png)) if to.sync_files => {
            let sha = core::sha256_hex(&png);
            let Some(_last) = is_news(&sha) else { return };
            let path = settings::blob_dir().join(&sha);
            if std::fs::write(&path, &png).is_err() {
                return;
            }
            core::prune_blobs(&settings::blob_dir(), Some(&sha));
            let name = chrono::Local::now().format("Screenshot %Y-%m-%d at %H.%M.%S.png").to_string();
            file(path, "image", name, "image/png".into(), sha, png.len() as u64)
        }
        Some(clip::Copied::Files(files)) if to.sync_files => {
            let Some(f) = files.into_iter().find(|f| f.metadata().is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= 150_000_000)) else { return };
            let Ok((sha, size)) = core::sha256_file(&f) else { return };
            let Some(_last) = is_news(&sha) else { return };
            let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
            let mime = mime_for(&name);
            let kind = if mime.starts_with("image/") { "image" } else { "file" };
            file(f, kind, name, mime, sha, size)
        }
        _ => return,
    };
    // At the same time, so a hub or a device that doesn't answer holds up nobody else.
    if let Some(h) = to.hub {
        let (c, path) = (clip.clone(), path.clone());
        std::thread::spawn(move || match (c.text, path) {
            (Some(t), _) => h.send_text(&t),
            (None, Some(p)) => h.send_file(&p, &c.name.unwrap_or_default(), &c.mime.unwrap_or_default(), &c.kind),
            _ => {}
        });
    }
    let node = to.node;
    let file = path.map(|p| (clip.sha256.clone(), p));
    std::thread::spawn(move || node.push_all(&clip));
    on_ui(move |a| {
        if file.is_some() {
            *a.newest_file.borrow_mut() = file;
        }
        a.refresh();
    });
}

/// Puts a file from another device on the clipboard, unless something newer was copied
/// while it was on its way. Returns whether it did.
fn put_file(path: &std::path::Path, as_picture: bool, sha: &str, last_sha: &Mutex<String>) -> bool {
    let picture = as_picture.then(|| clip::picture(path)).flatten();
    let last = last_sha.lock().unwrap();
    if *last != sha {
        return false;
    }
    match picture {
        Some(p) => clip::write_picture(p),
        None => clip::write_file(path),
    }
    true
}

// ---------------------------------------------------------------------- helpers

/// The start of a clip on one line, for the tray menu.
fn one_line(c: &Clip) -> String {
    let start: String = match &c.text {
        Some(t) => t.trim_start().chars().take(200).collect(),
        None => return c.name.clone().unwrap_or_default(),
    };
    start.split_whitespace().collect::<Vec<_>>().join(" ")
}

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
    let secs = (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds();
    match secs {
        s if s < 45 => "just now".into(),
        s if s < 3600 => format!("{} min ago", (s / 60).max(1)),
        s if s < 86_400 => t.with_timezone(&chrono::Local).format("%H:%M").to_string(),
        _ => t.with_timezone(&chrono::Local).format("%b %-d").to_string(),
    }
}

fn mime_for(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
    .into()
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

fn thumbnail(path: &std::path::Path) -> Option<slint::Image> {
    // Screenshots copied here are stored under their hash, so the name says nothing.
    let img = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?.thumbnail(88, 88).to_rgba8();
    let (w, h) = img.dimensions();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Some(slint::Image::from_rgba8(buf))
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

/// GitHub's latest release: the download URL of this platform's build, if it's newer.
fn latest_release() -> Result<Option<String>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(15))).build().into();
    let v: serde_json::Value = agent
        .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", &format!("TailClip-{PLATFORM}/{VERSION}"))
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().unwrap_or("").trim_start_matches('v');
    let newer = {
        let p = |s: &str| s.split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
        p(tag) > p(VERSION)
    };
    let want = installer_suffix();
    let asset = v["assets"].as_array().and_then(|a| {
        a.iter().find_map(|x| {
            let name = x["name"].as_str()?;
            (name.starts_with("TailClip-") && name.ends_with(&want)).then(|| x["browser_download_url"].as_str().map(str::to_string)).flatten()
        })
    });
    // No installer of this kind in the release: send the user to the release page.
    let page = v["html_url"].as_str().map(str::to_string);
    Ok(if newer { asset.or(page) } else { None })
}

/// The end of the installer's file name for this computer, e.g. "windows-x64.exe",
/// "linux-amd64.deb" or "linux-x86_64.pkg.tar.zst" (see packaging/).
fn installer_suffix() -> String {
    if cfg!(windows) {
        return "windows-x64.exe".into();
    }
    let arm = cfg!(target_arch = "aarch64");
    if std::path::Path::new("/usr/bin/pacman").exists() {
        format!("linux-{}.pkg.tar.zst", if arm { "aarch64" } else { "x86_64" })
    } else {
        format!("linux-{}.deb", if arm { "arm64" } else { "amd64" })
    }
}

// ---------------------------------------------------------------------- per-platform bits

#[cfg(windows)]
fn single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\TailClipApp\0".encode_utf16().collect();
    unsafe {
        CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
fn single_instance() -> bool {
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = PathBuf::from(dir).join("tailclip-app.sock");
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(_) if UnixStream::connect(&path).is_ok() => return false,
        Err(_) => {
            // Left behind by a crash.
            let _ = std::fs::remove_file(&path);
            match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(_) => return true,
            }
        }
    };
    Box::leak(Box::new(listener));
    true
}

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
                 [Service]\nExecStart={exe} --background\nRestart=on-failure\nRestartSec=3\n\n\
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

/// Says that an image or file has arrived, as the desktop's own notification.
#[cfg(not(windows))]
fn notify_received(c: &Clip) {
    let name = c.name.as_deref().map(core::safe_file_name).unwrap_or_default();
    let (title, body) = if is_png(c) {
        (format!("Image from {}", c.origin_name), "It’s on your clipboard, ready to paste.")
    } else {
        (format!("{name} from {}", c.origin_name), "Saved to Downloads/TailClip and ready to paste.")
    };
    std::thread::spawn(move || {
        let hints = std::collections::HashMap::<&str, zbus::zvariant::Value>::new();
        let sent = zbus::blocking::Connection::session().and_then(|bus| {
            bus.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &("TailClip", 0u32, "tailclip", title.as_str(), body, Vec::<&str>::new(), hints, -1i32),
            )
        });
        if let Err(e) = sent {
            tailclip_core::log(format!("no notification: {e}"));
        }
    });
}

#[cfg(windows)]
fn notify_received(_: &Clip) {}

fn reveal(path: &std::path::Path) {
    if cfg!(windows) {
        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    } else if let Some(dir) = path.parent() {
        let _ = open::that(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(kind: &str, name: &str, mime: &str) -> Clip {
        Clip {
            id: String::new(),
            origin: String::new(),
            origin_name: String::new(),
            stamp: 1,
            kind: kind.into(),
            text: None,
            name: Some(name.into()),
            mime: Some(mime.into()),
            size: 1,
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
    fn a_screenshot_stored_under_its_hash_has_a_thumbnail() {
        let path = std::env::temp_dir().join(format!("tailclip-thumb-{}", std::process::id()));
        std::fs::write(&path, include_bytes!("../assets/tray-32.png")).unwrap();
        let thumb = thumbnail(&path);
        let _ = std::fs::remove_file(&path);
        assert!(thumb.is_some());
    }

    #[test]
    fn a_cached_value_is_made_once_per_key() {
        let (slot, made) = (RefCell::new(None), Cell::new(0));
        let get = |k: &str| cached(&slot, &k.to_string(), |k| { made.set(made.get() + 1); k.len() });
        assert_eq!((get("a"), get("a"), get("bb"), get("bb")), (1, 1, 2, 2));
        assert_eq!(made.get(), 2);
    }
}
