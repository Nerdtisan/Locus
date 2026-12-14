// SPDX-License-Identifier: AGPL-3.0-or-later

//! Artwork for brushes, copied from drawn geometry (#431, ADR 0019 decision
//! 1): the brush keeps a snapshot, so it never follows later edits.

use crate::document::Document;
use crate::entity::Geom;
use crate::error::DocError;
use crate::expand::DEFAULT_EXPAND_TOL;
use crate::ids::EntityId;
use crate::style::Stroke;
use locus_geom::{Aabb, Vec2};
use locus_region::Seg;
use locus_stroke::{
    Align, ArtSeg, ArtShape, Artwork, Cap, Chain, Join, Limits, LineStyle, OutPiece, dashes,
    outline,
};
use std::collections::BTreeSet;

/// Which way on the page runs along the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtDir {
    #[default]
    Right,
    Up,
    Left,
    Down,
}

impl ArtDir {
    fn angle(self) -> f64 {
        core::f64::consts::FRAC_PI_2
            * match self {
                Self::Right => 0.0,
                Self::Up => 1.0,
                Self::Left => 2.0,
                Self::Down => 3.0,
            }
    }
}

fn art_seg(s: &Seg) -> ArtSeg {
    match *s {
        Seg::Line { a, b } => ArtSeg::Line { a, b },
        Seg::Arc {
            center,
            radius,
            start,
            sweep,
        } => ArtSeg::Arc {
            center,
            radius,
            start,
            sweep,
        },
    }
}

/// A curve's piece, in its own direction or back.
fn piece(doc: &Document, id: EntityId, back: bool) -> Option<ArtSeg> {
    let seg = match &doc.entity(id)?.geom {
        Geom::Line { .. } => doc.line(id).map(|l| ArtSeg::Line { a: l.a, b: l.b }),
        Geom::Arc { .. } => doc.arc(id).map(|a| ArtSeg::Arc {
            center: a.center,
            radius: a.radius(),
            start: a.start_angle(),
            sweep: a.sweep(),
        }),
        Geom::Circle { .. } => doc.circle(id).map(|c| ArtSeg::Arc {
            center: c.center,
            radius: c.radius,
            start: 0.0,
            sweep: core::f64::consts::TAU,
        }),
        Geom::Bezier { .. } => doc.cubic(id).map(|c| ArtSeg::Cubic {
            p0: c.p0,
            c0: c.c0,
            c1: c.c1,
            p1: c.p1,
        }),
        Geom::Point { .. } | Geom::Text { .. } => None,
    }?;
    Some(if back { seg.reversed() } else { seg })
}

/// A text contour's pieces, curves kept as cubics.
fn contour_segs(c: &locus_text::Contour) -> Vec<ArtSeg> {
    let mut from = c.start;
    let mut out = Vec::with_capacity(c.segs.len() + 1);
    for s in &c.segs {
        out.push(match *s {
            locus_text::Seg::Line { end } => ArtSeg::Line { a: from, b: end },
            locus_text::Seg::Cubic { c0, c1, end } => ArtSeg::Cubic {
                p0: from,
                c0,
                c1,
                p1: end,
            },
        });
        from = s.end();
    }
    if c.closed && from.distance(c.start) > 1e-9 {
        out.push(ArtSeg::Line {
            a: from,
            b: c.start,
        });
    }
    out
}

/// `l` counter-clockwise (or clockwise, for a hole).
fn wound(l: Vec<ArtSeg>, ccw: bool) -> Vec<ArtSeg> {
    const N: usize = 32;
    let pts: Vec<Vec2> = l
        .iter()
        .flat_map(|s| (0..N).map(move |k| s.at(k as f64 / N as f64)))
        .collect();
    let area: f64 = (0..pts.len())
        .map(|i| pts[i].cross(pts[(i + 1) % pts.len()]))
        .sum();
    if (area > 0.0) == ccw {
        l
    } else {
        l.iter().rev().map(ArtSeg::reversed).collect()
    }
}

