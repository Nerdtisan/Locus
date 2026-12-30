// SPDX-License-Identifier: AGPL-3.0-or-later

//! Plain SVG 1.1 writer (SPEC §8 Formats, M1: no validation yet).
//!
//! Output is true scale: user units are millimetres (the `viewBox` size
//! equals the `width`/`height` in mm). The document is Y-up; SVG is Y-down,
//! so Y is flipped about the top of the page's anchor when writing
//! coordinates. The page includes half of every stroke (#450); with a frame
//! (the #443 bed) that padding is a negative `viewBox` origin, so the job's
//! coordinates don't move. Construction
//! geometry, layers with export disabled and bare points are not written.
//!
//! Each `<path>`/`<circle>` carries its own `fill`/`stroke`/`stroke-width`
//! instead of inheriting them from the layer `<g>`: Cricut Design Space
//! ignores group-level presentation attributes and imported a design with a
//! large black outline as blank (#134). Per-shape attributes are valid SVG 1.1
//! and read the same in LightBurn and Inkscape.
//!
//! What each shape carries depends on its layer (SPEC §7, #284): a Draw
//! object writes its own style (colour, width, fill, opacity and its pen as
//! `data-pen`); Cut, Score, Engrave and Drag-knife shapes write the layer's
//! (profile) colour and the profile's hairline, since the machine software
//! reads colour as the operation.

use crate::order::order;
use crate::pipeline::{ExportModel, Paint, Painted, PathSeg, Shape, collect};
use locus_doc::Document;
use locus_doc::{Cap, Join};
use locus_geom::Vec2;
use std::f64::consts::PI;
use std::fmt::Write as _;

/// Canvas size for a document with nothing to export (a zero-size SVG is invalid).
const EMPTY_SIZE_MM: f64 = 1.0;

/// Render the document's exportable geometry as SVG bytes (UTF-8).
///
/// Convenience for `to_svg_model(&order(collect(doc)))`: no validation.
/// Geometry that references a missing point is skipped rather than failing:
/// an exporter must not panic on a document it did not validate (SPEC §8).
#[must_use]
pub fn to_svg(doc: &Document) -> Vec<u8> {
    let mut model = collect(doc);
    order(&mut model);
    to_svg_model(&model)
}

