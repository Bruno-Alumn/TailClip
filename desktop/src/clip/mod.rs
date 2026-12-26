//! The system clipboard: notifications when it changes, reading what was copied, and
//! writing clips from other devices. Windows uses the event-driven clipboard listener;
//! Linux follows it through the compositor.

use std::path::PathBuf;

/// How many copied files and folders are looked at. More than that are too many to send.
const MOST_FILES: usize = tailclip_core::bundle::MAX_ENTRIES + 1;

pub enum Copied {
    /// Text, and the same as HTML if it is formatted.
    Text(String, Option<String>),
    /// PNG bytes.
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
    /// Something that isn't sent: its app marks it as a password, or TailClip doesn't know its kind.
    Other,
}

/// Whether a copy that carries both text and a picture is sent as text. Spreadsheet cells
/// and text from slides come with a picture of themselves; the text is what was meant. A
/// copied picture may come with where it's from: one web address or one file path. In a cell
/// those are the text that was meant, and its `html` then has no picture in it.
pub fn text_wins(text: &str, html: impl FnOnce() -> Option<String>) -> bool {
    // A picture in a document is a character of its own in the document's text.
    let text = text.trim_matches(|c: char| c.is_whitespace() || c.is_control() || "\u{fffc}\u{feff}".contains(c));
    if text.is_empty() {
        return false;
    }
    !is_address(text) && !is_path(text) || html().is_some_and(|h| !h.is_empty() && !h.to_ascii_lowercase().contains("<img"))
}

/// Whether a picture was copied as a file, and so is worth offering as one too: file managers
/// only paste files. One that wasn't, like a screenshot, is named after the time by the apps, and
/// TailClip's own copy is named by its hash. Pasted as a file it would become an attachment or a
/// path in some apps, where the picture is wanted.
pub fn was_a_file(picture: &std::path::Path) -> bool {
    let name = picture.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    // "Screenshot 2026-12-25 at 08.09.10.png", or "… (2).png" if there was one already.
    let like = |s: &str, shape: &str| s.len() == shape.len() && s.bytes().zip(shape.bytes()).all(|(c, p)| if p == b'0' { c.is_ascii_digit() } else { c == p });
    let shape = "Screenshot 0000-00-00 at 00.00.00";
    let (time, rest) = name.split_at_checked(shape.len()).unwrap_or_default();
    let number = rest.strip_suffix(").png").and_then(|r| r.strip_prefix(" ("));
    let shot = like(time, shape) && (rest == ".png" || number.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())));
    !shot && !picture.starts_with(crate::settings::blob_dir())
}

/// Whether to ask an app for the HTML of a text, which it may have to make first.
fn may_be_rich(text: &str) -> bool {
    text.len() <= tailclip_core::MAX_RICH_TEXT
}

/// HTML that says which charset it is in, for the clipboards that don't. Without it, some
/// apps take UTF-8 for Latin-1.
#[cfg(any(not(windows), test))]
fn with_charset(html: &str) -> String {
    let start = html.trim_start().get(..13).unwrap_or_default();
    if start.eq_ignore_ascii_case("<meta charset") {
        return html.into();
    }
    format!("<meta charset=\"utf-8\">{html}")
}

#[cfg(any(windows, test))]
const FRAGMENT: [&str; 2] = ["<!--StartFragment-->", "<!--EndFragment-->"];

/// The HTML in what Windows calls "HTML Format": UTF-8 behind a few lines that say where it
/// starts and ends. With what is around the copied part, as that is where Excel says that its
/// cells are a table, and Word what its styles look like.
#[cfg(any(windows, test))]
fn from_html_format(data: &[u8]) -> Option<String> {
    let head = data.split(|b| *b == b'<').next().unwrap_or_default();
    let place = |name: &str| {
        let line = head.split(|b| *b == b'\r' || *b == b'\n').find_map(|l| l.strip_prefix(name.as_bytes()))?;
        std::str::from_utf8(line).ok()?.trim().parse::<usize>().ok()
    };
    // Those around the copied part may be left out, or -1.
    let part = |start: &str, end: &str| data.get(place(start)?..place(end)?).filter(|p| !p.is_empty());
    let html = part("StartHTML:", "EndHTML:").or_else(|| part("StartFragment:", "EndFragment:"))?;
    let html = std::str::from_utf8(html).ok()?.trim_end_matches('\0');
    Some(FRAGMENT.iter().fold(html.to_string(), |h, mark| h.replace(mark, "")))
}