fn bbox(s: &ArtSeg) -> Aabb {
    match *s {
        ArtSeg::Line { a, b } => Aabb::from_points(a, b),
        ArtSeg::Arc {
            center,
            radius,
            start,
            sweep,
        } => Seg::Arc {
            center,
            radius,
            start,
            sweep,
        }
        .bbox(),
        ArtSeg::Cubic { p0, c0, c1, p1 } => locus_geom::Cubic::new(p0, c0, c1, p1).bbox(),
    }
}

/// Does `line` draw more than an artwork's plain stroke (round caps and
/// joins, centred) can keep (#618)?
fn styled(line: &LineStyle) -> bool {
    line.cap != Cap::Round
        || line.join != Join::Round
        || line.align != Align::Centre
        || line.machine_styled()
}

/// Does the selection draw a line style a brush can keep (#618)? The Keep
/// line style tick is only offered when it does.
#[must_use]
pub fn has_line_style(doc: &Document, ids: &[EntityId]) -> bool {
    let picked: BTreeSet<EntityId> = ids.iter().copied().collect();
    doc.strokes()
        .iter()
        .any(|s| styled(&s.style.line) && !s.runs(&|id| picked.contains(&id)).is_empty())
}

/// `segs`' stroke in `line` as artwork shapes (#618), the way Expand draws
/// it: a plain dash stays short strokes with a width, so a pen draws one
/// line per dash; anything else (caps, joins, alignment, profiles, brushes,
/// dashes with flat ends) is its filled outline. Each extra stroke keeps its
/// own colour, or `colour`.
fn baked(
    segs: &[Seg],
    closed: bool,
    width: f64,
    line: &LineStyle,
    colour: Option<[u8; 3]>,
    shapes: &mut Vec<ArtShape>,
) -> Result<(), DocError> {
    let limits = Limits::default();
    let err = |e: locus_stroke::StrokeError| {
        DocError::Invalid(format!(
            "keep line style: {e}; untick Keep line style for plain strokes"
        ))
    };
    let chain = Chain {
        segs: segs.to_vec(),
        closed,
    };
    for ls in crate::expand::coloured_strokes(&chain, width, line, &limits).map_err(err)? {
        let colour = ls.colour.or(colour);
        let solid = LineStyle {
            dash: None,
            ..ls.line.clone()
        };
        for c in &ls.chains {
            if styled(&solid) {
                let o = outline(c, ls.width, &ls.line, DEFAULT_EXPAND_TOL, &limits).map_err(err)?;
                let loops: Vec<Vec<ArtSeg>> = o
                    .loops
                    .iter()
                    .map(|l| l.iter().map(out_seg).collect())
                    .collect();
                if !loops.is_empty() {
                    shapes.push(ArtShape {
                        loops,
                        closed: true,
                        width: None,
                        colour,
                    });
                }
                continue;
            }
            let runs = match &ls.line.dash {
                Some(d) => dashes(c, d, &limits).map_err(err)?,
                None => vec![c.clone()],
            };
            for run in runs.into_iter().filter(|r| !r.segs.is_empty()) {
                shapes.push(ArtShape {
                    loops: vec![run.segs.iter().map(art_seg).collect()],
                    closed: run.closed,
                    width: Some(ls.width),
                    colour,
                });
            }
        }
    }
    Ok(())
}

fn out_seg(p: &OutPiece) -> ArtSeg {
    match p {
        OutPiece::Seg(s) => art_seg(s),
        OutPiece::Cubic(c) => ArtSeg::Cubic {
            p0: c.p0,
            c0: c.c0,
            c1: c.c1,
            p1: c.p1,
        },
    }
}

/// How thick Ignore line widths draws every line, as a fraction of the
/// artwork's size (#665): a thin outline at any size.
pub const THIN_LINE: f64 = 0.02;

