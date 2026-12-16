// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Star tool's geometry, options and rounding (#624, SPEC §6.1),
//! independent of the GUI.

use locus_doc::{Command, Constraint, Document, Editor, EntityId, Geom};
use locus_geom::Vec2;

/// Fewest and most points of a star.
pub const POINTS: std::ops::RangeInclusive<usize> = 3..=100;

/// Shorter than this is "the same place".
const MIN: f64 = 1e-6;

/// What the next star will look like, apart from where and how big.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    pub points: usize,
    /// Inner radius as a fraction of the outer one.
    pub ratio: f64,
    /// Fillet radius of the points, mm; 0 is sharp.
    pub round_points: f64,
    /// Fillet radius of the corners between the points, mm; 0 is sharp.
    pub round_inner: f64,
}

impl Options {
    const fn sharp(points: usize, ratio: f64) -> Self {
        Self {
            points,
            ratio,
            round_points: 0.0,
            round_inner: 0.0,
        }
    }

    /// The same with every value within what the tool accepts.
    #[must_use]
    pub fn clamped(self) -> Self {
        let round = |r: f64| {
            if r.is_finite() {
                r.clamp(0.0, 1e4)
            } else {
                0.0
            }
        };
        Self {
            points: self.points.clamp(*POINTS.start(), *POINTS.end()),
            ratio: if self.ratio.is_finite() {
                self.ratio.clamp(0.01, 0.99)
            } else {
                Self::default().ratio
            },
            round_points: round(self.round_points),
            round_inner: round(self.round_inner),
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        PRESETS[0].1
    }
}

/// The dialog's presets: they only fill in the options.
pub const PRESETS: [(&str, Options); 4] = [
    ("5-point star", Options::sharp(5, 0.38)),
    ("6-point star", Options::sharp(6, 0.58)),
    ("Burst", Options::sharp(16, 0.75)),
    (
        "Badge",
        Options {
            points: 12,
            ratio: 0.88,
            round_points: 1.0,
            round_inner: 0.0,
        },
    ),
];

/// The `2 * points` corners of a star about `centre`, counter-clockwise, a
/// point of the star first and towards `towards`: points at the distance of
/// `towards`, the corners between them at `inner`. `None` for a zero radius,
/// an inner radius that isn't between zero and the outer one, or a point
/// count outside [`POINTS`].
pub fn vertices(centre: Vec2, towards: Vec2, points: usize, inner: f64) -> Option<Vec<Vec2>> {
    if !POINTS.contains(&points) {
        return None;
    }
    let d = towards - centre;
    let outer = d.length();
    if !outer.is_finite() || outer < MIN || !(inner > MIN && inner < outer - MIN) {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    let step = core::f64::consts::PI / points as f64;
    Some(
        (0..2 * points)
            .map(|k| {
                let r = if k % 2 == 0 { outer } else { inner };
                #[allow(clippy::cast_precision_loss)]
                let a = d.angle() + step * k as f64;
                centre + Vec2::from_angle(a) * r
            })
            .collect(),
    )
}

/// `sharp` (the command that draws a sharp star with `options.points`
/// points) with its corners rounded as `options` says, still one command.
/// All fillets of one kind share a radius: the first carries the dimension
/// and the others are equal to it, so that one dimension resizes them all.
///
/// `None` when a rounding doesn't fit.
pub fn rounded(doc: &Document, sharp: Command, options: Options) -> Option<Command> {
    if options.round_points <= 0.0 && options.round_inner <= 0.0 {
        return Some(sharp);
    }
    let Command::Compound {
        label,
        mut commands,
    } = sharp
    else {
        return Some(sharp);
    };
    let mut editor = Editor::new(doc.clone());
    let made = editor
        .apply(&Command::Compound {
            label: label.clone(),
            commands: commands.clone(),
        })
        .ok()?;
    let lines: Vec<EntityId> = made
        .entities
        .iter()
        .copied()
        .filter(|id| {
            editor
                .document()
                .entity(*id)
                .is_some_and(|e| matches!(e.geom, Geom::Line { .. }))
        })
        .collect();
    let n = lines.len();
    if n != 2 * options.points {
        return None;
    }
    // Corner k is where line k - 1 ends and line k starts.
    let mut first: [Option<EntityId>; 2] = [None, None];
    for k in 0..n {
        let kind = k % 2;
        let radius = [options.round_points, options.round_inner][kind];
        if radius <= 0.0 {
            continue;
        }
        let (a, b) = (lines[(k + n - 1) % n], lines[k]);
        // At some ratios the two edges run straight on: nothing to round.
        if straight(editor.document(), a, b) {
            continue;
        }
        let plan = locus_doc::corner::fillet(editor.document(), a, b, radius).ok()?;
        let Command::Compound { commands: step, .. } = plan.command else {
            return None;
        };
        let mut arc = None;
        let step: Vec<Command> = step
            .into_iter()
            .map(|c| match c {
                Command::AddConstraint {
                    constraint: Constraint::Radius { curve, dim },
                } => {
                    arc = Some(curve);
                    Command::AddConstraint {
                        constraint: match first[kind] {
                            Some(a) => Constraint::Equal { a, b: curve },
                            None => Constraint::Radius { curve, dim },
                        },
                    }
                }
                other => other,
            })
            .collect();
        first[kind] = first[kind].or(arc);
        editor
            .apply(&Command::Compound {
                label: label.clone(),
                commands: step.clone(),
            })
            .ok()?;
        commands.extend(step);
    }
    Some(Command::Compound { label, commands })
}

fn straight(doc: &Document, a: EntityId, b: EntityId) -> bool {
    let dir = |id: EntityId| match doc.entity(id)?.geom {
        Geom::Line { start, end } => (doc.point_pos(end)? - doc.point_pos(start)?).normalized(MIN),
        _ => None,
    };
    match (dir(a), dir(b)) {
        (Some(u), Some(v)) => u.cross(v).abs() < MIN && u.dot(v) > 0.0,
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn corners_alternate_between_the_two_radii() {
        let c = Vec2::new(3.0, -2.0);
        for (points, inner) in [(3, 2.0), (5, 7.6), (100, 19.0)] {
            let v = vertices(c, c + Vec2::new(0.0, 20.0), points, inner).unwrap();
            assert_eq!(v.len(), 2 * points);
            assert!(v[0].approx_eq(c + Vec2::new(0.0, 20.0), 1e-9));
            let edge = v[0].distance(v[1]);
            for (k, p) in v.iter().enumerate() {
                let r = if k % 2 == 0 { 20.0 } else { inner };
                assert!((p.distance(c) - r).abs() < 1e-9);
                assert!((p.distance(v[(k + 1) % v.len()]) - edge).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn degenerate_stars_are_refused() {
        let at =
            |points, outer: f64, inner| vertices(Vec2::ZERO, Vec2::new(outer, 0.0), points, inner);
        assert!(at(2, 10.0, 4.0).is_none());
        assert!(at(101, 10.0, 4.0).is_none());
        assert!(at(5, 0.0, 4.0).is_none());
        assert!(at(5, 10.0, 0.0).is_none());
        assert!(at(5, 10.0, 10.0).is_none());
        assert!(at(5, 10.0, 12.0).is_none());
        assert!(at(5, 10.0, f64::NAN).is_none());
    }

    #[test]
    fn options_are_kept_in_range() {
        let o = Options {
            points: 1000,
            ratio: f64::NAN,
            round_points: -3.0,
            round_inner: f64::INFINITY,
        }
        .clamped();
        assert_eq!(o, Options::sharp(100, 0.38));
        for (name, p) in PRESETS {
            assert_eq!(p.clamped(), p, "{name}");
        }
    }
}