/// The other way around.
#[cfg(any(windows, test))]
fn to_html_format(html: &str) -> Vec<u8> {
    let html = FRAGMENT.iter().fold(html.to_string(), |h, mark| h.replace(mark, ""));
    // Of a whole page, what is in its body was copied.
    let small = html.to_ascii_lowercase();
    let start = small.find("<body").and_then(|b| Some(b + small[b..].find('>')? + 1));
    let (before, copied, after) = match start {
        Some(start) => {
            let end = small[start..].rfind("</body").map_or(html.len(), |e| start + e);
            (&html[..start], &html[start..end], &html[end..])
        }
        None => ("<html><body>", &html[..], "</body></html>"),
    };
    let head = |at: [usize; 4]| format!("Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n", at[0], at[1], at[2], at[3]);
    let page = head([0; 4]).len();
    let from = page + before.len() + FRAGMENT[0].len();
    let to = from + copied.len();
    let end = to + FRAGMENT[1].len() + after.len();
    format!("{}{before}{}{copied}{}{after}\0", head([page, end, from, to]), FRAGMENT[0], FRAGMENT[1]).into_bytes()
}

/// One web address and nothing else.
fn is_address(text: &str) -> bool {
    if text.contains(char::is_whitespace) {
        return false;
    }
    let starts = |with: &str| text.get(..with.len()).is_some_and(|s| s.eq_ignore_ascii_case(with));
    let scheme = |s: &str| s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    ["www.", "data:", "blob:"].into_iter().any(starts) || text.split_once("://").is_some_and(|(s, rest)| scheme(s) && !rest.is_empty())
}

/// One full file path and nothing else.
fn is_path(text: &str) -> bool {
    let b = text.as_bytes();
    let drive = b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let rest = if drive { Some(&text[3..]) } else { ["\\\\", "~/", "/"].into_iter().find_map(|start| text.strip_prefix(start)) };
    let Some(rest) = rest.filter(|r| !r.starts_with(|c: char| c == '/' || c.is_whitespace())) else { return false };
    if text.contains(['\n', '\r']) || rest.is_empty() {
        return false;
    }
    // Folder and file names can have spaces. Then only an extension tells a path from words.
    let extension = |e: &str| (1..=8).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric());
    !rest.contains(char::is_whitespace) || rest.rsplit_once('.').is_some_and(|(_, e)| extension(e))
}

#[cfg(windows)]
pub use win::*;
#[cfg(not(windows))]
pub use linux::*;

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
mod win;

#[cfg(not(windows))]
mod linux;

#[cfg(test)]
mod tests {
    use super::*;

    fn png(img: image::DynamicImage) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn text_that_says_something_wins_over_its_picture() {
        for text in [
            "Revenue\t2026\r\n1,200\t1,340\r\n",
            "1200",
            "Slide title",
            "See https://example.com for more",
            "https://example.com/a\r\nhttps://example.com/b\r\n",
            "C:\\a.png\r\nC:\\b.png",
            "3 / 4",
            "/ 5",
            "/remind me to buy milk",
            "// a comment",
            "Note: buy milk",
            "http://",
            "naïve 日本語",
            "日本",
        ] {
            assert!(text_wins(text, || None), "{text:?}");
        }
        for text in [
            "",
            " \r\n\t",
            "\u{a0}",
            "\u{fffc}\r\n",
            "https://example.com/cat.png",
            "  HTTPS://example.com/cat.png?w=1#x\r\n",
            "www.example.com/cat.png",
            "file:///C:/Users/me/cat.png",
            "data:image/png;base64,iVBORw0KGgo=",
            "C:\\Users\\me\\My Pictures\\cat 1.png",
            "d:/pictures/cat.png",
            "\\\\server\\share\\cat.png",
            "/home/me/My Pictures/cat 1.png",
            "~/cat.png",
            "/cat.png",
        ] {
            assert!(!text_wins(text, || None), "{text:?}");
        }
        // A cell with a link in it, the same picture from a browser, and an empty cell.
        let html = |h: &str| Some(h.to_string());
        assert!(text_wins("https://example.com", || html("<td><a href=x>https://example.com</a></td>")));
        assert!(!text_wins("https://example.com/cat.png", || html("<IMG src=x>")));
        assert!(!text_wins("\t", || html("<table></table>")));
    }

