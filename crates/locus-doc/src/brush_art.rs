// SPDX-License-Identifier: AGPL-3.0-or-later

//! Artwork for brushes, copied from drawn geometry (#431, ADR 0019 decision
//! 1): the brush keeps a snapshot, so it never follows later edits.

use crate::document::Document;
use crate::entity::Geom;
use crate::error::DocError;
use crate::ids::EntityId;
use crate::style::Stroke;
use locus_geom::{Aabb, Vec2};
use locus_region::Seg;
use locus_stroke::{ArtSeg, ArtShape, Artwork};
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

/// The artwork of `ids`: their region fills, then their strokes, each with
/// its width and colour (a stroke coloured by its layer takes the brushed
/// object's colour). `fill_closed` also fills closed strokes that have no
/// fill of their own. `dir` runs along the path; the artwork's middle lies
/// on it.
///
/// # Errors
/// [`DocError`] for nothing to copy, no length along the path, or too much.
pub fn artwork(
    doc: &Document,
    ids: &[EntityId],
    dir: ArtDir,
    fill_closed: bool,
) -> Result<Artwork, DocError> {
    let picked: BTreeSet<EntityId> = ids.iter().copied().collect();
    let mut shapes: Vec<ArtShape> = Vec::new();
    // Regions whose whole outline is picked bring their fill.
    let regions = crate::regions::regions(doc);
    let fills = crate::region_fill::resolve(doc, &regions);
    let mut filled: BTreeSet<EntityId> = BTreeSet::new();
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
            shapes.push(ArtShape {
                loops: vec![segs],
                closed,
                width: (s.style.width > 0.0).then_some(s.style.width),
                colour,
            });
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
    art.validate()?;
    Ok(art)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::command::{Command, Editor};
    use crate::style::Style;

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
        let a = artwork(ed.document(), &ids, ArtDir::Right, false).unwrap();
        assert_eq!(a.length, 6.0);
        assert_eq!(a.shapes.len(), 1);
        let s = &a.shapes[0];
        assert!(s.closed && s.loops[0].len() == 3);
        assert_eq!((s.width, s.colour), (Some(0.5), Some([255, 0, 0])));
        let ys = s.loops[0].iter().map(|p| p.at(0.0).y);
        assert!((ys.clone().fold(f64::MAX, f64::min) + 2.0).abs() < 1e-12);
        assert!((ys.fold(f64::MIN, f64::max) - 2.0).abs() < 1e-12);
        // Up the page along the path: 4 long, and its right is now below.
        let up = artwork(ed.document(), &ids, ArtDir::Up, true).unwrap();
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
        let a = artwork(ed.document(), &ids[..2], ArtDir::Right, true).unwrap();
        assert_eq!(a.shapes.len(), 1);
        assert!(!a.shapes[0].closed);
        assert_eq!(a.shapes[0].colour, None, "by layer: the stroke's colour");
        // The vertical side alone has no length that way.
        assert!(artwork(ed.document(), &ids[2..], ArtDir::Right, false).is_err());
        assert!(artwork(ed.document(), &ids[2..], ArtDir::Up, false).is_ok());
        assert!(artwork(ed.document(), &[], ArtDir::Right, false).is_err());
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
        let a = artwork(ed.document(), &ids, ArtDir::Right, true).unwrap();
        assert_eq!(a.shapes.len(), 2);
        assert_eq!(a.shapes[0].colour, Some([0, 0, 255]));
        assert!(a.shapes[0].width.is_none());
        // Without the whole outline, no fill.
        let a = artwork(ed.document(), &ids[..2], ArtDir::Right, false).unwrap();
        assert_eq!(a.shapes.len(), 1);
    }
}
