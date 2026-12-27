// SPDX-License-Identifier: AGPL-3.0-or-later
//! Images in and one-bit bitmaps out: luminance, Otsu's threshold, Sobel
//! edges, k-means colour quantisation and box downsampling (ADR 0019
//! decision 8). Everything is bounded by the caller's [`Budget`].

use crate::{Budget, TraceError};

/// A one-bit image: `true` is ink. Row 0 is the image's top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub width: usize,
    pub height: usize,
    bits: Vec<bool>,
}

impl Bitmap {
    #[must_use]
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            bits: vec![false; width * height],
        }
    }

    /// Ink at (x, y); anything outside the image is paper.
    #[must_use]
    pub fn get(&self, x: i64, y: i64) -> bool {
        if x < 0 || y < 0 {
            return false;
        }
        let (x, y) = (x as usize, y as usize);
        x < self.width && y < self.height && self.bits[y * self.width + x]
    }

    pub fn set(&mut self, x: usize, y: usize, v: bool) {
        if x < self.width && y < self.height {
            self.bits[y * self.width + x] = v;
        }
    }

    /// Adds `other`'s ink to this one (same size).
    pub(crate) fn unite(&mut self, other: &Bitmap) {
        for (a, b) in self.bits.iter_mut().zip(&other.bits) {
            *a |= *b;
        }
    }

    /// Fills the holes (#858, outer edge only): paper that can't be walked
    /// to from outside the image, going up, down or sideways.
    pub(crate) fn fill_holes(&mut self, budget: &mut Budget) -> Result<(), TraceError> {
        let (w, h) = (self.width, self.height);
        budget.spend(w * h * 2)?;
        let mut outside = vec![false; w * h];
        let mut todo = Vec::new();
        let rim = (0..w)
            .flat_map(|x| [x, (h - 1) * w + x])
            .chain((0..h).flat_map(|y| [y * w, y * w + w - 1]));
        for i in rim {
            if !self.bits[i] && !outside[i] {
                outside[i] = true;
                todo.push(i);
            }
        }
        while let Some(i) = todo.pop() {
            let (x, y) = (i % w, i / w);
            let next = [
                (x > 0).then(|| i - 1),
                (x + 1 < w).then(|| i + 1),
                (y > 0).then(|| i - w),
                (y + 1 < h).then(|| i + w),
            ];
            for j in next.into_iter().flatten() {
                if !self.bits[j] && !outside[j] {
                    outside[j] = true;
                    todo.push(j);
                }
            }
        }
        for (b, out) in self.bits.iter_mut().zip(outside) {
            *b = !out;
        }
        Ok(())
    }

    pub(crate) fn flip(&mut self, x: usize, y: usize) {
        if x < self.width && y < self.height {
            let i = y * self.width + x;
            self.bits[i] = !self.bits[i];
        }
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.bits.iter().filter(|b| **b).count()
    }
}

/// An RGBA8 image as decoded, at most `max_pixels`: larger images are box
/// downsampled by a whole factor (returned) so tracing stays bounded.
#[derive(Clone, Debug)]
pub(crate) struct Pixels {
    pub width: usize,
    pub height: usize,
    /// RGB, alpha composited onto white.
    pub rgb: Vec<[u8; 3]>,
    /// Source pixels per traced pixel, along each axis.
    pub factor: usize,
    /// Mostly see-through: white in `rgb`, but no colour of the picture's.
    pub clear: Vec<bool>,
}

