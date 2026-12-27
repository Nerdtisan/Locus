// SPDX-License-Identifier: AGPL-3.0-or-later
//! Auto trace (#461, ADR 0019 decision 8): a raster reference into lines
//! and cubic Béziers.
//!
//! Locus's own implementation, written from published methods only:
//! Selinger's *Potrace: a polygon-based tracing algorithm* (2003) for
//! outlines, Otsu (1979) for the automatic threshold, Sobel for edges,
//! k-means for colours and Zhang–Suen (1984) for centrelines. No Potrace
//! code is used (it is GPL-2.0-or-later, which Locus's licence policy
//! doesn't allow, SPEC §2).
//!
//! Core crate (SPEC §3): no GUI, no I/O, no clock and no threads. Work is
//! bounded by a step [`Budget`] instead of a timer, the image is
//! downsampled to at most [`Limits::max_pixels`], and the output to at most
//! [`Limits::max_segments`] pieces. Malformed input returns an error; it
//! never panics.

mod bitmap;
mod centreline;
mod curve;
mod decompose;
mod doubles;
mod filter;
mod palette;
mod picture;

pub use bitmap::{Bitmap, otsu};
pub use curve::CurveParams;
pub use decompose::{LatticePath, decompose};
pub use filter::{Filters, MAX_RADIUS, apply as apply_filters};
pub use palette::{Found, Palette, Picked, Picking, Rest, Sampler, find_colours, trace_palette};
pub use picture::{MAX_PICTURE_SIDE, Picture, dark_picture, fill_picture};

use locus_geom::Vec2;

/// Most colours in Colours mode.
pub const MAX_COLOURS: usize = 16;

/// The default step budget (spike S5, ADR 0019): enough for a centreline
/// of a noisy 4 MP photo (616 M steps), the heaviest fixture.
pub const DEFAULT_STEPS: u64 = 1_000_000_000;

/// Why a trace stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TraceError {
    #[error("the image's size and pixel data don't match")]
    BadImage,
    #[error("the trace needs more work than allowed; raise smoothing or speckle size")]
    Budget,
    #[error("too many curves ({count} > {limit}): raise smoothing or speckle size")]
    TooMany { count: usize, limit: usize },
    #[error("cancelled")]
    Cancelled,
}

/// Work allowed, in steps (about one per pixel or path point visited).
/// It replaces a time limit, which a core crate can't read (SPEC §3).
pub struct Budget<'a> {
    left: u64,
    since_check: u64,
    cancel: Option<&'a mut dyn FnMut() -> bool>,
}

impl std::fmt::Debug for Budget<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Budget")
            .field("left", &self.left)
            .finish_non_exhaustive()
    }
}

impl<'a> Budget<'a> {
    #[must_use]
    pub fn new(steps: u64) -> Self {
        Self {
            left: steps,
            since_check: 0,
            cancel: None,
        }
    }

    /// Asks `cancel` every so often; `true` stops the trace.
    #[must_use]
    pub fn with_cancel(mut self, cancel: &'a mut dyn FnMut() -> bool) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub(crate) fn spend(&mut self, steps: usize) -> Result<(), TraceError> {
        let steps = steps as u64;
        if steps > self.left {
            self.left = 0;
            return Err(TraceError::Budget);
        }
        self.left -= steps;
        self.since_check += steps;
        if self.since_check >= 65_536 {
            self.since_check = 0;
            if let Some(cancel) = self.cancel.as_mut()
                && cancel()
            {
                return Err(TraceError::Cancelled);
            }
        }
        Ok(())
    }

    /// Steps left.
    #[must_use]
    pub fn left(&self) -> u64 {
        self.left
    }
}

/// Bounds on the work and the result (§6.2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Larger images are box-downsampled by a whole factor first.
    pub max_pixels: usize,
    /// Most pieces (lines and curves) in the result: the entity limit.
    pub max_segments: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_pixels: 4_000_000,
            max_segments: 200_000,
        }
    }
}

/// What to trace.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// Dark pixels, at or below `level` (Otsu's level when `None`).
    Threshold { level: Option<u8> },
    /// Where the brightness changes (Sobel), above `level` strength.
    Edges { level: Option<u8> },
    /// `count` colours, each its own group.
    Colours { count: u8 },
    /// Single-line paths through the dark parts, for pens and engraving.
    Centreline { level: Option<u8> },
}

/// Outer edge only (#858): holes are filled before outlining.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outer {
    /// The outside edge of each colour's shapes.
    Each,
    /// One edge round all the colours together.
    Around,
}

