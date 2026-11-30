// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shrinking an image row by row (#533): each source pixel is shared out by
//! area over the pixels it covers, so any ratio keeps every edge exactly
//! where it was, and only one output row is held besides the result.

/// Rows of `channels` bytes a pixel (1 grey, 2 grey and alpha, 3 RGB, 4
/// RGBA), shrunk to straight RGBA8.
pub(crate) struct Downsampler {
    src: (u32, u32),
    dst: (u32, u32),
    /// For each source column: its output column, the share in it, and the
    /// share in the next one.
    cols: Vec<(usize, f32, f32)>,
    /// The source row being read, averaged across.
    line: Vec<f32>,
    /// Output rows being filled: this one and the next.
    row: Vec<f32>,
    next: Vec<f32>,
    y: u32,
    out: Vec<u8>,
    opaque: bool,
}

/// How source cell `i` of `from` falls on `to` ≤ `from` cells: the output
/// cell, the share of an output cell in it, and the share in the next.
fn share(i: u32, from: u32, to: u32) -> (usize, f32, f32) {
    let (i, from, to) = (u64::from(i), u64::from(from), u64::from(to));
    let at = i * to / from;
    let boundary = (at + 1) * from;
    let end = (i + 1) * to;
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let part = |a: u64, b: u64| (b - a) as f64 as f32 / from as f32;
    #[allow(clippy::cast_possible_truncation)]
    let at = at as usize;
    if end <= boundary {
        (at, part(i * to, end), 0.0)
    } else {
        (at, part(i * to, boundary), part(boundary, end))
    }
}

impl Downsampler {
    /// From `src` to `dst` pixels (each `dst` side in `1..=` its `src`).
    pub(crate) fn new(src: (u32, u32), dst: (u32, u32)) -> Self {
        let dst = (dst.0.clamp(1, src.0.max(1)), dst.1.clamp(1, src.1.max(1)));
        let w = dst.0 as usize * 4;
        Self {
            src,
            dst,
            cols: (0..src.0).map(|x| share(x, src.0, dst.0)).collect(),
            line: vec![0.0; w],
            row: vec![0.0; w],
            next: vec![0.0; w],
            y: 0,
            out: Vec::with_capacity(w * dst.1 as usize),
            opaque: true,
        }
    }

    /// The next source row. Rows past the last one are ignored, and a short
    /// row counts its missing pixels as transparent.
    pub(crate) fn push(&mut self, data: &[u8], channels: usize) {
        if self.y >= self.src.1 {
            return;
        }
        self.line.fill(0.0);
        for (px, &(at, a, b)) in data.chunks_exact(channels.max(1)).zip(&self.cols) {
            let (r, g, bl, al) = match *px {
                [v] => (v, v, v, 255),
                [v, al] => (v, v, v, al),
                [r, g, bl] => (r, g, bl, 255),
                [r, g, bl, al, ..] => (r, g, bl, al),
                [] => continue,
            };
            self.opaque &= al == 255;
            // Colours weighted by their alpha, so clear pixels don't bleed.
            let al = f32::from(al);
            let v = [f32::from(r) * al, f32::from(g) * al, f32::from(bl) * al, al];
            let mut add = |at: usize, k: f32| {
                if let Some(cell) = self.line.get_mut(at * 4..at * 4 + 4) {
                    for (c, v) in cell.iter_mut().zip(v) {
                        *c += v * k;
                    }
                }
            };
            add(at, a);
            if b > 0.0 {
                add(at + 1, b);
            }
        }
        let (at, a, b) = share(self.y, self.src.1, self.dst.1);
        for (r, l) in self.row.iter_mut().zip(&self.line) {
            *r += l * a;
        }
        if b > 0.0 {
            for (r, l) in self.next.iter_mut().zip(&self.line) {
                *r += l * b;
            }
        }
        self.y += 1;
        // This output row is full once the next source row starts past it.
        if self.y == self.src.1 || share(self.y, self.src.1, self.dst.1).0 > at {
            self.emit();
        }
    }

    fn emit(&mut self) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = |v: f32| v.round().clamp(0.0, 255.0) as u8;
        for c in self.row.as_chunks::<4>().0 {
            let al = c[3];
            let un = |v: f32| if al > 0.0 { byte(v / al) } else { 0 };
            self.out.extend([un(c[0]), un(c[1]), un(c[2]), byte(al)]);
        }
        std::mem::swap(&mut self.row, &mut self.next);
        self.next.fill(0.0);
    }

    /// The result, once every row is in: pixels and whether they are all
    /// opaque. `None` when rows are missing (a truncated file).
    pub(crate) fn finish(self) -> Option<(Vec<u8>, bool)> {
        let want = self.dst.0 as usize * self.dst.1 as usize * 4;
        (self.y == self.src.1 && self.out.len() == want).then_some((self.out, self.opaque))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn run(src: (u32, u32), dst: (u32, u32), px: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut d = Downsampler::new(src, dst);
        for y in 0..src.1 {
            let row: Vec<u8> = (0..src.0).flat_map(|x| px(x, y)).collect();
            d.push(&row, 4);
        }
        d.finish().unwrap().0
    }

    #[test]
    fn a_flat_colour_stays_flat_at_any_ratio() {
        for (src, dst) in [
            ((7, 5), (3, 2)),
            ((100, 33), (99, 1)),
            ((9, 9), (9, 9)),
            ((1, 1), (1, 1)),
        ] {
            let out = run(src, dst, |_, _| [10, 200, 30, 255]);
            assert_eq!(out.len(), (dst.0 * dst.1 * 4) as usize);
            assert!(
                out.chunks(4).all(|p| p == [10, 200, 30, 255]),
                "{src:?} {dst:?}"
            );
        }
    }

    /// Area shares keep edges in place: a black/white edge two thirds of
    /// the way along lands two thirds of the way along.
    #[test]
    fn edges_stay_where_they_were() {
        let out = run((9, 2), (4, 1), |x, _| {
            if x < 6 { [0, 0, 0, 255] } else { [255; 4] }
        });
        let reds: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        // 6/9 of 4 columns = 2.667: two black, one a third white, one white.
        assert_eq!(reds[0], 0);
        assert_eq!(reds[1], 0);
        assert!((i32::from(reds[2]) - 85).abs() <= 1, "{reds:?}");
        assert_eq!(reds[3], 255);
    }

    #[test]
    fn clear_pixels_dont_bleed_and_short_files_fail() {
        let out = run((2, 1), (1, 1), |x, _| {
            if x == 0 { [200, 0, 0, 255] } else { [0; 4] }
        });
        assert_eq!(out, [200, 0, 0, 128]);
        let mut d = Downsampler::new((4, 4), (2, 2));
        d.push(&[0; 16], 4);
        assert!(d.finish().is_none());
    }
}
