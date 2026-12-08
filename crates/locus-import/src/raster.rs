// SPDX-License-Identifier: AGPL-3.0-or-later

//! PNG and JPEG reference images (#390), and BMP, TIFF, WebP and GIF
//! converted to PNG on import (#630).
//!
//! The file is decoded once here to prove it is whole and to learn its
//! size, with the decoder's own limits set, so a hostile header can't ask
//! for gigabytes. The document keeps the original bytes
//! (`locus_doc::image`); the app decodes them again, with [`decode`], to
//! draw them. A larger image is kept as a smaller copy (#533): references
//! are tracing and placement aids, so the document, the GPU and Auto trace
//! never need its full size. Decoding is `image` with only its pure-Rust PNG (`png`) and
//! JPEG (`zune-jpeg`) codecs (MIT / Apache-2.0 / Zlib, SPEC §2).

use std::io::Cursor;
use std::sync::Arc;

use locus_doc::image::{
    DEFAULT_MM_PER_PX, ImageFormat, ImagePlacement, MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS,
    MAX_IMAGE_SIDE, RefImage,
};
use locus_geom::Vec2;

use crate::ImportError;
use crate::downsample::Downsampler;

/// Largest image **file** that can be imported (#533). One past the
/// document's own limits ([`MAX_IMAGE_BYTES`], [`MAX_IMAGE_SIDE`],
/// [`MAX_IMAGE_PIXELS`]) is kept as a smaller copy.
pub const MAX_IMPORT_IMAGE_BYTES: usize = 128 * 1024 * 1024;
/// Largest side that can be imported, pixels.
pub const MAX_IMPORT_SIDE: u32 = 32_768;
/// Most pixels that can be imported: a hard cap against decompression bombs.
pub const MAX_IMPORT_PIXELS: u64 = 256_000_000;
/// The copy's size: the texture side every GPU takes, and 32 MP. Auto trace
/// reads at most 4 MP, so nothing it uses is lost.
const DOWNSAMPLED_SIDE: u32 = 8192;
const DOWNSAMPLED_PIXELS: u64 = 32_000_000;

/// A decoded image: straight (not premultiplied) RGBA8, row 0 at the top.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Decode a PNG or JPEG within the document's limits. Never panics on
/// malformed data: anything wrong is [`ImportError::BadImage`].
///
/// # Errors
/// [`ImportError::TooLarge`] past the byte limit, [`ImportError::BadImage`]
/// for anything the decoder refuses or a size past the pixel limits.
pub fn decode(bytes: &[u8]) -> Result<Rgba, ImportError> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ImportError::TooLarge);
    }
    let format = match ImageFormat::sniff(bytes).ok_or(ImportError::UnknownFormat)? {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
    };
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    // The RGBA buffer plus the decoder's own working memory.
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 4 * 2);
    reader.limits(limits);
    let (w, h) = reader
        .into_dimensions()
        .map_err(|_| ImportError::BadImage)?;
    if u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS || w == 0 || h == 0 {
        return Err(ImportError::BadImage);
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits_for(w, h));
    let img = reader.decode().map_err(|_| ImportError::BadImage)?;
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Rgba {
        width,
        height,
        pixels: rgba.into_raw(),
    })
}

/// As [`decode`], shrunk to at most `max_side` pixels a side (the GPU's
/// texture limit), keeping the aspect ratio.
///
/// # Errors
/// As [`decode`].
pub fn decode_fit(bytes: &[u8], max_side: u32) -> Result<Rgba, ImportError> {
    let d = decode(bytes)?;
    let max_side = max_side.max(1);
    if d.width <= max_side && d.height <= max_side {
        return Ok(d);
    }
    let scale = f64::from(max_side) / f64::from(d.width.max(d.height));
    let w = ((f64::from(d.width) * scale).round() as u32).clamp(1, max_side);
    let h = ((f64::from(d.height) * scale).round() as u32).clamp(1, max_side);
    let img =
        image::RgbaImage::from_raw(d.width, d.height, d.pixels).ok_or(ImportError::BadImage)?;
    let small = image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle);
    Ok(Rgba {
        width: w,
        height: h,
        pixels: small.into_raw(),
    })
}

fn limits_for(w: u32, h: u32) -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(w.min(MAX_IMAGE_SIDE));
    limits.max_image_height = Some(h.min(MAX_IMAGE_SIDE));
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 4 * 2);
    limits
}

