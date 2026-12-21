// SPDX-License-Identifier: AGPL-3.0-or-later

//! Freehand strokes for the Paint brush (#434, m6-design §5, ADR 0019): the
//! pointer's samples become a smooth chain of cubic Béziers plus a width
//! profile (#426), never raster.
//!
//! 1. Samples that aren't finite are dropped and repeats merged; past
//!    [`MAX_SAMPLES`] they are thinned evenly, never refused.
//! 2. The path is resampled evenly by length and smoothed with a moving
//!    average whose reach grows with **Smoothing** (the ends stay put).
//! 3. A Catmull-Rom curve through it is fitted with Hermite cubics
//!    ([`crate::vary::fit`]) within a tolerance that also grows with
//!    Smoothing, at most [`MAX_CUBICS`] cubics.
//! 4. The width follows a pen's pressure, or, with a mouse, its speed
//!    (subtly: never thinner than [`MIN_SPEED_FACTOR`]), as at most
//!    [`crate::profile::MAX_WIDTH_POINTS`] profile points.
//!
//! Lengths are in mm; `mm_per_px` scales the screen-sized parts (the
//! smoothing reach and the fit tolerance) so a stroke feels the same at
//! every zoom. Deterministic, bounded and panic-free on any input.

use crate::StrokeError;
use crate::pressure::{MAX_PRESSURE_POINTS, Pressure, PressurePoint};
use crate::profile::{MAX_WIDTH_POINTS, WidthPoint, WidthProfile};
use locus_geom::{Cubic, Vec2};

/// Most pointer samples kept for one stroke; more are thinned evenly.
pub const MAX_SAMPLES: usize = 20_000;
/// Most cubics one stroke fits into.
pub const MAX_CUBICS: usize = 2_000;
/// The thinnest a mouse stroke gets from its speed, as a factor of the
/// stroke width: speed is a hint, never a hair-thin line.
pub const MIN_SPEED_FACTOR: f64 = 0.6;
/// The widest a slow mouse stroke gets.
pub const MAX_SPEED_FACTOR: f64 = 1.2;
/// The width factors a pen's pressure maps to, from no pressure to full.
const PRESSURE_FACTORS: (f64, f64) = (0.2, 1.8);
/// Speed, screen px per second, at which a mouse stroke is halfway from
/// its widest to its thinnest.
const HALF_SPEED_PX: f64 = 900.0;
/// Most resampled points (bounds the smoothing and fitting work).
const MAX_RESAMPLED: usize = 4_000;
/// Width factors within this of 1 everywhere make a uniform stroke.
const UNIFORM: f64 = 0.02;
/// How far a reduced profile may stray from the measured widths.
const PROFILE_TOL: f64 = 0.03;
/// How far reduced pressure may stray from the measured force (0–1).
const PRESSURE_TOL: f64 = 0.02;

/// One pointer sample: where (mm), when (seconds) and a pen's pressure
/// (0–1, `None` for a mouse or a finger).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub pos: Vec2,
    pub time: f64,
    pub pressure: Option<f64>,
}

/// How a stroke is made.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    /// 0 (follow the hand) to 100 (smoothest).
    pub smoothing: f64,
    /// Millimetres per screen pixel while it was drawn.
    pub mm_per_px: f64,
    /// Without pressure, the stroke thins a little where it went fast.
    pub speed_width: bool,
}

/// A finished stroke: the path, end to end, and its width profile (`None`
/// for a uniform width).
#[derive(Debug, Clone, PartialEq)]
pub struct Freehand {
    pub cubics: Vec<Cubic>,
    pub profile: Option<WidthProfile>,
    /// The pen's pressure along the stroke (#688), kept raw, not as a width;
    /// `None` for a mouse or a finger, or a pen that gave no graded force.
    pub pressure: Option<Pressure>,
}

