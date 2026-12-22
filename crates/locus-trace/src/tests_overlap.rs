// SPDX-License-Identifier: AGPL-3.0-or-later
//! A trace never draws a line twice (#810): counted with the export check's
//! own overlap test, on the pieces at their size in the drawing.

use super::*;
use locus_export::Shape;
use locus_export::overlap::{Overlap, overlap};
use locus_geom::Line;

const N: usize = 160;

struct Rng(u64);
impl Rng {
    fn f(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn stroke(ink: &mut [bool], n: usize, r: &mut Rng, t: f64) {
    let mut p = || {
        Vec2::new(
            r.f() * (n as f64 - 10.0) + 5.0,
            r.f() * (n as f64 - 10.0) + 5.0,
        )
    };
    let (a, b) = (p(), p());
    let steps = (a.distance(b) * 3.0) as usize + 1;
    for k in 0..=steps {
        let c = a.lerp(b, k as f64 / steps as f64);
        for y in (c.y - t) as i64..=(c.y + t) as i64 {
            for x in (c.x - t) as i64..=(c.x + t) as i64 {
                if x >= 0
                    && y >= 0
                    && (x as usize) < n
                    && (y as usize) < n
                    && Vec2::new(x as f64 + 0.5, y as f64 + 0.5).distance(c) <= t / 2.0
                {
                    ink[y as usize * n + x as usize] = true;
                }
            }
        }
    }
}

/// Generated pictures: a thin line, thin and thick crossing strokes, noisy
/// line art and random pixels.
fn picture(kind: usize, seed: u64) -> Vec<u8> {
    let mut r = Rng(seed * 0x9E37_79B9 + kind as u64);
    let mut ink = vec![false; N * N];
    match kind {
        0 => stroke(&mut ink, N, &mut r, 1.2),
        1 => (0..8).for_each(|_| stroke(&mut ink, N, &mut r, 1.5)),
        2 => (0..8).for_each(|_| stroke(&mut ink, N, &mut r, 6.0)),
        3 => {
            (0..8).for_each(|_| stroke(&mut ink, N, &mut r, 3.0));
            for _ in 0..1500 {
                let i = (r.f() * (N * N) as f64) as usize % (N * N);
                ink[i] = !ink[i];
            }
        }
        _ => ink.iter_mut().for_each(|v| *v = r.f() < 0.5),
    }
    ink.iter()
        .flat_map(|&i| {
            let v = if i { 0 } else { 255 };
            [v, v, v, 255]
        })
        .collect()
}

const MODES: [(Mode, f64); 5] = [
    (Mode::Threshold { level: None }, 0.5),
    (Mode::Edges { level: None }, 0.5),
    (Mode::Colours { count: 2 }, 0.5),
    (Mode::Centreline { level: None }, 0.5),
    (Mode::Centreline { level: None }, 2.0),
];

fn run(rgba: &[u8], params: &Params) -> Traced {
    let mut budget = Budget::new(u64::MAX);
    trace(
        N as u32,
        N as u32,
        rgba,
        params,
        &Limits::default(),
        &mut budget,
    )
    .unwrap()
}

/// Overlapping pairs the export check would report, at `px` mm per pixel.
fn overlaps(traced: &Traced, px: Vec2) -> usize {
    let at = |p: Vec2| Vec2::new(p.x * px.x + 37.0, -p.y * px.y + 11.0);
    traced
        .groups
        .iter()
        .map(|g| {
            let lines: Vec<Shape> = g
                .paths
                .iter()
                .flat_map(|p| &p.segments)
                .filter_map(|s| match *s {
                    Seg::Line(a, b) => Some(Shape::Line(Line::new(at(a), at(b)))),
                    Seg::Cubic(..) => None,
                })
                .collect();
            lines
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    lines[i + 1..]
                        .iter()
                        .filter(|b| overlap(a, b) != Overlap::None)
                        .count()
                })
                .sum::<usize>()
        })
        .sum()
}

#[test]
fn no_mode_draws_a_line_twice() {
    let mut total = 0;
    for (mode, tolerance) in MODES {
        for kind in 0..5 {
            for seed in 1..=10 {
                let params = Params {
                    mode,
                    tolerance,
                    ..Params::default()
                };
                let t = run(&picture(kind, seed), &params);
                total += overlaps(&t, Vec2::new(0.25, 0.25));
            }
        }
    }
    assert_eq!(total, 0);
}

