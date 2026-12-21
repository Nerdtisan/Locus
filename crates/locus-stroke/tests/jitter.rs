// SPDX-License-Identifier: AGPL-3.0-or-later
//! #622: scatter colour jitter, whole: seeded colours, ranges, lists, the
//! cap on distinct colours, and the base for stroke-coloured artwork.

#![allow(clippy::unwrap_used)]

use locus_geom::Vec2;
use locus_region::Seg;
use locus_stroke::{
    ArtColour, ArtSeg, ArtShape, Artwork, Brush, BrushKind, BrushUse, Chain, ColourJitter,
    JitterEach, Limits, LineStyle, ListColour, ListOrder, Span, art_parts, mesh_by_colour,
};

const RED: [u8; 3] = [200, 40, 40];
const BLUE: [u8; 3] = [40, 60, 210];

/// A 1 mm filled square in `colour` (`None`: the stroke's).
fn square(colour: Option<[u8; 3]>, y: f64) -> ArtShape {
    let p = [(0.0, y), (1.0, y), (1.0, y + 1.0), (0.0, y + 1.0)].map(|p| Vec2::new(p.0, p.1));
    ArtShape {
        loops: vec![
            (0..4)
                .map(|i| ArtSeg::Line {
                    a: p[i],
                    b: p[(i + 1) % 4],
                })
                .collect(),
        ],
        closed: true,
        width: None,
        colour,
    }
}

/// Copies 2 mm apart of `shapes`, painted as `colour` says, jittered.
fn style(shapes: Vec<ArtShape>, colour: ArtColour, jitter: ColourJitter, max: u32) -> LineStyle {
    let mut u = BrushUse::new(1);
    u.seed = 7;
    u.resolved = Some(std::sync::Arc::new(Brush {
        name: String::new(),
        uid: 0,
        kind: BrushKind::Scatter {
            side: Default::default(),
            art: Artwork {
                length: 1.0,
                shapes,
            },
            size: Span::fixed(1.0),
            spacing: Span::fixed(2.0),
            offset: Span::fixed(0.0),
            rotation: Span::fixed(0.0),
            along: true,
            colour,
            jitter,
            max_colours: max,
        },
    }));
    LineStyle {
        brush: Some(u),
        ..LineStyle::default()
    }
    .with_stroke_colour(RED)
}

fn random(hue: f64, saturation: f64, lightness: f64, each: JitterEach) -> ColourJitter {
    ColourJitter::Random {
        hue,
        saturation,
        lightness,
        any: false,
        each,
    }
}

fn line(len: f64) -> Chain {
    Chain {
        segs: vec![Seg::Line {
            a: Vec2::ZERO,
            b: Vec2::new(len, 0.0),
        }],
        closed: false,
    }
}

/// Each painted shape's colour, in paint order.
fn colours(s: &LineStyle) -> Vec<[u8; 3]> {
    art_parts(&line(100.0), s, 1e-3, &Limits::default())
        .unwrap()
        .unwrap()
        .iter()
        .map(|p| p.colour.unwrap())
        .collect()
}

