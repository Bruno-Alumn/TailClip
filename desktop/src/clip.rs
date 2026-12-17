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
    use super::Copied;
    use std::path::Path;

    // Linux gets its own module (Wayland data-control) in the next step.
    pub fn watch(_on_change: fn()) {}
    pub fn read() -> Option<Copied> {
        None
    }
    pub fn write_text(_text: &str) {}
    pub fn write_image(_png: &Path) {}
    pub fn write_file(_path: &Path) {}
}
