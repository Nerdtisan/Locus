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
    /// Size × (1 ± amount) by the pen's pressure along the stroke (#688):
    /// half pressure is the size, none is 1 − amount and full 1 + amount.
    /// A stroke with no stored pressure strokes as Fixed.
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

/// How far an art brush narrows to a point at each end of the path, as a
/// share of the path's length, 0 (not at all) ..= 1 (#625).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Taper {
    pub start: f64,
    pub end: f64,
}

impl Taper {
    #[must_use]
    pub fn is_off(&self) -> bool {
        *self == Self::default()
    }

    fn validate(&self) -> Result<(), StrokeError> {
        for value in [self.start, self.end] {
            if !(value.is_finite() && (0.0..=1.0).contains(&value)) {
                return Err(StrokeError::BadValue {
                    what: "taper",
                    value,
                });
            }
        }
        Ok(())
    }
}

/// Which side of the path a scatter brush's copies sit on (#625).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ScatterSide {
    /// Where the offset puts them.
    #[default]
    On,
    /// Wholly to the path's left, the offset's distance from it.
    Left,
    /// Wholly to its right.
    Right,
    /// Left and right by turns.
    Both,
}

impl ScatterSide {
    #[allow(clippy::trivially_copy_pass_by_ref)]
    fn is_on(&self) -> bool {
        *self == Self::On
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero_mm(v: &f64) -> bool {
    *v == 0.0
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
        /// Narrowing to a point at the ends (#625, format v52).
        #[serde(default, skip_serializing_if = "Taper::is_off")]
        taper: Taper,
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
        /// The tiles' distance to the path's left, mm on the page whatever
        /// the use's scale (#625, format v52).
        #[serde(default, skip_serializing_if = "is_zero_mm")]
        offset: f64,
        /// Every second side tile is mirrored across the path (#625).
        #[serde(default, skip_serializing_if = "core::ops::Not::not")]
        mirror: bool,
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
        /// Which side of the path the copies sit on (#625, format v52).
        #[serde(default, skip_serializing_if = "ScatterSide::is_on")]
        side: ScatterSide,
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
                start_len,
                end_len,
                taper,
                ..
            } => {
                taper.validate()?;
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
            BrushKind::Pattern {
                spacing, offset, ..
            } => {
                if !(offset.is_finite() && offset.abs() <= MAX_PATTERN_SPACING) {
                    return bad("tile offset", *offset);
                }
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

/// One setting of a brush that a line can have for itself (#625).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrushSetting {
    Angle,
    Roundness,
    Variation,
    ArtFit,
    KeptStart,
    KeptEnd,
    PatternFit,
    TileSpacing,
    CopySize,
    CopySpacing,
    Offset,
    Rotation,
    RotationFrom,
    Colours,
    ColourChanges,
    MostColours,
    Taper,
    TileOffset,
    Mirror,
    Side,
}

impl BrushSetting {
    /// What the Inspector calls it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Angle => "Angle",
            Self::Roundness => "Roundness",
            Self::Variation => "Variation",
            Self::ArtFit | Self::PatternFit => "Fit",
            Self::KeptStart => "Kept start",
            Self::KeptEnd => "Kept end",
            Self::TileSpacing | Self::CopySpacing => "Spacing",
            Self::CopySize => "Copy size",
            Self::Offset => "Offset",
            Self::Rotation => "Rotation",
            Self::RotationFrom => "Rotation from",
            Self::Colours => "Colours",
            Self::ColourChanges => "Colour changes",
            Self::MostColours => "Most colours",
            Self::Taper => "Taper",
            Self::TileOffset => "Distance from the line",
            Self::Mirror => "Mirror every second tile",
            Self::Side => "Which side",
        }
    }
}

/// The settings of a brush that one line has for itself (#625). What is
/// `None` follows the brush. Artwork and a nib's size are never here: a
/// line's size is its [`BrushUse::scale`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrushTweaks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub angle: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roundness: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variation: Option<Variation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_fit: Option<ArtFit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_len: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_len: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern_fit: Option<PatternFit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tile_spacing: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spacing: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Span>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub along: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour: Option<ArtColour>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jitter: Option<ColourJitter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_colours: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taper: Option<Taper>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tile_offset: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mirror: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side: Option<ScatterSide>,
}

fn differs<T: Clone + PartialEq>(def: &T, now: &T) -> Option<T> {
    (def != now).then(|| now.clone())
}

fn take<T: Clone>(into: &mut T, from: Option<&T>) {
    if let Some(v) = from {
        *into = v.clone();
    }
}

