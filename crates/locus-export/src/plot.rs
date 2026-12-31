// SPDX-License-Identifier: AGPL-3.0-or-later

//! Wide strokes on pen plotters (#578, ADR 0019 decision 4): a pen draws
//! lines of its own width, so a stroke wider than the pen is plotted as its
//! outline, half a pen inside the edge, and hatch lines a pen apart that
//! fill it. Parts no wider than the pen are plotted along the path itself.
//!
//! The outline is inset, so the ink ends where the stroke does. The hatch
//! starts from the outline's line, so no gap wider than the pen is left,
//! and it is only drawn where the outline alone leaves paper showing.

use crate::ops::scan_even_odd;
use crate::pipeline::{ExportLayer, ExportModel, ExportPath, Paint, chain_path, path_chain};
use locus_doc::{EntityId, LayerId, Operation, PlotFill};
use locus_geom::Vec2;
use locus_region::{Area, Edge, Join, Loop};
use locus_stroke::{Chain, Limits, LineStyle, PathMap, art_parts, dashes, sub_chain};

/// Most hatch lines in one job (SPEC §6.2.1): past it, strokes are plotted
/// as outlines only, with a warning.
pub const MAX_PLOT_LINES: usize = 50_000;
/// Bounds the work of one stroke: rows or samples times outline pieces.
const MAX_WORK: f64 = 2e7;
/// A traced edge the pen leaves bare for less than this many pens is a
/// corner, not a thin part.
const CORNER_PENS: f64 = 4.0;
/// The hatch's angle.
const ANGLE: f64 = core::f64::consts::FRAC_PI_4;

/// Replaces the Draw layers' strokes wider than `pen` mm by what a pen that
/// wide draws. Returns the objects whose fill was left out.
pub fn plot_strokes(model: &mut ExportModel, pen: f64) -> Vec<(LayerId, EntityId)> {
    if !(pen.is_finite() && pen > 0.0) {
        return Vec::new();
    }
    let wide = |w: f64, line: &LineStyle| w > pen || line.shaped();
    let wanted = |l: &ExportLayer| {
        matches!(l.operation, Operation::Draw)
            && l.plot_fill != PlotFill::Centreline
            && l.paths.iter().any(|p| {
                let paint = l.paint(p);
                wide(paint.width, &paint.line) || !paint.line.extra.is_empty()
            })
    };
    if !model.layers.iter().any(wanted) {
        return Vec::new();
    }
    *model = model.with_extra_strokes();
    let mut left = MAX_PLOT_LINES;
    let mut unfilled = Vec::new();
    for l in &mut model.layers {
        if !wanted(l) {
            continue;
        }
        let mut out = Vec::new();
        for mut p in std::mem::take(&mut l.paths) {
            let mut paint = l.paint(&p);
            // The extra strokes are paths of their own by now.
            paint.line.extra.clear();
            let drawn = if paint.hatch || !wide(paint.width, &paint.line) {
                None
            } else {
                // Over the bounds, it is drawn along its path, as before.
                stroke(&p, &paint, pen, l.plot_fill == PlotFill::OutlineHatch)
            };
            let Some(s) = drawn else {
                p.paint = Some(paint);
                out.push(p);
                continue;
            };
            out.extend(s.lines);
            match s.hatch {
                Some(h) if h.len() <= left => {
                    left -= h.len();
                    out.extend(h);
                }
                _ => unfilled.extend(p.segs.first().map(|g| (l.id, g.entity))),
            }
        }
        l.paths = out;
    }
    unfilled
}

pub(crate) struct Plotted {
    pub(crate) lines: Vec<ExportPath>,
    /// `None` when there would be too many.
    pub(crate) hatch: Option<Vec<ExportPath>>,
}