/// A PNG's or JPEG's format and pixel size, from its header alone.
///
/// # Errors
/// [`ImportError::UnknownFormat`] or [`ImportError::BadImage`].
pub fn probe(bytes: &[u8]) -> Result<(ImageFormat, u32, u32), ImportError> {
    let format = ImageFormat::sniff(bytes).ok_or(ImportError::UnknownFormat)?;
    let (w, h) = image::ImageReader::with_format(Cursor::new(bytes), codec(format))
        .into_dimensions()
        .map_err(|_| ImportError::BadImage)?;
    if w == 0 || h == 0 {
        return Err(ImportError::BadImage);
    }
    Ok((format, w, h))
}

const fn codec(format: ImageFormat) -> image::ImageFormat {
    match format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
    }
}

/// A BMP, TIFF, WebP or GIF converted to PNG (#630).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// The image as a PNG, losslessly.
    pub png: Vec<u8>,
    /// What it was, for messages: "BMP", "TIFF", "WebP" or "GIF".
    pub from: &'static str,
    /// An animated GIF or WebP: only its first frame was kept.
    pub first_frame_only: bool,
}

/// The formats converted to PNG on import (#630), by signature.
fn convertible(bytes: &[u8]) -> Option<(image::ImageFormat, &'static str)> {
    let riff_webp = bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    if bytes.starts_with(b"BM") {
        Some((image::ImageFormat::Bmp, "BMP"))
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        Some((image::ImageFormat::Tiff, "TIFF"))
    } else if riff_webp {
        Some((image::ImageFormat::WebP, "WebP"))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some((image::ImageFormat::Gif, "GIF"))
    } else {
        None
    }
}

/// `bytes` as a PNG when it is a BMP, TIFF, WebP or GIF (#630); `None` for
/// anything else (PNG and JPEG are kept as they are). Converting is
/// lossless, so the document, export, tracing and calibration need no
/// change. The header is read first and the size checked against the
/// import limits before any pixels are allocated, and the decoder runs with
/// an allocation limit: a hostile header can't ask for gigabytes, and a
/// malformed file is an error, never a panic. An animated GIF or WebP
/// keeps its first frame.
///
/// # Errors
/// [`ImportError::ImageFileTooLarge`] or [`ImportError::ImageTooBig`] past
/// the import limits, [`ImportError::BadImage`] for a damaged file and
/// [`ImportError::UnsupportedImage`] for a kind the decoder doesn't read.
pub fn convert(bytes: &[u8]) -> Result<Option<Converted>, ImportError> {
    let Some((format, from)) = convertible(bytes) else {
        return Ok(None);
    };
    if bytes.len() > MAX_IMPORT_IMAGE_BYTES {
        return Err(ImportError::ImageFileTooLarge);
    }
    let (w, h) = image::ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|e| unreadable(&e, from))?;
    let px = u64::from(w) * u64::from(h);
    // Decoded whole, as the JPEG path is: half the pixels on a 32-bit
    // address space (the web build).
    let limit = if cfg!(target_pointer_width = "32") {
        MAX_IMPORT_PIXELS / 2
    } else {
        MAX_IMPORT_PIXELS
    };
    if w == 0 || h == 0 {
        return Err(ImportError::BadImage);
    }
    if w > MAX_IMPORT_SIDE || h > MAX_IMPORT_SIDE || px > limit {
        return Err(ImportError::ImageTooBig {
            width: w,
            height: h,
            megapixels: limit / 1_000_000,
        });
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    // The RGBA image, a second copy while converting, and the decoder's own.
    limits.max_alloc = Some(px * 4 * 3 + 16 * 1024 * 1024);
    let first_frame_only = match format {
        image::ImageFormat::Gif => animated_gif(bytes, &limits),
        image::ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
            .is_ok_and(|d| d.has_animation()),
        _ => false,
    };
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| unreadable(&e, from))?;
    // 16-bit and float images keep their depth as 16-bit PNG; everything
    // else is 8-bit RGBA (palettes and alpha included).
    let img = match img {
        image::DynamicImage::ImageLuma16(_)
        | image::DynamicImage::ImageLumaA16(_)
        | image::DynamicImage::ImageRgb16(_)
        | image::DynamicImage::ImageRgba16(_)
        | image::DynamicImage::ImageRgb32F(_)
        | image::DynamicImage::ImageRgba32F(_) => {
            image::DynamicImage::ImageRgba16(img.into_rgba16())
        }
        other => image::DynamicImage::ImageRgba8(other.into_rgba8()),
    };
    let mut png = Vec::new();
    img.write_with_encoder(image::codecs::png::PngEncoder::new(&mut png))
        .map_err(|_| ImportError::BadImage)?;
    Ok(Some(Converted {
        png,
        from,
        first_frame_only,
    }))
}