impl BrushTweaks {
    /// Splits `edited` against the brush `def` it came from: the settings a
    /// line can keep for itself, and the brush with whatever else was
    /// changed (its artwork, a nib's size).
    #[must_use]
    pub fn between(def: &BrushKind, edited: &BrushKind) -> (Self, BrushKind) {
        let mut t = Self::default();
        let mut shared = edited.clone();
        match (def, &mut shared) {
            (
                BrushKind::Calligraphic {
                    angle: a,
                    roundness: r,
                    variation: v,
                    ..
                },
                BrushKind::Calligraphic {
                    angle,
                    roundness,
                    variation,
                    ..
                },
            ) => {
                t.angle = differs(a, angle);
                t.roundness = differs(r, roundness);
                t.variation = differs(v, variation);
                (*angle, *roundness, *variation) = (*a, *r, *v);
            }
            (
                BrushKind::Art {
                    fit: f,
                    start_len: s,
                    end_len: e,
                    colour: c,
                    taper: tp,
                    ..
                },
                BrushKind::Art {
                    fit,
                    start_len,
                    end_len,
                    colour,
                    taper,
                    ..
                },
            ) => {
                t.taper = differs(tp, taper);
                *taper = *tp;
                t.art_fit = differs(f, fit);
                t.start_len = differs(s, start_len);
                t.end_len = differs(e, end_len);
                t.colour = differs(c, colour);
                (*fit, *start_len, *end_len, *colour) = (*f, *s, *e, *c);
            }
            (
                BrushKind::Pattern {
                    fit: f,
                    spacing: s,
                    colour: c,
                    offset: o,
                    mirror: m,
                    ..
                },
                BrushKind::Pattern {
                    fit,
                    spacing,
                    colour,
                    offset,
                    mirror,
                    ..
                },
            ) => {
                t.tile_offset = differs(o, offset);
                t.mirror = differs(m, mirror);
                (*offset, *mirror) = (*o, *m);
                t.pattern_fit = differs(f, fit);
                t.tile_spacing = differs(s, spacing);
                t.colour = differs(c, colour);
                (*fit, *spacing, *colour) = (*f, *s, *c);
            }
            (
                BrushKind::Scatter {
                    size: sz,
                    spacing: sp,
                    offset: of,
                    rotation: ro,
                    along: al,
                    side: sd,
                    colour: c,
                    jitter: j,
                    max_colours: m,
                    ..
                },
                BrushKind::Scatter {
                    size,
                    spacing,
                    offset,
                    rotation,
                    along,
                    side,
                    colour,
                    jitter,
                    max_colours,
                    ..
                },
            ) => {
                t.side = differs(sd, side);
                *side = *sd;
                t.size = differs(sz, size);
                t.spacing = differs(sp, spacing);
                t.offset = differs(of, offset);
                t.rotation = differs(ro, rotation);
                t.along = differs(al, along);
                t.colour = differs(c, colour);
                t.jitter = differs(j, jitter);
                t.max_colours = differs(m, max_colours);
                (*size, *spacing, *offset, *rotation) = (*sz, *sp, *of, *ro);
                (*along, *colour, *jitter, *max_colours) = (*al, *c, j.clone(), *m);
            }
            _ => {}
        }
        (t, shared)
    }

    /// Puts these settings over a brush's own.
    pub fn apply(&self, kind: &mut BrushKind) {
        match kind {
            BrushKind::Calligraphic {
                angle,
                roundness,
                variation,
                ..
            } => {
                take(angle, self.angle.as_ref());
                take(roundness, self.roundness.as_ref());
                take(variation, self.variation.as_ref());
            }
            BrushKind::Art {
                fit,
                start_len,
                end_len,
                colour,
                taper,
                ..
            } => {
                take(taper, self.taper.as_ref());
                take(fit, self.art_fit.as_ref());
                take(start_len, self.start_len.as_ref());
                take(end_len, self.end_len.as_ref());
                take(colour, self.colour.as_ref());
            }
            BrushKind::Pattern {
                fit,
                spacing,
                colour,
                offset,
                mirror,
                ..
            } => {
                take(offset, self.tile_offset.as_ref());
                take(mirror, self.mirror.as_ref());
                take(fit, self.pattern_fit.as_ref());
                take(spacing, self.tile_spacing.as_ref());
                take(colour, self.colour.as_ref());
            }
            BrushKind::Scatter {
                size,
                spacing,
                offset,
                rotation,
                along,
                side,
                colour,
                jitter,
                max_colours,
                ..
            } => {
                take(side, self.side.as_ref());
                take(size, self.size.as_ref());
                take(spacing, self.spacing.as_ref());
                take(offset, self.offset.as_ref());
                take(rotation, self.rotation.as_ref());
                take(along, self.along.as_ref());
                take(colour, self.colour.as_ref());
                take(jitter, self.jitter.as_ref());
                take(max_colours, self.max_colours.as_ref());
            }
        }
    }

