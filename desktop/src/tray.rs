//! The tray icon. Windows: the notification-area icon opens the flyout next to it.
//! Linux: a StatusNotifierItem over D-Bus with a monochrome glyph that follows the
//! system's dark or light mode, like a Mac menu bar icon. Clicking it opens the same
//! panel (placed under the pointer on Hyprland); right-clicking shows a short menu.

use crate::{on_ui, App, InTray};

#[cfg(windows)]
pub type Handle = tray_icon::TrayIcon;
#[cfg(not(windows))]
pub type Handle = ksni::Handle<LinuxTray>;

fn icon_rgba(png: &[u8]) -> (Vec<u8>, u32, u32) {
    let img = image::load_from_memory(png).expect("tray icon").to_rgba8();
    let (w, h) = img.dimensions();
    (img.into_raw(), w, h)
}

#[cfg(windows)]
impl App {
    pub fn make_tray(&self) {
        use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
        let menu = Menu::new();
        let open = MenuItem::with_id("open", "Open TailClip", true, None);
        let pause = MenuItem::with_id("pause", "Pause or resume syncing", true, None);
        let settings = MenuItem::with_id("settings", "Settings…", true, None);
        let quit = MenuItem::with_id("quit", "Quit TailClip", true, None);
        let _ = menu.append_items(&[&open, &pause, &PredefinedMenuItem::separator(), &settings, &quit]);
        let (rgba, w, h) = icon_rgba(include_bytes!("../assets/tray-32.png"));
        let tray = tray_icon::TrayIconBuilder::new()
            .with_icon(tray_icon::Icon::from_rgba(rgba, w, h).expect("tray icon"))
            .with_tooltip("TailClip")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .expect("tray icon");
        *self.tray.borrow_mut() = Some(tray);

        tray_icon::TrayIconEvent::set_event_handler(Some(|e: tray_icon::TrayIconEvent| {
            if let tray_icon::TrayIconEvent::Click { button: tray_icon::MouseButton::Left, button_state: tray_icon::MouseButtonState::Up, rect, .. } = e {
                let (x, y, w, h) = (rect.position.x, rect.position.y, rect.size.width as f64, rect.size.height as f64);
                on_ui(move |a| a.toggle_flyout(x + w / 2.0, y, y + h));
            }
        }));
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(|e: MenuEvent| {
            let id = e.id.0.clone();
            on_ui(move |a| match id.as_str() {
                "open" => a.toggle_flyout(f64::NAN, 0.0, 0.0),
                "pause" => a.toggle_pause(),
                "settings" => a.open_settings(0),
                "quit" => slint::quit_event_loop().unwrap_or_default(),
                _ => {}
            });
        })));
    }

    pub fn update_tray(&self, now: &InTray) {
        if let Some(t) = self.tray.borrow().as_ref() {
            let _ = t.set_tooltip(Some(format!("TailClip · {}", now.status)));
        }
    }
}

#[cfg(not(windows))]
pub struct LinuxTray {
    now: InTray,
    dark: bool,
    /// Whether a system tray is there to show the icon.
    there: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// How long after starting a tray may turn up before the app shows a window instead.
/// At login the app and the desktop's bar start at the same time.
#[cfg(not(windows))]
const TRAY_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// The glyph for a dark or light desktop. The tray asks for it on every update.
#[cfg(not(windows))]
fn glyph(dark: bool) -> Vec<ksni::Icon> {
    static MADE: [std::sync::OnceLock<Vec<ksni::Icon>>; 2] = [const { std::sync::OnceLock::new() }; 2];
    MADE[usize::from(dark)].get_or_init(|| draw_glyph(dark)).clone()
}

/// The white glyph, or black for light mode, as StatusNotifierItem pixmaps (ARGB32,
/// network byte order) at 32 and 64 px.
#[cfg(not(windows))]
fn draw_glyph(dark: bool) -> Vec<ksni::Icon> {
    [&include_bytes!("../assets/tray-mono-32.png")[..], &include_bytes!("../assets/tray-mono-64.png")[..]]
        .iter()
        .map(|png| {
            let (rgba, w, h) = icon_rgba(png);
            let v = if dark { 255 } else { 0 };
            let data = rgba.chunks_exact(4).flat_map(|p| [p[3], v, v, v]).collect();
            ksni::Icon { width: w as i32, height: h as i32, data }
        })
        .collect()
}

/// Whether the desktop asks apps for dark mode (XDG desktop portal).
#[cfg(not(windows))]
pub fn prefers_dark() -> bool {
    let read = || -> Option<u32> {
        let conn = zbus::blocking::Connection::session().ok()?;
        let reply = conn
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.Settings"),
                "ReadOne",
                &("org.freedesktop.appearance", "color-scheme"),
            )
            .ok()?;
        let v: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
        u32::try_from(v).ok()
    };
    // 1 = dark, 2 = light, 0 = no preference (most bars are dark then).
    read() != Some(2)
}