/// The stroke `samples` make, or `None` when they are too short to be one
/// (under two screen pixels long).
///
/// # Errors
/// [`StrokeError::BadValue`] for options that aren't finite or positive.
pub fn freehand(samples: &[Sample], o: Options) -> Result<Option<Freehand>, StrokeError> {
    if !(o.mm_per_px.is_finite() && o.mm_per_px > 0.0) {
        return Err(StrokeError::BadValue {
            what: "mm per pixel",
            value: o.mm_per_px,
        });
    }
    if !o.smoothing.is_finite() {
        return Err(StrokeError::BadValue {
            what: "smoothing",
            value: o.smoothing,
        });
    }
    let s = (o.smoothing / 100.0).clamp(0.0, 1.0);
    let pts = clean(samples);
    let total: f64 = pts.windows(2).map(|w| w[0].pos.distance(w[1].pos)).sum();
    if pts.len() < 2 || !(total.is_finite() && total >= 2.0 * o.mm_per_px) {
        return Ok(None);
    }
    // Even steps of at least a quarter pixel, at most MAX_RESAMPLED.
    let step = (total / MAX_RESAMPLED as f64).max(0.25 * o.mm_per_px);
    let (mut path, factors, forces) = resample(&pts, step, o);
    let reach = (s * 12.0 * o.mm_per_px / step).round() as usize;
    smooth(&mut path, reach);
    let tol = (0.3 + 2.7 * s) * o.mm_per_px;
    let cubics = fit(&path, tol)?;
    let profile = profile(&path, &factors);
    let pressure = forces.and_then(|f| pressure(&path, &f));
    Ok(Some(Freehand {
        cubics,
        profile,
        pressure,
    }))
}

/// Finite samples, repeats merged, at most [`MAX_SAMPLES`].
fn clean(samples: &[Sample]) -> Vec<Sample> {
    let mut out: Vec<Sample> = Vec::new();
    let stride = samples.len().div_ceil(MAX_SAMPLES).max(1);
    let last = samples.len().saturating_sub(1);
    for (i, s) in samples.iter().enumerate() {
        if i % stride != 0 && i != last {
            continue;
        }
        if !(s.pos.is_finite() && s.time.is_finite()) {
            continue;
        }
        let pressure = s
            .pressure
            .filter(|p| p.is_finite())
            .map(|p| p.clamp(0.0, 1.0));
        if out.last().is_some_and(|p| p.pos.distance(s.pos) < 1e-9) {
            continue;
        }
        out.push(Sample { pressure, ..*s });
    }
    out
}

/// The width factor of sample `i` of `pts` (1 = the stroke's own width):
/// from the pen's pressure when `pen`, else from the speed when
/// `o.speed_width`. The fit and the live preview (#791) share it, so what
/// is drawn while the hand moves is what the stroke gets.
#[must_use]
pub fn width_factor(pts: &[Sample], i: usize, pen: bool, o: Options) -> f64 {
    if pen {
        let p = pts[i].pressure.unwrap_or(0.5);
        return PRESSURE_FACTORS.0 + (PRESSURE_FACTORS.1 - PRESSURE_FACTORS.0) * p;
    }
    if !o.speed_width {
        return 1.0;
    }
    // Speed per sample, px/s, from its neighbours.
    let a = pts[i.saturating_sub(1)];
    let b = pts[(i + 1).min(pts.len() - 1)];
    let dt = b.time - a.time;
    let v = if dt > 1e-6 {
        a.pos.distance(b.pos) / dt / o.mm_per_px
    } else {
        0.0
    };
    let k = v / (v + HALF_SPEED_PX);
    MAX_SPEED_FACTOR - (MAX_SPEED_FACTOR - MIN_SPEED_FACTOR) * k
}

