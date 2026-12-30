// SPDX-License-Identifier: AGPL-3.0-or-later

//! PNG raster writer (#332, SPEC §8 Formats).
//!
//! Draws the same prepared [`ExportModel`] the SVG writer writes, with the
//! same paint per shape (SPEC §7, #284): a Draw object's own style, a
//! machine layer's colour and hairline. The image covers the model's bounds
//! (its `frame` when it is one layer of a per-layer export, so the files
//! line up), at a chosen resolution, on a transparent or white background.
//!
//! Strokes thinner than one pixel are drawn one pixel wide, so a profile's
//! hairline stays visible. A fixed margin of [`MARGIN_MM`] on every side
//! keeps strokes on the edge whole; it is the same for every file of a
//! per-layer export, so they still line up. Rasterised with `tiny-skia` (BSD-3-Clause), pure
//! Rust without SIMD, so the crate still builds for wasm32 (SPEC §3).
//! The image size is bounded: a huge sketch at a high resolution is refused
//! with a reason instead of allocating gigabytes (untrusted input).

use crate::exporter::{ExportError, Exported, Exporter};
use crate::pipeline::{ExportLayer, ExportModel, ExportPath, Painted, Shape};
use locus_geom::{Aabb, Vec2};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

/// Longest side, in pixels.
pub const MAX_SIDE: u32 = 20_000;
/// Most pixels in one image (100 MP, 400 MB of RGBA).
pub const MAX_PIXELS: u64 = 100_000_000;
/// Default resolution: what laser and print software expect.
pub const DEFAULT_DPI: f64 = 300.0;
const MM_PER_INCH: f64 = 25.4;
/// Blank border around the design on every side, in mm.
pub const MARGIN_MM: f64 = 1.0;
/// Canvas for a model with nothing in it, in mm.
const EMPTY_SIZE_MM: f64 = 1.0;

/// How fine the image is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Resolution {
    /// Dots per inch of the design's true size.
    Dpi(f64),
    /// The image's width in pixels; the height follows the design.
    Width(u32),
}

/// What lies behind the drawing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Background {
    #[default]
    Transparent,
    White,
}

/// The PNG export settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PngOptions {
    pub resolution: Resolution,
    pub background: Background,
}

impl Default for PngOptions {
    fn default() -> Self {
        Self {
            resolution: Resolution::Dpi(DEFAULT_DPI),
            background: Background::Transparent,
        }
    }
}

impl PngOptions {
    /// Pixels per millimetre for a design `width_mm` wide.
    fn px_per_mm(&self, width_mm: f64) -> Result<f64, ExportError> {
        let k = match self.resolution {
            Resolution::Dpi(dpi) => dpi / MM_PER_INCH,
            Resolution::Width(px) => f64::from(px) / width_mm,
        };
        if k.is_finite() && k > 0.0 {
            Ok(k)
        } else {
            Err(ExportError::Unsupported(
                "The PNG resolution must be a positive number.".to_owned(),
            ))
        }
    }

    /// The image size for a design of `w` × `h` mm, or why it is too big.
    pub fn size(&self, w: f64, h: f64) -> Result<(u32, u32), ExportError> {
        let k = self.px_per_mm(w)?;
        let side = |mm: f64| (mm * k).ceil().max(1.0);
        let (pw, ph) = (side(w), side(h));
        let max = f64::from(MAX_SIDE);
        if pw > max || ph > max || pw * ph > MAX_PIXELS as f64 {
            return Err(ExportError::Unsupported(format!(
                "A {pw:.0} × {ph:.0} px PNG is too large (at most {MAX_SIDE} px a side and {} megapixels). Lower the resolution.",
                MAX_PIXELS / 1_000_000
            )));
        }
        // In range by the checks above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok((pw as u32, ph as u32))
    }
}

/// The PNG exporter, with its settings.
#[derive(Debug, Clone, Copy, Default)]
pub struct PngExporter {
    pub options: PngOptions,
}

impl Exporter for PngExporter {
    fn id(&self) -> &str {
        "png"
    }
    fn name(&self) -> &str {
        "PNG image"
    }
    fn extension(&self) -> &str {
        "png"
    }
    fn mime(&self) -> &str {
        "image/png"
    }
    fn export(&self, model: &ExportModel) -> Result<Exported, ExportError> {
        Ok(Exported {
            bytes: to_png_model(model, &self.options)?,
            extension: "png".to_owned(),
            mime: "image/png".to_owned(),
        })
    }
}

