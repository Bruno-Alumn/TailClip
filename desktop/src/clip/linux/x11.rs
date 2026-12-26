//! X11, for plain X11 desktops and for GNOME on Wayland (through XWayland). XFIXES tells
//! when another app takes the clipboard. X11 has no place where the contents are kept: the
//! app that copied hands them to every app that asks, so TailClip answers for what it put
//! there for as long as it runs. What is too big for one request goes in pieces ("INCR"),
//! one after another as the other side takes them.
use super::{as_files, is_secret, pick, plain_text, Content, Copied, PATIENCE, SECRET_HINT};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::errors::{ConnectionError, ReplyError};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask, GetPropertyReply, PropMode, Property, SelectionNotifyEvent,
    SelectionRequestEvent, Window, WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::NONE;

/// A transfer that hasn't moved for this long was given up by the other side.
const ABANDONED: Duration = Duration::from_secs(60);

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        TIMESTAMP,
        MULTIPLE,
        INCR,
        UTF8_STRING,
        TEXT,
        TEXT_PLAIN: b"text/plain",
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        HTML: b"text/html",
        PNG: b"image/png",
        URI_LIST: b"text/uri-list",
        GNOME_FILES: b"x-special/gnome-copied-files",
        SECRET: b"x-kde-passwordManagerHint",
        // Properties on TailClip's own windows.
        TAILCLIP_NOW,
        TAILCLIP_HEARD,
        TAILCLIP_DATA,
    }
}

/// One kind of what TailClip put on the clipboard.
#[derive(Clone)]
struct Format {
    target: Atom,
    /// The type the data is given out as.
    kind: Atom,
    data: Arc<[u8]>,
}

/// What TailClip has on the clipboard, and since when, in the X server's time.
struct Ours {
    since: u32,
    formats: Vec<Format>,
}

/// Something big on its way to another app.
struct Transfer {
    to: Window,
    property: Atom,
    format: Format,
    sent: usize,
    moved: Instant,
}

pub struct Clipboard {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
    /// Written, but not on the clipboard yet.
    next: Mutex<Option<Vec<Format>>>,
    /// Who waits for `run` to have heard of everything until now, see `catch_up`.
    behind: Mutex<VecDeque<Sender<()>>>,
    /// The most sent in one piece.
    piece: usize,
    /// The SHA-256 of the last password. GNOME keeps the text of a copy when the app it came
    /// from quits or clears it, and puts it back without its password mark.
    secret: Mutex<Option<String>>,
    /// The SHA-256 of the text the last file or picture came with: its path or web address.
    /// GNOME keeps only that when the app quits, and it isn't what was copied.
    beside: Mutex<Option<String>>,
    /// Those who asked an app and gave up on it, the last one first. The app may answer yet. Were
    /// they gone, the X server would give their window's number to the next one, who would take
    /// the answer for its own, and many apps quit, and what they copied with them, if the one who
    /// asked is gone.
    unanswered: Mutex<Vec<Reader>>,
}

/// So many are kept.
const UNANSWERED: usize = 16;

/// A connection with a window nobody sees, which hears of changes to the clipboard.
fn connect() -> Result<(RustConnection, Window, Atoms), Box<dyn std::error::Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let atoms = Atoms::new(&conn)?.reply()?;
    let window = conn.generate_id()?;
    let hears = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    conn.create_window(0, window, conn.setup().roots[screen].root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &hears)?;
    conn.xfixes_query_version(5, 0)?.reply()?;
    // Also if the app that copied is gone: nobody has to wait for its answer then.
    let changes = xfixes::SelectionEventMask::SET_SELECTION_OWNER | xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY | xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE;
    conn.xfixes_select_selection_input(window, atoms.CLIPBOARD, changes)?.check()?;
    Ok((conn, window, atoms))
}

impl Clipboard {
    pub fn open() -> Result<Clipboard, String> {
        let (conn, window, atoms) = connect().map_err(|e| format!("no X11: {e}"))?;
        // What the X server takes, less the request around it. Pieces under 500 KB would be
        // usual, but GNOME (seen in 51) stops halfway when it has to wait for the next one.
        // More than 4 MB and xsel cuts off the rest.
        let piece = (conn.maximum_request_bytes() - 1024).min(4_000_000);
        Ok(Clipboard { conn, window, atoms, next: Mutex::new(None), behind: Mutex::default(), piece, secret: Mutex::new(None), beside: Mutex::new(None), unanswered: Mutex::default() })
    }

    // ------------------------------------------------------------------ writing

    /// Puts `content` on the clipboard, as soon as `run` gets to it.
    pub fn write(&self, content: Content) {
        self.offer(self.formats(content));
    }

