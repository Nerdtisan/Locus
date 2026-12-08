// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scatter colour jitter (#622): each copy of a scatter brush painted in a
//! colour of its own, drawn from the use's seed.
//!
//! The colours come from their own stream, `SplitMix64(seed ^ STREAM)`, so
//! turning jitter on never moves or resizes a copy. Every copy draws the
//! same count of numbers whatever the settings, so changing one setting
//! leaves the others' draws as they were. Distinct colours are capped per
//! path ([`MAX_COLOURS_LIMIT`]); past the cap a copy takes the nearest
//! colour already used, which keeps meshes, export groups and Expand
//! bounded.

use crate::StrokeError;
use crate::art::Place;
use crate::profile::SplitMix64;
use serde::{Deserialize, Serialize};

/// The colour stream's key, xor'd into the use's seed.
const STREAM: u64 = 0x00C0_10C0_1E77_E2ED;

/// Largest Hue ±, degrees.
pub const MAX_JITTER_HUE: f64 = 180.0;
/// Most colours in a list.
pub const MAX_LIST_COLOURS: usize = 64;
/// Largest weight of a list colour.
pub const MAX_LIST_WEIGHT: u32 = 100;
/// Default and bounds of a brush's Max colours.
pub const DEFAULT_MAX_COLOURS: u32 = 64;
pub const MAX_COLOURS_LIMIT: u32 = 1024;

/// Steps random changes are rounded to, so nearby copies share a colour.
const HUE_STEP: f64 = 2.0;
const SL_STEP: f64 = 0.02;

/// How the copies of a scatter brush vary in colour.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub enum ColourJitter {
    /// Every copy in the artwork's own colours.
    #[default]
    Off,
    /// Each copy's colours moved at random within ± ranges.
    Random {
        /// Hue ±, degrees, 0..=[`MAX_JITTER_HUE`].
        hue: f64,
        /// Saturation ±, 0..=1.
        saturation: f64,
        /// Lightness ±, 0..=1.
        lightness: f64,
        /// Any hue, whatever `hue` says.
        #[serde(default, skip_serializing_if = "core::ops::Not::not")]
        any: bool,
        #[serde(default)]
        each: JitterEach,
    },
    /// Each copy painted in one colour from a list.
    List {
        colours: Vec<ListColour>,
        #[serde(default)]
        order: ListOrder,
    },
}

/// For artwork of several colours: what a random change does to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum JitterEach {
    /// All of a copy's colours move together, by the same change.
    #[default]
    Shift,
    /// A copy is painted in one colour, its first shape's changed.
    One,
}

/// The order list colours are given to the copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ListOrder {
    /// One after another, round again at the end.
    #[default]
    InOrder,
    /// At random, a colour of weight 2 twice as often as one of weight 1.
    Random,
}

/// A colour of a [`ColourJitter::List`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListColour {
    pub rgb: [u8; 3],
    /// 1..=[`MAX_LIST_WEIGHT`].
    pub weight: u32,
}

