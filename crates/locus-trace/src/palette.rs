// SPDX-License-Identifier: AGPL-3.0-or-later
//! Colours found once and traced as often as they are ticked and unticked
//! (#858): [`find_colours`] does the search, [`trace_palette`] the outlines.

use crate::bitmap::{self, Pixels};
use crate::{
    Budget, Filters, Limits, MAX_COLOURS, Mode, Outlines, Params, TraceError, Traced, finish,
    prepare,
};

/// The label of a see-through pixel: no colour's.
const NONE: u8 = u8::MAX;

/// Every channel of a background colour is at least this.
const NEAR_WHITE: u8 = 240;

/// A click takes the colours this far each way: 5 × 5 pixels.
const SAMPLE_REACH: usize = 2;

/// Two picked colours no further apart than this in any channel are one.
const SAME: u8 = 4;

/// The colours picked from the picture or typed in (#921), in the order
/// they were added, at most [`MAX_COLOURS`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picked {
    len: u8,
    colours: [[u8; 3]; MAX_COLOURS],
}

impl Picked {
    #[must_use]
    pub fn as_slice(&self) -> &[[u8; 3]] {
        &self.colours[..usize::from(self.len)]
    }

    /// Where `colour`, or one all but the same, is.
    #[must_use]
    pub fn position(&self, colour: [u8; 3]) -> Option<usize> {
        self.as_slice()
            .iter()
            .position(|p| (0..3).all(|i| p[i].abs_diff(colour[i]) <= SAME))
    }

    /// Add `colour`, unless it is there already. `false`: there is no room.
    pub fn add(&mut self, colour: [u8; 3]) -> bool {
        if self.position(colour).is_some() {
            return true;
        }
        let at = usize::from(self.len);
        let Some(slot) = self.colours.get_mut(at) else {
            return false;
        };
        *slot = colour;
        self.len += 1;
        true
    }

    pub fn remove(&mut self, index: usize) {
        let len = usize::from(self.len);
        if index < len {
            self.colours.copy_within(index + 1..len, index);
            // Equal lists compare equal.
            self.colours[len - 1] = [0; 3];
            self.len -= 1;
        }
    }
}

/// The picture as it is traced, to take colours from (#921).
#[derive(Debug)]
pub struct Sampler(Pixels);

impl Sampler {
    /// # Errors
    /// [`TraceError`]: bad input, the budget exceeded, or cancelled.
    pub fn new(
        width: u32,
        height: u32,
        rgba: &[u8],
        filters: Filters,
        limits: &Limits,
        budget: &mut Budget,
    ) -> Result<Self, TraceError> {
        prepare(width, height, rgba, filters, limits, budget).map(Self)
    }

    /// The colour at source pixel coordinates (x right, y down from the top
    /// left): the middle value, channel by channel, of the 5 × 5 round it,
    /// leaving out what is off the picture or see-through. `None` off the
    /// picture or on a see-through spot.
    #[must_use]
    pub fn at(&self, x: f64, y: f64) -> Option<[u8; 3]> {
        let px = &self.0;
        let of = |v: f64, side: usize| {
            let i = (v / px.factor as f64).floor();
            (i >= 0.0 && i < side as f64).then_some(i as usize)
        };
        let (x, y) = (of(x, px.width)?, of(y, px.height)?);
        if px.clear[y * px.width + x] {
            return None;
        }
        let mut channels: [Vec<u8>; 3] = Default::default();
        for j in y.saturating_sub(SAMPLE_REACH)..(y + SAMPLE_REACH + 1).min(px.height) {
            for i in x.saturating_sub(SAMPLE_REACH)..(x + SAMPLE_REACH + 1).min(px.width) {
                let at = j * px.width + i;
                if !px.clear[at] {
                    for (c, v) in channels.iter_mut().zip(px.rgb[at]) {
                        c.push(v);
                    }
                }
            }
        }
        Some(channels.map(|mut c| {
            c.sort_unstable();
            c[c.len() / 2]
        }))
    }
}

/// One colour of the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    /// Its bit in [`Params::off`], from 0.
    pub number: u8,
    pub colour: [u8; 3],
    /// Near white and most of the picture's edge, so left out unless asked.
    pub background: bool,
    /// Asked for, not found (#921).
    pub picked: bool,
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
    /// The picked colours, then those found that have pixels.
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

/// `count` colours of an RGBA8 image, after `filters`: the `picked` ones as
/// they are, and the rest found. See-through pixels are none of them.
///
/// # Errors
/// [`TraceError`]: bad input, the budget exceeded, or cancelled.
#[allow(clippy::too_many_arguments)] // The image, what to find and the limits.
pub fn find_colours(
    width: u32,
    height: u32,
    rgba: &[u8],
    count: u8,
    picked: &[[u8; 3]],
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
    let picked = &picked[..picked.len().min(MAX_COLOURS)];
    let (colours, of_solid) = if solid.is_empty() {
        (picked.to_vec(), Vec::new())
    } else {
        // The search looks at the colours alone, not where they are.
        let only = Pixels {
            width: solid.len(),
            height: 1,
            clear: vec![false; solid.len()],
            rgb: solid,
            factor: px.factor,
        };
        if picked.is_empty() {
            bitmap::quantise(&only, usize::from(count), budget)?
        } else {
            bitmap::quantise_with(&only, usize::from(count), picked, budget)?
        }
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
        .filter(|(c, _)| size[*c] > 0 || *c < picked.len())
        .map(|(c, colour)| Found {
            number: c as u8,
            colour: *colour,
            // One that was asked for is wanted.
            background: c >= picked.len()
                && colour.iter().all(|v| *v >= NEAR_WHITE)
                && rim[c] * 2 > rim_total,
            picked: c < picked.len(),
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
