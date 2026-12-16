// SPDX-License-Identifier: AGPL-3.0-or-later

//! Brushes (#430–#435; ADR 0019 "Data model"). A [`Brush`] is a definition
//! a document carries a copy of (`Document.brushes`) and a user library
//! stores; a [`BrushUse`] on a [`crate::LineStyle`] refers to one by id.
//!
//! The engine never looks brushes up: the document resolves a use's
//! definition into [`BrushUse::resolved`] before stroking (it is never
//! saved). An unresolved use strokes as a plain line, so a missing brush
//! can't break drawing or export.
//!
//! Every definition is untrusted input (a `.locus` or `.locusbrush` file):
//! [`Brush::validate`] bounds every number, and nothing here panics.

use crate::StrokeError;
use crate::art::{Artwork, MAX_ART_SIZE};
use crate::jitter::{ColourJitter, DEFAULT_MAX_COLOURS};
use crate::profile::SplitMix64;
use locus_geom::Vec2;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Largest nib size, mm.
pub const MAX_NIB_SIZE: f64 = 100.0;
/// Smallest nib size, mm.
pub const MIN_NIB_SIZE: f64 = 0.01;
/// Largest brush name, in characters.
pub const MAX_BRUSH_NAME: usize = 64;
/// Smallest and largest per-use scale.
pub const MIN_BRUSH_SCALE: f64 = 0.01;
pub const MAX_BRUSH_SCALE: f64 = 100.0;

/// How a calligraphic size varies between uses (#430).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum Variation {
    /// Every use has the brush's size.
    #[default]
    Fixed,
    /// Each use draws its size from its seed, in size × (1 ± amount).
    Random { amount: f64 },
    /// Size × (1 ± amount) by pen pressure. Paths carry no pressure yet
    /// (it comes with the paint brush, #434), so this strokes as Fixed.
    Pressure { amount: f64 },
}

/// How an art brush fits its artwork to a path (#431).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ArtFit {
    /// Stretched to the path's length, at its own height.
    #[default]
    Stretch,
    /// Scaled to the path's length, height and all.
    Proportional,
}

/// How a pattern brush fits its tiles to a span of the path (#433).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PatternFit {
    /// The nearest whole count, the tiles stretched to fill the span.
    #[default]
    Stretch,
    /// Tiles at their own size, the rest shared between them as gaps.
    AddSpace,
    /// Tiles at their own size and spacing, centred on the span. A smooth
    /// closed path has a whole count, stretched by what little it needs.
    Approximate,
}

/// What colour artwork is painted in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ArtColour {
    /// Its own colours.
    #[default]
    Keep,
    /// The object's stroke colour.
    Tint,
}

/// What a brush draws.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BrushKind {
    /// An elliptical (or flat) nib held at a fixed angle (#430).
    Calligraphic {
        /// Nib angle, radians CCW from +x.
        angle: f64,
        /// Minor over major axis, 0 (flat) ..= 1 (round).
        roundness: f64,
        /// Major axis (nib width), mm.
        size: f64,
        #[serde(default, skip_serializing_if = "is_fixed")]
        variation: Variation,
    },
    /// One artwork stretched along the path (#431).
    Art {
        art: Artwork,
        #[serde(default)]
        fit: ArtFit,
        /// Lengths at the artwork's start and end that Stretch keeps at the
        /// artwork's own scale, mm of artwork.
        #[serde(default)]
        start_len: f64,
        #[serde(default)]
        end_len: f64,
        #[serde(default)]
        colour: ArtColour,
    },
    /// Tiles repeated along the path (#433). A tile's +x runs along the
    /// path and its top (+y) is on the path's left.
    Pattern {
        side: Artwork,
        /// At corners where the top is outside.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outer: Option<Artwork>,
        /// At corners where the top is inside.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inner: Option<Artwork>,
        /// At an open path's start and end.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<Artwork>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<Artwork>,
        #[serde(default)]
        fit: PatternFit,
        /// Between side tiles, mm of artwork.
        #[serde(default)]
        spacing: f64,
        #[serde(default)]
        colour: ArtColour,
    },
    /// Copies placed along the path (#432), each number fixed or drawn per
    /// copy from the use's seed.
    Scatter {
        art: Artwork,
        /// Times the artwork's own size.
        size: Span,
        /// Between copies along the path, mm.
        spacing: Span,
        /// To the path's left, mm.
        offset: Span,
        /// Radians CCW.
        rotation: Span,
        /// Rotation is from the path's direction, else from the page's +x.
        #[serde(default)]
        along: bool,
        #[serde(default)]
        colour: ArtColour,
        /// Each copy's colour (#622, format v44).
        #[serde(default, skip_serializing_if = "ColourJitter::is_off")]
        jitter: ColourJitter,
        /// Most distinct colours jitter paints on one path (#622).
        #[serde(
            default = "default_max_colours",
            skip_serializing_if = "is_default_max"
        )]
        max_colours: u32,
    },
}