/// The dialog's settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub mode: Mode,
    /// Shapes of at most this many pixels are dropped.
    pub speckle: u32,
    pub curve: CurveParams,
    /// Centreline simplification, pixels.
    pub tolerance: f64,
    /// A source pixel's width and height in the drawing, mm: lines are
    /// compared at the size they will have there (#810).
    pub pixel_mm: Vec2,
    /// Colours left out, one bit per [`Found::number`]; `None` leaves out
    /// the background [`find_colours`] saw. Only [`trace_palette`] reads it.
    pub off: Option<u16>,
    /// Not for Centreline.
    pub outer: Option<Outer>,
    /// Run over the picture before the mode. [`trace_palette`] doesn't
    /// read them: [`find_colours`] was given its own.
    pub filters: Filters,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            mode: Mode::Threshold { level: None },
            speckle: 4,
            curve: CurveParams::default(),
            tolerance: 0.5,
            pixel_mm: Vec2::new(1.0, 1.0),
            off: None,
            outer: None,
            filters: Filters::default(),
        }
    }
}

/// One traced piece, in source-image pixels (x right, y down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    Line(Vec2, Vec2),
    Cubic(Vec2, Vec2, Vec2, Vec2),
}

impl Seg {
    /// The point at `t` in 0..=1.
    #[must_use]
    pub fn at(&self, t: f64) -> Vec2 {
        match *self {
            Seg::Line(a, b) => a.lerp(b, t),
            Seg::Cubic(a, b, c, d) => {
                let u = 1.0 - t;
                a * (u * u * u) + b * (3.0 * u * u * t) + c * (3.0 * u * t * t) + d * (t * t * t)
            }
        }
    }
}

/// One path: its pieces in order, and whether it closes.
#[derive(Clone, Debug, PartialEq)]
pub struct TracedPath {
    pub segments: Vec<Seg>,
    pub closed: bool,
}

/// Paths that share a colour: one per colour in Colours mode, else one.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub colour: [u8; 3],
    pub paths: Vec<TracedPath>,
}

/// What a trace made.
#[derive(Clone, Debug, PartialEq)]
pub struct Traced {
    pub groups: Vec<Group>,
    /// Source pixels per traced pixel (1 unless the image was downsampled).
    pub factor: usize,
    /// Paths still drawing a line twice after every attempt (#810): only a
    /// pixel too small for the export tolerance can leave one. They are
    /// kept.
    pub doubled: usize,
}

impl Traced {
    /// All pieces, for the dialog's count and the entity limit.
    #[must_use]
    pub fn segments(&self) -> usize {
        self.groups
            .iter()
            .flat_map(|g| &g.paths)
            .map(|p| p.segments.len())
            .sum()
    }
}

/// Trace an RGBA8 image, `width` × `height`, row 0 at the top.
///
/// # Errors
/// [`TraceError`]: bad input, the budget or the output limit exceeded, or
/// cancelled.
pub fn trace(
    width: u32,
    height: u32,
    rgba: &[u8],
    params: &Params,
    limits: &Limits,
    budget: &mut Budget,
) -> Result<Traced, TraceError> {
    let px = prepare(width, height, rgba, params.filters, limits, budget)?;
    let (w, h) = (px.width, px.height);
    let mut out = Outlines::new(params, px.factor);
    let mut groups = Vec::new();
    match params.mode {
        Mode::Threshold { level } => {
            let lum = px.luminance();
            let level = level.unwrap_or_else(|| otsu(&lum));
            let b = bitmap::threshold(w, h, &lum, level);
            groups.push(out.black(b, budget)?);
        }
        Mode::Edges { level } => {
            let edges = bitmap::sobel(w, h, &px.luminance(), budget)?;
            let level = level.unwrap_or_else(|| otsu(&edges));
            let b = bitmap::threshold(w, h, &edges, level);
            groups.push(out.black(b, budget)?);
        }
        Mode::Colours { count } => {
            let (colours, labels) = bitmap::quantise(&px, usize::from(count), budget)?;
            groups = out.colours(w, h, &colours, &labels, 0, budget)?;
        }
        Mode::Centreline { level } => {
            let lum = px.luminance();
            let level = level.unwrap_or_else(|| otsu(&lum));
            let b = bitmap::threshold(w, h, &lum, level);
            let skeleton = centreline::centrelines(&b, params.speckle as usize, budget)?;
            let factor = out.factor;
            let make = |i: usize, n: u32| {
                let (line, closed) = &skeleton[i];
                centreline::lines(line, *closed, params.tolerance, factor, n)
            };
            let first = (0..skeleton.len()).map(|i| make(i, 0)).collect();
            let (lines, left) = doubles::settle(first, params.pixel_mm, budget, |i, n, budget| {
                budget.spend(skeleton[i].0.len())?;
                Ok(make(i, n))
            })?;
            out.doubled += left;
            groups.push(Group {
                colour: [0, 0, 0],
                paths: lines
                    .into_iter()
                    .zip(&skeleton)
                    .filter(|(segments, _)| !segments.is_empty())
                    .map(|(segments, (_, closed))| TracedPath {
                        segments,
                        closed: *closed,
                    })
                    .collect(),
            });
        }
    }
    finish(groups, px.factor, out.doubled, limits)
}

