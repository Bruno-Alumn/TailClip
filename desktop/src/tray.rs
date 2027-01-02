//! The tray icon. Windows: the notification-area icon opens the flyout next to it.
//! Linux: a StatusNotifierItem over D-Bus with a monochrome glyph that follows the
//! system's dark or light mode, like a Mac menu bar icon. Clicking it opens the same
//! panel (under the pointer on Hyprland, beside the icon on X11); right-clicking shows a
//! short menu.

use crate::{on_ui, App, InTray};
#[cfg(not(windows))]
use slint::ComponentHandle;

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
        let pause = MenuItem::with_id("pause", "Pause syncing", true, None);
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
        hear_clicks(&tray);
        *self.pause_item.borrow_mut() = Some(pause);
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
        if let Some(item) = self.pause_item.borrow().as_ref() {
            item.set_text(if now.paused { "Resume syncing" } else { "Pause syncing" });
        }
    }

    /// Puts the icon back if Windows doesn't know it. At a slow login Explorer can be too busy to
    /// take it, and tray-icon then waits for the message that Explorer has started, which came
    /// and went already. So it gets that message again.
    pub fn keep_tray(&self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, RegisterWindowMessageW};
        let (tray, now) = (self.tray.borrow(), self.in_tray.borrow());
        let (Some(t), Some(now)) = (tray.as_ref(), now.as_ref()) else { return };
        if t.set_tooltip(Some(format!("TailClip · {}", now.status))).is_err() {
            let name: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
            // SAFETY: the name ends with a zero, and the window is there as long as the icon.
            unsafe { PostMessageW(t.window_handle(), RegisterWindowMessageW(name.as_ptr()), 0, 0) };
        }
    }
}

/// What a click on the notification does. Windows has one at a time for an icon.
#[cfg(windows)]
static CLICK_ACTION: std::sync::Mutex<Option<crate::NotifyClick>> = std::sync::Mutex::new(None);

/// tray-icon doesn't pass on clicks on a notification, so its window is listened to here.
#[cfg(windows)]
fn hear_clicks(tray: &Handle) {
    use windows_sys::Win32::{Foundation::{HWND, LPARAM, LRESULT, WPARAM}, UI::{Shell::{DefSubclassProc, SetWindowSubclass, NIN_BALLOONUSERCLICK}, WindowsAndMessaging::WM_USER}};
    unsafe extern "system" fn heard(window: HWND, message: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
        // What happens to the icon comes as a message of tray-icon's own.
        if message >= WM_USER && l as u32 == NIN_BALLOONUSERCLICK {
            match CLICK_ACTION.lock().unwrap().take() {
                Some(crate::NotifyClick::Reveal(file)) => crate::reveal(&file),
                Some(crate::NotifyClick::OpenPanel) => on_ui(|a| a.open_flyout_from_notify()),
                None => {}
            }
        }
        // SAFETY: handed on as it came.
        unsafe { DefSubclassProc(window, message, w, l) }
    }
    // SAFETY: the window belongs to this thread, and the function is there as long as the app.
    unsafe { SetWindowSubclass(tray.window_handle(), Some(heard), 1, 0) };
}

/// Shows a notification on the tray icon. A click on it runs `action`.
#[cfg(windows)]
pub fn notify(tray: &Handle, title: &str, body: &str, action: Option<crate::NotifyClick>) {
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_INFO, NIM_MODIFY, NOTIFYICONDATAW};
    let mut data = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: tray.window_handle(), uFlags: NIF_INFO, ..Default::default() };
    data.szInfoTitle = fit(title);
    data.szInfo = fit(body);
    *CLICK_ACTION.lock().unwrap() = action;
    // tray-icon keeps to itself which number it gave the icon: a low one. Windows turns down
    // the ones it doesn't know.
    let shown = (1..=16).any(|id| {
        data.uID = id;
        // SAFETY: Windows reads the struct, whose size it is told.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
    });
    if !shown {
        tailclip_core::log("no notification: Windows doesn't know the tray icon");
    }
}

