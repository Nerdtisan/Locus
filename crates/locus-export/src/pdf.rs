// SPDX-License-Identifier: AGPL-3.0-or-later

//! Vector PDF writer: true scale, one optional content group per layer
//! (SPEC §8 Formats, #131).
//!
//! Hand-written rather than `printpdf`/`krilla`: the output is a single page of
//! stroked paths, so the whole writer is a few dozen lines, has no dependencies
//! (nothing for `cargo deny` or wasm32 to object to) and contains no timestamps
//! or random IDs, so golden tests are byte-stable. Neither crate is needed
//! until text or images arrive (M3).
//!
//! The page is sized to the drawing's bounds in millimetres (1 pt = 25.4/72 mm),
//! origin at the bounds' lower-left; PDF is Y-up like the document.

use crate::order::order;
use crate::pipeline::{
    DEFAULT_HAIRLINE_MM, ExportLayer, ExportModel, Painted, PathSeg, Shape, collect,
};
use crate::svg::num;
use locus_doc::Document;
use locus_doc::{Cap, Join};
use locus_geom::{Arc, Vec2};
use std::f64::consts::FRAC_PI_2;
use std::fmt::Write as _;

const PT_PER_MM: f64 = 72.0 / 25.4;
/// Minimum page edge, mm, so an empty or one-line drawing still has a valid page.
const MIN_PAGE_MM: f64 = 1.0;

/// Document → PDF bytes: collect, order, write. No validation (see `validate`).
#[must_use]
pub fn to_pdf(doc: &Document) -> Vec<u8> {
    let mut model = collect(doc);
    order(&mut model);
    to_pdf_model(&model)
}

/// Write a prepared model as a one-page PDF 1.5.
#[must_use]
pub fn to_pdf_model(model: &ExportModel) -> Vec<u8> {
    write_model(model, false)
}

/// [`to_pdf_model`] with every stream compressed (`FlateDecode`, PDF 32000-1
/// 7.4.4, #1045): the same drawing in a smaller file.
#[must_use]
pub fn to_pdf_model_compressed(model: &ExportModel) -> Vec<u8> {
    write_model(model, true)
}