impl Pixels {
    pub(crate) fn from_rgba(
        width: u32,
        height: u32,
        rgba: &[u8],
        max_pixels: usize,
        budget: &mut Budget,
    ) -> Result<Self, TraceError> {
        let (w, h) = (width as usize, height as usize);
        let n = w.checked_mul(h).ok_or(TraceError::BadImage)?;
        if w == 0 || h == 0 || rgba.len() != n.checked_mul(4).ok_or(TraceError::BadImage)? {
            return Err(TraceError::BadImage);
        }
        let mut factor = 1;
        while (w / factor) * (h / factor) > max_pixels.max(1) {
            factor += 1;
        }
        let (tw, th) = ((w / factor).max(1), (h / factor).max(1));
        let mut rgb = Vec::with_capacity(tw * th);
        let mut clear = Vec::with_capacity(tw * th);
        for ty in 0..th {
            budget.spend(tw * factor * factor)?;
            for tx in 0..tw {
                let mut sum = [0u32; 3];
                let mut k = 0u32;
                let mut alpha = 0u32;
                for y in ty * factor..((ty + 1) * factor).min(h) {
                    for x in tx * factor..((tx + 1) * factor).min(w) {
                        let i = (y * w + x) * 4;
                        let a = u32::from(rgba[i + 3]);
                        for c in 0..3 {
                            // Transparent shows the white page.
                            sum[c] += (u32::from(rgba[i + c]) * a + 255 * (255 - a)) / 255;
                        }
                        k += 1;
                        alpha += a;
                    }
                }
                let k = k.max(1);
                rgb.push([(sum[0] / k) as u8, (sum[1] / k) as u8, (sum[2] / k) as u8]);
                clear.push(alpha / k < 128);
            }
        }
        Ok(Self {
            width: tw,
            height: th,
            rgb,
            factor,
            clear,
        })
    }

    /// Rec. 709 luminance per pixel.
    pub(crate) fn luminance(&self) -> Vec<u8> {
        self.rgb
            .iter()
            .map(|[r, g, b]| {
                let l = 0.2126 * f64::from(*r) + 0.7152 * f64::from(*g) + 0.0722 * f64::from(*b);
                l.round().clamp(0.0, 255.0) as u8
            })
            .collect()
    }
}

/// Otsu's threshold: the level that best separates the histogram into two
/// classes (maximum between-class variance).
#[must_use]
pub fn otsu(values: &[u8]) -> u8 {
    let mut hist = [0u64; 256];
    for v in values {
        hist[usize::from(*v)] += 1;
    }
    let total = values.len() as f64;
    if total == 0.0 {
        return 128;
    }
    let sum_all: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, c)| i as f64 * *c as f64)
        .sum();
    let (mut w0, mut sum0, mut best, mut level) = (0.0, 0.0, -1.0, 128u8);
    for (t, c) in hist.iter().enumerate() {
        w0 += *c as f64;
        if w0 == 0.0 {
            continue;
        }
        let w1 = total - w0;
        if w1 == 0.0 {
            break;
        }
        sum0 += t as f64 * *c as f64;
        let (m0, m1) = (sum0 / w0, (sum_all - sum0) / w1);
        let between = w0 * w1 * (m0 - m1) * (m0 - m1);
        if between > best {
            best = between;
            level = t as u8;
        }
    }
    level
}

/// Ink where `values` are at most `level` (dark on light).
pub(crate) fn threshold(width: usize, height: usize, values: &[u8], level: u8) -> Bitmap {
    let mut b = Bitmap::new(width, height);
    for (i, v) in values.iter().enumerate() {
        if *v <= level {
            b.bits[i] = true;
        }
    }
    b
}

/// Sobel gradient magnitude, scaled to 0..=255 and inverted so edges are
/// dark (they threshold as ink like any drawing).
pub(crate) fn sobel(
    width: usize,
    height: usize,
    lum: &[u8],
    budget: &mut Budget,
) -> Result<Vec<u8>, TraceError> {
    let at = |x: i64, y: i64| -> f64 {
        let x = x.clamp(0, width as i64 - 1) as usize;
        let y = y.clamp(0, height as i64 - 1) as usize;
        f64::from(lum[y * width + x])
    };
    let mut mags = Vec::with_capacity(width * height);
    for y in 0..height as i64 {
        budget.spend(width)?;
        for x in 0..width as i64 {
            let gx = at(x + 1, y - 1) + 2.0 * at(x + 1, y) + at(x + 1, y + 1)
                - at(x - 1, y - 1)
                - 2.0 * at(x - 1, y)
                - at(x - 1, y + 1);
            let gy = at(x - 1, y + 1) + 2.0 * at(x, y + 1) + at(x + 1, y + 1)
                - at(x - 1, y - 1)
                - 2.0 * at(x, y - 1)
                - at(x + 1, y - 1);
            mags.push((gx * gx + gy * gy).sqrt());
        }
    }
    let max = mags.iter().copied().fold(0.0_f64, f64::max);
    let scale = if max > 0.0 { 255.0 / max } else { 0.0 };
    Ok(mags
        .into_iter()
        .map(|m| 255 - (m * scale).round().clamp(0.0, 255.0) as u8)
        .collect())
}

