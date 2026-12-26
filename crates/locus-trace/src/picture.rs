// SPDX-License-Identifier: AGPL-3.0-or-later
//! The solid preview (#858): the traced paths filled into one picture, so
//! drawing it costs the same for a hundred curves as for tens of thousands.

use locus_geom::Vec2;

use crate::{Budget, Filters, Limits, Seg, TraceError, Traced, TracedPath, bitmap, otsu, prepare};

/// The longest side of a picture, in its own pixels.
pub const MAX_PICTURE_SIDE: u32 = 2048;

/// A small source is drawn this many times larger at most, so its curves
/// stay round.
const MOST_ZOOM: f64 = 8.0;

/// An RGBA8 picture to lay over the source.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// Row 0 at the top; see-through where nothing is filled.
    pub rgba: Vec<u8>,
    /// The part of the source it covers, from its top left, in source
    /// pixels.
    pub covers: Vec2,
}

/// The size for a picture of `covers` source pixels, and the scale to it.
fn sized(covers: Vec2) -> (usize, usize, f64) {
    let long = covers.x.max(covers.y).max(1.0);
    let scale = (f64::from(MAX_PICTURE_SIDE) / long).min(MOST_ZOOM);
    let side = |v: f64| ((v * scale).round() as usize).clamp(1, MAX_PICTURE_SIDE as usize);
    (side(covers.x), side(covers.y), scale)
}