/// The drawing's scale doesn't bring them back: from a fine scan to a mural,
/// and with pixels taller than wide.
#[test]
fn clean_at_any_size_in_the_drawing() {
    for (w, h) in [(0.01, 0.01), (0.042, 0.042), (25.0, 25.0), (1.0, 0.01)] {
        let pixel_mm = Vec2::new(w, h);
        for (mode, tolerance) in MODES {
            for kind in 0..5 {
                let params = Params {
                    mode,
                    tolerance,
                    pixel_mm,
                    ..Params::default()
                };
                let t = run(&picture(kind, 1), &params);
                assert_eq!(
                    (overlaps(&t, pixel_mm), t.doubled),
                    (0, 0),
                    "{mode:?} {tolerance} picture {kind} at {w} x {h}"
                );
            }
        }
    }
}

/// A pixel smaller than the export tolerance can't be helped: the paths are
/// kept and counted, not dropped.
#[test]
fn what_cannot_be_cleared_is_kept_and_counted() {
    // One straight line a pixel wide: its two sides are a pixel apart.
    let rgba: Vec<u8> = (0..N * N)
        .flat_map(|i| {
            let ink = i / N == 40 && (20..120).contains(&(i % N));
            let v = if ink { 0 } else { 255 };
            [v, v, v, 255]
        })
        .collect();
    // All corners, so every attempt is straight lines, which the check sees.
    let lines_only = Params {
        curve: CurveParams {
            alpha_max: 0.0,
            ..CurveParams::default()
        },
        ..Params::default()
    };
    let normal = run(&rgba, &lines_only);
    let tiny = run(
        &rgba,
        &Params {
            pixel_mm: Vec2::new(0.0005, 0.0005),
            ..lines_only
        },
    );
    assert_eq!(normal.doubled, 0);
    assert!(tiny.doubled > 0);
    assert_eq!(tiny.groups[0].paths.len(), normal.groups[0].paths.len());
}

fn lattice(rgba: &[u8]) -> Vec<LatticePath> {
    let mut b = bitmap::Bitmap::new(N, N);
    for (i, p) in rgba.chunks(4).enumerate() {
        b.set(i % N, i / N, p[0] == 0);
    }
    decompose(&b, 4, &mut Budget::new(u64::MAX)).unwrap()
}

/// A shape that traced without the fault comes out exactly as it did.
#[test]
fn shapes_without_the_fault_are_unchanged() {
    let (mut kept, mut remade) = (0, 0);
    for kind in 0..5 {
        for seed in 1..=10 {
            let rgba = picture(kind, seed);
            let t = run(&rgba, &Params::default());
            let mut budget = Budget::new(u64::MAX);
            let first: Vec<Vec<Seg>> = lattice(&rgba)
                .iter()
                .map(|p| curve::outline(p, &CurveParams::default(), 1.0, 0, &mut budget).unwrap())
                .collect();
            assert_eq!(first.len(), t.groups[0].paths.len());
            for (old, new) in first.iter().zip(&t.groups[0].paths) {
                let one = Traced {
                    groups: vec![Group {
                        colour: [0, 0, 0],
                        paths: vec![TracedPath {
                            segments: old.clone(),
                            closed: true,
                        }],
                    }],
                    factor: 1,
                    doubled: 0,
                };
                if overlaps(&one, Vec2::new(1.0, 1.0)) == 0 {
                    assert_eq!(old, &new.segments);
                    kept += 1;
                } else {
                    assert_ne!(old, &new.segments);
                    remade += 1;
                }
            }
        }
    }
    assert!(kept > 100 && remade > 0, "{kept} kept, {remade} remade");
}

/// The last resort encloses the pixels, even of a line one pixel wide.
#[test]
fn a_one_pixel_line_s_pixel_outline_has_an_area() {
    let mut b = bitmap::Bitmap::new(20, 5);
    for x in 3..15 {
        b.set(x, 2, true);
    }
    let mut budget = Budget::new(u64::MAX);
    let paths = decompose(&b, 4, &mut budget).unwrap();
    let segs = curve::outline(
        &paths[0],
        &CurveParams::default(),
        1.0,
        doubles::PIXELS,
        &mut budget,
    )
    .unwrap();
    let twice_area: f64 = segs
        .iter()
        .map(|s| match *s {
            Seg::Line(a, c) => a.cross(c),
            Seg::Cubic(..) => 0.0,
        })
        .sum();
    assert!((twice_area.abs() - 24.0).abs() < 1e-9, "{segs:?}");
}

#[test]
fn the_same_picture_traces_the_same_and_the_limit_counts_the_result() {
    let rgba = picture(4, 2);
    let t = run(&rgba, &Params::default());
    assert_eq!(t, run(&rgba, &Params::default()));
    let limits = Limits {
        max_segments: t.segments() - 1,
        ..Limits::default()
    };
    let mut budget = Budget::new(u64::MAX);
    assert_eq!(
        trace(
            N as u32,
            N as u32,
            &rgba,
            &Params::default(),
            &limits,
            &mut budget
        ),
        Err(TraceError::TooMany {
            count: t.segments(),
            limit: limits.max_segments,
        })
    );
}
