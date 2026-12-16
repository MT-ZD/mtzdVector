//! Work on every pixel of an image: shrinking, alpha conversion, PNG
//! encoding. It lives in its own crate so it (and the `image` generics it
//! instantiates) is optimised in dev builds too: shrinking a 24 MP photo
//! took seconds at opt-level 0. `raster` holds the CPU side of blurs and
//! shadows. Pixels are RGBA8, `w * h * 4` bytes.

pub mod raster;

use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::{ExtendedColorType, ImageDecoder, ImageEncoder, RgbaImage, imageops};

/// Shrink straight-alpha pixels to `tw` × `th`, averaging premultiplied
/// colour (no dark fringes where the image turns transparent).
pub fn reduce(rgba: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    let mut out = shrink(rgba, w, h, tw, th, false);
    unpremultiply(&mut out);
    out
}

/// Shrink premultiplied pixels to `tw` × `th`.
pub fn reduce_premultiplied(rgba: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    shrink(rgba, w, h, tw, th, true)
}

/// Straight-alpha pixels as a premultiplied `tw` × `th` copy.
pub fn reduce_premultiplying(rgba: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    shrink(rgba, w, h, tw, th, false)
}

/// Box averaging takes most of a large reduction (in parallel), Lanczos the
/// last 2.5× or more (less lets fine patterns alias). The result is premultiplied.
fn shrink(rgba: &[u8], w: u32, h: u32, tw: u32, th: u32, premultiplied: bool) -> Vec<u8> {
    assert_eq!(rgba.len(), w as usize * h as usize * 4);
    let (tw, th) = (tw.max(1), th.max(1));
    if rgba.is_empty() {
        return vec![0; tw as usize * th as usize * 4];
    }
    let cells = |from: u32, to: u32| {
        let n = (from as f64 / to as f64 / 2.5).floor().max(1.0);
        (from as f64 / n).round().max(1.0) as usize
    };
    let (mw, mh) = (cells(w, tw), cells(h, th));
    let (w, h) = (w as usize, h as usize);
    let mut mid = vec![0u8; mw * mh * 4];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let band = mh.div_ceil(threads);
    std::thread::scope(|s| {
        for (b, out) in mid.chunks_mut(band * mw * 4).enumerate() {
            s.spawn(move || {
                for (r, row) in out.chunks_exact_mut(mw * 4).enumerate() {
                    let y = b * band + r;
                    let (y0, y1) = (y * h / mh, (y + 1) * h / mh);
                    for (x, o) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (x0, x1) = (x * w / mw, (x + 1) * w / mw);
                        let mut sum = [0u64; 4];
                        for sy in y0..y1 {
                            for p in rgba[(sy * w + x0) * 4..(sy * w + x1) * 4].as_chunks::<4>().0 {
                                let k = if premultiplied { 255 } else { p[3] as u64 };
                                sum[0] += p[0] as u64 * k;
                                sum[1] += p[1] as u64 * k;
                                sum[2] += p[2] as u64 * k;
                                sum[3] += p[3] as u64 * 255;
                            }
                        }
                        let n = ((y1 - y0) * (x1 - x0)) as u64 * 255;
                        *o = sum.map(|v| ((v + n / 2) / n) as u8);
                    }
                }
            });
        }
    });
    if (mw, mh) == (tw as usize, th as usize) {
        return mid;
    }
    let mid = RgbaImage::from_raw(mw as u32, mh as u32, mid).expect("sized above");
    let mut out = imageops::resize(&mid, tw, th, imageops::FilterType::Lanczos3).into_raw();
    // Lanczos can overshoot: premultiplied colour never exceeds alpha.
    for p in out.as_chunks_mut::<4>().0 {
        let a = p[3];
        p[..3].iter_mut().for_each(|c| *c = (*c).min(a));
    }
    out
}

/// The part `[x, y, w, h]` of pixels `stride` wide.
pub fn crop(rgba: &[u8], stride: u32, [x, y, w, h]: [u32; 4]) -> Vec<u8> {
    let (x, w, stride) = (x as usize * 4, w as usize * 4, stride as usize * 4);
    rgba.chunks_exact(stride).skip(y as usize).take(h as usize).flat_map(|row| &row[x..x + w]).copied().collect()
}

/// Premultiplied pixels to straight alpha, in place.
pub fn unpremultiply(rgba: &mut [u8]) {
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

/// Encode as PNG. `quick`: for a throwaway copy, larger but much faster.
pub fn png(rgba: &[u8], w: u32, h: u32, quick: bool) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let enc = if quick { PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilter::Up) } else { PngEncoder::new(&mut out) };
    enc.write_image(rgba, w, h, ExtendedColorType::Rgba8).ok()?;
    Some(out)
}

/// Whether other programs show this JPEG as we do: plain RGB or grey, not
/// turned by its EXIF orientation (which we don't apply).
pub fn plain_jpeg(data: &[u8]) -> bool {
    if !data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return false;
    }
    let Ok(mut d) = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(data)) else { return false };
    matches!(d.original_color_type(), ExtendedColorType::Rgb8 | ExtendedColorType::L8) && d.orientation().is_ok_and(|o| o == image::metadata::Orientation::NoTransforms)
}

/// A JPEG turned upright, given its EXIF orientation (1..=8).
pub fn turn_jpeg(data: &[u8], orientation: u8) -> Option<Vec<u8>> {
    let mut img = image::load_from_memory_with_format(data, image::ImageFormat::Jpeg).ok()?;
    img.apply_orientation(image::metadata::Orientation::from_exif(orientation)?);
    let img = img.into_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95).write_image(&img, img.width(), img.height(), ExtendedColorType::Rgb8).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reducing_keeps_flat_colour_and_alpha() {
        let px: Vec<u8> = [200, 100, 50, 128].repeat(101 * 67);
        for (tw, th) in [(60, 40), (13, 9), (1, 1)] {
            let out = reduce(&px, 101, 67, tw, th);
            assert_eq!(out.len(), (tw * th * 4) as usize);
            for p in out.chunks(4) {
                assert!(p.iter().zip([200u8, 100, 50, 128]).all(|(a, b)| a.abs_diff(b) <= 1), "{p:?}");
            }
        }
    }

    #[test]
    fn transparent_pixels_leave_no_fringe() {
        // Opaque white beside transparent black.
        let px: Vec<u8> = (0..64 * 64).flat_map(|i| if i % 64 < 31 { [255, 255, 255, 255] } else { [0, 0, 0, 0] }).collect();
        for p in reduce(&px, 64, 64, 8, 8).chunks(4).filter(|p| p[3] > 8) {
            assert!(p[0] >= 250, "{p:?}");
        }
    }
}