/// `k` colours by k-means (deterministic: the first centres are spread
/// along the luminance order), and each pixel's colour index.
///
/// Spread along brightness, a colour that covers little of the picture
/// never gets a centre of its own (#830), so a colour the result misses is
/// then moved in: see [`repair`]. A picture that misses none comes out as
/// plain k-means does.
pub(crate) fn quantise(
    px: &Pixels,
    k: usize,
    budget: &mut Budget,
) -> Result<(Vec<[u8; 3]>, Vec<u8>), TraceError> {
    let k = k.clamp(2, crate::MAX_COLOURS);
    let n = px.rgb.len();
    let mut centres = seeds(px, k);
    let mut labels = vec![0u8; n];
    let mut sizes = kmeans(px, &mut centres, 0, &mut labels, budget)?;
    // Each repair puts one missed colour in, so k bound them.
    budget.spend(n)?;
    let bins = Bins::of(px);
    for _ in 0..k {
        if !repair(&bins, &mut centres, 0, &sizes, n) {
            break;
        }
        sizes = kmeans(px, &mut centres, 0, &mut labels, budget)?;
    }
    Ok((bytes(&centres), labels))
}

fn bytes(centres: &[[f64; 3]]) -> Vec<[u8; 3]> {
    centres
        .iter()
        .map(|c| c.map(|v| v.round().clamp(0.0, 255.0) as u8))
        .collect()
}

/// As [`quantise`], with `fixed` colours first and left as they are (#921):
/// the other `k - fixed.len()` are found among what they leave. Each pixel
/// goes to the nearest of them all. `fixed` is not empty.
pub(crate) fn quantise_with(
    px: &Pixels,
    k: usize,
    fixed: &[[u8; 3]],
    budget: &mut Budget,
) -> Result<(Vec<[u8; 3]>, Vec<u8>), TraceError> {
    let held = fixed.len().min(crate::MAX_COLOURS);
    let k = k.clamp(held, crate::MAX_COLOURS);
    let n = px.rgb.len();
    let mut centres: Vec<[f64; 3]> = fixed[..held].iter().map(|c| c.map(f64::from)).collect();
    budget.spend(n)?;
    let bins = Bins::of(px);
    while centres.len() < k {
        budget.spend(bins.count.len())?;
        centres.push(bins.farthest(&centres, colour_floor(n)));
    }
    let mut labels = vec![0u8; n];
    let mut sizes = kmeans(px, &mut centres, held, &mut labels, budget)?;
    for _ in held..k {
        if !repair(&bins, &mut centres, held, &sizes, n) {
            break;
        }
        sizes = kmeans(px, &mut centres, held, &mut labels, budget)?;
    }
    Ok((bytes(&centres), labels))
}

/// `k` starting centres spread along the luminance order.
fn seeds(px: &Pixels, k: usize) -> Vec<[f64; 3]> {
    let n = px.rgb.len();
    let mut order: Vec<usize> = (0..n).collect();
    let lum = px.luminance();
    order.sort_by_key(|i| lum[*i]);
    (0..k)
        .map(|c| {
            let i = order[((2 * c + 1) * n / (2 * k)).min(n - 1)];
            px.rgb[i].map(f64::from)
        })
        .collect()
}

