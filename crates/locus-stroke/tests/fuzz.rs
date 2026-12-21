// SPDX-License-Identifier: AGPL-3.0-or-later

//! Random paths × random styles (ADR 0019 decision 3): expansion never
//! panics, its outline is closed and finite, and its area is bounded by the
//! stroke's reach.

#![allow(clippy::unwrap_used)]

use core::f64::consts::PI;
use locus_geom::Vec2;
use locus_region::Seg;
use locus_stroke::{
    Align, ArtColour, ArtFit, ArtSeg, ArtShape, Artwork, Brush, BrushKind, BrushUse, Cap, Chain,
    Dash, DashAlign, Join, Limits, LineStyle, OutPiece, PatternFit, Span, StrokeLayer, Variation,
    WidthPoint, WidthProfile, art_parts, bounds, expand, mesh, outline,
};
use proptest::prelude::*;

fn seg_strategy() -> impl Strategy<Value = (bool, f64, f64, f64)> {
    (any::<bool>(), 0.2f64..20.0, -PI..PI, -3.0f64..3.0)
}

fn build(parts: &[(bool, f64, f64, f64)], closed: bool) -> Chain {
    let mut p = Vec2::new(0.0, 0.0);
    let mut dir = 0.0f64;
    let mut segs = Vec::new();
    for &(is_arc, len, turn, sweep) in parts {
        dir += turn;
        if is_arc && sweep.abs() > 0.05 {
            let r = len / sweep.abs();
            let n = Vec2::from_angle(dir).perp() * sweep.signum();
            let center = p + n * r;
            let start = (p - center).angle();
            let s = Seg::Arc {
                center,
                radius: r,
                start,
                sweep,
            };
            p = s.end();
            dir += sweep;
            segs.push(s);
        } else {
            let q = p + Vec2::from_angle(dir) * len;
            segs.push(Seg::Line { a: p, b: q });
            p = q;
        }
    }
    if closed && segs.len() > 1 {
        let start = segs[0].start();
        if p.distance(start) > 1e-6 {
            segs.push(Seg::Line { a: p, b: start });
        }
    }
    Chain {
        segs,
        closed: closed && p.distance(Vec2::ZERO) > 1e-6,
    }
}

fn style_strategy() -> impl Strategy<Value = LineStyle> {
    (
        (0u8..3, 0u8..3, 1.0f64..10.0, 0u8..3),
        prop::option::of((0.0f64..4.0, 0.1f64..4.0, -5.0f64..5.0, any::<bool>())),
        prop::option::of((-3.0f64..3.0, 0.1f64..3.0)),
        prop::option::of(prop::collection::vec(
            (0.0f64..=1.0, 0.0f64..3.0, 0.0f64..3.0),
            2..6,
        )),
        prop::option::weighted(
            0.3,
            (
                -3.2f64..3.2,
                prop_oneof![Just(0.0), Just(1.0), 0.0f64..=1.0],
                0.05f64..8.0,
            ),
        ),
    )
        .prop_map(|((c, j, limit, a), dash, extra, profile, nib)| LineStyle {
            brush: nib.map(|(angle, roundness, size)| {
                let mut u = BrushUse::new(1);
                u.resolved = Some(std::sync::Arc::new(Brush {
                    name: String::new(),
                    uid: 0,
                    kind: BrushKind::Calligraphic {
                        angle,
                        roundness,
                        size,
                        variation: Variation::Fixed,
                    },
                }));
                u
            }),
            pressure: None,
            profile: profile.map(|mut pts| {
                pts.sort_by(|a, b| a.0.total_cmp(&b.0));
                let n = pts.len();
                pts[0].0 = 0.0;
                pts[n - 1].0 = 1.0;
                WidthProfile {
                    points: pts
                        .into_iter()
                        .map(|(t, l, r)| WidthPoint::new(t, l, r))
                        .collect(),
                    seed: None,
                    alone: false,
                }
            }),
            extra: extra
                .map(|(offset, width)| StrokeLayer {
                    offset,
                    width,
                    ..StrokeLayer::default()
                })
                .into_iter()
                .collect(),
            cap: [Cap::Butt, Cap::Round, Cap::Square][usize::from(c)],
            join: [Join::Round, Join::Miter { limit }, Join::Bevel][usize::from(j)],
            align: [Align::Centre, Align::Inside, Align::Outside][usize::from(a)],
            dash: dash.map(|(d, g, phase, corners)| {
                let align = if corners {
                    DashAlign::Corners
                } else {
                    DashAlign::Exact
                };
                Dash::new(&[d, g], phase, align).unwrap()
            }),
        })
}

