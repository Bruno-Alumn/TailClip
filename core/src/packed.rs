//! Bodies packed with DEFLATE on their way to another device (docs/design/protocol.md,
//! "Packed bodies"): a text takes a third of the bytes, which counts on a mobile network.

use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compression};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::OnceLock;

/// What a device that can unpack says with every request and answer.
pub(crate) const ACCEPT: &str = "x-tailclip-accept";
/// Says that this body is packed.
pub(crate) const ENCODING: &str = "x-tailclip-encoding";
pub(crate) const DEFLATE: &str = "deflate";
/// Below this, there is nothing to gain: it all fits into one or two packets.
const WORTH_IT: usize = 2_000;
/// Keeps up with a good Wi-Fi. The default takes three times as long to save another tenth.
const EFFORT: Compression = Compression::new(2);

/// Whether the device that sent this value of `ACCEPT` can unpack.
pub(crate) fn accepted(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.split(',').any(|v| v.trim().eq_ignore_ascii_case(DEFLATE)))
}

/// `json` packed, if that is worth it.
pub(crate) fn pack(json: &[u8]) -> Option<Vec<u8>> {
    if json.len() < WORTH_IT {
        return None;
    }
    let mut out = packer(Vec::with_capacity(json.len() / 2));
    out.write_all(json).ok()?;
    out.finish().ok().filter(|p| p.len() < json.len())
}

/// What a packed body holds; None if that is more than `limit`. Never keeps more than that.
pub(crate) fn unpack(body: impl Read, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut all = Vec::new();
    unpacker(body).take(limit as u64 + 1).read_to_end(&mut all)?;
    Ok(Some(all).filter(|a| a.len() <= limit))
}

pub(crate) fn packer<W: Write>(to: W) -> DeflateEncoder<W> {
    DeflateEncoder::new(to, EFFORT)
}

pub(crate) fn unpacker<R: Read>(from: R) -> DeflateDecoder<R> {
    DeflateDecoder::new(from)
}

/// Whether what comes after the first `from` of a file's `size` bytes is worth packing, going by
/// four pieces of it: a photo or a film isn't.
pub(crate) fn shrinks(file: &mut File, from: u64, size: u64) -> io::Result<bool> {
    const PIECE: u64 = 16 * 1024;
    let rest = size.saturating_sub(from);
    if rest < WORTH_IT as u64 {
        return Ok(false);
    }
    let (mut read, mut packed) = (0, packer(Counted(0)));
    for i in 0..4 {
        let at = if rest <= 4 * PIECE { i * PIECE } else { i * (rest - PIECE) / 3 };
        file.seek(SeekFrom::Start(from + at))?;
        read += io::copy(&mut file.take(PIECE), &mut packed)?;
    }
    Ok(packed.finish()?.0 * 10 < read * 8)
}

/// Only counts what is written.
struct Counted(u64);

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// JSON for one device or several, packed once and only if one of them can unpack it.
pub(crate) struct Json {
    pub plain: Vec<u8>,
    packed: OnceLock<Option<Vec<u8>>>,
}

impl Json {
    pub fn new(plain: Vec<u8>) -> Self {
        Self { plain, packed: OnceLock::new() }
    }

    pub fn packed(&self) -> Option<&[u8]> {
        self.packed.get_or_init(|| pack(&self.plain)).as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_packed_comes_out_as_it_was() {
        let text = "the same words again and again, ".repeat(1_000).into_bytes();
        let packed = pack(&text).unwrap();
        assert!(packed.len() < text.len() / 20, "{}", packed.len());
        assert_eq!(unpack(&packed[..], text.len()).unwrap(), Some(text.clone()));
        assert_eq!(unpack(&packed[..], text.len() - 1).unwrap(), None, "one byte too many");
        assert!(unpack(&packed[..packed.len() / 2], text.len()).is_err(), "cut off");
        assert!(unpack(&b"\xffnot packed at all"[..], text.len()).is_err());
        // Raw, as other systems pack it: a stored block, without the wrapper of zlib or gzip.
        assert_eq!(unpack(&b"\x01\x02\x00\xfd\xffhi"[..], 10).unwrap(), Some(b"hi".to_vec()));

        assert_eq!(pack(&text[..WORTH_IT - 1]), None);
        assert_eq!(pack(&noise(5_000)), None, "it wouldn't get shorter");
    }

    #[test]
    fn little_that_unpacks_to_a_lot_is_stopped_at_the_limit() {
        // A gigabyte of nothing, in a megabyte.
        let mut out = packer(Vec::new());
        io::copy(&mut io::repeat(0).take(1 << 30), &mut out).unwrap();
        let bomb = out.finish().unwrap();
        // How much of it was read tells how much was unpacked.
        let mut left = &bomb[..];
        assert_eq!(unpack(&mut left, 1 << 20).unwrap(), None);
        assert!(bomb.len() - left.len() < bomb.len() / 10, "{} of {} read", bomb.len() - left.len(), bomb.len());
    }

    #[test]
    fn only_files_that_shrink_are_packed() {
        let path = std::env::temp_dir().join(format!("tailclip-test-{}", uuid::Uuid::new_v4()));
        let shrinks = |data: &[u8], from: u64| {
            std::fs::write(&path, data).unwrap();
            super::shrinks(&mut File::open(&path).unwrap(), from, data.len() as u64).unwrap()
        };
        let text = b"line after line of a log\n".repeat(20_000);
        assert!(shrinks(&text, 0) && shrinks(&text[..3_000], 0) && shrinks(&text, 450_000));
        assert!(!shrinks(&text[..1_000], 0) && !shrinks(&text, text.len() as u64 - 100));
        let film = noise(500_000);
        assert!(!shrinks(&film, 0) && !shrinks(&film[..3_000], 0));
        // A little text in front of a film, and what is left of the two.
        let both = [&text[..], &noise(1_500_000)].concat();
        assert!(!shrinks(&both, text.len() as u64));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn what_a_device_accepts() {
        assert!(accepted(Some("deflate")) && accepted(Some("br, Deflate")));
        assert!(!accepted(None) && !accepted(Some("")) && !accepted(Some("deflate64")));
    }

    fn noise(n: usize) -> Vec<u8> {
        let mut x = 1u64;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }
}