fn write_model(model: &ExportModel, compress: bool) -> Vec<u8> {
    // Corner-aligned dashes are drawn as paths of their own; exact ones
    // natively (#427).
    let model = &model.dashes_as_paths(true);
    // Coordinates from the anchor; the page (half of every stroke included,
    // #450) is the MediaBox, whose origin takes any padding so a placed job
    // (#443) keeps its coordinates.
    let zero = locus_geom::Aabb::from_points(Vec2::ZERO, Vec2::ZERO);
    let (anchor, page) = model.page().unwrap_or((zero, zero));
    let min = anchor.min;
    let (w, h) = (
        page.width().max(MIN_PAGE_MM),
        page.height().max(MIN_PAGE_MM),
    );
    let map = |p: Vec2| Vec2::new((p.x - min.x) * PT_PER_MM, (p.y - min.y) * PT_PER_MM);
    let origin = map(page.min);

    let layers: Vec<_> = model
        .layers
        .iter()
        // Fills alone are something to write (#698): a layer whose outlines
        // are all hidden still has its group.
        .filter(|l| !l.paths.is_empty() || model.fills.iter().any(|f| f.layer == l.id))
        .collect();

    // Object numbers: 1 catalog, 2 pages, 3 page, 4 content, then one OCG per layer.
    let ocg = |i: usize| 5 + i;

    // Opacities other than 1 need a graphics state each (and 1 to go back).
    let mut alphas: Vec<f64> = Vec::new();
    for l in &layers {
        for p in l.painted() {
            // A merged group (#619) has a state of its own.
            if let Painted::One(_, paint) = &p
                && paint.opacity < 1.0
                && !alphas.contains(&paint.opacity)
            {
                alphas.push(paint.opacity);
            }
        }
    }
    for f in &model.fills {
        if f.opacity < 1.0 && !alphas.contains(&f.opacity) {
            alphas.push(f.opacity);
        }
    }
    if !alphas.is_empty() {
        alphas.insert(0, 1.0);
    }
    let rgb = |c: [u8; 3]| {
        let [r, g, b] = c.map(|v| num(f64::from(v) / 255.0));
        format!("{r} {g} {b}")
    };

    // Objects after the OCGs and opacity states: shadings, soft masks and
    // their forms (#513), numbered in the order they are pushed.
    let extra_base = 5 + layers.len() + alphas.len();
    let mut extra: Vec<String> = Vec::new();
    let mut shading_refs = String::new();
    let mut mask_refs = String::new();
    // Blended layers (#459) and merged strokes (#619) are drawn as
    // transparency groups, which need the page's resources: an object of
    // their own, filled in at the end.
    let merges = |l: &ExportLayer| {
        let all = l.painted();
        all.iter().any(|p| matches!(p, Painted::Merged { .. }))
    };
    let blended = layers.iter().any(|l| l.blended() || merges(l));
    if blended {
        extra.push(String::new());
    }
    let mut groups = String::new();
    let page_box = format!(
        "[{} {} {} {}]",
        num(origin.x),
        num(origin.y),
        num(origin.x + w * PT_PER_MM),
        num(origin.y + h * PT_PER_MM)
    );

    let mut content = String::new();
    let mut width = DEFAULT_HAIRLINE_MM;
    let _ = writeln!(content, "{} w 1 J 1 j", num(width * PT_PER_MM));
    let mut alpha = 1.0;
    let (mut cur_cap, mut cur_join, mut cur_limit) = (1, 1, None::<f64>);
    let mut cur_dash: Option<locus_doc::Dash> = None;
    // Fills first, each under its layer's optional content group, so no
    // fill hides a line (#451); even-odd keeps the holes open.
    for band in model.bands() {
        for (i, l) in layers.iter().enumerate() {
            let fills: Vec<_> = band.fills.iter().filter(|f| f.layer == l.id).collect();
            if fills.is_empty() {
                continue;
            }
            let _ = writeln!(content, "/OC /L{i} BDC");
            let start = content.len();
            let outside = alpha;
            if l.blended() {
                alpha = 1.0;
            }
            for f in fills {
                // A halftone with no dots paints nothing (#1043).
                if f.filled_paths().is_empty() {
                    continue;
                }
                if f.opacity != alpha
                    && let Some(k) = alphas.iter().position(|a| *a == f.opacity)
                {
                    alpha = f.opacity;
                    let _ = writeln!(content, "/GS{k} gs");
                }
                let outline = |content: &mut String| {
                    for p in f.filled_paths() {
                        let s = map(p.start());
                        let _ = writeln!(content, "{} {} m", num(s.x), num(s.y));
                        for seg in &p.segs {
                            write_seg(content, seg, &map);
                        }
                        content.push_str("h\n");
                    }
                };
                // A gradient (#436): the region as a clip. Linear and radial are
                // native smooth shadings in the region's frame (#513), with a
                // soft mask for stop opacity; conic, which PDF can't express,
                // is bands. Both at the fill's opacity.
                if let Some((g, frame)) = &f.gradient
                    && let Some(sh) = shading(g, frame, &map)
                {
                    content.push_str("q\n");
                    outline(&mut content);
                    content.push_str("W* n\n");
                    let n = extra_base + extra.len();
                    let k = shading_refs.matches(" 0 R").count();
                    let _ = write!(shading_refs, "/Sh{k} {n} 0 R ");
                    extra.push(sh.colour);
                    if let Some(grey) = sh.alpha {
                        // The mask: the same shading in grey (each stop's
                        // opacity), drawn in a form in page space.
                        let grey_n = extra_base + extra.len();
                        extra.push(grey);
                        let form = format!("q {} cm /Sh0 sh Q\n", sh.matrix);
                        let form_n = extra_base + extra.len();
                        extra.push(format!(
                        "<< /Type /XObject /Subtype /Form /BBox {page_box} /Group << /S /Transparency /CS /DeviceGray >> /Resources << /Shading << /Sh0 {grey_n} 0 R >> >> /Length {} >>\nstream\n{form}endstream",
                        form.len()
                    ));
                        let gs_n = extra_base + extra.len();
                        extra.push(format!(
                        "<< /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {form_n} 0 R >> >>"
                    ));
                        let m = mask_refs.matches(" 0 R").count();
                        let _ = write!(mask_refs, "/SM{m} {gs_n} 0 R ");
                        let _ = writeln!(content, "/SM{m} gs");
                    }
                    let _ = writeln!(content, "{} cm /Sh{k} sh", sh.matrix);
                    content.push_str("Q\n");
                    continue;
                }
                if let Some((g, frame)) = &f.gradient {
                    content.push_str("q\n");
                    outline(&mut content);
                    content.push_str("W* n\n");
                    for b in crate::gradient::bands(g, frame, 1.0) {
                        let c = b.colour.map(|v| v.round().clamp(0.0, 255.0) as u8);
                        let _ = writeln!(content, "{} rg", rgb(c));
                        let mut first = true;
                        for p in &b.polygon {
                            let q = map(*p);
                            let op = if first { "m" } else { "l" };
                            first = false;
                            let _ = writeln!(content, "{} {} {op}", num(q.x), num(q.y));
                        }
                        content.push_str("h f\n");
                    }
                    content.push_str("Q\n");
                    continue;
                }
                let _ = writeln!(content, "{} rg", rgb(f.colour));
                outline(&mut content);
                content.push_str("f*\n");
            }
            if l.blended() {
                alpha = outside;
                let body = content.split_off(start);
                content.push_str(&transparency_group(
                    (l.blend, l.opacity),
                    &body,
                    &page_box,
                    extra_base,
                    &mut extra,
                    &mut groups,
                    &mut mask_refs,
                ));
            }
            content.push_str("EMC\n");
        }
        for (i, l) in layers.iter().enumerate() {
            if !band.layers.iter().any(|b| b.id == l.id) {
                continue;
            }
            let _ = writeln!(content, "/OC /L{i} BDC");
            let start = content.len();
            // A group starts from the page's first state, and leaves it alone.
            let outside = (alpha, width, cur_cap, cur_join, cur_limit, cur_dash);
            if l.blended() {
                (alpha, width, cur_cap, cur_join, cur_limit, cur_dash) =
                    (1.0, DEFAULT_HAIRLINE_MM, 1, 1, None, None);
                let _ = writeln!(content, "{} w 1 J 1 j", num(width * PT_PER_MM));
            }
            let _ = writeln!(content, "{} RG", rgb(l.colour));
            let mut stroke = l.colour;
            for painted in l.painted() {
                let (group, paths) = match painted {
                    Painted::One(p, paint) => (None, vec![(p, paint)]),
                    Painted::Merged { opacity, paths } => (Some(opacity), paths),
                };
                // Merged strokes (#619): opaque in a group, from a state it
                // writes out itself, faded together.
                let from = content.len();
                let before = (alpha, width, cur_cap, cur_join, cur_limit, cur_dash, stroke);
                if group.is_some() {
                    (alpha, width, cur_cap, cur_join, cur_limit, cur_dash) =
                        (1.0, DEFAULT_HAIRLINE_MM, 1, 1, None, None);
                    let _ = writeln!(
                        content,
                        "{} w 1 J 1 j [] 0 d\n{} RG",
                        num(width * PT_PER_MM),
                        rgb(stroke)
                    );
                }
                for (p, paint) in paths {
                    // Only what changes is written (SPEC §8: per-object style, #284).
                    // An inside/outside stroke is filled as its outline (#428).
                    if let Some(loops) = l.outline(p) {
                        if paint.opacity != alpha
                            && let Some(k) = alphas.iter().position(|a| *a == paint.opacity)
                        {
                            alpha = paint.opacity;
                            let _ = writeln!(content, "/GS{k} gs");
                        }
                        let _ = writeln!(content, "{} rg", rgb(paint.stroke));
                        for lp in &loops {
                            let s = map(lp.start());
                            let _ = writeln!(content, "{} {} m", num(s.x), num(s.y));
                            for seg in &lp.segs {
                                write_seg(&mut content, seg, &map);
                            }
                            content.push_str("h\n");
                        }
                        content.push_str("f\n");
                        continue;
                    }
                    // Caps and joins (#428): PDF codes 0/1/2 match butt/round/square
                    // and miter/round/bevel. The page starts round (`1 J 1 j`).
                    let cap = match paint.line.cap {
                        Cap::Butt => 0,
                        Cap::Round => 1,
                        Cap::Square => 2,
                    };
                    let (join, limit) = match paint.line.join {
                        Join::Miter { limit } => (0, Some(limit)),
                        Join::Round => (1, None),
                        Join::Bevel => (2, None),
                    };
                    if cap != cur_cap {
                        cur_cap = cap;
                        let _ = writeln!(content, "{cap} J");
                    }
                    if join != cur_join {
                        cur_join = join;
                        let _ = writeln!(content, "{join} j");
                    }
                    if let Some(m) = limit
                        && Some(m) != cur_limit
                    {
                        cur_limit = Some(m);
                        let _ = writeln!(content, "{} M", num(m));
                    }
                    // Dashes (#427): `[on off …] phase d`, in points.
                    let dash = paint.line.dash;
                    if dash != cur_dash {
                        cur_dash = dash;
                        match dash {
                            Some(d) => {
                                let arr: Vec<String> =
                                    d.pattern().iter().map(|v| num(v * PT_PER_MM)).collect();
                                let _ = writeln!(
                                    content,
                                    "[{}] {} d",
                                    arr.join(" "),
                                    num(d.phase * PT_PER_MM)
                                );
                            }
                            None => content.push_str("[] 0 d\n"),
                        }
                    }
                    if paint.width != width {
                        width = paint.width;
                        let _ = writeln!(content, "{} w", num(width * PT_PER_MM));
                    }
                    if paint.stroke != stroke {
                        stroke = paint.stroke;
                        let _ = writeln!(content, "{} RG", rgb(stroke));
                    }
                    if paint.opacity != alpha
                        && let Some(k) = alphas.iter().position(|a| *a == paint.opacity)
                    {
                        alpha = paint.opacity;
                        let _ = writeln!(content, "/GS{k} gs");
                    }
                    let s = map(p.start());
                    let _ = writeln!(content, "{} {} m", num(s.x), num(s.y));
                    for seg in &p.segs {
                        write_seg(&mut content, seg, &map);
                    }
                    content.push_str(if p.closed { "h S\n" } else { "S\n" });
                }
                if let Some(opacity) = group {
                    (alpha, width, cur_cap, cur_join, cur_limit, cur_dash, stroke) = before;
                    let body = content.split_off(from);
                    content.push_str(&transparency_group(
                        (locus_doc::BlendMode::Normal, opacity),
                        &body,
                        &page_box,
                        extra_base,
                        &mut extra,
                        &mut groups,
                        &mut mask_refs,
                    ));
                }
            }
            if l.blended() {
                (alpha, width, cur_cap, cur_join, cur_limit, cur_dash) = outside;
                let body = content.split_off(start);
                content.push_str(&transparency_group(
                    (l.blend, l.opacity),
                    &body,
                    &page_box,
                    extra_base,
                    &mut extra,
                    &mut groups,
                    &mut mask_refs,
                ));
            }
            content.push_str("EMC\n");
        }
    }
    let gs_obj = |k: usize| 5 + layers.len() + k;
    let ext_g_state = if alphas.is_empty() && mask_refs.is_empty() {
        String::new()
    } else {
        let refs: String = (0..alphas.len())
            .map(|k| format!("/GS{k} {} 0 R ", gs_obj(k)))
            .collect();
        format!("/ExtGState << {refs}{mask_refs}>> ")
    };
    let shadings = if shading_refs.is_empty() {
        String::new()
    } else {
        format!("/Shading << {shading_refs}>> ")
    };

    let groups = if groups.is_empty() {
        String::new()
    } else {
        format!("/XObject << {groups}>> ")
    };
    if blended {
        // Merged strokes in a blended layer are a group in a group.
        let nested = if layers.iter().any(|l| l.blended() && merges(l)) {
            groups.as_str()
        } else {
            ""
        };
        extra[0] = format!("<< {ext_g_state}{shadings}{nested}>>");
    }
    let ids: Vec<String> = (0..layers.len())
        .map(|i| format!("{} 0 R", ocg(i)))
        .collect();
    let ids = ids.join(" ");
    let props: String = (0..layers.len())
        .map(|i| format!("/L{i} {} 0 R ", ocg(i)))
        .collect();

    let mut objs: Vec<String> = vec![
        format!(
            "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [{ids}] /D << /Order [{ids}] /ON [{ids}] >> >> >>"
        ),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [{} {} {} {}] /Contents 4 0 R /Resources << /Properties << {props}>> {ext_g_state}{shadings}{groups}>> >>",
            num(origin.x),
            num(origin.y),
            num(origin.x + w * PT_PER_MM),
            num(origin.y + h * PT_PER_MM)
        ),
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        ),
    ];
    for l in &layers {
        objs.push(format!(
            "<< /Type /OCG /Name {} >>",
            pdf_string(&format!("{} ({})", l.name, l.operation.kind().name()))
        ));
    }
    for a in &alphas {
        objs.push(format!(
            "<< /Type /ExtGState /CA {a} /ca {a} >>",
            a = num(*a)
        ));
    }
    objs.extend(extra);

    let mut out = b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::with_capacity(objs.len());
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        match compress.then(|| deflated(body)).flatten() {
            Some(small) => out.extend_from_slice(&small),
            None => out.extend_from_slice(body.as_bytes()),
        }
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
    for o in &offsets {
        let _ = writeln!(tail, "{o:010} 00000 n ");
    }
    let _ = write!(
        tail,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objs.len() + 1
    );
    out.extend_from_slice(tail.as_bytes());
    out
}