    fn formats(&self, content: Content) -> Vec<Format> {
        let a = &self.atoms;
        let same = |target: Atom, data: Vec<u8>| Format { target, kind: target, data: data.into() };
        match content {
            Content::Text(text, html) => {
                // STRING is Latin-1, for the oldest programs.
                let latin: Vec<u8> = text.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect();
                let string = AtomEnum::STRING.into();
                let data: Arc<[u8]> = text.into_bytes().into();
                let utf8 = |target: Atom, kind: Atom| Format { target, kind, data: Arc::clone(&data) };
                let mut all = vec![
                    utf8(a.UTF8_STRING, a.UTF8_STRING),
                    utf8(a.TEXT_PLAIN_UTF8, a.TEXT_PLAIN_UTF8),
                    utf8(a.TEXT_PLAIN, a.TEXT_PLAIN),
                    utf8(a.TEXT, a.UTF8_STRING),
                    same(string, latin),
                ];
                all.extend(html.map(|h| same(a.HTML, h.into())));
                all
            }
            Content::Secret(text) => {
                let mut all = self.formats(Content::Text(text, None));
                all.push(same(a.SECRET, b"secret".into()));
                all
            }
            Content::Png(png, uri) => [same(a.PNG, png)].into_iter().chain(uri.into_iter().flat_map(|uri| self.formats(Content::Files(vec![uri])))).collect(),
            Content::Files(uris) => {
                let [(_, list), (_, gnome)] = as_files(&uris);
                vec![same(a.URI_LIST, list), same(a.GNOME_FILES, gnome)]
            }
        }
    }

    fn offer(&self, formats: Vec<Format>) {
        *self.beside.lock().unwrap() = None;
        *self.next.lock().unwrap() = Some(formats);
        // Taking the clipboard needs the X server's time, which comes with the news of this
        // change (to nothing). With it, a copy made in another app since then stays.
        let sent = self.conn.change_property8(PropMode::APPEND, self.window, self.atoms.TAILCLIP_NOW, AtomEnum::STRING, &[]).and_then(|_| self.conn.flush());
        if let Err(e) = sent {
            tailclip_core::log(format!("couldn't set the clipboard: {e}"));
        }
    }

    /// Waits until `run` has told of every change so far, which it can be behind with. The X server
    /// sends the news in order, so this change (to nothing) comes after them. Not for long, as the
    /// X server may be gone.
    pub fn catch_up(&self) {
        let (tell, told) = channel();
        {
            let mut behind = self.behind.lock().unwrap();
            behind.push_back(tell);
            let _ = self.conn.change_property8(PropMode::APPEND, self.window, self.atoms.TAILCLIP_HEARD, AtomEnum::STRING, &[]).and_then(|_| self.conn.flush());
        }
        let _ = told.recv_timeout(Duration::from_secs(1));
    }

    /// Follows the clipboard, calls `on_change` whenever another app changes it, and
    /// answers the apps that paste what TailClip put there.
    pub fn run(&self, on_change: impl Fn()) -> Result<(), String> {
        self.serve(on_change).map_err(|e| format!("X11: {e}"))
    }

    fn serve(&self, on_change: impl Fn()) -> Result<(), ReplyError> {
        let mut ours: Option<Ours> = None;
        // Who had the clipboard as far as was heard.
        let mut heard = self.owner()?;
        let mut transfers: Vec<Transfer> = vec![];
        loop {
            self.conn.flush()?;
            match self.conn.wait_for_event()? {
                Event::XfixesSelectionNotify(e) => {
                    heard = e.owner;
                    if e.owner != NONE && e.owner != self.window {
                        // What was about to be written is older than this.
                        self.next.lock().unwrap().take();
                        on_change();
                    }
                }
                Event::PropertyNotify(e) if e.window == self.window && e.atom == self.atoms.TAILCLIP_HEARD => {
                    if let Some(waits) = self.behind.lock().unwrap().pop_front() {
                        let _ = waits.send(());
                    }
                }
                Event::PropertyNotify(e) if e.window == self.window => {
                    if e.atom == self.atoms.TAILCLIP_NOW && e.state == Property::NEW_VALUE {
                        // Nor if the news of another copy is still on its way.
                        let owner = self.owner()?;
                        let unheard = owner != NONE && owner != self.window && owner != heard;
                        if let Some(formats) = self.next.lock().unwrap().take().filter(|_| !unheard) {
                            self.conn.set_selection_owner(self.window, self.atoms.CLIPBOARD, e.time)?;
                            ours = self.is_mine()?.then_some(Ours { since: e.time, formats });
                        }
                    }
                }
                // The other side has taken a piece: here is the next one.
                Event::PropertyNotify(e) if e.state == Property::DELETE => {
                    if let Some(i) = transfers.iter().position(|t| (t.to, t.property) == (e.window, e.atom)) {
                        if !self.send_piece(&mut transfers[i])? {
                            transfers.swap_remove(i);
                            if !transfers.iter().any(|t| t.to == e.window) {
                                self.listen_to(e.window, EventMask::NO_EVENT)?;
                            }
                        }
                    }
                }
                Event::DestroyNotify(e) => transfers.retain(|t| t.to != e.window),
                Event::SelectionRequest(e) => {
                    transfers.retain(|t| t.moved.elapsed() < ABANDONED);
                    self.answer(&e, ours.as_ref(), &mut transfers)?;
                }
                // Asked and not assumed: it may be old news, from before the last write.
                Event::SelectionClear(_) if !self.is_mine()? => ours = None,
                // Errors among them: an app that asked and is gone.
                _ => {}
            }
        }
    }

