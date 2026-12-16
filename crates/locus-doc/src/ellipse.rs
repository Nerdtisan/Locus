// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ellipses as constrained Béziers (#648, ADR 0023).
//!
//! An ellipse is a centre, four axis ends and two construction axes that
//! bisect each other at right angles, plus four cubic Béziers between the
//! ends. Each handle is held at [`HANDLE`] times the other half-axis from its
//! end, so whatever moves or resizes the axes, the curves stay the same
//! affine image of a circle: an ellipse, with five degrees of freedom.

use crate::{Command, Constraint, Document, EntityId, Geom, LayerId, Style};
use locus_geom::Vec2;

/// Handle length as a share of the other half-axis. The usual `4/3·(√2 − 1)`
/// puts the whole error outside the curve; this value balances it, to about
/// 0.02 % of the radius.
pub const HANDLE: f64 = 0.551_915;

/// Shorter half-axes than this make no ellipse, mm.
const MIN: f64 = 1e-6;

/// The commands that draw one ellipse, and the points a caller may want to
/// constrain further (to what the clicks snapped to).
#[derive(Debug, Clone, PartialEq)]
pub struct Made {
    /// To run in order, as one compound.
    pub commands: Vec<Command>,
    pub centre: EntityId,
    /// The axis ends, counter-clockwise from the one at `centre + half`.
    pub ends: [EntityId; 4],
}

