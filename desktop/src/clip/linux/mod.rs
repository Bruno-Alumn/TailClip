//! Linux: two ways to the clipboard. Wayland compositors with a data-control protocol
//! (KDE, Hyprland, sway and others) hand it to programs in the background. GNOME doesn't
//! have one, but keeps the clipboard of its X11 side (XWayland) in step with its own, so
//! there, and on plain X11 desktops, TailClip goes through X11.
use super::{may_be_rich, with_charset, Copied};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod wayland;
mod x11;

/// How long an app may take to hand over what was copied before it is given up on: one
/// that hangs would keep every later copy waiting.
const PATIENCE: Duration = Duration::from_secs(10);
/// KeePassXC and KDE's apps offer this along with a password.
const SECRET_HINT: &str = "x-kde-passwordManagerHint";

/// Something for the clipboard.
#[derive(Clone)]
enum Content {
    /// Text, and the same as HTML if it is formatted.
    Text(String, Option<String>),
    /// A text for this computer alone, marked as a password is.
    Secret(String),
    /// A picture, and its `file://` link if it was copied as a file: file managers only paste files.
    Png(Vec<u8>, Option<String>),
    /// Files and folders, as `file://` links.
    Files(Vec<String>),
}

/// The way to the clipboard on this desktop.
enum Via {
    /// Not connected yet. At login, X11 can take a second to come up; what arrives until
    /// then is put on the clipboard as soon as it can be.
    Nothing(Option<Content>),
    DataControl,
    X11(Arc<x11::Clipboard>),
}

static VIA: Mutex<Via> = Mutex::new(Via::Nothing(None));

/// Calls `on_change` on a thread of its own whenever another app changes the clipboard.
/// It is told whether that was heard of only when a clip arrived, which never happens here.
pub fn watch(on_change: fn(bool)) {
    std::thread::spawn(move || {
        let mut said = String::new();
        loop {
            let began = Instant::now();
            if let Err(e) = follow(|| on_change(false)) {
                // Said once while it keeps failing the same way. On a desktop that offers
                // neither way that is every try, for as long as TailClip runs.
                if e != said || began.elapsed() > Duration::from_secs(10) {
                    tailclip_core::log(format!("clipboard watch stopped ({e}); retrying"));
                    said = e;
                }
            }
            connected(Via::Nothing(None));
            // The compositor restarted or the session isn't up yet.
            std::thread::sleep(Duration::from_secs(3));
        }
    });
}

/// Follows the clipboard until the connection to the desktop ends.
fn follow(on_change: impl Fn()) -> Result<(), String> {
    let no_data_control = match wayland::Watch::start() {
        Ok(watch) => {
            connected(Via::DataControl);
            return watch.run(on_change);
        }
        Err(e) => e,
    };
    let clipboard = x11::Clipboard::open().map_err(|no_x11| format!("{no_data_control}; {no_x11}"))?;
    let clipboard = Arc::new(clipboard);
    connected(Via::X11(Arc::clone(&clipboard)));
    clipboard.run(on_change)
}

fn connected(via: Via) {
    let before = std::mem::replace(&mut *VIA.lock().unwrap(), via);
    if let Via::Nothing(Some(waiting)) = before {
        write(waiting);
    }
}

fn write(content: Content) {
    let mut via = VIA.lock().unwrap();
    match &mut *via {
        Via::Nothing(waiting) => *waiting = Some(content),
        Via::DataControl => {
            drop(via);
            wayland::write(content);
        }
        Via::X11(clipboard) => clipboard.write(content),
    }
}

/// Makes sure that `on_change` has been called for every change so far, for a moment at most.
/// Wayland has no way to ask: there, what another app copies in the few milliseconds before
/// TailClip writes is only heard of afterwards.
pub fn catch_up() {
    let x11 = match &*VIA.lock().unwrap() {
        Via::X11(clipboard) => Arc::clone(clipboard),
        _ => return,
    };
    x11.catch_up();
}

