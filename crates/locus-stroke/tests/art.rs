// SPDX-License-Identifier: AGPL-3.0-or-later

//! Art brushes (#431): where the artwork lands, and that the canvas mesh and
//! the exact outline agree.
#![allow(clippy::unwrap_used)]

use locus_geom::Vec2;
use locus_region::{Area, Seg};
use locus_stroke::{
    ArtColour, ArtFit, ArtSeg, ArtShape, Artwork, Brush, BrushKind, BrushUse, Chain, Limits,
    LineStyle, Outline, art_parts, bounds, expand, mesh, outline,
};
use std::sync::Arc;

fn v(x: f64, y: f64) -> Vec2 {
    Vec2::new(x, y)
}

fn poly(p: &[(f64, f64)]) -> Vec<ArtSeg> {
    (0..p.len())
        .map(|i| {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            ArtSeg::Line {
                a: v(a.0, a.1),
                b: v(b.0, b.1),
            }
        })
        .collect()
}

fn filled(loops: Vec<Vec<ArtSeg>>) -> ArtShape {
    ArtShape {
        loops,
        closed: true,
        width: None,
        colour: None,
    }
}

/// A 10 × 4 mm box with a 2 × 2 mm hole in its middle.
fn boxy() -> Artwork {
    Artwork {
        length: 10.0,
        shapes: vec![filled(vec![
            poly(&[(0.0, -2.0), (10.0, -2.0), (10.0, 2.0), (0.0, 2.0)]),
            poly(&[(4.0, -1.0), (4.0, 1.0), (6.0, 1.0), (6.0, -1.0)]),
        ])],
    }
}

fn kind(art: Artwork) -> BrushKind {
    BrushKind::Art {
        taper: Default::default(),
        art,
        fit: ArtFit::Stretch,
        start_len: 0.0,
        end_len: 0.0,
        colour: ArtColour::Keep,
    }
}

fn style(kind: BrushKind, f: impl FnOnce(&mut BrushUse)) -> LineStyle {
    let mut u = BrushUse::new(1);
    u.resolved = Some(Arc::new(Brush {
        name: "Art".into(),
        uid: 0,
        kind,
    }));
    f(&mut u);
    LineStyle {
        brush: Some(u),
        ..LineStyle::default()
    }
}

fn line(len: f64) -> Chain {
    Chain {
        segs: vec![Seg::Line {
            a: v(0.0, 0.0),
            b: v(len, 0.0),
        }],
        closed: false,
    }
}

fn area(a: &Area) -> f64 {
    a.loops.iter().map(|l| l.area()).sum()
}

fn expanded(c: &Chain, s: &LineStyle) -> Area {
    expand(c, 1.0, s, &Limits::default()).unwrap()
}

fn inside(a: &Area, x: f64, y: f64) -> bool {
    a.winding(v(x, y)) != 0
}

#[test]
fn stretch_keeps_the_height_and_the_hole() {
    let a = expanded(&line(30.0), &style(kind(boxy()), |_| {}));
    // 30 × 4 less a hole stretched to 6 × 2.
    assert!((area(&a) - (120.0 - 12.0)).abs() < 1e-6, "{}", area(&a));
    assert!(!inside(&a, 15.0, 0.5) && inside(&a, 11.0, 0.5));
}

#[test]
fn proportional_scales_the_height_too() {
    let mut k = kind(boxy());
    if let BrushKind::Art { fit, .. } = &mut k {
        *fit = ArtFit::Proportional;
    }
    let a = expanded(&line(30.0), &style(k, |_| {}));
    assert!((area(&a) - 9.0 * 36.0).abs() < 1e-6);
    assert!(inside(&a, 1.0, 5.9));
}

#[test]
fn protected_ends_keep_their_length() {
    let mut k = kind(boxy());
    if let BrushKind::Art {
        start_len, end_len, ..
    } = &mut k
    {
        (*start_len, *end_len) = (5.0, 1.0);
    }
    let a = expanded(&line(30.0), &style(k.clone(), |_| {}));
    // The hole starts at 4 mm, unstretched, and its second half stretches.
    assert!(inside(&a, 3.9, 0.0) && !inside(&a, 4.1, 0.0));
    let end = 5.0 + 24.0 / 4.0;
    assert!(!inside(&a, end - 0.1, 0.0) && inside(&a, end + 0.1, 0.0));
    // A path shorter than both shares what there is.
    let a = expanded(&line(3.0), &style(k, |_| {}));
    assert!((a.winding(v(2.9, 1.9)) != 0) && !inside(&a, 3.1, 0.0));
}

