//! Wayland, through data-control (`ext` or the older `wlr` one): a listener tells when the
//! clipboard changes, with no polling and no wl-paste processes. wl-clipboard-rs reads and
//! serves contents; it knows both protocols too.
use super::{as_files, is_secret, pick, Content, Copied, PATIENCE, SECRET_HINT};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::io::Read;
use std::os::fd::AsFd;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use wayland_client::backend::ObjectId;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1};
use wayland_protocols_wlr::data_control::v1::client::{zwlr_data_control_device_v1, zwlr_data_control_manager_v1, zwlr_data_control_offer_v1};
use wl_clipboard_rs::copy::{self, MimeSource, MimeType, Source};
use wl_clipboard_rs::paste::Seat;
use wl_clipboard_rs::watch::{ClipboardEvent, ClipboardType, Watcher};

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

/// The listener.
pub struct Watch {
    queue: EventQueue<Seen>,
    seen: Seen,
}

#[derive(Default)]
struct Seen {
    /// Another app put something on the clipboard.
    changed: bool,
    /// The last offer that came from TailClip itself.
    ours: Option<ObjectId>,
    finished: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Seen {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_seat::WlSeat, ()> for Seen {
    fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

/// The two protocols say the same things under different names.
macro_rules! listen {
    ($manager:ty, $offer_mod:ident::$offer:ident, $device_mod:ident::$device:ident) => {
        impl Dispatch<$manager, ()> for Seen {
            fn event(_: &mut Self, _: &$manager, _: <$manager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
        impl Dispatch<$offer_mod::$offer, ()> for Seen {
            fn event(seen: &mut Self, offer: &$offer_mod::$offer, ev: $offer_mod::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
                if matches!(ev, $offer_mod::Event::Offer { mime_type } if is_ours(&mime_type)) {
                    seen.ours = Some(offer.id());
                }
            }
        }
        impl Dispatch<$device_mod::$device, ()> for Seen {
            fn event(seen: &mut Self, _: &$device_mod::$device, ev: $device_mod::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
                match ev {
                    $device_mod::Event::Selection { id: Some(offer) } => {
                        // Not `=`: something of ours right after another app's copy doesn't undo it.
                        seen.changed |= seen.ours != Some(offer.id());
                        offer.destroy();
                    }
                    $device_mod::Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
                    $device_mod::Event::Finished => seen.finished = true,
                    _ => {}
                }
            }
            event_created_child!(Seen, $device_mod::$device, [
                $device_mod::EVT_DATA_OFFER_OPCODE => ($offer_mod::$offer, ()),
            ]);
        }
    };
}
listen!(ext_data_control_manager_v1::ExtDataControlManagerV1, ext_data_control_offer_v1::ExtDataControlOfferV1, ext_data_control_device_v1::ExtDataControlDeviceV1);
listen!(zwlr_data_control_manager_v1::ZwlrDataControlManagerV1, zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, zwlr_data_control_device_v1::ZwlrDataControlDeviceV1);

impl Watch {
    pub fn start() -> Result<Watch, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland: {e}"))?;
        let (globals, mut queue) = registry_queue_init::<Seen>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).map_err(|e| e.to_string())?;
        if let Ok(manager) = globals.bind::<ext_data_control_manager_v1::ExtDataControlManagerV1, _, _>(&qh, 1..=1, ()) {
            manager.get_data_device(&seat, &qh, ());
        } else if let Ok(manager) = globals.bind::<zwlr_data_control_manager_v1::ZwlrDataControlManagerV1, _, _>(&qh, 1..=2, ()) {
            manager.get_data_device(&seat, &qh, ());
        } else {
            return Err("the compositor doesn't offer data-control".into());
        }
        // The compositor now reports what is on the clipboard already; that isn't news. Not
        // every one does when it's empty, so the first report can't just be skipped.
        let mut seen = Seen::default();
        queue.roundtrip(&mut seen).map_err(|e| e.to_string())?;
        seen.changed = false;
        Ok(Watch { queue, seen })
    }

    /// Calls `on_change` whenever another app changes the clipboard.
    pub fn run(mut self, on_change: impl Fn()) -> Result<(), String> {
        while !self.seen.finished {
            self.queue.blocking_dispatch(&mut self.seen).map_err(|e| e.to_string())?;
            if std::mem::take(&mut self.seen.changed) {
                on_change();
            }
        }
        Ok(())
    }
}

/// Tells what is there now, and doesn't wait if that is nothing.
fn now() -> Option<Watcher> {
    let clipboard = Watcher::new(ClipboardType::Regular, Seat::Unspecified).ok()?;
    clipboard.cancel_handle().cancel();
    Some(clipboard)
}

/// Whether it may be a password, or a picture that TailClip put there, see `write`. Only looks at
/// the kinds that are offered.
pub fn may_be_private() -> bool {
    let Some(mut clipboard) = now() else { return true };
    !matches!(clipboard.next_event(), Ok(Some(ClipboardEvent::Changed { mime_types, .. })) if may_be_sent(&mime_types))
}

fn may_be_sent(kinds: &[String]) -> bool {
    kinds != ["image/png"] && !kinds.iter().any(|t| t == SECRET_HINT)
}

/// What is on the clipboard, all from one offer: what is copied while this reads must not
/// slip in without its own types, and so its password mark, having been looked at.
pub fn read() -> Option<Copied> {
    let mut clipboard = now()?;
    let ClipboardEvent::Changed { mime_types, mut offer, .. } = clipboard.next_event().ok()?? else { return None };
    let mut get = |mime: &str| read_all(offer.receive(mime).ok()?, PATIENCE);
    if is_secret(&mime_types, &mut get) {
        return Some(Copied::Other);
    }
    pick(&mime_types, get).map(|(copied, _)| copied)
}

/// Reads what another app sends, giving up once nothing has come for as long as `patience`.
fn read_all(mut pipe: impl Read + AsFd, patience: Duration) -> Option<Vec<u8>> {
    let patience = Timespec::try_from(patience).ok()?;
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

/// Puts `content` on the clipboard.
pub fn write(content: Content) {
    let one = |mime: &str, bytes: Vec<u8>| MimeSource { source: Source::Bytes(bytes.into()), mime_type: MimeType::Specific(mime.into()) };
    let files = |uris: &[String]| as_files(uris).map(|(mime, bytes)| one(mime, bytes)).into_iter().chain([mark()]);
    let sources = match content {
        Content::Secret(text) => vec![MimeSource { source: Source::Bytes(text.into_bytes().into()), mime_type: MimeType::Text }, one(SECRET_HINT, b"secret".into()), mark()],
        Content::Text(text, html) => {
            let text = MimeSource { source: Source::Bytes(text.into_bytes().into()), mime_type: MimeType::Text };
            [text, mark()].into_iter().chain(html.map(|h| one("text/html", h.into()))).collect()
        }
        // Not marked: the types are offered in no particular order, and tools that take the
        // first one when none is text (a plain `wl-paste` does) would get the empty mark instead
        // of the picture every other time. A picture of ours is recognised by its hash.
        Content::Png(png, None) => vec![one("image/png", png)],
        Content::Png(png, Some(uri)) => files(&[uri]).chain([one("image/png", png)]).collect(),
        Content::Files(uris) => files(&uris).collect(),
    };
    // Served from a background thread until another app takes the clipboard.
    if let Err(e) = copy::Options::new().copy_multi(sources) {
        tailclip_core::log(format!("couldn't set the clipboard: {e}"));
    }
}

/// Marks what is about to be written as TailClip's own, so `Watch` doesn't report it.
fn mark() -> MimeSource {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|t| t.as_nanos()).unwrap_or_default();
    let mark = format!("{OURS}{now:x}");
    // Before the compositor can tell `Watch` about the new offer.
    if let Ok(mut last) = MARK.lock() {
        last.clone_from(&mark);
    }
    MimeSource { source: Source::Bytes([].into()), mime_type: MimeType::Specific(mark) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_password_or_a_picture_of_ours_is_no_reason_to_get_ready() {
        let may = |kinds: &[&str]| may_be_sent(&kinds.iter().map(|k| k.to_string()).collect::<Vec<_>>());
        assert!(may(&["text/plain", "UTF8_STRING"]) && may(&["image/png", "image/bmp"]));
        assert!(!may(&["image/png"]) && !may(&["text/plain", SECRET_HINT]));
    }

    #[test]
    fn an_app_that_hangs_is_given_up_on() {
        let short = Duration::from_millis(50);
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
}