fn default_max_colours() -> u32 {
    DEFAULT_MAX_COLOURS
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_max(v: &u32) -> bool {
    *v == DEFAULT_MAX_COLOURS
}

/// A scatter brush's number: fixed when its ends are equal, else drawn for
/// each copy between them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub min: f64,
    pub max: f64,
}

impl Span {
    #[must_use]
    pub fn fixed(v: f64) -> Self {
        Self { min: v, max: v }
    }

    #[must_use]
    pub fn is_fixed(&self) -> bool {
        self.min == self.max
    }

    fn within(&self, lo: f64, hi: f64) -> bool {
        self.min.is_finite()
            && self.max.is_finite()
            && lo <= self.min
            && self.min <= self.max
            && self.max <= hi
    }
}

/// Bounds of a scatter brush's numbers.
pub const MIN_SCATTER_SIZE: f64 = 0.01;
pub const MAX_SCATTER_SIZE: f64 = 100.0;
pub const MIN_SCATTER_SPACING: f64 = 0.01;
pub const MAX_SCATTER_OFFSET: f64 = 1000.0;

/// Largest gap between a pattern brush's tiles, mm.
pub const MAX_PATTERN_SPACING: f64 = 1000.0;

impl BrushKind {
    /// How wide, mm, the brush draws across the path at a use's scale of 1
    /// (#625): a nib's size, an artwork's or side tile's height, an average
    /// scattered copy's height. `length` is the path's, mm, which only
    /// proportional artwork needs. `None` when it can't be told.
    #[must_use]
    pub fn natural_size(&self, length: Option<f64>) -> Option<f64> {
        let height = |a: &Artwork| 2.0 * a.reach().0;
        let size = match self {
            Self::Calligraphic { size, .. } => *size,
            Self::Art {
                art,
                fit: ArtFit::Stretch,
                ..
            } => height(art),
            Self::Art {
                art,
                fit: ArtFit::Proportional,
                ..
            } => height(art) * length? / art.length,
            Self::Pattern { side, .. } => height(side),
            Self::Scatter { art, size, .. } => height(art) * 0.5 * (size.min + size.max),
        };
        (size.is_finite() && size > 0.0).then_some(size)
    }

    /// Every artwork in it.
    #[must_use]
    pub fn artworks(&self) -> Vec<&Artwork> {
        match self {
            Self::Calligraphic { .. } => Vec::new(),
            Self::Art { art, .. } | Self::Scatter { art, .. } => vec![art],
            Self::Pattern {
                side,
                outer,
                inner,
                start,
                end,
                ..
            } => [
                Some(side),
                outer.as_ref(),
                inner.as_ref(),
                start.as_ref(),
                end.as_ref(),
            ]
            .into_iter()
            .flatten()
            .collect(),
        }
    }

    /// Does it look different for another seed?
    #[must_use]
    pub fn is_random(&self) -> bool {
        match self {
            Self::Calligraphic { variation, .. } => matches!(variation, Variation::Random { .. }),
            Self::Art { .. } | Self::Pattern { .. } => false,
            Self::Scatter {
                size,
                spacing,
                offset,
                rotation,
                jitter,
                ..
            } => {
                !jitter.is_off()
                    || ![size, spacing, offset, rotation]
                        .iter()
                        .all(|s| s.is_fixed())
            }
        }
    }
}

fn is_fixed(v: &Variation) -> bool {
    *v == Variation::Fixed
}

/// A brush definition (ADR 0019): a name, a library link and what it draws.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Brush {
    pub name: String,
    /// Links a document's copy to its library entry ("Update from
    /// library", #435); 0 for none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub uid: u64,
    pub kind: BrushKind,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(v: &u64) -> bool {
    *v == 0
}

