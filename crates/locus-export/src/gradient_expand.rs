// SPDX-License-Identifier: AGPL-3.0-or-later

//! Expand a gradient to geometry (#436, ADR 0019 decision 4): stepped bands
//! (plain curves dividing the region, each band filled in one colour) or its
//! machine hatch as plain lines. Each is one [`Command`] (one undo step)
//! made of the ordinary commands, so nothing here touches the document.

use locus_doc::gradient::{Frame, Gradient, GradientKind, region_frame};
use locus_doc::region_fill::{RegionFill, interior_point};
use locus_doc::{Command, Document, Editor, EntityId, Fill, Geom, LayerId, LineStyle, Style};
use locus_geom::{Cubic, EXPORT_TOL, Line, Piece, Vec2};
use locus_region::{Area, BoolOp, Edge, Loop, Region, RegionKey, SNAP, Seg};

use crate::gradient_hatch::{area_of, hatch};
use crate::ops::crossings;
use crate::pipeline::Shape;

/// Bands by default (ADR 0019 decision 4), and the range accepted.
pub const DEFAULT_BANDS: u32 = 8;
pub const MIN_BANDS: u32 = 2;
pub const MAX_BANDS: u32 = 64;

/// What the gradient becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpandGradient {
    /// This many bands, each in the gradient's colour at its middle.
    Bands(u32),
    /// Its machine hatch, as lines.
    Hatch,
}

/// The command that expands the gradient on region `key`, or why not.
///
/// # Errors
/// A sentence for the user.
pub fn expand_gradient(
    doc: &Document,
    key: &RegionKey,
    what: ExpandGradient,
) -> Result<Command, String> {
    let regions = locus_doc::regions::regions(doc);
    let fills = locus_doc::region_fill::resolve(doc, &regions);
    let (r, fill) = regions
        .iter()
        .zip(&fills)
        .find(|(r, _)| r.key == *key)
        .ok_or("The region is gone")?;
    let fill = fill
        .as_ref()
        .filter(|f| f.painted().is_some() && f.gradient.is_some())
        .ok_or("Pick a region with a gradient")?;
    let g = fill
        .gradient
        .as_deref()
        .ok_or("Pick a region with a gradient")?;
    let layer = locus_doc::regions::layer_of(doc, r).ok_or("The region is gone")?;
    if doc.layer(layer).is_some_and(|l| l.locked) {
        return Err("The region's layer is locked".to_owned());
    }
    let frame = region_frame(r, g).ok_or("The region is too thin for a gradient")?;
    if matches!(what, ExpandGradient::Bands(_)) && locus_doc::text_regions::is_text(doc, r) {
        // Letters aren't split by other curves (#538).
        return Err(
            "A letter's gradient can't be split into bands; Expand to hatch works".to_owned(),
        );
    }
    match what {
        ExpandGradient::Bands(n) => bands(doc, r, fill, g, &frame, layer, n),
        ExpandGradient::Hatch => {
            let lines = hatch(area_of(r), g, &frame, fill.opacity).map_err(|e| {
                format!(
                    "This gradient is too dense to hatch ({} lines): set Dark spacing to {:.2} mm or more",
                    e.lines, e.fits
                )
            })?;
            if lines.is_empty() {
                return Err("This gradient has no hatch: choose Hatch under On machines".to_owned());
            }
            let edges: Vec<Edge> = lines
                .iter()
                .filter_map(|p| p.segs.first())
                .filter_map(|s| match s.shape {
                    Shape::Line(l) => Some(Edge {
                        seg: Seg::Line { a: l.a, b: l.b },
                        source: 0,
                    }),
                    _ => None,
                })
                .collect();
            let mut commands = entities(doc, r, layer, &edges)?;
            // The region keeps no fill: the lines are the fill now.
            commands.push(Command::SetRegionFill {
                regions: vec![key.clone()],
                fill: doc.region_fill(key).is_none().then_some(RegionFill {
                    fill: Fill::None,
                    opacity: 1.0,
                    gradient: None,
                    halftone: None,
                }),
            });
            Ok(Command::Compound {
                label: "Expand gradient to hatch".to_owned(),
                commands,
            })
        }
    }
}

