use crate::settings::Source;
use super::{from_html_format, may_be_rich, text_wins, to_html_format, Copied};
use clipboard_win::{formats, get, raw, register_format, Clipboard, Setter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows_sys::Win32::System::DataExchange::{AddClipboardFormatListener, GetClipboardOwner, GetClipboardSequenceNumber};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetForegroundWindow, GetWindowThreadProcessId, IsWindow, SetForegroundWindow, CreateWindowExW, DefWindowProcW, RegisterClassW, HWND_MESSAGE, WM_CLIPBOARDUPDATE, WM_HOTKEY, WNDCLASSW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};

static ON_CHANGE: OnceLock<fn(bool)> = OnceLock::new();
static ON_KEYS: OnceLock<fn()> = OnceLock::new();
/// The window that hears of both.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// The keys to choose from, so that there are some that no other app uses. The first is none.
pub const SHORTCUTS: [&str; 4] = ["Off", "Ctrl+Alt+V", "Win+Alt+V", "Ctrl+Alt+Shift+V"];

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

/// Windows counts the changes. This is what it said when the last one was looked at.
static SEEN: AtomicU32 = AtomicU32::new(0);
/// The same for the last change that `catch_up` told of.
static LATE: AtomicU32 = AtomicU32::new(0);

fn changed(late: bool) {
    // Several changes can arrive as one message, so what counts is what is there now.
    let ours = format_present(OURS) && UNTOUCHED.load(Ordering::SeqCst);
    if !ours {
        UNTOUCHED.store(false, Ordering::SeqCst);
        if let Some(f) = ON_CHANGE.get() {
            f(late);
        }
    }
}

