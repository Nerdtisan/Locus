// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scatter brushes (#432, ADR 0019): copies of an artwork placed along a
//! path, evenly or at random within ranges.
//!
//! Every copy draws its size, spacing, offset and rotation from the use's
//! seed, in that order and whether or not they vary, so changing one range
//! leaves the others' numbers as they were.

use crate::art::{Lie, Place, Rail};
use crate::brush::{BrushKind, BrushUse, ScatterSide, Span};
use crate::profile::SplitMix64;
use crate::{Limits, StrokeError};

/// A copy before it is placed.
struct Copy {
    size: f64,
    spacing: f64,
    offset: f64,
    rotation: f64,
}

fn draw(rng: &mut SplitMix64, of: [&Span; 4]) -> Copy {
    let [size, spacing, offset, rotation] = of.map(|r| r.min + (r.max - r.min) * rng.unit());
    Copy {
        size,
        spacing,
        offset,
        rotation,
    }
}

/// The copies along `rail`, in path order.
///
/// # Errors
/// [`StrokeError::Limit`] past `limits.dashes` copies (§6.2.1).
pub(crate) fn places<'a>(
    rail: &Rail<'_>,
    u: &BrushUse,
    kind: &'a BrushKind,
    limits: &Limits,
) -> Result<Vec<Place<'a>>, StrokeError> {
    let BrushKind::Scatter {
        art,
        size,
        spacing,
        offset,
        rotation,
        along,
        side,
        ..
    } = kind
    else {
        return Ok(Vec::new());
    };
    let total = rail.total();
    let mean = (spacing.min + spacing.max) * 0.5 * u.scale;
    let mut rng = SplitMix64(u.seed);
    // Copies until the next would be nearer the end than not; then the
    // spacings are stretched so that the last is on it exactly.
    let mut copies: Vec<(f64, Copy)> = Vec::new();
    let mut s = 0.0;
    loop {
        let c = draw(&mut rng, [size, spacing, offset, rotation]);
        let step = c.spacing * u.scale;
        copies.push((s, c));
        if s >= total - mean * 0.5 {
            break;
        }
        if copies.len() > limits.dashes {
            return Err(StrokeError::Limit {
                what: "scattered copies",
                count: copies.len().max((total / mean).min(1e9) as usize),
            });
        }
        s += step;
    }
    let reached = copies.last().map_or(0.0, |c| c.0);
    let stretch = if reached > 0.0 { total / reached } else { 1.0 };
    // A closed path's last copy would lie on its first.
    if rail.chain.closed && copies.len() > 1 {
        copies.pop();
    }
    // Too short a path for two has its one in the middle.
    let lone = copies.len() == 1 && !rail.chain.closed;
    let half = art.reach().0 * u.scale;
    let place = |(i, (s, c)): (usize, (f64, Copy))| -> Option<Place<'a>> {
        // To one side, the whole copy clears the path (#625).
        let out = c.offset.abs() * u.scale + half * c.size;
        let offset = match side {
            ScatterSide::On => c.offset * u.scale,
            ScatterSide::Left => out,
            ScatterSide::Right => -out,
            ScatterSide::Both if i % 2 == 0 => out,
            ScatterSide::Both => -out,
        };
        let s = if lone { total * 0.5 } else { s * stretch };
        let (p, t) = rail.at(s)?;
        let turned = if *along { t.angle() } else { 0.0 };
        Some(Place::new(
            art,
            Lie::Rigid {
                at: p + t.perp() * offset,
                angle: turned + c.rotation,
                k: u.scale * c.size,
                flip: (u.flip_along, u.flip_across),
            },
        ))
    };
    Ok(copies.into_iter().enumerate().filter_map(place).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Chain;
    use crate::art::{ArtSeg, ArtShape, Artwork};
    use crate::brush::ArtColour;
    use locus_geom::Vec2;
    use locus_region::Seg;

    fn kind(size: Span, spacing: Span, offset: Span, rotation: Span, along: bool) -> BrushKind {
        BrushKind::Scatter {
            side: Default::default(),
            art: Artwork {
                length: 1.0,
                shapes: vec![ArtShape {
                    loops: vec![vec![ArtSeg::Arc {
                        center: Vec2::new(0.5, 0.0),
                        radius: 0.5,
                        start: 0.0,
                        sweep: core::f64::consts::TAU,
                    }]],
                    closed: true,
                    width: None,
                    colour: None,
                }],
            },
            size,
            spacing,
            offset,
            rotation,
            along,
            colour: ArtColour::Keep,
            jitter: crate::jitter::ColourJitter::Off,
            max_colours: crate::jitter::DEFAULT_MAX_COLOURS,
        }
    }

    fn line(len: f64) -> Chain {
        Chain {
            segs: vec![Seg::Line {
                a: Vec2::ZERO,
                b: Vec2::new(0.0, len),
            }],
            closed: false,
        }
    }

    /// (at, angle, size) of each copy.
    fn run(k: &BrushKind, u: &BrushUse, c: &Chain) -> Vec<(Vec2, f64, f64)> {
        let rail = Rail::new(c);
        places(&rail, u, k, &Limits::default())
            .unwrap()
            .iter()
            .filter_map(|p| match p.lie {
                Lie::Rigid { at, angle, k, .. } => Some((at, angle, k)),
                Lie::Along { .. } => None,
            })
            .collect()
    }

    fn fixed(v: f64) -> Span {
        Span { min: v, max: v }
    }

    #[test]
    fn fixed_numbers_space_evenly_from_end_to_end() {
        let k = kind(fixed(1.0), fixed(3.0), fixed(0.5), fixed(0.25), true);
        let u = BrushUse::new(0);
        // 10 mm at 3: three gaps of 3⅓.
        let c = run(&k, &u, &line(10.0));
        assert_eq!(c.len(), 4);
        for (i, (at, angle, size)) in c.iter().enumerate() {
            // Going up, left is -x.
            let want = Vec2::new(-0.5, 10.0 / 3.0 * i as f64);
            assert!(at.distance(want) < 1e-9, "{at:?}");
            assert!((angle - core::f64::consts::FRAC_PI_2 - 0.25).abs() < 1e-9);
            assert!((size - 1.0).abs() < 1e-12);
        }
        // A closed path has one fewer, as evenly.
        let circle = Chain {
            segs: vec![Seg::Arc {
                center: Vec2::ZERO,
                radius: 3.0,
                start: 0.0,
                sweep: core::f64::consts::TAU,
            }],
            closed: true,
        };
        let k = kind(fixed(1.0), fixed(3.0), fixed(0.0), fixed(0.0), false);
        let c = run(&k, &u, &circle);
        assert_eq!(c.len(), 6);
        assert!(c.iter().all(|(_, angle, _)| *angle == 0.0), "page");
        let gap = c[0].0.distance(c[1].0);
        assert!((c[5].0.distance(c[0].0) - gap).abs() < 1e-9);
        // One copy on a path too short for two.
        let c = run(&k, &u, &line(1.0));
        assert_eq!(c.len(), 1);
        assert!(c[0].0.distance(Vec2::new(0.0, 0.5)) < 1e-9);
    }

    #[test]
    fn random_is_seeded_bounded_and_apart() {
        let span = |min, max| Span { min, max };
        let a = kind(
            span(0.5, 1.5),
            span(1.0, 3.0),
            span(-2.0, 2.0),
            span(-1.0, 1.0),
            false,
        );
        let mut u = BrushUse::new(0);
        u.seed = 5;
        let x = run(&a, &u, &line(100.0));
        assert_eq!(x, run(&a, &u, &line(100.0)), "deterministic");
        assert!((30..80).contains(&x.len()));
        for (at, angle, size) in &x {
            assert!(at.x.abs() <= 2.0 && (-1e-9..=100.0 + 1e-9).contains(&at.y));
            assert!((-1.0..=1.0).contains(angle) && (0.5..=1.5).contains(size));
        }
        assert!(x[x.len() - 1].0.y > 100.0 - 1e-9, "to the very end");
        // Changing the rotation range moves nothing.
        let b = kind(
            span(0.5, 1.5),
            span(1.0, 3.0),
            span(-2.0, 2.0),
            fixed(0.0),
            false,
        );
        let y = run(&b, &u, &line(100.0));
        assert_eq!(x.len(), y.len());
        assert!(x.iter().zip(&y).all(|(p, q)| p.0 == q.0 && p.2 == q.2));
        u.seed = 6;
        assert_ne!(x, run(&a, &u, &line(100.0)));
    }

    #[test]
    fn the_count_is_bounded() {
        let k = kind(fixed(1.0), fixed(0.01), fixed(0.0), fixed(0.0), true);
        let c = line(1e6);
        assert!(matches!(
            places(&Rail::new(&c), &BrushUse::new(0), &k, &Limits::default()),
            Err(StrokeError::Limit { .. })
        ));
    }
}