/// `body`, an object, with its stream compressed; `None` for an object with
/// no stream, or one compressing wouldn't make smaller. The same input gives
/// the same bytes.
///
/// Level 6. On 20,000 circles (4.80 MB uncompressed), in WebAssembly and
/// natively alike:
///
/// | Level | Size    | Time   |
/// |-------|---------|--------|
/// | 1     | 1.70 MB |  25 ms |
/// | 6     | 1.27 MB | 160 ms |
/// | 9     | 1.27 MB | 205 ms |
fn deflated(body: &str) -> Option<Vec<u8>> {
    let (dict, data) = body.split_once("\nstream\n")?;
    let data = data.strip_suffix("endstream")?;
    // Every stream dictionary written here ends with its length.
    let dict = dict.strip_suffix(&format!("/Length {} >>", data.len()))?;
    let small = miniz_oxide::deflate::compress_to_vec_zlib(data.as_bytes(), 6);
    let mut out = format!(
        "{dict}/Filter /FlateDecode /Length {} >>\nstream\n",
        small.len()
    )
    .into_bytes();
    out.extend_from_slice(&small);
    out.extend_from_slice(b"\nendstream");
    (out.len() < body.len()).then_some(out)
}

/// A gradient as native PDF shading (#513): the shading dictionary in
/// colour, the same in grey for stop opacity when any stop isn't opaque
/// (a luminosity soft mask), and the `cm` matrix from the shading's space to
/// the page.
struct Shading {
    colour: String,
    alpha: Option<String>,
    matrix: String,
}