/// Lloyd's rounds from `centres` (at most 16); the size of each cluster.
/// The first `held` centres don't move.
fn kmeans(
    px: &Pixels,
    centres: &mut [[f64; 3]],
    held: usize,
    labels: &mut [u8],
    budget: &mut Budget,
) -> Result<Vec<usize>, TraceError> {
    let (n, k) = (px.rgb.len(), centres.len());
    let mut counts = vec![0usize; k];
    for _ in 0..16 {
        budget.spend(n * k)?;
        let mut sums = vec![[0.0f64; 4]; k];
        let mut changed = false;
        for (i, p) in px.rgb.iter().enumerate() {
            let p = p.map(f64::from);
            let best = (0..k)
                .min_by(|a, b| dist2(&p, &centres[*a]).total_cmp(&dist2(&p, &centres[*b])))
                .unwrap_or(0);
            if labels[i] != best as u8 {
                labels[i] = best as u8;
                changed = true;
            }
            let s = &mut sums[best];
            s[0] += p[0];
            s[1] += p[1];
            s[2] += p[2];
            s[3] += 1.0;
        }
        for (c, s) in centres.iter_mut().zip(&sums).skip(held) {
            if s[3] > 0.0 {
                *c = [s[0] / s[3], s[1] / s[3], s[2] / s[3]];
            }
        }
        counts = sums.iter().map(|s| s[3] as usize).collect();
        if !changed {
            break;
        }
    }
    Ok(counts)
}

/// The picture's colours in 32 steps a channel: how many pixels, and their
/// mean.
struct Bins {
    count: Vec<usize>,
    mean: Vec<[f64; 3]>,
}

impl Bins {
    fn of(px: &Pixels) -> Self {
        let mut count = vec![0usize; 1 << 15];
        let mut sum = vec![[0.0f64; 3]; 1 << 15];
        for p in &px.rgb {
            let b = (usize::from(p[0] >> 3) << 10)
                | (usize::from(p[1] >> 3) << 5)
                | usize::from(p[2] >> 3);
            count[b] += 1;
            for (s, v) in sum[b].iter_mut().zip(p) {
                *s += f64::from(*v);
            }
        }
        let mean = sum
            .iter()
            .zip(&count)
            .map(|(s, c)| s.map(|v| v / (*c).max(1) as f64))
            .collect();
        Self { count, mean }
    }

    /// The colour most worth a centre of its own: its pixels times their
    /// squared distance to the nearest centre, from `floor` pixels up if
    /// there is one that big and not yet a centre.
    fn farthest(&self, centres: &[[f64; 3]], floor: usize) -> [f64; 3] {
        let mut best = (0.0, 0.0, [0.0; 3]);
        for (b, c) in self.count.iter().enumerate().filter(|(_, c)| **c > 0) {
            let m = &self.mean[b];
            let d = centres
                .iter()
                .map(|ce| dist2(m, ce))
                .fold(f64::MAX, f64::min);
            let gain = *c as f64 * d;
            let big = if *c >= floor { gain } else { 0.0 };
            if (big, gain) > (best.0, best.1) {
                best = (big, gain, *m);
            }
        }
        best.2
    }
}

/// Fewest pixels (of `n`) a colour needs to count as one: specks and the
/// thin soft edge between two colours are spread over many steps and stay
/// under it.
fn colour_floor(n: usize) -> usize {
    (n / 100).max(16)
}

/// How far (in 0 to 255 steps a channel, as a straight line) a colour must
/// be from every centre to be missed.
const MISSED_DIST: f64 = 64.0;

