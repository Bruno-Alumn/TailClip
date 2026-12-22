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

/// A PNG as a plain 24-bit BMP, the kind the Windows clipboard takes as it is. A picture
/// with transparency or shades of grey would become a BMP with colour masks or a palette,
/// which doesn't survive the way there. What was see-through turns white.
#[cfg(any(windows, test))]
fn flat_bmp(png: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(png).ok()?;
    let rgb = if img.color().has_alpha() {
        let img = img.into_rgba8();
        image::RgbImage::from_fn(img.width(), img.height(), |x, y| {
            let [r, g, b, a] = img.get_pixel(x, y).0.map(u32::from);
            image::Rgb([r, g, b].map(|c| ((c * a + 255 * (255 - a) + 127) / 255) as u8))
        })
    } else {
        img.into_rgb8()
    };
    let mut bmp = std::io::Cursor::new(Vec::new());
    rgb.write_to(&mut bmp, image::ImageFormat::Bmp).ok()?;
    Some(bmp.into_inner())
}

#[cfg(windows)]
mod win {
    use super::Copied;
    use clipboard_win::{formats, get_clipboard, raw, register_format, Clipboard, Setter};
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::DataExchange::AddClipboardFormatListener;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, HWND_MESSAGE, WM_CLIPBOARDUPDATE, WNDCLASSW,
    };

    static ON_CHANGE: OnceLock<fn()> = OnceLock::new();

    /// Our own writes, from any thread, come back as change notifications; ignore those.
    static IGNORE_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
    /// How often to try, 5 ms apart, while another app has the clipboard open.
    const TRIES: usize = 60;

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_CLIPBOARDUPDATE {
            let ours = IGNORE_UNTIL.lock().is_ok_and(|t| t.is_some_and(|t| Instant::now() < t));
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
        if let Ok(mut t) = IGNORE_UNTIL.lock() {
            *t = Some(Instant::now() + Duration::from_millis(400));
        }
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

    /// What was copied. Waits for the app it came from, so not for the UI thread.
    pub fn read() -> Option<Copied> {
        let _clip = Clipboard::new_attempts(TRIES).ok()?;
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
        // As patient as for pictures and files: a clip that can't be written is lost.
        if let Ok(_clip) = Clipboard::new_attempts(TRIES) {
            mark_own_write();
            // Empties the clipboard first.
            let _ = formats::Unicode.write_clipboard(&text);
        }
    }

    /// An image ready for the clipboard. Converting a large one takes a moment.
    pub struct Picture {
        png: Vec<u8>,
        bmp: Vec<u8>,
    }

    pub fn picture(png_path: &Path) -> Option<Picture> {
        let png = std::fs::read(png_path).ok()?;
        let bmp = super::flat_bmp(&png)?;
        Some(Picture { png, bmp })
    }

    /// Puts an image on the clipboard as a bitmap (what most apps paste) plus PNG (keeps transparency).
    pub fn write_picture(p: Picture) {
        if let Ok(_clip) = Clipboard::new_attempts(TRIES) {
            mark_own_write();
            let _ = raw::empty();
            let _ = formats::Bitmap.write_clipboard(&p.bmp);
            if let Some(f) = register_format("PNG") {
                let _ = raw::set_without_clear(f.get(), &p.png);
            }
        }
    }

    /// Puts a file on the clipboard so Explorer pastes the file itself.
    pub fn write_file(path: &Path) {
        let p = path.to_string_lossy().to_string();
        if let Ok(_clip) = Clipboard::new_attempts(TRIES) {
            mark_own_write();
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
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    use std::io::Read;
    use std::os::fd::AsFd;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};
    use wayland_client::backend::ObjectId;
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::{wl_registry, wl_seat};
    use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
        zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    };
    use wl_clipboard_rs::copy::{self, MimeSource, MimeType as CopyMime, Source};
    use wl_clipboard_rs::paste::{self, ClipboardType, MimeType, Seat};

    /// Offered along with the text and files TailClip puts on the clipboard, to tell them
    /// from what other apps copy. Every write has its own mark: a clipboard manager that
    /// brings back an older clip brings back the mark it had then, and that is a copy like
    /// any other.
    const OURS: &str = "application/x-tailclip-";
    /// The mark of the last write.
    static MARK: Mutex<String> = Mutex::new(String::new());

    fn is_ours(mime: &str) -> bool {
        mime.starts_with(OURS) && MARK.lock().is_ok_and(|mark| *mark == mime)
    }

    struct Watch {
        on_change: fn(),
        first: bool,
        current: Option<ZwlrDataControlOfferV1>,
        /// The last offer that came from TailClip itself.
        ours: Option<ObjectId>,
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
        fn event(st: &mut Self, offer: &ZwlrDataControlOfferV1, ev: zwlr_data_control_offer_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if matches!(ev, zwlr_data_control_offer_v1::Event::Offer { mime_type } if is_ours(&mime_type)) {
                st.ours = Some(offer.id());
            }
        }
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
                    if st.current.as_ref().is_some_and(|o| st.ours != Some(o.id())) {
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
        let mut st = Watch { on_change, first: true, current: None, ours: None, finished: false };
        while !st.finished {
            queue.blocking_dispatch(&mut st).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Calls `on_change` on the UI thread whenever another app changes the clipboard.
    pub fn watch(on_change: fn()) {
        std::thread::spawn(move || {
            let mut said = String::new();
            loop {
                let began = std::time::Instant::now();
                if let Err(e) = watch_loop(on_change) {
                    // Said once while it keeps failing the same way. On a desktop without
                    // data-control that is every try, for as long as TailClip runs.
                    if e != said || began.elapsed() > std::time::Duration::from_secs(10) {
                        tailclip_core::log(format!("clipboard watch stopped ({e}); retrying"));
                        said = e;
                    }
                }
                // The compositor restarted or the session isn't up yet.
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        });
    }

    fn get(mime: MimeType) -> Option<Vec<u8>> {
        let (pipe, _) = paste::get_contents(ClipboardType::Regular, Seat::Unspecified, mime).ok()?;
        read_all(pipe, Timespec { tv_sec: 10, tv_nsec: 0 })
    }

    /// Reads what another app sends, giving up once nothing has come for as long as `patience`:
    /// an app that hangs would keep every later copy waiting.
    fn read_all(mut pipe: impl Read + AsFd, patience: Timespec) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = vec![0; 1 << 16];
        loop {
            match poll(&mut [PollFd::new(&pipe, PollFlags::IN)], Some(&patience)) {
                Ok(0) => return None,
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => return None,
                Ok(_) => {}
            }
            match pipe.read(&mut buf).ok()? {
                0 => return Some(out),
                n => out.extend_from_slice(&buf[..n]),
            }
        }
    }

    fn decode_uri(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' {
                if let Some(v) = s.get(i + 1..i + 3).and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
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

    /// What was copied. Waits for the app it came from, so not for the UI thread.
    pub fn read() -> Option<Copied> {
        let types = paste::get_mime_types(ClipboardType::Regular, Seat::Unspecified).ok()?;
        // Password managers (KeePassXC, KDE apps) mark secrets so clipboard tools skip them.
        if types.contains("x-kde-passwordManagerHint") && get(MimeType::Specific("x-kde-passwordManagerHint")).is_none_or(|v| v.starts_with(b"secret")) {
            return None;
        }
        if types.contains("text/uri-list") {
            if let Some(raw) = get(MimeType::Specific("text/uri-list")) {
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
            return get(MimeType::Specific("image/png")).map(Copied::Image);
        }
        let text = String::from_utf8(get(MimeType::Text)?).ok()?;
        (!text.is_empty()).then_some(Copied::Text(text))
    }

    /// Puts `sources` on the clipboard. `marked` as TailClip's own, `watch` doesn't report it.
    fn set(mut sources: Vec<MimeSource>, marked: bool) {
        if marked {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|t| t.as_nanos()).unwrap_or_default();
            let mark = format!("{OURS}{now:x}");
            sources.push(MimeSource { source: Source::Bytes([].into()), mime_type: CopyMime::Specific(mark.clone()) });
            // Before the compositor can tell `watch` about the new offer.
            if let Ok(mut last) = MARK.lock() {
                *last = mark;
            }
        }
        // Served from a background thread until another app takes the clipboard.
        if let Err(e) = copy::Options::new().copy_multi(sources) {
            tailclip_core::log(format!("couldn't set the clipboard: {e}"));
        }
    }

    pub fn write_text(text: &str) {
        set(vec![MimeSource { source: Source::Bytes(text.as_bytes().into()), mime_type: CopyMime::Text }], true);
    }

    /// The bytes of an image, ready for the clipboard.
    pub struct Picture(Vec<u8>);

    pub fn picture(png: &Path) -> Option<Picture> {
        std::fs::read(png).ok().map(Picture)
    }

    /// Not marked: the types are offered in no particular order, and tools that take the
    /// first one when none is text (a plain `wl-paste` does) would get the empty mark instead
    /// of the picture every other time. A picture of ours is recognised by its hash.
    pub fn write_picture(p: Picture) {
        set(vec![MimeSource { source: Source::Bytes(p.0.into()), mime_type: CopyMime::Specific("image/png".into()) }], false);
    }

    /// File managers paste the file itself: uri-list for most, the GNOME format for Nautilus.
    pub fn write_file(path: &Path) {
        let uri = format!("file://{}", encode_path(&path.to_string_lossy()));
        let sources = vec![
            MimeSource { source: Source::Bytes(format!("{uri}\r\n").into_bytes().into()), mime_type: CopyMime::Specific("text/uri-list".into()) },
            MimeSource { source: Source::Bytes(format!("copy\n{uri}").into_bytes().into()), mime_type: CopyMime::Specific("x-special/gnome-copied-files".into()) },
        ];
        set(sources, true);
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Write;

        #[test]
        fn an_app_that_hangs_is_given_up_on() {
            let short = Timespec { tv_sec: 0, tv_nsec: 50_000_000 };
            let (from_app, mut app) = std::io::pipe().unwrap();
            app.write_all(b"half of it").unwrap();
            assert_eq!(read_all(from_app, short), None);

            let (from_app, mut app) = std::io::pipe().unwrap();
            let all = vec![7; 300_000];
            let sent = all.clone();
            let writes = std::thread::spawn(move || app.write_all(&sent).unwrap());
            assert_eq!(read_all(from_app, short), Some(all));
            writes.join().unwrap();
        }

        #[test]
        fn only_the_last_write_counts_as_ours() {
            let mark = |m: &str| *MARK.lock().unwrap() = m.to_string();
            assert!(!is_ours(""));
            mark("application/x-tailclip-1");
            assert!(is_ours("application/x-tailclip-1"));
            mark("application/x-tailclip-2");
            // Brought back by a clipboard manager, or left over from before a restart.
            assert!(!is_ours("application/x-tailclip-1"));
            assert!(!is_ours("text/plain"));
        }

        #[test]
        fn file_links_become_paths_and_back() {
            for path in ["/home/me/Müller 100%.pdf", "/tmp/請求書 #1?.txt"] {
                assert_eq!(decode_uri(&encode_path(path)), path);
            }
            // Not every app encodes what it should.
            for odd in ["/tmp/50%", "/tmp/%4", "/tmp/%€", "/tmp/%zz"] {
                assert_eq!(decode_uri(odd), odd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(img: image::DynamicImage) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn any_png_becomes_a_plain_24_bit_bmp() {
        let mut see_through = image::RgbaImage::from_pixel(3, 2, image::Rgba([200, 100, 0, 255]));
        see_through.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        see_through.put_pixel(1, 0, image::Rgba([0, 0, 0, 128]));
        let grey = image::GrayImage::from_pixel(3, 2, image::Luma([90]));
        let plain = image::RgbImage::from_pixel(3, 2, image::Rgb([1, 2, 3]));
        for img in [image::DynamicImage::from(see_through.clone()), grey.into(), plain.into()] {
            let bmp = flat_bmp(&png(img)).unwrap();
            let u32_at = |i: usize| u32::from_le_bytes(bmp[i..i + 4].try_into().unwrap());
            // A 40-byte BITMAPINFOHEADER, 24 bits a pixel, not compressed, pixels right after the headers.
            assert_eq!((u32_at(14), bmp[28], u32_at(30), u32_at(10)), (40, 24, 0, 54));
        }
        let back = image::load_from_memory(&flat_bmp(&png(see_through.into())).unwrap()).unwrap().into_rgb8();
        assert_eq!(back.get_pixel(0, 0).0, [255, 255, 255]);
        assert_eq!(back.get_pixel(1, 0).0, [127, 127, 127]);
        assert_eq!(back.get_pixel(2, 1).0, [200, 100, 0]);
        assert_eq!(flat_bmp(b"not a picture"), None);
    }
}