    fn is_mine(&self) -> Result<bool, ReplyError> {
        Ok(self.owner()? == self.window)
    }

    fn owner(&self) -> Result<Window, ReplyError> {
        Ok(self.conn.get_selection_owner(self.atoms.CLIPBOARD)?.reply()?.owner)
    }

    fn listen_to(&self, window: Window, events: EventMask) -> Result<(), ConnectionError> {
        self.conn.change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(events)).map(drop)
    }

    fn answer(&self, e: &SelectionRequestEvent, ours: Option<&Ours>, transfers: &mut Vec<Transfer>) -> Result<(), ReplyError> {
        // Old programs leave the property out and mean the target.
        let property = if e.property == NONE { e.target } else { e.property };
        let given = match ours {
            None => false,
            Some(ours) if e.target == self.atoms.MULTIPLE => self.give_several(e.requestor, property, ours, transfers)?,
            Some(ours) => self.give(e.requestor, e.target, property, ours, transfers)?,
        };
        let reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: if given { property } else { NONE },
        };
        self.conn.send_event(false, e.requestor, EventMask::NO_EVENT, reply)?;
        Ok(())
    }

    /// Writes one kind of `ours` into another app's `property`. False if there is no such kind.
    fn give(&self, to: Window, target: Atom, property: Atom, ours: &Ours, transfers: &mut Vec<Transfer>) -> Result<bool, ConnectionError> {
        let a = &self.atoms;
        if target == a.TARGETS {
            let all: Vec<Atom> = [a.TARGETS, a.TIMESTAMP, a.MULTIPLE].into_iter().chain(ours.formats.iter().map(|f| f.target)).collect();
            self.conn.change_property32(PropMode::REPLACE, to, property, AtomEnum::ATOM, &all)?;
            return Ok(true);
        }
        if target == a.TIMESTAMP {
            self.conn.change_property32(PropMode::REPLACE, to, property, AtomEnum::INTEGER, &[ours.since])?;
            return Ok(true);
        }
        let Some(format) = ours.formats.iter().find(|f| f.target == target) else { return Ok(false) };
        // One that is started over, by an app that gave up on it.
        transfers.retain(|t| (t.to, t.property) != (to, property));
        if format.data.len() <= self.piece {
            self.conn.change_property8(PropMode::REPLACE, to, property, format.kind, &format.data)?;
        } else {
            // Before the announcement: the first piece goes out when the app has taken that.
            self.listen_to(to, EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY)?;
            self.conn.change_property32(PropMode::REPLACE, to, property, a.INCR, &[format.data.len() as u32])?;
            transfers.push(Transfer { to, property, format: format.clone(), sent: 0, moved: Instant::now() });
        }
        Ok(true)
    }

    /// Several kinds in one request: `property` lists pairs of a target and where it goes.
    fn give_several(&self, to: Window, property: Atom, ours: &Ours, transfers: &mut Vec<Transfer>) -> Result<bool, ReplyError> {
        let pairs = match self.conn.get_property(false, to, property, AtomEnum::ANY, 0, 1024)?.reply() {
            Ok(list) => list.value32().map(|v| v.collect::<Vec<_>>()).unwrap_or_default(),
            // The app is gone.
            Err(ReplyError::X11Error(_)) => return Ok(false),
            Err(e) => return Err(e),
        };
        let mut answer = vec![];
        for pair in pairs.as_chunks::<2>().0 {
            let given = pair[1] != NONE && self.give(to, pair[0], pair[1], ours, transfers)?;
            answer.extend([pair[0], if given { pair[1] } else { NONE }]);
        }
        let kind = self.conn.intern_atom(false, b"ATOM_PAIR")?.reply()?.atom;
        self.conn.change_property32(PropMode::REPLACE, to, property, kind, &answer)?;
        Ok(true)
    }

    /// Sends the next piece. False once everything has been sent: an empty piece says so.
    fn send_piece(&self, t: &mut Transfer) -> Result<bool, ConnectionError> {
        let piece = &t.format.data[t.sent..t.format.data.len().min(t.sent + self.piece)];
        self.conn.change_property8(PropMode::REPLACE, t.to, t.property, t.format.kind, piece)?;
        t.sent += piece.len();
        t.moved = Instant::now();
        Ok(!piece.is_empty())
    }

    // ------------------------------------------------------------------ reading

    /// Reads what another app has on the clipboard. None if TailClip has taken it back meanwhile.
    fn reading<T>(&self, read: impl FnOnce(&Reader) -> Option<T>) -> Option<T> {
        // Its own connection, so what comes in for `run` isn't mixed up with this.
        let (conn, window, atoms) = connect().ok()?;
        let from = Reader { conn, window, atoms, over: Cell::new(false), waits: Cell::new(false), in_pieces: Cell::new(false) };
        let found = if from.owner()? == self.window { None } else { read(&from) };
        let mut unanswered = self.unanswered.lock().unwrap();
        unanswered.retain(Reader::still_waits);
        if from.waits.get() {
            unanswered.truncate(UNANSWERED - 1);
            unanswered.insert(0, from);
        }
        found
    }

    /// Whether it may be a password: marked as one, or perhaps brought back by GNOME, without its
    /// mark. Only asks for the kinds, not for what it is.
    pub fn may_be_private(&self) -> bool {
        self.reading(Reader::types).is_none_or(|types| types.iter().any(|t| t == SECRET_HINT) || brought_back(&types))
    }

    /// What another app has on the clipboard. Waits for that app. Also to be called for a
    /// copy that isn't sent: what GNOME brings back of it later is recognised by the hashes
    /// kept here, and nothing else is kept.
    pub fn read(&self) -> Option<Copied> {
        self.reading(|from| self.read_from(from))
    }

    fn read_from(&self, from: &Reader) -> Option<Copied> {
        let types = from.types()?;
        let mut get = |kind: &str| from.get(from.atom(kind)?);
        let hash = |text: &str| tailclip_core::sha256_hex(text.as_bytes());
        let mut secret = self.secret.lock().unwrap();
        if is_secret(&types, &mut get) {
            *secret = plain_text(&types, &mut get).as_deref().map(hash);
            *self.beside.lock().unwrap() = None;
            return Some(Copied::Other);
        }
        let found = pick(&types, get);
        if let Some((Copied::Text(text, _), _)) = &found {
            let sha = Some(hash(text));
            if *secret == sha || (brought_back(&types) && *self.beside.lock().unwrap() == sha) {
                return None;
            }
        }
        let (copied, text) = found.unzip();
        *self.beside.lock().unwrap() = text.flatten().as_deref().map(hash);
        copied
    }
}

