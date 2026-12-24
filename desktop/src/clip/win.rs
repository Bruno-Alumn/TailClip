use super::{text_wins, Copied};
use clipboard_win::{formats, get, raw, register_format, Clipboard, Setter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::AddClipboardFormatListener;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, RegisterClassW, HWND_MESSAGE, WM_CLIPBOARDUPDATE, WNDCLASSW,
};

static ON_CHANGE: OnceLock<fn()> = OnceLock::new();

/// Put on the clipboard along with everything TailClip writes, to tell it from what other
/// apps copy.
const OURS: &str = "TailClip Own Copy";
/// Nothing was copied since the last write. A clipboard manager can bring back an older
/// clip together with its mark, and that is a copy like any other.
static UNTOUCHED: AtomicBool = AtomicBool::new(false);
/// How often to try, 5 ms apart, while another app has the clipboard open.
const TRIES: usize = 60;
/// The same for reading, which nobody waits for: Excel can hold on to a large copy for a while.
const READ_TRIES: usize = 400;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        // Several changes can arrive as one message, so what counts is what is there now.
        let ours = format_present(OURS) && UNTOUCHED.load(Ordering::SeqCst);
        if !ours {
            UNTOUCHED.store(false, Ordering::SeqCst);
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

/// Marks what was just written as ours, while the clipboard is still open.
fn mark_own_write() {
    if let Some(f) = register_format(OURS) {
        let _ = raw::set_without_clear(f.get(), b"1");
        UNTOUCHED.store(true, Ordering::SeqCst);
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
                if get(formats::RawData(f.get())).map(|d: Vec<u8>| v = d).is_ok() && v.len() >= 4 && v[..4] == [0, 0, 0, 0] {
                    return true;
                }
            }
        }
    }
    false
}

/// What was copied. Waits for the app it came from, so not for the UI thread.
pub fn read() -> Option<Copied> {
    // Open from the check to the last read, so what is read is what was checked: `get` leaves
    // it open, where clipboard-win's `get_clipboard` would close it.
    let open = Clipboard::new_attempts(READ_TRIES).ok()?;
    if is_private() {
        return None;
    }
    if clipboard_win::is_format_avail(formats::CF_HDROP) {
        let files: Vec<String> = get(formats::FileList).unwrap_or_default();
        if !files.is_empty() {
            return Some(Copied::Files(files.into_iter().take(super::MOST_FILES).map(PathBuf::from).collect()));
        }
    }
    let text = get::<String, _>(formats::Unicode).ok().filter(|t| !t.is_empty());
    // Excel puts a picture of the cells next to their text; browsers and the Snipping Tool
    // put a picture alone or with its address.
    if text.as_deref().is_some_and(text_wins) {
        return text.map(Copied::Text);
    }
    if let Some(png) = register_format("PNG") {
        if clipboard_win::is_format_avail(png.get()) {
            if let Ok(data) = get::<Vec<u8>, _>(formats::RawData(png.get())) {
                return Some(Copied::Image(data));
            }
        }
    }
    if clipboard_win::is_format_avail(formats::CF_DIB) || clipboard_win::is_format_avail(formats::CF_BITMAP) {
        if let Ok(bmp) = get::<Vec<u8>, _>(formats::Bitmap) {
            // Converting a large picture takes a moment; other apps can have the clipboard.
            drop(open);
            if let Ok(img) = image::load_from_memory_with_format(&bmp, image::ImageFormat::Bmp) {
                let mut out = std::io::Cursor::new(Vec::new());
                if img.write_to(&mut out, image::ImageFormat::Png).is_ok() {
                    return Some(Copied::Image(out.into_inner()));
                }
            }
        }
    }
    text.map(Copied::Text)
}

pub fn write_text(text: &str) {
    // As patient as for pictures and files: a clip that can't be written is lost.
    if let Ok(_clip) = Clipboard::new_attempts(TRIES) {
        // Empties the clipboard first.
        let _ = formats::Unicode.write_clipboard(&text);
        mark_own_write();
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
        let _ = raw::empty();
        let _ = formats::Bitmap.write_clipboard(&p.bmp);
        if let Some(f) = register_format("PNG") {
            let _ = raw::set_without_clear(f.get(), &p.png);
        }
        mark_own_write();
    }
}

/// Puts files and folders on the clipboard so Explorer pastes the files themselves.
pub fn write_files(paths: &[PathBuf]) {
    let files: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    if let Ok(_clip) = Clipboard::new_attempts(TRIES) {
        let _ = raw::empty();
        let _ = formats::FileList.write_clipboard(&files[..]);
        mark_own_write();
    }
}