fn hsl(c: [u8; 3]) -> [f64; 3] {
    let [r, g, b] = c.map(|v| f64::from(v) / 255.0);
    let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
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

#[test]
fn a_seed_gives_the_same_colours_and_reseed_others() {
    let s = style(
        vec![square(None, 0.0)],
        ArtColour::Keep,
        random(180.0, 0.3, 0.3, JitterEach::Shift),
        64,
    );
    let a = colours(&s);
    assert!(a.len() > 40);
    assert_eq!(a, colours(&s));
    let mut other = s.clone();
    other.brush.as_mut().unwrap().seed = 8;
    assert_ne!(a, colours(&other));
    let distinct: std::collections::BTreeSet<_> = a.iter().collect();
    assert!(distinct.len() > 10, "{}", distinct.len());
}

#[test]
fn colours_stay_within_their_ranges() {
    let s = style(
        vec![square(None, 0.0)],
        ArtColour::Keep,
        random(20.0, 0.0, 0.0, JitterEach::Shift),
        1024,
    );
    let [_, s0, l0] = hsl(RED);
    let mut turned = false;
    for c in colours(&s) {
        let [h, sat, l] = hsl(c);
        // Red's hue is 0: within 20° either side, give or take rounding.
        let off = if h > 180.0 { 360.0 - h } else { h };
        assert!(off <= 21.0, "{c:?} hue {h}");
        assert!((sat - s0).abs() < 0.02 && (l - l0).abs() < 0.01, "{c:?}");
        turned |= off > 3.0;
    }
    assert!(turned, "some copies turn");
}

/// Zero ranges paint the base: the artwork's own colour, or the object's
/// stroke colour where the artwork has none or the brush tints.
#[test]
fn stroke_coloured_artwork_jitters_from_the_stroke() {
    let none = random(0.0, 0.0, 0.0, JitterEach::Shift);
    let keep = style(
        vec![square(None, 0.0), square(Some(BLUE), 2.0)],
        ArtColour::Keep,
        none.clone(),
        64,
    );
    let c = colours(&keep);
    assert!(c.chunks(2).all(|p| p == [RED, BLUE]), "{c:?}");
    let tint = style(
        vec![square(None, 0.0), square(Some(BLUE), 2.0)],
        ArtColour::Tint,
        none,
        64,
    );
    assert!(colours(&tint).iter().all(|c| *c == RED));
}

#[test]
fn shift_keeps_a_copys_colours_apart_and_one_joins_them() {
    let two = || vec![square(None, 0.0), square(Some(BLUE), 2.0)];
    let shift = colours(&style(
        two(),
        ArtColour::Keep,
        random(90.0, 0.0, 0.0, JitterEach::Shift),
        1024,
    ));
    assert!(shift.chunks(2).all(|p| p[0] != p[1]));
    let one = colours(&style(
        two(),
        ArtColour::Keep,
        random(90.0, 0.0, 0.0, JitterEach::One),
        1024,
    ));
    assert!(one.chunks(2).all(|p| p[0] == p[1]));
    // One colour per copy starts from its first shape's: here the stroke's.
    assert_ne!(shift, one);
}

#[test]
fn a_list_paints_in_order_or_by_weight() {
    let list = |order, w| ColourJitter::List {
        colours: vec![
            ListColour {
                rgb: [1, 2, 3],
                weight: w,
            },
            ListColour {
                rgb: [9, 8, 7],
                weight: 1,
            },
        ],
        order,
    };
    let two = || vec![square(None, 0.0), square(Some(BLUE), 2.0)];
    let c = colours(&style(
        two(),
        ArtColour::Keep,
        list(ListOrder::InOrder, 5),
        64,
    ));
    // Every copy in one colour, the colours taking turns.
    for (i, p) in c.chunks(2).enumerate() {
        let want = if i % 2 == 0 { [1, 2, 3] } else { [9, 8, 7] };
        assert_eq!(p, [want, want], "copy {i}");
    }
    let s = style(
        vec![square(None, 0.0)],
        ArtColour::Keep,
        list(ListOrder::Random, 3),
        64,
    );
    let c = art_parts(&line(800.0), &s, 1e-3, &Limits::default())
        .unwrap()
        .unwrap();
    let first = c.iter().filter(|p| p.colour == Some([1, 2, 3])).count();
    #[allow(clippy::cast_precision_loss)]
    let share = first as f64 / c.len() as f64;
    assert!((0.65..0.85).contains(&share), "{share} of {}", c.len());
}

#[test]
fn max_colours_caps_the_distinct_colours() {
    let any = ColourJitter::Random {
        hue: 0.0,
        saturation: 0.4,
        lightness: 0.4,
        any: true,
        each: JitterEach::Shift,
    };
    for max in [1, 3, 64] {
        let s = style(vec![square(None, 0.0)], ArtColour::Keep, any.clone(), max);
        let listed = s.art_colours_along(&[line(100.0)], &Limits::default());
        assert!(listed.len() <= max as usize, "max {max}");
        if max <= 3 {
            assert_eq!(listed.len(), max as usize, "full at {max}");
        }
        let used: std::collections::BTreeSet<_> = colours(&s).into_iter().collect();
        assert_eq!(used.len(), listed.len());
    }
}

/// The canvas meshes each jittered colour once, in the order listed, and
/// every triangle lands in a colour of its own.
#[test]
fn the_canvas_groups_by_jittered_colour() {
    let s = style(
        vec![square(None, 0.0)],
        ArtColour::Keep,
        random(180.0, 0.0, 0.0, JitterEach::Shift),
        8,
    );
    let chains = [line(100.0)];
    let l = Limits::default();
    let groups = mesh_by_colour(&chains, 1.0, &s, 0.01, &l).unwrap();
    let listed = s.art_colours_along(&chains, &l);
    assert_eq!(groups.iter().map(|(c, _)| *c).collect::<Vec<_>>(), listed);
    assert!(listed.iter().all(Option::is_some) && listed.len() == 8);
    assert!(groups.iter().all(|(_, t)| !t.is_empty()));
}
