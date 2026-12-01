// SPDX-License-Identifier: AGPL-3.0-or-later

//! Brushes that draw artwork on a path (#431, ADR 0019): where each copy of
//! the artwork goes. [`crate::art`] then bends and paints them.

use crate::art::{ArtPart, Lie, Place, Rail};
use crate::brush::{ArtColour, ArtFit, Brush, BrushKind, BrushUse};
use crate::{Chain, Limits, LineStyle, StrokeError};
use std::sync::Arc;

/// The copies `brush` draws along `rail`, in paint order.
fn places<'a>(rail: &Rail<'_>, u: &BrushUse, brush: &'a Brush) -> Vec<Place<'a>> {
    let flip = (u.flip_along, u.flip_across);
    let total = rail.total();
    if !(total.is_finite() && total > 0.0) {
        return Vec::new();
    }
    match &brush.kind {
        BrushKind::Calligraphic { .. } => Vec::new(),
        BrushKind::Art {
            art,
            fit,
            start_len,
            end_len,
            ..
        } => {
            let (k, start, end) = match fit {
                ArtFit::Stretch => (u.scale, *start_len, *end_len),
                // One scale for all of it: nothing to protect.
                ArtFit::Proportional => (u.scale * total / art.length, 0.0, 0.0),
            };
            vec![Place {
                art,
                lie: Lie::Along {
                    s0: 0.0,
                    s1: total,
                    k,
                    start,
                    end,
                    flip,
                },
            }]
        }
    }
}

impl LineStyle {
    /// The artwork brush this style resolves to, when it is a valid one.
    pub(crate) fn artwork(&self) -> Option<(&BrushUse, &Brush)> {
        let u = self.brush.as_ref()?;
        let b = u.resolved.as_deref()?;
        (!matches!(b.kind, BrushKind::Calligraphic { .. })
            && b.validate().is_ok()
            && u.validate().is_ok())
        .then_some((u, b))
    }

    /// Does this style draw artwork along the path rather than a stroke of
    /// the path itself (#431)?
    #[must_use]
    pub fn draws_artwork(&self) -> bool {
        self.artwork().is_some()
    }

    /// The colours its artwork is painted in, in order; `None` is the
    /// stroke's own colour. Empty when it draws none.
    #[must_use]
    pub fn artwork_colours(&self) -> Vec<Option<[u8; 3]>> {
        match self.artwork() {
            Some((_, b)) => b.kind.colours(),
            None => Vec::new(),
        }
    }

    /// This style with only the artwork of one colour.
    #[must_use]
    pub fn artwork_only(&self, colour: Option<[u8; 3]>) -> Self {
        let mut s = self.clone();
        if let Some(u) = &mut s.brush
            && let Some(b) = &u.resolved
        {
            u.resolved = Some(Arc::new(Brush {
                kind: b.kind.only(colour),
                ..Brush::clone(b)
            }));
        }
        s
    }
}

/// Runs `f` on the artwork `style` draws along `chain`; `None` when it draws
/// none.
pub(crate) fn with<R>(
    chain: &Chain,
    style: &LineStyle,
    f: impl FnOnce(&Rail<'_>, &[Place<'_>]) -> R,
) -> Option<R> {
    let (u, b) = style.artwork()?;
    let rail = Rail::new(chain);
    let p = places(&rail, u, b);
    Some(f(&rail, &p))
}

/// The artwork `style` draws along `chain`, shape by shape in paint order,
/// within `tol` mm; `None` when it draws none. A pen plotter needs the
/// stroked shapes' own paths (#578).
///
/// # Errors
/// As [`crate::expand`].
pub fn art_parts(
    chain: &Chain,
    style: &LineStyle,
    tol: f64,
    limits: &Limits,
) -> Option<Result<Vec<ArtPart>, StrokeError>> {
    with(chain, style, |rail, places| {
        crate::art::parts(rail, places, tol, limits)
    })
}

impl BrushKind {
    fn tinted(&self) -> bool {
        match self {
            Self::Calligraphic { .. } => true,
            Self::Art { colour, .. } => *colour == ArtColour::Tint,
        }
    }

    /// As [`LineStyle::artwork_colours`].
    #[must_use]
    pub fn colours(&self) -> Vec<Option<[u8; 3]>> {
        if self.tinted() {
            return vec![None];
        }
        match self {
            Self::Calligraphic { .. } => vec![None],
            Self::Art { art, .. } => art.colours(),
        }
    }

    fn only(&self, colour: Option<[u8; 3]>) -> Self {
        let mut k = self.clone();
        if self.tinted() {
            return k;
        }
        match &mut k {
            Self::Calligraphic { .. } => {}
            Self::Art { art, .. } => *art = art.only(colour),
        }
        k
    }
}
