// SPDX-License-Identifier: AGPL-3.0-or-later

//! An SVG as a reference **picture** (#673): drawn once, at import, into a
//! PNG reference image (`locus_doc::image`), so it behaves exactly as the
//! other reference images: under the sketch, never exported, traceable,
//! calibratable. This is not SVG as geometry ([`crate::import_svg`]).
//!
//! The file is untrusted (CLAUDE.md, SPEC §8): it is parsed with a node
//! limit and no external DTD, its nesting and how far its `<use>`s expand
//! are bounded before anything is drawn, and nothing is fetched: images it
//! points at (files or embedded) are not loaded and there are no fonts, so
//! it can't read the disk, the network or the system. The picture's size is
//! capped, so drawing time and memory are too.

use std::collections::HashMap;
use std::sync::Arc;

use locus_doc::image::{
    DEFAULT_MM_PER_PX, ImageFormat, ImagePlacement, MAX_IMAGE_BYTES, MAX_SVG_BYTES, RefImage,
};
use locus_geom::Vec2;
use resvg::{tiny_skia, usvg};
use roxmltree::{Document, Node, ParsingOptions};

use crate::{ImportError, MAX_DEPTH, MAX_INPUT_BYTES};

/// A parsed, checked SVG ([`sharp_source`]), ready to re-draw.
pub use resvg::usvg::Tree as SvgTree;

/// How sharp the picture is: pixels per millimetre of its real size. 20
/// (about 500 dpi) keeps thin lines crisp at the zooms tracing uses.
pub const PX_PER_MM: f64 = 20.0;
/// Largest side of the picture, pixels: the texture side every GPU takes.
pub const MAX_SIDE: u32 = 8192;
/// Most pixels in the picture (32 MP), which bounds drawing time too.
pub const MAX_PIXELS: u64 = 32_000_000;
/// Most XML nodes read, as the geometry importer.
const MAX_NODES: u32 = 1_000_000;
/// Most elements once every `<use>` is expanded: a file of nested `<use>`s
/// can otherwise ask for billions.
const MAX_EXPANDED: u64 = 1_000_000;
/// Largest real size taken, mm (10 m a side); larger is a broken size.
const MAX_SIZE_MM: f64 = 10_000.0;

/// The reference image an SVG draws as, centred on `centre` at its own
/// real size, plus plain-English notes on what isn't shown.
///
/// # Errors
/// [`ImportError::TooLarge`] past the input limit, [`ImportError::BadSvg`]
/// for a file that isn't SVG, is too deeply nested or expands too far,
/// [`ImportError::Empty`] when it has no size, [`ImportError::Document`]
/// if the picture can't be kept.
pub fn reference_image(bytes: &[u8], centre: Vec2) -> Result<(RefImage, Vec<String>), ImportError> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(ImportError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ImportError::BadSvg)?;
    let (tree, mut warnings) = parse(text)?;
    let size = tree.size();
    // usvg measures in CSS pixels, 96 to the inch.
    let mm = Vec2::new(f64::from(size.width()), f64::from(size.height())) * DEFAULT_MM_PER_PX;
    if !(mm.x.is_finite() && mm.y.is_finite() && mm.x > 0.0 && mm.y > 0.0) {
        return Err(ImportError::Empty);
    }
    if mm.x > MAX_SIZE_MM || mm.y > MAX_SIZE_MM {
        return Err(ImportError::BadSvg);
    }
    let (w, h) = pixel_size(mm);
    let data = draw(&tree, w, h)?;
    let centre = if centre.x.is_finite() && centre.y.is_finite() {
        centre
    } else {
        Vec2::ZERO
    };
    let image = RefImage {
        format: ImageFormat::Png,
        width_px: w,
        height_px: h,
        data,
        placement: ImagePlacement {
            origin: centre - mm * 0.5,
            mm_per_px: mm.x / f64::from(w),
            // Each side is its own exact size: rounding to whole pixels
            // leaves the pixels very slightly off square.
            mm_per_px_y: Some(mm.y / f64::from(h))
                .filter(|y| (y - mm.x / f64::from(w)).abs() > 1e-12),
            opacity: 0.5,
            rotation: 0.0,
        },
        // Kept to re-draw it sharp when zoomed in (#682), within the cap.
        svg: (text.len() <= MAX_SVG_BYTES).then(|| Arc::from(text)),
    };
    if image.svg.is_none() {
        warnings.push(NOT_SHARP.to_owned());
    }
    image
        .validate()
        .map_err(|e| ImportError::Document(e.to_string()))?;
    Ok((image, warnings))
}