/// Rasterise a prepared model.
///
/// # Errors
/// [`ExportError::Unsupported`] when the image would be too large or the
/// resolution isn't positive; [`ExportError::Failed`] if encoding fails.
pub fn to_png_model(model: &ExportModel, opts: &PngOptions) -> Result<Vec<u8>, ExportError> {
    // Corner-aligned dashes are drawn as paths of their own; exact ones
    // natively (#427).
    let model = &model.dashes_as_paths(true);
    // The page: half of every stroke included (#450). A raster has no
    // coordinates to keep, so the anchor doesn't matter here.
    let (min, w, h) = match model.page() {
        Some((_, b)) => (b.min, b.width(), b.height()),
        None => (Vec2::ZERO, EMPTY_SIZE_MM, EMPTY_SIZE_MM),
    };
    // A lone horizontal or vertical line has no height; keep a pixel.
    let (w, h) = (
        w.max(EMPTY_SIZE_MM * 1e-3) + 2.0 * MARGIN_MM,
        h.max(EMPTY_SIZE_MM * 1e-3) + 2.0 * MARGIN_MM,
    );
    let min = min - Vec2::new(MARGIN_MM, MARGIN_MM);
    let (pw, ph) = opts.size(w, h)?;
    let k = opts.px_per_mm(w)?;
    let mut pixmap = Pixmap::new(pw, ph)
        .ok_or_else(|| ExportError::Failed("Could not allocate the image.".to_owned()))?;
    if opts.background == Background::White {
        pixmap.fill(Color::WHITE);
    }
    paint(&mut pixmap, model, min, min.y + h, k, true)?;
    pixmap
        .encode_png()
        .map_err(|e| ExportError::Failed(format!("Could not encode the PNG: {e}")))
}

