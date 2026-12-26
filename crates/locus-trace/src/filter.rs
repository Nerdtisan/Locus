// SPDX-License-Identifier: AGPL-3.0-or-later
//! Filters run over a picture before it is traced (#858), kept apart from
//! the tracer so preparing a reference (#860) can use them too.
//!
//! Integer arithmetic throughout: the same picture gives the same pixels on
//! every system. The cost of a pass does not grow with its radius.

use crate::{Budget, TraceError};

/// The largest radius, in the picture's pixels.
pub const MAX_RADIUS: u8 = 100;

/// Which filters to run, each with its radius in the picture's pixels
/// (1 to [`MAX_RADIUS`]). `None` is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Filters {
    /// Blurs, so noise and grain drop out.
    pub low: Option<u8>,
    /// Takes away slow changes of brightness, such as shadows.
    pub high: Option<u8>,
}

impl Filters {
    /// For a picture already shrunk by `factor`: the same reach on the
    /// original, at least one pixel.
    pub(crate) fn shrunk(self, factor: usize) -> Self {
        let f = factor.max(1);
        let by = |r: u8| ((usize::from(r) + f / 2) / f).clamp(1, usize::from(MAX_RADIUS)) as u8;
        Self {
            low: self.low.map(by),
            high: self.high.map(by),
        }
    }
}

/// Run `filters` over `rgb`, `width` × `height`, row by row: the low pass
/// first, so the high pass doesn't bring its noise back out.
///
/// # Errors
/// [`TraceError`]: the size and the pixels don't match, the budget is
/// exceeded, or cancelled.
pub fn apply(
    width: usize,
    height: usize,
    rgb: &mut [[u8; 3]],
    filters: Filters,
    budget: &mut Budget,
) -> Result<(), TraceError> {
    if width.checked_mul(height) != Some(rgb.len()) || rgb.is_empty() {
        return Err(TraceError::BadImage);
    }
    if let Some(radius) = filters.low {
        for c in 0..3 {
            let mut plane: Vec<u8> = rgb.iter().map(|p| p[c]).collect();
            blur(width, height, &mut plane, radius, budget)?;
            for (p, v) in rgb.iter_mut().zip(plane) {
                p[c] = v;
            }
        }
    }
    if let Some(radius) = filters.high {
        high_pass(width, height, rgb, radius, budget)?;
    }
    Ok(())
}

/// Each pixel's brightness less its blurred brightness, plus the mean. The
/// same change goes to all three channels, so colours stay.
fn high_pass(
    width: usize,
    height: usize,
    rgb: &mut [[u8; 3]],
    radius: u8,
    budget: &mut Budget,
) -> Result<(), TraceError> {
    budget.spend(rgb.len() * 2)?;
    // Rec. 709 weights in 65 536ths.
    let mut slow: Vec<u8> = rgb
        .iter()
        .map(|[r, g, b]| {
            let l = 13_933 * u32::from(*r) + 46_871 * u32::from(*g) + 4_732 * u32::from(*b);
            ((l + 32_768) >> 16) as u8
        })
        .collect();
    let total: u64 = slow.iter().map(|v| u64::from(*v)).sum();
    let mean = ((total + slow.len() as u64 / 2) / slow.len() as u64) as i32;
    blur(width, height, &mut slow, radius, budget)?;
    for (p, slow) in rgb.iter_mut().zip(slow) {
        let change = mean - i32::from(slow);
        *p = p.map(|v| (i32::from(v) + change).clamp(0, 255) as u8);
    }
    Ok(())
}

/// Close to a Gaussian: three box blurs whose half widths add up to
/// `radius`. The picture's edge pixels carry on outwards.
fn blur(
    width: usize,
    height: usize,
    plane: &mut [u8],
    radius: u8,
    budget: &mut Budget,
) -> Result<(), TraceError> {
    let r = usize::from(radius.clamp(1, MAX_RADIUS));
    let mut line = Vec::new();
    for half in [r.div_ceil(3), (r + 1) / 3, r / 3] {
        if half == 0 {
            continue;
        }
        budget.spend(plane.len() * 2)?;
        for row in plane.chunks_mut(width) {
            line.clear();
            line.extend_from_slice(row);
            box_line(&line, row, 0, 1, half);
        }
        for x in 0..width {
            line.clear();
            line.extend((0..height).map(|y| plane[y * width + x]));
            box_line(&line, plane, x, width, half);
        }
    }
    Ok(())
}