/// Linear as an axial shading (Type 2), radial and elliptical as a radial
/// one (Type 3), in the region's unit frame, so Rotate with shape and every
/// refit carry over as they do on the canvas and in SVG. `None` for conic.
fn shading(
    g: &locus_doc::gradient::Gradient,
    frame: &locus_doc::gradient::Frame,
    map: &impl Fn(Vec2) -> Vec2,
) -> Option<Shading> {
    use locus_doc::gradient::GradientKind;
    let o = map(frame.origin);
    let ax = map(frame.origin + frame.ax) - o;
    let ay = map(frame.origin + frame.ay) - o;
    let frame_m = [ax.x, ax.y, ay.x, ay.y, o.x, o.y];
    let (a, d) = (g.from, g.to - g.from);
    let (m, kind) = match g.kind {
        GradientKind::Conic => return None,
        GradientKind::Linear => (
            frame_m,
            format!(
                "/ShadingType 2 /Coords [{} {} {} {}]",
                num(a.x),
                num(a.y),
                num(g.to.x),
                num(g.to.y)
            ),
        ),
        GradientKind::Radial | GradientKind::Elliptical { .. } => {
            let ratio = match g.kind {
                GradientKind::Elliptical { ratio } => ratio,
                _ => 1.0,
            };
            let r = d.length();
            if r <= 0.0 {
                return None;
            }
            // About `from`, turned to `to`, squashed by the ratio: the
            // canvas's ellipse, as SVG writes it.
            let (s, c) = (d.y / r, d.x / r);
            let local = [c, s, -s * ratio, c * ratio, a.x, a.y];
            (
                concat(local, frame_m),
                format!("/ShadingType 3 /Coords [0 0 0 0 0 {}]", num(r)),
            )
        }
    };
    let stops = full_stops(g);
    let colour = format!(
        "<< {kind} /ColorSpace /DeviceRGB /Extend [true true] /Function {} >>",
        function(&stops, |s| {
            let [r, gg, b] = s.colour.map(|v| num(f64::from(v) / 255.0));
            format!("{r} {gg} {b}")
        })
    );
    let alpha = stops.iter().any(|s| s.opacity < 1.0).then(|| {
        format!(
            "<< {kind} /ColorSpace /DeviceGray /Extend [true true] /Function {} >>",
            function(&stops, |s| num(s.opacity.clamp(0.0, 1.0)))
        )
    });
    Some(Shading {
        colour,
        alpha,
        matrix: m.map(num).join(" "),
    })
}