/// Whether a GIF has a second frame, read within `limits`.
fn animated_gif(bytes: &[u8], limits: &image::Limits) -> bool {
    use image::{AnimationDecoder, ImageDecoder};
    let Ok(mut d) = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)) else {
        return false;
    };
    if d.set_limits(limits.clone()).is_err() {
        return false;
    }
    d.into_frames().take(2).filter(Result::is_ok).count() > 1
}

/// The error for a decoder's refusal: a kind it doesn't read, or damage.
fn unreadable(e: &image::ImageError, from: &'static str) -> ImportError {
    match e {
        image::ImageError::Unsupported(_) => ImportError::UnsupportedImage(from),
        image::ImageError::Limits(_) => ImportError::ImageFileTooLarge,
        _ => ImportError::BadImage,
    }
}

/// What importing an image would do (#533).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportPlan {
    /// The file's own pixel size.
    pub size: (u32, u32),
    /// The size of the copy the document would keep; `None` when the file
    /// is kept as it is.
    pub downsampled: Option<(u32, u32)>,
}

/// Check `bytes` against the import limits, without decoding: whether the
/// document can keep the file, or needs a smaller copy of it.
///
/// # Errors
/// [`ImportError::ImageFileTooLarge`] or [`ImportError::ImageTooBig`] past
/// the import limits, and as [`probe`].
pub fn plan(bytes: &[u8]) -> Result<ImportPlan, ImportError> {
    if bytes.len() > MAX_IMPORT_IMAGE_BYTES {
        return Err(ImportError::ImageFileTooLarge);
    }
    let (format, w, h) = probe(bytes)?;
    let px = u64::from(w) * u64::from(h);
    // A JPEG is decoded whole (a progressive one takes about 9 bytes a
    // pixel), too much for a 32-bit address space (the web build).
    let limit = if format == ImageFormat::Jpeg && cfg!(target_pointer_width = "32") {
        MAX_IMPORT_PIXELS / 2
    } else {
        MAX_IMPORT_PIXELS
    };
    if w > MAX_IMPORT_SIDE || h > MAX_IMPORT_SIDE || px > limit {
        return Err(ImportError::ImageTooBig {
            width: w,
            height: h,
            megapixels: limit / 1_000_000,
        });
    }
    let fits = bytes.len() <= MAX_IMAGE_BYTES
        && w <= MAX_IMAGE_SIDE
        && h <= MAX_IMAGE_SIDE
        && px <= MAX_IMAGE_PIXELS;
    Ok(ImportPlan {
        size: (w, h),
        downsampled: (!fits).then(|| fit(w, h, DOWNSAMPLED_SIDE, DOWNSAMPLED_PIXELS)),
    })
}