#[test]
fn flips_mirror_the_artwork() {
    let art = Artwork {
        length: 10.0,
        shapes: vec![filled(vec![poly(&[(0.0, 0.0), (10.0, 0.0), (0.0, 3.0)])])],
    };
    for (along, across) in [(false, false), (true, false), (false, true), (true, true)] {
        let s = style(kind(art.clone()), |u| {
            (u.flip_along, u.flip_across) = (along, across);
        });
        let a = expanded(&line(10.0), &s);
        assert!((area(&a) - 15.0).abs() < 1e-6);
        let x = if along { 9.5 } else { 0.5 };
        let y = if across { -2.0 } else { 2.0 };
        assert!(inside(&a, x, y), "{along} {across}");
    }
}

/// A box bent round a half circle is an annular sector, exactly.
#[test]
fn a_box_round_an_arc_is_a_sector() {
    let arc = Chain {
        segs: vec![Seg::Arc {
            center: v(0.0, 0.0),
            radius: 10.0,
            start: 0.0,
            sweep: core::f64::consts::PI,
        }],
        closed: false,
    };
    let s = style(kind(boxy()), |_| {});
    let o: Outline = outline(&arc, 1.0, &s, 1e-3, &Limits::default()).unwrap();
    assert!(
        o.loops
            .iter()
            .flatten()
            .all(|p| matches!(p, locus_stroke::OutPiece::Seg(_)))
    );
    let a = expanded(&arc, &s);
    let want = core::f64::consts::FRAC_PI_2 * (144.0 - 64.0)
        - core::f64::consts::FRAC_PI_2 * 0.2 * (121.0 - 81.0);
    assert!((area(&a) - want).abs() < 1e-6, "{} {want}", area(&a));
}

/// Round corners of any turn, and on an arc tighter than the artwork is
/// high, the band stays whole: every path point is covered.
#[test]
fn corners_and_tight_arcs_stay_covered() {
    let art = Artwork {
        length: 10.0,
        shapes: vec![filled(vec![poly(&[
            (0.0, -1.5),
            (10.0, -1.5),
            (10.0, 1.5),
            (0.0, 1.5),
        ])])],
    };
    let s = style(kind(art), |_| {});
    for deg in (-170..=170).step_by(20) {
        let end = v(10.0, 0.0) + Vec2::from_angle(f64::from(deg).to_radians()) * 12.0;
        let c = Chain {
            segs: vec![
                Seg::Line {
                    a: v(0.0, 0.0),
                    b: v(10.0, 0.0),
                },
                Seg::Line {
                    a: v(10.0, 0.0),
                    b: end,
                },
            ],
            closed: false,
        };
        let a = expanded(&c, &s);
        for i in 1..60 {
            let t = f64::from(i) / 60.0;
            for seg in &c.segs {
                let (p, n) = (seg.at(t), seg.tangent(t).perp());
                for y in [-1.4, 0.0, 1.4] {
                    let q = p + n * y;
                    assert!(inside(&a, q.x, q.y), "{deg} {t} {y}");
                }
            }
        }
    }
    let tight = Chain {
        segs: vec![Seg::Arc {
            center: v(0.0, 0.0),
            radius: 1.0,
            start: 0.0,
            sweep: 5.0,
        }],
        closed: false,
    };
    let a = expanded(&tight, &s);
    for i in 1..50 {
        let d = Vec2::from_angle(0.1 * f64::from(i));
        for r in [0.2, 1.0, 2.4] {
            assert!(inside(&a, d.x * r, d.y * r));
        }
    }
}