/// What was copied. Waits for the app it came from, so not for the UI thread.
pub fn read() -> Option<Copied> {
    let x11 = match &*VIA.lock().unwrap() {
        Via::Nothing(_) => return None,
        Via::DataControl => None,
        Via::X11(clipboard) => Some(Arc::clone(clipboard)),
    };
    match x11 {
        None => wayland::read(),
        Some(clipboard) => clipboard.read(),
    }
}

/// Whether what was copied may be private, as far as that shows in the kinds its app offers.
/// Waits for that app.
pub fn may_be_private() -> bool {
    let x11 = match &*VIA.lock().unwrap() {
        Via::Nothing(_) => return true,
        Via::DataControl => None,
        Via::X11(clipboard) => Some(Arc::clone(clipboard)),
    };
    match x11 {
        None => wayland::may_be_private(),
        Some(clipboard) => clipboard.may_be_private(),
    }
}

/// A `secret` text is kept out of the clipboard history. These return false if the clipboard
/// can't be written to right now, which only happens on Windows.
pub fn write_text(text: &str, html: Option<&str>, secret: bool) -> bool {
    write(if secret { Content::Secret(text.into()) } else { Content::Text(text.into(), html.map(with_charset)) });
    true
}

/// An image, ready for the clipboard.
pub struct Picture(Content);

pub fn picture(png: &Path) -> Option<Picture> {
    let file = super::was_a_file(png).then(|| link_to(png));
    Some(Picture(Content::Png(std::fs::read(png).ok()?, file)))
}

pub fn write_picture(p: &Picture) -> bool {
    write(p.0.clone());
    true
}

pub fn write_files(paths: &[PathBuf]) -> bool {
    write(Content::Files(paths.iter().map(|p| link_to(p)).collect()));
    true
}

fn link_to(p: &Path) -> String {
    format!("file://{}", encode_path(p))
}

/// Files the way file managers paste them: uri-list for most, the GNOME format for Nautilus.
fn as_files(uris: &[String]) -> [(&'static str, Vec<u8>); 2] {
    [("text/uri-list", (uris.join("\r\n") + "\r\n").into()), ("x-special/gnome-copied-files", format!("copy\n{}", uris.join("\n")).into())]
}

/// Whether an app marks what it offers (`types`) as a password. `get` reads one of the types.
fn is_secret(types: &[String], mut get: impl FnMut(&str) -> Option<Vec<u8>>) -> bool {
    // No answer, or an empty one, is no permission.
    types.iter().any(|t| t == SECRET_HINT) && get(SECRET_HINT).is_none_or(|v| v.is_empty() || v.starts_with(b"secret"))
}

/// The text an app offers, in the best kind there is.
fn plain_text(types: &[String], mut get: impl FnMut(&str) -> Option<Vec<u8>>) -> Option<String> {
    let kind = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING"].into_iter().find(|k| types.iter().any(|t| t == k))?;
    decode_text(kind, get(kind)?)
}

/// What TailClip sends of all an app offers, and the text a file or picture came with.
fn pick(types: &[String], mut get: impl FnMut(&str) -> Option<Vec<u8>>) -> Option<(Copied, Option<String>)> {
    let has = |t: &str| types.iter().any(|x| x == t);
    if has("text/uri-list") {
        let files = files_in(&get("text/uri-list").unwrap_or_default());
        if !files.is_empty() {
            return Some((Copied::Files(files), plain_text(types, get)));
        }
    }
    let mut text = plain_text(types, &mut get);
    if has("image/png") {
        let mut html = || String::from_utf8(get("text/html").filter(|_| has("text/html"))?).ok();
        if text.as_deref().is_some_and(|t| super::text_wins(t, &mut html)) {
            return text.map(|t| (with_html(t, types, get), None));
        }
        if let Some(png) = get("image/png").filter(|png| !png.is_empty()) {
            return Some((Copied::Image(png), text));
        }
    } else if text.is_none() {
        // Of no kind that TailClip knows. X11's own names say nothing about what is there.
        let mut kinds = types.iter().filter(|t| !["TARGETS", "TIMESTAMP", "MULTIPLE", "SAVE_TARGETS"].contains(&t.as_str())).peekable();
        if kinds.peek().is_some() && kinds.all(|t| !t.starts_with("text/") && !["UTF8_STRING", "STRING"].contains(&t.as_str())) {
            return Some((Copied::Other, None));
        }
        // Only some other kind of text, like HTML.
        text = types.iter().find(|t| t.starts_with("text/")).and_then(|t| decode_text(t, get(t)?));
        return text.filter(|t| !t.is_empty()).map(|t| (Copied::Text(t, None), None));
    }
    text.filter(|t| !t.is_empty()).map(|t| (with_html(t, types, get), None))
}

/// A text, and its HTML if the app has it.
fn with_html(text: String, types: &[String], mut get: impl FnMut(&str) -> Option<Vec<u8>>) -> Copied {
    let html = types.iter().any(|t| t == "text/html") && may_be_rich(&text);
    let html = html.then(|| get("text/html")).flatten().and_then(|h| String::from_utf8(h).ok());
    // UTF-16, which some old programs send, can pass for UTF-8 with a zero in every other place.
    Copied::Text(text, html.map(|h| h.trim_end_matches('\0').to_string()).filter(|h| !h.contains('\0')))
}

fn decode_text(kind: &str, bytes: Vec<u8>) -> Option<String> {
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        // What the oldest X11 programs offer is Latin-1.
        Err(e) if kind == "STRING" => Some(e.into_bytes().into_iter().map(char::from).collect()),
        Err(_) => None,
    }
}