/// Whether this can be what GNOME kept of an earlier copy: one kind, `text/plain` with or
/// without its charset, next to X11's own names for it. Someone who copies a path or an
/// address does that in an app that offers more kinds, or X11's names only.
fn brought_back(types: &[String]) -> bool {
    let mut kinds = types.iter().filter(|t| t.contains('/'));
    kinds.next().is_some_and(|t| t.starts_with("text/plain")) && kinds.next().is_none()
}

/// Asks the app that copied for one kind after another.
struct Reader {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
    /// Nothing more can be read: the app hangs, or another one has taken the clipboard.
    over: Cell<bool>,
    /// An app was asked, and hasn't answered, or not sent all of it.
    waits: Cell<bool>,
    /// It sends its answer in pieces.
    in_pieces: Cell<bool>,
}

impl Reader {
    fn owner(&self) -> Option<Window> {
        Some(self.conn.get_selection_owner(self.atoms.CLIPBOARD).ok()?.reply().ok()?.owner)
    }

    /// False once the whole answer has come, or the X server is gone. Asks for the next piece.
    fn still_waits(&self) -> bool {
        let data = self.atoms.TAILCLIP_DATA;
        loop {
            match self.conn.poll_for_event() {
                Ok(Some(Event::SelectionNotify(e))) if e.property == NONE => return false,
                Ok(Some(Event::PropertyNotify(e))) if e.atom == data && e.state == Property::NEW_VALUE => {
                    let Some(piece) = self.take(data) else { return false };
                    if piece.type_ == self.atoms.INCR {
                        self.in_pieces.set(true);
                    } else if piece.type_ != NONE && (!self.in_pieces.get() || piece.value.is_empty()) {
                        return false;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
    }

    fn atom(&self, name: &str) -> Option<Atom> {
        Some(self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
    }

    /// The kinds the app offers.
    fn types(&self) -> Option<Vec<String>> {
        let Some(list) = self.get(self.atoms.TARGETS) else {
            // An old program that can't say. The common kinds are worth a try.
            return (!self.over.get()).then(|| vec!["UTF8_STRING".into(), "STRING".into()]);
        };
        let names: Vec<_> = list.as_chunks::<4>().0.iter().filter_map(|a| self.conn.get_atom_name(u32::from_ne_bytes(*a)).ok()).collect();
        Some(names.into_iter().filter_map(|n| String::from_utf8(n.reply().ok()?.name).ok()).collect())
    }

    fn get(&self, target: Atom) -> Option<Vec<u8>> {
        if self.over.get() {
            return None;
        }
        let data = self.atoms.TAILCLIP_DATA;
        self.waits.set(true);
        self.in_pieces.set(false);
        self.conn.convert_selection(self.window, self.atoms.CLIPBOARD, target, data, x11rb::CURRENT_TIME).ok()?;
        loop {
            match self.next_event()? {
                Event::SelectionNotify(e) if e.target == target => {
                    if e.property == NONE {
                        self.waits.set(false);
                        return None;
                    }
                    break;
                }
                _ => {}
            }
        }
        let first = self.take(data)?;
        self.in_pieces.set(first.type_ == self.atoms.INCR);
        self.waits.set(self.in_pieces.get());
        if !self.in_pieces.get() {
            return Some(first.value);
        }
        let mut all = Vec::new();
        loop {
            match self.next_event()? {
                Event::PropertyNotify(e) if e.atom == data && e.state == Property::NEW_VALUE => {
                    let piece = self.take(data)?;
                    if piece.type_ != NONE && piece.value.is_empty() {
                        self.waits.set(false);
                        return Some(all);
                    }
                    all.extend(piece.value);
                }
                _ => {}
            }
        }
    }

    /// Reads and deletes a property, which asks for the next piece if there is one.
    fn take(&self, property: Atom) -> Option<GetPropertyReply> {
        self.conn.get_property(true, self.window, property, AtomEnum::ANY, 0, u32::MAX / 4).ok()?.reply().ok()
    }

    /// The next event, or None once nothing has come for too long. Also None when another
    /// app has taken the clipboard, or its app is gone: what comes after that is from that app, and its types,
    /// and so its password mark, haven't been looked at. `run` hears of the new copy too.
    fn next_event(&self) -> Option<Event> {
        let event = (!self.over.get()).then(|| self.wait()).flatten();
        self.over.set(event.is_none());
        event
    }

    fn wait(&self) -> Option<Event> {
        let patience = Timespec::try_from(PATIENCE).ok()?;
        self.conn.flush().ok()?;
        loop {
            match self.conn.poll_for_event().ok()? {
                Some(Event::XfixesSelectionNotify(_)) => return None,
                Some(e) => return Some(e),
                None => {}
            }
            match poll(&mut [PollFd::new(self.conn.stream(), PollFlags::IN)], Some(&patience)) {
                Ok(0) => return None,
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(_) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! These need an X server and are passed over without one: `xvfb-run cargo test`.
    use super::*;
    use std::sync::mpsc::Receiver;
    use std::sync::MutexGuard;

    const PIECE: usize = 100_000;

    /// There is one clipboard, so one test at a time.
    static ONE: Mutex<()> = Mutex::new(());

    struct App {
        clipboard: Arc<Clipboard>,
        /// Another app has changed the clipboard.
        changes: Receiver<()>,
    }

    impl App {
        fn start() -> App {
            let clipboard = Arc::new(Clipboard { piece: PIECE, ..Clipboard::open().unwrap() });
            let (changed, changes) = channel();
            let runs = Arc::clone(&clipboard);
            std::thread::spawn(move || runs.run(|| changed.send(()).unwrap_or_default()));
            App { clipboard, changes }
        }

        fn hears_of_a_copy(&self) -> bool {
            self.changes.recv_timeout(Duration::from_secs(2)).is_ok()
        }

        fn text(&self) -> Option<String> {
            match self.clipboard.read() {
                Some(Copied::Text(t, _)) => Some(t),
                _ => None,
            }
        }

        /// Copies something with types of its own, like another program does.
        fn copy(&self, offered: &[(&str, &[u8])]) {
            let format = |(name, data): &(&str, &[u8])| {
                let target = self.clipboard.conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
                Format { target, kind: target, data: (*data).into() }
            };
            self.clipboard.offer(offered.iter().map(format).collect());
        }
    }

    fn two_apps() -> Option<(MutexGuard<'static, ()>, App, App)> {
        if std::env::var_os("DISPLAY").is_none() {
            eprintln!("no X server, not tested");
            return None;
        }
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        Some((one, App::start(), App::start()))
    }

    #[test]
    fn a_copy_is_heard_of_and_read_by_others_only() {
        let Some((_one, a, b)) = two_apps() else { return };
        for text in ["hello", "Müller 請求書 🎉", "again"] {
            a.clipboard.write(Content::Text(text.into(), None));
            assert!(b.hears_of_a_copy());
            assert_eq!(b.text().as_deref(), Some(text));
        }
        assert!(a.changes.try_recv().is_err(), "its own writes are no news");
        assert!(a.clipboard.read().is_none());
        // The other way, and the first app gives up what it had.
        b.clipboard.write(Content::Text("from b".into(), None));
        assert!(a.hears_of_a_copy());
        assert_eq!(a.text().as_deref(), Some("from b"));
    }

    #[test]
    fn a_change_that_is_still_unheard_is_caught_up_on() {
        let Some((_one, a, b)) = two_apps() else { return };
        // An app that gets to its events late, as on a busy computer.
        let late = Arc::new(Clipboard::open().unwrap());
        let (changed, changes) = channel();
        a.clipboard.write(Content::Text("copied".into(), None));
        assert!(b.hears_of_a_copy());
        let runs = Arc::clone(&late);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            runs.run(|| changed.send(()).unwrap_or_default())
        });
        late.catch_up();
        assert!(changes.try_recv().is_ok(), "it was copied before");
        late.catch_up();
        assert!(changes.try_recv().is_err(), "nothing was copied since");
    }

    /// Something else is copied after TailClip has caught up, right before it writes.
    #[test]
    fn a_copy_made_at_the_last_moment_stays() {
        let Some((_one, a, b)) = two_apps() else { return };
        let late = Arc::new(Clipboard::open().unwrap());
        a.clipboard.write(Content::Text("copied".into(), None));
        assert!(b.hears_of_a_copy());
        late.write(Content::Text("arrived before".into(), None));
        let (changed, changes) = channel();
        let runs = Arc::clone(&late);
        std::thread::spawn(move || runs.run(|| changed.send(()).unwrap_or_default()));
        late.catch_up();
        assert!(changes.try_recv().is_ok());
        assert_eq!(b.text().as_deref(), Some("copied"));
        // The next one is written as ever.
        late.write(Content::Text("arrived after".into(), None));
        assert!(b.hears_of_a_copy());
        assert_eq!(b.text().as_deref(), Some("arrived after"));
    }

    #[test]
    fn an_app_that_answers_late_finds_who_asked() {
        let Some((_one, a, b)) = two_apps() else { return };
        let hangs = Clipboard::open().unwrap();
        hangs.conn.set_selection_owner(hangs.window, hangs.atoms.CLIPBOARD, x11rb::CURRENT_TIME).unwrap();
        hangs.conn.flush().unwrap();
        assert!(b.hears_of_a_copy());
        let asked = std::thread::scope(|s| {
            let read = s.spawn(|| b.clipboard.read().is_some());
            let asked = loop {
                if let Event::SelectionRequest(e) = hangs.conn.wait_for_event().unwrap() {
                    break e;
                }
            };
            a.clipboard.write(Content::Text("copied next".into(), None));
            assert!(!read.join().unwrap());
            asked
        });
        let is_there = || hangs.conn.get_window_attributes(asked.requestor).unwrap().reply().is_ok();
        assert!(is_there());
        assert!(b.hears_of_a_copy());
        assert_eq!(b.text().as_deref(), Some("copied next"));
        assert!(is_there());
        hangs.answer(&asked, None, &mut vec![]).unwrap();
        // Which is over with the next copy after that.
        hangs.owner().unwrap();
        assert_eq!(b.text().as_deref(), Some("copied next"));
        assert!((0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            !is_there()
        }));
    }

    #[test]
    fn an_app_that_stops_halfway_finds_who_asked() {
        let Some((_one, a, b)) = two_apps() else { return };
        let hangs = Clipboard::open().unwrap();
        hangs.conn.set_selection_owner(hangs.window, hangs.atoms.CLIPBOARD, x11rb::CURRENT_TIME).unwrap();
        hangs.conn.flush().unwrap();
        assert!(b.hears_of_a_copy());
        let is_asked = || loop {
            if let Event::SelectionRequest(e) = hangs.conn.wait_for_event().unwrap() {
                break e;
            }
        };
        let answers = |e: &SelectionRequestEvent| {
            let reply = SelectionNotifyEvent { response_type: SELECTION_NOTIFY_EVENT, sequence: 0, time: e.time, requestor: e.requestor, selection: e.selection, target: e.target, property: e.property };
            hangs.conn.send_event(false, e.requestor, EventMask::NO_EVENT, reply).unwrap();
            hangs.owner().unwrap();
        };
        let sends = |e: &SelectionRequestEvent, piece: &[u8]| {
            hangs.conn.change_property8(PropMode::REPLACE, e.requestor, e.property, hangs.atoms.UTF8_STRING, piece).unwrap();
            hangs.owner().unwrap();
        };
        let asked = std::thread::scope(|s| {
            let read = s.spawn(|| b.clipboard.read().is_some());
            let e = is_asked();
            hangs.conn.change_property32(PropMode::REPLACE, e.requestor, e.property, AtomEnum::ATOM, &[hangs.atoms.UTF8_STRING]).unwrap();
            answers(&e);
            let e = is_asked();
            hangs.conn.change_property32(PropMode::REPLACE, e.requestor, e.property, hangs.atoms.INCR, &[1_000_000]).unwrap();
            answers(&e);
            // It is taken, so the first piece can come.
            while !hangs.conn.get_property(false, e.requestor, e.property, AtomEnum::ANY, 0, 0).unwrap().reply().is_ok_and(|p| p.type_ == NONE) {
                std::thread::sleep(Duration::from_millis(5));
            }
            a.clipboard.write(Content::Text("copied next".into(), None));
            assert!(!read.join().unwrap());
            e
        });
        let is_there = || hangs.conn.get_window_attributes(asked.requestor).unwrap().reply().is_ok();
        assert!(b.hears_of_a_copy());
        for piece in [&b"one"[..], b"two"] {
            assert!(is_there());
            sends(&asked, piece);
            assert_eq!(b.text().as_deref(), Some("copied next"));
        }
        assert!(is_there());
        sends(&asked, b"");
        assert_eq!(b.text().as_deref(), Some("copied next"));
        assert!((0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            !is_there()
        }));
    }

    #[test]
    fn formatted_text_is_read_as_it_was_written() {
        let Some((_one, a, b)) = two_apps() else { return };
        let html = "<b>Müller</b>".repeat(30_000);
        a.clipboard.write(Content::Text("Müller".into(), Some(html.clone())));
        assert!(b.hears_of_a_copy());
        assert!(matches!(b.clipboard.read(), Some(Copied::Text(t, Some(h))) if t == "Müller" && h == html));
        a.clipboard.write(Content::Text("plain".into(), None));
        assert!(b.hears_of_a_copy());
        assert!(matches!(b.clipboard.read(), Some(Copied::Text(t, None)) if t == "plain"));
    }

    #[test]
    fn files_and_big_pictures_go_to_several_apps_at_once() {
        let Some((_one, a, b)) = two_apps() else { return };
        a.clipboard.write(Content::Files(vec!["file:///tmp/a%20b.pdf".into(), "file:///tmp/c".into()]));
        assert!(b.hears_of_a_copy());
        assert!(matches!(b.clipboard.read(), Some(Copied::Files(f)) if f == [std::path::Path::new("/tmp/a b.pdf"), std::path::Path::new("/tmp/c")]));
        // A picture that was a file is both.
        a.clipboard.write(Content::Png(b"png".into(), Some("file:///tmp/a.png".into())));
        assert!(b.hears_of_a_copy());
        assert!(matches!(b.clipboard.read(), Some(Copied::Files(f)) if f == [std::path::Path::new("/tmp/a.png")]));
        // Around the size where one piece ends, and well over it.
        for size in [PIECE - 1, PIECE, PIECE + 1, 2 * PIECE, 7_000_001] {
            let png: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
            a.clipboard.write(Content::Png(png.clone(), None));
            assert!(b.hears_of_a_copy());
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| assert!(matches!(b.clipboard.read(), Some(Copied::Image(got)) if got == png), "{size}"));
                }
            });
        }
    }