/// The note for a picture that shows at normal quality only (#682).
pub const NOT_SHARP: &str =
    "This picture couldn't be kept sharp and will show at normal quality.";

/// `text` checked and parsed, with what it leaves out (see [`notes`]).
fn parse(text: &str) -> Result<(usvg::Tree, Vec<String>), ImportError> {
    let doc = Document::parse_with_options(
        text,
        ParsingOptions {
            // Affinity and others write a DOCTYPE; roxmltree never loads
            // an external subset, only internal entities, with a limit.
            allow_dtd: true,
            nodes_limit: MAX_NODES,
            ..ParsingOptions::default()
        },
    )
    .map_err(|_| ImportError::BadSvg)?;
    if doc.root_element().tag_name().name() != "svg" {
        return Err(ImportError::BadSvg);
    }
    check_bounds(&doc)?;
    let warnings = notes(&doc);
    let tree = usvg::Tree::from_xmltree(&doc, &options()).map_err(|_| ImportError::BadSvg)?;
    Ok((tree, warnings))
}

/// A picture's kept SVG (#682), parsed under every #673 check to re-draw
/// it: a `.locus` file is untrusted, so its SVG is checked again on open.
///
/// # Errors
/// [`ImportError::TooLarge`] past [`MAX_SVG_BYTES`], [`ImportError::BadSvg`]
/// as [`reference_image`] refuses it.
pub fn sharp_source(svg: &str) -> Result<usvg::Tree, ImportError> {
    if svg.len() > MAX_SVG_BYTES {
        return Err(ImportError::TooLarge);
    }
    Ok(parse(svg)?.0)
}

/// The part of `tree` from `(u0, v0)` to `(u1, v1)` (fractions of its
/// width and height, v down) drawn into `w`×`h` pixels, straight-alpha
/// RGBA, for a sharp re-draw at the zoom on screen (#682). `None` past
/// [`MAX_PIXELS`] or for an empty part.
#[must_use]
pub fn draw_part(tree: &usvg::Tree, uv: [f32; 4], w: u32, h: u32) -> Option<Vec<u8>> {
    let [u0, v0, u1, v1] = uv;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS || !(u1 > u0 && v1 > v0) {
        return None;
    }
    let size = tree.size();
    let (sw, sh) = ((u1 - u0) * size.width(), (v1 - v0) * size.height());
    let (kx, ky) = (w as f32 / sw, h as f32 / sh);
    if !(kx.is_finite() && ky.is_finite()) {
        return None;
    }
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    let t = tiny_skia::Transform::from_row(
        kx,
        0.0,
        0.0,
        ky,
        -u0 * size.width() * kx,
        -v0 * size.height() * ky,
    );
    resvg::render(tree, t, &mut pixmap.as_mut());
    Some(rgba(&pixmap))
}

/// A premultiplied pixmap as straight-alpha RGBA.
fn rgba(pixmap: &tiny_skia::Pixmap) -> Vec<u8> {
    pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}

/// Parsing options that read nothing but the file: no images it points at
/// (a file path would be read from disk), no fonts.
fn options() -> usvg::Options<'static> {
    usvg::Options {
        resources_dir: None,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    }
}

/// Refuses a file nested deeper than [`MAX_DEPTH`], or whose `<use>`s
/// would expand past [`MAX_EXPANDED`] elements (or refer in a loop).
fn check_bounds(doc: &Document) -> Result<(), ImportError> {
    let mut ids: HashMap<&str, Node> = HashMap::new();
    for n in doc.descendants().filter(Node::is_element) {
        if n.ancestors().filter(Node::is_element).count() > MAX_DEPTH {
            return Err(ImportError::BadSvg);
        }
        if let Some(id) = n.attribute("id") {
            ids.entry(id).or_insert(n);
        }
    }
    let mut sizes = HashMap::new();
    let total = expanded(doc.root_element(), &ids, &mut sizes, 0)?;
    if total > MAX_EXPANDED {
        return Err(ImportError::BadSvg);
    }
    Ok(())
}