/// `path` as a pen draws it: outline, hatch, and the path itself where the
/// stroke is no wider than the pen. Artwork (#431) is drawn shape by shape:
/// its strokes as strokes, its filled shapes as outline and hatch.
fn stroke(path: &ExportPath, paint: &Paint, pen: f64, fill: bool) -> Option<Plotted> {
    let entity = path.segs.first()?.entity;
    let job = Job {
        entity,
        pen,
        fill,
        paint,
    };
    let chain = path_chain(path);
    let limits = Limits::default();
    if let Some(parts) = art_parts(&chain, &paint.line, locus_geom::EXPORT_TOL, &limits) {
        let mut all = Plotted {
            lines: Vec::new(),
            hatch: Some(Vec::new()),
        };
        for p in parts.ok()? {
            if p.width.is_some_and(|w| w <= pen) {
                all.lines.extend(
                    p.paths
                        .iter()
                        .filter_map(|c| chain_path(c, entity, job.ink(false))),
                );
                continue;
            }
            // A shape thinner than the pen in places is traced there. Sharp
            // corners aren't: the pen would ink past them.
            let edge: Vec<Chain> = p
                .area
                .loops
                .iter()
                .map(|l| Chain {
                    segs: l.edges.iter().map(|e| e.seg).collect(),
                    closed: true,
                })
                .collect();
            let one = job.area(&p.area, Some(edge), true)?;
            all.lines.extend(one.lines);
            all.hatch = match (all.hatch, one.hatch) {
                (Some(mut a), Some(b)) => {
                    a.extend(b);
                    Some(a)
                }
                _ => None,
            };
        }
        return Some(all);
    }
    let area = locus_stroke::expand(&chain, paint.width, &paint.line, &limits).ok()?;
    // A plain stroke wider than the pen has no thin part.
    let thin = if paint.line.shaped() {
        Some(match &paint.line.dash {
            Some(d) => dashes(&chain, d, &limits).ok()?,
            None => vec![chain],
        })
    } else {
        None
    };
    job.area(&area, thin, false)
}

/// What is drawn, and with which pen.
pub(crate) struct Job<'a> {
    pub(crate) entity: EntityId,
    pub(crate) pen: f64,
    pub(crate) fill: bool,
    pub(crate) paint: &'a Paint,
}

impl Job<'_> {
    fn ink(&self, hatch: bool) -> Paint {
        Paint {
            width: self.pen,
            line: LineStyle::default(),
            hatch,
            ..self.paint.clone()
        }
    }

    /// `area` as outline and hatch, with `thin` drawn where they leave it
    /// bare; `traced` when that is the shape's own edge.
    pub(crate) fn area(
        &self,
        area: &Area,
        thin: Option<Vec<Chain>>,
        traced: bool,
    ) -> Option<Plotted> {
        let pen = self.pen;
        let inset = locus_region::offset(area, -pen / 2.0, Join::Round);
        let mut lines: Vec<ExportPath> = inset
            .loops
            .iter()
            .filter_map(|l| {
                let c = Chain {
                    segs: l.edges.iter().map(|e| e.seg).collect(),
                    closed: true,
                };
                chain_path(&c, self.entity, self.ink(false))
            })
            .collect();
        let mut hatch = Some(Vec::new());
        if self.fill {
            // Where the outline's pen doesn't reach, and half a pen round it.
            let gap = locus_region::offset(area, -pen, Join::Round);
            if !gap.loops.is_empty() {
                let mut gap = locus_region::offset(&gap, pen / 2.0, Join::Round);
                for e in gap.loops.iter_mut().flat_map(|l| &mut l.edges) {
                    e.source = self.entity.get();
                }
                let edges = gap.edges().count() as f64;
                let rows = gap
                    .loops
                    .iter()
                    .filter_map(Loop::bbox)
                    .reduce(locus_geom::Aabb::union)
                    .map_or(0.0, |b| b.min.distance(b.max) / pen);
                hatch = (rows <= MAX_PLOT_LINES as f64 && rows * edges <= MAX_WORK).then(|| {
                    let mut h = scan_even_odd(gap, pen, ANGLE);
                    for p in &mut h {
                        p.paint = Some(self.ink(true));
                    }
                    h
                });
            }
        }
        if let Some(runs) = thin {
            let inked = locus_region::offset(&inset, pen / 2.0, Join::Round);
            lines.extend(
                thin_parts(runs, &inked, pen)
                    .iter()
                    .filter(|c| {
                        let traced = traced && !inked.is_empty();
                        !traced || PathMap::new(c).length() > CORNER_PENS * pen
                    })
                    .filter_map(|c| chain_path(c, self.entity, self.ink(false))),
            );
        }
        Some(Plotted { lines, hatch })
    }
}