    #[test]
    fn passwords_and_cells_are_told_apart() {
        let Some((_one, a, b)) = two_apps() else { return };
        a.copy(&[("UTF8_STRING", b"hunter2"), (SECRET_HINT, b"secret")]);
        assert!(b.hears_of_a_copy());
        assert!(matches!(b.clipboard.read(), Some(Copied::Other)));
        a.clipboard.write(Content::Secret("invite".into()));
        assert!(b.hears_of_a_copy());
        assert!(matches!(b.clipboard.read(), Some(Copied::Other)));
        a.copy(&[("UTF8_STRING", b"hunter2"), (SECRET_HINT, b"secret")]);
        assert!(b.hears_of_a_copy());
        assert!(matches!(b.clipboard.read(), Some(Copied::Other)));
        // What GNOME leaves of it once the password manager has quit.
        a.copy(&[("text/plain;charset=utf-8", b"hunter2")]);
        assert!(b.hears_of_a_copy());
        assert!(b.clipboard.read().is_none());
        a.copy(&[("image/png", b"png"), ("UTF8_STRING", b"1\t2")]);
        assert!(b.hears_of_a_copy());
        assert_eq!(b.text().as_deref(), Some("1\t2"));
    }

    #[test]
    fn what_may_be_private_shows_before_it_is_read() {
        let Some((_one, a, b)) = two_apps() else { return };
        let plain: &[(&str, &[u8])] = &[("UTF8_STRING", b"hello"), ("text/plain", b"hello"), ("text/plain;charset=utf-8", b"hello")];
        let marked: &[(&str, &[u8])] = &[("UTF8_STRING", b"hunter2"), (SECRET_HINT, b"secret")];
        let brought_back: &[(&str, &[u8])] = &[("text/plain;charset=utf-8", b"hunter2"), ("UTF8_STRING", b"hunter2")];
        for (offered, private) in [(plain, false), (marked, true), (brought_back, true), (&[("image/png", b"png")], false)] {
            a.copy(offered);
            assert!(b.hears_of_a_copy());
            assert_eq!(b.clipboard.may_be_private(), private, "{offered:?}");
        }
        // An app that doesn't get to answer: its copy was taken over by TailClip.
        b.clipboard.write(Content::Text("from the phone".into(), None));
        assert!(a.hears_of_a_copy());
        assert!(b.clipboard.may_be_private());
    }

