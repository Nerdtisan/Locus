// SPDX-License-Identifier: AGPL-3.0-or-later
//! #433: pattern brushes, whole.

#![allow(clippy::unwrap_used)]

use locus_geom::Vec2;
use locus_region::Seg;
use locus_stroke::{
    ArtColour, ArtSeg, ArtShape, Artwork, Brush, BrushKind, BrushUse, Chain, Limits, LineStyle,
    PatternFit, expand, mesh,
};

/// A filled box `length` by `height`, `colour`, over the path's line.
fn block(length: f64, height: f64, colour: [u8; 3]) -> Artwork {
    let h = height * 0.5;
    let p = [(0.0, -h), (length, -h), (length, h), (0.0, h)].map(|p| Vec2::new(p.0, p.1));
    Artwork {
        length,
        shapes: vec![ArtShape {
            loops: vec![
                (0..4)
                    .map(|i| ArtSeg::Line {
                        a: p[i],
                        b: p[(i + 1) % 4],
                    })
                    .collect(),
            ],
            closed: false,
            width: None,
            colour: Some(colour),
        }],
    }
}

fn style(corner: Option<Artwork>, spacing: f64) -> LineStyle {
    let mut u = BrushUse::new(1);
    u.resolved = Some(std::sync::Arc::new(Brush {
        name: String::new(),
        uid: 0,
        kind: BrushKind::Pattern {
            side: block(2.0, 2.0, [200, 0, 0]),
            inner: corner.clone(),
            outer: corner,
            start: None,
            end: None,
            fit: PatternFit::Stretch,
            spacing,
            colour: ArtColour::Keep,
        },
    }));
    LineStyle {
        brush: Some(u),
        ..LineStyle::default()
    }
}

fn square(side: f64) -> Chain {
    let p = [(0.0, 0.0), (side, 0.0), (side, side), (0.0, side)].map(|p| Vec2::new(p.0, p.1));
    Chain {
        segs: (0..4)
            .map(|i| Seg::Line {
                a: p[i],
                b: p[(i + 1) % 4],
            })
            .collect(),
        closed: true,
    }
}

#[test]
fn a_square_has_side_and_corner_tiles() {
    let l = Limits::default();
    // Gaps of 1 mm: nothing touches.
    let s = style(Some(block(2.0, 1.0, [0, 0, 200])), 1.0);
    assert_eq!(s.artwork_colours(), [Some([200, 0, 0]), Some([0, 0, 200])]);
    let area = |c: Option<[u8; 3]>| {
        expand(&square(20.0), 1.0, &s.artwork_only(c), &l)
            .unwrap()
            .area()
    };
    // Each side has 18 mm: six tiles of 2 by 2.
    assert!((area(Some([200, 0, 0])) - 4.0 * 6.0 * 4.0).abs() < 1e-6);
    // A colour only the corners have still draws, and only them.
    assert!((area(Some([0, 0, 200])) - 4.0 * 2.0).abs() < 1e-6);
    // Touching tiles with no corner tile: one closed band, mitred.
    let a = expand(&square(20.0), 1.0, &style(None, 0.0), &l).unwrap();
    assert!((a.area() - 160.0).abs() < 1e-3, "{}", a.area());
    // Its own two edges, whole.
    assert_eq!(a.loops.len(), 2);
    let mut tris = Vec::new();
    mesh(&square(20.0), 1.0, &s, 0.005, &l, &mut tris).unwrap();
    let t: f64 = tris
        .iter()
        .map(|t| ((t[1] - t[0]).cross(t[2] - t[0]) * 0.5).abs())
        .sum();
    assert!((t - 104.0).abs() < 0.05, "{t}");
}

#[test]
#[ignore = "a timing"]
fn many_tiles_time() {
    for n in [100.0, 1000.0, 10_000.0] {
        for (what, spacing) in [("touching", 0.0), ("apart", 0.5)] {
            let t = std::time::Instant::now();
            let c = square(n * (2.0 + spacing) / 4.0 - 1.0);
            let a = expand(&c, 1.0, &style(None, spacing), &Limits::default()).unwrap();
            println!("{n} {what}: {:?}, {} loops", t.elapsed(), a.loops.len());
            let t = std::time::Instant::now();
            let mut tris = Vec::new();
            mesh(
                &c,
                1.0,
                &style(None, spacing),
                0.005,
                &Limits::default(),
                &mut tris,
            )
            .unwrap();
            println!("  mesh {:?}", t.elapsed());
        }
    }
}