impl ColourJitter {
    #[must_use]
    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }

    /// # Errors
    /// [`StrokeError::BadValue`] for a number out of range or not finite,
    /// [`StrokeError::Limit`] for an empty or too long list.
    pub fn validate(&self) -> Result<(), StrokeError> {
        let bad = |what, value| Err(StrokeError::BadValue { what, value });
        match self {
            Self::Off => {}
            Self::Random {
                hue,
                saturation,
                lightness,
                ..
            } => {
                if !(hue.is_finite() && (0.0..=MAX_JITTER_HUE).contains(hue)) {
                    return bad("hue jitter", *hue);
                }
                for (what, v) in [
                    ("saturation jitter", saturation),
                    ("lightness jitter", lightness),
                ] {
                    if !(v.is_finite() && (0.0..=1.0).contains(v)) {
                        return bad(what, *v);
                    }
                }
            }
            Self::List { colours, .. } => {
                let n = colours.len();
                if n == 0 || n > MAX_LIST_COLOURS {
                    return Err(StrokeError::Limit {
                        what: "list colours",
                        count: n,
                    });
                }
                for c in colours {
                    if !(1..=MAX_LIST_WEIGHT).contains(&c.weight) {
                        return bad("colour weight", f64::from(c.weight));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Checks a brush's Max colours.
///
/// # Errors
/// [`StrokeError::BadValue`] out of 1..=[`MAX_COLOURS_LIMIT`].
pub(crate) fn validate_max(max: u32) -> Result<(), StrokeError> {
    if (1..=MAX_COLOURS_LIMIT).contains(&max) {
        Ok(())
    } else {
        Err(StrokeError::BadValue {
            what: "max colours",
            value: f64::from(max),
        })
    }
}

/// The colours of the shapes of `places`, copy by copy in paint order:
/// for copy `i`, `out[i]` holds one colour per shape of its artwork. A
/// shape with no colour of its own, or every shape when `tinted`, starts
/// from `stroke`. At most `max` distinct colours.
pub(crate) fn colours(
    jitter: &ColourJitter,
    max: u32,
    seed: u64,
    tinted: bool,
    stroke: [u8; 3],
    places: &[Place<'_>],
) -> Vec<Vec<[u8; 3]>> {
    let mut rng = SplitMix64(seed ^ STREAM);
    let mut used: Vec<[u8; 3]> = Vec::new();
    let max = max.clamp(1, MAX_COLOURS_LIMIT) as usize;
    let total: u64 = match jitter {
        ColourJitter::List { colours, .. } => colours.iter().map(|c| u64::from(c.weight)).sum(),
        _ => 0,
    };
    let mut out = Vec::with_capacity(places.len());
    for (i, p) in places.iter().enumerate() {
        // Three draws for every copy, whatever is used.
        let r = [rng.unit(), rng.unit(), rng.unit()];
        let base = |c: Option<[u8; 3]>| if tinted { stroke } else { c.unwrap_or(stroke) };
        let shapes = p.art.shapes.iter().map(|s| base(s.colour));
        let raw: Vec<[u8; 3]> = match jitter {
            ColourJitter::Off => shapes.collect(),
            ColourJitter::Random {
                hue,
                saturation,
                lightness,
                any,
                each,
            } => {
                let hue = if *any { MAX_JITTER_HUE } else { *hue };
                let d = [
                    step((2.0 * r[0] - 1.0) * hue, HUE_STEP),
                    step((2.0 * r[1] - 1.0) * saturation, SL_STEP),
                    step((2.0 * r[2] - 1.0) * lightness, SL_STEP),
                ];
                match each {
                    JitterEach::Shift => shapes.map(|c| shifted(c, d)).collect(),
                    JitterEach::One => {
                        let first = p.art.shapes.first().map_or(stroke, |s| base(s.colour));
                        vec![shifted(first, d); p.art.shapes.len()]
                    }
                }
            }
            ColourJitter::List { colours, order } => {
                let pick = match order {
                    ListOrder::InOrder => colours.get(i % colours.len().max(1)),
                    ListOrder::Random => {
                        let mut at = (r[0] * total as f64) as u64;
                        colours.iter().find(|c| {
                            let w = u64::from(c.weight);
                            if at < w {
                                true
                            } else {
                                at -= w;
                                false
                            }
                        })
                    }
                };
                let c = pick.or(colours.last()).map_or(stroke, |c| c.rgb);
                vec![c; p.art.shapes.len()]
            }
        };
        out.push(raw.into_iter().map(|c| capped(c, &mut used, max)).collect());
    }
    out
}

fn step(v: f64, by: f64) -> f64 {
    (v / by).round() * by
}

/// `c`, or the nearest of `used` once it holds `max` colours.
fn capped(c: [u8; 3], used: &mut Vec<[u8; 3]>, max: usize) -> [u8; 3] {
    if used.contains(&c) {
        return c;
    }
    if used.len() < max {
        used.push(c);
        return c;
    }
    let d = |u: &[u8; 3]| -> i32 {
        (0..3)
            .map(|k| (i32::from(u[k]) - i32::from(c[k])).pow(2))
            .sum()
    };
    used.iter().copied().min_by_key(d).unwrap_or(c)
}

/// `c` with hue, saturation and lightness moved by `d`.
fn shifted(c: [u8; 3], d: [f64; 3]) -> [u8; 3] {
    if d == [0.0; 3] {
        return c;
    }
    let [h, s, l] = hsl(c);
    rgb([
        (h + d[0]).rem_euclid(360.0),
        (s + d[1]).clamp(0.0, 1.0),
        (l + d[2]).clamp(0.0, 1.0),
    ])
}

/// Hue (degrees), saturation and lightness of `c`.
fn hsl(c: [u8; 3]) -> [f64; 3] {
    let [r, g, b] = c.map(|v| f64::from(v) / 255.0);
    let hi = r.max(g).max(b);
    let lo = r.min(g).min(b);
    let l = (hi + lo) * 0.5;
    let d = hi - lo;
    if d <= 0.0 {
        return [0.0, 0.0, l];
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if hi == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if hi == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h * 60.0, s, l]
}

fn rgb([h, s, l]: [f64; 3]) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    [r, g, b].map(|v| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_round_trips_every_grey_and_primary() {
        for c in [
            [0, 0, 0],
            [255, 255, 255],
            [128, 128, 128],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [12, 200, 99],
            [250, 3, 180],
        ] {
            assert_eq!(rgb(hsl(c)), c, "{c:?}");
        }
    }

    #[test]
    fn a_full_cap_reuses_the_nearest() {
        let mut used = Vec::new();
        assert_eq!(capped([10, 0, 0], &mut used, 2), [10, 0, 0]);
        assert_eq!(capped([200, 0, 0], &mut used, 2), [200, 0, 0]);
        assert_eq!(capped([180, 0, 0], &mut used, 2), [200, 0, 0]);
        assert_eq!(capped([20, 0, 0], &mut used, 2), [10, 0, 0]);
        assert_eq!(used.len(), 2);
    }

    #[test]
    fn validation_bounds_every_number() {
        let random = |hue, saturation, lightness| ColourJitter::Random {
            hue,
            saturation,
            lightness,
            any: false,
            each: JitterEach::Shift,
        };
        assert!(random(30.0, 0.2, 0.2).validate().is_ok());
        for j in [
            random(-1.0, 0.0, 0.0),
            random(181.0, 0.0, 0.0),
            random(f64::NAN, 0.0, 0.0),
            random(0.0, 1.5, 0.0),
            random(0.0, 0.0, f64::INFINITY),
        ] {
            assert!(j.validate().is_err(), "{j:?}");
        }
        let list = |n: usize, weight| ColourJitter::List {
            colours: vec![
                ListColour {
                    rgb: [1, 2, 3],
                    weight
                };
                n
            ],
            order: ListOrder::Random,
        };
        assert!(list(1, 1).validate().is_ok());
        assert!(list(MAX_LIST_COLOURS, MAX_LIST_WEIGHT).validate().is_ok());
        assert!(list(0, 1).validate().is_err());
        assert!(list(MAX_LIST_COLOURS + 1, 1).validate().is_err());
        assert!(list(1, 0).validate().is_err());
        assert!(list(1, MAX_LIST_WEIGHT + 1).validate().is_err());
        assert!(validate_max(0).is_err());
        assert!(validate_max(MAX_COLOURS_LIMIT + 1).is_err());
        assert!(validate_max(1).is_ok() && validate_max(MAX_COLOURS_LIMIT).is_ok());
    }
}
