// SPDX-License-Identifier: AGPL-3.0-or-later
//! #600: the canvas mesh covers each point of a stroke once, so a
//! translucent stroke is even, at corners too.

#![allow(clippy::unwrap_used)]

use locus_geom::{Cubic, Piece, Vec2};
use locus_region::Seg;
use locus_stroke::{
    Brush, BrushKind, BrushUse, Cap, Chain, Dash, DashAlign, Join, Limits, LineStyle,
    ProfilePreset, StrokeLayer, Variation, expand, mesh, mesh_group,
};

fn v(x: f64, y: f64) -> Vec2 {
    Vec2::new(x, y)
}

fn line(pts: &[(f64, f64)], closed: bool) -> Chain {
    let n = pts.len();
    let segs = (0..if closed { n } else { n - 1 })
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            Seg::Line {
                a: v(a.0, a.1),
                b: v(b.0, b.1),
            }
        })
        .collect();
    Chain { segs, closed }
}

fn bezier(p: [(f64, f64); 4]) -> Chain {
    let [a, b, c, d] = p.map(|q| v(q.0, q.1));
    let segs = Cubic::new(a, b, c, d)
        .to_pieces_oriented(0.005)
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
        .collect();
    Chain {
        segs,
        closed: false,
    }
}

fn shapes() -> Vec<(&'static str, Chain)> {
    vec![
        (
            "rectangle",
            line(&[(0.0, 0.0), (50.0, 0.0), (50.0, 30.0), (0.0, 30.0)], true),
        ),
        (
            "zigzag",
            line(
                &[
                    (0.0, 0.0),
                    (40.0, 5.0),
                    (2.0, 9.0),
                    (41.0, 16.0),
                    (5.0, 40.0),
                ],
                false,
            ),
        ),
        // The owner's screenshot: a sharp turn between two handles.
        (
            "cusp bezier",
            bezier([(0.0, 0.0), (60.0, 40.0), (-20.0, 40.0), (40.0, 0.0)]),
        ),
        (
            "tight bezier",
            bezier([(0.0, 0.0), (48.0, 40.0), (-8.0, 40.0), (40.0, 1.0)]),
        ),
        (
            "true cusp",
            bezier([(0.0, 0.0), (40.0, 40.0), (0.0, 40.0), (40.0, 0.0)]),
        ),
        (
            "closed loop",
            Chain {
                segs: vec![Seg::Arc {
                    center: v(3.0, 4.0),
                    radius: 20.0,
                    start: 0.4,
                    sweep: core::f64::consts::TAU,
                }],
                closed: true,
            },
        ),
        (
            "tight circle",
            Chain {
                segs: vec![Seg::Arc {
                    center: v(3.0, 4.0),
                    radius: 1.0,
                    start: 0.4,
                    sweep: core::f64::consts::TAU,
                }],
                closed: true,
            },
        ),
        (
            "star crossing itself",
            line(
                &[
                    (0.0, 40.0),
                    (25.0, -35.0),
                    (-38.0, 12.0),
                    (38.0, 12.0),
                    (-25.0, -35.0),
                ],
                true,
            ),
        ),
    ]
}

fn styles() -> Vec<(&'static str, LineStyle)> {
    let base = LineStyle::default();
    let profile = |p: ProfilePreset| LineStyle {
        profile: Some(p.profile(3)),
        ..LineStyle::default()
    };
    let nib = |roundness: f64| {
        let mut u = BrushUse::new(1);
        u.resolved = Some(std::sync::Arc::new(Brush {
            name: String::new(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle: 0.6,
                roundness,
                size: 6.0,
                variation: Variation::Fixed,
            },
        }));
        LineStyle {
            brush: Some(u),
            ..LineStyle::default()
        }
    };
    vec![
        ("round", base.clone()),
        (
            "miter square",
            LineStyle {
                cap: Cap::Square,
                join: Join::Miter { limit: 4.0 },
                ..base.clone()
            },
        ),
        (
            "bevel butt",
            LineStyle {
                cap: Cap::Butt,
                join: Join::Bevel,
                ..base.clone()
            },
        ),
        (
            "dashed",
            LineStyle {
                dash: Some(Dash::new(&[6.0, 3.0], 0.0, DashAlign::Exact).unwrap()),
                ..base.clone()
            },
        ),
        (
            "multi",
            LineStyle {
                extra: vec![StrokeLayer {
                    offset: 4.0,
                    ..StrokeLayer::default()
                }],
                ..base.clone()
            },
        ),
        ("taper", profile(ProfilePreset::TaperBoth)),
        ("taper end", profile(ProfilePreset::TaperEnd)),
        ("nib", nib(0.3)),
        ("flat nib", nib(0.0)),
    ]
}