    #[test]
    fn the_path_of_a_file_is_not_a_copy_of_its_own() {
        let Some((_one, a, b)) = two_apps() else { return };
        let read = |offered: &[(&str, &[u8])]| {
            a.copy(offered);
            assert!(b.hears_of_a_copy());
            b.clipboard.read()
        };
        let is = |copied: Option<Copied>, text: &str| matches!(copied, Some(Copied::Text(t, _)) if t == text);
        let file: &[(&str, &[u8])] = &[("text/uri-list", b"file:///a%20b.pdf\r\n"), ("text/plain;charset=utf-8", b"/a b.pdf")];
        let picture: &[(&str, &[u8])] = &[("image/png", b"png"), ("UTF8_STRING", b"https://example.com/cat.png")];
        // What GNOME leaves of them.
        let path: &[(&str, &[u8])] = &[("text/plain;charset=utf-8", b"/a b.pdf"), ("UTF8_STRING", b"/a b.pdf")];
        let address: &[(&str, &[u8])] = &[("text/plain;charset=utf-8", b"https://example.com/cat.png")];

        assert!(matches!(read(file), Some(Copied::Files(_))));
        assert!(read(path).is_none());
        assert!(read(path).is_none(), "said twice");
        assert!(matches!(read(picture), Some(Copied::Image(_))));
        assert!(read(address).is_none());

        // The path copied by someone, right after the file: apps offer more kinds of text.
        assert!(matches!(read(file), Some(Copied::Files(_))));
        assert!(is(read(&[("text/plain", b"/a b.pdf"), ("text/plain;charset=utf-8", b"/a b.pdf")]), "/a b.pdf"));
        // Or later, after another copy or a clip from another device.
        for between in [&[("UTF8_STRING", &b"hello"[..])][..], &[("UTF8_STRING", b"hunter2"), (SECRET_HINT, b"secret")]] {
            assert!(matches!(read(file), Some(Copied::Files(_))));
            read(between);
            assert!(is(read(path), "/a b.pdf"));
        }
        assert!(matches!(read(file), Some(Copied::Files(_))));
        b.clipboard.write(Content::Text("from the phone".into(), None));
        assert!(a.hears_of_a_copy());
        assert!(is(read(path), "/a b.pdf"));
    }