impl Brush {
    /// # Errors
    /// [`StrokeError::BadValue`] for a value out of range or not finite,
    /// [`StrokeError::Limit`] for a name too long.
    pub fn validate(&self) -> Result<(), StrokeError> {
        let n = self.name.chars().count();
        if n > MAX_BRUSH_NAME {
            return Err(StrokeError::Limit {
                what: "brush name characters",
                count: n,
            });
        }
        let bad = |what, value| Err(StrokeError::BadValue { what, value });
        match &self.kind {
            BrushKind::Calligraphic {
                angle,
                roundness,
                size,
                variation,
            } => {
                if !(angle.is_finite() && angle.abs() <= 4.0 * core::f64::consts::PI) {
                    return bad("nib angle", *angle);
                }
                if !(roundness.is_finite() && (0.0..=1.0).contains(roundness)) {
                    return bad("nib roundness", *roundness);
                }
                if !(size.is_finite() && (MIN_NIB_SIZE..=MAX_NIB_SIZE).contains(size)) {
                    return bad("nib size", *size);
                }
                match variation {
                    Variation::Fixed => {}
                    Variation::Random { amount } | Variation::Pressure { amount } => {
                        if !(amount.is_finite() && (0.0..=1.0).contains(amount)) {
                            return bad("size variation", *amount);
                        }
                    }
                }
            }
            BrushKind::Art {
                start_len, end_len, ..
            } => {
                for v in [start_len, end_len] {
                    if !(v.is_finite() && (0.0..=MAX_ART_SIZE).contains(v)) {
                        return bad("protected length", *v);
                    }
                }
            }
            BrushKind::Scatter {
                size,
                spacing,
                offset,
                rotation,
                jitter,
                max_colours,
                ..
            } => {
                jitter.validate()?;
                crate::jitter::validate_max(*max_colours)?;
                let o = MAX_SCATTER_OFFSET;
                let turn = 4.0 * core::f64::consts::PI;
                for (what, v, lo, hi) in [
                    ("scatter size", size, MIN_SCATTER_SIZE, MAX_SCATTER_SIZE),
                    ("scatter spacing", spacing, MIN_SCATTER_SPACING, o),
                    ("scatter offset", offset, -o, o),
                    ("scatter rotation", rotation, -turn, turn),
                ] {
                    if !v.within(lo, hi) {
                        return bad(what, v.max);
                    }
                }
            }
            BrushKind::Pattern { spacing, .. } => {
                if !(spacing.is_finite() && (0.0..=MAX_PATTERN_SPACING).contains(spacing)) {
                    return bad("tile spacing", *spacing);
                }
            }
        }
        // One colour's part of a brush may leave a tile empty, never all.
        let arts = self.kind.artworks();
        for a in &arts {
            a.validate()?;
        }
        if !arts.is_empty() && arts.iter().all(|a| a.is_empty()) {
            return Err(StrokeError::Limit {
                what: "artwork pieces",
                count: 0,
            });
        }
        Ok(())
    }
}

/// A brush applied to a path (ADR 0019 `BrushUse`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrushUse {
    /// The document's brush id (`locus_doc::BrushId`'s number).
    pub brush: u64,
    /// Size multiplier, [`MIN_BRUSH_SCALE`]..=[`MAX_BRUSH_SCALE`].
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub scale: f64,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub flip_along: bool,
    /// For artwork brushes (#431, #433); a nib keeps its angle on the page.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub flip_across: bool,
    /// Per-use seed (random variation, scatter).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub seed: u64,
    /// The definition, filled in by the document before stroking; never
    /// saved and ignored by `==`.
    #[serde(skip)]
    pub resolved: Option<Arc<Brush>>,
    /// Paint only the placed shapes of this colour (`None` inside: the
    /// stroke's own), for a consumer that writes each colour apart (#622).
    /// The copies are placed from the whole brush first, so every colour
    /// lands where it would with the others. Never saved.
    #[serde(skip)]
    pub only: Option<Option<[u8; 3]>>,
    /// The object's stroke colour, filled in by the consumer: what
    /// stroke-coloured artwork jitters from (#622). Never saved.
    #[serde(skip)]
    pub stroke: Option<[u8; 3]>,
}