/// The running mean of `from`, `half` pixels each side, written to every
/// `step`th pixel of `to` from `start`.
fn box_line(from: &[u8], to: &mut [u8], start: usize, step: usize, half: usize) {
    let last = from.len() as isize - 1;
    let at = |i: isize| u32::from(from[i.clamp(0, last) as usize]);
    let half = half as isize;
    let wide = (2 * half + 1) as u32;
    let mut sum: u32 = (-half..=half).map(at).sum();
    for i in 0..from.len() {
        to[start + i * step] = ((sum + wide / 2) / wide) as u8;
        let i = i as isize;
        sum = sum + at(i + half + 1) - at(i - half);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn grey(width: usize, height: usize, f: impl Fn(usize, usize) -> u8) -> Vec<[u8; 3]> {
        (0..width * height)
            .map(|i| [f(i % width, i / width); 3])
            .collect()
    }

    fn run(w: usize, h: usize, rgb: &mut [[u8; 3]], low: Option<u8>, high: Option<u8>) {
        let mut budget = Budget::new(u64::MAX);
        apply(w, h, rgb, Filters { low, high }, &mut budget).unwrap();
    }

    #[test]
    fn a_flat_picture_stays_as_it_was() {
        let mut p = grey(20, 10, |_, _| 77);
        run(20, 10, &mut p, Some(100), None);
        assert_eq!(p, grey(20, 10, |_, _| 77));
        run(20, 10, &mut p, None, Some(3));
        assert_eq!(p, grey(20, 10, |_, _| 77));
    }

    #[test]
    fn a_blur_reaches_its_radius_and_no_further() {
        for r in 1..=7u8 {
            let mut p = grey(41, 1, |x, _| if x == 20 { 255 } else { 0 });
            run(41, 1, &mut p, Some(r), None);
            let lit: Vec<usize> = (0..41).filter(|x| p[*x][0] > 0).collect();
            assert!(!lit.is_empty(), "radius {r}");
            assert!(
                lit.iter().all(|x| x.abs_diff(20) <= usize::from(r)),
                "radius {r}: {lit:?}"
            );
        }
    }

    #[test]
    fn a_high_pass_evens_out_a_slope_and_keeps_colours_apart() {
        // A thin dark line on paper that gets darker to the right.
        let mut p = grey(200, 3, |x, _| {
            let paper = 250 - x as u8 / 2;
            if x % 50 == 25 { paper - 80 } else { paper }
        });
        run(200, 3, &mut p, None, Some(9));
        let paper = [p[210][0], p[360][0]];
        assert!(paper[0].abs_diff(paper[1]) < 8, "{paper:?}");
        assert!(p[225][0] + 50 < paper[0]);
        assert!(p[375][0] + 50 < paper[1]);

        let mut p = vec![[200, 40, 40]; 100];
        run(10, 10, &mut p, None, Some(4));
        assert!(p.iter().all(|c| c[0] > c[1] && c[1] == c[2]), "{:?}", p[0]);
    }

    #[test]
    fn bad_sizes_budget_and_cancel_are_errors() {
        let f = Filters {
            low: Some(3),
            high: None,
        };
        let mut p = grey(10, 10, |_, _| 0);
        let mut budget = Budget::new(u64::MAX);
        assert_eq!(
            apply(9, 10, &mut p, f, &mut budget),
            Err(TraceError::BadImage)
        );
        let mut budget = Budget::new(10);
        assert_eq!(
            apply(10, 10, &mut p, f, &mut budget),
            Err(TraceError::Budget)
        );
        let mut big = grey(400, 400, |_, _| 0);
        let mut stop = || true;
        let mut budget = Budget::new(u64::MAX).with_cancel(&mut stop);
        assert_eq!(
            apply(400, 400, &mut big, f, &mut budget),
            Err(TraceError::Cancelled)
        );
    }

    #[test]
    fn the_radius_shrinks_with_the_picture() {
        let f = Filters {
            low: Some(1),
            high: Some(30),
        };
        assert_eq!(f.shrunk(1), f);
        assert_eq!(f.shrunk(3).low, Some(1));
        assert_eq!(f.shrunk(3).high, Some(10));
    }
}
