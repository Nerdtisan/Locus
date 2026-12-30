// SPDX-License-Identifier: AGPL-3.0-or-later
//! Halftone fills (SPEC §6.3, #1043): a region filled with dots, or lines,
//! whose size gives lighter and darker tones.
//!
//! The dots sit on a square grid laid from the region's **frame** (the
//! gradient's, [`crate::gradient::Frame`]), so a moved shape keeps its
//! pattern; spacing and sizes are millimetres and don't scale with it. A
//! dot's size is a circle's diameter, a square's side, a diamond's diagonal
//! or a line's width. Squares and diamonds stand **upright in the frame**,
//! whatever the grid's angle (owner, #1043), so each looks like its name.
//! Upright shapes on a turned grid come closer than the spacing says, so
//! they are drawn no larger than [`Halftone::dot_limit`]; the stored sizes
//! are kept.
//!
//! The dots themselves are made in `locus-export`, one function for every
//! view.

use crate::error::DocError;
use locus_geom::Vec2;
use serde::{Deserialize, Serialize};

/// The least gap left between neighbouring dots, mm, so that dots cut as
/// holes don't break a sheet apart.
pub const MIN_DOT_GAP: f64 = 0.1;
/// Nothing narrower than this is made, mm: a small dot, or what is left of a
/// dot cut off at the outline.
pub const MIN_DOT: f64 = 0.05;
/// The material kept between holes and round them unless it is changed, mm.
pub const DEFAULT_KEEP: f64 = 0.5;
/// The range of the spacing, mm.
pub const MIN_SPACING: f64 = 0.2;
pub const MAX_SPACING: f64 = 1000.0;
/// The largest angle either way, degrees.
pub const MAX_ANGLE: f64 = 360.0;

/// The shape of a dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DotPattern {
    #[default]
    Circle,
    Square,
    Diamond,
    /// Strips along the grid's rows.
    Line,
}

/// How the dot size changes across the region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Tone {
    /// Every dot at the largest size.
    Even,
    /// Along the line `from` → `to`.
    #[default]
    Linear,
    /// Circles about `from`, reaching the smallest dot at `to`.
    Radial,
}

fn is_false(v: &bool) -> bool {
    !*v
}
fn is_true(v: &bool) -> bool {
    *v
}
fn yes() -> bool {
    true
}
fn default_keep() -> f64 {
    DEFAULT_KEEP
}
fn is_default_keep(v: &f64) -> bool {
    *v == DEFAULT_KEEP
}
fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// A region's halftone fill, drawn in the fill's colour with empty gaps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Halftone {
    pub pattern: DotPattern,
    /// Between dot centres, mm.
    pub spacing: f64,
    /// The grid's turn within the frame, degrees.
    pub angle: f64,
    /// Sizes, mm. An even tone uses only the largest.
    pub smallest: f64,
    pub largest: f64,
    pub tone: Tone,
    /// Where the dot is **largest**, in the frame (0..1 per axis).
    pub from: Vec2,
    /// Where it is smallest.
    pub to: Vec2,
    /// Leave out dots the outline would cut (ignored for lines).
    #[serde(default, skip_serializing_if = "is_false")]
    pub whole_dots: bool,
    /// Turn and flip with Rotate and Mirror, as a gradient does.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub rotate_with_shape: bool,
    /// The frame's turn, radians.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub frame_angle: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub frame_flip: bool,
    /// On a Cut or Drag knife layer, cut the dots out as holes (format
    /// v61).
    #[serde(default, skip_serializing_if = "is_false")]
    pub cut_holes: bool,
    /// The least material kept between holes, and between a hole and the
    /// outline, mm (format v61). Dots too big for it are cut smaller; the
    /// sizes above are kept.
    #[serde(default = "default_keep", skip_serializing_if = "is_default_keep")]
    pub keep: f64,
}

impl Default for Halftone {
    /// What a new halftone starts with: large dots at the left fading to
    /// small ones at the right.
    fn default() -> Self {
        Self {
            pattern: DotPattern::Circle,
            spacing: 2.0,
            angle: 45.0,
            smallest: 0.4,
            largest: 1.6,
            tone: Tone::Linear,
            from: Vec2::new(0.0, 0.5),
            to: Vec2::new(1.0, 0.5),
            whole_dots: false,
            rotate_with_shape: true,
            frame_angle: 0.0,
            frame_flip: false,
            cut_holes: false,
            keep: DEFAULT_KEEP,
        }
    }
}

impl Halftone {
    /// The halftone's invariants (it is untrusted input).
    ///
    /// # Errors
    /// [`DocError::Invalid`] or [`DocError::BadValue`] saying what is wrong.
    pub fn validate(&self) -> Result<(), DocError> {
        let bad = |what: &'static str, value: f64| DocError::BadValue { what, value };
        if !(MIN_SPACING..=MAX_SPACING).contains(&self.spacing) {
            return Err(bad("halftone spacing", self.spacing));
        }
        if !(self.angle.is_finite() && self.angle.abs() <= MAX_ANGLE) {
            return Err(bad("halftone angle", self.angle));
        }
        // (A hair over for a spacing and gap that don't add up in binary.)
        if !(self.largest >= MIN_DOT && self.largest <= self.spacing - MIN_DOT_GAP + 1e-9) {
            return Err(bad("halftone largest dot", self.largest));
        }
        if !(self.smallest >= 0.0 && self.smallest <= self.largest) {
            return Err(bad("halftone smallest dot", self.smallest));
        }
        for p in [self.from, self.to] {
            for v in [p.x, p.y] {
                if !(v.is_finite() && v.abs() <= 100.0) {
                    return Err(bad("halftone point", v));
                }
            }
        }
        if self.from.distance(self.to) < 1e-9 {
            return Err(DocError::Invalid(
                "a halftone's fade must start and end apart".to_owned(),
            ));
        }
        if !(self.frame_angle.is_finite() && self.frame_angle.abs() <= 1.0e3) {
            return Err(bad("halftone frame angle", self.frame_angle));
        }
        if !(MIN_DOT_GAP..=MAX_SPACING).contains(&self.keep) {
            return Err(bad("halftone material kept between holes", self.keep));
        }
        Ok(())
    }