fn files_in(uri_list: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(uri_list)
        .lines()
        .filter_map(|l| l.trim().strip_prefix("file://"))
        // Some apps name the computer first: file://localhost/home/me.
        .filter_map(|l| l.find('/').map(|root| decode_uri(&l[root..])))
        .take(super::MOST_FILES)
        .collect()
}

fn decode_uri(s: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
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
    // The bytes as they are: file names needn't be UTF-8.
    std::ffi::OsString::from_vec(out).into()
}

fn encode_path(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str()
        .as_bytes()
        .iter()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (*b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked(offered: &[(&str, &[u8])]) -> Option<Copied> {
        let types: Vec<String> = offered.iter().map(|(t, _)| t.to_string()).collect();
        let get = |t: &str| offered.iter().find(|(x, _)| *x == t).map(|(_, v)| v.to_vec());
        if is_secret(&types, get) { None } else { pick(&types, get).map(|(copied, _)| copied) }
    }

    fn text(offered: &[(&str, &[u8])]) -> Option<String> {
        match picked(offered) {
            Some(Copied::Text(t, _)) => Some(t),
            _ => None,
        }
    }

    fn is_picture(offered: &[(&str, &[u8])]) -> bool {
        matches!(picked(offered), Some(Copied::Image(png)) if png == b"png")
    }

    #[test]
    fn a_copy_with_text_and_a_picture_is_sent_as_the_one_that_was_meant() {
        // Spreadsheet cells.
        assert_eq!(text(&[("image/png", b"png"), ("text/html", b"<td>1"), ("text/plain;charset=utf-8", b"1\t2")]).as_deref(), Some("1\t2"));
        // A browser's picture, with its address or its HTML.
        assert!(is_picture(&[("image/png", b"png"), ("text/html", b"<img src=x>")]));
        assert!(is_picture(&[("text/plain", b"https://example.com/cat.png"), ("image/png", b"png")]));
        // A cell with a link in it.
        assert_eq!(text(&[("image/png", b"png"), ("text/html", b"<td>https://example.com"), ("text/plain", b"https://example.com")]).as_deref(), Some("https://example.com"));
        assert!(is_picture(&[("text/plain", b"https://example.com/cat.png"), ("image/png", b"png"), ("text/html", b"<img src=x>")]));
        // Nothing came of the picture.
        assert_eq!(text(&[("text/plain", b"https://example.com/cat.png"), ("image/png", b"")]).as_deref(), Some("https://example.com/cat.png"));
        // What only its own app knows is a copy too, unlike nothing.
        assert!(matches!(picked(&[("TARGETS", b""), ("application/x-layers", b"two")]), Some(Copied::Other)));
        assert!(picked(&[("TARGETS", b""), ("TIMESTAMP", b"")]).is_none() && picked(&[("UTF8_STRING", b"")]).is_none());
        // Files before everything else.
        assert!(matches!(picked(&[("text/plain", b"a.png"), ("image/png", b"png"), ("text/uri-list", b"file:///a.png\r\n")]), Some(Copied::Files(f)) if f == [Path::new("/a.png")]));
    }

    #[test]
    fn formatted_text_comes_with_its_html() {
        let html = |offered: &[(&str, &[u8])]| match picked(offered) {
            Some(Copied::Text(_, html)) => html,
            _ => None,
        };
        assert_eq!(html(&[("text/plain", b"hi"), ("text/html", b"<b>hi</b>\0")]).as_deref(), Some("<b>hi</b>"));
        assert_eq!(html(&[("image/png", b"png"), ("text/html", b"<td>1"), ("text/plain", b"1\t2")]).as_deref(), Some("<td>1"));
        assert_eq!(html(&[("text/plain", b"hi")]), None);
        assert_eq!(html(&[("text/plain", b"hi"), ("text/html", b"<\0b\0>\0h\0i\0")]), None);
        // The app would have to make a lot of it.
        let long = vec![b'x'; tailclip_core::MAX_RICH_TEXT + 1];
        assert_eq!(html(&[("text/plain", &long), ("text/html", b"<b>x</b>")]), None);
    }

    #[test]
    fn secrets_are_left_alone() {
        assert_eq!(text(&[("text/plain", b"hunter2"), (SECRET_HINT, b"secret")]), None);
        assert_eq!(text(&[("text/plain", b"hello"), (SECRET_HINT, b"public")]).as_deref(), Some("hello"));
        // The app offers the hint but doesn't answer: better safe.
        assert!(is_secret(&["text/plain".to_string(), SECRET_HINT.to_string()], |_| None));
    }

    #[test]
    fn text_comes_in_the_best_kind_there_is() {
        assert_eq!(text(&[("STRING", b"M?ller"), ("UTF8_STRING", "Müller".as_bytes())]).as_deref(), Some("Müller"));
        assert_eq!(text(&[("STRING", b"M\xfcller")]).as_deref(), Some("Müller"));
        assert_eq!(text(&[("text/html", b"<b>hi</b>")]).as_deref(), Some("<b>hi</b>"));
        assert_eq!(text(&[("text/plain", b"")]), None);
        assert_eq!(text(&[("image/bmp", b"BM")]), None);
    }

    #[test]
    fn file_links_become_paths_and_back() {
        for path in ["/home/me/Müller 100%.pdf", "/tmp/請求書 #1?.txt"] {
            assert_eq!(decode_uri(&encode_path(Path::new(path))), Path::new(path));
        }
        // Not every app encodes what it should.
        for odd in ["/tmp/50%", "/tmp/%4", "/tmp/%€", "/tmp/%zz"] {
            assert_eq!(decode_uri(odd), Path::new(odd));
        }
        assert_eq!(files_in(b"# from a file manager\r\nfile://localhost/a%20b\r\nhttps://example.com\r\nfile:///c"), [Path::new("/a b"), Path::new("/c")]);
    }

    #[test]
    fn file_names_that_are_not_utf8_survive() {
        use std::os::unix::ffi::OsStrExt;
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/M\xfcller.txt"));
        assert_eq!(encode_path(odd), "/tmp/M%FCller.txt");
        assert_eq!(decode_uri("/tmp/M%FCller.txt"), odd);
    }
}