/// Tells of a change right away whose message is still on its way. Or of none: the number also
/// goes up when an app writes out what it had only announced, because someone pastes it.
pub fn catch_up() {
    // SAFETY: takes nothing.
    let now = unsafe { GetClipboardSequenceNumber() };
    if SEEN.swap(now, Ordering::SeqCst) != now {
        LATE.store(now, Ordering::SeqCst);
        changed(true);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        // SAFETY: takes nothing.
        let now = unsafe { GetClipboardSequenceNumber() };
        SEEN.store(now, Ordering::SeqCst);
        changed(LATE.load(Ordering::SeqCst) == now);
        return 0;
    }
    if msg == WM_HOTKEY {
        if let Some(f) = ON_KEYS.get() {
            f();
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Calls `pressed` on the UI thread when the `which`th of `SHORTCUTS` is pressed in any app,
/// in place of the one before. Returns false if another app has it.
pub fn shortcut(which: usize, pressed: fn()) -> bool {
    let _ = ON_KEYS.set(pressed);
    let window = WINDOW.load(Ordering::SeqCst) as HWND;
    let modifiers = match which {
        1 => MOD_CONTROL | MOD_ALT,
        2 => MOD_WIN | MOD_ALT,
        3 => MOD_CONTROL | MOD_ALT | MOD_SHIFT,
        _ => 0,
    };
    // SAFETY: the window belongs to this thread, or is none, which Windows turns down.
    unsafe {
        UnregisterHotKey(window, 1);
        modifiers == 0 || RegisterHotKey(window, 1, modifiers | MOD_NOREPEAT, b'V'.into()) != 0
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The app that put on the clipboard what is there now, or the one in front if Windows doesn't
/// know. None for TailClip itself.
pub fn source() -> Option<Source> {
    // SAFETY: a window that is gone by now belongs to process 0.
    let process = |window: HWND| unsafe {
        let mut id = 0;
        GetWindowThreadProcessId(window, &mut id);
        id
    };
    let program = |id: u32| (id != 0).then(|| program_of(id)).flatten();
    // SAFETY: neither takes anything that has to be valid.
    let (window, front) = unsafe { (GetClipboardOwner(), GetForegroundWindow()) };
    let mut last = LAST_OWNER.lock().unwrap();
    // An app that quits can write out in full what it had only announced. That is still its copy,
    // also if it is gone before anyone can look.
    // SAFETY: only asks whether there is such a window.
    if window.is_null() && last.0 != 0 && unsafe { IsWindow(last.0 as HWND) } == 0 {
        last.0 = 0;
        return last.1.clone();
    }
    let source = source_of(process(window), front, process, program);
    *last = (window as isize, source.clone());
    source
}

/// The window that owned the clipboard at the last change, and its app.
static LAST_OWNER: Mutex<(isize, Option<Source>)> = Mutex::new((0, None));

/// Programs that keep the clipboard for others: Windows for apps from its store, and the browser
/// that shows the contents of Teams, Outlook and others.
const HELPERS: [&str; 3] = ["svchost.exe", "RuntimeBroker.exe", "msedgewebview2.exe"];

fn source_of(owner: u32, front: HWND, process: impl Fn(HWND) -> u32, program: impl Fn(u32) -> Option<PathBuf>) -> Option<Source> {
    let path = program(owner).filter(|p| !HELPERS.iter().any(|h| is_called(p, h))).or_else(|| {
        let path = program(process(front))?;
        if !is_called(&path, "ApplicationFrameHost.exe") {
            return Some(path);
        }
        // It only draws the frame around them.
        // SAFETY: the class name is alive, and ends with a zero.
        program(process(unsafe { FindWindowExW(front, std::ptr::null_mut(), wide("Windows.UI.Core.CoreWindow").as_ptr(), std::ptr::null()) }))
    })?;
    // SAFETY: takes nothing.
    if owner == unsafe { GetCurrentProcessId() } || std::env::current_exe().is_ok_and(|me| me == path) {
        return None;
    }
    let id = path.file_name()?.to_str()?.to_lowercase();
    let name = description(&path).unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    Some(Source { id, name })
}

fn is_called(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name))
}

fn program_of(process: u32) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let (mut path, mut len) = ([0u16; 1024], 1024);
    // SAFETY: the buffer is as long as it says, and the process is closed again.
    let ok = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        if handle.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        ok != 0
    };
    ok.then(|| std::ffi::OsString::from_wide(&path[..len as usize]).into())
}

/// What a program calls itself in its properties: "Google Chrome" for chrome.exe.
fn description(program: &Path) -> Option<String> {
    let file = wide(program.to_str()?);
    // SAFETY: the block is as long as Windows asked for. What it points to is inside the block,
    // and as long as it says: bytes for the languages, characters with the zero for a text.
    unsafe {
        let size = GetFileVersionInfoSizeW(file.as_ptr(), std::ptr::null_mut());
        let mut block = vec![0u8; size as usize];
        if size == 0 || GetFileVersionInfoW(file.as_ptr(), 0, size, block.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let find = |what: &str| {
            let (mut at, mut len) = (std::ptr::null_mut(), 0);
            (VerQueryValueW(block.as_ptr().cast(), wide(what).as_ptr(), &mut at, &mut len) != 0 && !at.is_null() && len > 0).then_some((at, len))
        };
        let (language, len) = find("\\VarFileInfo\\Translation")?;
        if len < 4 {
            return None;
        }
        let [language, page] = language.cast::<[u16; 2]>().read_unaligned();
        let (text, len) = find(&format!("\\StringFileInfo\\{language:04x}{page:04x}\\FileDescription"))?;
        // Some programs give the length in bytes.
        let room = (block.as_ptr_range().end as usize).saturating_sub(text as usize) / 2;
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(text.cast::<u16>(), (len as usize).min(room)));
        let text = text.split('\0').next().unwrap_or_default().trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}

/// The window that has the keyboard, or 0.
pub fn window_in_front() -> isize {
    // SAFETY: takes nothing.
    unsafe { GetForegroundWindow() as isize }
}

/// Presses Ctrl+V in this window, which had the keyboard before the panel took it. Does nothing
/// if it doesn't get it back: what was chosen is on the clipboard.
pub fn paste_into(window: isize) {
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(1);
        // SAFETY: a window that is gone by now is an error like any other.
        if window_in_front() != window {
            unsafe { SetForegroundWindow(window as HWND) };
        }
        // Shift may still be held from Shift+Enter, and would make it another shortcut.
        let held = || [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].iter().any(|k| unsafe { GetAsyncKeyState(i32::from(*k)) } < 0);
        while window_in_front() != window || held() {
            if Instant::now() > end {
                return tailclip_core::log("nothing pasted: the app didn't get the keyboard back");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let key = |vk, flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } } };
        let keys = [key(VK_CONTROL, 0), key(VK_V, 0), key(VK_V, KEYEVENTF_KEYUP), key(VK_CONTROL, KEYEVENTF_KEYUP)];
        // SAFETY: as many inputs as it is told, of the size it is told.
        unsafe { SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32) };
    });
}

/// Calls `on_change` whenever another app changes the clipboard: on this (the UI) thread, or on
/// the one that calls `catch_up`. It is told whether that was it.
/// Must be called on the thread that runs the event loop.
pub fn watch(on_change: fn(bool)) {
    let _ = ON_CHANGE.set(on_change);
    let class: Vec<u16> = "TailClipClipboardListener\0".encode_utf16().collect();
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), hinst, std::ptr::null());
        SEEN.store(GetClipboardSequenceNumber(), Ordering::SeqCst);
        AddClipboardFormatListener(hwnd);
        WINDOW.store(hwnd as isize, Ordering::SeqCst);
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