/// An ellipse about `centre` with one axis ending at `centre + half` and the
/// other half-axis `other` long, as commands for `doc` as it is now (they name
/// the IDs `doc` will hand out next).
///
/// `None` when either half-axis is zero or not finite.
#[must_use]
pub fn ellipse(
    doc: &Document,
    layer: LayerId,
    construction: bool,
    style: &Style,
    centre: Vec2,
    half: Vec2,
    other: f64,
) -> Option<Made> {
    let v = half.normalized(MIN)?.perp() * other;
    if !(other.is_finite() && other > MIN && centre.is_finite() && half.is_finite()) {
        return None;
    }
    let mut commands = Vec::new();
    let mut next = doc.next_id();
    let mut add = |construction: bool, geom: Geom| {
        commands.push(Command::AddEntity {
            layer,
            construction,
            style: style.clone(),
            geom,
        });
        let id = EntityId::new(next);
        next += 1;
        id
    };
    let out = [half, v, -half, -v];
    let o = add(construction, Geom::Point { pos: centre });
    let ends = out.map(|d| add(construction, Geom::Point { pos: centre + d }));
    let axes = [0, 1].map(|i| {
        add(
            true,
            Geom::Line {
                start: ends[i],
                end: ends[i + 2],
            },
        )
    });
    let mut held = Vec::new();
    for i in 0..4 {
        let j = (i + 1) % 4;
        let c0 = add(
            construction,
            Geom::Point {
                pos: centre + out[i] + out[j] * HANDLE,
            },
        );
        let c1 = add(
            construction,
            Geom::Point {
                pos: centre + out[j] + out[i] * HANDLE,
            },
        );
        add(
            construction,
            Geom::Bezier {
                start: ends[i],
                start_ctrl: c0,
                end_ctrl: c1,
                end: ends[j],
            },
        );
        held.push((c0, ends[i], ends[j]));
        held.push((c1, ends[j], ends[i]));
    }
    let constraints = axes
        .map(|line| Constraint::Midpoint { point: o, line })
        .into_iter()
        .chain([Constraint::Perpendicular {
            a: axes[0],
            b: axes[1],
        }])
        .chain(
            held.into_iter()
                .map(|(point, from, b)| Constraint::ScaledOffset {
                    point,
                    from,
                    a: o,
                    b,
                    factor: HANDLE,
                }),
        );
    commands.extend(constraints.map(|constraint| Command::AddConstraint { constraint }));
    Some(Made {
        commands,
        centre: o,
        ends,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dimension, Sketcher};

    fn draw(centre: Vec2, half: Vec2, other: f64) -> (Sketcher, Made) {
        let mut s = Sketcher::new(Document::new());
        let made = ellipse(
            s.document(),
            Document::default_layer(),
            false,
            &Style::default(),
            centre,
            half,
            other,
        )
        .unwrap();
        s.apply(&Command::Compound {
            label: "Add ellipse".to_owned(),
            commands: made.commands.clone(),
        })
        .unwrap();
        (s, made)
    }

    /// The furthest any point of the four curves is from the true ellipse
    /// with the axes the document has now, mm.
    fn deviation(s: &Sketcher, m: &Made) -> f64 {
        let doc = s.document();
        let at = |id| doc.point_pos(id).unwrap();
        let o = at(m.centre);
        let (u, v) = (at(m.ends[0]) - o, at(m.ends[1]) - o);
        let (a, b) = (u.length(), v.length());
        let mut worst: f64 = 0.0;
        let mut curves = 0;
        for (id, e) in doc.entities().iter() {
            if !matches!(e.geom, Geom::Bezier { .. }) {
                continue;
            }
            curves += 1;
            let c = doc.cubic(id).unwrap();
            for k in 0..=400 {
                let p = c.eval(f64::from(k) / 400.0) - o;
                let (x, y) = (p.dot(u) / a, p.dot(v) / b);
                // Nearest point of the true ellipse, by Newton on its angle.
                let mut t = (y / b).atan2(x / a);
                for _ in 0..30 {
                    let (sn, cs) = t.sin_cos();
                    let (ex, ey) = (a * cs - x, b * sn - y);
                    let f = -ex * a * sn + ey * b * cs;
                    let df = a * a * sn * sn + b * b * cs * cs - ex * a * cs - ey * b * sn;
                    if df.abs() < 1e-18 {
                        break;
                    }
                    t -= f / df;
                }
                let (sn, cs) = t.sin_cos();
                worst = worst.max((a * cs - x).hypot(b * sn - y));
            }
        }
        assert_eq!(curves, 4);
        worst
    }

    #[test]
    fn an_ellipse_has_five_degrees_of_freedom_and_nothing_redundant() {
        let (s, _) = draw(Vec2::new(30.0, -10.0), Vec2::new(40.0, 30.0), 20.0);
        let state = s.state();
        assert!(state.converged);
        assert_eq!(state.dof, 5);
        assert!(state.redundant.is_empty() && state.conflicts.is_empty());
    }

    #[test]
    fn stays_within_two_hundredths_of_a_percent() {
        // 1000 mm long, from a circle to a sliver.
        for minor in [500.0, 400.0, 250.0, 100.0, 25.0] {
            let (s, m) = draw(Vec2::ZERO, Vec2::new(500.0, 0.0), minor);
            let d = deviation(&s, &m);
            assert!(d < 500.0 * 2.0e-4, "{minor}: {d} mm");
        }
    }

    #[test]
    fn resizing_an_axis_keeps_it_an_ellipse() {
        let (mut s, m) = draw(Vec2::ZERO, Vec2::new(100.0, 0.0), 60.0);
        for (a, b, value) in [(0, 2, 320.0), (1, 3, 50.0)] {
            s.apply(&Command::AddConstraint {
                constraint: Constraint::Distance {
                    a: m.ends[a],
                    b: m.ends[b],
                    dim: Dimension::driving(value),
                },
            })
            .unwrap();
        }
        assert_eq!(s.state().dof, 3);
        let doc = s.document();
        let at = |id| doc.point_pos(id).unwrap();
        assert!((at(m.ends[0]).distance(at(m.ends[2])) - 320.0).abs() < 1e-5);
        assert!((at(m.ends[1]).distance(at(m.ends[3])) - 50.0).abs() < 1e-5);
        assert!(deviation(&s, &m) < 160.0 * 2.0e-4);
    }

    #[test]
    fn degenerate_axes_make_nothing() {
        let doc = Document::new();
        let layer = Document::default_layer();
        let style = Style::default();
        for (half, other) in [
            (Vec2::ZERO, 10.0),
            (Vec2::new(10.0, 0.0), 0.0),
            (Vec2::new(10.0, 0.0), f64::NAN),
            (Vec2::new(f64::INFINITY, 0.0), 10.0),
        ] {
            assert!(ellipse(&doc, layer, false, &style, Vec2::ZERO, half, other).is_none());
        }
    }

    #[test]
    fn a_factor_that_is_not_a_sane_number_is_refused() {
        let (mut s, m) = draw(Vec2::ZERO, Vec2::new(100.0, 0.0), 60.0);
        for factor in [f64::NAN, f64::INFINITY, 1.0e9] {
            let refused = s.apply(&Command::AddConstraint {
                constraint: Constraint::ScaledOffset {
                    point: m.ends[0],
                    from: m.ends[1],
                    a: m.ends[2],
                    b: m.ends[3],
                    factor,
                },
            });
            assert!(refused.is_err(), "{factor}");
        }
    }
}