/// Write an already prepared model. Each chained path becomes one `<path>`
/// (closed paths end in `Z`); circles stay `<circle>`.
#[must_use]
pub fn to_svg_model(model: &ExportModel) -> Vec<u8> {
    // Corner-aligned dashes are drawn as paths of their own; exact ones
    // natively (#427).
    let model = &model.dashes_as_paths(true);
    let empty = locus_geom::Aabb::from_points(Vec2::ZERO, Vec2::new(EMPTY_SIZE_MM, EMPTY_SIZE_MM));
    let (anchor, page) = model.page().unwrap_or((empty, empty));
    // A zero-width stroke on a straight line has no height; keep it valid.
    let (w, h) = (
        page.width().max(EMPTY_SIZE_MM * 1e-3),
        page.height().max(EMPTY_SIZE_MM * 1e-3),
    );
    let (min, top) = (anchor.min, anchor.max.y);
    // Document point → SVG user space (origin at the anchor's top-left).
    let map = |p: Vec2| Vec2::new(p.x - min.x, top - p.y);
    let view = map(Vec2::new(page.min.x, page.max.y));

    let mut out = String::new();
    out.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
",
    );
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" version=\"1.1\" width=\"{w}mm\" height=\"{h}mm\" viewBox=\"{x} {y} {w} {h}\">",
        x = num(view.x),
        y = num(view.y),
        w = num(w),
        h = num(h)
    );
    // Fills first, in one group under every layer, so no fill ever hides a
    // line (#451). Each region fills even-odd, so its holes stay open. A
    // covering layer starts another such band over what is below (#875).
    let mut gradients = 0usize;
    let mut fill_groups = 0usize;
    for band in model.bands() {
        if !band.fills.is_empty() {
            fill_groups += 1;
            if fill_groups == 1 {
                out.push_str("  <g id=\"fills\" data-name=\"Fills\">\n");
            } else {
                let _ = writeln!(
                    out,
                    "  <g id=\"fills-{}\" data-name=\"Fills\">",
                    fill_groups
                );
            }
            let mut group = None;
            for f in band.fills {
                // A halftone with no dots paints nothing (#1043).
                if f.filled_paths().is_empty() {
                    continue;
                }
                // A blended layer's fills are a group of their own (#459).
                let layer = model.layers.iter().find(|l| l.id == f.layer);
                let want = layer.filter(|l| l.blended()).map(|l| l.id);
                if group != want {
                    if group.is_some() {
                        out.push_str("    </g>\n");
                    }
                    if let Some(l) = layer.filter(|l| l.blended()) {
                        let _ = writeln!(out, "    <g{}>", blend_attrs(l));
                    }
                    group = want;
                }
                let mut d = String::new();
                // A halftone's dots are one compound path (#1043).
                for p in f.filled_paths() {
                    write_loop(&mut d, p, &map);
                }
                let hex = |[r, g, b]: [u8; 3]| format!("#{r:02x}{g:02x}{b:02x}");
                // A gradient (#436): native linear / radial (elliptical by its
                // transform), or clipped bands for conic.
                let paint = match &f.gradient {
                    None => hex(f.colour),
                    Some((g, frame)) => {
                        let id = format!("grad{}", gradients);
                        gradients += 1;
                        if let Some(def) = gradient_def(&id, g, frame, &map) {
                            out.push_str(&def);
                            format!("url(#{id})")
                        } else {
                            // Conic: the region as a clip path, bands inside it.
                            let _ = writeln!(
                                out,
                                "    <clipPath id=\"{id}\"><path clip-rule=\"evenodd\" d=\"{}\"/></clipPath>",
                                d.trim_start()
                            );
                            let _ = writeln!(
                                out,
                                "    <g clip-path=\"url(#{id})\" data-layer=\"{}\">",
                                f.layer
                            );
                            for b in crate::gradient::bands(g, frame, f.opacity) {
                                let pts: Vec<String> = b
                                    .polygon
                                    .iter()
                                    .map(|p| {
                                        let q = map(*p);
                                        format!("{},{}", num(q.x), num(q.y))
                                    })
                                    .collect();
                                let c = b.colour.map(|v| v.round().clamp(0.0, 255.0) as u8);
                                let _ = writeln!(
                                    out,
                                    "      <polygon points=\"{}\" fill=\"{}\" fill-opacity=\"{}\" stroke=\"none\"/>",
                                    pts.join(" "),
                                    hex(c),
                                    num(b.alpha)
                                );
                            }
                            out.push_str("    </g>\n");
                            continue;
                        }
                    }
                };
                let mut attrs = format!(
                    "fill=\"{}\" fill-rule=\"evenodd\" stroke=\"none\" data-layer=\"{}\"",
                    paint, f.layer
                );
                if f.opacity < 1.0 {
                    let _ = write!(attrs, " fill-opacity=\"{}\"", num(f.opacity));
                }
                let _ = writeln!(out, "    <path {attrs} d=\"{}\"/>", d.trim_start());
            }
            if group.is_some() {
                out.push_str("    </g>\n");
            }
            out.push_str("  </g>\n");
        }
        for layer in band.layers {
            if layer.paths.is_empty() {
                continue;
            }
            let _ = writeln!(
                out,
                "  <g id=\"layer-{id}\" data-name=\"{name}\" data-operation=\"{op:?}\"{blend}>",
                blend = blend_attrs(layer),
                id = layer.id,
                name = escape(&layer.name),
                op = layer.operation.kind(),
            );
            for painted in layer.painted() {
                match painted {
                    Painted::One(p, paint) => write_path(&mut out, layer, p, &paint, "    ", &map),
                    // Opaque strokes faded together (#619).
                    Painted::Merged { opacity, paths } => {
                        let _ = writeln!(out, "    <g opacity=\"{}\">", num(opacity));
                        for (p, paint) in paths {
                            write_path(&mut out, layer, p, &paint, "      ", &map);
                        }
                        out.push_str("    </g>\n");
                    }
                }
            }
            out.push_str(
                "  </g>
",
            );
        }
    }
    out.push_str(
        "</svg>
",
    );
    out.into_bytes()
}