/// `w`×`h` shrunk to at most `side` a side and `pixels` in all.
fn fit(w: u32, h: u32, side: u32, pixels: u64) -> (u32, u32) {
    let (fw, fh) = (f64::from(w), f64::from(h));
    #[allow(clippy::cast_precision_loss)]
    let by_area = (pixels as f64 / (fw * fh)).sqrt();
    let k = by_area.min(f64::from(side) / fw.max(fh)).min(1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let to = |v: f64, max: u32| ((v * k).floor() as u32).clamp(1, max);
    (to(fw, w), to(fh, h))
}

/// Decode `bytes` shrunk to `dst` pixels. A PNG is read row by row, so its
/// full size is never in memory; a JPEG is decoded whole, as its codec does,
/// within [`MAX_IMPORT_PIXELS`] and an allocation limit.
fn decode_downsampled(
    bytes: &[u8],
    format: ImageFormat,
    src: (u32, u32),
    dst: (u32, u32),
) -> Result<(Rgba, bool), ImportError> {
    let mut d = Downsampler::new(src, dst);
    match format {
        ImageFormat::Png => {
            let limits = png::Limits {
                // A few rows and the metadata: never the image.
                bytes: 64 * 1024 * 1024,
            };
            let mut dec = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
            dec.set_transformations(png::Transformations::normalize_to_color8());
            let mut r = dec.read_info().map_err(|_| ImportError::BadImage)?;
            if r.info().interlaced {
                // Its rows come in seven passes, so it would have to be
                // held whole.
                return Err(ImportError::Interlaced {
                    width: src.0,
                    height: src.1,
                });
            }
            let channels = r.output_color_type().0.samples();
            while let Some(row) = r.next_row().map_err(|_| ImportError::BadImage)? {
                d.push(row.data(), channels);
            }
        }
        ImageFormat::Jpeg => {
            let mut reader = image::ImageReader::with_format(Cursor::new(bytes), codec(format));
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(src.0);
            limits.max_image_height = Some(src.1);
            limits.max_alloc = Some(MAX_IMPORT_PIXELS * 4);
            reader.limits(limits);
            let img = reader.decode().map_err(|_| ImportError::BadImage)?;
            let (data, channels) = match img {
                image::DynamicImage::ImageLuma8(g) => (g.into_raw(), 1),
                other => (other.into_rgb8().into_raw(), 3),
            };
            for row in data.chunks_exact(src.0 as usize * channels) {
                d.push(row, channels);
            }
        }
    }
    let (pixels, opaque) = d.finish().ok_or(ImportError::BadImage)?;
    let rgba = Rgba {
        width: dst.0,
        height: dst.1,
        pixels,
    };
    Ok((rgba, opaque))
}

/// `img` as a file for the document, within [`MAX_IMAGE_BYTES`]: PNG for a
/// PNG, unless it is too large as one (a photograph) and opaque.
fn encode(img: &Rgba, opaque: bool, from: ImageFormat) -> Option<(ImageFormat, Vec<u8>)> {
    use image::ImageEncoder;
    let small = |b: Vec<u8>| (b.len() <= MAX_IMAGE_BYTES).then_some(b);
    if from == ImageFormat::Png {
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(
                &img.pixels,
                img.width,
                img.height,
                image::ExtendedColorType::Rgba8,
            )
            .ok()?;
        if let Some(b) = small(out) {
            return Some((ImageFormat::Png, b));
        }
    }
    if !opaque {
        return None;
    }
    let rgb: Vec<u8> = img
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92)
        .write_image(&rgb, img.width, img.height, image::ExtendedColorType::Rgb8)
        .ok()?;
    small(out).map(|b| (ImageFormat::Jpeg, b))
}

/// An encoded copy: its format, its bytes and its pixel size.
type SmallCopy = (ImageFormat, Vec<u8>, (u32, u32));

/// The copy of an over-limit image the document keeps.
fn downsampled(bytes: &[u8], src: (u32, u32), dst: (u32, u32)) -> Result<SmallCopy, ImportError> {
    let format = ImageFormat::sniff(bytes).ok_or(ImportError::UnknownFormat)?;
    let mut dst = dst;
    // A copy still too large as a file (a photograph with clear parts) is
    // made smaller; a quarter of the pixels each time, so this ends soon.
    for _ in 0..6 {
        let (img, opaque) = decode_downsampled(bytes, format, src, dst)?;
        if let Some((format, data)) = encode(&img, opaque, format) {
            return Ok((format, data, dst));
        }
        dst = ((dst.0 / 2).max(1), (dst.1 / 2).max(1));
    }
    Err(ImportError::BadImage)
}