/// The product of two `cm` matrices: `a` first, then `b`.
fn concat(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

/// The stops from 0 to 1: the end colours held out to the ends, as the
/// sampler holds them.
fn full_stops(g: &locus_doc::gradient::Gradient) -> Vec<locus_doc::gradient::Stop> {
    let mut v: Vec<_> = g.stops.clone();
    v.sort_by(|a, b| a.pos.total_cmp(&b.pos));
    if let Some(first) = v.first().cloned()
        && first.pos > 0.0
    {
        v.insert(0, locus_doc::gradient::Stop { pos: 0.0, ..first });
    }
    if let Some(last) = v.last().cloned()
        && last.pos < 1.0
    {
        v.push(locus_doc::gradient::Stop { pos: 1.0, ..last });
    }
    v
}

/// One exponential (Type 2) function for two stops, or a stitching (Type 3)
/// function of one per pair of stops; `value` writes a stop's components.
fn function(
    stops: &[locus_doc::gradient::Stop],
    value: impl Fn(&locus_doc::gradient::Stop) -> String,
) -> String {
    let pair = |a: &locus_doc::gradient::Stop, b: &locus_doc::gradient::Stop| {
        format!(
            "<< /FunctionType 2 /Domain [0 1] /C0 [{}] /C1 [{}] /N 1 >>",
            value(a),
            value(b)
        )
    };
    match stops {
        [] => pair(
            &locus_doc::gradient::Stop {
                pos: 0.0,
                colour: [0, 0, 0],
                opacity: 1.0,
            },
            &locus_doc::gradient::Stop {
                pos: 1.0,
                colour: [0, 0, 0],
                opacity: 1.0,
            },
        ),
        [s] => pair(s, s),
        [a, b] => pair(a, b),
        _ => {
            let fns: Vec<String> = stops.windows(2).map(|w| pair(&w[0], &w[1])).collect();
            let bounds: Vec<String> = stops[1..stops.len() - 1]
                .iter()
                .map(|s| num(s.pos))
                .collect();
            let encode = vec!["0 1"; fns.len()].join(" ");
            format!(
                "<< /FunctionType 3 /Domain [0 1] /Functions [{}] /Bounds [{}] /Encode [{encode}] >>",
                fns.join(" "),
                bounds.join(" ")
            )
        }
    }
}

fn write_seg(out: &mut String, s: &PathSeg, map: &impl Fn(Vec2) -> Vec2) {
    match s.shape {
        Shape::Line(_) => {
            let e = map(s.end());
            let _ = writeln!(out, "{} {} l", num(e.x), num(e.y));
        }
        Shape::Arc(a) => {
            let mut curves = arc_beziers(&a);
            if s.reversed {
                curves.reverse();
                for c in &mut curves {
                    c.reverse();
                }
            }
            for [_, c1, c2, p3] in curves {
                let (c1, c2, p3) = (map(c1), map(c2), map(p3));
                let _ = writeln!(
                    out,
                    "{} {} {} {} {} {} c",
                    num(c1.x),
                    num(c1.y),
                    num(c2.x),
                    num(c2.y),
                    num(p3.x),
                    num(p3.y)
                );
            }
        }
        Shape::Cubic(c) => {
            let (c1, c2) = if s.reversed {
                (c.c1, c.c0)
            } else {
                (c.c0, c.c1)
            };
            let (c1, c2, p3) = (map(c1), map(c2), map(s.end()));
            let _ = writeln!(
                out,
                "{} {} {} {} {} {} c",
                num(c1.x),
                num(c1.y),
                num(c2.x),
                num(c2.y),
                num(p3.x),
                num(p3.y)
            );
        }
        Shape::Circle(c) => {
            // Four quarter arcs starting and ending at the angle-0 point.
            let arc = Arc::new(
                c.center,
                c.center + Vec2::new(c.radius, 0.0),
                c.center + Vec2::new(c.radius, 0.0),
            );
            for q in 0..4 {
                let a0 = f64::from(q) * FRAC_PI_2;
                for [_, c1, c2, p3] in bezier(&arc, a0, FRAC_PI_2) {
                    let (c1, c2, p3) = (map(c1), map(c2), map(p3));
                    let _ = writeln!(
                        out,
                        "{} {} {} {} {} {} c",
                        num(c1.x),
                        num(c1.y),
                        num(c2.x),
                        num(c2.y),
                        num(p3.x),
                        num(p3.y)
                    );
                }
            }
        }
    }
}

/// Cubic Béziers `[p0, c1, c2, p3]` approximating the arc, ≤ 90° each.
fn arc_beziers(a: &Arc) -> Vec<[Vec2; 4]> {
    let sweep = a.sweep();
    let n = ((sweep / FRAC_PI_2).ceil() as usize).max(1);
    let step = sweep / n as f64;
    (0..n)
        .flat_map(|k| bezier(a, a.start_angle() + step * k as f64, step))
        .collect()
}

/// One Bézier for the piece of `a`'s circle from angle `a0` spanning `span` (≤ 90°).
fn bezier(a: &Arc, a0: f64, span: f64) -> [[Vec2; 4]; 1] {
    let r = a.radius();
    let k = 4.0 / 3.0 * (span / 4.0).tan();
    let (d0, d1) = (Vec2::from_angle(a0), Vec2::from_angle(a0 + span));
    let (p0, p3) = (a.center + d0 * r, a.center + d1 * r);
    [[p0, p0 + d0.perp() * (k * r), p3 - d1.perp() * (k * r), p3]]
}

/// PDF string: literal for printable ASCII, UTF-16BE hex otherwise.
fn pdf_string(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
        let mut o = String::from("(");
        for c in s.chars() {
            if matches!(c, '(' | ')' | '\\') {
                o.push('\\');
            }
            o.push(c);
        }
        o.push(')');
        o
    } else {
        let mut o = String::from("<FEFF");
        for u in s.encode_utf16() {
            let _ = write!(o, "{u:04X}");
        }
        o.push('>');
        o
    }
}