/// Draw `model`'s fills, and its strokes if `strokes`, on `pixmap`: page
/// point (`min.x`, `top`) at its top left, `k` pixels a millimetre.
fn paint(
    pixmap: &mut Pixmap,
    model: &ExportModel,
    min: Vec2,
    top: f64,
    k: f64,
    strokes: bool,
) -> Result<(), ExportError> {
    // Document mm (Y up) → image pixels (Y down, origin at the top-left).
    #[allow(clippy::cast_possible_truncation)]
    let map = |p: Vec2| ((p.x - min.x) * k, (top - p.y) * k);
    let to32 = |v: f64| {
        #[allow(clippy::cast_possible_truncation)]
        let f = v as f32;
        f
    };
    // Fills first (#451): every region fill under every stroke, even-odd so
    // the holes stay open.
    let draw_fill = |pixmap: &mut Pixmap, f: &crate::pipeline::ExportFill| {
        let mut pb = PathBuilder::new();
        for p in f.filled_paths() {
            push(&mut pb, p, &map, k, &to32);
        }
        let Some(skpath) = pb.finish() else {
            return;
        };
        // A gradient (#436): each pixel inside the region in the colour the
        // canvas would give it there.
        if let Some((g, frame)) = &f.gradient {
            let Some(mut mask) = tiny_skia::Mask::new(pixmap.width(), pixmap.height()) else {
                return;
            };
            mask.fill_path(&skpath, FillRule::EvenOdd, true, Transform::identity());
            let (w, mdata) = (pixmap.width() as usize, mask.data().to_vec());
            let pixels = pixmap.pixels_mut();
            for (i, cov) in mdata.iter().enumerate() {
                if *cov == 0 {
                    continue;
                }
                let (px, py) = ((i % w) as f64 + 0.5, (i / w) as f64 + 0.5);
                let world = Vec2::new(min.x + px / k, top - py / k);
                let (c, a) = locus_doc::gradient::paint_at(g, frame, f.opacity, world);
                let a = a * f64::from(*cov) / 255.0;
                // Source-over on premultiplied pixels.
                let dst = pixels[i];
                let over = |src: f64, d: u8| {
                    (src * a + f64::from(d) * (1.0 - a))
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                let out_a = over(255.0, dst.alpha());
                let (r, gg, b) = (
                    over(c[0], dst.red()),
                    over(c[1], dst.green()),
                    over(c[2], dst.blue()),
                );
                if let Some(p) = tiny_skia::PremultipliedColorU8::from_rgba(
                    r.min(out_a),
                    gg.min(out_a),
                    b.min(out_a),
                    out_a,
                ) {
                    pixels[i] = p;
                }
            }
            return;
        }
        let alpha = (f.opacity.clamp(0.0, 1.0) * 255.0).round();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let a = alpha as u8;
        let [r, g, b] = f.colour;
        let mut paint = Paint::default();
        paint.set_color_rgba8(r, g, b, a);
        paint.anti_alias = true;
        pixmap.fill_path(
            &skpath,
            &paint,
            FillRule::EvenOdd,
            Transform::identity(),
            None,
        );
    };
    let draw_stroke = |pixmap: &mut Pixmap,
                       layer: &ExportLayer,
                       path: &ExportPath,
                       p: &crate::pipeline::Paint,
                       at: Transform| {
        let alpha = (p.opacity.clamp(0.0, 1.0) * 255.0).round();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let a = alpha as u8;
        let [r, g, b] = p.stroke;
        let mut paint = Paint::default();
        paint.set_color_rgba8(r, g, b, a);
        paint.anti_alias = true;
        // An inside/outside stroke is filled as its outline (#428).
        if let Some(loops) = layer.outline(path) {
            let mut pb = PathBuilder::new();
            for l in &loops {
                push(&mut pb, l, &map, k, &to32);
            }
            if let Some(skpath) = pb.finish() {
                pixmap.fill_path(&skpath, &paint, FillRule::Winding, at, None);
            }
            return;
        }
        let Some(skpath) = build(path, &map, k, &to32) else {
            return;
        };
        let stroke = Stroke {
            // Thinner than a pixel would vanish: hairlines show as one pixel.
            width: to32((p.width * k).max(1.0)),
            line_cap: match p.line.cap {
                locus_doc::Cap::Butt => LineCap::Butt,
                locus_doc::Cap::Round => LineCap::Round,
                locus_doc::Cap::Square => LineCap::Square,
            },
            line_join: match p.line.join {
                locus_doc::Join::Round => LineJoin::Round,
                locus_doc::Join::Bevel => LineJoin::Bevel,
                locus_doc::Join::Miter { .. } => LineJoin::Miter,
            },
            miter_limit: match p.line.join {
                locus_doc::Join::Miter { limit } => to32(limit),
                _ => 4.0,
            },
            // Dashes (#427), in pixels.
            dash: p.line.dash.and_then(|d| {
                tiny_skia::StrokeDash::new(
                    d.pattern().iter().map(|v| to32(v * k)).collect(),
                    to32(d.phase * k),
                )
            }),
        };
        pixmap.stroke_path(&skpath, &paint, &stroke, at, None);
    };
    // Strokes that merge (#619): drawn opaque on a picture of their own, no
    // larger than they reach, then faded together.
    let draw_merged = |pixmap: &mut Pixmap,
                       layer: &ExportLayer,
                       opacity: f64,
                       paths: &[(&ExportPath, crate::pipeline::Paint)]|
     -> Result<(), ExportError> {
        let Some(reach) = paths
            .iter()
            .filter_map(|(p, _)| layer.drawn_box(p))
            .reduce(Aabb::union)
        else {
            return Ok(());
        };
        // Two pixels more, for hairlines and soft edges.
        let ((x0, y1), (x1, y0)) = (map(reach.min), map(reach.max));
        let side = |v: f64, max: u32| v.clamp(0.0, f64::from(max));
        let (x0, x1) = (
            side((x0 - 2.0).floor(), pixmap.width()),
            side((x1 + 2.0).ceil(), pixmap.width()),
        );
        let (y0, y1) = (
            side((y0 - 2.0).floor(), pixmap.height()),
            side((y1 + 2.0).ceil(), pixmap.height()),
        );
        if x1 <= x0 || y1 <= y0 {
            return Ok(());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let mut group = Pixmap::new((x1 - x0) as u32, (y1 - y0) as u32)
            .ok_or_else(|| ExportError::Failed("Could not allocate the image.".to_owned()))?;
        let at = Transform::from_translate(to32(-x0), to32(-y0));
        for (p, paint) in paths {
            draw_stroke(&mut group, layer, p, paint, at);
        }
        #[allow(clippy::cast_possible_truncation)]
        let place = (x0 as i32, y0 as i32);
        pixmap.draw_pixmap(
            place.0,
            place.1,
            group.as_ref(),
            &tiny_skia::PixmapPaint {
                opacity: to32(opacity.clamp(0.0, 1.0)),
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
        Ok(())
    };
    let draw_strokes = |pixmap: &mut Pixmap, layer: &ExportLayer| -> Result<(), ExportError> {
        for painted in layer.painted() {
            match &painted {
                Painted::One(p, paint) => {
                    draw_stroke(pixmap, layer, p, paint, Transform::identity());
                }
                Painted::Merged { opacity, paths } => {
                    draw_merged(pixmap, layer, *opacity, paths)?;
                }
            }
        }
        Ok(())
    };
    // A blended layer (#459) is drawn on its own and combined as a whole;
    // its fills and its strokes are a group each, as fills stay under every
    // stroke.
    let combine = |pixmap: &mut Pixmap,
                   l: &ExportLayer,
                   draw: &dyn Fn(&mut Pixmap) -> Result<(), ExportError>|
     -> Result<(), ExportError> {
        if !l.blended() {
            return draw(pixmap);
        }
        let mut group = Pixmap::new(pixmap.width(), pixmap.height())
            .ok_or_else(|| ExportError::Failed("Could not allocate the image.".to_owned()))?;
        draw(&mut group)?;
        composite(pixmap, &group, l.blend, l.opacity);
        Ok(())
    };
    for band in model.bands() {
        let mut rest = &band.fills[..];
        while let Some(first) = rest.first() {
            let n = rest.iter().take_while(|f| f.layer == first.layer).count();
            let (mine, after) = rest.split_at(n);
            rest = after;
            let draw = |p: &mut Pixmap| {
                mine.iter().for_each(|f| draw_fill(p, f));
                Ok(())
            };
            match model.layers.iter().find(|l| l.id == first.layer) {
                Some(l) => combine(pixmap, l, &draw)?,
                None => draw(pixmap)?,
            }
        }
        for layer in band.layers.iter().filter(|_| strokes) {
            combine(pixmap, layer, &|p| draw_strokes(p, layer))?;
        }
    }
    Ok(())
}

/// The part of `model` between page points `lo` (bottom left) and `hi` (top
/// right) as premultiplied RGBA8, `size` pixels: the canvas's layer blending
/// preview (#459, #565), by the code that writes a PNG. `None` when it can't
/// be drawn (nothing to show, or no memory for it).
#[must_use]
pub fn view(
    model: &ExportModel,
    lo: Vec2,
    hi: Vec2,
    size: (u32, u32),
    strokes: bool,
) -> Option<Vec<u8>> {
    let k = f64::from(size.0) / (hi.x - lo.x);
    if !(k.is_finite() && k > 0.0) || size.0 > MAX_SIDE || size.1 > MAX_SIDE {
        return None;
    }
    let mut pixmap = Pixmap::new(size.0, size.1)?;
    let model = &model.dashes_as_paths(true);
    paint(&mut pixmap, model, lo, hi.y, k, strokes).ok()?;
    Some(pixmap.take())
}

/// `data`, premultiplied RGBA8 of `size` pixels, as a PNG file: for
/// pictures made elsewhere (the GPU blending check, #565).
#[must_use]
pub fn encode_premultiplied(data: &[u8], size: (u32, u32)) -> Option<Vec<u8>> {
    let size = tiny_skia::IntSize::from_wh(size.0, size.1)?;
    Pixmap::from_vec(data.to_vec(), size)?.encode_png().ok()
}

/// Combine a blended layer's picture `src` onto `dst` in `mode` at
/// `opacity` (#459): the W3C compositing formulas, source-over.
///
/// tiny-skia (0.11.4, and still 0.12.0) gets the four non-separable modes
/// wrong by up to 154 of 255 (#614, ADR 0021): its `clip_color` tests the
/// largest channel where the formula tests the smallest. Those four are
/// done here, pixel by pixel; the others are tiny-skia's.
pub(crate) fn composite(dst: &mut Pixmap, src: &Pixmap, mode: locus_doc::BlendMode, opacity: f64) {
    use locus_doc::BlendMode as M;
    #[allow(clippy::cast_possible_truncation)]
    let opacity = opacity.clamp(0.0, 1.0) as f32;
    if matches!(mode, M::Hue | M::Saturation | M::Color | M::Luminosity) {
        for (d, s) in dst
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.data().as_chunks::<4>().0)
        {
            if s[3] != 0 {
                non_separable(d, s, mode, opacity);
            }
        }
        return;
    }
    dst.draw_pixmap(
        0,
        0,
        src.as_ref(),
        &tiny_skia::PixmapPaint {
            opacity,
            blend_mode: skia_mode(mode),
            quality: tiny_skia::FilterQuality::Nearest,
        },
        Transform::identity(),
        None,
    );
}

/// Lightness of a colour, as the W3C formulas weigh it.
fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

/// `c` with lightness `l`, brought back into range towards its own
/// lightness (W3C `SetLum` and `ClipColor`).
fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    let l = lum(c);
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    let c = if n < 0.0 {
        c.map(|v| l + (v - l) * l / (l - n))
    } else {
        c
    };
    if x > 1.0 {
        c.map(|v| l + (v - l) * (1.0 - l) / (x - l))
    } else {
        c
    }
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

/// `c` with saturation `s` (W3C `SetSat`).
fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    c.map(|v| if x > n { (v - n) * s / (x - n) } else { 0.0 })
}

/// Source pixel `s` over backdrop pixel `d` (both premultiplied RGBA8) in
/// one of the four non-separable modes, the source at `opacity`.
fn non_separable(d: &mut [u8; 4], s: &[u8; 4], mode: locus_doc::BlendMode, opacity: f32) {
    use locus_doc::BlendMode as M;
    let colour = |p: &[u8; 4]| {
        let a = f32::from(p[3]);
        if a == 0.0 {
            [0.0; 3]
        } else {
            [0, 1, 2].map(|k| f32::from(p[k]) / a)
        }
    };
    let (cb, cs) = (colour(d), colour(s));
    let ab = f32::from(d[3]) / 255.0;
    let as_ = f32::from(s[3]) / 255.0 * opacity;
    let mixed = match mode {
        M::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        M::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        M::Color => set_lum(cs, lum(cb)),
        _ => set_lum(cb, lum(cs)),
    };
    let a = as_ + ab - as_ * ab;
    let byte = |v: f32, most: f32| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let b = (v * 255.0).round().clamp(0.0, most) as u8;
        b
    };
    let out_a = byte(a, 255.0);
    for k in 0..3 {
        let v = as_ * (1.0 - ab) * cs[k] + as_ * ab * mixed[k] + (1.0 - as_) * ab * cb[k];
        // Premultiplied: no channel above the alpha.
        d[k] = byte(v, f32::from(out_a));
    }
    d[3] = out_a;
}

fn skia_mode(m: locus_doc::BlendMode) -> tiny_skia::BlendMode {
    use locus_doc::BlendMode as M;
    use tiny_skia::BlendMode as S;
    match m {
        M::Normal => S::SourceOver,
        M::Multiply => S::Multiply,
        M::Screen => S::Screen,
        M::Overlay => S::Overlay,
        M::Darken => S::Darken,
        M::Lighten => S::Lighten,
        M::Difference => S::Difference,
        M::Exclusion => S::Exclusion,
        M::Hue => S::Hue,
        M::Saturation => S::Saturation,
        M::Color => S::Color,
        M::Luminosity => S::Luminosity,
    }
}

/// One export path as a tiny-skia path in pixels; `None` if empty.
fn build(
    path: &crate::pipeline::ExportPath,
    map: &impl Fn(Vec2) -> (f64, f64),
    k: f64,
    to32: &impl Fn(f64) -> f32,
) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    push(&mut pb, path, map, k, to32);
    pb.finish()
}