/// Text in the room Windows has for it, with a zero at its end.
#[cfg_attr(not(windows), allow(dead_code))]
fn fit<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0; N];
    let mut at = 0;
    for c in s.chars() {
        let mut two = [0; 2];
        let units = c.encode_utf16(&mut two);
        // With room for "…", in case it doesn't all fit.
        if at + units.len() + 2 > N {
            out[at] = 0x2026;
            break;
        }
        out[at..at + units.len()].copy_from_slice(units);
        at += units.len();
    }
    out
}

#[cfg(not(windows))]
pub struct LinuxTray {
    now: InTray,
    /// The clips before the newest one: (what to show, the clip's SHA-256).
    recent: Vec<(String, String)>,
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
            let data = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[3], v, v, v]).collect();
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
    fn activate(&mut self, x: i32, y: i32) {
        on_ui(move |a| {
            a.toggle_flyout_here();
            a.put_flyout_at(x, y);
        });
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
        use ksni::menu::{CheckmarkItem, MenuItem, StandardItem, SubMenu};
        let mut items: Vec<MenuItem<Self>> = vec![StandardItem { label: menu_label(&self.now.status), enabled: false, ..Default::default() }.into()];
        if let Some((problem, action)) = &self.now.fix {
            items.push(StandardItem { label: menu_label(problem), enabled: false, ..Default::default() }.into());
            items.push(StandardItem { label: action.clone(), activate: Box::new(|_| on_ui(|a| a.notice_clicked())), ..Default::default() }.into());
        }
        if let Some(why) = &self.now.not_sent {
            items.push(StandardItem { label: why.replace('_', "__"), enabled: false, ..Default::default() }.into());
        }
        items.push(MenuItem::Separator);
        if let Some(l) = &self.now.latest {
            items.push(StandardItem { label: format!("Copy “{}”", menu_label(l)), activate: Box::new(|_| on_ui(|a| a.copy_clip(false))), ..Default::default() }.into());
            if self.now.link {
                items.push(StandardItem { label: "Open link".into(), activate: Box::new(|_| on_ui(|a| a.open_link())), ..Default::default() }.into());
            }
        }
        if let Some(name) = &self.now.waiting {
            items.push(StandardItem { label: format!("Download “{}”", menu_label(name)), activate: Box::new(|_| on_ui(|a| a.download())), ..Default::default() }.into());
        }
        if let Some((name, tenths)) = &self.now.arriving {
            items.push(StandardItem { label: format!("Receiving “{}”, {tenths}0%", menu_label(name)), enabled: false, ..Default::default() }.into());
        }
        if !self.recent.is_empty() {
            let copy = |(label, sha): &(String, String)| {
                let sha = sha.clone();
                StandardItem { label: menu_label(label), activate: Box::new(move |_| { let sha = sha.clone(); on_ui(move |a| a.copy_recent(&sha, false)) }), ..Default::default() }.into()
            };
            let mut submenu: Vec<MenuItem<Self>> = self.recent.iter().map(copy).collect();
            submenu.push(MenuItem::Separator);
            submenu.push(StandardItem { label: "Clear".into(), activate: Box::new(|_| on_ui(|a| a.clear_recent())), ..Default::default() }.into());
            items.push(SubMenu { label: "Recent".into(), submenu, ..Default::default() }.into());
        }
        if self.now.latest.is_some() || self.now.waiting.is_some() || self.now.arriving.is_some() || !self.recent.is_empty() {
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

/// Where a panel of `size` goes for a click on a tray icon: under it, or above it in the lower
/// half of the `screen` (left, top, width, height), `bar` away from the click and inside the screen.
#[cfg(not(windows))]
fn beside((x, y): (i32, i32), (w, h): (i32, i32), [left, top, width, height]: [i32; 4], bar: i32) -> (i32, i32) {
    let below = y < top + height / 2;
    let inside = |at: i32, from: i32, room: i32| at.min(from + room).max(from);
    (inside(x - w / 2, left + 6, width - w - 12), inside(if below { y + bar } else { y - bar - h }, top, height - h))
}

#[cfg(not(windows))]
impl App {
    pub fn make_tray(&self) {
        use ksni::TrayMethods;
        use std::sync::atomic::{AtomicBool, Ordering};
        let there = std::sync::Arc::new(AtomicBool::new(true));
        // Dark until the desktop says otherwise: most bars are.
        let tray = LinuxTray { now: InTray { status: "Starting…".into(), paused: false, latest: None, waiting: None, arriving: None, link: false, not_sent: None, fix: None }, recent: vec![], dark: true, there: there.clone() };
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

    /// On X11, moves the panel next to the icon that was clicked at `x`, `y`: window managers
    /// open it in a corner. On Wayland apps can't place their windows.
    fn put_flyout_at(&self, x: i32, y: i32) {
        use slint::winit_030::WinitWindowAccessor;
        let window = self.flyout.window();
        // Some trays don't say where the click was.
        if std::env::var_os("WAYLAND_DISPLAY").is_some() || !window.is_visible() || (x, y) == (0, 0) {
            return;
        }
        let screens: Vec<_> = window.with_winit_window(|w| w.available_monitors().map(|m| (m.position(), m.size())).collect()).unwrap_or_default();
        let size = window.size();
        let screen = screens.iter().map(|(at, size)| [at.x, at.y, size.width as i32, size.height as i32]).find(|[left, top, w, h]| (*left..left + w).contains(&x) && (*top..top + h).contains(&y));
        if let Some(screen) = screen {
            let (x, y) = beside((x, y), (size.width as i32, size.height as i32), screen, (28.0 * window.scale_factor()) as i32);
            window.set_position(slint::PhysicalPosition::new(x, y));
        }
    }

    /// No tray on this desktop, like GNOME without its AppIndicator extension. Opening TailClip
    /// again from the apps menu shows it (`show_again`), so at login no window gets in the way.
    fn no_tray(&self, why: &str) {
        tailclip_core::log(format!("no system tray ({why}); opening TailClip again shows it"));
        self.each(|g| g.set_tray_hint("This desktop has no system tray, so TailClip runs out of sight. Open it again from your apps to see the latest clip, or to add your phone and other computers.".into()));
        if !std::env::args().any(|a| a == "--background") && !self.welcome.window().is_visible() {
            self.open_settings(0);
        }
    }

    pub fn update_tray(&self, now: &InTray) {
        let (Some(h), now) = (self.tray.borrow().clone(), now.clone()) else { return };
        let recent = crate::recent_for_menu();
        self.rt.spawn(async move { h.update(move |t| (t.now, t.recent) = (now, recent)).await });
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::{beside, menu_label};

    #[test]
    fn menu_label_escapes_underscores_and_truncates_utf8() {
        assert_eq!(menu_label("a_b_c"), "a__b__c");
        let exact = "é".repeat(42);
        assert_eq!(menu_label(&exact), exact);
        let longer = "é".repeat(43);
        assert_eq!(menu_label(&longer), format!("{}…", "é".repeat(42)));
        let with_under = format!("a_b_{}", "x".repeat(50));
        assert_eq!(menu_label(&with_under), format!("a__b__{}…", "x".repeat(38)));
    }

    #[test]
    fn the_panel_opens_next_to_the_icon_and_inside_the_screen() {
        let screen = [0, 0, 1024, 768];
        // A bar at the top, one at the bottom, and icons in the corners.
        assert_eq!(beside((500, 13), (340, 490), screen, 28), (330, 41));
        assert_eq!(beside((500, 755), (340, 490), screen, 28), (330, 237));
        assert_eq!(beside((1010, 13), (340, 490), screen, 28), (678, 41));
        assert_eq!(beside((5, 755), (340, 490), screen, 28), (6, 237));
        // A second screen to the right, and a panel taller than the screen.
        assert_eq!(beside((1100, 13), (340, 490), [1024, 0, 800, 600], 28), (1030, 41));
        assert_eq!(beside((500, 13), (340, 900), screen, 28), (330, 0));
    }
}

#[cfg(test)]
mod text_tests {
    #[test]
    fn a_long_name_is_cut_where_windows_has_no_more_room() {
        let fit = |s: &str| String::from_utf16(&super::fit::<8>(s)).unwrap();
        assert_eq!(fit("photo"), "photo\0\0\0");
        assert_eq!(fit("photos of"), "photos…\0");
        assert_eq!(fit("12345🐾"), "12345…\0\0", "not half a character");
    }
}
