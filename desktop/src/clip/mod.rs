//! The system clipboard: notifications when it changes, reading what was copied, and
//! writing clips from other devices. Windows uses the event-driven clipboard listener;
//! Linux follows it through the compositor.

use std::path::PathBuf;

/// How many copied files and folders are looked at. More than that are too many to send.
const MOST_FILES: usize = tailclip_core::bundle::MAX_ENTRIES + 1;

pub enum Copied {
    Text(String),
    /// PNG bytes.
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
}

/// Whether a copy that carries both text and a picture is sent as text. Spreadsheet cells
/// and text from slides come with a picture of themselves; the text is what was meant. A
/// copied picture may come with where it's from: one web address or one file path.
pub fn text_wins(text: &str) -> bool {
    // A picture in a document is a character of its own in the document's text.
    let text = text.trim_matches(|c: char| c.is_whitespace() || c.is_control() || "\u{fffc}\u{feff}".contains(c));
    !text.is_empty() && !is_address(text) && !is_path(text)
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
            assert!(text_wins(text), "{text:?}");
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
            assert!(!text_wins(text), "{text:?}");
        }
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
