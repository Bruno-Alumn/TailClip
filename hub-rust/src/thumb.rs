//! Small versions of the pictures in the history. The web app's list shows each one in a
//! 44-pixel square, for which a phone would otherwise fetch megabytes per screenshot.

use image::{imageops, DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::io::{BufReader, Cursor};
use std::path::Path;
use zune_jpeg::{zune_core::options::DecoderOptions, JpegDecoder};

/// 44 pixels on a screen with three real ones to each.
const SIDE: u32 = 132;
/// The most memory to open a picture in: enough for a photo of 48 megapixels and for a
/// screenshot of an 8K screen. A small file can say it is a picture of any size.
const MAX_BYTES: u64 = 150 * 1024 * 1024;
/// The most of that for what comes along with a PNG, such as its colour profile, which is
/// packed and can grow a thousandfold.
const MAX_EXTRAS: u64 = 8 * 1024 * 1024;
/// The largest colour profile a thumbnail takes along. Those of screens and cameras have
/// a few kilobytes.
const MAX_PROFILE: usize = 64 * 1024;

pub struct Thumb {
    pub mime: &'static str,
    pub data: Vec<u8>,
}

/// The middle square of the picture in `path`, as the list shows it. `None` for what this
/// can't read and for pictures that are small already: then the file itself has to do.
/// Blocking, and takes the memory of the whole picture while it works.
pub fn make(path: &Path) -> Option<Thumb> {
    make_within(path, MAX_BYTES)
}

fn make_within(path: &Path, max_bytes: u64) -> Option<Thumb> {
    let file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let mut reader = ImageReader::new(BufReader::new(file)).with_guessed_format().ok()?;
    let besides = if reader.format()? == ImageFormat::Jpeg {
        // It is read as a whole first, into a buffer that is copied each time it grows.
        if size.saturating_mul(3) > max_bytes {
            return None;
        }
        size + jpeg_parts(path)?
    } else {
        MAX_EXTRAS * 2
    };
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_EXTRAS);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let needed = decoder.total_bytes().saturating_add(besides);
    let (w, h) = decoder.dimensions();
    let side = w.min(h);
    if side <= SIDE || needed > max_bytes {
        return None;
    }
    // Which way up the camera was, and what its colours mean.
    let orientation = decoder.orientation().ok()?;
    let colours = decoder.icc_profile().ok().flatten();
    let colours = colours.filter(|p| p.len() <= MAX_PROFILE && p.get(16..20) == Some(b"RGB "));
    let full = DynamicImage::from_decoder(decoder).ok()?;
    let square = full.view((w - side) / 2, (h - side) / 2, side, side);
    let mut small = DynamicImage::ImageRgba8(imageops::thumbnail(&*square, SIDE, SIDE));
    drop(full);
    small.apply_orientation(orientation);

    let opaque = small.as_rgba8()?.pixels().all(|p| p.0[3] == 255);
    let mut data = Vec::new();
    let mime = if opaque {
        encode(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 82), &small.to_rgb8().into(), colours)?;
        "image/jpeg"
    } else {
        encode(image::codecs::png::PngEncoder::new(Cursor::new(&mut data)), &small, colours)?;
        "image/png"
    };
    Some(Thumb { mime, data })
}

/// The memory a JPEG takes besides its file and its pixels. Most are opened a few rows at
/// a time, but one that gets sharper as it loads, or has its colours one after the other, is
/// held as the numbers it is made of: two bytes for each (and a bit that says it isn't zero)
/// or four.
fn jpeg_parts(path: &Path) -> Option<u64> {
    let file = BufReader::new(std::fs::File::open(path).ok()?);
    let options = DecoderOptions::default().set_strict_mode(false).set_max_width(usize::MAX).set_max_height(usize::MAX);
    let mut decoder = JpegDecoder::new_with_options(file, options);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    let numbers = u64::from(info.width) * u64::from(info.height) * u64::from(info.components);
    Some(match decoder.buffers_all_coefficients()? {
        false if info.sof.is_sequential_dct() => 0,
        true if info.sof.is_progressive() => numbers * 17 / 8,
        _ => numbers * 4,
    })
}

