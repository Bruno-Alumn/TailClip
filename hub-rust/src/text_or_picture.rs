//! Some copies carry both text and a picture. The same rule as in the apps
//! (`desktop/src/clip/mod.rs`): keep them alike.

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
