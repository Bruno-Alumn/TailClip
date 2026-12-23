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
