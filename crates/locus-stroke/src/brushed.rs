// SPDX-License-Identifier: AGPL-3.0-or-later

//! Brushes that draw artwork on a path (#431, ADR 0019): where each copy of
//! the artwork goes. [`crate::art`] then bends and paints them.

use crate::art::{ArtPart, Artwork, Lie, Place, Rail};
use crate::brush::{ArtColour, ArtFit, Brush, BrushKind, BrushUse};
use crate::pattern::Tiles;
use crate::{Chain, Limits, LineStyle, StrokeError};

/// The copies `brush` draws along `rail`, in paint order.
fn places<'a>(
    rail: &Rail<'_>,
    u: &BrushUse,
    brush: &'a Brush,
    limits: &Limits,
) -> Result<Vec<Place<'a>>, StrokeError> {
    let flip = (u.flip_along, u.flip_across);
    let total = rail.total();
    if !(total.is_finite() && total > 0.0) {
        return Ok(Vec::new());
    }
    Ok(match &brush.kind {
        BrushKind::Calligraphic { .. } => Vec::new(),
        BrushKind::Scatter { .. } => crate::scatter::places(rail, u, &brush.kind, limits)?,
        BrushKind::Pattern { .. } => match Tiles::of(&brush.kind, u) {
            Some(t) => t.places(rail, limits)?,
            None => Vec::new(),
        },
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
                    miter: (0.0, 0.0),
                },
            }]
        }
    })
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

    /// This style painting only the artwork of one colour. The copies are
    /// still placed from the whole brush; the other colours' shapes are
    /// left out after placing (#622), so colours that depend on the copy
    /// split the same way.
    #[must_use]
    pub fn artwork_only(&self, colour: Option<[u8; 3]>) -> Self {
        let mut s = self.clone();
        if let Some(u) = &mut s.brush {
            u.only = Some(colour);
        }
        s
    }
}

/// Runs `f` on the artwork `style` draws along `chain`; `None` when it draws
/// none.
pub(crate) fn with<R>(
    chain: &Chain,
    style: &LineStyle,
    limits: &Limits,
    f: impl FnOnce(&Rail<'_>, &[Place<'_>]) -> Result<R, StrokeError>,
) -> Option<Result<R, StrokeError>> {
    let (u, b) = style.artwork()?;
    let turned = Tiles::of(&b.kind, u).and_then(|t| t.start_chain(chain));
    let rail = Rail::new(turned.as_ref().unwrap_or(chain));
    Some(places(&rail, u, b, limits).and_then(|p| match u.only {
        // A tint paints every shape in the stroke's colour: nothing to split.
        Some(c) if !b.kind.tinted() => {
            // Each artwork the copies use, with only that colour's shapes;
            // every copy stays where the whole brush put it.
            let mut kept: Vec<(&Artwork, Artwork)> = Vec::new();
            for q in &p {
                if !kept.iter().any(|(a, _)| std::ptr::eq(*a, q.art)) {
                    kept.push((q.art, q.art.only(c)));
                }
            }
            let p: Vec<Place<'_>> = p
                .iter()
                .map(|q| Place {
                    art: kept
                        .iter()
                        .find(|(a, _)| std::ptr::eq(*a, q.art))
                        .map_or(q.art, |(_, o)| o),
                    lie: q.lie,
                })
                .collect();
            f(&rail, &p)
        }
        _ => f(&rail, &p),
    }))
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
    with(chain, style, limits, |rail, places| {
        crate::art::parts(rail, places, tol, limits)
    })
}

impl BrushKind {
    pub(crate) fn tinted(&self) -> bool {
        match self {
            Self::Calligraphic { .. } => true,
            Self::Art { colour, .. }
            | Self::Pattern { colour, .. }
            | Self::Scatter { colour, .. } => *colour == ArtColour::Tint,
        }
    }

    /// As [`LineStyle::artwork_colours`].
    #[must_use]
    pub fn colours(&self) -> Vec<Option<[u8; 3]>> {
        if self.tinted() {
            return vec![None];
        }
        let mut out = Vec::new();
        for c in self.artworks().into_iter().flat_map(Artwork::colours) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }
}