proptest! {
    // 200 cases, or PROPTEST_CASES for a longer run.
    #![proptest_config(match std::env::var_os("PROPTEST_CASES") {
        Some(_) => ProptestConfig::default(),
        None => ProptestConfig::with_cases(200),
    })]
    #[test]
    fn expansion_is_total_and_bounded(
        parts in prop::collection::vec(seg_strategy(), 1..6),
        closed in any::<bool>(),
        style in style_strategy(),
        width in 0.05f64..8.0,
    ) {
        let chain = build(&parts, closed);
        let out = expand(&chain, width, &style, &Limits::default()).unwrap();
        let a = out.area();
        prop_assert!(a.is_finite() && a >= -1e-6);
        // A union that loses a loop (ADR 0008) would come out smaller than
        // the nib resting at one end (#430).
        if let Some(n) = style.nib()
            && !chain.closed
        {
            prop_assert!(a >= core::f64::consts::PI * n.a * n.b * 0.99 - 1e-3, "{a} {n:?}");
        }
        for l in &out.loops {
            let k = l.edges.len();
            for i in 0..k {
                let (e, f) = (&l.edges[i].seg, &l.edges[(i + 1) % k].seg);
                prop_assert!(e.end().distance(f.start()) <= 1e-5);
            }
        }
        if let Some(bb) = bounds(&chain, width, &style) {
            // The outline lies in its bounds, so its area can't exceed theirs.
            prop_assert!(a <= bb.width() * bb.height() + 1e-6);
            for e in out.edges() {
                for t in [0.0, 0.5, 1.0] {
                    let q = e.seg.at(t);
                    prop_assert!(bb.contains(q, 1e-6), "{q:?} outside {bb:?}");
                }
            }
        }
        // The drawing outline (cubics kept, #426) is closed and finite.
        let o = outline(&chain, width, &style, 0.01, &Limits::default()).unwrap();
        for l in &o.loops {
            let k = l.len();
            for i in 0..k {
                let (e, f) = (&l[i], &l[(i + 1) % k]);
                prop_assert!(e.end().distance(f.start()) <= 1e-5);
                if let OutPiece::Cubic(c) = e {
                    prop_assert!(c.c0.is_finite() && c.c1.is_finite());
                }
            }
        }
        let mut tris = Vec::new();
        mesh(&chain, width, &style, 0.01, &Limits::default(), &mut tris).unwrap();
        prop_assert!(tris.iter().flatten().all(|p| p.is_finite()));
    }
}

/// #688: a nib that follows pressure on any path, however the pressure
/// jumps: the outline is closed and finite, holds the smallest nib at the
/// path's end, lies in its bounds, and the canvas mesh is finite.
mod pressure {
    use super::*;
    use locus_stroke::{Pressure, PressurePoint};

