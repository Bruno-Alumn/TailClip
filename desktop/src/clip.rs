//! The system clipboard: notifications when it changes, reading what was copied, and
//! writing clips from other devices. Windows uses the event-driven clipboard listener;
//! other systems get their own module.

use std::path::PathBuf;

pub enum Copied {
    Text(String),
    /// PNG bytes.
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
}

#[cfg(windows)]
pub use win::*;
#[cfg(not(windows))]
pub use other::*;

#[cfg(windows)]
mod win {
    use super::Copied;
    use clipboard_win::{formats, get_clipboard, raw, register_format, set_clipboard, Clipboard, Setter};
    use std::cell::Cell;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::DataExchange::AddClipboardFormatListener;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, HWND_MESSAGE, WM_CLIPBOARDUPDATE, WNDCLASSW,
    };

    static ON_CHANGE: OnceLock<fn()> = OnceLock::new();

    thread_local! {
        /// Our own writes come back as change notifications; ignore those.
        static IGNORE_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_CLIPBOARDUPDATE {
            let ours = IGNORE_UNTIL.with(|c| c.get().is_some_and(|t| Instant::now() < t));
            if !ours {
                if let Some(f) = ON_CHANGE.get() {
                    f();
                }
            }
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// Calls `on_change` on this (the UI) thread whenever another app changes the clipboard.
    /// Must be called on the thread that runs the event loop.
    pub fn watch(on_change: fn()) {
        let _ = ON_CHANGE.set(on_change);
        let class: Vec<u16> = "TailClipClipboardListener\0".encode_utf16().collect();
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), hinst, std::ptr::null());
            AddClipboardFormatListener(hwnd);
        }
    }

    fn mark_own_write() {
        IGNORE_UNTIL.with(|c| c.set(Some(Instant::now() + Duration::from_millis(400))));
    }

    fn format_present(name: &str) -> bool {
        register_format(name).is_some_and(|f| clipboard_win::is_format_avail(f.get()))
    }

    /// Password managers mark what they copy so clipboard tools leave it alone.
    fn is_private() -> bool {
        if format_present("ExcludeClipboardContentFromMonitorProcessing") || format_present("Clipboard Viewer Ignore") {
            return true;
        }
        for name in ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"] {
            if let Some(f) = register_format(name) {
                if clipboard_win::is_format_avail(f.get()) {
                    let mut v = Vec::new();
                    if get_clipboard(formats::RawData(f.get())).map(|d: Vec<u8>| v = d).is_ok() && v.len() >= 4 && v[..4] == [0, 0, 0, 0] {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn read() -> Option<Copied> {
        let _clip = Clipboard::new_attempts(10).ok()?;
        if is_private() {
            return None;
        }
        if clipboard_win::is_format_avail(formats::CF_HDROP) {
            let files: Vec<String> = get_clipboard(formats::FileList).ok()?;
            return Some(Copied::Files(files.into_iter().take(5).map(PathBuf::from).collect()));
        }
        if let Some(png) = register_format("PNG") {
            if clipboard_win::is_format_avail(png.get()) {
                if let Ok(data) = get_clipboard::<Vec<u8>, _>(formats::RawData(png.get())) {
                    return Some(Copied::Image(data));
                }
            }
        }
        if clipboard_win::is_format_avail(formats::CF_DIB) || clipboard_win::is_format_avail(formats::CF_BITMAP) {
            if let Ok(bmp) = get_clipboard::<Vec<u8>, _>(formats::Bitmap) {
                if let Ok(img) = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp) {
                    let mut out = std::io::Cursor::new(Vec::new());
                    if img.write_to(&mut out, image::ImageFormat::Png).is_ok() {
                        return Some(Copied::Image(out.into_inner()));
                    }
                }
            }
        }
        let text: String = get_clipboard(formats::Unicode).ok()?;
        (!text.is_empty()).then_some(Copied::Text(text))
    }

    pub fn write_text(text: &str) {
        mark_own_write();
        let _ = set_clipboard(formats::Unicode, text);
    }

    /// Puts an image on the clipboard as a bitmap (what most apps paste) plus PNG (keeps transparency).
    pub fn write_image(png_path: &Path) {
        let Ok(png) = std::fs::read(png_path) else { return };
        let Ok(img) = image::load_from_memory(&png) else { return };
        let mut bmp = std::io::Cursor::new(Vec::new());
        if img.write_to(&mut bmp, image::ImageFormat::Bmp).is_err() {
            return;
        }
        mark_own_write();
        if let Ok(_clip) = Clipboard::new_attempts(10) {
            let _ = raw::empty();
            let _ = formats::Bitmap.write_clipboard(&bmp.into_inner());
            if let Some(f) = register_format("PNG") {
                let _ = raw::set_without_clear(f.get(), &png);
            }
        }
    }

    /// Puts a file on the clipboard so Explorer pastes the file itself.
    pub fn write_file(path: &Path) {
        mark_own_write();
        let p = path.to_string_lossy().to_string();
        if let Ok(_clip) = Clipboard::new_attempts(10) {
            let _ = raw::empty();
            let files = [p.as_str()];
            let _ = formats::FileList.write_clipboard(&files[..]);
        }
    }
}

#[cfg(not(windows))]
mod other {
    //! Wayland: a data-control listener tells us when the selection changes (event-driven,
    //! no polling, no wl-paste processes); wl-clipboard-rs reads and serves contents.
    use super::Copied;
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::{wl_registry, wl_seat};
    use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
        zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    };
    use wl_clipboard_rs::copy::{self, MimeSource, MimeType as CopyMime, Source};
    use wl_clipboard_rs::paste::{self, ClipboardType, MimeType, Seat};

    /// Our own writes come back as selection changes; ignore them until this time (ms).
    static IGNORE_UNTIL: AtomicU64 = AtomicU64::new(0);

    fn now_ms() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
    }

    fn mark_own_write() {
        IGNORE_UNTIL.store(now_ms() + 400, Ordering::SeqCst);
    }

    struct Watch {
        on_change: fn(),
        first: bool,
        current: Option<ZwlrDataControlOfferV1>,
        finished: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Watch {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<wl_seat::WlSeat, ()> for Watch {
        fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<ZwlrDataControlManagerV1, ()> for Watch {
        fn event(_: &mut Self, _: &ZwlrDataControlManagerV1, _: <ZwlrDataControlManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<ZwlrDataControlOfferV1, ()> for Watch {
        fn event(_: &mut Self, _: &ZwlrDataControlOfferV1, _: <ZwlrDataControlOfferV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<ZwlrDataControlDeviceV1, ()> for Watch {
        fn event(st: &mut Self, _: &ZwlrDataControlDeviceV1, ev: zwlr_data_control_device_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            match ev {
                zwlr_data_control_device_v1::Event::Selection { id } => {
                    if let Some(old) = st.current.take() {
                        old.destroy();
                    }
                    st.current = id;
                    // The compositor reports the existing selection when we connect; that isn't news.
                    if std::mem::replace(&mut st.first, false) {
                        return;
                    }
                    if st.current.is_some() && now_ms() >= IGNORE_UNTIL.load(Ordering::SeqCst) {
                        let f = st.on_change;
                        let _ = slint::invoke_from_event_loop(f);
                    }
                }
                zwlr_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
                zwlr_data_control_device_v1::Event::Finished => st.finished = true,
                _ => {}
            }
        }
        event_created_child!(Watch, ZwlrDataControlDeviceV1, [
            zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
        ]);
    }

    fn watch_loop(on_change: fn()) -> Result<(), String> {
        let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
        let (globals, mut queue) = registry_queue_init::<Watch>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).map_err(|e| e.to_string())?;
        let mgr: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=2, ()).map_err(|_| "the compositor doesn't offer data-control".to_string())?;
        let _device = mgr.get_data_device(&seat, &qh, ());
        let mut st = Watch { on_change, first: true, current: None, finished: false };
        while !st.finished {
            queue.blocking_dispatch(&mut st).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Calls `on_change` on the UI thread whenever another app changes the clipboard.
    pub fn watch(on_change: fn()) {
        std::thread::spawn(move || loop {
            if let Err(e) = watch_loop(on_change) {
                eprintln!("TailClip: clipboard watch stopped ({e}); retrying");
            }
            // The compositor restarted or the session isn't up yet.
            std::thread::sleep(std::time::Duration::from_secs(3));
        });
    }

    fn get(mime: &str) -> Option<Vec<u8>> {
        let (mut pipe, _) = paste::get_contents(ClipboardType::Regular, Seat::Unspecified, MimeType::Specific(mime)).ok()?;
        let mut out = Vec::new();
        pipe.read_to_end(&mut out).ok()?;
        Some(out)
    }

    fn decode_uri(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn encode_path(p: &str) -> String {
        p.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    pub fn read() -> Option<Copied> {
        let types = paste::get_mime_types(ClipboardType::Regular, Seat::Unspecified).ok()?;
        // Password managers (KeePassXC, KDE apps) mark secrets so clipboard tools skip them.
        if types.contains("x-kde-passwordManagerHint") && get("x-kde-passwordManagerHint").is_none_or(|v| v.starts_with(b"secret")) {
            return None;
        }
        if types.contains("text/uri-list") {
            if let Some(raw) = get("text/uri-list") {
                let files: Vec<PathBuf> = String::from_utf8_lossy(&raw)
                    .lines()
                    .filter_map(|l| l.trim().strip_prefix("file://"))
                    .map(|p| PathBuf::from(decode_uri(p)))
                    .take(5)
                    .collect();
                if !files.is_empty() {
                    return Some(Copied::Files(files));
                }
            }
        }
        if types.contains("image/png") {
            return get("image/png").map(Copied::Image);
        }
        let (mut pipe, _) = paste::get_contents(ClipboardType::Regular, Seat::Unspecified, MimeType::Text).ok()?;
        let mut text = String::new();
        pipe.read_to_string(&mut text).ok()?;
        (!text.is_empty()).then_some(Copied::Text(text))
    }

    fn set(sources: Vec<MimeSource>) {
        mark_own_write();
        // Served from a background thread until another app takes the clipboard.
        if let Err(e) = copy::Options::new().copy_multi(sources) {
            eprintln!("TailClip: couldn't set the clipboard: {e}");
        }
    }

    pub fn write_text(text: &str) {
        set(vec![MimeSource { source: Source::Bytes(text.as_bytes().into()), mime_type: CopyMime::Text }]);
    }

    pub fn write_image(png: &Path) {
        let Ok(data) = std::fs::read(png) else { return };
        set(vec![MimeSource { source: Source::Bytes(data.into()), mime_type: CopyMime::Specific("image/png".into()) }]);
    }

    /// File managers paste the file itself: uri-list for most, the GNOME format for Nautilus.
    pub fn write_file(path: &Path) {
        let uri = format!("file://{}", encode_path(&path.to_string_lossy()));
        set(vec![
            MimeSource { source: Source::Bytes(format!("{uri}\r\n").into_bytes().into()), mime_type: CopyMime::Specific("text/uri-list".into()) },
            MimeSource { source: Source::Bytes(format!("copy\n{uri}").into_bytes().into()), mime_type: CopyMime::Specific("x-special/gnome-copied-files".into()) },
        ]);
    }
}