    /// The settings held here, in the Inspector's order.
    #[must_use]
    pub fn settings(&self) -> Vec<BrushSetting> {
        use BrushSetting as S;
        [
            (self.angle.is_some(), S::Angle),
            (self.roundness.is_some(), S::Roundness),
            (self.variation.is_some(), S::Variation),
            (self.art_fit.is_some(), S::ArtFit),
            (self.taper.is_some(), S::Taper),
            (self.start_len.is_some(), S::KeptStart),
            (self.end_len.is_some(), S::KeptEnd),
            (self.pattern_fit.is_some(), S::PatternFit),
            (self.tile_spacing.is_some(), S::TileSpacing),
            (self.tile_offset.is_some(), S::TileOffset),
            (self.mirror.is_some(), S::Mirror),
            (self.size.is_some(), S::CopySize),
            (self.spacing.is_some(), S::CopySpacing),
            (self.side.is_some(), S::Side),
            (self.offset.is_some(), S::Offset),
            (self.rotation.is_some(), S::Rotation),
            (self.along.is_some(), S::RotationFrom),
            (self.colour.is_some(), S::Colours),
            (self.jitter.is_some(), S::ColourChanges),
            (self.max_colours.is_some(), S::MostColours),
        ]
        .into_iter()
        .filter_map(|(on, s)| on.then_some(s))
        .collect()
    }

    /// Lets `setting` follow the brush again.
    pub fn reset(&mut self, setting: BrushSetting) {
        use BrushSetting as S;
        match setting {
            S::Angle => self.angle = None,
            S::Roundness => self.roundness = None,
            S::Variation => self.variation = None,
            S::ArtFit => self.art_fit = None,
            S::KeptStart => self.start_len = None,
            S::KeptEnd => self.end_len = None,
            S::PatternFit => self.pattern_fit = None,
            S::TileSpacing => self.tile_spacing = None,
            S::CopySize => self.size = None,
            S::CopySpacing => self.spacing = None,
            S::Offset => self.offset = None,
            S::Rotation => self.rotation = None,
            S::RotationFrom => self.along = None,
            S::Colours => self.colour = None,
            S::ColourChanges => self.jitter = None,
            S::MostColours => self.max_colours = None,
            S::Taper => self.taper = None,
            S::TileOffset => self.tile_offset = None,
            S::Mirror => self.mirror = None,
            S::Side => self.side = None,
        }
    }

