// SPDX-License-Identifier: AGPL-3.0-or-later

//! A pen's pressure along one stroke (#688, ADR 0019): the force the hand
//! gave at fractions of the stroke's length, kept so a calligraphic nib can
//! be drawn from it. It is stored with the stroke, as the width profile is,
//! and shared by all the curves of a painted stroke. Nothing in this module
//! draws; see ADR 0019 for why it is per stroke and not per curve.

use crate::StrokeError;
use serde::{Deserialize, Serialize};

/// Fewest and most pressure points in a stroke.
pub const MIN_PRESSURE_POINTS: usize = 2;
pub const MAX_PRESSURE_POINTS: usize = 64;

/// The pen's force (0 none, 1 full) at `t` (0..=1 of the stroke's length).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PressurePoint {
    pub t: f64,
    pub value: f64,
}

impl PressurePoint {
    #[must_use]
    pub const fn new(t: f64, value: f64) -> Self {
        Self { t, value }
    }
}

/// A stroke's pressure along its path. Points are sorted by `t`, the first
/// at 0 and the last at 1; between points the pressure is linear.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pressure {
    pub points: Vec<PressurePoint>,
}

impl Pressure {
    /// The pressure at `t` (clamped to 0..=1).
    #[must_use]
    pub fn at(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        let i = self.points.partition_point(|p| p.t <= t);
        match (
            i.checked_sub(1).and_then(|j| self.points.get(j)),
            self.points.get(i),
        ) {
            (Some(a), Some(b)) if b.t > a.t => {
                a.value + (b.value - a.value) * (t - a.t) / (b.t - a.t)
            }
            (Some(a), _) => a.value,
            (None, Some(b)) => b.value,
            (None, None) => 0.0,
        }
    }

    /// Reversed along the stroke, for a stroke walked the other way.
    #[must_use]
    pub fn flipped(&self) -> Self {
        Self {
            points: self
                .points
                .iter()
                .rev()
                .map(|p| PressurePoint::new(1.0 - p.t, p.value))
                .collect(),
        }
    }

    /// # Errors
    /// [`StrokeError`] for too few or too many points, a `t` out of 0..=1 or
    /// out of order, ends not at 0 and 1, or a value outside 0..=1.
    pub fn validate(&self) -> Result<(), StrokeError> {
        let n = self.points.len();
        if !(MIN_PRESSURE_POINTS..=MAX_PRESSURE_POINTS).contains(&n) {
            return Err(StrokeError::Limit {
                what: "pressure points",
                count: n,
            });
        }
        let mut prev = -1.0;
        for p in &self.points {
            if !(p.t.is_finite() && (0.0..=1.0).contains(&p.t) && p.t >= prev) {
                return Err(StrokeError::BadValue {
                    what: "pressure point position",
                    value: p.t,
                });
            }
            prev = p.t;
            if !(p.value.is_finite() && (0.0..=1.0).contains(&p.value)) {
                return Err(StrokeError::BadValue {
                    what: "pressure",
                    value: p.value,
                });
            }
        }
        let ends = (
            self.points.first().map(|p| p.t),
            self.points.last().map(|p| p.t),
        );
        if ends != (Some(0.0), Some(1.0)) {
            return Err(StrokeError::BadValue {
                what: "pressure ends",
                value: ends.0.unwrap_or(f64::NAN),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[(f64, f64)]) -> Pressure {
        Pressure {
            points: v.iter().map(|&(t, x)| PressurePoint::new(t, x)).collect(),
        }
    }

    #[test]
    fn it_is_linear_between_points_and_flat_past_them() {
        let a = p(&[(0.0, 0.2), (0.5, 0.6), (1.0, 1.0)]);
        assert!(a.validate().is_ok());
        assert!((a.at(0.25) - 0.4).abs() < 1e-12);
        assert!((a.at(0.75) - 0.8).abs() < 1e-12);
        assert_eq!((a.at(-1.0), a.at(2.0)), (0.2, 1.0));
    }

    #[test]
    fn flipping_runs_it_backwards() {
        let a = p(&[(0.0, 0.1), (0.25, 0.9), (1.0, 0.5)]);
        let b = a.flipped();
        assert!(b.validate().is_ok());
        for t in [0.0, 0.1, 0.4, 0.75, 1.0] {
            assert!((a.at(t) - b.at(1.0 - t)).abs() < 1e-12, "{t}");
        }
        assert_eq!(b.flipped(), a);
    }

    #[test]
    fn bad_pressure_is_refused() {
        assert!(p(&[(0.0, 0.5)]).validate().is_err(), "one point");
        let many: Vec<(f64, f64)> = (0..=MAX_PRESSURE_POINTS)
            .map(|i| (i as f64 / MAX_PRESSURE_POINTS as f64, 0.5))
            .collect();
        assert!(p(&many).validate().is_err(), "too many");
        assert!(p(&[(0.0, 0.5), (0.5, 1.5), (1.0, 0.5)]).validate().is_err());
        assert!(p(&[(0.0, f64::NAN), (1.0, 0.5)]).validate().is_err());
        assert!(p(&[(0.1, 0.5), (1.0, 0.5)]).validate().is_err(), "ends");
        assert!(
            p(&[(0.0, 0.5), (0.7, 0.5), (0.4, 0.5), (1.0, 0.5)])
                .validate()
                .is_err()
        );
    }
}