/// A layer group's blend mode and opacity (#459); nothing at the defaults.
fn blend_attrs(l: &crate::pipeline::ExportLayer) -> String {
    let mut s = String::new();
    if l.opacity < 1.0 {
        let _ = write!(s, " opacity=\"{}\"", num(l.opacity));
    }
    if !l.blend.is_normal() {
        // CSS spells the modes in lower case.
        let _ = write!(
            s,
            " style=\"mix-blend-mode:{}\"",
            l.blend.name().to_lowercase()
        );
    }
    s
}

/// One path of `layer` as an element, in `paint`, indented by `pad`.
fn write_path(
    out: &mut String,
    layer: &crate::pipeline::ExportLayer,
    p: &crate::pipeline::ExportPath,
    paint: &Paint,
    pad: &str,
    map: &impl Fn(Vec2) -> Vec2,
) {
    // An inside/outside stroke is written as its filled outline
    // (#428): SVG centres every stroke.
    if let Some(loops) = layer.outline(p) {
        let mut d = String::new();
        for l in &loops {
            write_loop(&mut d, l, map);
        }
        let [r, g, b] = paint.stroke;
        let mut attrs = format!("fill=\"#{r:02x}{g:02x}{b:02x}\" stroke=\"none\"");
        if paint.opacity < 1.0 {
            let _ = write!(attrs, " opacity=\"{}\"", num(paint.opacity));
        }
        if let Some(pen) = paint.pen {
            let _ = write!(attrs, " data-pen=\"{pen}\"");
        }
        let _ = writeln!(out, "{pad}<path {attrs} d=\"{}\"/>", d.trim_start());
        return;
    }
    // On every shape, not the group (see the module docs: Cricut).
    let style = paint_attrs(paint);
    if let [seg] = p.segs.as_slice()
        && let Shape::Circle(c) = seg.shape
    {
        let c0 = map(c.center);
        let _ = writeln!(
            out,
            "{pad}<circle {style} cx=\"{}\" cy=\"{}\" r=\"{}\"/>",
            num(c0.x),
            num(c0.y),
            num(c.radius)
        );
        return;
    }
    let start = map(p.start());
    let mut d = format!("M {} {}", num(start.x), num(start.y));
    for s in &p.segs {
        write_seg(&mut d, s, map);
    }
    if p.closed {
        d.push_str(" Z");
    }
    let _ = writeln!(out, "{pad}<path {style} d=\"{d}\"/>");
}

/// Presentation attributes for one shape (SPEC §7, #284): a Draw layer's
/// object style, or a machine layer's colour and hairline.
fn paint_attrs(p: &Paint) -> String {
    let hex = |[r, g, b]: [u8; 3]| format!("#{r:02x}{g:02x}{b:02x}");
    let mut s = format!(
        "fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"",
        hex(p.stroke),
        num(p.width)
    );
    if p.opacity < 1.0 {
        let _ = write!(s, " opacity=\"{}\"", num(p.opacity));
    }
    if let Some(pen) = p.pen {
        // A Draw layer's object style: its caps and joins too (#428). SVG's
        // defaults (butt, miter) differ from Locus's (round), so they are
        // always written.
        let cap = match p.line.cap {
            Cap::Butt => "butt",
            Cap::Round => "round",
            Cap::Square => "square",
        };
        let _ = write!(s, " stroke-linecap=\"{cap}\"");
        match p.line.join {
            Join::Round => s.push_str(" stroke-linejoin=\"round\""),
            Join::Bevel => s.push_str(" stroke-linejoin=\"bevel\""),
            Join::Miter { limit } => {
                let _ = write!(
                    s,
                    " stroke-linejoin=\"miter\" stroke-miterlimit=\"{}\"",
                    num(limit)
                );
            }
        }
        if let Some(d) = p.line.dash {
            let arr: Vec<String> = d.pattern().iter().map(|v| num(*v)).collect();
            let _ = write!(s, " stroke-dasharray=\"{}\"", arr.join(" "));
            if d.phase != 0.0 {
                let _ = write!(s, " stroke-dashoffset=\"{}\"", num(d.phase));
            }
        }
        let _ = write!(s, " data-pen=\"{pen}\"");
    }
    s
}