fn bands(
    doc: &Document,
    r: &Region,
    fill: &RegionFill,
    g: &Gradient,
    frame: &Frame,
    layer: LayerId,
    n: u32,
) -> Result<Command, String> {
    if !(MIN_BANDS..=MAX_BANDS).contains(&n) {
        return Err(format!("Choose {MIN_BANDS} to {MAX_BANDS} bands"));
    }
    let mut commands = entities(doc, r, layer, &dividers(r, g, frame, n))?;
    // The bands' regions, as the new curves make them.
    let mut ed = Editor::new(doc.clone());
    ed.apply(&Command::Compound {
        label: String::new(),
        commands: commands.clone(),
    })
    .map_err(|e| e.to_string())?;
    if doc.region_fill(&r.key).is_some() {
        commands.push(Command::SetRegionFill {
            regions: vec![r.key.clone()],
            fill: None,
        });
    }
    let after = ed.document();
    for piece in locus_doc::regions::regions(after) {
        let Some(p) = interior_point(&piece) else {
            continue;
        };
        if locus_doc::regions::layer_of(after, &piece) != Some(layer) || !r.contains(p) {
            continue;
        }
        let t = g.param(frame.to_frame(p)).clamp(0.0, 1.0);
        let band = (t * f64::from(n)).floor().min(f64::from(n - 1));
        let (c, a) = g.colour((band + 0.5) / f64::from(n));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let colour = c.map(|v| v.round().clamp(0.0, 255.0) as u8);
        commands.push(Command::SetRegionFill {
            regions: vec![piece.key],
            fill: Some(RegionFill {
                fill: Fill::Colour(colour),
                opacity: (fill.opacity * a).clamp(0.0, 1.0),
                gradient: None,
                halftone: None,
            }),
        });
    }
    Ok(Command::Compound {
        label: "Expand gradient to bands".to_owned(),
        commands,
    })
}

/// The curves between the bands, inside the region.
fn dividers(r: &Region, g: &Gradient, f: &Frame, n: u32) -> Vec<Edge> {
    let d = g.to - g.from;
    let b = r.outer.bbox();
    let far = |p: Vec2| {
        b.map_or(0.0, |b| {
            p.distance(b.min.lerp(b.max, 0.5)) + b.min.distance(b.max)
        })
    };
    let to_page = |v: Vec2| f.to_page(v) - f.to_page(Vec2::ZERO);
    let mut out = Vec::new();
    match g.kind {
        GradientKind::Linear => {
            let Some(u) = to_page(d.perp()).normalized(0.0) else {
                return out;
            };
            for i in 1..n {
                let p = f.to_page(g.from + d * (f64::from(i) / f64::from(n)));
                let l = far(p);
                out.extend(inside(r, Line::new(p - u * l, p + u * l)));
            }
        }
        GradientKind::Conic => {
            let p = f.to_page(g.from);
            for i in 0..n {
                let turn = std::f64::consts::TAU * f64::from(i) / f64::from(n);
                if let Some(u) = to_page(d.rotated(turn)).normalized(0.0) {
                    out.extend(inside(r, Line::new(p, p + u * far(p))));
                }
            }
        }
        GradientKind::Radial | GradientKind::Elliptical { .. } => {
            let ratio = match g.kind {
                GradientKind::Elliptical { ratio } => ratio,
                _ => 1.0,
            };
            let region = Area {
                loops: area_of(r).loops,
            };
            for i in 1..n {
                let t = f64::from(i) / f64::from(n);
                let ring = Area {
                    loops: vec![ellipse(g, f, t, ratio)],
                };
                let cut = locus_region::boolean(&ring, &region, BoolOp::Intersect);
                out.extend(
                    cut.edges()
                        .filter(|e| {
                            let m = e.seg.at(0.5);
                            e.seg.length() > SNAP
                                && region.edges().all(|b| b.seg.distance(m) > SNAP)
                        })
                        .copied(),
                );
            }
        }
    }
    out
}

/// The round gradient's curve at `t`, on the page (its frame may stretch it
/// to an ellipse), as lines and arcs within the export tolerance.
fn ellipse(g: &Gradient, f: &Frame, t: f64, ratio: f64) -> Loop {
    /// The handle length of a quarter circle drawn as a cubic.
    const K: f64 = 0.552_284_749_830_793_6;
    let d = (g.to - g.from) * t;
    let v = d.perp() * ratio;
    let at = |x: f64, y: f64| f.to_page(g.from + d * x + v * y);
    let quarters = [
        [(1.0, 0.0), (1.0, K), (K, 1.0), (0.0, 1.0)],
        [(0.0, 1.0), (-K, 1.0), (-1.0, K), (-1.0, 0.0)],
        [(-1.0, 0.0), (-1.0, -K), (-K, -1.0), (0.0, -1.0)],
        [(0.0, -1.0), (K, -1.0), (1.0, -K), (1.0, 0.0)],
    ];
    let mut edges = Vec::new();
    for q in quarters {
        let [p0, c0, c1, p1] = q.map(|(x, y)| at(x, y));
        for (piece, back) in Cubic::new(p0, c0, c1, p1).to_pieces_oriented(EXPORT_TOL) {
            let seg = match piece {
                Piece::Line(l) => Seg::Line { a: l.a, b: l.b },
                Piece::Arc(a) => {
                    let arc = Seg::Arc {
                        center: a.center,
                        radius: a.radius(),
                        start: a.start_angle(),
                        sweep: a.sweep(),
                    };
                    if back { arc.reversed() } else { arc }
                }
            };
            edges.push(Edge { seg, source: 0 });
        }
    }
    let l = Loop { edges };
    if l.area() < 0.0 { l.reversed() } else { l }
}