const PRIVATE: &str = "ExcludeClipboardContentFromMonitorProcessing";

/// Password managers mark what they copy so clipboard tools leave it alone.
fn is_private() -> bool {
    if format_present(PRIVATE) || format_present("Clipboard Viewer Ignore") {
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

/// Whether what was copied may be private, as far as that shows without opening the clipboard,
/// which its app may still be filling. An empty one is no copy: password managers clear theirs.
pub fn may_be_private() -> bool {
    clipboard_win::count_formats().unwrap_or(0) == 0 || [PRIVATE, "Clipboard Viewer Ignore", "CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"].into_iter().any(format_present)
}

/// What was copied. Waits for the app it came from, so not for the UI thread.
pub fn read() -> Option<Copied> {
    // Open from the check to the last read, so what is read is what was checked: `get` leaves
    // it open, where clipboard-win's `get_clipboard` would close it.
    // If its app never lets go of it, there is something all the same.
    let Ok(open) = Clipboard::new_attempts(READ_TRIES) else { return Some(Copied::Other) };
    if is_private() {
        return Some(Copied::Other);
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
    if text.as_deref().is_some_and(|t| text_wins(t, html)) {
        return text.map(with_html);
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
        return text.map(with_html).or(Some(Copied::Other));
    }
    // Of no kind that TailClip knows. One that is empty, or has an empty text, is no copy.
    if text.is_none() && !clipboard_win::is_format_avail(formats::CF_UNICODETEXT) && clipboard_win::count_formats().unwrap_or(0) > 0 {
        return Some(Copied::Other);
    }
    text.map(with_html)
}

/// A text, and its HTML if the app has it. While the clipboard is still open.
fn with_html(text: String) -> Copied {
    let html = if may_be_rich(&text) { html() } else { None };
    Copied::Text(text, html)
}

fn html() -> Option<String> {
    let f = register_format("HTML Format").filter(|f| clipboard_win::is_format_avail(f.get()))?;
    from_html_format(&get::<Vec<u8>, _>(formats::RawData(f.get())).ok()?)
}

/// Opens the clipboard, has it filled, and marks what is there as ours. Returns false if another
/// app has it open all the time.
fn write(fill: impl FnOnce()) -> bool {
    let Ok(_open) = Clipboard::new_attempts(TRIES) else { return false };
    fill();
    mark_own_write();
    true
}

/// A `secret` text is kept out of the clipboard history, and off the user's other PCs.
pub fn write_text(text: &str, html: Option<&str>, secret: bool) -> bool {
    write(|| {
        // Empties the clipboard first.
        let _ = formats::Unicode.write_clipboard(&text);
        if let (Some(html), Some(f)) = (html, register_format("HTML Format")) {
            let _ = raw::set_without_clear(f.get(), &to_html_format(html));
        }
        if let Some(f) = register_format(PRIVATE).filter(|_| secret) {
            let _ = raw::set_without_clear(f.get(), b"1");
        }
    })
}

/// An image ready for the clipboard. Converting a large one takes a moment.
pub struct Picture {
    png: Vec<u8>,
    bmp: Vec<u8>,
    /// The file, if it was copied as one: Explorer only pastes files.
    file: Option<String>,
}

pub fn picture(png_path: &Path) -> Option<Picture> {
    let png = std::fs::read(png_path).ok()?;
    let bmp = super::flat_bmp(&png)?;
    let file = super::was_a_file(png_path).then(|| png_path.to_string_lossy().into_owned());
    Some(Picture { png, bmp, file })
}

/// Puts an image on the clipboard as a bitmap (what most apps paste) plus PNG (keeps transparency).
pub fn write_picture(p: &Picture) -> bool {
    write(|| {
        let _ = raw::empty();
        let _ = formats::Bitmap.write_clipboard(&p.bmp);
        if let Some(f) = register_format("PNG") {
            let _ = raw::set_without_clear(f.get(), &p.png);
        }
        if let Some(file) = &p.file {
            let _ = raw::set_file_list(std::slice::from_ref(file));
        }
    })
}



/// Puts files and folders on the clipboard so Explorer pastes the files themselves.
pub fn write_files(paths: &[PathBuf]) -> bool {
    let files: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    write(|| {
        let _ = raw::empty();
        let _ = raw::set_file_list(&files);
    })
}