/// Elements under `n` with every `<use>` replaced by what it refers to,
/// memoised by node; past [`MAX_EXPANDED`] or in a loop it is an error.
fn expanded<'a>(
    n: Node<'a, '_>,
    ids: &HashMap<&str, Node<'a, '_>>,
    sizes: &mut HashMap<roxmltree::NodeId, Option<u64>>,
    depth: usize,
) -> Result<u64, ImportError> {
    match sizes.get(&n.id()) {
        Some(Some(s)) => return Ok(*s),
        // Still being counted: a `<use>` refers back into itself.
        Some(None) => return Err(ImportError::BadSvg),
        None => {}
    }
    // A chain of `<use>`s is followed this deep at most.
    if depth > MAX_DEPTH * 4 {
        return Err(ImportError::BadSvg);
    }
    sizes.insert(n.id(), None);
    let mut total: u64 = 1;
    for c in n.children().filter(Node::is_element) {
        total = total.saturating_add(expanded(c, ids, sizes, depth + 1)?);
    }
    if n.tag_name().name() == "use"
        && let Some(target) = href(n)
            .and_then(|h| h.strip_prefix('#'))
            .and_then(|id| ids.get(id))
    {
        total = total.saturating_add(expanded(*target, ids, sizes, depth + 1)?);
    }
    if total > MAX_EXPANDED {
        return Err(ImportError::BadSvg);
    }
    sizes.insert(n.id(), Some(total));
    Ok(total)
}

/// An element's `href` or `xlink:href`.
fn href<'a>(n: Node<'a, '_>) -> Option<&'a str> {
    n.attribute("href")
        .or_else(|| n.attribute(("http://www.w3.org/1999/xlink", "href")))
}

/// What the picture leaves out, for the user.
fn notes(doc: &Document) -> Vec<String> {
    let has = |name: &str| {
        doc.descendants()
            .any(|n| n.is_element() && n.tag_name().name() == name)
    };
    let mut out = Vec::new();
    if has("text") {
        out.push("Text in this SVG isn't shown. Convert text to outlines first.".to_owned());
    }
    if has("image") {
        out.push(
            "Pictures inside this SVG aren't shown. Import them as reference images of their own."
                .to_owned(),
        );
    }
    out
}

