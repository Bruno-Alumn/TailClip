//! The system clipboard: notifications when it changes, reading what was copied, and
//! writing clips from other devices. Windows uses the event-driven clipboard listener;
//! Linux follows it through the compositor.

use std::path::PathBuf;

pub enum Copied {
    Text(String),
    /// PNG bytes.
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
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
