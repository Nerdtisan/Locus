// SPDX-License-Identifier: AGPL-3.0-or-later
//! #526: the canvas strip and the exact outline of every preset agree on
//! Béziers, lowered to biarcs as the canvas and export lower them.
#![allow(clippy::unwrap_used)]

use locus_geom::{Cubic, Line, Piece, Vec2};
use locus_region::Seg;
use locus_stroke::{Chain, Limits, LineStyle, OutPiece, ProfilePreset, mesh, outline};

fn segs(c: &Cubic, tol: f64) -> Vec<Seg> {
    c.to_pieces_oriented(tol)
        .into_iter()
        .map(|(p, back)| match p {
            Piece::Line(l) => Seg::Line { a: l.a, b: l.b },
            Piece::Arc(a) => {
                let s = Seg::Arc {
                    center: a.center,
                    radius: a.radius(),
                    start: a.start_angle(),
                    sweep: a.sweep(),
                };
                if back { s.reversed() } else { s }
            }
        })
        .collect()
}

fn b(p: [(f64, f64); 4]) -> Cubic {
    let v = |(x, y)| Vec2::new(x, y);
    Cubic::new(v(p[0]), v(p[1]), v(p[2]), v(p[3]))
}

fn shapes() -> Vec<(&'static str, Vec<Cubic>)> {
    vec![
        ("s", vec![b([(0., 0.), (20., 30.), (20., -30.), (40., 0.)])]),
        (
            "hook",
            vec![b([(0., 0.), (40., 0.), (40., 30.), (30., 6.)])],
        ),
        ("cusp", vec![b([(0., 0.), (30., 4.), (0., 4.), (30., 0.)])]),
        (
            "loop",
            vec![b([(0., 0.), (50., 30.), (-20., 30.), (30., 0.)])],
        ),
        (
            "straight",
            vec![b([(0., 0.), (10., 0.), (20., 0.), (30., 0.)])],
        ),
        // A spline of straight Béziers with corners, as in the owner's file.
        (
            "owner",
            vec![
                b([
                    (-60., 160.),
                    (-43.33333333333333, 153.33333333333334),
                    (-26.666666666666668, 146.66666666666666),
                    (-10., 140.),
                ]),
                b([
                    (-10., 140.),
                    (3.333333333333334, 140.),
                    (16.666666666666664, 140.),
                    (30., 140.),
                ]),
                b([
                    (30., 140.),
                    (33.333333333333336, 146.66666666666666),
                    (36.666666666666664, 153.33333333333334),
                    (40., 160.),
                ]),
            ],
        ),
    ]
}

fn in_tri(t: &[Vec2; 3], p: Vec2) -> bool {
    let s = |a: Vec2, b: Vec2| (b - a).cross(p - a);
    let (x, y, z) = (s(t[0], t[1]), s(t[1], t[2]), s(t[2], t[0]));
    (x >= 0.0 && y >= 0.0 && z >= 0.0) || (x <= 0.0 && y <= 0.0 && z <= 0.0)
}

#[test]
fn every_preset_on_a_bezier_draws_what_it_exports() {
    for w in [1.0, 4.0, 8.0] {
        for (name, cubics) in shapes() {
            for preset in ProfilePreset::ALL {
                let style = LineStyle {
                    profile: Some(preset.profile(3)),
                    ..LineStyle::default()
                };
                let chain = |tol| Chain {
                    segs: cubics.iter().flat_map(|c| segs(c, tol)).collect(),
                    closed: false,
                };
                let limits = Limits::default();
                let mut tris = Vec::new();
                mesh(&chain(0.005), w, &style, 0.005, &limits, &mut tris).unwrap();
                let o = outline(&chain(0.001), w, &style, 0.001, &limits).unwrap();
                let loops: Vec<Vec<Vec2>> = o
                    .loops
                    .iter()
                    .map(|l| {
                        let mut pts = Vec::new();
                        for p in l {
                            match p {
                                OutPiece::Seg(s) => {
                                    s.flatten_into(0.001, &mut pts);
                                    pts.push(s.end());
                                }
                                OutPiece::Cubic(c) => pts.extend(c.flatten(0.001)),
                            }
                        }
                        pts
                    })
                    .collect();
                let edges: Vec<(Vec2, Vec2)> = loops
                    .iter()
                    .flat_map(|l| (0..l.len()).map(move |i| (l[i], l[(i + 1) % l.len()])))
                    .collect();
                let inside = |p: Vec2| {
                    let mut n = 0i32;
                    for (a, b) in &edges {
                        let c = (*b - *a).cross(p - *a);
                        if a.y <= p.y && b.y > p.y && c > 0.0 {
                            n += 1;
                        } else if a.y > p.y && b.y <= p.y && c < 0.0 {
                            n -= 1;
                        }
                    }
                    n != 0
                };
                let (mut lo, mut hi) = (Vec2::new(1e9, 1e9), Vec2::new(-1e9, -1e9));
                for p in tris
                    .iter()
                    .flatten()
                    .copied()
                    .chain(edges.iter().map(|e| e.0))
                {
                    lo = Vec2::new(lo.x.min(p.x), lo.y.min(p.y));
                    hi = Vec2::new(hi.x.max(p.x), hi.y.max(p.y));
                }
                let n = 60;
                let mut bad = 0;
                let mut worst: (f64, Vec2, bool) = (0.0, lo, false);
                for i in 0..n {
                    for j in 0..n {
                        let p = Vec2::new(
                            lo.x + (hi.x - lo.x) * (f64::from(i) + 0.5) / f64::from(n),
                            lo.y + (hi.y - lo.y) * (f64::from(j) + 0.5) / f64::from(n),
                        );
                        let m = tris.iter().any(|t| in_tri(t, p));
                        let e = inside(p);
                        if m != e {
                            let d = edges
                                .iter()
                                .map(|(a, b)| Line::new(*a, *b).distance_to(p))
                                .fold(f64::MAX, f64::min);
                            if d > 0.02 {
                                bad += 1;
                                if d > worst.0 {
                                    worst = (d, p, m);
                                }
                            }
                        }
                    }
                }
                assert!(
                    bad == 0,
                    "{name} {w} mm {preset:?}: {bad} samples differ, worst {worst:?}"
                );
            }
        }
    }
}