/// `body` (a blended layer's fills or strokes, #459, or merged strokes,
/// #619) as a transparency group in a blend mode and opacity: the content
/// that draws it.
#[allow(clippy::too_many_arguments)]
fn transparency_group(
    (blend, opacity): (locus_doc::BlendMode, f64),
    body: &str,
    page_box: &str,
    extra_base: usize,
    extra: &mut Vec<String>,
    groups: &mut String,
    states: &mut String,
) -> String {
    let n = groups.matches(" 0 R").count();
    let form = extra_base + extra.len();
    extra.push(format!(
        "<< /Type /XObject /Subtype /Form /BBox {page_box} /Group << /S /Transparency >> /Resources {extra_base} 0 R /Length {} >>\nstream\n{body}endstream",
        body.len()
    ));
    let state = extra_base + extra.len();
    extra.push(format!(
        "<< /Type /ExtGState /BM /{} /CA {a} /ca {a} >>",
        blend.name(),
        a = num(opacity)
    ));
    let _ = write!(groups, "/Fm{n} {form} 0 R ");
    let _ = write!(states, "/BM{n} {state} 0 R ");
    format!("q /BM{n} gs /Fm{n} Do Q\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::testutil::*;
    use locus_doc::OperationKind;

    fn text(b: &[u8]) -> String {
        b.iter()
            .map(|&c| if c.is_ascii() { char::from(c) } else { '?' })
            .collect()
    }

    #[test]
    fn page_is_true_scale_with_one_ocg_per_layer() {
        let mut segs = rect(1, 0.0, 0.0, 100.0, 50.0);
        segs.extend(rect(5, 10.0, 10.0, 20.0, 20.0));
        let m = ExportModel {
            layers: vec![layer(OperationKind::Cut, segs)],
            ..Default::default()
        };
        let t = text(&to_pdf_model(&m));
        assert!(t.starts_with("%PDF-1.5"));
        // 100 x 50 mm plus half the 0.1 mm hairline each side (#450):
        // 100.1 x 50.1 mm = 283.748 x 142.0157 pt
        assert!(t.contains("/MediaBox [0 0 283.748 142.0157]"), "{t}");
        assert_eq!(t.matches("/Type /OCG").count(), 1);
        assert!(t.contains("/OC /L0 BDC"));
        assert_eq!(t.matches("h S").count(), 2);
    }

    #[test]
    fn xref_offsets_point_at_objects() {
        let m = ExportModel {
            layers: vec![layer(OperationKind::Draw, rect(1, 0.0, 0.0, 10.0, 10.0))],
            ..Default::default()
        };
        let b = to_pdf_model(&m);
        let t = text(&b);
        let sx: usize = t
            .rsplit("startxref\n")
            .next()
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            t[sx..].starts_with("xref\n"),
            "{sx} {:?}",
            &t[sx.saturating_sub(20)..(sx + 20).min(t.len())]
        );
        let entries: Vec<&str> = t[sx..]
            .lines()
            .skip(3)
            .take_while(|l| l.ends_with(" n "))
            .collect();
        assert_eq!(entries.len(), 5);
        for (i, e) in entries.iter().enumerate() {
            let off: usize = e[..10].parse().unwrap();
            assert!(
                t[off..].starts_with(&format!("{} 0 obj", i + 1)),
                "obj {}",
                i + 1
            );
        }
    }

    /// The objects of a file, found through its cross-reference table.
    fn objects(file: &[u8]) -> Vec<Vec<u8>> {
        let find = |from: usize, what: &[u8]| {
            from + file[from..]
                .windows(what.len())
                .position(|w| w == what)
                .unwrap()
        };
        let number = |from: usize| -> usize {
            let digits = file[from..].iter().take_while(|b| b.is_ascii_digit());
            digits.fold(0, |n, d| n * 10 + usize::from(d - b'0'))
        };
        let tail = file.windows(10).rposition(|w| w == b"startxref\n").unwrap();
        let xref = number(tail + 10);
        assert!(file[xref..].starts_with(b"xref\n0 "));
        let count = number(xref + 7);
        // The free entry's line, then one of twenty bytes each.
        let first = find(find(xref + 5, b"\n") + 1, b"\n") + 1;
        (0..count - 1)
            .map(|i| {
                let at = number(first + 20 * i);
                let head = format!("{} 0 obj\n", i + 1);
                assert!(file[at..].starts_with(head.as_bytes()), "object {}", i + 1);
                let end = find(at, b"\nendobj\n");
                file[at + head.len()..end].to_vec()
            })
            .collect()
    }

    /// #1045: compressed streams inflate to exactly the uncompressed ones,
    /// nothing else differs, the table is right and the bytes don't vary.
    #[test]
    fn compressed_streams_inflate_to_the_uncompressed_file() {
        let mut blended = layer(OperationKind::Draw, rect(1, 0.0, 0.0, 10.0, 10.0));
        blended.opacity = 0.5;
        let mut cut = layer(OperationKind::Cut, rect(2, 5.0, 5.0, 10.0, 10.0));
        for id in 3..40 {
            let at = id as f64;
            cut.paths
                .extend(layer(OperationKind::Cut, rect(id, at, at, 10.0, 10.0)).paths);
        }
        let mut drawn = cut.clone();
        drawn.operation = blended.operation;
        drawn.id = blended.id;
        blended.paths.extend(drawn.paths);
        let m = ExportModel {
            layers: vec![blended, cut],
            ..Default::default()
        };
        let plain = to_pdf_model(&m);
        let small = to_pdf_model_compressed(&m);
        assert_eq!(small, to_pdf_model_compressed(&m));
        let mut streams = 0;
        let (a, b) = (objects(&plain), objects(&small));
        assert_eq!(a.len(), b.len());
        for (a, b) in a.iter().zip(&b) {
            let mark = b"/Filter /FlateDecode /Length ";
            let Some(at) = b.windows(mark.len()).position(|w| w == mark) else {
                assert_eq!(a, b);
                continue;
            };
            streams += 1;
            let start = b.windows(8).position(|w| w == b"\nstream\n").unwrap() + 8;
            let data = b[start..].strip_suffix(b"\nendstream").unwrap();
            let length = format!("{} >>", data.len());
            assert!(b[at + mark.len()..].starts_with(length.as_bytes()));
            let data = miniz_oxide::inflate::decompress_to_vec_zlib(data).unwrap();
            let mut whole = b[..at].to_vec();
            whole.extend(format!("/Length {} >>\nstream\n", data.len()).bytes());
            whole.extend(data);
            whole.extend(b"endstream");
            assert_eq!(&whole, a);
        }
        // The page and the blended layer's group.
        assert!(streams >= 2, "{streams}");
        assert!(small.len() < plain.len());
    }

    /// #1045: a stream compression would only grow is written as it is.
    #[test]
    fn a_stream_too_short_to_shrink_stays_plain() {
        let empty = ExportModel::default();
        assert_eq!(to_pdf_model_compressed(&empty), to_pdf_model(&empty));
    }

    #[test]
    fn empty_model_still_a_valid_page() {
        let t = text(&to_pdf_model(&ExportModel::default()));
        assert!(t.contains("/MediaBox [0 0 2.8346 2.8346]"));
        assert!(t.contains("/OCGs []"));
    }

    #[test]
    fn strings_are_escaped() {
        assert_eq!(pdf_string("a(b)\\"), "(a\\(b\\)\\\\)");
        assert_eq!(pdf_string("é"), "<FEFF00E9>");
    }
}