/// A `<linearGradient>` or `<radialGradient>` for `g` (#436), in the
/// region's frame: `userSpaceOnUse` with a transform from the unit frame
/// to the drawing, so it matches the canvas exactly. `None` for conic,
/// which SVG 1.1 can't express.
fn gradient_def(
    id: &str,
    g: &locus_doc::gradient::Gradient,
    frame: &locus_doc::gradient::Frame,
    map: &dyn Fn(Vec2) -> Vec2,
) -> Option<String> {
    use locus_doc::gradient::GradientKind;
    let o = map(frame.origin);
    let ax = map(frame.origin + frame.ax) - o;
    let ay = map(frame.origin + frame.ay) - o;
    let m = format!(
        "matrix({} {} {} {} {} {})",
        num(ax.x),
        num(ax.y),
        num(ay.x),
        num(ay.y),
        num(o.x),
        num(o.y)
    );
    let stops: String = g
        .stops
        .iter()
        .map(|s| {
            let [r, gg, b] = s.colour;
            format!(
                "      <stop offset=\"{}\" stop-color=\"#{r:02x}{gg:02x}{b:02x}\" stop-opacity=\"{}\"/>\n",
                num(s.pos),
                num(s.opacity)
            )
        })
        .collect();
    let (a, d) = (g.from, g.to - g.from);
    match g.kind {
        GradientKind::Linear => Some(format!(
            "    <linearGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" gradientTransform=\"{m}\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\">\n{stops}    </linearGradient>\n",
            num(a.x),
            num(a.y),
            num(g.to.x),
            num(g.to.y)
        )),
        GradientKind::Radial | GradientKind::Elliptical { .. } => {
            let ratio = match g.kind {
                GradientKind::Elliptical { ratio } => ratio,
                _ => 1.0,
            };
            let r = d.length();
            // The ellipse: about `from`, turned to `to`, squashed by ratio.
            let ang = d.y.atan2(d.x).to_degrees();
            Some(format!(
                "    <radialGradient id=\"{id}\" gradientUnits=\"userSpaceOnUse\" gradientTransform=\"{m} translate({} {}) rotate({}) scale(1 {})\" cx=\"0\" cy=\"0\" r=\"{}\">\n{stops}    </radialGradient>\n",
                num(a.x),
                num(a.y),
                num(ang),
                num(ratio),
                num(r)
            ))
        }
        GradientKind::Conic => None,
    }
}

/// One closed loop of a region fill as path data: a lone circle as two
/// half arcs, anything else segment by segment.
fn write_loop(d: &mut String, p: &crate::pipeline::ExportPath, map: &impl Fn(Vec2) -> Vec2) {
    if let [seg] = p.segs.as_slice()
        && let Shape::Circle(c) = seg.shape
    {
        let a = map(c.center + Vec2::new(c.radius, 0.0));
        let b = map(c.center - Vec2::new(c.radius, 0.0));
        let r = num(c.radius);
        let _ = write!(
            d,
            " M {ax} {ay} A {r} {r} 0 1 0 {bx} {by} A {r} {r} 0 1 0 {ax} {ay} Z",
            ax = num(a.x),
            ay = num(a.y),
            bx = num(b.x),
            by = num(b.y),
        );
        return;
    }
    let start = map(p.start());
    let _ = write!(d, " M {} {}", num(start.x), num(start.y));
    for s in &p.segs {
        write_seg(d, s, map);
    }
    d.push_str(" Z");
}