/// The path at even `step`s along its length, and the width factor at
/// each point (1 without pressure or speed).
/// The pen's pressure at each point too, when a pen gave graded force.
fn resample(pts: &[Sample], step: f64, o: Options) -> (Vec<Vec2>, Vec<f64>, Option<Vec<f64>>) {
    let pen = pts
        .iter()
        .any(|p| p.pressure.is_some_and(|f| f > 0.0 && f < 1.0));
    let factor = |i: usize| width_factor(pts, i, pen, o);
    let force = |i: usize| pts[i].pressure.unwrap_or(0.5);
    let mut path = vec![pts[0].pos];
    let mut widths = vec![factor(0)];
    let mut forces = vec![force(0)];
    // How far along the next segment the next point falls.
    let mut need = step;
    for i in 1..pts.len() {
        let (a, b) = (pts[i - 1].pos, pts[i].pos);
        let (fa, fb) = (factor(i - 1), factor(i));
        let len = a.distance(b);
        let mut d = need;
        while d <= len && path.len() < MAX_RESAMPLED {
            let t = d / len;
            path.push(a.lerp(b, t));
            widths.push(fa + (fb - fa) * t);
            forces.push(force(i - 1) + (force(i) - force(i - 1)) * t);
            d += step;
        }
        need = (d - len).max(0.0);
    }
    let end = pts[pts.len() - 1].pos;
    if path.last().is_some_and(|p| p.distance(end) > 1e-9) {
        path.push(end);
        widths.push(factor(pts.len() - 1));
        forces.push(force(pts.len() - 1));
    }
    // Widths follow the hand loosely: smoothed over about 8 screen pixels.
    let reach = ((8.0 * o.mm_per_px) / step).round() as usize;
    let mut w: Vec<Vec2> = widths.iter().map(|f| Vec2::new(*f, 0.0)).collect();
    smooth(&mut w, reach.max(1));
    (path, w.iter().map(|v| v.x).collect(), pen.then_some(forces))
}

/// A moving average `reach` points each way, twice (a tent), shrinking at
/// the ends so they stay put.
fn smooth(pts: &mut [Vec2], reach: usize) {
    let n = pts.len();
    if reach == 0 || n < 3 {
        return;
    }
    for _ in 0..2 {
        let mut sum = vec![Vec2::ZERO; n + 1];
        for i in 0..n {
            sum[i + 1] = sum[i] + pts[i];
        }
        let out: Vec<Vec2> = (0..n)
            .map(|i| {
                let r = reach.min(i).min(n - 1 - i);
                (sum[i + r + 1] - sum[i - r]) / (2 * r + 1) as f64
            })
            .collect();
        pts.copy_from_slice(&out);
    }
}

/// Cubics within `tol` of the Catmull-Rom curve through `path`; the
/// tolerance is doubled while the fit would pass [`MAX_CUBICS`].
fn fit(path: &[Vec2], tol: f64) -> Result<Vec<Cubic>, StrokeError> {
    let n = path.len();
    let at = |i: isize| path[i.clamp(0, n as isize - 1) as usize];
    let f = |t: f64| {
        let x = t.clamp(0.0, (n - 1) as f64);
        let i = (x.floor() as isize).min(n as isize - 2);
        let u = x - i as f64;
        let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        // Uniform Catmull-Rom: C1, through every point.
        let u2 = u * u;
        let u3 = u2 * u;
        (p1 * 2.0
            + (p2 - p0) * u
            + (p0 * 2.0 - p1 * 5.0 + p2 * 4.0 - p3) * u2
            + (p1 * 3.0 - p0 - p2 * 3.0 + p3) * u3)
            * 0.5
    };
    let mut tol = tol;
    for _ in 0..8 {
        let mut out = Vec::new();
        match crate::vary::fit(&f, 0.0, (n - 1) as f64, tol, MAX_CUBICS, &mut out) {
            Ok(()) if out.len() <= MAX_CUBICS => return Ok(out),
            Ok(()) | Err(StrokeError::Limit { .. }) => tol *= 2.0,
            Err(e) => return Err(e),
        }
    }
    Err(StrokeError::Limit {
        what: "freehand cubics",
        count: MAX_CUBICS + 1,
    })
}

