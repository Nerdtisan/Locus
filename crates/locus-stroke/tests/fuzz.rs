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
    #![proptest_config(ProptestConfig::with_cases(200))]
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

#[test]
fn zz_stress() {
    let mut s = 12345u64;
    let mut r = move || {
        s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut bad = 0;
    for _ in 0..30000 {
        let n = 1 + (r() * 5.0) as usize;
        let parts: Vec<(bool, f64, f64, f64)> = (0..n)
            .map(|_| (r() < 0.7, 0.2 + r() * r() * 12.0, (r() - 0.5) * 6.2, (r() - 0.5) * 6.0))
            .collect();
        let (an, ro, si) = ((r() - 0.5) * 6.4, 0.02 + r() * 0.97, 0.05 + r() * 8.0);
        let st = nib_style(an, ro, si);
        let chain = build(&parts, false);
        let a = expand(&chain, 1.0, &st, &Limits::default()).unwrap().area();
        let n = st.nib().unwrap();
        let nibs = PI * n.a * n.b;
        if a < nibs * 0.99 - 1e-3 {
            bad += 1;
            if bad <= 12 {
                println!("BAD {a} < {nibs} ({parts:?}, {an}, {ro}, {si})");
            }
        }
    }
    println!("BADCOUNT {bad}");
}

#[test]
fn zz_one() {
    let st = nib_style(1.4693239514297702, 0.9746218626363113, 2.6726754678990465);
    let chain = build(
        &[(true, 3.9295214680118606, -0.10341210470185862, 1.6911992130344595)],
        false,
    );
    println!("CHAIN {:?} nib {:?}", chain.segs, st.nib());
    let a = expand(&chain, 1.0, &st, &Limits::default()).unwrap().area();
    println!("AREA {a}");
}
