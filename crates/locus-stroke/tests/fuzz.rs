// SPDX-License-Identifier: AGPL-3.0-or-later

//! Random paths × random styles (ADR 0019 decision 3): expansion never
//! panics, its outline is closed and finite, and its area is bounded by the
//! stroke's reach.

#![allow(clippy::unwrap_used)]

use core::f64::consts::PI;
use locus_geom::Vec2;
use locus_region::Seg;
use locus_stroke::{
    Align, Brush, BrushKind, BrushUse, Cap, Chain, Dash, DashAlign, Join, Limits, LineStyle,
    OutPiece, StrokeLayer, Variation, WidthPoint, WidthProfile, bounds, expand, mesh, outline,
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