/// The widest line among the selection's strokes and how far their paths
/// reach (the longer side of their box), in mm; `None` when nothing picked
/// is stroked. Lines wide for the artwork make a heavy brush (#665).
#[must_use]
pub fn line_weight(doc: &Document, ids: &[EntityId]) -> Option<(f64, f64)> {
    let picked: BTreeSet<EntityId> = ids.iter().copied().collect();
    let mut widest: Option<f64> = None;
    let mut reach: Option<Aabb> = None;
    for s in doc.strokes() {
        for (run, _) in s.runs(&|id| picked.contains(&id)) {
            for (id, back) in run {
                let Some(seg) = piece(doc, id, back) else {
                    continue;
                };
                let b = bbox(&seg);
                reach = Some(reach.map_or(b, |r| r.union(b)));
                widest = Some(widest.map_or(s.style.width, |w| w.max(s.style.width)));
            }
        }
    }
    Some((widest?, reach.map(|b| b.width().max(b.height()))?))
}

/// The artwork of `ids`: their region fills, then their strokes, each with
/// its width and colour (a stroke coloured by its layer takes the brushed
/// object's colour). `fill_closed` also fills closed strokes that have no
/// fill of their own. `keep_style` keeps each stroke's line style (dashes,
/// extra strokes, caps, joins, alignment, width profile, brush) as shapes
/// (#618); without it a stroke is its plain path at its width. `dir` runs along the path; the artwork's middle lies
/// on it.
///
/// # Errors
/// [`DocError`] for nothing to copy, no length along the path, or too much.
pub fn artwork(
    doc: &Document,
    ids: &[EntityId],
    dir: ArtDir,
    fill_closed: bool,
    keep_style: bool,
) -> Result<Artwork, DocError> {
    artwork_with(doc, ids, dir, fill_closed, keep_style, false)
}