    /// The largest dot drawn, mm, that leaves [`MIN_DOT_GAP`] between
    /// neighbours at this pattern, spacing and angle. A circle or a line:
    /// the gap under the spacing. An upright square on a grid turned by `a`:
    /// neighbours are `spacing × max(|cos a|, |sin a|)` apart across its
    /// nearer sides. An upright diamond: `spacing × (|cos a| + |sin a|)`
    /// along its corners' measure, where the gap counts `√2` times.
    #[must_use]
    pub fn dot_limit(&self) -> f64 {
        self.limit_with_gap(MIN_DOT_GAP)
    }

    /// [`Self::dot_limit`] for dots that are to stand `gap` apart, mm.
    #[must_use]
    pub fn limit_with_gap(&self, gap: f64) -> f64 {
        let gap = gap.max(MIN_DOT_GAP);
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let (sin, cos) = (sin.abs(), cos.abs());
        let round = self.spacing - gap;
        let upright = match self.pattern {
            DotPattern::Circle | DotPattern::Line => round,
            DotPattern::Square => self.spacing * sin.max(cos) - gap,
            DotPattern::Diamond => self.spacing * (sin + cos) - gap * std::f64::consts::SQRT_2,
        };
        upright.min(round).max(0.0)
    }

    /// The dot size, mm, at frame point `p` (0..1 per axis). The fade runs
    /// between the two sizes as drawn, each held to [`Self::dot_limit`], so
    /// it uses its whole length at any angle.
    #[must_use]
    pub fn size_at(&self, p: Vec2) -> f64 {
        self.size_within(p, self.dot_limit())
    }

    /// [`Self::size_at`] with the sizes held to `limit` instead.
    #[must_use]
    pub fn size_within(&self, p: Vec2, limit: f64) -> f64 {
        let t = match self.tone {
            Tone::Even => 0.0,
            Tone::Linear => crate::gradient::linear_param(self.from, self.to, p),
            Tone::Radial => crate::gradient::radial_param(self.from, self.to, p),
        };
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (large, small) = (self.largest.min(limit), self.smallest.min(limit));
        large + (small - large) * t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_halftone_fades_from_large_to_small() {
        let h = Halftone::default();
        assert!(h.validate().is_ok());
        assert_eq!(h.size_at(Vec2::new(0.0, 0.5)), 1.6);
        assert!((h.size_at(Vec2::new(1.0, 0.5)) - 0.4).abs() < 1e-12);
        assert_eq!(h.size_at(Vec2::new(-3.0, 0.0)), 1.6);
        assert!((h.size_at(Vec2::new(0.5, 0.0)) - 1.0).abs() < 1e-12);
        let even = Halftone {
            tone: Tone::Even,
            ..h.clone()
        };
        assert_eq!(even.size_at(Vec2::new(1.0, 0.5)), 1.6);
        let radial = Halftone {
            tone: Tone::Radial,
            from: Vec2::new(0.5, 0.5),
            to: Vec2::new(1.0, 0.5),
            ..h
        };
        assert!((radial.size_at(Vec2::new(0.5, 0.5)) - 1.6).abs() < 1e-12);
        assert!((radial.size_at(Vec2::new(0.5, 1.0)) - 0.4).abs() < 1e-12);
    }

    #[test]
    fn a_wider_gap_makes_the_dots_smaller_and_keeps_the_sizes_typed() {
        let h = Halftone::default();
        assert!((h.limit_with_gap(0.5) - 1.5).abs() < 1e-12);
        assert!((h.size_within(Vec2::new(0.0, 0.5), 1.5) - 1.5).abs() < 1e-12);
        assert_eq!(h.size_at(Vec2::new(0.0, 0.5)), 1.6);
        assert_eq!(h.largest, 1.6);
    }

    #[test]
    fn bad_halftones_are_refused() {
        let ok = Halftone::default();
        let cases: [fn(&mut Halftone); 12] = [
            |h| h.spacing = 0.1,
            |h| h.spacing = f64::NAN,
            |h| h.spacing = 2000.0,
            |h| h.largest = 1.95,
            |h| h.largest = 0.0,
            |h| h.smallest = 1.7,
            |h| h.smallest = -0.1,
            |h| h.angle = f64::INFINITY,
            |h| h.to = h.from,
            |h| h.frame_angle = f64::NAN,
            |h| h.keep = 0.05,
            |h| h.keep = f64::NAN,
        ];
        for (i, f) in cases.iter().enumerate() {
            let mut h = ok.clone();
            f(&mut h);
            assert!(h.validate().is_err(), "case {i}");
        }
        // The largest dot may come within the gap of the spacing exactly.
        let edge = Halftone {
            spacing: 0.3,
            largest: 0.2,
            smallest: 0.0,
            ..ok
        };
        assert!(edge.validate().is_ok());
    }
}
