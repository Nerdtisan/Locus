// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ellipses as constrained Béziers, and ovoids as tangent arcs (#648, ADR 0023).
//!
//! An ellipse is a centre, four axis ends and two construction axes that
//! bisect each other at right angles, plus four cubic Béziers between the
//! ends. Each handle is held at [`HANDLE`] times the other half-axis from its
//! end, so whatever moves or resizes the axes, the curves stay the same
//! affine image of a circle: an ellipse, with five degrees of freedom.

use crate::{Command, Constraint, EntityId, Geom, LayerId, Style};
use locus_geom::Vec2;

/// Handle length as a share of the other half-axis. The usual `4/3·(√2 − 1)`
/// puts the whole error outside the curve; this value balances it, to about
/// 0.02 % of the radius.
pub const HANDLE: f64 = 0.551_915;

/// Shorter half-axes than this make no ellipse, mm.
const MIN: f64 = 1e-6;

/// The commands that draw one ellipse or ovoid, and the points a caller may want to
/// constrain further (to what the clicks snapped to).
#[derive(Debug, Clone, PartialEq)]
pub struct Made {
    /// To run in order, as one compound.
    pub commands: Vec<Command>,
    pub centre: EntityId,
    /// Where the shape meets its two axes, counter-clockwise from the point
    /// at `centre + half`: `ends[0]`–`ends[2]` is its length and
    /// `ends[1]`–`ends[3]` its width.
    pub ends: [EntityId; 4],
}

/// An ellipse about `centre` with one axis ending at `centre + half` and the
/// other half-axis `other` long, as commands for a document whose next ID is
/// `next` (they name the IDs it will hand out).
///
/// `None` when either half-axis is zero or not finite.
#[must_use]
pub fn ellipse(
    next: u64,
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
    let mut b = Builder::new(next, layer, style);
    let mut add = |construction: bool, geom: Geom| b.add(construction, geom);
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
    let constraints: Vec<_> = constraints.collect();
    Some(b.finish(constraints, o, ends))
}

/// Collects entities, predicting their IDs, then the constraints on them.
struct Builder<'a> {
    commands: Vec<Command>,
    next: u64,
    layer: LayerId,
    style: &'a Style,
}

impl<'a> Builder<'a> {
    fn new(next: u64, layer: LayerId, style: &'a Style) -> Self {
        Self {
            commands: Vec::new(),
            next,
            layer,
            style,
        }
    }

    fn add(&mut self, construction: bool, geom: Geom) -> EntityId {
        self.commands.push(Command::AddEntity {
            layer: self.layer,
            construction,
            style: self.style.clone(),
            geom,
        });
        let id = EntityId::new(self.next);
        self.next += 1;
        id
    }

    fn finish(
        mut self,
        constraints: Vec<Constraint>,
        centre: EntityId,
        ends: [EntityId; 4],
    ) -> Made {
        self.commands.extend(
            constraints
                .into_iter()
                .map(|constraint| Command::AddConstraint { constraint }),
        );
        Made {
            commands: self.commands,
            centre,
            ends,
        }
    }
}

/// An ovoid (egg) about `centre`, its small end at `centre + half`, its big
/// end at `centre - half`, `other` to each side at the big end's centre. The
/// small end's radius is `small` times the big end's.
///
/// Four arcs, tangent where they meet. The big end's diameter is the width,
/// so it can move, turn, and change its length, its width and its small end:
/// six degrees of freedom. Tangency is held by putting both arcs' centres on
/// one line through the joint; a `Tangent` constraint between arcs that share
/// an end has no gradient there.
///
/// `None` unless it is longer than it is wide and `small` is between 0 and 1.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn ovoid(
    next: u64,
    layer: LayerId,
    construction: bool,
    style: &Style,
    centre: Vec2,
    half: Vec2,
    other: f64,
    small: f64,
) -> Option<Made> {
    let u = half.normalized(MIN)?;
    let n = u.perp();
    let length = 2.0 * half.length();
    let (big, little) = (other, other * small);
    let sane = centre.is_finite() && length.is_finite() && other.is_finite();
    if !(sane && other > MIN && small > 0.0 && small < 1.0 && length > 2.0 * other + MIN) {
        return None;
    }
    let (tip_big, tip_small) = (centre - half, centre + half);
    let (c1, c2) = (tip_big + u * big, tip_small - u * little);
    let apart = c1.distance(c2);
    let side = (big * big + apart * apart - little * little) / (2.0 * (big - little));
    let out = n * (side - big);
    // Side centres: each on the far side of the axis from its arc.
    let (s_left, s_right) = (c1 - out, c1 + out);
    let joint = |s: Vec2| Some(s + (c2 - s).normalized(MIN)? * side);
    let (p2_left, p2_right) = (joint(s_left)?, joint(s_right)?);

    let mut b = Builder::new(next, layer, style);
    let point = |b: &mut Builder<'_>, pos: Vec2| b.add(construction, Geom::Point { pos });
    let o = point(&mut b, centre);
    let [c1, c2, s_left, s_right] = [c1, c2, s_left, s_right].map(|p| point(&mut b, p));
    let [p1_left, p1_right] = [
        c1_pos(tip_big, u, big) + n * big,
        c1_pos(tip_big, u, big) - n * big,
    ]
    .map(|p| point(&mut b, p));
    let [p2_left, p2_right] = [p2_left, p2_right].map(|p| point(&mut b, p));
    let [t_big, t_small] = [tip_big, tip_small].map(|p| point(&mut b, p));

    let mut arc = |center, start, end| b.add(construction, Geom::Arc { center, start, end });
    let right = arc(s_right, p1_right, p2_right);
    let small_end = arc(c2, p2_right, p2_left);
    let left = arc(s_left, p2_left, p1_left);
    let big_end = arc(c1, p1_left, p1_right);
    let mut line = |start, end| b.add(true, Geom::Line { start, end });
    let axis = line(t_big, t_small);
    let across = line(p1_right, p1_left);
    let join_left = line(s_left, p2_left);
    let join_right = line(s_right, p2_right);

    let on = |point, curve| Constraint::PointOnCurve { point, curve };
    let constraints = vec![
        Constraint::Equal { a: right, b: left },
        on(c1, across),
        on(s_left, across),
        on(s_right, across),
        on(c2, join_left),
        on(c2, join_right),
        on(c1, axis),
        on(c2, axis),
        on(t_big, big_end),
        on(t_small, small_end),
        Constraint::Midpoint {
            point: o,
            line: axis,
        },
    ];
    Some(b.finish(constraints, o, [t_small, p1_left, t_big, p1_right]))
}