fn area(t: &[[Vec2; 3]]) -> f64 {
    t.iter()
        .map(|t| ((t[1] - t[0]).cross(t[2] - t[0]) / 2.0).abs())
        .sum()
}

/// The deepest cover of a sample well inside its triangles.
fn deepest(tris: &[[Vec2; 3]]) -> usize {
    let mut cells: std::collections::HashMap<(i64, i64), usize> = std::collections::HashMap::new();
    let step = 0.11;
    for t in tris {
        let lo = v(
            t[0].x.min(t[1].x).min(t[2].x),
            t[0].y.min(t[1].y).min(t[2].y),
        );
        let hi = v(
            t[0].x.max(t[1].x).max(t[2].x),
            t[0].y.max(t[1].y).max(t[2].y),
        );
        for i in (lo.x / step) as i64 - 1..=(hi.x / step) as i64 + 1 {
            for j in (lo.y / step) as i64 - 1..=(hi.y / step) as i64 + 1 {
                let p = v(i as f64 * step + 0.0131, j as f64 * step + 0.0173);
                let s = [0, 1, 2].map(|k| {
                    let e = t[(k + 1) % 3] - t[k];
                    e.cross(p - t[k]) / e.length().max(1e-12)
                });
                if s.iter().all(|d| *d > 1e-5) || s.iter().all(|d| *d < -1e-5) {
                    *cells.entry((i, j)).or_default() += 1;
                }
            }
        }
    }
    cells.values().copied().max().unwrap_or(0)
}

#[test]
fn every_point_is_covered_once() {
    let limits = Limits::default();
    for (name, chain) in shapes() {
        for (what, style) in styles() {
            for width in [0.5, 6.0, 14.0] {
                let mut tris = Vec::new();
                mesh(&chain, width, &style, 0.005, &limits, &mut tris).unwrap();
                let at = format!("{name}, {what}, {width}");
                assert!(!tris.is_empty(), "{at}");
                assert_eq!(deepest(&tris), 1, "{at}");
                // Once each and the whole stroke: the exact area. Overlap
                // too thin for the samples would show here.
                let want = expand(&chain, width, &style, &limits).unwrap().area();
                let got = area(&tris);
                let slack = 0.005 * (chain.segs.iter().map(Seg::length).sum::<f64>() * 2.0 + 60.0);
                // Strokes of one object may lie over each other.
                let ok = (got - want).abs() <= slack.max(want * 2e-3);
                assert!(ok, "{at}: {got} for {want}");
            }
        }
    }
}

/// Inside the area every seam between triangles is horizontal or is an edge
/// the two triangles share whole, so a GPU draws it without gaps or double
/// pixels.
#[test]
fn seams_are_watertight() {
    let (_, chain) = shapes().swap_remove(3);
    let mut tris = Vec::new();
    mesh(
        &chain,
        14.0,
        &LineStyle::default(),
        0.005,
        &Limits::default(),
        &mut tris,
    )
    .unwrap();
    // Every slanted edge is either shared exactly or on the outline: the
    // outline's own length bounds the unshared ones.
    let key = |p: Vec2| (p.x.to_bits(), p.y.to_bits());
    let mut edges: std::collections::HashMap<_, (usize, f64)> = std::collections::HashMap::new();
    for t in &tris {
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            if a.y != b.y {
                let e = if a.y < b.y {
                    (key(a), key(b))
                } else {
                    (key(b), key(a))
                };
                let n = edges.entry(e).or_insert((0, a.distance(b)));
                n.0 += 1;
            }
        }
    }
    let single: f64 = edges.values().filter(|e| e.0 == 1).map(|e| e.1).sum();
    let outline: f64 = expand(&chain, 14.0, &LineStyle::default(), &Limits::default())
        .unwrap()
        .edges()
        .map(|e| e.seg.length())
        .sum();
    assert!(single <= outline * 1.01, "{single} of {outline}");
    assert!(edges.values().all(|e| e.0 <= 2));
}

/// The S3 budget: 500 strokes for the canvas within 50 ms. Run in release:
/// `cargo test --release -p locus-stroke --test once -- --ignored --nocapture`.
#[test]
#[ignore = "a timing"]
fn five_hundred_strokes_in_budget() {
    let mut seed = 7u64;
    let mut rnd = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as f64 / f64::from(1u32 << 31)
    };
    let mut chains = Vec::new();
    for _ in 0..500 {
        let (mut p, mut a) = (
            v(rnd() * 500.0, rnd() * 500.0),
            rnd() * core::f64::consts::TAU,
        );
        let mut segs = Vec::new();
        for _ in 0..4 {
            let c0 = p + Vec2::from_angle(a) * 9.0;
            a += rnd() * 2.4 - 1.2;
            let q = p + Vec2::from_angle(a) * 25.0;
            a += rnd() * 2.4 - 1.2;
            let c1 = q - Vec2::from_angle(a) * 9.0;
            segs.extend(bezier([(p.x, p.y), (c0.x, c0.y), (c1.x, c1.y), (q.x, q.y)]).segs);
            p = q;
        }
        chains.push(Chain {
            segs,
            closed: false,
        });
    }
    for (what, style) in styles() {
        let t = std::time::Instant::now();
        let mut tris = Vec::new();
        for c in &chains {
            mesh(c, 3.0, &style, 0.005, &Limits::default(), &mut tris).unwrap();
        }
        println!("{what}: {:?}, {} triangles", t.elapsed(), tris.len());
    }
}

