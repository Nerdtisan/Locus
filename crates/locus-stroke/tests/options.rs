// SPDX-License-Identifier: AGPL-3.0-or-later

//! The brush settings added by #625 step 3: an art brush's taper, a pattern
//! brush's distance and mirroring, a scatter brush's side.
#![allow(clippy::unwrap_used)]

use locus_geom::Vec2;
use locus_region::Seg;
use locus_stroke::{
    ArtColour, ArtFit, ArtSeg, ArtShape, Artwork, Brush, BrushKind, BrushUse, Chain, ColourJitter,
    DEFAULT_MAX_COLOURS, Limits, LineStyle, PatternFit, ScatterSide, Span, Taper, art_parts,
};

/// A 10 mm long box from height `lo` to `hi`.
fn block(lo: f64, hi: f64) -> Artwork {
    let p = [(0.0, lo), (10.0, lo), (10.0, hi), (0.0, hi)].map(|p| Vec2::new(p.0, p.1));
    Artwork {
        length: 10.0,
        shapes: vec![ArtShape {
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
            colour: None,
        }],
    }
}

/// Points all round what `kind` draws on a line from 0 to `len` along x.
fn drawn(kind: BrushKind, len: f64) -> Vec<Vec2> {
    drawn_at(kind, len, 1.0)
}

fn drawn_at(kind: BrushKind, len: f64, scale: f64) -> Vec<Vec2> {
    let brush = Brush {
        name: String::new(),
        uid: 0,
        kind,
    };
    brush.validate().unwrap();
    let mut u = BrushUse::new(1);
    u.scale = scale;
    u.resolved = Some(std::sync::Arc::new(brush));
    let style = LineStyle {
        brush: Some(u),
        ..LineStyle::default()
    };
    let chain = Chain {
        segs: vec![Seg::Line {
            a: Vec2::ZERO,
            b: Vec2::new(len, 0.0),
        }],
        closed: false,
    };
    let parts = art_parts(&chain, &style, 0.01, &Limits::default())
        .unwrap()
        .unwrap();
    let mut out = Vec::new();
    for part in parts {
        for edge in part.area.loops.iter().flat_map(|l| &l.edges) {
            out.extend((0..=40).map(|i| edge.seg.at(f64::from(i) / 40.0)));
        }
    }
    assert!(!out.is_empty());
    out
}

fn top(points: &[Vec2], from: f64, to: f64) -> f64 {
    points
        .iter()
        .filter(|p| p.x >= from && p.x <= to)
        .map(|p| p.y)
        .fold(f64::NEG_INFINITY, f64::max)
}

fn bottom(points: &[Vec2], from: f64, to: f64) -> f64 {
    points
        .iter()
        .filter(|p| p.x >= from && p.x <= to)
        .map(|p| p.y)
        .fold(f64::INFINITY, f64::min)
}

fn art(taper: Taper) -> Vec<Vec2> {
    drawn(
        BrushKind::Art {
            art: block(-2.0, 2.0),
            fit: ArtFit::Stretch,
            start_len: 0.0,
            end_len: 0.0,
            colour: ArtColour::Keep,
            taper,
        },
        100.0,
    )
}

#[test]
fn no_taper_is_full_height_to_the_ends() {
    let p = art(Taper::default());
    assert!((top(&p, 0.0, 0.5) - 2.0).abs() < 0.05);
    assert!((top(&p, 99.5, 100.0) - 2.0).abs() < 0.05);
}

#[test]
fn a_taper_narrows_only_its_own_end() {
    let p = art(Taper {
        start: 0.5,
        end: 0.0,
    });
    assert!(top(&p, 0.0, 1.0) < 0.2);
    assert!(top(&p, 60.0, 100.0) > 1.95);
    let p = art(Taper {
        start: 0.0,
        end: 0.25,
    });
    assert!(top(&p, 99.0, 100.0) < 0.3);
    assert!(top(&p, 0.0, 60.0) > 1.95);
}

#[test]
fn two_long_tapers_share_the_line() {
    let p = art(Taper {
        start: 1.0,
        end: 1.0,
    });
    assert!(top(&p, 0.0, 1.0) < 0.3 && top(&p, 99.0, 100.0) < 0.3);
    assert!(top(&p, 40.0, 60.0) > 1.5);
}

fn pattern(offset: f64, mirror: bool) -> Vec<Vec2> {
    drawn(tiles(offset, mirror), 60.0)
}

fn tiles(offset: f64, mirror: bool) -> BrushKind {
    BrushKind::Pattern {
        side: block(1.0, 3.0),
        outer: None,
        inner: None,
        start: None,
        end: None,
        fit: PatternFit::AddSpace,
        spacing: 10.0,
        colour: ArtColour::Keep,
        offset,
        mirror,
    }
}

#[test]
fn the_distance_is_the_same_at_any_size() {
    let p = drawn_at(tiles(5.0, false), 120.0, 3.0);
    assert!((bottom(&p, 0.0, 120.0) - 8.0).abs() < 0.05);
}

#[test]
fn tiles_move_their_distance_from_the_line() {
    let p = pattern(0.0, false);
    assert!((bottom(&p, 0.0, 60.0) - 1.0).abs() < 0.05);
    assert!((top(&p, 0.0, 60.0) - 3.0).abs() < 0.05);
    let p = pattern(5.0, false);
    assert!((bottom(&p, 0.0, 60.0) - 6.0).abs() < 0.05);
    let p = pattern(-5.0, false);
    assert!((top(&p, 0.0, 60.0) + 2.0).abs() < 0.05);
}

#[test]
fn every_second_tile_is_mirrored() {
    // Three tiles, each in its own 20 mm.
    let p = pattern(0.0, true);
    assert!(bottom(&p, 0.0, 19.0) > 0.9);
    assert!(top(&p, 21.0, 39.0) < -0.9);
    assert!(bottom(&p, 41.0, 60.0) > 0.9);
}

fn scatter(side: ScatterSide, offset: f64) -> Vec<Vec2> {
    drawn(
        BrushKind::Scatter {
            art: block(-2.0, 2.0),
            size: Span::fixed(1.0),
            spacing: Span::fixed(30.0),
            offset: Span::fixed(offset),
            rotation: Span::fixed(0.0),
            along: true,
            side,
            colour: ArtColour::Keep,
            jitter: ColourJitter::Off,
            max_colours: DEFAULT_MAX_COLOURS,
        },
        90.0,
    )
}

#[test]
fn scattered_copies_sit_on_the_chosen_side() {
    let p = scatter(ScatterSide::On, 0.0);
    assert!(bottom(&p, -9.0, 99.0) < -1.9 && top(&p, -9.0, 99.0) > 1.9);
    let p = scatter(ScatterSide::Left, 0.0);
    assert!(bottom(&p, -9.0, 99.0) > -0.05);
    let p = scatter(ScatterSide::Right, 3.0);
    assert!((top(&p, -9.0, 99.0) + 3.0).abs() < 0.05);
    // Copies at 0, 30, 60, 90: left, right, left, right.
    let p = scatter(ScatterSide::Both, 0.0);
    assert!(bottom(&p, -6.0, 6.0) > -0.05);
    assert!(top(&p, 24.0, 36.0) < 0.05);
    assert!(bottom(&p, 54.0, 66.0) > -0.05);
    assert!(top(&p, 84.0, 96.0) < 0.05);
}