    proptest! {
        #![proptest_config(match std::env::var_os("PROPTEST_CASES") {
            Some(_) => ProptestConfig::default(),
            None => ProptestConfig::with_cases(60),
        })]
        #[test]
        fn a_pressure_nib_is_total_and_bounded(
            parts in prop::collection::vec(seg_strategy(), 1..5),
            closed in any::<bool>(),
            angle in -3.2f64..3.2,
            roundness in prop_oneof![Just(0.0), Just(1.0), 0.0f64..=1.0],
            size in 0.2f64..6.0,
            amount in 0.0f64..=1.0,
            levels in prop::collection::vec((0.0f64..=1.0, 0.0f64..=1.0), 0..6),
        ) {
            let chain = build(&parts, closed);
            let mut ts: Vec<f64> = levels.iter().map(|l| l.0).collect();
            ts.sort_by(f64::total_cmp);
            let mut points = vec![PressurePoint::new(0.0, levels.first().map_or(0.5, |l| l.1))];
            points.extend(ts.iter().zip(&levels).map(|(t, l)| PressurePoint::new(*t, l.1)));
            points.push(PressurePoint::new(1.0, levels.last().map_or(0.5, |l| l.1)));
            let mut style = nib_style(angle, roundness, size);
            if let Some(u) = style.brush.as_mut() {
                u.resolved = Some(std::sync::Arc::new(Brush {
                    name: String::new(),
                    uid: 0,
                    kind: BrushKind::Calligraphic {
                        angle,
                        roundness,
                        size,
                        variation: Variation::Pressure { amount },
                    },
                }));
            }
            style.pressure = Some(Pressure { points });
            let out = expand(&chain, 1.0, &style, &Limits::default()).unwrap();
            let a = out.area();
            prop_assert!(a.is_finite() && a >= -1e-6);
            for l in &out.loops {
                let k = l.edges.len();
                for i in 0..k {
                    let (e, f) = (&l.edges[i].seg, &l.edges[(i + 1) % k].seg);
                    prop_assert!(e.end().distance(f.start()) <= 1e-5);
                }
            }
            if let Some(bb) = bounds(&chain, 1.0, &style) {
                prop_assert!(a <= bb.width() * bb.height() + 1e-6);
                for e in out.edges() {
                    for t in [0.0, 0.5, 1.0] {
                        let q = e.seg.at(t);
                        prop_assert!(bb.contains(q, 1e-6), "{q:?} outside {bb:?}");
                    }
                }
            }
            // Never smaller than the smallest nib resting at one end.
            if let Some(n) = style.nib() && !chain.closed {
                let kmin = (1.0 - amount).max(0.05);
                prop_assert!(
                    a >= core::f64::consts::PI * n.a * n.b * kmin * kmin * 0.99 - 1e-3,
                    "{a} {n:?}"
                );
            }
            let mut tris = Vec::new();
            mesh(&chain, 1.0, &style, 0.01, &Limits::default(), &mut tris).unwrap();
            prop_assert!(tris.iter().flatten().all(|p| p.is_finite()));
        }
    }
}

fn nib_style(angle: f64, roundness: f64, size: f64) -> LineStyle {
    let mut u = BrushUse::new(1);
    u.resolved = Some(std::sync::Arc::new(Brush {
        name: String::new(),
        uid: 0,
        kind: BrushKind::Calligraphic {
            angle,
            roundness,
            size,
            variation: Variation::Fixed,
        },
    }));
    LineStyle {
        brush: Some(u),
        ..LineStyle::default()
    }
}