fn one() -> f64 {
    1.0
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_one(v: &f64) -> bool {
    *v == 1.0
}

impl PartialEq for BrushUse {
    fn eq(&self, o: &Self) -> bool {
        self.brush == o.brush
            && self.scale == o.scale
            && self.flip_along == o.flip_along
            && self.flip_across == o.flip_across
            && self.seed == o.seed
            && self.only == o.only
            && self.stroke == o.stroke
    }
}

impl BrushUse {
    #[must_use]
    pub fn new(brush: u64) -> Self {
        Self {
            brush,
            scale: 1.0,
            flip_along: false,
            flip_across: false,
            seed: 0,
            resolved: None,
            only: None,
            stroke: None,
        }
    }

    /// # Errors
    /// [`StrokeError::BadValue`] for a scale out of range.
    pub fn validate(&self) -> Result<(), StrokeError> {
        if !(self.scale.is_finite() && (MIN_BRUSH_SCALE..=MAX_BRUSH_SCALE).contains(&self.scale)) {
            return Err(StrokeError::BadValue {
                what: "brush scale",
                value: self.scale,
            });
        }
        if let Some(b) = &self.resolved {
            b.validate()?;
        }
        Ok(())
    }

    /// The nib this use strokes with, when it resolves to a valid
    /// calligraphic brush.
    #[must_use]
    pub fn nib(&self) -> Option<Nib> {
        let b = self.resolved.as_deref()?;
        b.validate().ok()?;
        self.validate().ok()?;
        let BrushKind::Calligraphic {
            angle,
            roundness,
            size,
            variation,
        } = b.kind
        else {
            return None;
        };
        let k = match variation {
            // Never down to nothing: at least a twentieth of the size.
            Variation::Random { amount } => {
                (1.0 + amount * (2.0 * SplitMix64(self.seed).unit() - 1.0)).max(0.05)
            }
            Variation::Fixed | Variation::Pressure { .. } => 1.0,
        };
        let a = 0.5 * size * self.scale * k;
        Some(Nib {
            a,
            b: a * roundness,
            angle,
        })
    }
}

/// An elliptical nib: semi-axes `a` (along `angle`) ≥ `b` ≥ 0, mm.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Nib {
    pub a: f64,
    pub b: f64,
    pub angle: f64,
}

impl Nib {
    /// Major and minor axis directions.
    #[must_use]
    pub fn axes(&self) -> (Vec2, Vec2) {
        let u = Vec2::from_angle(self.angle);
        (u, u.perp())
    }

    /// The nib point farthest along unit `n`: the sweep's boundary is
    /// C ± this (ADR 0019 S2, decision 5).
    #[must_use]
    pub fn support_point(&self, n: Vec2) -> Vec2 {
        let (u, v) = self.axes();
        let phi = (self.b * n.dot(v)).atan2(self.a * n.dot(u));
        u * (self.a * phi.cos()) + v * (self.b * phi.sin())
    }

