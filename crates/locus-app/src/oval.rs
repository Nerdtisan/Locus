// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Ellipse and Ovoid tools' placement and options (#648, SPEC §6.1),
//! independent of the GUI. The shapes themselves are built in
//! `locus_doc::ellipse`.

use crate::scene::Shape;
use locus_doc::{Document, Geom, Style, ellipse};
use locus_geom::{Arc, Cubic, Vec2};

/// Shorter than this is "the same place".
const MIN: f64 = 1e-6;

/// What is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ellipse,
    Ovoid,
}

/// How it is placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// The centre, one end, then the width.
    Centre,
    /// Two opposite corners of the box around it.
    Box,
    /// Both ends, then the width.
    Ends,
}

/// How the Ovoid tools' next egg looks, apart from where and how big.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    /// The small end's radius as a share of the big end's.
    pub small: f64,
    /// Put the small end on the other side of where it would go.
    pub flip: bool,
}

/// The smallest and largest [`Options::small`].
pub const SMALL: std::ops::RangeInclusive<f64> = 0.2..=0.95;

impl Options {
    /// The same with every value within what the tool accepts.
    #[must_use]
    pub fn clamped(self) -> Self {
        let small = if self.small.is_finite() {
            self.small.clamp(*SMALL.start(), *SMALL.end())
        } else {
            Self::default().small
        };
        Self { small, ..self }
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            small: 0.6,
            flip: false,
        }
    }
}

/// Where a shape goes: its centre, the half-axis towards its first end (an
/// ovoid's small end, before any flip) and half its width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub centre: Vec2,
    pub half: Vec2,
    pub other: f64,
}

/// The frame inside the box with opposite corners `a` and `b`, its length
/// along the longer side.
pub fn in_box(a: Vec2, b: Vec2) -> Frame {
    let (w, h) = ((b.x - a.x).abs(), (b.y - a.y).abs());
    let (half, other) = if w >= h {
        (Vec2::new(w / 2.0, 0.0), h / 2.0)
    } else {
        (Vec2::new(0.0, h / 2.0), w / 2.0)
    };
    Frame {
        centre: (a + b) * 0.5,
        half,
        other,
    }
}

/// The frame of an axis from `from` to `to` (the centre and one end, or both
/// ends) with `width` across it.
pub fn on_axis(way: Way, from: Vec2, to: Vec2, width: f64) -> Frame {
    let centre = if way == Way::Ends {
        (from + to) * 0.5
    } else {
        from
    };
    Frame {
        centre,
        half: to - centre,
        other: width / 2.0,
    }
}

/// The width the cursor asks for: twice its distance from the axis through
/// `from` and `to`.
pub fn width_at(from: Vec2, to: Vec2, cursor: Vec2) -> f64 {
    (to - from)
        .normalized(MIN)
        .map_or(0.0, |u| 2.0 * u.cross(cursor - from).abs())
}

/// The commands for a shape in `frame`, for a document whose next ID is
/// `next`; `None` when it can't be drawn.
pub fn make(
    kind: Kind,
    options: Options,
    frame: Frame,
    next: u64,
    layer: locus_doc::LayerId,
    construction: bool,
    style: &Style,
) -> Option<ellipse::Made> {
    let Frame {
        centre,
        half,
        other,
    } = frame;
    match kind {
        Kind::Ellipse => ellipse::ellipse(next, layer, construction, style, centre, half, other),
        Kind::Ovoid => {
            let half = if options.flip { -half } else { half };
            ellipse::ovoid(
                next,
                layer,
                construction,
                style,
                centre,
                half,
                other,
                options.small,
            )
        }
    }
}

/// The curves of the shape in `frame`, for the rubber band.
pub fn outline(kind: Kind, options: Options, frame: Frame) -> Vec<Shape> {
    let layer = Document::default_layer();
    let Some(made) = make(kind, options, frame, 1, layer, false, &Style::default()) else {
        return Vec::new();
    };
    // The entities come first and are numbered from 1.
    let geoms: Vec<&Geom> = made
        .commands
        .iter()
        .filter_map(|c| match c {
            locus_doc::Command::AddEntity { geom, .. } => Some(geom),
            _ => None,
        })
        .collect();
    let at = |id: locus_doc::EntityId| {
        let i = usize::try_from(id.get()).unwrap_or(0).saturating_sub(1);
        match geoms.get(i) {
            Some(Geom::Point { pos }) => *pos,
            _ => Vec2::ZERO,
        }
    };
    geoms
        .iter()
        .filter_map(|g| match **g {
            Geom::Bezier {
                start,
                start_ctrl,
                end_ctrl,
                end,
            } => Some(Shape::Cubic(Cubic::new(
                at(start),
                at(start_ctrl),
                at(end_ctrl),
                at(end),
            ))),
            Geom::Arc { center, start, end } => {
                Some(Shape::Arc(Arc::new(at(center), at(start), at(end))))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_puts_the_length_along_its_longer_side() {
        let f = in_box(Vec2::new(10.0, 10.0), Vec2::new(30.0, 110.0));
        assert_eq!(f.centre, Vec2::new(20.0, 60.0));
        assert_eq!(f.half, Vec2::new(0.0, 50.0));
        assert!((f.other - 10.0).abs() < 1e-12);
    }

    #[test]
    fn two_ends_are_centred_between_them() {
        let f = on_axis(Way::Ends, Vec2::new(0.0, 0.0), Vec2::new(60.0, 80.0), 40.0);
        assert_eq!(f.centre, Vec2::new(30.0, 40.0));
        assert_eq!(f.half, Vec2::new(30.0, 40.0));
    }

    #[test]
    fn the_rubber_band_has_the_four_curves() {
        let frame = in_box(Vec2::ZERO, Vec2::new(100.0, 60.0));
        for kind in [Kind::Ellipse, Kind::Ovoid] {
            assert_eq!(outline(kind, Options::default(), frame).len(), 4);
        }
    }
}