/// Moves one centre (not one of the first `held`) onto a colour the result misses, when that is worth
/// more than the centre it takes from: the missed colour's pixels times
/// their squared distance to the nearest centre against the same for the
/// centre that is missed least (the pixels it holds times the squared
/// distance to the centre nearest it), so a bigger distinct colour is never
/// given up for a smaller one. Ties go to the lower index. Returns whether
/// a centre moved.
fn repair(bins: &Bins, centres: &mut [[f64; 3]], held: usize, sizes: &[usize], n: usize) -> bool {
    let floor = colour_floor(n);
    let mut want: Option<(f64, usize)> = None;
    for (b, c) in bins.count.iter().enumerate() {
        if *c < floor {
            continue;
        }
        let m = &bins.mean[b];
        let d = centres
            .iter()
            .map(|ce| dist2(m, ce))
            .fold(f64::MAX, f64::min);
        if d.sqrt() < MISSED_DIST {
            continue;
        }
        let gain = *c as f64 * d;
        if want.is_none_or(|(g, _)| gain > g) {
            want = Some((gain, b));
        }
    }
    let Some((gain, b)) = want else {
        return false;
    };
    let mut drop: Option<(f64, usize)> = None;
    for i in held..centres.len() {
        let near = (0..centres.len())
            .filter(|j| *j != i)
            .map(|j| dist2(&centres[i], &centres[j]))
            .fold(f64::MAX, f64::min);
        let loss = sizes[i] as f64 * near;
        if drop.is_none_or(|(l, _)| loss < l) {
            drop = Some((loss, i));
        }
    }
    match drop {
        Some((loss, i)) if loss < gain => {
            centres[i] = bins.mean[b];
            true
        }
        _ => false,
    }
}