/// Append one export path to `pb` as a sub-path, in pixels (a region fill
/// is its outer loop and holes in one path, #451).
fn push(
    pb: &mut PathBuilder,
    path: &crate::pipeline::ExportPath,
    map: &impl Fn(Vec2) -> (f64, f64),
    k: f64,
    to32: &impl Fn(f64) -> f32,
) {
    let pt = |p: Vec2| {
        let (x, y) = map(p);
        (to32(x), to32(y))
    };
    if let [seg] = path.segs.as_slice()
        && let Shape::Circle(c) = seg.shape
    {
        let (x, y) = pt(c.center);
        pb.push_circle(x, y, to32(c.radius * k));
        return;
    }
    let (x, y) = pt(path.start());
    pb.move_to(x, y);
    for s in &path.segs {
        match s.shape {
            Shape::Line(_) => {
                let (x, y) = pt(s.end());
                pb.line_to(x, y);
            }
            Shape::Arc(a) => {
                // Flattened finely enough that no pixel shows a facet: the
                // chord error stays under a tenth of a pixel.
                let r = a.radius();
                let sweep = a.sweep();
                let tol_mm = 0.1 / k;
                let step = if r > tol_mm {
                    2.0 * (1.0 - tol_mm / r).clamp(-1.0, 1.0).acos()
                } else {
                    sweep
                };
                let n = (sweep / step.max(1e-3)).ceil().clamp(1.0, 4096.0);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let n = n as usize;
                let a0 = a.start_angle();
                for i in 1..=n {
                    // In travel order: a reversed segment runs end to start.
                    #[allow(clippy::cast_precision_loss)]
                    let t = i as f64 / n as f64;
                    let t = if s.reversed { 1.0 - t } else { t };
                    let p = a.center + Vec2::from_angle(a0 + sweep * t) * r;
                    let (x, y) = pt(p);
                    pb.line_to(x, y);
                }
            }
            Shape::Cubic(c) => {
                let (c1, c2) = if s.reversed {
                    (c.c1, c.c0)
                } else {
                    (c.c0, c.c1)
                };
                let (x1, y1) = pt(c1);
                let (x2, y2) = pt(c2);
                let (x, y) = pt(s.end());
                pb.cubic_to(x1, y1, x2, y2, x, y);
            }
            Shape::Circle(c) => {
                let (x, y) = pt(c.center);
                pb.push_circle(x, y, to32(c.radius * k));
            }
        }
    }
    if path.closed {
        pb.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::testutil::{layer, rect};
    use locus_doc::{EntityId, OperationKind};

    /// A 10 × 10 mm cut square at the origin, black hairline.
    fn square() -> ExportModel {
        ExportModel {
            layers: vec![layer(OperationKind::Cut, rect(1, 0.0, 0.0, 10.0, 10.0))],
            ..Default::default()
        }
    }

    /// The W3C compositing formulas (Compositing and Blending Level 1,
    /// §10), in f64: source `s` over backdrop `d`, both premultiplied
    /// RGBA8, the source at `o`. Returns premultiplied RGBA in 0..=1.
    fn reference(d: [u8; 4], s: [u8; 4], mode: locus_doc::BlendMode, o: f64) -> [f64; 4] {
        use locus_doc::BlendMode as M;
        let un = |p: [u8; 4], k: usize| {
            if p[3] == 0 {
                0.0
            } else {
                f64::from(p[k]) / f64::from(p[3])
            }
        };
        let (ab, as_) = (f64::from(d[3]) / 255.0, f64::from(s[3]) / 255.0 * o);
        let cb = [un(d, 0), un(d, 1), un(d, 2)];
        let cs = [un(s, 0), un(s, 1), un(s, 2)];
        let lum = |c: [f64; 3]| 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
        let min = |c: [f64; 3]| c[0].min(c[1]).min(c[2]);
        let max = |c: [f64; 3]| c[0].max(c[1]).max(c[2]);
        let set_lum = |c: [f64; 3], l: f64| {
            let dl = l - lum(c);
            let mut c = c.map(|v| v + dl);
            let (l, n, x) = (lum(c), min(c), max(c));
            if n < 0.0 {
                c = c.map(|v| l + (v - l) * l / (l - n));
            }
            if x > 1.0 {
                c = c.map(|v| l + (v - l) * (1.0 - l) / (x - l));
            }
            c
        };
        let sat = |c: [f64; 3]| max(c) - min(c);
        let set_sat = |c: [f64; 3], s: f64| {
            let (n, x) = (min(c), max(c));
            c.map(|v| if x > n { (v - n) * s / (x - n) } else { 0.0 })
        };
        let each = |f: &dyn Fn(f64, f64) -> f64| [0, 1, 2].map(|k| f(cb[k], cs[k]));
        let mixed = match mode {
            M::Normal => cs,
            M::Multiply => each(&|b, s| b * s),
            M::Screen => each(&|b, s| b + s - b * s),
            M::Overlay => each(&|b, s| {
                if b <= 0.5 {
                    2.0 * b * s
                } else {
                    let t = 2.0 * b - 1.0;
                    s + t - s * t
                }
            }),
            M::Darken => each(&f64::min),
            M::Lighten => each(&f64::max),
            M::Difference => each(&|b, s| (b - s).abs()),
            M::Exclusion => each(&|b, s| b + s - 2.0 * b * s),
            M::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
            M::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
            M::Color => set_lum(cs, lum(cb)),
            M::Luminosity => set_lum(cb, lum(cs)),
        };
        let out =
            |k: usize| as_ * (1.0 - ab) * cs[k] + as_ * ab * mixed[k] + (1.0 - as_) * ab * cb[k];
        [out(0), out(1), out(2), as_ + ab - as_ * ab]
    }

    /// `n` premultiplied pixels from a fixed sequence, at alpha `alpha(i)`.
    fn pixels(seed: u32, n: u32, alpha: impl Fn(u32) -> u8) -> Pixmap {
        let mut p = Pixmap::new(n, 1).unwrap();
        let mut x = seed;
        for (i, px) in p.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let a = alpha(u32::try_from(i).unwrap());
            for c in &mut px[..3] {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let v = (x >> 24) & 255;
                *c = u8::try_from(v * u32::from(a) / 255).unwrap();
            }
            px[3] = a;
        }
        p
    }

    /// Every blend mode matches the W3C formulas within 1 of 255 (#614):
    /// tiny-skia 0.11.4 (and 0.12.0) gets Hue, Saturation, Color and
    /// Luminosity wrong by up to 154. The Raster preview draws with this
    /// code, and the GPU prototype matched the formulas (ADR 0021), so all
    /// three agree.
    #[test]
    fn every_blend_mode_matches_the_w3c_formulas() {
        let n = 4096;
        let cases = [
            (pixels(1, n, |_| 255), pixels(7, n, |_| 255), 1.0),
            (
                pixels(3, n, |i| (i % 256) as u8),
                pixels(11, n, |i| ((i * 7) % 256) as u8),
                1.0,
            ),
            (
                pixels(5, n, |_| 255),
                pixels(13, n, |i| ((i * 3) % 256) as u8),
                0.6,
            ),
        ];
        let mut worst = Vec::new();
        for mode in locus_doc::BlendMode::ALL {
            let mut err = 0.0_f64;
            for (d, s, o) in &cases {
                let mut out = d.clone();
                composite(&mut out, s, mode, *o);
                let px = |p: &Pixmap, i: usize| -> [u8; 4] {
                    p.data()[i * 4..i * 4 + 4].try_into().unwrap()
                };
                for i in 0..n as usize {
                    let want = reference(px(d, i), px(s, i), mode, *o);
                    let got = px(&out, i);
                    for k in 0..4 {
                        err = err.max((f64::from(got[k]) - want[k] * 255.0).abs());
                    }
                }
            }
            if err > 1.0 {
                worst.push(format!("{}: {err:.1}", mode.name()));
            }
        }
        assert!(worst.is_empty(), "off by more than 1 of 255: {worst:?}");
    }

    fn decode(bytes: &[u8]) -> Pixmap {
        Pixmap::decode_png(bytes).unwrap()
    }

    fn opts(resolution: Resolution, background: Background) -> PngOptions {
        PngOptions {
            resolution,
            background,
        }
    }

    #[test]
    fn size_follows_the_dpi_or_the_pixel_width() {
        // 10 mm + the 0.1 mm hairline (#450) + 1 mm margin each side =
        // 12.1 mm; at 254 DPI that is just over 121 px, rounded up to 122.
        let png =
            to_png_model(&square(), &opts(Resolution::Dpi(254.0), Background::White)).unwrap();
        let img = decode(&png);
        assert_eq!((img.width(), img.height()), (122, 122));
        let png =
            to_png_model(&square(), &opts(Resolution::Width(600), Background::White)).unwrap();
        let img = decode(&png);
        assert_eq!((img.width(), img.height()), (600, 600));
    }

    #[test]
    fn background_is_transparent_or_white_and_the_outline_is_drawn() {
        let o = opts(Resolution::Dpi(254.0), Background::Transparent);
        let img = decode(&to_png_model(&square(), &o).unwrap());
        // A corner is in the margin: nothing there.
        assert_eq!(img.pixel(1, 1).unwrap().alpha(), 0);
        // The bottom edge of the square (y = 0 mm) is 1 mm above the image's
        // bottom, at y = 110 px: a one-pixel hairline on a pixel boundary,
        // so rows 109 and 110 share it. Black, at full strength together.
        let (a, b) = (img.pixel(60, 109).unwrap(), img.pixel(60, 110).unwrap());
        assert!(
            u16::from(a.alpha()) + u16::from(b.alpha()) > 200,
            "{a:?} {b:?}"
        );
        assert!(a.red() < 32 && b.red() < 32);
        let o = opts(Resolution::Dpi(254.0), Background::White);
        let img = decode(&to_png_model(&square(), &o).unwrap());
        let corner = img.pixel(1, 1).unwrap();
        assert_eq!(
            (corner.red(), corner.green(), corner.blue(), corner.alpha()),
            (255, 255, 255, 255)
        );
        // Inside the square stays background: no fill on a cut layer.
        assert_eq!(img.pixel(60, 60).unwrap().red(), 255);
    }

    /// #692: a circle's outside stroke exports as a ring; it used to be a
    /// filled disc.
    #[test]
    fn a_circles_outside_stroke_is_a_ring() {
        use crate::pipeline::{ExportLayer, ExportPath, PathSeg};
        use locus_doc::style::Style;
        use locus_geom::Circle;
        let id = EntityId::new(1);
        let mut l = ExportLayer::new(
            locus_doc::LayerId::new(1),
            "Draw".into(),
            [0, 0, 0],
            locus_doc::Operation::Draw,
        );
        l.paths.push(ExportPath {
            segs: vec![PathSeg {
                entity: id,
                shape: Shape::Circle(Circle {
                    center: Vec2::new(0.0, 0.0),
                    radius: 10.0,
                }),
                reversed: false,
            }],
            closed: true,
            paint: None,
        });
        let mut style = Style {
            width: 4.0,
            ..Style::default()
        };
        style.line.align = locus_stroke::Align::Outside;
        l.styles.insert(id, style);
        let model = ExportModel {
            layers: vec![l],
            ..Default::default()
        };
        // 10 px a mm: the ring spans 10 to 14 mm from the centre.
        let o = opts(Resolution::Dpi(254.0), Background::Transparent);
        let img = decode(&to_png_model(&model, &o).unwrap());
        let (cx, cy) = (img.width() / 2, img.height() / 2);
        assert_eq!(img.pixel(cx, cy).unwrap().alpha(), 0, "the middle is empty");
        assert_eq!(
            img.pixel(cx + 50, cy).unwrap().alpha(),
            0,
            "inside the circle"
        );
        assert_eq!(img.pixel(cx + 120, cy).unwrap().alpha(), 255, "on the ring");
    }

    #[test]
    fn oversized_or_invalid_resolutions_are_refused_not_allocated() {
        let huge = opts(Resolution::Dpi(1.0e6), Background::White);
        assert!(matches!(
            to_png_model(&square(), &huge),
            Err(ExportError::Unsupported(_))
        ));
        for bad in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            let o = opts(Resolution::Dpi(bad), Background::White);
            assert!(to_png_model(&square(), &o).is_err(), "{bad}");
        }
        let o = opts(Resolution::Width(0), Background::White);
        assert!(to_png_model(&square(), &o).is_err());
        assert!(
            opts(Resolution::Width(MAX_SIDE + 1), Background::White)
                .size(10.0, 10.0)
                .is_err()
        );
    }

    #[test]
    fn an_empty_model_still_makes_a_valid_image() {
        let png = to_png_model(&ExportModel::default(), &PngOptions::default()).unwrap();
        let img = decode(&png);
        assert!(img.width() >= 1 && img.height() >= 1);
    }

    /// Per-layer files (#291) share the whole design's frame, so they line
    /// up: same size whatever each layer holds.
    #[test]
    fn per_layer_pngs_share_one_canvas() {
        let mut m = square();
        let mut small = layer(OperationKind::Score, rect(10, 2.0, 2.0, 4.0, 4.0));
        small.id = locus_doc::LayerId::new(2);
        m.layers.push(small);
        let files = crate::split_layers(&m);
        assert_eq!(files.len(), 2);
        let o = opts(Resolution::Dpi(254.0), Background::Transparent);
        let sizes: Vec<(u32, u32)> = files
            .iter()
            .map(|f| {
                let img = decode(&to_png_model(&f.model, &o).unwrap());
                (img.width(), img.height())
            })
            .collect();
        assert_eq!(sizes, [(122, 122), (122, 122)]);
    }

    #[test]
    fn a_selection_exports_only_its_geometry() {
        let mut m = square();
        m.layers[0]
            .paths
            .extend(crate::pipeline::chain(rect(10, 20.0, 0.0, 30.0, 5.0)));
        let keep = (10..14).map(EntityId::new).collect();
        let only = m.only(&keep);
        let segs: usize = only
            .layers
            .iter()
            .flat_map(|l| &l.paths)
            .map(|p| p.segs.len())
            .sum();
        assert_eq!(segs, 4);
        let b = only.bounds().unwrap();
        assert!((b.width() - 10.0).abs() < 1e-9 && (b.height() - 5.0).abs() < 1e-9);
        let o = opts(Resolution::Dpi(254.0), Background::White);
        let img = decode(&to_png_model(&only, &o).unwrap());
        assert_eq!((img.width(), img.height()), (122, 71));
    }

    #[test]
    fn the_registry_offers_png() {
        let r = crate::Registry::builtin();
        let png = r.get("png").unwrap().export(&square()).unwrap();
        assert_eq!(
            (png.extension.as_str(), png.mime.as_str()),
            ("png", "image/png")
        );
        assert_eq!(&png.bytes[..8], b"\x89PNG\r\n\x1a\n");
    }
}