/// The width profile of `factors` along `path`, at most
/// [`MAX_WIDTH_POINTS`] points; `None` when it is uniform.
fn profile(path: &[Vec2], factors: &[f64]) -> Option<WidthProfile> {
    if factors.iter().all(|f| (f - 1.0).abs() <= UNIFORM) || path.len() < 2 {
        return None;
    }
    let mut ts = Vec::with_capacity(path.len());
    let mut acc = 0.0;
    ts.push(0.0);
    for w in path.windows(2) {
        acc += w[0].distance(w[1]);
        ts.push(acc);
    }
    if acc <= 0.0 || !acc.is_finite() {
        return None;
    }
    let pts: Vec<(f64, f64)> = ts
        .iter()
        .zip(factors)
        .map(|(t, f)| (t / acc, f.clamp(0.0, crate::profile::MAX_SIDE_FACTOR)))
        .collect();
    let mut tol = PROFILE_TOL;
    let mut keep = reduce(&pts, tol);
    while keep.len() > MAX_WIDTH_POINTS {
        tol *= 1.5;
        keep = reduce(&pts, tol);
    }
    let mut points: Vec<WidthPoint> = keep
        .iter()
        .map(|&i| WidthPoint::new(pts[i].0, pts[i].1, pts[i].1))
        .collect();
    // Exact ends, as the profile requires.
    if let Some(p) = points.first_mut() {
        p.t = 0.0;
    }
    if let Some(p) = points.last_mut() {
        p.t = 1.0;
    }
    let p = WidthProfile {
        points,
        seed: None,
        alone: false,
    };
    p.validate().is_ok().then_some(p)
}

/// The pen's `forces` along `path` as at most [`MAX_PRESSURE_POINTS`]
/// points by length (#688); `None` if the path has no length.
fn pressure(path: &[Vec2], forces: &[f64]) -> Option<Pressure> {
    let mut ts = vec![0.0];
    let mut acc = 0.0;
    for w in path.windows(2) {
        acc += w[0].distance(w[1]);
        ts.push(acc);
    }
    if !(acc.is_finite() && acc > 0.0) || forces.len() != ts.len() {
        return None;
    }
    let pts: Vec<(f64, f64)> = ts
        .iter()
        .zip(forces)
        .map(|(t, f)| (t / acc, f.clamp(0.0, 1.0)))
        .collect();
    let mut tol = PRESSURE_TOL;
    let mut keep = reduce(&pts, tol);
    while keep.len() > MAX_PRESSURE_POINTS {
        tol *= 1.5;
        keep = reduce(&pts, tol);
    }
    let mut points: Vec<PressurePoint> = keep
        .iter()
        .map(|&i| PressurePoint::new(pts[i].0, pts[i].1))
        .collect();
    if let Some(p) = points.first_mut() {
        p.t = 0.0;
    }
    if let Some(p) = points.last_mut() {
        p.t = 1.0;
    }
    let p = Pressure { points };
    p.validate().is_ok().then_some(p)
}