/// Calls `on_change` with the desktop's mode now, and whenever it switches between dark and light.
#[cfg(not(windows))]
fn watch_color_scheme(on_change: impl Fn(bool) + Send + 'static) {
    std::thread::spawn(move || {
        // Asked here and not while starting: a portal that is slow to answer (a common
        // misconfiguration on tiling desktops) would hold up the whole app for as long.
        on_change(prefers_dark());
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let Ok(proxy) = zbus::blocking::Proxy::new(&conn, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings") else { return };
        let Ok(signals) = proxy.receive_signal("SettingChanged") else { return };
        for _ in signals {
            on_change(prefers_dark());
        }
    });
}

#[cfg(not(windows))]
fn menu_label(s: &str) -> String {
    // Underscores mark keyboard shortcuts in tray menus; double them to show them.
    let one_line: String = s.chars().take(42).collect::<String>().replace('_', "__");
    if s.chars().count() > 42 { format!("{one_line}…") } else { one_line }
}

#[cfg(not(windows))]
impl ksni::Tray for LinuxTray {
    fn id(&self) -> String {
        "tailclip".into()
    }
    fn title(&self) -> String {
        "TailClip".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        glyph(self.dark)
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "TailClip".into(), description: self.now.status.clone(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        on_ui(|a| a.toggle_flyout_here());
    }
    fn watcher_online(&self) {
        self.there.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        // Stay: the icon appears once a tray does.
        self.there.store(false, std::sync::atomic::Ordering::Relaxed);
        true
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
        let mut items: Vec<MenuItem<Self>> = vec![StandardItem { label: menu_label(&self.now.status), enabled: false, ..Default::default() }.into()];
        if let Some((problem, action)) = &self.now.fix {
            items.push(StandardItem { label: menu_label(problem), enabled: false, ..Default::default() }.into());
            items.push(StandardItem { label: action.clone(), activate: Box::new(|_| on_ui(|a| a.notice_clicked())), ..Default::default() }.into());
        }
        items.push(MenuItem::Separator);
        if let Some(l) = &self.now.latest {
            items.push(StandardItem { label: format!("Copy “{}”", menu_label(l)), activate: Box::new(|_| on_ui(|a| a.copy_clip())), ..Default::default() }.into());
            items.push(MenuItem::Separator);
        }
        items.push(CheckmarkItem { label: "Pause syncing".into(), checked: self.now.paused, activate: Box::new(|_| on_ui(|a| a.toggle_pause())), ..Default::default() }.into());
        items.push(StandardItem { label: "Add a device…".into(), activate: Box::new(|_| on_ui(|a| a.open_settings(1))), ..Default::default() }.into());
        items.push(StandardItem { label: "Settings…".into(), activate: Box::new(|_| on_ui(|a| a.open_settings(0))), ..Default::default() }.into());
        items.push(MenuItem::Separator);
        items.push(StandardItem { label: "Quit TailClip".into(), activate: Box::new(|_| on_ui(|_| slint::quit_event_loop().unwrap_or_default())), ..Default::default() }.into());
        items
    }
}

#[cfg(not(windows))]
impl App {
    pub fn make_tray(&self) {
        use ksni::TrayMethods;
        use std::sync::atomic::{AtomicBool, Ordering};
        let there = std::sync::Arc::new(AtomicBool::new(true));
        // Dark until the desktop says otherwise: most bars are.
        let tray = LinuxTray { now: InTray { status: "Starting…".into(), paused: false, latest: None, fix: None }, dark: true, there: there.clone() };
        // A tray that isn't there yet is waited for: at login the bar may start after TailClip.
        match self.rt.block_on(tray.assume_sni_available(true).spawn()) {
            Ok(h) => {
                let handle = h.clone();
                let rt = self.rt.handle().clone();
                watch_color_scheme(move |dark| {
                    let h = handle.clone();
                    rt.spawn(async move {
                        h.update(move |t| t.dark = dark).await;
                    });
                });
                *self.tray.borrow_mut() = Some(h);
                slint::Timer::single_shot(TRAY_GRACE, move || {
                    if !there.load(Ordering::Relaxed) {
                        crate::with_app(|a| a.no_tray("none has turned up"));
                    }
                });
            }
            Err(e) => self.no_tray(&e.to_string()),
        }
    }

    /// No tray on this desktop: keeps the app reachable through its window.
    fn no_tray(&self, why: &str) {
        tailclip_core::log(format!("no system tray ({why}); showing Settings instead"));
        self.open_settings(0);
    }

    pub fn update_tray(&self, now: &InTray) {
        let (Some(h), now) = (self.tray.borrow().clone(), now.clone()) else { return };
        self.rt.spawn(async move { h.update(move |t| t.now = now).await });
    }
}