/// The reference image for `bytes`, centred on `centre` at 96 dpi (an
/// image's own resolution is often wrong; Calibrate sets the real scale,
/// #391), at half opacity so the sketch reads over it. A file past the
/// document's limits is kept as a smaller copy of the same real size
/// (#533, see [`plan`]).
///
/// # Errors
/// As [`decode`] and [`plan`].
pub fn reference_image(bytes: &[u8], centre: Vec2) -> Result<RefImage, ImportError> {
    let plan = plan(bytes)?;
    let (src_w, src_h) = plan.size;
    let (format, data, (width, height)): (_, Arc<[u8]>, _) = match plan.downsampled {
        None => {
            // Decoded once, to prove the file is whole.
            decode(bytes)?;
            let format = ImageFormat::sniff(bytes).ok_or(ImportError::UnknownFormat)?;
            (format, Arc::from(bytes), plan.size)
        }
        Some(dst) => {
            let (format, data, size) = downsampled(bytes, plan.size, dst)?;
            (format, Arc::from(data), size)
        }
    };
    let size = Vec2::new(f64::from(src_w), f64::from(src_h)) * DEFAULT_MM_PER_PX;
    let centre = if centre.x.is_finite() && centre.y.is_finite() {
        centre
    } else {
        Vec2::ZERO
    };
    // The same real size, exactly: a copy's pixels may not be quite square.
    let (mm_per_px, mm_per_px_y) = if plan.downsampled.is_some() {
        let y = size.y / f64::from(height);
        let x = size.x / f64::from(width);
        (x, (x != y).then_some(y))
    } else {
        (DEFAULT_MM_PER_PX, None)
    };
    let image = RefImage {
        format,
        width_px: width,
        height_px: height,
        data,
        placement: ImagePlacement {
            origin: centre - size * 0.5,
            mm_per_px,
            opacity: 0.5,
            rotation: 0.0,
            mm_per_px_y,
        },
        svg: None,
    };
    image
        .validate()
        .map_err(|e| ImportError::Document(e.to_string()))?;
    Ok(image)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // fixtures built in the test
mod tests {
    use super::*;

    /// A `w`×`h` PNG, encoded here so the test needs no binary fixture.
    pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A small picture with every pixel different, alpha included.
    fn picture(alpha: bool) -> image::RgbaImage {
        image::RgbaImage::from_fn(7, 5, |x, y| {
            let a = if alpha { 255 - (x * 30) as u8 } else { 255 };
            image::Rgba([(x * 36) as u8, (y * 50) as u8, ((x + y) * 20) as u8, a])
        })
    }

    /// `img` written by `image`'s own encoder for `format`.
    fn encoded(img: &image::DynamicImage, format: image::ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    /// The pixels of a converted file, through the PNG it became.
    fn converted_pixels(bytes: &[u8]) -> (Converted, image::RgbaImage) {
        let c = convert(bytes).unwrap().unwrap();
        assert!(ImageFormat::sniff(&c.png) == Some(ImageFormat::Png));
        let back = image::load_from_memory_with_format(&c.png, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        (c, back)
    }

    /// #630: BMP, TIFF, WebP and GIF become a PNG with the same pixels;
    /// PNG and JPEG are left alone.
    #[test]
    fn other_formats_become_the_same_picture_as_png() {
        let rgb = image::DynamicImage::ImageRgba8(picture(false)).to_rgb8();
        let rgba = picture(true);
        let cases: Vec<(&str, image::DynamicImage, image::ImageFormat)> = vec![
            ("BMP 24", rgb.clone().into(), image::ImageFormat::Bmp),
            ("BMP 32", rgba.clone().into(), image::ImageFormat::Bmp),
            ("TIFF", rgba.clone().into(), image::ImageFormat::Tiff),
            (
                "TIFF 16",
                image::DynamicImage::ImageRgba8(rgba.clone())
                    .to_rgba16()
                    .into(),
                image::ImageFormat::Tiff,
            ),
            ("WebP", rgba.clone().into(), image::ImageFormat::WebP),
            ("GIF", rgb.clone().into(), image::ImageFormat::Gif),
        ];
        for (what, img, format) in cases {
            let (c, back) = converted_pixels(&encoded(&img, format));
            assert!(!c.first_frame_only, "{what}");
            let want = img.to_rgba8();
            if format == image::ImageFormat::Gif {
                // A GIF has a 256-colour palette: within a step of it.
                for (a, b) in back.pixels().zip(want.pixels()) {
                    for k in 0..4 {
                        assert!(a[k].abs_diff(b[k]) <= 8, "{what}: {a:?} {b:?}");
                    }
                }
            } else {
                assert_eq!(back, want, "{what}");
            }
            // And it imports like any PNG.
            assert!(reference_image(&c.png, Vec2::ZERO).is_ok(), "{what}");
        }
        assert_eq!(convert(&png(4, 4)).unwrap(), None);
        let jpeg = encoded(&rgb.into(), image::ImageFormat::Jpeg);
        assert_eq!(convert(&jpeg).unwrap(), None);
    }

    /// A BMP written by hand: `bits` per pixel with a grey palette for 1, 4
    /// and 8, rows bottom-up unless `top_down`. Pixel (x, y) is palette
    /// index `(x + y) % colours`.
    fn bmp(bits: u16, w: u32, h: u32, top_down: bool) -> Vec<u8> {
        let colours: u32 = 1 << bits;
        let row = ((bits as u32 * w).div_ceil(32) * 4) as usize;
        let palette = colours as usize * 4;
        let offset = 14 + 40 + palette;
        let mut b = Vec::new();
        b.extend_from_slice(b"BM");
        b.extend_from_slice(&((offset + row * h as usize) as u32).to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&(offset as u32).to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&(w as i32).to_le_bytes());
        let hh = if top_down { -(h as i32) } else { h as i32 };
        b.extend_from_slice(&hh.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&bits.to_le_bytes());
        b.extend_from_slice(&[0; 24]);
        for i in 0..colours {
            let g = (i * 255 / (colours - 1)) as u8;
            b.extend_from_slice(&[g, g, g, 0]);
        }
        let rows: Vec<u32> = if top_down {
            (0..h).collect()
        } else {
            (0..h).rev().collect()
        };
        for y in rows {
            let mut bitsrow = vec![0u8; row];
            for x in 0..w {
                let v = ((x + y) % colours) as u8;
                let bit = (x * bits as u32) as usize;
                let shift = 8 - bits as usize - bit % 8;
                bitsrow[bit / 8] |= v << shift;
            }
            b.extend_from_slice(&bitsrow);
        }
        b
    }

    /// #630: 1-, 4- and 8-bit palette BMPs, bottom-up and top-down.
    #[test]
    fn palette_bmps_of_every_depth_and_row_order() {
        for bits in [1u16, 4, 8] {
            for top_down in [false, true] {
                let (_, back) = converted_pixels(&bmp(bits, 9, 3, top_down));
                let colours = 1u32 << bits;
                for (x, y, p) in back.enumerate_pixels() {
                    let i = (x + y) % colours;
                    let g = (i * 255 / (colours - 1)) as u8;
                    assert_eq!(p.0, [g, g, g, 255], "{bits} bit, top down {top_down}");
                }
            }
        }
    }

    /// #630: an 8-bit RLE BMP: a run, then an absolute run of three.
    #[test]
    fn an_rle_bmp_is_read() {
        let mut b = bmp(8, 5, 1, false);
        // Compression 1 (RLE8) and the pixel data replaced.
        b[30..34].copy_from_slice(&1u32.to_le_bytes());
        let offset = u32::from_le_bytes(b[10..14].try_into().unwrap()) as usize;
        b.truncate(offset);
        b.extend_from_slice(&[2, 9, 0, 3, 1, 2, 3, 0, 0, 0, 1]);
        let (_, back) = converted_pixels(&b);
        let grey: Vec<u8> = back.pixels().map(|p| p[0]).collect();
        assert_eq!(grey, vec![9, 9, 1, 2, 3]);
    }

    /// #630: an animated GIF keeps its first frame, and says so.
    #[test]
    fn an_animated_gif_keeps_its_first_frame() {
        use image::codecs::gif::GifEncoder;
        let red = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        let blue = image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 255, 255]));
        let mut out = Vec::new();
        {
            let mut e = GifEncoder::new(&mut out);
            e.encode_frames([image::Frame::new(red.clone()), image::Frame::new(blue)])
                .unwrap();
        }
        let (c, back) = converted_pixels(&out);
        assert!(c.first_frame_only);
        assert_eq!(back, red);
        // Imported (the CLI's and MCP's path), it says so.
        let doc = locus_doc::document::Document::new();
        let (_, warnings) = crate::reference_command_at(&doc, "a.gif", &out, Vec2::ZERO).unwrap();
        assert!(
            warnings.iter().any(|w| w.contains("first frame")),
            "{warnings:?}"
        );
    }

    /// #630: untrusted files. A header asking for a huge image is refused
    /// before anything is allocated; damage is an error, never a panic.
    #[test]
    fn huge_and_damaged_files_are_refused_cleanly() {
        let mut huge = bmp(8, 4, 4, false);
        huge[18..22].copy_from_slice(&30_000i32.to_le_bytes());
        huge[22..26].copy_from_slice(&30_000i32.to_le_bytes());
        assert!(matches!(
            convert(&huge),
            Err(ImportError::ImageTooBig { .. } | ImportError::BadImage)
        ));
        let good = bmp(8, 9, 3, false);
        for cut in [3, 20, 60, good.len() - 5] {
            assert!(convert(&good[..cut]).is_err(), "cut at {cut}");
        }
        for sig in [
            &b"BM"[..],
            b"II*\0",
            b"MM\0*",
            b"GIF89a",
            b"RIFF\0\0\0\0WEBP",
        ] {
            let mut junk = sig.to_vec();
            junk.extend(std::iter::repeat_n(0xA5, 64));
            assert!(convert(&junk).is_err(), "{sig:?}");
        }
    }

    proptest::proptest! {
        /// #630: no byte string after a known signature panics.
        #[test]
        fn convert_never_panics(
            sig in 0usize..4,
            rest in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..400),
        ) {
            let sigs: [&[u8]; 4] = [b"BM", b"II*\0", b"GIF89a", b"RIFF\0\0\0\0WEBP"];
            let mut bytes = sigs[sig].to_vec();
            bytes.extend(rest);
            let _ = convert(&bytes);
        }
    }

    #[test]
    fn decodes_a_png_and_places_it_centred() {
        let bytes = png(96, 48);
        let d = decode(&bytes).unwrap();
        assert_eq!((d.width, d.height), (96, 48));
        assert_eq!(&d.pixels[..4], &[10, 20, 30, 255]);
        let r = reference_image(&bytes, Vec2::new(100.0, 50.0)).unwrap();
        let (lo, hi) = r.rect();
        assert!(
            (hi.x - lo.x - 25.4).abs() < 1e-9,
            "96 px at 96 dpi is an inch"
        );
        assert!(((lo + hi) * 0.5 - Vec2::new(100.0, 50.0)).length() < 1e-9);
    }

    #[test]
    fn decode_fit_shrinks_to_the_texture_limit() {
        let d = decode_fit(&png(300, 100), 150).unwrap();
        assert_eq!((d.width, d.height), (150, 50));
        assert_eq!(d.pixels.len(), 150 * 50 * 4);
        let same = decode_fit(&png(30, 10), 150).unwrap();
        assert_eq!((same.width, same.height), (30, 10));
    }

    /// A `w`×`h` PNG: black left of `edge`, white right of it.
    fn edge_png(w: u32, h: u32, edge: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut info = png::Info::with_size(w, h);
        info.color_type = png::ColorType::Grayscale;
        info.bit_depth = png::BitDepth::Eight;
        let enc = png::Encoder::with_info(&mut out, info).unwrap();
        let mut writer = enc.write_header().unwrap();
        let row: Vec<u8> = (0..w).map(|x| if x < edge { 0 } else { 255 }).collect();
        let data: Vec<u8> = (0..h).flat_map(|_| row.iter().copied()).collect();
        writer.write_image_data(&data).unwrap();
        writer.finish().unwrap();
        out
    }

    /// #533: an image past the document's limits (the owner's was
    /// 9613 × 9221) is kept as a smaller copy of exactly the same real
    /// size, with its features where they were.
    #[test]
    fn a_large_image_is_kept_as_a_smaller_copy_of_the_same_size() {
        let (w, h) = (17_001, 40);
        let bytes = edge_png(w, h, 12_000);
        let plan = plan(&bytes).unwrap();
        assert_eq!(plan.size, (w, h));
        assert_eq!(plan.downsampled, Some((8192, 19)));
        let r = reference_image(&bytes, Vec2::new(5.0, -3.0)).unwrap();
        assert_eq!((r.width_px, r.height_px), (8192, 19));
        let size = r.size_mm();
        assert!((size.x - f64::from(w) * DEFAULT_MM_PER_PX).abs() < 1e-9);
        assert!((size.y - f64::from(h) * DEFAULT_MM_PER_PX).abs() < 1e-9);
        assert!((r.centre() - Vec2::new(5.0, -3.0)).length() < 1e-9);
        // The stored copy opens, and the edge is at the same place, mm.
        let d = decode(&r.data).unwrap();
        let at = d.pixels.chunks(4).position(|p| p[0] > 127).unwrap() as f64;
        let mm = at * r.placement.pixel().x;
        let want = 12_000.0 * DEFAULT_MM_PER_PX;
        assert!((mm - want).abs() <= r.placement.pixel().x, "{mm} {want}");
    }

    /// A large JPEG too.
    #[test]
    fn a_large_jpeg_is_kept_as_a_smaller_jpeg() {
        let img = image::GrayImage::from_pixel(17_000, 24, image::Luma([90]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        let r = reference_image(&out.into_inner(), Vec2::ZERO).unwrap();
        assert_eq!(r.format, ImageFormat::Jpeg);
        assert_eq!(r.width_px, 8192);
        let d = decode(&r.data).unwrap();
        assert!(d.pixels.chunks(4).all(|p| (86..=94).contains(&p[0])));
    }

    /// The owner's size keeps as much as the copy's limits allow.
    #[test]
    fn the_copy_fits_its_limits() {
        for (w, h) in [(9613, 9221), (32_768, 7000), (1, 32_768), (16_000, 16_000)] {
            let (a, b) = fit(w, h, DOWNSAMPLED_SIDE, DOWNSAMPLED_PIXELS);
            assert!(a >= 1 && b >= 1 && a <= 8192 && b <= 8192);
            assert!(u64::from(a) * u64::from(b) <= DOWNSAMPLED_PIXELS);
        }
        let (a, b) = fit(9613, 9221, DOWNSAMPLED_SIDE, DOWNSAMPLED_PIXELS);
        assert!(a > 5700 && b > 5500, "{a} × {b}");
    }

    /// #533: past the hard cap the refusal says the size, and damage is
    /// told apart from it.
    #[test]
    fn refusals_say_what_is_wrong() {
        let over = edge_png(32_769, 1, 5);
        assert_eq!(
            plan(&over).unwrap_err(),
            ImportError::ImageTooBig {
                width: 32_769,
                height: 1,
                megapixels: 256,
            }
        );
        let why = reference_image(&over, Vec2::ZERO).unwrap_err().to_string();
        assert!(why.contains("32769 × 1"), "{why}");
        let whole = edge_png(17_000, 8, 5);
        assert_eq!(
            reference_image(&whole[..whole.len() - 30], Vec2::ZERO).unwrap_err(),
            ImportError::BadImage
        );
        assert_eq!(
            plan(&vec![0u8; MAX_IMPORT_IMAGE_BYTES + 1]).unwrap_err(),
            ImportError::ImageFileTooLarge
        );
    }

    /// A large interlaced PNG can't be streamed: refused, saying why, from
    /// its header.
    #[test]
    fn a_large_interlaced_png_is_refused() {
        let mut bytes = edge_png(17_000, 4, 5);
        bytes[28] = 1; // IHDR's interlace byte
        let crc = crc(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            reference_image(&bytes, Vec2::ZERO).unwrap_err(),
            ImportError::Interlaced {
                width: 17_000,
                height: 4
            }
        );
    }

    /// PNG's CRC-32.
    fn crc(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |c, b| {
            (0..8).fold(c ^ u32::from(*b), |c, _| {
                if c & 1 == 1 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                }
            })
        })
    }

    /// Measurement for the limits (#533): a file and the largest sizes
    /// allowed. Run with `--release --ignored --nocapture`.
    #[test]
    #[ignore = "measurement"]
    fn measure_large_images() {
        let peak = || {
            std::fs::read_to_string("/proc/self/status")
                .unwrap_or_default()
                .lines()
                .find(|l| l.starts_with("VmHWM"))
                .unwrap_or_default()
                .to_owned()
        };
        let time = |what: &str, bytes: &[u8]| {
            let t = std::time::Instant::now();
            let r = reference_image(bytes, Vec2::ZERO).unwrap();
            println!(
                "{what}: {} KB in, {} × {} kept, {} KB, {:?}, {}",
                bytes.len() / 1024,
                r.width_px,
                r.height_px,
                r.data.len() / 1024,
                t.elapsed(),
                peak()
            );
        };
        if let Ok(f) = std::env::var("LOCUS_IMAGE_FILE") {
            time("file", &std::fs::read(f).unwrap());
        }
        let png = edge_png(16_000, 16_000, 9000);
        println!("made the PNG: {}", peak());
        time("png 256 MP", &png);
        let noise: Vec<u8> = (0..15_900u32 * 15_900 * 3)
            .map(|i| ((i.wrapping_mul(2_654_435_761) >> 27) + i / 47_700 % 200) as u8)
            .collect();
        let mut jpg = Vec::new();
        use image::ImageEncoder;
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 60)
            .write_image(&noise, 15_900, 15_900, image::ExtendedColorType::Rgb8)
            .unwrap();
        drop(noise);
        println!("made the JPEG: {}", peak());
        time("jpeg 253 MP", &jpg);
    }

    /// Malformed files are refused without panicking (CLAUDE.md).
    #[test]
    fn malformed_images_are_refused() {
        let good = png(8, 8);
        for bad in [
            &good[..good.len() / 2],
            &good[..12],
            b"\x89PNG\r\n\x1a\ngarbage".as_slice(),
            &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0],
            b"not an image",
        ] {
            assert!(decode(bad).is_err());
        }
        // A header claiming a huge image is refused before allocating.
        let mut huge = good.clone();
        // IHDR width and height sit at bytes 16..24.
        huge[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        huge[20..24].copy_from_slice(&100_000u32.to_be_bytes());
        assert!(decode(&huge).is_err());
    }
}
