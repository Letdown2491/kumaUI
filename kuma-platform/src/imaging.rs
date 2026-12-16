//! The decode-to-`RenderImage` family: every path from image bytes
//! into what gpui paints goes through here, so the BGRA byte order
//! gpui expects is handled in exactly one place (the wire formats
//! feed RGBA8; gpui's frames want B,G,R,A). Decoding stays in the
//! caller where the format is special (svg, pdf, video), and this
//! module is the convert-and-fit it lands on.

use smallvec::SmallVec;
use std::path::Path;

/// The decode limits for untrusted input: without them, `image` 0.25
/// caps allocation (512 MiB) but not dimensions, so a hostile
/// 40000×40000 PNG in any browsed directory spikes ~1.5 GB per decode
/// before the allocation cap notices. The allocation cap counts the
/// decoded pixels: 256 MiB fits a 50 MP camera photo (about 150 MB as
/// RGB) and an 8K wallpaper (about 100 MB). It was 64 MiB, which
/// refused any photo over about 22 MP.
fn limits() -> image::Limits {
    // non_exhaustive: build through the fields, not a literal
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(DECODE_ALLOC_MAX);
    limits
}

const DECODE_ALLOC_MAX: u64 = 256 << 20;

/// The byte-order lore, one home: RGBA8 pixels in, the `RenderImage`
/// gpui paints from out.
pub fn render_image(rgba: image::RgbaImage) -> gpui::RenderImage {
    let mut bgra = rgba;
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    gpui::RenderImage::new(SmallVec::from_buf([image::Frame::new(bgra)]))
}

/// SNI `IconPixmap`: ARGB32 in network byte order (A,R,G,B per
/// pixel), width, height, straight to the BGRA `RenderImage` gpui
/// wants. A data length that disagrees with the dimensions is no
/// image at all.
pub fn argb32_to_render_image(
    width: i32,
    height: i32,
    mut data: Vec<u8>,
) -> Option<gpui::RenderImage> {
    let width = usize::try_from(width).ok()?;
    let height = usize::try_from(height).ok()?;
    if data.len() != width * height * 4 {
        return None;
    }
    // wire order is A,R,G,B per pixel; gpui wants B,G,R,A
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.swap(0, 3);
        pixel.swap(1, 2);
    }
    let bgra = image::RgbaImage::from_raw(width as u32, height as u32, data)?;
    Some(gpui::RenderImage::new(SmallVec::from_buf([
        image::Frame::new(bgra),
    ])))
}

/// Open and decode a file, full size.
pub fn open(path: &Path) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::open(path).ok()?;
    reader.limits(limits());
    reader.decode().ok()
}

/// Decode bytes in memory, full size.
pub fn decode_bytes(bytes: &[u8]) -> Option<gpui::RenderImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits());
    let image = reader.decode().ok()?;
    Some(render_image(image.to_rgba8()))
}

/// Decode bytes in memory, downscaled to the bounds and converted.
pub fn decode_bytes_fit(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
) -> Option<gpui::RenderImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits());
    Some(fit(reader.decode().ok()?, max_width, max_height))
}

/// A decoded image, downscaled to the bounds and converted. The
/// special-format decoders (svg, pdf, video posters) land here.
pub fn fit(image: image::DynamicImage, max_width: u32, max_height: u32) -> gpui::RenderImage {
    render_image(image.thumbnail(max_width, max_height).to_rgba8())
}

/// A file, downscaled to the bounds and converted.
pub fn decode_fit(path: &Path, max_width: u32, max_height: u32) -> Option<gpui::RenderImage> {
    Some(fit(open(path)?, max_width, max_height))
}

/// A file, full size and converted.
pub fn decode_file(path: &Path) -> Option<gpui::RenderImage> {
    Some(render_image(open(path)?.to_rgba8()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_camera_photo_and_an_8k_wallpaper_fit_the_limits() {
        // what a decode reserves: width × height × 3 bytes for RGB
        let photo_50mp: u64 = 8688 * 5792 * 3;
        let wallpaper_8k: u64 = 7680 * 4320 * 3;
        assert!(photo_50mp <= DECODE_ALLOC_MAX);
        assert!(wallpaper_8k <= DECODE_ALLOC_MAX);
    }
    use image::GenericImageView;

    #[test]
    fn red_and_blue_swap_and_alpha_stays() {
        // the whole module's point: RGBA8 in, BGRA8 painted. A red
        // pixel (255, 0, 0, 255) becomes blue in the frame; alpha
        // rides untouched.
        let image = image::RgbaImage::from_raw(1, 1, vec![255, 0, 0, 255]).expect("1x1 buffer");
        let rendered = render_image(image);
        assert_eq!(rendered.as_bytes(0), Some(&[0u8, 0, 255, 255][..]));
    }

    #[test]
    fn fit_downscales_to_the_bounds() {
        // 128 wide fits into 48
        let big = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(128, 128, |_, _| {
            image::Rgba([255u8, 0, 0, 255])
        }));
        let rendered = fit(big, 48, 48);
        let size = rendered.size(0);
        assert!(size.width.0 <= 48 && size.height.0 <= 48);
    }

    #[test]
    fn ordinary_images_still_decode_through_the_limits() {
        let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(8, 8, |_, _| {
            image::Rgba([1u8, 2, 3, 255])
        }));
        let mut bytes = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("encoding an 8x8 png");
        let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .expect("the magic bytes are a valid png");
        reader.limits(limits());
        let decoded = match reader.decode() {
            Ok(decoded) => decoded,
            Err(err) => panic!(
                "decode failed: {err}; head: {:x?}",
                &bytes[..8.min(bytes.len())]
            ),
        };
        assert_eq!(decoded.dimensions(), (8, 8));
        let rendered = decode_bytes(&bytes).expect("decode_bytes matches the raw reader");
        let size = rendered.size(0);
        assert_eq!((size.width.0, size.height.0), (8, 8));
    }
}