fn encode(mut to: impl image::ImageEncoder, picture: &DynamicImage, colours: Option<Vec<u8>>) -> Option<()> {
    if let Some(profile) = colours {
        let _ = to.set_icc_profile(profile);
    }
    picture.write_with_encoder(to).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    /// Counts what each thread of the tests has allocated, and the most it had at once.
    struct Counting;
    thread_local! {
        static NOW: Cell<isize> = const { Cell::new(0) };
        static MOST: Cell<isize> = const { Cell::new(0) };
    }
    #[global_allocator]
    static COUNTING: Counting = Counting;

    fn count(bytes: isize) {
        let _ = NOW.try_with(|now| {
            now.set(now.get() + bytes);
            let _ = MOST.try_with(|most| most.set(most.get().max(now.get())));
        });
    }

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            count(l.size() as isize);
            System.alloc(l)
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            count(-(l.size() as isize));
            System.dealloc(p, l)
        }
    }

    /// The most memory `f` had at once, in MB, and what it returned.
    fn most_memory<T>(f: impl FnOnce() -> T) -> (isize, T) {
        let before = NOW.get();
        MOST.set(before);
        let out = f();
        ((MOST.get() - before) >> 20, out)
    }

    /// Red on the left, blue on the right, with 100 green pixels at either end that the
    /// square leaves out.
    fn picture(alpha: u8) -> DynamicImage {
        RgbaImage::from_fn(600, 400, |x, _| match x {
            0..100 | 500.. => Rgba([0, 255, 0, 255]),
            100..300 => Rgba([255, 0, 0, alpha]),
            _ => Rgba([0, 0, 255, alpha]),
        })
        .into()
    }

    fn made_from(name: &str, bytes: &[u8]) -> Option<Thumb> {
        made_within(name, bytes, MAX_BYTES)
    }

    fn made_within(name: &str, bytes: &[u8], max_bytes: u64) -> Option<Thumb> {
        let path = std::env::temp_dir().join(format!("tc-thumb-{}-{name}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&path, bytes).unwrap();
        let thumb = make_within(&path, max_bytes);
        std::fs::remove_file(path).unwrap();
        thumb
    }

    fn bytes(picture: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        picture.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn close(got: Rgba<u8>, want: [u8; 4]) {
        assert!(got.0.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 12), "{got:?} is not {want:?}");
    }

    #[test]
    fn test_shows_the_middle_square() {
        let t = made_from("a.png", &bytes(&picture(255), ImageFormat::Png)).unwrap();
        assert_eq!(t.mime, "image/jpeg");
        let small = image::load_from_memory(&t.data).unwrap();
        assert_eq!(small.dimensions(), (SIDE, SIDE));
        close(small.get_pixel(4, 60), [255, 0, 0, 255]);
        close(small.get_pixel(SIDE - 5, 60), [0, 0, 255, 255]);
    }

    #[test]
    fn test_keeps_what_is_see_through() {
        let t = made_from("a.png", &bytes(&picture(100), ImageFormat::Png)).unwrap();
        assert_eq!(t.mime, "image/png");
        close(image::load_from_memory(&t.data).unwrap().get_pixel(4, 60), [255, 0, 0, 100]);
    }

    /// Phones store a photo as the sensor saw it and note which side is up.
    #[test]
    fn test_turns_a_photo_the_way_it_was_taken() {
        let mut jpeg = bytes(&picture(255).to_rgb8().into(), ImageFormat::Jpeg);
        // An EXIF block with one entry: orientation (0x0112) 6, "the right side is up".
        let exif = b"\xff\xe1\x00\x22Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        jpeg.splice(2..2, exif.iter().copied());
        let small = image::load_from_memory(&made_from("a.jpg", &jpeg).unwrap().data).unwrap();
        close(small.get_pixel(60, 4), [255, 0, 0, 255]);
        close(small.get_pixel(60, SIDE - 5), [0, 0, 255, 255]);
    }

    #[test]
    fn test_leaves_small_enormous_and_broken_ones_alone() {
        let png = bytes(&picture(255), ImageFormat::Png);
        assert!(made_from("small.png", &bytes(&picture(255).crop_imm(0, 0, 600, 100), ImageFormat::Png)).is_none());
        assert!(made_from("cut.png", &png[..60]).is_none());
        assert!(made_from("text.png", b"not a picture").is_none());
        // 600 by 400 pixels of four bytes each.
        let needed = 960_000 + 2 * MAX_EXTRAS;
        assert!(made_within("fits.png", &png, needed).is_some());
        assert!(made_within("large.png", &png, needed - 1).is_none());
    }

    /// A PNG with a colour profile of `len` bytes, all but its header zeros.
    fn with_profile(len: usize) -> Vec<u8> {
        let mut profile = vec![0; len];
        profile[16..20].copy_from_slice(b"RGB ");
        let mut chunk = b"iCCPp\0\0".to_vec();
        let mut packed = flate2::write::ZlibEncoder::new(&mut chunk, flate2::Compression::new(1));
        std::io::Write::write_all(&mut packed, &profile).unwrap();
        packed.finish().unwrap();
        let mut png = bytes(&picture(255), ImageFormat::Png);
        let mut crc = flate2::Crc::new();
        crc.update(&chunk);
        let mut whole = ((chunk.len() - 4) as u32).to_be_bytes().to_vec();
        whole.extend(chunk);
        whole.extend(crc.sum().to_be_bytes());
        // After the signature and the header.
        png.splice(33..33, whole);
        png
    }

    #[test]
    fn test_only_an_ordinary_colour_profile_comes_along() {
        let small = made_from("a.png", &with_profile(3000)).unwrap().data;
        assert!(small.windows(11).any(|w| w == b"ICC_PROFILE"));
        let large = made_from("a.png", &with_profile(MAX_PROFILE + 1)).unwrap().data;
        assert!(large.len() < small.len(), "{}", large.len());
    }

    #[test]
    fn test_no_file_takes_more_memory_than_it_may() {
        let limit = (MAX_BYTES >> 20) as isize;
        // A small PNG whose profile unpacks to 100 MB.
        let png = with_profile(100 << 20);
        assert!(png.len() < 1 << 20);
        let (mb, thumb) = most_memory(|| made_from("profile.png", &png));
        assert!(thumb.is_some() && mb < 40, "{mb} MB");
        drop(png);

        // JPEGs that say they are larger than they are: a photo as cameras store it, one that
        // gets sharper as it loads and one with its colours one after the other.
        let sized = |side: u16, sharper: bool, apart: bool| {
            let mut jpeg = bytes(&picture(255).to_rgb8().into(), ImageFormat::Jpeg);
            let frame = jpeg.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
            jpeg[frame + 1] = if sharper { 0xc2 } else { 0xc0 };
            jpeg[frame + 5..frame + 7].copy_from_slice(&side.to_be_bytes());
            jpeg[frame + 7..frame + 9].copy_from_slice(&side.to_be_bytes());
            if apart {
                // The first scan has one colour instead of three.
                let scan = jpeg.windows(5).position(|w| w == [0xff, 0xda, 0, 12, 3]).unwrap();
                jpeg.splice(scan + 2..scan + 11, [0, 8, 1, jpeg[scan + 5], jpeg[scan + 6]]);
            }
            most_memory(|| made_from("sized.jpg", &jpeg))
        };
        let (mb, thumb) = sized(6900, false, false);
        assert!(thumb.is_some() && mb < limit, "{mb} MB");
        for (side, sharper, apart) in [(4000, true, false), (2800, false, true)] {
            let (mb, _) = sized(side, sharper, apart);
            assert!((limit * 2 / 3..limit).contains(&mb), "{mb} MB");
        }
        for (side, sharper, apart) in [(7300, false, false), (4200, true, false), (3500, false, true)] {
            let (mb, thumb) = sized(side, sharper, apart);
            assert!(thumb.is_none() && mb < 2, "{mb} MB");
        }

        // A small one with a lot of nothing after it.
        let mut jpeg = bytes(&picture(255).to_rgb8().into(), ImageFormat::Jpeg);
        assert!(made_from("a.jpg", &jpeg).is_some());
        jpeg.resize(60 << 20, 0);
        let (mb, thumb) = most_memory(|| made_from("padded.jpg", &jpeg));
        assert!(thumb.is_none() && mb < 2, "{mb} MB");
    }
}