fn c1_pos(tip_big: Vec2, u: Vec2, big: f64) -> Vec2 {
    tip_big + u * big
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dimension, Document, Sketcher};

    fn draw(centre: Vec2, half: Vec2, other: f64) -> (Sketcher, Made) {
        let mut s = Sketcher::new(Document::new());
        let made = ellipse(
            s.document().next_id(),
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
        let layer = Document::default_layer();
        let style = Style::default();
        for (half, other) in [
            (Vec2::ZERO, 10.0),
            (Vec2::new(10.0, 0.0), 0.0),
            (Vec2::new(10.0, 0.0), f64::NAN),
            (Vec2::new(f64::INFINITY, 0.0), 10.0),
        ] {
            assert!(ellipse(1, layer, false, &style, Vec2::ZERO, half, other).is_none());
        }
    }

    fn egg(centre: Vec2, half: Vec2, other: f64, small: f64) -> (Sketcher, Made) {
        let mut s = Sketcher::new(Document::new());
        let made = ovoid(
            s.document().next_id(),
            Document::default_layer(),
            false,
            &Style::default(),
            centre,
            half,
            other,
            small,
        )
        .unwrap();
        s.apply(&Command::Compound {
            label: "Add ovoid".to_owned(),
            commands: made.commands.clone(),
        })
        .unwrap();
        (s, made)
    }

    /// The four arcs, and that each joint has both its arcs' centres on one
    /// line with it, which is what tangent means there.
    fn assert_smooth(s: &Sketcher) {
        let doc = s.document();
        let arcs: Vec<_> = doc
            .entities()
            .iter()
            .filter_map(|(_, e)| match e.geom {
                Geom::Arc { center, start, end } => Some([center, start, end]),
                _ => None,
            })
            .collect();
        assert_eq!(arcs.len(), 4);
        let at = |id| doc.point_pos(id).unwrap();
        for i in 0..4 {
            let (a, b) = (arcs[i], arcs[(i + 1) % 4]);
            assert_eq!(a[2], b[1], "the arcs share their joints");
            let (u, v) = (at(a[0]) - at(a[2]), at(b[0]) - at(a[2]));
            let sine = u.cross(v) / (u.length() * v.length());
            assert!(sine.abs() < 1e-6, "joint {i} has a corner: {sine}");
        }
    }

    #[test]
    fn an_ovoid_has_six_degrees_of_freedom_and_nothing_redundant() {
        for small in [0.3, 0.6, 0.9] {
            let (s, _) = egg(Vec2::new(5.0, 8.0), Vec2::new(30.0, 40.0), 32.0, small);
            let state = s.state();
            assert!(state.converged);
            assert_eq!(state.dof, 6, "{small}");
            assert!(state.redundant.is_empty() && state.conflicts.is_empty());
            assert_smooth(&s);
        }
    }

    #[test]
    fn an_ovoid_is_as_long_and_wide_as_asked() {
        let (s, m) = egg(Vec2::ZERO, Vec2::new(0.0, 70.0), 50.0, 0.6);
        let at = |i: usize| s.document().point_pos(m.ends[i]).unwrap();
        assert!(at(0).distance(Vec2::new(0.0, 70.0)) < 1e-6);
        assert!(at(2).distance(Vec2::new(0.0, -70.0)) < 1e-6);
        assert!((at(1).distance(at(3)) - 100.0).abs() < 1e-6);
    }

    #[test]
    fn resizing_an_ovoid_keeps_it_smooth() {
        let (mut s, m) = egg(Vec2::ZERO, Vec2::new(70.0, 0.0), 50.0, 0.6);
        for (a, b, value) in [(0, 2, 160.0), (1, 3, 90.0)] {
            s.apply(&Command::AddConstraint {
                constraint: Constraint::Distance {
                    a: m.ends[a],
                    b: m.ends[b],
                    dim: Dimension::driving(value),
                },
            })
            .unwrap();
            assert_smooth(&s);
        }
        assert_eq!(s.state().dof, 4);
    }

    #[test]
    fn an_ovoid_must_be_longer_than_it_is_wide() {
        for (half, other, small) in [(50.0, 50.0, 0.6), (30.0, 50.0, 0.6), (70.0, 50.0, 1.0)] {
            let half = Vec2::new(half, 0.0);
            let layer = Document::default_layer();
            let made = ovoid(
                1,
                layer,
                false,
                &Style::default(),
                Vec2::ZERO,
                half,
                other,
                small,
            );
            assert!(made.is_none());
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