/// The parts of `runs` the outline's pen leaves bare.
fn thin_parts(runs: Vec<Chain>, inked: &Area, pen: f64) -> Vec<Chain> {
    let edges: Vec<&Edge> = inked.edges().collect();
    if edges.is_empty() {
        return runs;
    }
    let slack = pen * 0.02;
    let bare = |q: Vec2| {
        inked.loops.iter().map(|l| l.winding(q)).sum::<i32>() == 0
            && edges.iter().all(|e| e.seg.distance(q) > slack)
    };
    let mut out = Vec::new();
    for run in runs {
        let map = PathMap::new(&run);
        let len = map.length();
        if !(len.is_finite() && len > 0.0) {
            continue;
        }
        let most = (MAX_WORK / edges.len() as f64).clamp(16.0, 100_000.0);
        let n = (len / (pen / 4.0)).ceil().clamp(2.0, most) as usize;
        let at = |s: f64| map.at(s / len).is_some_and(|(q, _)| bare(q));
        let mut start = at(0.0).then_some(0.0);
        for i in 1..=n {
            let (a, b) = (len * (i - 1) as f64 / n as f64, len * i as f64 / n as f64);
            if at(b) == start.is_some() {
                continue;
            }
            // Where it changes, to a hundredth of the pen.
            let (mut lo, mut hi) = (a, b);
            while hi - lo > pen * 0.01 {
                let mid = lo.midpoint(hi);
                if at(mid) == start.is_some() {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            match start.take() {
                Some(s) => out.push(sub_chain(&run, s, hi)),
                None => start = Some(lo),
            }
        }
        match start {
            Some(0.0) => out.push(run),
            Some(s) => out.push(sub_chain(&run, s, len)),
            None => {}
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::pipeline::{PathSeg, Shape};
    use locus_doc::{Cap, Dash, DashAlign, Stroke, StrokeLayer, Style, WidthProfile};
    use locus_geom::Line;
    use locus_stroke::ProfilePreset;

    const PEN: f64 = 0.5;

    /// A 20 mm line in `style` on a Draw layer.
    fn model(style: Style) -> ExportModel {
        let mut l = ExportLayer::new(LayerId::new(1), "L".into(), [0; 3], Operation::Draw);
        let e = EntityId::new(7);
        l.styles.insert(e, style);
        l.paths = l.chain(vec![PathSeg {
            entity: e,
            shape: Shape::Line(Line::new(Vec2::ZERO, Vec2::new(20.0, 0.0))),
            reversed: false,
        }]);
        ExportModel {
            layers: vec![l],
            ..ExportModel::default()
        }
    }

    fn style(width: f64) -> Style {
        let mut s = Style {
            width,
            pen: 3,
            stroke: Stroke::Colour([9, 8, 7]),
            ..Style::default()
        };
        s.line.cap = Cap::Butt;
        s
    }

    fn plot(s: Style) -> Vec<ExportPath> {
        let mut m = model(s);
        assert!(plot_strokes(&mut m, PEN).is_empty());
        m.layers.swap_remove(0).paths
    }

    /// Is `q` within half a pen of something drawn?
    fn inked(paths: &[ExportPath], q: Vec2) -> bool {
        paths.iter().any(|p| {
            path_chain(p)
                .segs
                .iter()
                .any(|s| s.distance(q) <= PEN / 2.0 + 1e-3)
        })
    }

    /// Everything inside the stroke is inked and nothing beyond its edge;
    /// `half(x)` is half the stroke's width at `x`, none in a gap.
    fn covers(paths: &[ExportPath], half: impl Fn(f64) -> f64) {
        for i in 0..200 {
            let x = 0.3 + f64::from(i) * 0.097;
            let h = half(x);
            if h.is_nan() {
                continue;
            }
            for k in -30..=30 {
                let y = f64::from(k) * 0.1;
                if y.abs() < h - 0.03 {
                    assert!(inked(paths, Vec2::new(x, y)), "bare at {x} {y}");
                }
                // A pen can't draw thinner than itself.
                if y.abs() > h.max(PEN / 2.0) + 0.05 {
                    assert!(!inked(paths, Vec2::new(x, y)), "over at {x} {y}");
                }
            }
        }
    }

    #[test]
    fn up_to_the_pens_width_is_one_centreline() {
        for w in [0.1, PEN] {
            let p = plot(style(w));
            assert_eq!(p.len(), 1);
            assert!(!p[0].closed && p[0].segs.len() == 1);
        }
    }

    #[test]
    fn a_wide_stroke_is_its_outline_and_hatch() {
        let p = plot(style(3.0));
        covers(&p, |_| 1.5);
        let hatch = |p: &ExportPath| p.paint.as_ref().unwrap().hatch;
        assert_eq!(p.iter().filter(|p| !hatch(p)).count(), 1, "one outline");
        assert!(p.iter().filter(|p| hatch(p)).count() > 20);
        for q in &p {
            let paint = q.paint.as_ref().unwrap();
            assert_eq!(paint.width, PEN);
            assert_eq!(paint.pen, Some(3));
            assert_eq!(paint.stroke, [9, 8, 7]);
            assert!(paint.line.is_default());
        }
    }

    /// Up to twice the pen, the outline's two sides already meet.
    #[test]
    fn a_stroke_the_outline_covers_has_no_hatch() {
        for w in [PEN * 1.05, PEN * 1.5, PEN * 2.0] {
            let p = plot(style(w));
            assert!(p.iter().all(|p| !p.paint.as_ref().unwrap().hatch), "{w}");
            covers(&p, |_| w / 2.0);
        }
        covers(&plot(style(PEN * 2.3)), |_| PEN * 1.15);
    }

    /// A taper is filled where it is wide and runs out along its path.
    #[test]
    fn a_taper_ends_in_a_single_line() {
        let mut s = style(3.0);
        let taper: WidthProfile = ProfilePreset::TaperEnd.profile(0);
        s.line.profile = Some(taper.clone());
        let p = plot(s);
        covers(&p, |x| {
            let pts = &taper.points;
            let u = x / 20.0;
            let k = pts.windows(2).position(|w| u <= w[1].t).unwrap();
            let (a, b) = (pts[k], pts[k + 1]);
            let t = (u - a.t) / (b.t - a.t);
            1.5 * (a.left + (b.left - a.left) * t * t * (3.0 - 2.0 * t))
        });
        assert!(inked(&p, Vec2::new(19.9, 0.0)), "to the tip");
        assert!(
            p.iter()
                .any(|q| !q.closed && !q.paint.as_ref().unwrap().hatch)
        );
    }

    #[test]
    fn dashes_and_extra_strokes_fill_too() {
        let mut s = style(2.0);
        s.line.dash = Some(Dash::new(&[4.0, 4.0], 0.0, DashAlign::Exact).unwrap());
        let p = plot(s);
        covers(&p, |x| {
            let x = x % 8.0;
            if (0.2..3.8).contains(&x) {
                1.0
            } else if x > 4.1 && x < 7.9 {
                -1.0
            } else {
                // By a dash's end: a round pen rounds its corners.
                f64::NAN
            }
        });
        let mut s = style(0.2);
        s.line.extra = vec![StrokeLayer {
            offset: 2.0,
            width: 1.6,
            ..StrokeLayer::default()
        }];
        let p = plot(s);
        for k in -7..=7 {
            assert!(inked(&p, Vec2::new(10.0, 2.0 + f64::from(k) * 0.1)), "{k}");
        }
        assert!(inked(&p, Vec2::new(10.0, 0.0)));
        assert!(!inked(&p, Vec2::new(10.0, 0.7)));
    }

    #[test]
    fn the_layer_can_turn_the_fill_off() {
        let mut m = model(style(3.0));
        m.layers[0].plot_fill = PlotFill::Outline;
        plot_strokes(&mut m, PEN);
        assert_eq!(m.layers[0].paths.len(), 1);
        assert!(m.layers[0].paths[0].closed);
        let mut m = model(style(3.0));
        m.layers[0].plot_fill = PlotFill::Centreline;
        let before = m.clone();
        plot_strokes(&mut m, PEN);
        assert_eq!(m, before);
    }

    /// Bounded: a hair-thin pen on a huge stroke keeps the outline and says
    /// so; a bad pen does nothing.
    #[test]
    fn too_many_lines_keep_the_outline() {
        let mut m = model(style(90.0));
        let left = plot_strokes(&mut m, 1e-4);
        assert_eq!(left, vec![(LayerId::new(1), EntityId::new(7))]);
        assert!(m.layers[0].paths.len() < 5);
        for pen in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut m = model(style(3.0));
            let before = m.clone();
            plot_strokes(&mut m, pen);
            assert_eq!(m, before);
        }
    }
}