/// #430: the nib at the path's end touches the band's side almost
/// tangentially. `circle_circle` folded their two crossings into one point
/// off the side, and the union lost the whole outline.
#[test]
fn near_tangent_nib_unions_keep_their_loops() {
    type Case = (&'static [(bool, f64, f64, f64)], (f64, f64, f64));
    let cases: [Case; 4] = [
        // CI, #550.
        (
            &[
                (true, 0.2, 3.039128556169326, -1.8075402134455287),
                (
                    true,
                    3.1567055994565507,
                    2.7104532675629436,
                    -1.7242931858790533,
                ),
            ],
            (-2.43063213108445, 0.8148353603232723, 2.7727064475250245),
        ),
        (
            &[(
                true,
                3.9295214680118606,
                -0.10341210470185862,
                1.6911992130344595,
            )],
            (1.4693239514297702, 0.9746218626363113, 2.6726754678990465),
        ),
        (
            &[
                (
                    true,
                    1.8913970812626333,
                    0.8868656507767753,
                    -2.072397791008242,
                ),
                (
                    true,
                    1.7015363386778628,
                    -1.8518177294526084,
                    1.889008272703891,
                ),
            ],
            (-2.6756649331444047, 0.6923425162570839, 1.4287669136034788),
        ),
        (
            &[
                (
                    false,
                    9.890166167133353,
                    -2.947450394320578,
                    1.8338431403872144,
                ),
                (
                    true,
                    1.2103697025416367,
                    -3.0318061073694635,
                    -0.3470430018751185,
                ),
                (
                    false,
                    6.985981634877984,
                    1.7913501124877438,
                    1.158703004099965,
                ),
            ],
            (1.9951559393718854, 0.8571812124806233, 5.60288230658115),
        ),
    ];
    for (parts, (angle, roundness, size)) in cases {
        let st = nib_style(angle, roundness, size);
        let n = st.nib().unwrap();
        let chain = build(parts, false);
        let a = expand(&chain, 1.0, &st, &Limits::default()).unwrap().area();
        assert!(a > PI * n.a * n.b, "{parts:?}: {a}");
    }
}

/// An edge a few nanometres short made the probe's range empty and `clamp`
/// panicked (found by the fuzz test, 2026-11-30).
#[test]
fn sub_nanometre_edges_do_not_panic() {
    let chain = build(
        &[
            (true, 10.216822935485764, 0.0, 0.8429411104006913),
            (
                true,
                8.9211705382268,
                0.3593420699522853,
                -0.45883722782749004,
            ),
            (false, 11.419039399309442, -2.4128368564321296, 0.0),
        ],
        true,
    );
    let style = LineStyle {
        cap: Cap::Butt,
        extra: vec![StrokeLayer {
            offset: 2.5680158859085553,
            width: 0.1,
            ..StrokeLayer::default()
        }],
        ..LineStyle::default()
    };
    let a = expand(&chain, 0.05, &style, &Limits::default()).unwrap();
    assert!(a.area() > 0.0);
}

/// Two joints of one boolean's result sat 1.077 µm apart, over SNAP, so the
/// next boolean lost the outer loop and kept its hole: a negative area.
#[test]
fn results_stay_closed_through_a_second_boolean() {
    let chain = build(
        &[
            (true, 0.2, -1.9881563463491796, 0.918607035192563),
            (false, 11.726290729998237, 0.6574465996128567, 0.0),
            (false, 15.166216087866307, -1.8648670581886562, 0.0),
        ],
        true,
    );
    let style = LineStyle {
        extra: vec![StrokeLayer {
            offset: -2.8693575172206924,
            width: 0.1,
            ..StrokeLayer::default()
        }],
        ..nib_style(
            -0.6140913348065126,
            0.002199447526506281,
            0.3950988415674348,
        )
    };
    let lim = Limits::default();
    let both = expand(&chain, 0.05, &style, &lim).unwrap().area();
    let alone = LineStyle {
        extra: Vec::new(),
        ..style
    };
    let nib = expand(&chain, 0.05, &alone, &lim).unwrap().area();
    assert!(both > nib, "{both} {nib}");
}

/// A 2 µm line and an arc 65 nm from it shared both ends: both were kept,
/// and the loop through them was lost.
#[test]
fn a_line_along_a_flat_arc_is_one_edge() {
    let chain = build(
        &[
            (false, 9.397408173884573, -2.104619244368203, 0.0),
            (
                true,
                6.3712641407040875,
                2.439853705456536,
                0.5287109716980982,
            ),
            (
                true,
                9.381333936906016,
                -2.190437891015141,
                -2.911681046443324,
            ),
            (
                true,
                17.320544011390552,
                -1.8480978181357925,
                2.2198250575134346,
            ),
        ],
        false,
    );
    let style = LineStyle {
        extra: vec![StrokeLayer {
            offset: 0.4529238449588528,
            width: 0.1,
            ..StrokeLayer::default()
        }],
        ..nib_style(1.3065687286885472, 0.0, 0.05)
    };
    let a = expand(&chain, 0.05, &style, &Limits::default()).unwrap();
    assert!(a.area() > 1.0, "{}", a.area());
}

/// A round nib over a kink of 0.03°: two sides cross within SNAP of the
/// nib's arc, which wasn't cut there, and the whole outline was lost.
#[test]
fn an_edge_is_cut_where_others_cross_on_it() {
    let chain = build(
        &[
            (false, 0.2, 0.0, 0.0),
            (false, 0.2, -0.0005696458753997629, 0.0),
            (false, 0.2, 0.0, 0.0),
        ],
        false,
    );
    let st = nib_style(0.0, 1.0, 7.156744957619822);
    let a = expand(&chain, 0.05, &st, &Limits::default()).unwrap();
    let n = st.nib().unwrap();
    assert!(a.area() > PI * n.a * n.b, "{}", a.area());
}

/// A nib a few micrometres thick: fitted more coarsely than that, its sides
/// crossed and the outline was lost.
#[test]
fn a_nib_about_as_thin_as_the_tolerance_keeps_its_outline() {
    let chain = build(
        &[
            (true, 0.2, -2.6217071462855093, 0.23423018745119462),
            (false, 0.2, 0.07466471885317277, 0.0),
            (false, 0.2, 0.6747852674058834, 0.0),
        ],
        false,
    );
    for roundness in [0.0004899807059889862, 0.0002, 0.001, 0.003] {
        let st = nib_style(-1.179381084795905, roundness, 5.147354447352446);
        let a = expand(&chain, 0.05, &st, &Limits::default()).unwrap();
        // The path crosses the nib's 5 mm edge.
        assert!(a.area() > 0.1, "{roundness}: {}", a.area());
    }
}

/// One shape of artwork 10 mm long: a wobbly polygon, or a stroked curve.
fn shape_strategy() -> impl Strategy<Value = ArtShape> {
    let pt = || (0.0f64..=10.0, -4.0f64..4.0).prop_map(|(x, y)| Vec2::new(x, y));
    let poly = prop::collection::vec(pt(), 3..7).prop_map(|p| ArtShape {
        loops: vec![
            (0..p.len())
                .map(|i| ArtSeg::Line {
                    a: p[i],
                    b: p[(i + 1) % p.len()],
                })
                .collect(),
        ],
        closed: true,
        width: None,
        colour: None,
    });
    let curve = (pt(), pt(), pt(), pt(), 0.05f64..2.0).prop_map(|(p0, c0, c1, p1, w)| ArtShape {
        loops: vec![vec![ArtSeg::Cubic { p0, c0, c1, p1 }]],
        closed: false,
        width: Some(w),
        colour: Some([1, 2, 3]),
    });
    let disc = (pt(), 0.1f64..3.0, any::<bool>()).prop_map(|(center, radius, fill)| ArtShape {
        loops: vec![vec![ArtSeg::Arc {
            center,
            radius,
            start: 0.0,
            sweep: core::f64::consts::TAU,
        }]],
        closed: true,
        width: (!fill).then_some(0.3),
        colour: None,
    });
    prop_oneof![poly, curve, disc]
}

fn tile_strategy() -> impl Strategy<Value = Artwork> {
    prop::collection::vec(shape_strategy(), 1..3).prop_map(|shapes| Artwork {
        length: 10.0,
        shapes,
    })
}

fn artwork_kind() -> impl Strategy<Value = BrushKind> {
    prop_oneof![
        (
            prop::collection::vec(shape_strategy(), 1..4),
            any::<bool>(),
            (0.0f64..6.0, 0.0f64..6.0),
        )
            .prop_map(|(shapes, stretch, (start_len, end_len))| BrushKind::Art {
                taper: Default::default(),
                art: Artwork {
                    length: 10.0,
                    shapes,
                },
                fit: if stretch {
                    ArtFit::Stretch
                } else {
                    ArtFit::Proportional
                },
                start_len,
                end_len,
                colour: ArtColour::Keep,
            }),
        (
            tile_strategy(),
            prop::collection::vec(prop::option::of(tile_strategy()), 4),
            0..3usize,
            prop_oneof![Just(0.0), 0.0f64..5.0],
        )
            .prop_map(|(side, mut others, fit, spacing)| {
                let mut next = || others.pop().flatten();
                BrushKind::Pattern {
                    mirror: false,
                    offset: 0.0,
                    side,
                    outer: next(),
                    inner: next(),
                    start: next(),
                    end: next(),
                    fit: [
                        PatternFit::Stretch,
                        PatternFit::AddSpace,
                        PatternFit::Approximate,
                    ][fit],
                    spacing,
                    colour: ArtColour::Keep,
                }
            }),
    ]
}

fn span(lo: f64, hi: f64) -> impl Strategy<Value = Span> {
    prop_oneof![
        (lo..hi).prop_map(Span::fixed),
        (lo..hi, lo..hi).prop_map(|(a, b)| Span {
            min: a.min(b),
            max: a.max(b),
        }),
    ]
}

/// Any colour jitter within its bounds (#622).
fn jitter_strategy() -> impl Strategy<Value = locus_stroke::ColourJitter> {
    use locus_stroke::{ColourJitter, JitterEach, ListColour, ListOrder};
    prop_oneof![
        Just(ColourJitter::Off),
        (
            0.0f64..=180.0,
            0.0f64..=1.0,
            0.0f64..=1.0,
            any::<(bool, bool)>()
        )
            .prop_map(
                |(hue, saturation, lightness, (any, one))| ColourJitter::Random {
                    hue,
                    saturation,
                    lightness,
                    any,
                    each: if one {
                        JitterEach::One
                    } else {
                        JitterEach::Shift
                    },
                }
            ),
        (
            prop::collection::vec((any::<[u8; 3]>(), 1u32..=100), 1..=64),
            any::<bool>()
        )
            .prop_map(|(colours, random)| ColourJitter::List {
                colours: colours
                    .into_iter()
                    .map(|(rgb, weight)| ListColour { rgb, weight })
                    .collect(),
                order: if random {
                    ListOrder::Random
                } else {
                    ListOrder::InOrder
                },
            }),
    ]
}

fn scatter_kind() -> impl Strategy<Value = BrushKind> {
    (
        (
            tile_strategy(),
            span(0.1, 2.0),
            span(3.0, 12.0),
            span(-5.0, 5.0),
            span(-3.0, 3.0),
            any::<bool>(),
        ),
        (any::<bool>(), jitter_strategy(), 1u32..=1024),
    )
        .prop_map(
            |((art, size, spacing, offset, rotation, along), (tint, jitter, max_colours))| {
                BrushKind::Scatter {
                    side: Default::default(),
                    art,
                    size,
                    spacing,
                    offset,
                    rotation,
                    along,
                    colour: if tint {
                        ArtColour::Tint
                    } else {
                        ArtColour::Keep
                    },
                    jitter,
                    max_colours,
                }
            },
        )
}

fn artwork_strategy() -> impl Strategy<Value = LineStyle> {
    let kind = prop_oneof![2 => artwork_kind(), 1 => scatter_kind()];
    (kind, any::<(bool, bool)>(), 0.2f64..2.0, any::<u64>()).prop_map(
        |(kind, (along, across), scale, seed)| {
            let mut u = BrushUse::new(1);
            u.seed = seed;
            (u.flip_along, u.flip_across, u.scale) = (along, across, scale);
            u.resolved = Some(std::sync::Arc::new(Brush {
                name: String::new(),
                uid: 0,
                kind,
            }));
            LineStyle {
                brush: Some(u),
                ..LineStyle::default()
            }
        },
    )
}

proptest! {
    #![proptest_config(match std::env::var_os("PROPTEST_CASES") {
        Some(_) => ProptestConfig::default(),
        None => ProptestConfig::with_cases(100),
    })]
    /// #622: colour jitter never moves a shape, every placed shape lands in
    /// one of the colours [`LineStyle::art_colours_along`] lists, and no
    /// more of them than the brush's Max colours.
    #[test]
    fn colour_jitter_only_recolours(
        parts in prop::collection::vec(seg_strategy(), 1..5),
        closed in any::<bool>(),
        style in artwork_strategy(),
        stroke in any::<[u8; 3]>(),
    ) {
        let chain = build(&parts, closed);
        let limits = Limits::default();
        let style = style.with_stroke_colour(stroke);
        let mut off = style.clone();
        let max = match &mut off.brush.as_mut().unwrap().resolved {
            Some(b) => match &mut std::sync::Arc::make_mut(b).kind {
                BrushKind::Scatter { jitter, max_colours, .. } => {
                    // Max colours bounds jittered colours only.
                    let on = !jitter.is_off();
                    *jitter = locus_stroke::ColourJitter::Off;
                    if on { *max_colours as usize } else { usize::MAX }
                }
                _ => usize::MAX,
            },
            None => usize::MAX,
        };
        let with = art_parts(&chain, &style, 1e-3, &limits).unwrap().unwrap();
        let without = art_parts(&chain, &off, 1e-3, &limits).unwrap().unwrap();
        prop_assert_eq!(with.len(), without.len());
        for (a, b) in with.iter().zip(&without) {
            prop_assert_eq!(&a.area, &b.area);
            prop_assert_eq!(&a.paths, &b.paths);
        }
        let listed = style.art_colours_along(std::slice::from_ref(&chain), &limits);
        prop_assert!(listed.len() <= max, "{} > {max}", listed.len());
        for p in &with {
            prop_assert!(listed.contains(&p.colour), "{:?} not listed", p.colour);
        }
    }

    /// #431: artwork on any path is closed, finite, inside its bounds, and
    /// no smaller than any one of its shapes (a lost loop would be).
    #[test]
    fn artwork_is_total_and_bounded(
        parts in prop::collection::vec(seg_strategy(), 1..5),
        closed in any::<bool>(),
        style in artwork_strategy(),
    ) {
        let chain = build(&parts, closed);
        let limits = Limits::default();
        let out = expand(&chain, 1.0, &style, &limits).unwrap();
        let a = out.area();
        prop_assert!(a.is_finite() && a >= -1e-6);
        let each = art_parts(&chain, &style, 1e-3, &limits).unwrap().unwrap();
        for p in &each {
            // Parts under the export tolerance wide are dropped (specks),
            // so a disc as small may be too: compare what is left.
            let one = p.area.area();
            prop_assert!(a >= one * 0.999 - 1e-2, "{a} < {one}");
            // A stroked shape is at least the disc its pen starts from.
            if let Some(w) = p.width
                && !p.paths.is_empty()
            {
                let disc = core::f64::consts::PI * w * w / 4.0;
                prop_assert!(one >= disc * 0.99 - 1e-3, "{one} < {disc}");
            }
        }
        for l in &out.loops {
            let k = l.edges.len();
            for i in 0..k {
                let (e, f) = (&l.edges[i].seg, &l.edges[(i + 1) % k].seg);
                prop_assert!(e.end().distance(f.start()) <= 1e-5);
            }
        }
        if let Some(bb) = bounds(&chain, 1.0, &style) {
            for e in out.edges() {
                for t in [0.0, 0.5, 1.0] {
                    let q = e.seg.at(t);
                    prop_assert!(bb.contains(q, 1e-6), "{q:?} outside {bb:?}");
                }
            }
        }
        let o = outline(&chain, 1.0, &style, 0.01, &limits).unwrap();
        for l in &o.loops {
            let k = l.len();
            for i in 0..k {
                prop_assert!(l[i].end().distance(l[(i + 1) % k].start()) <= 1e-5);
            }
        }
        let mut tris = Vec::new();
        mesh(&chain, 1.0, &style, 0.01, &limits, &mut tris).unwrap();
        prop_assert!(tris.iter().flatten().all(|p| p.is_finite()));
    }
}