    /// # Errors
    /// [`StrokeError::BadValue`] for a number outside what a brush may hold.
    pub fn validate(&self) -> Result<(), StrokeError> {
        let bad = |what, value| Err(StrokeError::BadValue { what, value });
        let turn = 4.0 * core::f64::consts::PI;
        let o = MAX_SCATTER_OFFSET;
        for (what, v, lo, hi) in [
            ("nib angle", self.angle, -turn, turn),
            ("nib roundness", self.roundness, 0.0, 1.0),
            ("protected length", self.start_len, 0.0, MAX_ART_SIZE),
            ("protected length", self.end_len, 0.0, MAX_ART_SIZE),
            ("tile spacing", self.tile_spacing, 0.0, MAX_PATTERN_SPACING),
            (
                "tile offset",
                self.tile_offset,
                -MAX_PATTERN_SPACING,
                MAX_PATTERN_SPACING,
            ),
        ] {
            if let Some(v) = v
                && !(v.is_finite() && (lo..=hi).contains(&v))
            {
                return bad(what, v);
            }
        }
        for (what, v, lo, hi) in [
            (
                "scatter size",
                self.size,
                MIN_SCATTER_SIZE,
                MAX_SCATTER_SIZE,
            ),
            ("scatter spacing", self.spacing, MIN_SCATTER_SPACING, o),
            ("scatter offset", self.offset, -o, o),
            ("scatter rotation", self.rotation, -turn, turn),
        ] {
            if let Some(v) = v
                && !v.within(lo, hi)
            {
                return bad(what, v.max);
            }
        }
        if let Some(Variation::Random { amount } | Variation::Pressure { amount }) = self.variation
            && !(amount.is_finite() && (0.0..=1.0).contains(&amount))
        {
            return bad("size variation", amount);
        }
        if let Some(t) = &self.taper {
            t.validate()?;
        }
        if let Some(j) = &self.jitter {
            j.validate()?;
        }
        if let Some(m) = &self.max_colours {
            crate::jitter::validate_max(*m)?;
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
    /// The brush's settings this use has for itself (#625).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tweaks: Option<Box<BrushTweaks>>,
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
            && self.tweaks == o.tweaks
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
            tweaks: None,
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
        if let Some(t) = &self.tweaks {
            t.validate()?;
        }
        if let Some(b) = &self.resolved {
            b.validate()?;
        }
        Ok(())
    }

    /// How far a pen's pressure moves the nib's size (#688), when this use's
    /// valid calligraphic brush varies by pressure.
    #[must_use]
    pub fn pressure_amount(&self) -> Option<f64> {
        self.nib()?;
        match self.resolved.as_deref()?.kind {
            BrushKind::Calligraphic {
                variation: Variation::Pressure { amount },
                ..
            } => Some(amount),
            _ => None,
        }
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
            taper: Default::default(),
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
            mirror: false,
            offset: 0.0,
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
            side: Default::default(),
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

    /// #625: an edit splits into what the line keeps and what the brush gets.
    #[test]
    fn an_edit_splits_into_the_lines_settings_and_the_brushs() {
        let def = BrushKind::Calligraphic {
            angle: 0.3,
            roundness: 0.2,
            size: 3.0,
            variation: Variation::Fixed,
        };
        let edited = BrushKind::Calligraphic {
            angle: 1.0,
            roundness: 0.2,
            size: 5.0,
            variation: Variation::Fixed,
        };
        let (t, shared) = BrushTweaks::between(&def, &edited);
        assert_eq!(t.settings(), [BrushSetting::Angle]);
        assert_eq!(shared.natural_size(None), Some(5.0));
        let mut back = shared.clone();
        t.apply(&mut back);
        assert_eq!(back, edited);
    }

    #[test]
    fn every_kind_round_trips_through_its_tweaks() {
        let def = art(ArtFit::Stretch);
        let mut edited = def.clone();
        if let BrushKind::Art {
            fit,
            start_len,
            end_len,
            colour,
            ..
        } = &mut edited
        {
            (*fit, *start_len, *end_len, *colour) =
                (ArtFit::Proportional, 1.0, 2.0, ArtColour::Tint);
        }
        let (t, shared) = BrushTweaks::between(&def, &edited);
        assert_eq!(shared, def);
        assert_eq!(t.settings().len(), 4);

        let scatter = |n: f64, along| BrushKind::Scatter {
            side: Default::default(),
            art: bar(),
            size: Span::fixed(n),
            spacing: Span::fixed(5.0 * n),
            offset: Span::fixed(n),
            rotation: Span::fixed(n),
            along,
            colour: ArtColour::Keep,
            jitter: ColourJitter::Off,
            max_colours: DEFAULT_MAX_COLOURS,
        };
        let (t, shared) = BrushTweaks::between(&scatter(1.0, false), &scatter(2.0, true));
        assert_eq!(shared, scatter(1.0, false));
        let mut back = shared;
        t.apply(&mut back);
        assert_eq!(back, scatter(2.0, true));

        let pattern = |fit, spacing| BrushKind::Pattern {
            mirror: false,
            offset: 0.0,
            side: bar(),
            outer: None,
            inner: None,
            start: None,
            end: None,
            fit,
            spacing,
            colour: ArtColour::Keep,
        };
        let edited = pattern(PatternFit::AddSpace, 2.0);
        let (mut t, shared) = BrushTweaks::between(&pattern(PatternFit::Stretch, 0.0), &edited);
        t.reset(BrushSetting::PatternFit);
        let mut back = shared;
        t.apply(&mut back);
        assert_eq!(back, pattern(PatternFit::Stretch, 2.0));
    }

    #[test]
    fn a_lines_settings_are_bounded_like_the_brushs() {
        let bad = [
            BrushTweaks {
                angle: Some(f64::NAN),
                ..BrushTweaks::default()
            },
            BrushTweaks {
                roundness: Some(2.0),
                ..BrushTweaks::default()
            },
            BrushTweaks {
                spacing: Some(Span::fixed(0.0)),
                ..BrushTweaks::default()
            },
            BrushTweaks {
                variation: Some(Variation::Random { amount: 9.0 }),
                ..BrushTweaks::default()
            },
        ];
        for t in bad {
            let mut u = BrushUse::new(1);
            u.tweaks = Some(Box::new(t));
            assert!(u.validate().is_err(), "{u:?}");
        }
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