/// The parts of `l` inside the region.
fn inside(r: &Region, l: Line) -> Vec<Edge> {
    let len = l.a.distance(l.b);
    if len <= SNAP {
        return Vec::new();
    }
    let mut cuts: Vec<f64> = std::iter::once(&r.outer)
        .chain(&r.holes)
        .flat_map(|lp| &lp.edges)
        .flat_map(|e| crossings(&l, &e.seg))
        .map(|q| q.distance(l.a) / len)
        .chain([0.0, 1.0])
        .collect();
    cuts.sort_by(f64::total_cmp);
    cuts.windows(2)
        .filter(|w| (w[1] - w[0]) * len > EXPORT_TOL)
        .filter(|w| r.contains(l.a.lerp(l.b, (w[0] + w[1]) / 2.0)))
        .map(|w| Edge {
            seg: Seg::Line {
                a: l.a.lerp(l.b, w[0]),
                b: l.a.lerp(l.b, w[1]),
            },
            source: 0,
        })
        .collect()
}

/// Commands that add `edges` as plain curves on `layer`, in the pen and
/// colour of the region's outline, sharing points where they meet.
fn entities(
    doc: &Document,
    r: &Region,
    layer: LayerId,
    edges: &[Edge],
) -> Result<Vec<Command>, String> {
    if edges.len() * 4 > locus_doc::MAX_INSTANCE_ENTITIES {
        return Err(
            "This would make too many curves: use fewer bands or a wider spacing".to_owned(),
        );
    }
    let style = r
        .outer
        .edges
        .first()
        .and_then(|e| doc.entity(EntityId::new(e.source)))
        .map_or_else(Style::default, |e| Style {
            line: LineStyle::default(),
            ..e.style.clone()
        });
    Ok(curves(layer, edges, &style, doc.next_id()))
}

/// Commands that add `edges` as plain curves on `layer` in `style`, the
/// first with ID `next`, sharing points where they meet. Arcs run
/// counter-clockwise (SPEC §4); a full turn is a circle.
pub(crate) fn curves(layer: LayerId, edges: &[Edge], style: &Style, next: u64) -> Vec<Command> {
    let mut next = next;
    let mut commands = Vec::new();
    let mut points: std::collections::HashMap<(i64, i64), EntityId> =
        std::collections::HashMap::new();
    let mut add = |commands: &mut Vec<Command>, geom: Geom, style: Style| {
        let id = EntityId::new(next);
        next += 1;
        commands.push(Command::AddEntity {
            layer,
            construction: false,
            geom,
            style,
        });
        id
    };
    for e in edges {
        let mut point = |p: Vec2, commands: &mut Vec<Command>| {
            #[allow(clippy::cast_possible_truncation)]
            let key = ((p.x / SNAP).round() as i64, (p.y / SNAP).round() as i64);
            *points
                .entry(key)
                .or_insert_with(|| add(commands, Geom::Point { pos: p }, Style::default()))
        };
        let geom = match e.seg {
            Seg::Line { a, b } => {
                let (start, end) = (point(a, &mut commands), point(b, &mut commands));
                Geom::Line { start, end }
            }
            Seg::Arc {
                center,
                radius,
                sweep,
                ..
            } if sweep.abs() >= std::f64::consts::TAU - 1e-9 => Geom::Circle {
                center: point(center, &mut commands),
                radius,
            },
            Seg::Arc { center, sweep, .. } => {
                let (p, q) = (e.seg.start(), e.seg.end());
                // Arcs run counter-clockwise (SPEC §4).
                let (p, q) = if sweep >= 0.0 { (p, q) } else { (q, p) };
                Geom::Arc {
                    center: point(center, &mut commands),
                    start: point(p, &mut commands),
                    end: point(q, &mut commands),
                }
            }
        };
        add(&mut commands, geom, style.clone());
    }
    commands
}