/// The picture as it is traced: shrunk to the limit, then filtered.
pub(crate) fn prepare(
    width: u32,
    height: u32,
    rgba: &[u8],
    filters: Filters,
    limits: &Limits,
    budget: &mut Budget,
) -> Result<bitmap::Pixels, TraceError> {
    let mut px = bitmap::Pixels::from_rgba(width, height, rgba, limits.max_pixels, budget)?;
    if filters != Filters::default() {
        let filters = filters.shrunk(px.factor);
        filter::apply(px.width, px.height, &mut px.rgb, filters, budget)?;
    }
    Ok(px)
}

/// Makes the outlines of one bitmap after another.
pub(crate) struct Outlines<'a> {
    params: &'a Params,
    factor: f64,
    pub(crate) doubled: usize,
}

impl<'a> Outlines<'a> {
    pub(crate) fn new(params: &'a Params, factor: usize) -> Self {
        Self {
            params,
            factor: factor as f64,
            doubled: 0,
        }
    }

    fn paths(
        &mut self,
        mut b: bitmap::Bitmap,
        budget: &mut Budget,
    ) -> Result<Vec<TracedPath>, TraceError> {
        let (params, factor) = (self.params, self.factor);
        if params.outer.is_some() {
            b.fill_holes(budget)?;
        }
        let lattice = decompose(&b, u64::from(params.speckle), budget)?;
        let mut first = Vec::with_capacity(lattice.len());
        for p in &lattice {
            first.push(curve::outline(p, &params.curve, factor, 0, budget)?);
        }
        let (paths, left) = doubles::settle(first, params.pixel_mm, budget, |i, n, budget| {
            curve::outline(&lattice[i], &params.curve, factor, n, budget)
        })?;
        self.doubled += left;
        Ok(paths
            .into_iter()
            .filter(|segments| !segments.is_empty())
            .map(|segments| TracedPath {
                segments,
                closed: true,
            })
            .collect())
    }

    fn black(&mut self, b: bitmap::Bitmap, budget: &mut Budget) -> Result<Group, TraceError> {
        Ok(Group {
            colour: [0, 0, 0],
            paths: self.paths(b, budget)?,
        })
    }

    /// One group per colour not in `off`, or with [`Outer::Around`] one
    /// black group for them together. `labels` names each pixel's colour;
    /// a number past the last is no colour.
    pub(crate) fn colours(
        &mut self,
        w: usize,
        h: usize,
        colours: &[[u8; 3]],
        labels: &[u8],
        off: u16,
        budget: &mut Budget,
    ) -> Result<Vec<Group>, TraceError> {
        let around = self.params.outer == Some(Outer::Around);
        let mut all = bitmap::Bitmap::new(w, h);
        let mut groups = Vec::new();
        for (c, colour) in colours.iter().enumerate() {
            if off & (1 << c) != 0 {
                continue;
            }
            budget.spend(labels.len())?;
            let mut b = bitmap::Bitmap::new(w, h);
            for (i, l) in labels.iter().enumerate() {
                if usize::from(*l) == c {
                    b.set(i % w, i / w, true);
                }
            }
            if around {
                all.unite(&b);
            } else if b.count() > 0 {
                groups.push(Group {
                    colour: *colour,
                    paths: self.paths(b, budget)?,
                });
            }
        }
        if around && all.count() > 0 {
            groups.push(self.black(all, budget)?);
        }
        Ok(groups)
    }
}

/// The result, if it is within the entity limit.
pub(crate) fn finish(
    groups: Vec<Group>,
    factor: usize,
    doubled: usize,
    limits: &Limits,
) -> Result<Traced, TraceError> {
    let traced = Traced {
        groups,
        factor,
        doubled,
    };
    let count = traced.segments();
    if count > limits.max_segments {
        return Err(TraceError::TooMany {
            count,
            limit: limits.max_segments,
        });
    }
    Ok(traced)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests_overlap;