/// A connected path of `n` Béziers, 25 to a row, each a chain of its own.
fn connected(n: usize) -> Vec<Chain> {
    let at = |i: usize| {
        let (row, col) = (i / 25, (i % 25) as f64 * 20.0);
        let x = if row % 2 == 0 { col } else { 480.0 - col };
        (x, row as f64 * 20.0 + (i % 2) as f64 * 7.0)
    };
    (0..n)
        .map(|i| {
            let (a, d) = (at(i), at(i + 1));
            let (dx, dy) = (d.0 - a.0, d.1 - a.1);
            let up = (-dy * 0.3, dx * 0.3);
            let b = (a.0 + dx * 0.3 + up.0, a.1 + dy * 0.3 + up.1);
            let c = (d.0 - dx * 0.3 + up.0, d.1 - dy * 0.3 + up.1);
            bezier([a, b, c, d])
        })
        .collect()
}

/// Caps alternating round and square, so each Bézier is a stroke.
fn mixed(i: usize) -> LineStyle {
    LineStyle {
        cap: [Cap::Round, Cap::Square][i % 2],
        ..LineStyle::default()
    }
}

/// #619: strokes meshed as a group cover each point they share once. The
/// group's area is less than theirs apart by what they share.
#[test]
fn a_group_covers_shared_points_once() {
    let area = |tris: &[[Vec2; 3]]| -> f64 {
        let one = |[a, b, c]: &[Vec2; 3]| (*b - *a).cross(*c - *a).abs() / 2.0;
        tris.iter().map(one).sum()
    };
    let paths = [line(&[(0.0, 0.0), (20.0, 0.0)], false), {
        line(&[(20.0, 0.0), (40.0, 0.0)], false)
    }];
    let styles = [mixed(1), mixed(1)];
    let mut apart = Vec::new();
    for (c, s) in paths.iter().zip(&styles) {
        mesh(c, 6.0, s, 0.005, &Limits::default(), &mut apart).unwrap();
    }
    let mut out = Vec::new();
    let members = paths.iter().zip(&styles);
    let members = members.map(|(c, s)| (std::slice::from_ref(c), 6.0, s));
    mesh_group(members, 0.005, &Limits::default(), &mut out);
    assert!((area(&apart) - 2.0 * 26.0 * 6.0).abs() < 1e-6);
    assert!((area(&out) - 46.0 * 6.0).abs() < 1e-6, "{}", area(&out));
}

/// #619: the strokes of one path meshed together, against each alone and the
/// same path in one style. Only the mesh: no solving or drawing. Run as
/// above; about 17, 7 and 13 ms for 500 when it was written.
#[test]
#[ignore = "a timing"]
fn merged_strokes_of_one_path() {
    let limits = Limits::default();
    let best = |f: &dyn Fn() -> usize| {
        (0..7).fold(f64::MAX, |best, _| {
            let t = std::time::Instant::now();
            std::hint::black_box(f());
            best.min(t.elapsed().as_secs_f64() * 1e3)
        })
    };
    for n in [10, 50, 100, 500] {
        let chains = connected(n);
        let styles: Vec<LineStyle> = (0..n).map(mixed).collect();
        let merged = best(&|| {
            let mut out = Vec::new();
            let all = chains.iter().zip(&styles);
            let all = all.map(|(c, s)| (std::slice::from_ref(c), 3.0, s));
            mesh_group(all, 0.005, &limits, &mut out);
            out.len()
        });
        let apart = best(&|| {
            let mut out = Vec::new();
            for (c, s) in chains.iter().zip(&styles) {
                mesh(c, 3.0, s, 0.005, &limits, &mut out).unwrap();
            }
            out.len()
        });
        let path = Chain {
            segs: chains.iter().flat_map(|c| c.segs.clone()).collect(),
            closed: false,
        };
        let one = best(&|| {
            let mut out = Vec::new();
            mesh(&path, 3.0, &styles[0], 0.005, &limits, &mut out).unwrap();
            out.len()
        });
        println!("{n} Béziers: merged {merged:.2} ms, apart {apart:.2} ms, one style {one:.2} ms");
    }
}