/// Fill the closed paths of `traced`, even-odd within each group so holes
/// stay empty, later groups over earlier ones. Each group takes its own
/// colour, or `tint` for all. `width` × `height` is the source's size.
///
/// # Errors
/// [`TraceError`]: an empty size, the budget exceeded, or cancelled.
pub fn fill_picture(
    traced: &Traced,
    width: u32,
    height: u32,
    tint: Option<[u8; 3]>,
    budget: &mut Budget,
) -> Result<Picture, TraceError> {
    if width == 0 || height == 0 {
        return Err(TraceError::BadImage);
    }
    let covers = Vec2::new(f64::from(width), f64::from(height));
    let (w, h, scale) = sized(covers);
    budget.spend(w * h)?;
    let mut rgba = vec![0u8; w * h * 4];
    let mut rows: Vec<Vec<f64>> = vec![Vec::new(); h];
    for group in &traced.groups {
        for path in group.paths.iter().filter(|p| p.closed) {
            cross(path, scale, &mut rows, budget)?;
        }
        let [r, g, b] = tint.unwrap_or(group.colour);
        for (y, xs) in rows.iter_mut().enumerate() {
            if xs.is_empty() {
                continue;
            }
            xs.sort_by(f64::total_cmp);
            for &[left, right] in xs.as_chunks::<2>().0 {
                // The pixels whose centres are between the two crossings.
                let from = (left - 0.5).ceil().clamp(0.0, w as f64) as usize;
                let to = (right - 0.5).ceil().clamp(0.0, w as f64) as usize;
                budget.spend(to.saturating_sub(from))?;
                for x in from..to {
                    let i = (y * w + x) * 4;
                    rgba[i..i + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
            xs.clear();
        }
    }
    Ok(Picture {
        width: w,
        height: h,
        rgba,
        covers,
    })
}

/// Where `path`, at `scale`, crosses the middle of each row.
fn cross(
    path: &TracedPath,
    scale: f64,
    rows: &mut [Vec<f64>],
    budget: &mut Budget,
) -> Result<(), TraceError> {
    let height = rows.len() as f64;
    let mut edge = |a: Vec2, b: Vec2, budget: &mut Budget| -> Result<(), TraceError> {
        let (top, low) = if a.y <= b.y { (a, b) } else { (b, a) };
        // Rows with their middle in top.y..low.y: a shared end counts once.
        let from = (top.y - 0.5).ceil().clamp(0.0, height) as usize;
        let to = (low.y - 0.5).ceil().clamp(0.0, height) as usize;
        budget.spend(1 + to.saturating_sub(from))?;
        for (y, row) in rows.iter_mut().enumerate().take(to).skip(from) {
            let t = (y as f64 + 0.5 - top.y) / (low.y - top.y);
            row.push(top.x + (low.x - top.x) * t);
        }
        Ok(())
    };
    let Some(first) = path.segments.first() else {
        return Ok(());
    };
    let start = first.at(0.0) * scale;
    let mut at = start;
    for seg in &path.segments {
        let pieces = match *seg {
            Seg::Line(..) => 1,
            Seg::Cubic(a, b, c, d) => {
                let long = (a.distance(b) + b.distance(c) + c.distance(d)) * scale;
                ((long / 4.0).ceil() as usize).clamp(1, 64)
            }
        };
        for k in 1..=pieces {
            let next = seg.at(k as f64 / pieces as f64) * scale;
            edge(at, next, budget)?;
            at = next;
        }
    }
    edge(at, start, budget)
}

/// The dark area a Centreline trace takes its lines from, in grey.
///
/// # Errors
/// [`TraceError`]: bad input, the budget exceeded, or cancelled.
pub fn dark_picture(
    width: u32,
    height: u32,
    rgba: &[u8],
    level: Option<u8>,
    filters: Filters,
    limits: &Limits,
    budget: &mut Budget,
) -> Result<Picture, TraceError> {
    let px = prepare(width, height, rgba, filters, limits, budget)?;
    let lum = px.luminance();
    let level = level.unwrap_or_else(|| otsu(&lum));
    let dark = bitmap::threshold(px.width, px.height, &lum, level);
    let covers = Vec2::new(
        ((px.width * px.factor) as f64).min(f64::from(width)),
        ((px.height * px.factor) as f64).min(f64::from(height)),
    );
    let (w, h, scale) = sized(covers);
    budget.spend(w * h)?;
    let per = scale * px.factor as f64;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let at = |v: usize| ((v as f64 + 0.5) / per) as i64;
            if dark.get(at(x), at(y)) {
                let i = (y * w + x) * 4;
                out[i..i + 4].copy_from_slice(&[128, 128, 128, 255]);
            }
        }
    }
    Ok(Picture {
        width: w,
        height: h,
        rgba: out,
        covers,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{Outer, Params, trace};

    /// A 60 × 60 black square with a white square in its middle.
    fn ring() -> Vec<u8> {
        (0..60u32 * 60)
            .flat_map(|i| {
                let (x, y) = (i % 60, i / 60);
                let ink = (10..50).contains(&x)
                    && (10..50).contains(&y)
                    && !((22..38).contains(&x) && (22..38).contains(&y));
                let v = if ink { 0 } else { 255 };
                [v, v, v, 255]
            })
            .collect()
    }

    /// The pixel over source point (x, y).
    fn at(p: &Picture, x: f64, y: f64) -> [u8; 4] {
        let (x, y) = (
            (x * p.width as f64 / p.covers.x) as usize,
            (y * p.height as f64 / p.covers.y) as usize,
        );
        let i = (y * p.width + x) * 4;
        p.rgba[i..i + 4].try_into().unwrap()
    }

    fn filled(outer: Option<Outer>, tint: Option<[u8; 3]>) -> Picture {
        let params = Params {
            outer,
            ..Params::default()
        };
        let mut budget = Budget::new(u64::MAX);
        let t = trace(60, 60, &ring(), &params, &Limits::default(), &mut budget).unwrap();
        fill_picture(&t, 60, 60, tint, &mut budget).unwrap()
    }

    #[test]
    fn a_ring_keeps_its_hole_until_only_the_outer_edge_is_traced() {
        let p = filled(None, None);
        assert_eq!((p.width, p.height), (480, 480));
        assert_eq!(at(&p, 15.0, 30.0), [0, 0, 0, 255]);
        assert_eq!(at(&p, 30.0, 30.0)[3], 0, "the hole");
        assert_eq!(at(&p, 4.0, 4.0)[3], 0, "outside");
        let p = filled(Some(Outer::Each), Some([9, 8, 7]));
        assert_eq!(at(&p, 30.0, 30.0), [9, 8, 7, 255]);
        assert_eq!(at(&p, 4.0, 4.0)[3], 0);
    }

    #[test]
    fn a_picture_is_never_longer_than_its_limit() {
        let (w, h, scale) = sized(Vec2::new(10_000.0, 500.0));
        assert_eq!((w, h), (2048, 102));
        assert!((scale - 0.2048).abs() < 1e-12);
    }

    #[test]
    fn the_dark_area_is_grey_and_the_budget_holds() {
        let mut budget = Budget::new(u64::MAX);
        let limits = Limits::default();
        let off = Filters::default();
        let p = dark_picture(60, 60, &ring(), None, off, &limits, &mut budget).unwrap();
        assert_eq!(at(&p, 15.0, 30.0), [128, 128, 128, 255]);
        assert_eq!(at(&p, 30.0, 30.0)[3], 0);
        let mut small = Budget::new(100);
        assert_eq!(
            dark_picture(60, 60, &ring(), None, off, &limits, &mut small),
            Err(TraceError::Budget)
        );
    }
}
