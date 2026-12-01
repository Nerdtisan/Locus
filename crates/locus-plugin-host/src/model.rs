// SPDX-License-Identifier: AGPL-3.0-or-later

//! The export model in plugin terms (#184, §15.2, ADR 0009). Pure data, on
//! every target: exporter and validator plugins get it on desktop and in the
//! web build (ADR 0016).

use crate::types::{Compensation, ExportModel, Layer, Operation, Path, Segment, Shape, Vec2};

fn v(p: locus_geom::Vec2) -> Vec2 {
    Vec2 { x: p.x, y: p.y }
}

fn shape(s: &locus_export::Shape) -> Shape {
    match s {
        locus_export::Shape::Line(l) => Shape::Line {
            a: v(l.a),
            b: v(l.b),
        },
        locus_export::Shape::Arc(a) => Shape::Arc {
            center: v(a.center),
            start: v(a.start),
            end: v(a.end),
        },
        locus_export::Shape::Circle(c) => Shape::Circle {
            center: v(c.center),
            radius: c.radius,
        },
        // `pieces` never returns a cubic; keep the end points as a line.
        locus_export::Shape::Cubic(c) => Shape::Line {
            a: v(c.p0),
            b: v(c.p1),
        },
    }
}

/// The export model in plugin terms. Béziers become the same tangent arcs
/// and lines the DXF writer uses (`Shape::pieces`), since the plugin
/// interface has no cubic (ADR 0009).
#[must_use]
pub fn to_model(m: &locus_export::ExportModel) -> ExportModel {
    ExportModel {
        layers: m
            .layers
            .iter()
            .map(|l| Layer {
                name: l.name.clone(),
                colour: u32::from_be_bytes([0, l.colour[0], l.colour[1], l.colour[2]]),
                operation: operation(l),
                paths: l
                    .paths
                    .iter()
                    .map(|p| Path {
                        segments: p
                            .segs
                            .iter()
                            .flat_map(|s| {
                                // Each piece with its own direction: a
                                // clockwise Bézier piece drawn forwards made
                                // the pen double back.
                                let mut pieces = s.shape.pieces_oriented();
                                if s.reversed {
                                    pieces.reverse();
                                }
                                let reversed = s.reversed;
                                pieces.into_iter().map(move |(piece, back)| Segment {
                                    shape: shape(&piece),
                                    reversed: back != reversed,
                                })
                            })
                            .collect(),
                        closed: p.closed,
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn operation(l: &locus_export::ExportLayer) -> Operation {
    use locus_doc::Operation as D;
    match &l.operation {
        D::Cut(c) => Operation::Cut {
            kerf_width: c.kerf_width,
            compensation: match c.compensation {
                locus_doc::Compensation::None => Compensation::None,
                locus_doc::Compensation::Inside => Compensation::Inside,
                locus_doc::Compensation::Outside => Compensation::Outside,
            },
            passes: c.passes,
        },
        D::Score => Operation::Score,
        D::Engrave(e) => Operation::Engrave {
            hatch_spacing: e.hatch_spacing,
            hatch_angle: e.hatch_angle,
        },
        // The pen is each object's own since M5 (SPEC §4, #287); the plugin
        // API (`locus:plugin@1.0.0`) still has one pen per layer, so the layer
        // reports its first path's pen (the default pen when it has none).
        D::Draw => {
            let paint = l.paths.first().map(|p| l.paint(p));
            let pen = locus_doc::Style::default();
            Operation::Draw {
                pen_number: paint.as_ref().and_then(|p| p.pen).unwrap_or(pen.pen),
                pen_width: paint.map_or(pen.width, |p| p.width),
            }
        }
        D::DragKnife(k) => Operation::DragKnife {
            blade_offset: k.blade_offset,
        },
        D::Reference => Operation::Reference,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use locus_doc::{Command, Document, Editor, Geom};

    /// A plugin gets a Bézier's pieces joined end to end, whichever way the
    /// curve turns: HPGL used to double back on clockwise ones.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn bezier_pieces_join_in_travel_order() {
        let mut ed = Editor::new(Document::new());
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style: locus_doc::Style::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let p = [(-80.0, -10.0), (-15.0, 72.0), (87.0, -84.0), (170.0, 20.0)].map(|(x, y)| {
            add(Geom::Point {
                pos: locus_geom::Vec2::new(x, y),
            })
        });
        add(Geom::Bezier {
            start: p[0],
            start_ctrl: p[1],
            end_ctrl: p[2],
            end: p[3],
        });
        let mut model = locus_export::prepare(ed.document(), false).model;
        for reversed in [false, true] {
            for s in model.layers.iter_mut().flat_map(|l| &mut l.paths) {
                s.segs[0].reversed = reversed;
            }
            let m = to_model(&model);
            let segs = &m.layers[0].paths[0].segments;
            assert!(segs.len() > 4);
            let ends: Vec<(Vec2, Vec2)> = segs
                .iter()
                .map(|s| {
                    let (a, b) = match &s.shape {
                        Shape::Line { a, b } => (a, b),
                        Shape::Arc { start, end, .. } => (start, end),
                        Shape::Circle { center, .. } => (center, center),
                    };
                    let (a, b) = if s.reversed { (b, a) } else { (a, b) };
                    (Vec2 { x: a.x, y: a.y }, Vec2 { x: b.x, y: b.y })
                })
                .collect();
            for w in ends.windows(2) {
                let d = (w[0].1.x - w[1].0.x).hypot(w[0].1.y - w[1].0.y);
                assert!(d < 1e-6, "a jump of {d} mm");
            }
        }
    }
}