    /// The nib's boundary at parameter `phi`.
    #[must_use]
    pub fn point(&self, phi: f64) -> Vec2 {
        let (u, v) = self.axes();
        u * (self.a * phi.cos()) + v * (self.b * phi.sin())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::art::{ArtSeg, ArtShape};

    /// A bar 10 mm long reaching 2 mm either side of the path.
    fn bar() -> Artwork {
        Artwork {
            length: 10.0,
            shapes: vec![ArtShape {
                loops: vec![vec![ArtSeg::Line {
                    a: Vec2::new(0.0, -2.0),
                    b: Vec2::new(10.0, 2.0),
                }]],
                closed: false,
                width: None,
                colour: None,
            }],
        }
    }

    fn art(fit: ArtFit) -> BrushKind {
        BrushKind::Art {
            art: bar(),
            fit,
            start_len: 0.0,
            end_len: 0.0,
            colour: ArtColour::Keep,
        }
    }

    /// #625: what Size means for each kind of brush.
    #[test]
    fn natural_size_of_each_kind() {
        let nib = BrushKind::Calligraphic {
            angle: 0.3,
            roundness: 0.2,
            size: 3.0,
            variation: Variation::Fixed,
        };
        assert_eq!(nib.natural_size(None), Some(3.0));
        assert_eq!(art(ArtFit::Stretch).natural_size(None), Some(4.0));
        let pattern = BrushKind::Pattern {
            side: bar(),
            outer: None,
            inner: None,
            start: None,
            end: None,
            fit: PatternFit::Stretch,
            spacing: 0.0,
            colour: ArtColour::Keep,
        };
        assert_eq!(pattern.natural_size(None), Some(4.0));
        let scatter = BrushKind::Scatter {
            art: bar(),
            size: Span { min: 0.5, max: 1.5 },
            spacing: Span::fixed(5.0),
            offset: Span::fixed(0.0),
            rotation: Span::fixed(0.0),
            along: true,
            colour: ArtColour::Keep,
            jitter: crate::jitter::ColourJitter::Off,
            max_colours: crate::jitter::DEFAULT_MAX_COLOURS,
        };
        assert_eq!(scatter.natural_size(None), Some(4.0));
    }

    #[test]
    fn proportional_artwork_is_sized_by_its_path() {
        let k = art(ArtFit::Proportional);
        assert_eq!(k.natural_size(Some(25.0)), Some(10.0));
        assert_eq!(k.natural_size(None), None);
        assert_eq!(k.natural_size(Some(0.0)), None);
    }

    fn cal(size: f64, roundness: f64) -> Brush {
        Brush {
            name: "Nib".into(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle: 0.5,
                roundness,
                size,
                variation: Variation::Fixed,
            },
        }
    }

    #[test]
    fn validation_bounds_every_number() {
        assert!(cal(2.0, 0.3).validate().is_ok());
        for (s, r) in [
            (0.0, 0.3),
            (f64::NAN, 0.3),
            (2.0, 1.5),
            (2.0, -0.1),
            (1e9, 0.0),
        ] {
            assert!(cal(s, r).validate().is_err(), "{s} {r}");
        }
        let mut b = cal(2.0, 0.3);
        b.name = "x".repeat(MAX_BRUSH_NAME + 1);
        assert!(b.validate().is_err());
    }

    /// Brushes are saved in `.locus` (RON, SPEC §10).
    #[test]
    fn saves_and_ignores_the_resolved_copy() {
        let b = cal(2.0, 0.3);
        let s = ron::to_string(&b).unwrap();
        assert_eq!(ron::from_str::<Brush>(&s).unwrap(), b);
        let mut u = BrushUse::new(7);
        let s = ron::to_string(&u).unwrap();
        assert_eq!(s, "(brush:7)");
        u.resolved = Some(Arc::new(b));
        assert_eq!(u, BrushUse::new(7));
        assert_eq!(ron::to_string(&u).unwrap(), s);
    }

    #[test]
    fn nib_resolves_with_scale_and_seeded_variation() {
        let mut u = BrushUse::new(1);
        assert!(u.nib().is_none(), "unresolved strokes plain");
        u.resolved = Some(Arc::new(cal(2.0, 0.5)));
        u.scale = 2.0;
        let n = u.nib().unwrap();
        assert!((n.a - 2.0).abs() < 1e-12 && (n.b - 1.0).abs() < 1e-12);
        let mut r = cal(2.0, 0.5);
        r.kind = BrushKind::Calligraphic {
            angle: 0.0,
            roundness: 0.5,
            size: 2.0,
            variation: Variation::Random { amount: 0.5 },
        };
        u.resolved = Some(Arc::new(r));
        u.seed = 42;
        let (a, b) = (u.nib().unwrap().a, u.nib().unwrap().a);
        assert_eq!(a, b, "deterministic for a seed");
        assert!((1.0..=3.0).contains(&a));
    }

    #[test]
    fn support_point_is_farthest_along_the_normal() {
        let nib = Nib {
            a: 2.0,
            b: 0.5,
            angle: 0.7,
        };
        for i in 0..32 {
            let n = Vec2::from_angle(f64::from(i) * 0.2);
            let s = nib.support_point(n).dot(n);
            let best = (0..2000)
                .map(|k| {
                    nib.point(f64::from(k) * core::f64::consts::TAU / 2000.0)
                        .dot(n)
                })
                .fold(f64::MIN, f64::max);
            assert!((s - best).abs() < 1e-4, "{s} {best}");
        }
    }
}
