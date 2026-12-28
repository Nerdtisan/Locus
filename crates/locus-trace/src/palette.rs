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
    /// The first [`MAX_COLOURS`] of `colours`, near ones and all.
    #[must_use]
    pub fn from_slice(colours: &[[u8; 3]]) -> Self {
        let mut out = Self::default();
        let len = colours.len().min(MAX_COLOURS);
        out.colours[..len].copy_from_slice(&colours[..len]);
        out.len = len as u8;
        out
    }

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

// Distances below are straight lines across red, green and blue, each 0 to
// 255.

/// A listed colour no further than this from a picked one is that colour: it
/// becomes the picked one.
const LISTED: f64 = 12.0;

/// Only the picked colours: an unlisted colour nearer a pick than this is a
/// shade of it, unless it covers a flat area of its own.
const SHADE: f64 = 64.0;

/// Only the picked colours: nothing nearer a pick than this is told apart
/// from it unless it is listed, so grain stays with its colour.
const GRAIN: f64 = 24.0;

/// Only the picked colours: a pixel is inside a flat area when the four
/// round it are this close to it in every channel.
const FLAT: u8 = 6;

/// What goes with the picked colours (#921).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rest<'a> {
    /// The count is found as without picks, and the picks are added to it.
    #[default]
    Add,
    /// These stay as they are, and the picks are added to them.
    Held(&'a [[u8; 3]]),
    /// The count takes in the picks: the others are found afresh round them.
    Fill,
}

/// The colours asked for by name (#921).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picking<'a> {
    pub colours: &'a [[u8; 3]],
    pub rest: Rest<'a>,
    /// Trace the picked colours only, and leave out what is nearer another.
    pub only: bool,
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
    rest: Vec<[u8; 3]>,
    merged: u16,
    dropped: Option<[u8; 3]>,
}

impl Palette {
    /// The listed colours that weren't picked, to hold another time.
    #[must_use]
    pub fn rest(&self) -> &[[u8; 3]] {
        &self.rest
    }

    /// The picks, by bit, that were listed already.
    #[must_use]
    pub fn merged(&self) -> u16 {
        self.merged
    }

