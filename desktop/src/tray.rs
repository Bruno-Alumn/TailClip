//! The tray icon. Windows: the notification-area icon opens the flyout next to it.
//! Linux: a StatusNotifierItem over D-Bus whose menu is the main interface, since Wayland
//! doesn't let an app place a pop-up next to the icon; clicking the icon opens Settings.

use crate::{on_ui, App};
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

    pub fn update_tray(&self, status: String, _paused: bool, _latest: Option<String>, _fix: Option<(String, String)>) {
        if let Some(t) = self.tray.borrow().as_ref() {
            let _ = t.set_tooltip(Some(format!("TailClip · {status}")));
        }
    }
}

#[cfg(not(windows))]
pub struct LinuxTray {
    status: String,
    paused: bool,
    latest: Option<String>,
    /// A problem the user can fix from the menu: (what's wrong, the action).
    fix: Option<(String, String)>,
    icons: Vec<ksni::Icon>,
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
        self.icons.clone()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "TailClip".into(), description: self.status.clone(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        on_ui(|a| a.open_settings(0));
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
        let mut items: Vec<MenuItem<Self>> = vec![StandardItem { label: menu_label(&self.status), enabled: false, ..Default::default() }.into()];
        if let Some((problem, action)) = &self.fix {
            items.push(StandardItem { label: menu_label(problem), enabled: false, ..Default::default() }.into());
            items.push(StandardItem { label: action.clone(), activate: Box::new(|_| on_ui(|a| a.notice_clicked())), ..Default::default() }.into());
        }
        items.push(MenuItem::Separator);
        if let Some(l) = &self.latest {
            items.push(StandardItem { label: format!("Copy “{}”", menu_label(l)), activate: Box::new(|_| on_ui(|a| a.copy_clip())), ..Default::default() }.into());
            items.push(MenuItem::Separator);
        }
        items.push(CheckmarkItem { label: "Pause syncing".into(), checked: self.paused, activate: Box::new(|_| on_ui(|a| a.toggle_pause())), ..Default::default() }.into());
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
        let icons = [&include_bytes!("../assets/tray-32.png")[..], &include_bytes!("../assets/tray-64.png")[..]]
            .iter()
            .map(|png| {
                let (rgba, w, h) = icon_rgba(png);
                // StatusNotifierItem wants ARGB32 in network byte order.
                let data = rgba.chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
                ksni::Icon { width: w as i32, height: h as i32, data }
            })
            .collect();
        let tray = LinuxTray { status: "Starting…".into(), paused: false, latest: None, fix: None, icons };
        match self.rt.block_on(tray.spawn()) {
            Ok(h) => *self.tray.borrow_mut() = Some(h),
            Err(e) => {
                // No tray on this desktop: keep the app reachable through its window.
                eprintln!("TailClip: no system tray ({e}); showing Settings instead");
                let _ = self.settings_win.show();
            }
        }
    }

    pub fn update_tray(&self, status: String, paused: bool, latest: Option<String>, fix: Option<(String, String)>) {
        let Some(h) = self.tray.borrow().clone() else { return };
        self.rt.spawn(async move {
            h.update(move |t| {
                t.status = status;
                t.paused = paused;
                t.latest = latest;
                t.fix = fix;
            })
            .await;
        });
    }
}
