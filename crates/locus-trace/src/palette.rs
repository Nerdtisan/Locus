// SPDX-License-Identifier: AGPL-3.0-or-later
//! Colours found once and traced as often as they are ticked and unticked
//! (#858): [`find_colours`] does the search, [`trace_palette`] the outlines.

use crate::bitmap::{self, Pixels};
use crate::{Budget, Filters, Limits, Mode, Outlines, Params, TraceError, Traced, finish, prepare};

/// The label of a see-through pixel: no colour's.
const NONE: u8 = u8::MAX;

/// Every channel of a background colour is at least this.
const NEAR_WHITE: u8 = 240;

/// One colour of the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    /// Its bit in [`Params::off`], from 0.
    pub number: u8,
    pub colour: [u8; 3],
    /// Near white and most of the picture's edge, so left out unless asked.
    pub background: bool,
}

/// A picture's colours and which pixel is which.
#[derive(Clone, Debug)]
pub struct Palette {
    width: usize,
    height: usize,
    factor: usize,
    /// By number, those with no pixel too.
    colours: Vec<[u8; 3]>,
    labels: Vec<u8>,
    found: Vec<Found>,
}

impl Palette {
    /// The colours that have pixels.
    #[must_use]
    pub fn found(&self) -> &[Found] {
        &self.found
    }

    /// The colours left out unless the caller says otherwise.
    #[must_use]
    pub fn background(&self) -> u16 {
        self.found
            .iter()
            .filter(|f| f.background)
            .fold(0, |m, f| m | (1 << f.number))
    }
}

/// Find `count` colours in an RGBA8 image, after `filters`. See-through
/// pixels are none of them.
///
/// # Errors
/// [`TraceError`]: bad input, the budget exceeded, or cancelled.
pub fn find_colours(
    width: u32,
    height: u32,
    rgba: &[u8],
    count: u8,
    filters: Filters,
    limits: &Limits,
    budget: &mut Budget,
) -> Result<Palette, TraceError> {
    let px = prepare(width, height, rgba, filters, limits, budget)?;
    let (w, h) = (px.width, px.height);
    let solid: Vec<[u8; 3]> = px
        .rgb
        .iter()
        .zip(&px.clear)
        .filter(|(_, clear)| !**clear)
        .map(|(p, _)| *p)
        .collect();
    let (colours, of_solid) = if solid.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        // The search looks at the colours alone, not where they are.
        let only = Pixels {
            width: solid.len(),
            height: 1,
            clear: vec![false; solid.len()],
            rgb: solid,
            factor: px.factor,
        };
        bitmap::quantise(&only, usize::from(count), budget)?
    };
    let mut next = of_solid.into_iter();
    let labels: Vec<u8> = px
        .clear
        .iter()
        .map(|clear| {
            if *clear {
                NONE
            } else {
                next.next().unwrap_or(NONE)
            }
        })
        .collect();
    budget.spend(labels.len())?;
    let mut size = vec![0usize; colours.len()];
    let mut rim = vec![0usize; colours.len()];
    let mut rim_total = 0;
    for (i, l) in labels.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        let edge = x == 0 || y == 0 || x + 1 == w || y + 1 == h;
        rim_total += usize::from(edge);
        if let Some(n) = size.get_mut(usize::from(*l)) {
            *n += 1;
            rim[usize::from(*l)] += usize::from(edge);
        }
    }
    let found = colours
        .iter()
        .enumerate()
        .filter(|(c, _)| size[*c] > 0)
        .map(|(c, colour)| Found {
            number: c as u8,
            colour: *colour,
            background: colour.iter().all(|v| *v >= NEAR_WHITE) && rim[c] * 2 > rim_total,
        })
        .collect();
    Ok(Palette {
        width: w,
        height: h,
        factor: px.factor,
        colours,
        labels,
        found,
    })
}

/// Trace the ticked colours of `palette`. `params.mode` is Colours.
///
/// # Errors
/// [`TraceError`]: the budget or the output limit exceeded, or cancelled.
pub fn trace_palette(
    palette: &Palette,
    params: &Params,
    limits: &Limits,
    budget: &mut Budget,
) -> Result<Traced, TraceError> {
    debug_assert!(matches!(params.mode, Mode::Colours { .. }));
    let off = params.off.unwrap_or_else(|| palette.background());
    let mut out = Outlines::new(params, palette.factor);
    let groups = out.colours(
        palette.width,
        palette.height,
        &palette.colours,
        &palette.labels,
        off,
        budget,
    )?;
    finish(groups, palette.factor, out.doubled, limits)
}