fn write_seg(d: &mut String, s: &PathSeg, map: &impl Fn(Vec2) -> Vec2) {
    let end = map(s.end());
    match s.shape {
        Shape::Line(_) => {
            let _ = write!(d, " L {} {}", num(end.x), num(end.y));
        }
        Shape::Arc(a) => {
            let r = a.radius();
            // CCW sweep in the Y-up document; the arc's own sweep, whichever way it is traversed.
            let sweep = a.sweep();
            let large = u8::from(sweep > PI);
            // The Y flip turns CCW into clockwise on screen (flag 0); a reversed
            // traversal runs the other way (flag 1). The end is projected onto the
            // circle (SPEC §4: only its angle matters) so the SVG arc is exact.
            let flag = u8::from(s.reversed);
            let on_circle = if s.reversed {
                s.end()
            } else {
                a.center + Vec2::from_angle(a.end_angle()) * r
            };
            let end = if s.reversed { end } else { map(on_circle) };
            let _ = write!(
                d,
                " A {r} {r} 0 {large} {flag} {} {}",
                num(end.x),
                num(end.y),
                r = num(r),
            );
        }
        Shape::Cubic(c) => {
            // Travel order: a reversed segment runs the curve backwards.
            let (c1, c2) = if s.reversed {
                (c.c1, c.c0)
            } else {
                (c.c0, c.c1)
            };
            let (c1, c2) = (map(c1), map(c2));
            let _ = write!(
                d,
                " C {} {} {} {} {} {}",
                num(c1.x),
                num(c1.y),
                num(c2.x),
                num(c2.y),
                num(end.x),
                num(end.y)
            );
        }
        Shape::Circle(_) => {}
    }
}

/// Fixed 4-decimal (0.1 µm) formatting with trailing zeros trimmed, so output
/// is stable across platforms and never prints `-0`.
pub(crate) fn num(v: f64) -> String {
    let mut s = format!("{v:.4}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_owned() } else { s }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_document_is_valid_svg() {
        let svg = String::from_utf8(to_svg(&Document::new())).unwrap();
        assert!(svg.contains("width=\"1mm\" height=\"1mm\" viewBox=\"0 0 1 1\""));
        assert!(!svg.contains("<g "));
    }

    /// Regression for #134: Cricut Design Space ignores styles on `<g>`, so
    /// every shape must carry its own fill and stroke.
    #[test]
    fn every_shape_carries_its_own_style() {
        use locus_doc::{Command, Editor, Geom};
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let pt = |ed: &mut Editor, x, y| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, y),
                },
            })
            .unwrap()
            .entities[0]
        };
        let (a, b) = (pt(&mut ed, 0.0, 0.0), pt(&mut ed, 50.0, 0.0));
        let c = pt(&mut ed, 20.0, 20.0);
        for geom in [
            Geom::Line { start: a, end: b },
            Geom::Circle {
                center: c,
                radius: 5.0,
            },
        ] {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom,
            })
            .unwrap();
        }
        let svg = String::from_utf8(to_svg(ed.document())).unwrap();
        let shapes: Vec<&str> = svg
            .lines()
            .filter(|l| l.contains("<path") || l.contains("<circle"))
            .collect();
        assert_eq!(shapes.len(), 2, "{svg}");
        for s in shapes {
            assert!(
                s.contains("fill=\"none\"")
                    && s.contains("stroke=\"#")
                    && s.contains("stroke-width="),
                "shape without its own style: {s}"
            );
        }
        let group = svg.lines().find(|l| l.contains("<g ")).unwrap();
        assert!(
            !group.contains("stroke="),
            "style must not be on the group: {group}"
        );
    }

    #[test]
    fn num_trims() {
        assert_eq!(num(10.0), "10");
        assert_eq!(num(-0.00001), "0");
        assert_eq!(num(1.23456), "1.2346");
    }
}