/// [`artwork`], and with `thin_lines` (Ignore line widths, #665) every line
/// drawn [`THIN_LINE`] of the artwork's size wide whatever its own width,
/// dashes and the like kept. The thin width is stored in the artwork, so the
/// brush needs no setting of its own.
///
/// # Errors
/// As [`artwork`].
pub fn artwork_with(
    doc: &Document,
    ids: &[EntityId],
    dir: ArtDir,
    fill_closed: bool,
    keep_style: bool,
    thin_lines: bool,
) -> Result<Artwork, DocError> {
    let thin = if thin_lines {
        line_weight(doc, ids).map(|(_, across)| across * THIN_LINE)
    } else {
        None
    };
    let picked: BTreeSet<EntityId> = ids.iter().copied().collect();
    let mut shapes: Vec<ArtShape> = Vec::new();
    // Regions whose whole outline is picked bring their fill.
    let regions = crate::regions::regions(doc);
    let fills = crate::region_fill::resolve(doc, &regions);
    let mut filled: BTreeSet<EntityId> = BTreeSet::new();
    let mut kept = false;
    for i in crate::regions::paint_order(doc, &regions) {
        let (Some(r), Some(Some(fill))) = (regions.get(i), fills.get(i)) else {
            continue;
        };
        let Some(colour) = fill.painted() else {
            continue;
        };
        let sources: Vec<EntityId> = std::iter::once(&r.outer)
            .chain(&r.holes)
            .flat_map(|l| l.edges.iter().map(|e| EntityId::new(e.source)))
            .collect();
        if !sources.iter().all(|s| picked.contains(s)) {
            continue;
        }
        filled.extend(r.outer.edges.iter().map(|e| EntityId::new(e.source)));
        let segs = |l: &locus_region::Loop| l.edges.iter().map(|e| art_seg(&e.seg)).collect();
        shapes.push(ArtShape {
            loops: std::iter::once(wound(segs(&r.outer), true))
                .chain(r.holes.iter().map(|h| wound(segs(h), false)))
                .collect(),
            closed: true,
            width: None,
            colour: Some(colour),
        });
    }
    for s in doc.strokes() {
        for (run, closed) in s.runs(&|id| picked.contains(&id)) {
            let segs: Vec<ArtSeg> = run
                .iter()
                .filter_map(|(id, back)| piece(doc, *id, *back))
                .collect();
            if segs.is_empty() {
                continue;
            }
            let colour = match s.style.stroke {
                Stroke::ByLayer => None,
                Stroke::Colour(c) => Some(c),
            };
            if fill_closed && closed && !run.iter().all(|(id, _)| filled.contains(id)) {
                shapes.push(ArtShape {
                    loops: vec![wound(segs.clone(), true)],
                    closed: true,
                    width: None,
                    colour,
                });
            }
            // A line of no width stays unpainted, thin or not.
            let width = match thin {
                Some(t) if s.style.width > 0.0 => t,
                _ => s.style.width,
            };
            if keep_style && width > 0.0 && styled(&s.style.line) {
                // Béziers as biarcs within the Expand tolerance, as Expand.
                let plain: Vec<Seg> = run
                    .iter()
                    .flat_map(|(id, back)| {
                        crate::offset::pieces_within(doc, *id, *back, DEFAULT_EXPAND_TOL * 0.5)
                    })
                    .collect();
                baked(&plain, closed, width, &s.style.line, colour, &mut shapes)?;
                kept = true;
                continue;
            }
            shapes.push(ArtShape {
                loops: vec![segs],
                closed,
                width: (width > 0.0).then_some(width),
                colour,
            });
        }
    }
    // Texts (#613): each outline filled in the text's stroke colour with
    // its counters as holes; a single-line font's strokes as paths.
    for &id in &picked {
        let Some(e) = doc
            .entity(id)
            .filter(|e| matches!(e.geom, Geom::Text { .. }))
        else {
            continue;
        };
        let colour = match e.style.stroke {
            Stroke::ByLayer => None,
            Stroke::Colour(c) => Some(c),
        };
        let (filled, open) = crate::text_regions::placed_shapes(doc, id);
        for group in filled {
            shapes.push(ArtShape {
                loops: group
                    .iter()
                    .enumerate()
                    .map(|(k, c)| wound(contour_segs(c), k == 0))
                    .collect(),
                closed: true,
                width: None,
                colour,
            });
        }
        let width = match thin {
            Some(t) if e.style.width > 0.0 => t,
            _ => e.style.width,
        };
        if width > 0.0 {
            for c in open {
                shapes.push(ArtShape {
                    loops: vec![contour_segs(&c)],
                    closed: false,
                    width: Some(width),
                    colour,
                });
            }
        }
    }
    // A stroke of no width paints nothing.
    shapes.retain(|s| s.closed || s.width.is_some());
    // Turned so `dir` is +x, then moved to start at x = 0 about y = 0.
    let turn = -dir.angle();
    let place = |shapes: &mut Vec<ArtShape>, angle: f64, to: Vec2| {
        for s in shapes.iter_mut().flat_map(|s| s.loops.iter_mut().flatten()) {
            *s = s.placed(1.0, (false, false), angle, to);
        }
    };
    place(&mut shapes, turn, Vec2::ZERO);
    let Some(b) = shapes
        .iter()
        .flat_map(|s| s.loops.iter().flatten())
        .map(bbox)
        .reduce(Aabb::union)
    else {
        return Err(DocError::NothingToDo("new brush from selection"));
    };
    place(
        &mut shapes,
        0.0,
        Vec2::new(-b.min.x, -b.min.y.midpoint(b.max.y)),
    );
    let art = Artwork {
        length: b.width(),
        shapes,
    };
    if art.length < locus_stroke::MIN_ART_LENGTH {
        return Err(DocError::Invalid(
            "the artwork has no length along the path: pick another direction".to_owned(),
        ));
    }
    match art.validate() {
        // Dashes and brushes kept as shapes can be more than a brush holds.
        Err(e @ locus_stroke::StrokeError::Limit { .. }) if kept => Err(DocError::Invalid(
            format!("{e}: untick Keep line style for plain strokes"),
        )),
        r => r.map(|()| art).map_err(Into::into),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::command::{Command, Editor};
    use crate::style::Style;
    use locus_stroke::LineStyle;

    fn add(ed: &mut Editor, geom: Geom, style: &Style) -> EntityId {
        ed.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: style.clone(),
            geom,
        })
        .unwrap()
        .entities[0]
    }

    fn pt(ed: &mut Editor, x: f64, y: f64) -> EntityId {
        let pos = Vec2::new(x, y);
        add(ed, Geom::Point { pos }, &Style::default())
    }

    fn triangle(ed: &mut Editor, style: &Style) -> Vec<EntityId> {
        let p = [
            pt(ed, 100.0, 50.0),
            pt(ed, 106.0, 50.0),
            pt(ed, 100.0, 54.0),
        ];
        (0..3)
            .map(|i| {
                let (start, end) = (p[i], p[(i + 1) % 3]);
                add(ed, Geom::Line { start, end }, style)
            })
            .collect()
    }

    #[test]
    fn artwork_is_moved_to_the_path_and_turned() {
        let mut ed = Editor::new(Document::new());
        let red = Style {
            stroke: Stroke::Colour([255, 0, 0]),
            width: 0.5,
            ..Style::default()
        };
        let ids = triangle(&mut ed, &red);
        let a = artwork(ed.document(), &ids, ArtDir::Right, false, true).unwrap();
        assert_eq!(a.length, 6.0);
        assert_eq!(a.shapes.len(), 1);
        let s = &a.shapes[0];
        assert!(s.closed && s.loops[0].len() == 3);
        assert_eq!((s.width, s.colour), (Some(0.5), Some([255, 0, 0])));
        let ys = s.loops[0].iter().map(|p| p.at(0.0).y);
        assert!((ys.clone().fold(f64::MAX, f64::min) + 2.0).abs() < 1e-12);
        assert!((ys.fold(f64::MIN, f64::max) - 2.0).abs() < 1e-12);
        // Up the page along the path: 4 long, and its right is now below.
        let up = artwork(ed.document(), &ids, ArtDir::Up, true, true).unwrap();
        assert!((up.length - 4.0).abs() < 1e-12);
        assert_eq!(up.shapes.len(), 2, "filled and stroked");
        assert!(up.shapes[0].width.is_none());
        let low = up.shapes[0].loops[0]
            .iter()
            .map(|p| p.at(0.0))
            .fold(Vec2::ZERO, |m, p| if p.y < m.y { p } else { m });
        assert!((low - Vec2::new(0.0, -3.0)).length() < 1e-12);
    }

    #[test]
    fn a_partial_selection_copies_only_that() {
        let mut ed = Editor::new(Document::new());
        let ids = triangle(&mut ed, &Style::default());
        let a = artwork(ed.document(), &ids[..2], ArtDir::Right, true, true).unwrap();
        assert_eq!(a.shapes.len(), 1);
        assert!(!a.shapes[0].closed);
        assert_eq!(a.shapes[0].colour, None, "by layer: the stroke's colour");
        // The vertical side alone has no length that way.
        assert!(artwork(ed.document(), &ids[2..], ArtDir::Right, false, true).is_err());
        assert!(artwork(ed.document(), &ids[2..], ArtDir::Up, false, true).is_ok());
        assert!(artwork(ed.document(), &[], ArtDir::Right, false, true).is_err());
    }

    #[test]
    fn region_fills_come_along() {
        let mut ed = Editor::new(Document::new());
        let ids = triangle(&mut ed, &Style::default());
        let key = crate::regions::regions(ed.document())[0].key.clone();
        ed.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(crate::region_fill::RegionFill::colour([0, 0, 255])),
        })
        .unwrap();
        let a = artwork(ed.document(), &ids, ArtDir::Right, true, true).unwrap();
        assert_eq!(a.shapes.len(), 2);
        assert_eq!(a.shapes[0].colour, Some([0, 0, 255]));
        assert!(a.shapes[0].width.is_none());
        // Without the whole outline, no fill.
        let a = artwork(ed.document(), &ids[..2], ArtDir::Right, false, true).unwrap();
        assert_eq!(a.shapes.len(), 1);
    }

    fn dash() -> locus_stroke::Dash {
        locus_stroke::Dash::new(&[1.0, 0.5], 0.0, locus_stroke::DashAlign::default()).unwrap()
    }

    fn styled(line: LineStyle) -> Style {
        Style {
            width: 0.4,
            line,
            ..Style::default()
        }
    }

    fn filled(a: &Artwork) -> usize {
        a.shapes.iter().filter(|s| s.width.is_none()).count()
    }

    #[test]
    fn a_plain_dash_stays_pen_strokes() {
        // #618: each dash is its own short stroke with the width, so a pen
        // draws one line per dash.
        let mut ed = Editor::new(Document::new());
        let line = LineStyle {
            dash: Some(dash()),
            ..LineStyle::default()
        };
        let ids = triangle(&mut ed, &styled(line));
        let a = artwork(ed.document(), &ids, ArtDir::Right, false, true).unwrap();
        assert!(a.shapes.len() > 5, "{} shapes", a.shapes.len());
        assert!(a.shapes.iter().all(|s| s.width == Some(0.4) && !s.closed));
        // Unticked: today's one plain stroke.
        let plain = artwork(ed.document(), &ids, ArtDir::Right, false, false).unwrap();
        assert_eq!(plain.shapes.len(), 1);
    }

    #[test]
    fn caps_joins_and_alignment_are_baked_as_outlines() {
        for line in [
            LineStyle {
                join: locus_stroke::Join::Bevel,
                ..LineStyle::default()
            },
            LineStyle {
                cap: locus_stroke::Cap::Butt,
                dash: Some(dash()),
                ..LineStyle::default()
            },
            LineStyle {
                align: locus_stroke::Align::Inside,
                ..LineStyle::default()
            },
            LineStyle {
                profile: Some(locus_stroke::ProfilePreset::Bulge.profile(0)),
                ..LineStyle::default()
            },
        ] {
            let mut ed = Editor::new(Document::new());
            let ids = triangle(&mut ed, &styled(line.clone()));
            let a = artwork(ed.document(), &ids, ArtDir::Right, false, true).unwrap();
            assert!(filled(&a) > 0 && filled(&a) == a.shapes.len(), "{line:?}");
        }
    }

    #[test]
    fn a_double_line_keeps_both_strokes() {
        let mut ed = Editor::new(Document::new());
        let line = LineStyle {
            extra: vec![locus_stroke::StrokeLayer {
                // Right of travel: outside this anticlockwise triangle.
                offset: -1.0,
                width: 0.2,
                colour: Some([0, 0, 255]),
                ..locus_stroke::StrokeLayer::default()
            }],
            ..LineStyle::default()
        };
        let ids = triangle(&mut ed, &styled(line));
        let a = artwork(ed.document(), &ids, ArtDir::Right, false, true).unwrap();
        assert!(a.shapes.iter().any(|s| s.colour == Some([0, 0, 255])));
        assert!(a.shapes.iter().any(|s| s.width == Some(0.4)));
        // The outer line makes the artwork taller than the triangle.
        let plain = artwork(ed.document(), &ids, ArtDir::Right, false, false).unwrap();
        assert!(
            a.length > plain.length + 0.5,
            "{} vs {}",
            a.length,
            plain.length
        );
    }

    #[test]
    fn only_a_styled_selection_offers_keep() {
        let mut ed = Editor::new(Document::new());
        let plain = triangle(&mut ed, &Style::default());
        assert!(!has_line_style(ed.document(), &plain));
        let line = LineStyle {
            dash: Some(dash()),
            ..LineStyle::default()
        };
        let dashed = triangle(&mut ed, &styled(line));
        assert!(has_line_style(ed.document(), &dashed));
    }

    #[test]
    fn too_many_kept_dashes_say_what_to_do() {
        // A long line of short dashes is more than an artwork holds.
        let mut ed = Editor::new(Document::new());
        let (a, b) = (pt(&mut ed, 0.0, 0.0), pt(&mut ed, 400.0, 0.0));
        let line = LineStyle {
            dash: Some(locus_stroke::Dash::new(&[0.05, 0.05], 0.0, Default::default()).unwrap()),
            ..LineStyle::default()
        };
        let l = add(&mut ed, Geom::Line { start: a, end: b }, &styled(line));
        let e = artwork(ed.document(), &[l], ArtDir::Right, false, true).unwrap_err();
        assert!(e.to_string().contains("untick Keep line style"), "{e}");
        assert!(artwork(ed.document(), &[l], ArtDir::Right, false, false).is_ok());
    }

    /// #665: a 0.4 mm line on artwork 6 mm across is reported as such, and
    /// Ignore line widths draws every line at a thin fraction of the
    /// artwork's size, dashes kept, the stored artwork carrying it.
    #[test]
    fn ignoring_line_widths_draws_thin_lines() {
        let mut ed = Editor::new(Document::new());
        let dashed = Style {
            width: 0.4,
            line: LineStyle {
                dash: Some(locus_stroke::Dash::new(&[1.0, 0.5], 0.0, Default::default()).unwrap()),
                ..LineStyle::default()
            },
            ..Style::default()
        };
        let ids = triangle(&mut ed, &dashed);
        let (width, across) = line_weight(ed.document(), &ids).unwrap();
        assert!((width - 0.4).abs() < 1e-12 && (across - 6.0).abs() < 1e-12);
        let thin = artwork_with(ed.document(), &ids, ArtDir::Right, false, true, true).unwrap();
        let widths: Vec<_> = thin.shapes.iter().map(|s| s.width).collect();
        assert!(widths.len() > 3, "dashes kept: {}", widths.len());
        assert!(
            widths.iter().all(|w| *w == Some(6.0 * THIN_LINE)),
            "{widths:?}"
        );
        // Off: as before.
        let kept = artwork_with(ed.document(), &ids, ArtDir::Right, false, true, false).unwrap();
        assert_eq!(
            kept,
            artwork(ed.document(), &ids, ArtDir::Right, false, true).unwrap()
        );
        assert!(kept.shapes.iter().all(|s| s.width == Some(0.4)));
        // Plain strokes too.
        let plain = artwork_with(ed.document(), &ids, ArtDir::Right, false, false, true).unwrap();
        assert!(
            plain
                .shapes
                .iter()
                .all(|s| s.width == Some(6.0 * THIN_LINE))
        );
        // Nothing stroked: nothing to weigh.
        assert_eq!(line_weight(ed.document(), &[]), None);
    }

    fn text(ed: &mut Editor, content: &str, font: locus_text::BundledFont) -> EntityId {
        let (anchor, dir) = (pt(ed, 0.0, 0.0), pt(ed, 10.0, 0.0));
        let data = crate::text::TextData::new(
            content,
            locus_text::FontRef::bundled(font),
            20.0,
            locus_text::Align::Left,
            1.0,
            &locus_text::BundledProvider,
        )
        .unwrap();
        let style = Style {
            stroke: Stroke::Colour([10, 20, 30]),
            width: 0.4,
            ..Style::default()
        };
        add(
            ed,
            Geom::Text {
                anchor,
                dir,
                text: Box::new(data),
            },
            &style,
        )
    }

    /// Text becomes artwork (#613): an outline font's letters are filled in
    /// the text's colour with counters as holes; a single-line font's
    /// strokes are paths of the text's width.
    #[test]
    fn text_becomes_artwork() {
        let mut ed = Editor::new(Document::new());
        let id = text(&mut ed, "O", locus_text::BundledFont::Figtree);
        let art = artwork_with(ed.document(), &[id], ArtDir::Right, true, false, false).unwrap();
        assert_eq!(art.shapes.len(), 1);
        let o = &art.shapes[0];
        assert_eq!(
            (o.width, o.colour, o.loops.len()),
            (None, Some([10, 20, 30]), 2)
        );
        assert!(art.length > 5.0);

        let mut ed = Editor::new(Document::new());
        let id = text(&mut ed, "L", locus_text::BundledFont::HersheySans);
        let art = artwork_with(ed.document(), &[id], ArtDir::Right, true, false, false).unwrap();
        assert!(!art.shapes.is_empty());
        assert!(art.shapes.iter().all(|s| s.width == Some(0.4) && !s.closed));
    }
}