fn dist2(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture of `w` x `h`, each pixel's colour from `f(x, y)`.
    fn picture(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Pixels {
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let c = f(x, y);
                rgba.extend([c[0], c[1], c[2], 255]);
            }
        }
        let mut budget = Budget::new(u64::MAX);
        Pixels::from_rgba(w, h, &rgba, 1_000_000, &mut budget).unwrap_or_else(|_| unreachable!())
    }

    fn quantised(px: &Pixels, k: usize) -> (Vec<[u8; 3]>, Vec<u8>) {
        let mut budget = Budget::new(u64::MAX);
        quantise(px, k, &mut budget).unwrap_or_else(|_| unreachable!())
    }

    /// Plain k-means from the brightness seeds, as before #830.
    fn plain(px: &Pixels, k: usize) -> (Vec<[u8; 3]>, Vec<u8>) {
        let mut budget = Budget::new(u64::MAX);
        let mut centres = seeds(px, k);
        let mut labels = vec![0u8; px.rgb.len()];
        kmeans(px, &mut centres, 0, &mut labels, &mut budget).unwrap_or_else(|_| unreachable!());
        let colours = centres
            .iter()
            .map(|c| c.map(|v| v.round().clamp(0.0, 255.0) as u8))
            .collect();
        (colours, labels)
    }

    fn near(colours: &[[u8; 3]], want: [u8; 3]) -> bool {
        colours.iter().any(|c| {
            let d: i32 = (0..3)
                .map(|i| (i32::from(c[i]) - i32::from(want[i])).pow(2))
                .sum();
            d < 30 * 30
        })
    }

    #[test]
    fn a_small_dark_area_on_light_keeps_its_colour() {
        // About 12% black on white (#830).
        let px = picture(100, 100, |x, y| {
            if x < 35 && y < 35 {
                [0, 0, 0]
            } else {
                [255; 3]
            }
        });
        // Plain k-means missed it: that is the bug.
        assert!(!near(&plain(&px, 2).0, [0, 0, 0]));
        for k in 2..=4 {
            let (colours, labels) = quantised(&px, k);
            assert!(near(&colours, [0, 0, 0]), "k {k}: {colours:?}");
            assert!(near(&colours, [255; 3]), "k {k}: {colours:?}");
            assert_eq!(
                labels
                    .iter()
                    .filter(|l| colours[usize::from(**l)][0] < 60)
                    .count(),
                35 * 35,
                "k {k}"
            );
        }
    }

    #[test]
    fn a_small_light_area_on_dark_and_a_small_accent_keep_theirs() {
        let px = picture(100, 100, |x, y| {
            if x < 20 && y < 20 {
                [250, 250, 250]
            } else {
                [10, 10, 10]
            }
        });
        for k in 2..=4 {
            assert!(near(&quantised(&px, k).0, [250; 3]), "light, k {k}");
        }
        // Grey with a 3% red accent.
        let px = picture(100, 100, |x, y| {
            if x < 10 && y < 30 {
                [220, 30, 30]
            } else {
                [128; 3]
            }
        });
        for k in 2..=4 {
            assert!(near(&quantised(&px, k).0, [220, 30, 30]), "accent, k {k}");
        }
    }

    #[test]
    fn specks_and_soft_edges_are_not_colours_of_their_own() {
        // Black on white with a few stray dots and a three-step soft edge.
        let px = picture(200, 200, |x, y| {
            if (x == 7 && y == 9) || (x == 150 && y == 3) || (x == 90 && y == 170) {
                [255, 0, 0]
            } else if x < 97 {
                [0; 3]
            } else if x < 100 {
                [[64; 3], [128; 3], [192; 3]][(x - 97) as usize]
            } else {
                [255; 3]
            }
        });
        for k in 2..=3 {
            let (colours, _) = quantised(&px, k);
            assert!(!near(&colours, [255, 0, 0]), "k {k}: {colours:?}");
            assert_eq!(quantised(&px, k), plain(&px, k), "k {k}");
        }
    }

    #[test]
    fn a_picture_that_misses_nothing_comes_out_as_plain_k_means_does() {
        let pics = [
            picture(90, 90, |x, _| {
                [[200, 30, 30], [30, 200, 30], [30, 30, 200]][(x / 30) as usize]
            }),
            picture(80, 80, |x, y| {
                [(x * 3) as u8, (y * 3) as u8, ((x + y) * 2) as u8]
            }),
            picture(64, 64, |x, y| {
                if (x / 8 + y / 8) % 2 == 0 {
                    [20; 3]
                } else {
                    [230; 3]
                }
            }),
            picture(60, 60, |x, y| {
                let v = (x * 31 + y * 17) % 256;
                [v as u8; 3]
            }),
        ];
        for (i, px) in pics.iter().enumerate() {
            for k in 2..=5 {
                assert_eq!(quantised(px, k), plain(px, k), "picture {i}, k {k}");
            }
        }
    }

    #[test]
    fn the_same_picture_gives_the_same_colours_every_time() {
        let px = picture(
            100,
            100,
            |x, y| if x < 35 && y < 35 { [0; 3] } else { [255; 3] },
        );
        assert_eq!(quantised(&px, 3), quantised(&px, 3));
    }

    #[test]
    fn a_repair_does_not_drop_a_bigger_colour_for_a_smaller_one() {
        // Four colours in k = 3: the two big ones and the mid-size one stay.
        let px = picture(100, 100, |x, y| {
            if x < 45 {
                [0; 3]
            } else if x < 90 {
                [255; 3]
            } else if y < 6 {
                [255, 0, 0]
            } else {
                [0, 0, 255]
            }
        });
        let (colours, _) = quantised(&px, 3);
        assert!(
            near(&colours, [0; 3]) && near(&colours, [255; 3]),
            "{colours:?}"
        );
        assert!(near(&colours, [0, 0, 255]), "{colours:?}");
    }

    #[test]
    fn otsu_splits_two_clusters() {
        let mut v = vec![20u8; 100];
        v.extend(vec![220u8; 100]);
        let t = otsu(&v);
        assert!((20..220).contains(&t), "{t}");
    }

    #[test]
    fn large_images_are_downsampled_by_a_whole_factor() {
        let (w, h) = (100u32, 60u32);
        let rgba = vec![255u8; (w * h * 4) as usize];
        let mut budget = Budget::new(u64::MAX);
        let p =
            Pixels::from_rgba(w, h, &rgba, 1_000, &mut budget).unwrap_or_else(|_| unreachable!());
        assert!(p.width * p.height <= 1_000);
        assert_eq!(p.factor, 3);
        assert!(Pixels::from_rgba(w, h, &rgba[..10], 1_000, &mut budget).is_err());
        assert!(Pixels::from_rgba(0, 5, &[], 1_000, &mut budget).is_err());
    }
}