/// A stroked wave with a filled diamond: the mesh covers what the outline
/// does, and both stay in the bounds.
#[test]
fn mesh_outline_and_bounds_agree() {
    let art = Artwork {
        length: 20.0,
        shapes: vec![
            ArtShape {
                loops: vec![vec![ArtSeg::Cubic {
                    p0: v(0.0, 0.0),
                    c0: v(7.0, 6.0),
                    c1: v(13.0, -6.0),
                    p1: v(20.0, 0.0),
                }]],
                closed: false,
                width: Some(0.8),
                colour: Some([255, 0, 0]),
            },
            filled(vec![vec![ArtSeg::Arc {
                center: v(10.0, 0.0),
                radius: 2.0,
                start: 0.0,
                sweep: core::f64::consts::TAU,
            }]]),
        ],
    };
    let c = Chain {
        segs: vec![
            Seg::Line {
                a: v(0.0, 0.0),
                b: v(15.0, 0.0),
            },
            Seg::Arc {
                center: v(15.0, 8.0),
                radius: 8.0,
                start: -core::f64::consts::FRAC_PI_2,
                sweep: 2.0,
            },
        ],
        closed: false,
    };
    let s = style(kind(art), |u| u.scale = 1.3);
    let a = expanded(&c, &s);
    let bb = bounds(&c, 1.0, &s).unwrap();
    let mut tris = Vec::new();
    mesh(&c, 1.0, &s, 0.005, &Limits::default(), &mut tris).unwrap();
    let mut wrong = 0;
    let mut covered = 0;
    for i in -60..300 {
        for j in -80..240 {
            let p = v(f64::from(i) * 0.1 + 0.033, f64::from(j) * 0.1 + 0.027);
            let on = a.winding(p) != 0;
            let m = tris.iter().any(|t| {
                let s = [0, 1, 2].map(|k| (t[(k + 1) % 3] - t[k]).cross(p - t[k]));
                s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
            });
            covered += i32::from(on);
            wrong += i32::from(on != m);
            if on {
                assert!(p.x >= bb.min.x && p.x <= bb.max.x && p.y >= bb.min.y && p.y <= bb.max.y);
            }
        }
    }
    assert!(
        covered > 1000 && wrong * 100 < covered,
        "{wrong} of {covered}"
    );
    // Kept colours come apart; tinted ones don't.
    assert_eq!(s.artwork_colours(), [Some([255, 0, 0]), None]);
    let red = expanded(&c, &s.artwork_only(Some([255, 0, 0])));
    let rest = expanded(&c, &s.artwork_only(None));
    assert!(area(&red) > 1.0 && area(&rest) > 1.0);
    assert!(area(&red) + area(&rest) > area(&a));
    let parts = art_parts(&c, &s, 1e-3, &Limits::default())
        .unwrap()
        .unwrap();
    assert_eq!(parts.len(), 2);
    assert!((parts[0].width.unwrap() - 0.8 * 1.3).abs() < 1e-12);
    assert!(!parts[0].paths.is_empty() && parts[1].paths.is_empty());
}

/// Once round a closed path, seam included.
#[test]
fn a_closed_path_is_covered_all_round() {
    let c = Chain {
        segs: vec![Seg::Arc {
            center: v(0.0, 0.0),
            radius: 10.0,
            start: 0.0,
            sweep: core::f64::consts::TAU,
        }],
        closed: true,
    };
    let art = Artwork {
        length: 5.0,
        shapes: vec![filled(vec![poly(&[
            (0.0, -1.0),
            (5.0, -1.0),
            (5.0, 1.0),
            (0.0, 1.0),
        ])])],
    };
    let a = expanded(&c, &style(kind(art), |_| {}));
    let want = core::f64::consts::PI * (121.0 - 81.0);
    assert!((area(&a) - want).abs() < 1e-3, "{}", area(&a));
}

#[test]
fn hostile_artwork_is_refused() {
    let ok = Brush {
        name: "a".into(),
        uid: 0,
        kind: kind(boxy()),
    };
    assert!(ok.validate().is_ok());
    let s = ron::to_string(&ok).unwrap();
    assert_eq!(ron::from_str::<Brush>(&s).unwrap(), ok);
    let bad = |f: &dyn Fn(&mut Artwork)| {
        let mut a = boxy();
        f(&mut a);
        let b = Brush {
            kind: kind(a),
            ..ok.clone()
        };
        assert!(b.validate().is_err());
        // And if it is drawn anyway, it is a plain stroke.
        assert!(!style(b.kind, |_| {}).draws_artwork());
    };
    bad(&|a| a.length = 0.0);
    bad(&|a| a.length = f64::NAN);
    bad(&|a| a.shapes.clear());
    bad(&|a| a.shapes[0].width = Some(-1.0));
    bad(&|a| a.shapes[0].loops = vec![poly(&[(0.0, 0.0), (1.0, 0.0)]); 2000]);
    bad(&|a| {
        a.shapes[0].loops[0][0] = ArtSeg::Line {
            a: v(f64::INFINITY, 0.0),
            b: v(0.0, 0.0),
        };
    });
    bad(&|a| {
        a.shapes[0].loops[0][0] = ArtSeg::Arc {
            center: v(0.0, 0.0),
            radius: -1.0,
            start: 0.0,
            sweep: 1.0,
        };
    });
}
