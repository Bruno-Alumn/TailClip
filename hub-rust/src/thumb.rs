//! Small versions of the pictures in the history. The web app's list shows each one in a
//! 44-pixel square, for which a phone would otherwise fetch megabytes per screenshot.

use image::{imageops, DynamicImage, GenericImageView, ImageDecoder, ImageReader};
use std::io::{BufReader, Cursor};
use std::path::Path;

/// 44 pixels on a screen with three real ones to each.
const SIDE: u32 = 132;
/// The most memory to open a picture in, enough for 48 megapixels from a phone. A small
/// file can say it is a picture of any size.
const MAX_BYTES: u64 = 200 * 1024 * 1024;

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
    let file = BufReader::new(std::fs::File::open(path).ok()?);
    let mut decoder = ImageReader::new(file).with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let side = w.min(h);
    if side <= SIDE || decoder.total_bytes() > max_bytes {
        return None;
    }
    // Which way up the camera was, and what its colours mean.
    let orientation = decoder.orientation().ok()?;
    let colours = decoder.icc_profile().ok().flatten().filter(|p| p.get(16..20) == Some(b"RGB "));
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

fn encode(mut to: impl image::ImageEncoder, picture: &DynamicImage, colours: Option<Vec<u8>>) -> Option<()> {
    if let Some(profile) = colours {
        let _ = to.set_icc_profile(profile);
    }
    picture.write_with_encoder(to).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};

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
        assert!(made_within("fits.png", &png, 960_000).is_some());
        assert!(made_within("large.png", &png, 959_999).is_none());
    }
}