/// The picture's pixel size for `mm`: [`PX_PER_MM`], within [`MAX_SIDE`]
/// and [`MAX_PIXELS`], at least one pixel a side.
fn pixel_size(mm: Vec2) -> (u32, u32) {
    let (w, h) = (mm.x * PX_PER_MM, mm.y * PX_PER_MM);
    #[allow(clippy::cast_precision_loss)]
    let by_area = (MAX_PIXELS as f64 / (w * h)).sqrt();
    let k = by_area.min(f64::from(MAX_SIDE) / w.max(h)).min(1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let px = |v: f64| ((v * k).round() as u32).clamp(1, MAX_SIDE);
    (px(w), px(h))
}

/// `tree` drawn to fill `w`×`h` and kept as a PNG, halved until it fits
/// [`MAX_IMAGE_BYTES`] (a picture of noise compresses badly).
fn draw(tree: &usvg::Tree, w: u32, h: u32) -> Result<Arc<[u8]>, ImportError> {
    let (mut w, mut h) = (w, h);
    for _ in 0..6 {
        let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or(ImportError::BadSvg)?;
        let size = tree.size();
        let t = tiny_skia::Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
        resvg::render(tree, t, &mut pixmap.as_mut());
        let png = encode(&pixmap).ok_or(ImportError::BadSvg)?;
        if png.len() <= MAX_IMAGE_BYTES {
            return Ok(Arc::from(png));
        }
        (w, h) = ((w / 2).max(1), (h / 2).max(1));
    }
    Err(ImportError::BadSvg)
}

/// A premultiplied pixmap as a straight-alpha RGBA PNG.
fn encode(pixmap: &tiny_skia::Pixmap) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let pixels = rgba(pixmap);
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            &pixels,
            pixmap.width(),
            pixmap.height(),
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // fixtures built in the test
mod tests {
    use super::*;

    fn import(svg: &str) -> Result<(RefImage, Vec<String>), ImportError> {
        reference_image(svg.as_bytes(), Vec2::ZERO)
    }

    /// #682: the picture keeps its SVG to re-draw it sharp, and one past the
    /// cap keeps its PNG only, saying so.
    #[test]
    fn the_svg_is_kept_within_the_cap() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4mm" height="2mm"><rect width="2" height="2"/></svg>"##;
        let (img, warnings) = import(svg).unwrap();
        assert_eq!(img.svg.as_deref(), Some(svg));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(sharp_source(svg).is_ok());
        let pad = " ".repeat(MAX_SVG_BYTES);
        let big = svg.replace("<rect", &format!("{pad}<rect"));
        let (img, warnings) = import(&big).unwrap();
        assert!(img.svg.is_none());
        assert_eq!(warnings, vec![NOT_SHARP.to_owned()]);
        assert!(matches!(sharp_source(&big), Err(ImportError::TooLarge)));
    }

    /// The pixel at `(x, y)` of the picture, RGBA.
    fn pixel(img: &RefImage, x: u32, y: u32) -> [u8; 4] {
        let d = crate::raster::decode(&img.data).unwrap();
        let i = ((y * d.width + x) * 4) as usize;
        d.pixels[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn a_simple_svg_is_a_picture_of_its_real_size() {
        let (img, warnings) = import(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="40mm" height="20mm" viewBox="0 0 40 20">
                 <rect x="0" y="0" width="20" height="20" fill="#ff0000"/>
               </svg>"##,
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(img.format, ImageFormat::Png);
        assert_eq!((img.width_px, img.height_px), (800, 400), "20 px/mm");
        let p = img.placement;
        let real = Vec2::new(
            f64::from(img.width_px) * p.mm_per_px,
            f64::from(img.height_px) * p.mm_per_px_y.unwrap_or(p.mm_per_px),
        );
        // usvg sizes are f32: a micron is plenty.
        assert!(
            (real.x - 40.0).abs() < 1e-3 && (real.y - 20.0).abs() < 1e-3,
            "{real:?}"
        );
        assert!(
            (p.origin - Vec2::new(-20.0, -10.0)).length() < 1e-3,
            "centred"
        );
        assert_eq!(pixel(&img, 100, 200), [255, 0, 0, 255], "the red half");
        assert_eq!(pixel(&img, 700, 200)[3], 0, "clear elsewhere");
    }

    #[test]
    fn a_large_svg_is_capped() {
        let (img, _) = import(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="2000mm" height="1000mm"><rect width="10" height="10"/></svg>"#,
        )
        .unwrap();
        assert!(img.width_px <= MAX_SIDE && img.height_px <= MAX_SIDE);
        assert!(u64::from(img.width_px) * u64::from(img.height_px) <= MAX_PIXELS);
        let p = img.placement;
        assert!(
            (f64::from(img.width_px) * p.mm_per_px - 2000.0).abs() < 1e-2,
            "same real size"
        );
    }

    #[test]
    fn text_and_pictures_are_noted_and_nothing_is_fetched() {
        let (_, warnings) = import(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10mm" height="10mm">
                 <text x="1" y="5">Hi</text>
                 <image href="C:/Windows/win.ini" width="5" height="5"/>
                 <image xlink:href="file:///etc/passwd" width="5" height="5"/>
                 <image href="https://example.com/x.png" width="5" height="5"/>
               </svg>"#,
        )
        .unwrap();
        assert_eq!(
            warnings,
            [
                "Text in this SVG isn't shown. Convert text to outlines first.",
                "Pictures inside this SVG aren't shown. Import them as reference images of their own.",
            ]
        );
    }

    /// A file next to the import would be read by usvg's own resolver.
    #[test]
    fn an_image_beside_it_is_not_read() {
        let dir = std::env::temp_dir().join("locus-673-href");
        std::fs::create_dir_all(&dir).unwrap();
        let red = dir.join("red.png");
        let mut png = Vec::new();
        {
            use image::ImageEncoder;
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(
                    &[255, 0, 0, 255].repeat(4),
                    2,
                    2,
                    image::ExtendedColorType::Rgba8,
                )
                .unwrap();
        }
        std::fs::write(&red, png).unwrap();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" height="10mm" viewBox="0 0 10 10"><image href="{}" width="10" height="10"/></svg>"#,
            red.display()
        );
        let (img, _) = import(&svg).unwrap();
        assert_eq!(pixel(&img, 100, 100)[3], 0, "the file was not drawn");
        let _ = std::fs::remove_file(red);
    }

    #[test]
    fn hostile_files_are_refused_without_a_panic() {
        // Billion laughs by <use>: ten of the one before, twelve deep.
        let mut svg = String::from(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" height="10mm"><defs><rect id="a0" width="1" height="1"/>"#,
        );
        for i in 1..12 {
            svg.push_str(&format!(r#"<g id="a{i}">"#));
            for _ in 0..10 {
                svg.push_str(&format!(r##"<use href="#a{}"/>"##, i - 1));
            }
            svg.push_str("</g>");
        }
        svg.push_str(r##"</defs><use href="#a11"/></svg>"##);
        assert_eq!(import(&svg).err(), Some(ImportError::BadSvg), "use bomb");
        // A <use> of itself.
        let looped = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1mm" height="1mm"><g id="g"><use href="#g"/></g></svg>"##;
        assert_eq!(import(looped).err(), Some(ImportError::BadSvg), "loop");
        // Nested deeper than the limit.
        let deep = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1mm" height="1mm">{}{}</svg>"#,
            "<g>".repeat(MAX_DEPTH + 5),
            "</g>".repeat(MAX_DEPTH + 5)
        );
        assert_eq!(import(&deep).err(), Some(ImportError::BadSvg), "deep");
        // Absurd and empty sizes.
        let huge = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1e9mm" height="1e9mm"/>"#;
        assert!(import(huge).is_err());
        for bad in [
            "",
            "not xml",
            "<html/>",
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="0"/>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="-5mm" height="5mm"/>"#,
        ] {
            assert!(import(bad).is_err(), "{bad}");
        }
        assert_eq!(
            reference_image(&vec![b' '; MAX_INPUT_BYTES + 1], Vec2::ZERO).err(),
            Some(ImportError::TooLarge)
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]
        #[test]
        fn never_panics(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512)) {
            let _ = reference_image(&bytes, Vec2::ZERO);
        }
    }

    /// Re-draw timings for the PR (#682): run with
    /// `cargo test --release -p locus-import -- --ignored redraw_timings --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn redraw_timings() {
        // A busy picture: 400 overlapping shapes with a gradient.
        let mut svg = String::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="200mm" height="200mm" viewBox="0 0 200 200"><defs><linearGradient id="g"><stop offset="0" stop-color="#f70"/><stop offset="1" stop-color="#70f"/></linearGradient></defs>"##,
        );
        for i in 0..400 {
            let (x, y) = (f64::from(i % 20) * 10.0, f64::from(i / 20) * 10.0);
            svg.push_str(&format!(
                r##"<circle cx="{x}" cy="{y}" r="7" fill="url(#g)" stroke="#222" stroke-width="0.4"/><path d="M{x} {y} l9 3 l-4 6 z" fill="#0a6"/>"##
            ));
        }
        svg.push_str("</svg>");
        let tree = sharp_source(&svg).unwrap();
        for mp in [1.0f64, 2.0, 3.0, 4.0, 8.0, 16.0] {
            let side = (mp * 1e6).sqrt() as u32;
            let t = std::time::Instant::now();
            let runs = 5;
            for _ in 0..runs {
                assert!(draw_part(&tree, [0.25, 0.25, 0.75, 0.75], side, side).is_some());
            }
            let ms = t.elapsed().as_secs_f64() * 1000.0 / f64::from(runs);
            println!("{mp} MP ({side}x{side}): {ms:.1} ms");
        }
    }
}