    /// The listed colour that made room, there being [`MAX_COLOURS`] already.
    #[must_use]
    pub fn dropped(&self) -> Option<[u8; 3]> {
        self.dropped
    }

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

/// The colours of an RGBA8 image, after `filters`: the picked ones as they
/// are, and `count` others or what `picking` says instead. See-through
/// pixels are none of them.
///
/// # Errors
/// [`TraceError`]: bad input, the budget exceeded, or cancelled.
#[allow(clippy::too_many_arguments)] // The image, what to find and the limits.
pub fn find_colours(
    width: u32,
    height: u32,
    rgba: &[u8],
    count: u8,
    picking: &Picking<'_>,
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
    // The search looks at the colours alone, not where they are.
    let only = Pixels {
        width: solid.len(),
        height: 1,
        clear: vec![false; solid.len()],
        rgb: solid,
        factor: px.factor,
    };
    let picked = &picking.colours[..picking.colours.len().min(MAX_COLOURS)];
    let listed = list(&only, count, picked, picking.rest, budget)?;
    let (colours, of_solid) = if picking.only && !picked.is_empty() {
        let rivals = rivals(&px, &only, picked, &listed.rest, budget)?;
        budget.spend(only.rgb.len() * (picked.len() + rivals.len()))?;
        let labels = only
            .rgb
            .iter()
            .map(|p| {
                // The first nearest wins, so a pick wins a tie.
                let best = picked
                    .iter()
                    .chain(&rivals)
                    .enumerate()
                    .min_by(|a, b| distance(*p, *a.1).total_cmp(&distance(*p, *b.1)))
                    .map_or(0, |(i, _)| i);
                if best < picked.len() {
                    best as u8
                } else {
                    NONE
                }
            })
            .collect();
        (picked.to_vec(), labels)
    } else {
        let all: Vec<[u8; 3]> = picked.iter().chain(&listed.rest).copied().collect();
        match listed.labels {
            Some(labels) => (all, labels),
            None if only.rgb.is_empty() || all.is_empty() => (all, Vec::new()),
            None => bitmap::quantise_with(&only, all.len(), &all, budget)?,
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
        // One asked for, or held, is listed even with nothing left to it.
        .filter(|(c, _)| size[*c] > 0 || *c < picked.len() || !picked.is_empty())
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
        rest: listed.rest,
        merged: listed.merged,
        dropped: listed.dropped,
    })
}

fn distance(a: [u8; 3], b: [u8; 3]) -> f64 {
    let d = |i: usize| f64::from(a[i].abs_diff(b[i]));
    (d(0) * d(0) + d(1) * d(1) + d(2) * d(2)).sqrt()
}

/// What is listed beside the picks.
struct Listed {
    rest: Vec<[u8; 3]>,
    merged: u16,
    dropped: Option<[u8; 3]>,
    /// Which colour each pixel is, when the search has already said.
    labels: Option<Vec<u8>>,
}

fn list(
    px: &Pixels,
    count: u8,
    picked: &[[u8; 3]],
    rest: Rest<'_>,
    budget: &mut Budget,
) -> Result<Listed, TraceError> {
    let mut out = Listed {
        rest: Vec::new(),
        merged: 0,
        dropped: None,
        labels: None,
    };
    if px.rgb.is_empty() {
        return Ok(out);
    }
    // The colours a search found that have pixels.
    let used = |colours: Vec<[u8; 3]>, labels: &[u8], skip: usize| -> Vec<[u8; 3]> {
        colours
            .into_iter()
            .enumerate()
            .skip(skip)
            .filter(|(c, _)| labels.iter().any(|l| usize::from(*l) == *c))
            .map(|(_, colour)| colour)
            .collect()
    };
    match rest {
        _ if picked.is_empty() && !matches!(rest, Rest::Held(h) if !h.is_empty()) => {
            let (colours, labels) = bitmap::quantise(px, usize::from(count), budget)?;
            out.rest = used(colours.clone(), &labels, 0);
            // As found: the numbers are those of the search.
            out.labels = Some(
                labels
                    .iter()
                    .map(|l| {
                        let colour = colours[usize::from(*l)];
                        out.rest.iter().position(|c| *c == colour).unwrap_or(0) as u8
                    })
                    .collect(),
            );
            return Ok(out);
        }
        Rest::Fill => {
            let (colours, labels) = bitmap::quantise_with(px, usize::from(count), picked, budget)?;
            out.rest = used(colours, &labels, picked.len());
        }
        Rest::Add => {
            let (colours, labels) = bitmap::quantise(px, usize::from(count), budget)?;
            out.rest = used(colours, &labels, 0);
        }
        Rest::Held(held) => out.rest = held.to_vec(),
    }
    if !matches!(rest, Rest::Fill) {
        for (i, pick) in picked.iter().enumerate() {
            let near = out
                .rest
                .iter()
                .enumerate()
                .map(|(j, c)| (j, distance(*c, *pick)))
                .filter(|(_, d)| *d <= LISTED)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((j, _)) = near {
                out.rest.remove(j);
                out.merged |= 1 << i;
            }
        }
    }
    while picked.len() + out.rest.len() > MAX_COLOURS {
        let Some(&newest) = picked.last() else { break };
        let near = out
            .rest
            .iter()
            .enumerate()
            .min_by(|a, b| distance(*a.1, newest).total_cmp(&distance(*b.1, newest)))
            .map(|(j, _)| j);
        let Some(j) = near else { break };
        out.dropped = Some(out.rest.remove(j));
    }
    Ok(out)
}

/// What the picked colours are told apart from when only they are traced:
/// the listed colours, however near, and the picture's other colours that
/// aren't shades, grain or the soft edge between two.
fn rivals(
    picture: &Pixels,
    px: &Pixels,
    picked: &[[u8; 3]],
    listed: &[[u8; 3]],
    budget: &mut Budget,
) -> Result<Vec<[u8; 3]>, TraceError> {
    let n = px.rgb.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    // A listed colour that no part of the picture has is a mean of several,
    // as when fewer are asked for than there are: it is no colour to tell a
    // pick from, and would eat into the soft edges.
    budget.spend(n * listed.len())?;
    let real = |colour: &[u8; 3]| {
        let has = px
            .rgb
            .iter()
            .filter(|p| (0..3).all(|i| p[i].abs_diff(colour[i]) <= FLAT))
            .count();
        has >= (n / 200).max(1)
    };
    let listed: Vec<[u8; 3]> = listed.iter().copied().filter(real).collect();
    let mut rivals = listed.clone();
    let (colours, labels) = bitmap::quantise(px, MAX_COLOURS, budget)?;
    budget.spend(n)?;
    let mut size = vec![0usize; colours.len()];
    let mut inside = vec![0usize; colours.len()];
    let (w, h) = (picture.width, picture.height);
    budget.spend(picture.rgb.len())?;
    let mut next = labels.iter();
    for (i, p) in picture.rgb.iter().enumerate() {
        if picture.clear[i] {
            continue;
        }
        let Some(&l) = next.next() else { break };
        let c = usize::from(l);
        size[c] += 1;
        let (x, y) = (i % w, i / w);
        let same = |j: usize| {
            !picture.clear[j] && (0..3).all(|k| picture.rgb[j][k].abs_diff(p[k]) <= FLAT)
        };
        inside[c] += usize::from(
            (x == 0 || same(i - 1))
                && (x + 1 == w || same(i + 1))
                && (y == 0 || same(i - w))
                && (y + 1 == h || same(i + w)),
        );
    }
    // A quarter of it away from any edge: an area of its own, not grain or
    // the ramp of a soft edge.
    let flat = |c: usize| inside[c] * 4 >= size[c];
    let ends: Vec<[u8; 3]> = picked
        .iter()
        .chain(&listed)
        .copied()
        .chain(
            (0..colours.len())
                .filter(|c| size[*c] > 0 && flat(*c))
                .map(|c| colours[c]),
        )
        .collect();
    for (c, colour) in colours.iter().enumerate() {
        if size[c] == 0 || rivals.iter().any(|r| distance(*r, *colour) <= LISTED) {
            continue;
        }
        let pick = picked
            .iter()
            .map(|p| distance(*p, *colour))
            .fold(f64::MAX, f64::min);
        if pick < GRAIN || (pick < SHADE && !flat(c)) {
            continue;
        }
        // Thin and between two others: where they meet.
        if !flat(c) && size[c] * 20 < n && between(*colour, &ends) {
            continue;
        }
        rivals.push(*colour);
    }
    Ok(rivals)
}

/// Is `colour` on the way from one of `ends` to another?
fn between(colour: [u8; 3], ends: &[[u8; 3]]) -> bool {
    ends.iter().enumerate().any(|(i, a)| {
        ends[i + 1..].iter().any(|b| {
            let (da, db, ab) = (distance(colour, *a), distance(colour, *b), distance(*a, *b));
            da > LISTED && db > LISTED && da + db <= ab + LISTED
        })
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