/// The indices Douglas-Peucker keeps of `pts` (t, factor) within `tol` of
/// the factor, iteratively, ends always kept.
fn reduce(pts: &[(f64, f64)], tol: f64) -> Vec<usize> {
    let n = pts.len();
    if n <= 2 {
        return (0..n).collect();
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let (ta, fa) = pts[a];
        let (tb, fb) = pts[b];
        let mut worst = (0.0, a);
        for (i, &(t, f)) in pts.iter().enumerate().take(b).skip(a + 1) {
            let line = if tb > ta {
                fa + (fb - fa) * (t - ta) / (tb - ta)
            } else {
                fa
            };
            let d = (f - line).abs();
            if d > worst.0 {
                worst = (d, i);
            }
        }
        if worst.0 > tol {
            keep[worst.1] = true;
            stack.push((a, worst.1));
            stack.push((worst.1, b));
        }
    }
    (0..n).filter(|i| keep[*i]).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // fixtures built in the test
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn opts(smoothing: f64) -> Options {
        Options {
            smoothing,
            mm_per_px: 0.1,
            speed_width: true,
        }
    }

    /// A wavy line, 100 mm long, drawn at `speed` mm/s.
    fn wave(n: usize, speed: f64) -> Vec<Sample> {
        (0..n)
            .map(|i| {
                let x = 100.0 * i as f64 / (n - 1) as f64;
                Sample {
                    pos: Vec2::new(x, 10.0 * (x / 15.0).sin()),
                    time: x / speed,
                    pressure: None,
                }
            })
            .collect()
    }

    fn dist_to(cubics: &[Cubic], p: Vec2) -> f64 {
        cubics
            .iter()
            .flat_map(|c| {
                let f = c.flatten(0.001);
                f.windows(2)
                    .map(|w| locus_geom::Line::new(w[0], w[1]).distance_to(p))
                    .collect::<Vec<_>>()
            })
            .fold(f64::INFINITY, f64::min)
    }

    /// The fitted path follows a smooth hand within the tolerance, is one
    /// joined chain, and starts and ends where the hand did.
    #[test]
    fn a_smooth_stroke_fits_closely() {
        let samples = wave(400, 200.0);
        let f = freehand(&samples, opts(0.0)).unwrap().unwrap();
        assert!(!f.cubics.is_empty() && f.cubics.len() <= MAX_CUBICS);
        for w in f.cubics.windows(2) {
            assert!(w[0].p1.distance(w[1].p0) < 1e-9, "joined");
        }
        assert!(f.cubics[0].p0.distance(samples[0].pos) < 1e-9);
        assert!(f.cubics.last().unwrap().p1.distance(samples[399].pos) < 1e-9);
        for s in &samples {
            assert!(dist_to(&f.cubics, s.pos) < 0.2, "{:?}", s.pos);
        }
    }

    /// More smoothing: fewer cubics, and a jittery hand is evened out.
    #[test]
    fn smoothing_evens_out_a_shaky_hand() {
        let shaky: Vec<Sample> = wave(600, 200.0)
            .into_iter()
            .enumerate()
            .map(|(i, s)| Sample {
                pos: s.pos + Vec2::new(0.0, if i % 2 == 0 { 0.4 } else { -0.4 }),
                ..s
            })
            .collect();
        let rough = freehand(&shaky, opts(0.0)).unwrap().unwrap();
        let smooth = freehand(&shaky, opts(100.0)).unwrap().unwrap();
        assert!(smooth.cubics.len() < rough.cubics.len());
        // The smooth one stays near the true wave.
        for x in [20.0, 50.0, 80.0] {
            let p = Vec2::new(x, 10.0 * (x / 15.0).sin());
            assert!(dist_to(&smooth.cubics, p) < 1.0, "{x}");
        }
    }

    /// A mouse: faster is thinner, but never past the clamp; off, uniform.
    #[test]
    fn speed_thins_a_mouse_stroke_subtly() {
        let mut samples = wave(200, 20.0);
        // The second half much faster.
        let t_mid = samples[100].time;
        for s in samples.iter_mut().skip(100) {
            s.time = t_mid + (s.time - t_mid) / 50.0;
        }
        let f = freehand(&samples, opts(50.0)).unwrap().unwrap();
        let p = f.profile.unwrap();
        p.validate().unwrap();
        let first = p.points.first().unwrap().left;
        let last = p.points.last().unwrap().left;
        assert!(last < first, "{first} {last}");
        for q in &p.points {
            assert!(q.left >= MIN_SPEED_FACTOR - 1e-9 && q.left <= MAX_SPEED_FACTOR + 1e-9);
        }
        let off = Options {
            speed_width: false,
            ..opts(50.0)
        };
        assert_eq!(freehand(&samples, off).unwrap().unwrap().profile, None);
    }

    /// A pen: the width follows the pressure.
    #[test]
    fn pressure_sets_the_width() {
        let samples: Vec<Sample> = wave(300, 50.0)
            .into_iter()
            .enumerate()
            .map(|(i, s)| Sample {
                pressure: Some(0.1 + 0.8 * i as f64 / 299.0),
                ..s
            })
            .collect();
        let p = freehand(&samples, opts(30.0))
            .unwrap()
            .unwrap()
            .profile
            .unwrap();
        assert!(p.points.len() <= MAX_WIDTH_POINTS);
        assert!(p.points.first().unwrap().left < 0.6);
        assert!(p.points.last().unwrap().left > 1.3);
    }

    /// A pen's force is kept as it was, along the stroke's length (#688).
    #[test]
    fn a_pen_keeps_its_pressure() {
        let samples: Vec<Sample> = wave(300, 50.0)
            .into_iter()
            .enumerate()
            .map(|(i, s)| Sample {
                pressure: Some(0.1 + 0.8 * i as f64 / 299.0),
                ..s
            })
            .collect();
        let f = freehand(&samples, opts(30.0)).unwrap().unwrap();
        let p = f.pressure.unwrap();
        assert!(p.validate().is_ok() && p.points.len() <= crate::MAX_PRESSURE_POINTS);
        // A ramp from 0.1 to 0.9, within the reduction's tolerance.
        assert!((p.at(0.0) - 0.1).abs() < 0.05, "{}", p.at(0.0));
        assert!((p.at(1.0) - 0.9).abs() < 0.05, "{}", p.at(1.0));
        assert!((p.at(0.5) - 0.5).abs() < 0.08, "{}", p.at(0.5));
    }

    /// A mouse, or a pen that only ever gave none or full force, stores none.
    #[test]
    fn no_graded_force_stores_no_pressure() {
        let mouse = wave(300, 50.0);
        assert_eq!(
            freehand(&mouse, opts(30.0)).unwrap().unwrap().pressure,
            None
        );
        let on_off: Vec<Sample> = mouse
            .into_iter()
            .map(|s| Sample {
                pressure: Some(1.0),
                ..s
            })
            .collect();
        assert_eq!(
            freehand(&on_off, opts(30.0)).unwrap().unwrap().pressure,
            None
        );
    }

    /// Too short, or nothing usable, is no stroke; bad options are errors.
    #[test]
    fn short_or_empty_is_no_stroke() {
        assert_eq!(freehand(&[], opts(50.0)).unwrap(), None);
        let dot = [Sample {
            pos: Vec2::new(1.0, 1.0),
            time: 0.0,
            pressure: None,
        }; 5];
        assert_eq!(freehand(&dot, opts(50.0)).unwrap(), None);
        let bad = Options {
            mm_per_px: f64::NAN,
            ..opts(50.0)
        };
        assert!(freehand(&wave(10, 10.0), bad).is_err());
    }

    /// Past the sample cap the stroke is thinned, not refused, and stays
    /// within the cubic budget; the same input gives the same stroke.
    #[test]
    fn huge_strokes_are_bounded_and_deterministic() {
        let samples = wave(100_000, 200.0);
        let a = freehand(&samples, opts(10.0)).unwrap().unwrap();
        assert!(a.cubics.len() <= MAX_CUBICS);
        assert_eq!(a, freehand(&samples, opts(10.0)).unwrap().unwrap());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        /// Never panics, and anything it gives is finite and valid.
        #[test]
        fn never_panics(
            pts in proptest::collection::vec(
                (-1e6f64..1e6, -1e6f64..1e6, 0.0f64..100.0, proptest::option::of(-1.0f64..2.0)),
                0..300,
            ),
            smoothing in -50.0f64..150.0,
            mm_per_px in 1e-4f64..100.0,
            speed in any::<bool>(),
            nan in any::<bool>(),
        ) {
            let mut samples: Vec<Sample> = pts
                .iter()
                .map(|&(x, y, t, p)| Sample { pos: Vec2::new(x, y), time: t, pressure: p })
                .collect();
            if nan && !samples.is_empty() {
                samples[0].pos = Vec2::new(f64::NAN, 0.0);
            }
            let o = Options { smoothing, mm_per_px, speed_width: speed };
            if let Ok(Some(f)) = freehand(&samples, o) {
                prop_assert!(f.cubics.len() <= MAX_CUBICS);
                for c in &f.cubics {
                    prop_assert!(c.p0.is_finite() && c.c0.is_finite() && c.c1.is_finite() && c.p1.is_finite());
                }
                if let Some(p) = f.profile {
                    prop_assert!(p.validate().is_ok());
                }
            }
        }
    }
}