    #[test]
    fn an_app_that_leaves_in_the_middle_holds_up_nobody() {
        let Some((_one, a, b)) = two_apps() else { return };
        let png = vec![7; 3_000_000];
        a.clipboard.write(Content::Png(png.clone(), None));
        assert!(b.hears_of_a_copy());
        {
            let (conn, window, atoms) = connect().unwrap();
            conn.convert_selection(window, atoms.CLIPBOARD, atoms.PNG, atoms.TAILCLIP_DATA, x11rb::CURRENT_TIME).unwrap();
            conn.flush().unwrap();
            while !matches!(conn.wait_for_event().unwrap(), Event::SelectionNotify(_)) {}
            // Takes the announcement, so the first piece is on its way, and goes.
            conn.get_property(true, window, atoms.TAILCLIP_DATA, AtomEnum::ANY, 0, 100).unwrap().reply().unwrap();
        }
        assert!(matches!(b.clipboard.read(), Some(Copied::Image(got)) if got == png));
    }

    #[test]
    fn several_kinds_in_one_request() {
        let Some((_one, a, b)) = two_apps() else { return };
        a.clipboard.write(Content::Text("Müller →".into(), None));
        assert!(b.hears_of_a_copy());
        let (conn, window, atoms) = connect().unwrap();
        let (one, two, none) = (atoms.TAILCLIP_NOW, atoms.TEXT, atoms.PNG);
        conn.change_property32(PropMode::REPLACE, window, atoms.TAILCLIP_DATA, AtomEnum::ATOM, &[atoms.UTF8_STRING, one, AtomEnum::STRING.into(), two, atoms.PNG, none]).unwrap();
        conn.convert_selection(window, atoms.CLIPBOARD, atoms.MULTIPLE, atoms.TAILCLIP_DATA, x11rb::CURRENT_TIME).unwrap();
        conn.flush().unwrap();
        while !matches!(conn.wait_for_event().unwrap(), Event::SelectionNotify(e) if e.property == atoms.TAILCLIP_DATA) {}
        let get = |p: Atom| conn.get_property(false, window, p, AtomEnum::ANY, 0, 100).unwrap().reply().unwrap();
        assert_eq!(get(one).value, "Müller →".as_bytes());
        assert_eq!(get(two).value, b"M\xfcller ?");
        assert_eq!(get(atoms.TAILCLIP_DATA).value32().unwrap().last(), Some(NONE));
    }
}