    #[test]
    fn a_picture_that_was_a_file_is_told_from_a_screenshot() {
        let was = |name: &str| was_a_file(&std::path::Path::new("/tmp").join(name));
        assert!(was("logo.png") && was("Screenshot_20261225-080910.png") && was("Screenshot 2026-12-25 at 08.09.10 edited.png"));
        assert!(!was("Screenshot 2026-12-25 at 08.09.10.png") && !was("Screenshot 2026-12-25 at 08.09.10 (12).png"));
        assert!(!was_a_file(&crate::settings::blob_dir().join("abc")));
    }

    #[test]
    fn html_goes_through_the_windows_format_and_back() {
        // Excel says outside of what was copied that it is a table.
        let page = "<html><head><style>td{color:red}</style></head>\r\n<BODY link=blue><table>\r\n<!--StartFragment--><tr><td>1 €</td></tr><!--EndFragment--></table></BODY></html>";
        let head = "Version:1.0\r\nStartHTML:0000000105\r\nEndHTML:XXXXXXXXXX\r\nStartFragment:0000000229\r\nEndFragment:0000000250\r\n";
        assert_eq!(head.len(), 105);
        let excel = head.replace("XXXXXXXXXX", &format!("{:010}", 105 + page.len())) + page + "\0\0";
        let html = from_html_format(excel.as_bytes()).unwrap();
        assert_eq!(html, page.replace("<!--StartFragment-->", "").replace("<!--EndFragment-->", ""));
        let ours = to_html_format(&html);
        assert_eq!(from_html_format(&ours).as_deref(), Some(&html[..]));

        // Windows apps paste what is between the marks: the table and nothing around it.
        let fragment = |data: &[u8]| {
            let text = String::from_utf8(data.to_vec()).unwrap();
            let at = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)).unwrap().parse::<usize>().unwrap();
            assert_eq!(&text[at("StartHTML:")..][..5], "<html");
            assert_eq!(&text[at("EndHTML:")..], "\0");
            assert!(text[..at("StartFragment:")].ends_with(FRAGMENT[0]) && text[at("EndFragment:")..].starts_with(FRAGMENT[1]));
            text[at("StartFragment:")..at("EndFragment:")].to_string()
        };
        assert_eq!(fragment(&ours), "<table>\r\n<tr><td>1 €</td></tr></table>");
        assert_eq!(fragment(&to_html_format("<b>ü</b>")), "<b>ü</b>");
        assert_eq!(from_html_format(&to_html_format("<b>ü</b>")).as_deref(), Some("<html><body><b>ü</b></body></html>"));

        // Without what is around it.
        let bare = "Version:0.9\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:0000000089\r\nEndFragment:0000000097\r\n<b>x</b>";
        assert_eq!(from_html_format(bare.as_bytes()).as_deref(), Some("<b>x</b>"));
        for odd in ["", "<b>x</b>", "StartHTML:5\r\nEndHTML:4\r\n", "StartHTML:5\r\nEndHTML:4000\r\n<b>"] {
            assert_eq!(from_html_format(odd.as_bytes()), None, "{odd:?}");
        }
    }

    #[test]
    fn html_says_its_charset_once() {
        let once = "<meta charset=\"utf-8\"><b>ü</b>";
        assert_eq!(with_charset("<b>ü</b>"), once);
        assert_eq!(with_charset(once), once);
        assert_eq!(with_charset("<META CHARSET='utf-8'>x"), "<META CHARSET='utf-8'>x");
        assert_eq!(with_charset("ü"), "<meta charset=\"utf-8\">ü");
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
