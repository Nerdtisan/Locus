// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end tests and the S5 benchmark (ADR 0019 decision 8).

use super::*;

/// An RGBA image drawn by `ink(x, y)` -> grey level.
fn image(w: u32, h: u32, ink: impl Fn(f64, f64) -> u8) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let g = ink(f64::from(x) + 0.5, f64::from(y) + 0.5);
            v.extend([g, g, g, 255]);
        }
    }
    v
}

fn run(w: u32, h: u32, rgba: &[u8], mode: Mode) -> Result<Traced, TraceError> {
    let params = Params {
        mode,
        ..Params::default()
    };
    trace(
        w,
        h,
        rgba,
        &params,
        &Limits::default(),
        &mut Budget::new(u64::MAX),
    )
}

#[test]
fn a_black_square_on_white_traces_to_its_four_edges() {
    let img = image(60, 60, |x, y| {
        if (10.0..50.0).contains(&x) && (10.0..50.0).contains(&y) {
            0
        } else {
            255
        }
    });
    let t = run(60, 60, &img, Mode::Threshold { level: None }).unwrap();
    assert_eq!(t.groups.len(), 1);
    assert_eq!(t.groups[0].paths.len(), 1);
    assert_eq!(t.segments(), 4);
}

#[test]
fn blank_and_bad_images_never_panic() {
    let white = image(20, 20, |_, _| 255);
    let t = run(20, 20, &white, Mode::Threshold { level: Some(128) }).unwrap();
    assert_eq!(t.segments(), 0);
    assert_eq!(
        run(20, 20, &white[..7], Mode::Threshold { level: None }),
        Err(TraceError::BadImage)
    );
    assert_eq!(
        run(0, 0, &[], Mode::Centreline { level: None }),
        Err(TraceError::BadImage)
    );
    // Every mode on noise stays in bounds.
    let noise = image(64, 64, |x, y| ((x * 7.0 + y * 13.0) as u32 % 251) as u8);
    for mode in [
        Mode::Threshold { level: None },
        Mode::Edges { level: None },
        Mode::Colours { count: 3 },
        Mode::Centreline { level: None },
    ] {
        assert!(run(64, 64, &noise, mode).is_ok(), "{mode:?}");
    }
}

#[test]
fn colours_trace_each_colour_as_its_own_group() {
    let mut img = Vec::new();
    for y in 0..40u32 {
        for x in 0..60u32 {
            let c: [u8; 3] = if x < 20 {
                [220, 30, 30]
            } else if x < 40 {
                [30, 30, 220]
            } else {
                [255, 255, 255]
            };
            let _ = y;
            img.extend([c[0], c[1], c[2], 255]);
        }
    }
    let t = run(60, 40, &img, Mode::Colours { count: 3 }).unwrap();
    assert_eq!(t.groups.len(), 3);
    assert!(
        t.groups
            .iter()
            .any(|g| g.colour[0] > 200 && g.colour[2] < 60)
    );
}

#[test]
fn the_limits_hold() {
    let img = image(200, 200, |x, y| {
        if ((x as u32 / 3) + (y as u32 / 3)).is_multiple_of(2) {
            0
        } else {
            255
        }
    });
    let params = Params {
        speckle: 0,
        ..Params::default()
    };
    let tight = Limits {
        max_segments: 10,
        ..Limits::default()
    };
    assert!(matches!(
        trace(200, 200, &img, &params, &tight, &mut Budget::new(u64::MAX)),
        Err(TraceError::TooMany { .. })
    ));
    assert_eq!(
        trace(
            200,
            200,
            &img,
            &params,
            &Limits::default(),
            &mut Budget::new(1_000)
        ),
        Err(TraceError::Budget)
    );
    let mut asked = 0;
    let mut cancel = || {
        asked += 1;
        true
    };
    assert_eq!(
        trace(
            200,
            200,
            &img,
            &params,
            &Limits::default(),
            &mut Budget::new(u64::MAX).with_cancel(&mut cancel)
        ),
        Err(TraceError::Cancelled)
    );
}

#[test]
fn downsampled_traces_come_back_at_source_scale() {
    let img = image(400, 400, |x, y| {
        if (x - 200.0).hypot(y - 200.0) < 120.0 {
            0
        } else {
            255
        }
    });
    let limits = Limits {
        max_pixels: 20_000,
        ..Limits::default()
    };
    let t = trace(
        400,
        400,
        &img,
        &Params::default(),
        &limits,
        &mut Budget::new(u64::MAX),
    )
    .unwrap();
    assert!(t.factor > 1);
    for s in &t.groups[0].paths[0].segments {
        let r = s.at(0.0).distance(Vec2::new(200.0, 200.0));
        assert!((r - 120.0).abs() < 2.0 * t.factor as f64, "r = {r}");
    }
}

// ── Spike S5: benchmark (run with --ignored --nocapture) ────────────────

/// The four S5 fixtures at 2000 × 2000 (4 MP), drawn procedurally so the
/// repo carries no image files: a logo, scanned line art, a photo-like
/// gradient with noise, and a handwritten-style signature.
fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    let n = 2000u32;
    let s = f64::from(n);
    let logo = image(n, n, |x, y| {
        let (u, v) = (x / s, y / s);
        let ring = ((u - 0.5).hypot(v - 0.5) - 0.3).abs() < 0.04;
        let bar = (0.3..0.7).contains(&u) && (0.47..0.53).contains(&v);
        let tri = v > 0.7 && v < 0.85 && (u - 0.5).abs() < (v - 0.7);
        if ring || bar || tri { 0 } else { 255 }
    });
    let line_art = image(n, n, |x, y| {
        let (u, v) = (x / s, y / s);
        let mut ink = false;
        for k in 0..12 {
            let r = 0.05 + 0.035 * f64::from(k);
            ink |= ((u - 0.5).hypot(v - 0.5) - r).abs() < 0.002;
        }
        ink |= ((u - v).abs() < 0.002) || ((u + v - 1.0).abs() < 0.002);
        // Scan grain.
        let grain = ((x * 12.9898 + y * 78.233).sin() * 43_758.545)
            .fract()
            .abs()
            < 0.03;
        if ink ^ grain { 20 } else { 235 }
    });
    let photo = image(n, n, |x, y| {
        let (u, v) = (x / s, y / s);
        let base = 128.0 + 100.0 * ((u * 9.0).sin() * (v * 7.0).cos());
        let noise = ((x * 3.1 + y * 7.7).sin() * 10_000.0).fract() * 30.0;
        (base + noise).clamp(0.0, 255.0) as u8
    });
    let signature = image(n, n, |x, y| {
        let (u, v) = (x / s, y / s);
        let curve = 0.5 + 0.15 * (u * 18.0).sin() * (1.0 - (u - 0.5).abs() * 1.6);
        if (0.1..0.9).contains(&u) && (v - curve).abs() < 0.006 {
            0
        } else {
            255
        }
    });
    vec![
        ("logo", logo),
        ("line art", line_art),
        ("photo", photo),
        ("signature", signature),
    ]
}

/// Largest distance from the source boundary to the traced curves, pixels:
/// every 4th lattice boundary point to the nearest piece of the curves,
/// each curve cut into pieces of at most 4 px.
fn deviation(t: &Traced, paths: &[LatticePath]) -> f64 {
    const CELL: f64 = 8.0;
    let mut pieces: Vec<(Vec2, Vec2)> = Vec::new();
    for s in t
        .groups
        .iter()
        .flat_map(|g| &g.paths)
        .flat_map(|p| &p.segments)
    {
        let len = s.at(0.0).distance(s.at(0.5)) + s.at(0.5).distance(s.at(1.0));
        let n = ((len / 4.0).ceil() as usize).clamp(1, 4096);
        for k in 0..n {
            pieces.push((s.at(k as f64 / n as f64), s.at((k + 1) as f64 / n as f64)));
        }
    }
    let mut grid: std::collections::HashMap<(i64, i64), Vec<usize>> =
        std::collections::HashMap::new();
    for (i, (a, b)) in pieces.iter().enumerate() {
        let m = a.lerp(*b, 0.5);
        grid.entry(((m.x / CELL).floor() as i64, (m.y / CELL).floor() as i64))
            .or_default()
            .push(i);
    }
    let dist = |q: Vec2, (a, b): (Vec2, Vec2)| {
        let e = b - a;
        let l2 = e.length_sq();
        let t = if l2 > 0.0 {
            ((q - a).dot(e) / l2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        q.distance(a + e * t)
    };
    let mut worst = 0.0_f64;
    for path in paths {
        for &(x, y) in path.points.iter().step_by(4) {
            let q = Vec2::new(x as f64, y as f64);
            let (cx, cy) = ((q.x / CELL).floor() as i64, (q.y / CELL).floor() as i64);
            let mut best = f64::INFINITY;
            for r in 1..=8 {
                for dx in -r..=r {
                    for dy in -r..=r {
                        for i in grid.get(&(cx + dx, cy + dy)).into_iter().flatten() {
                            best = best.min(dist(q, pieces[*i]));
                        }
                    }
                }
                if best <= (r as f64 - 1.0) * CELL {
                    break;
                }
            }
            if best.is_finite() {
                worst = worst.max(best);
            }
        }
    }
    worst
}

#[test]
#[ignore = "S5 benchmark: cargo test -p locus-trace --release -- --ignored --nocapture"]
fn s5_benchmark() {
    let n = 2000u32;
    for (name, img) in fixtures() {
        for (label, mode) in [
            ("threshold", Mode::Threshold { level: None }),
            ("centreline", Mode::Centreline { level: None }),
        ] {
            let params = Params {
                mode,
                ..Params::default()
            };
            let mut budget = Budget::new(u64::MAX);
            let t0 = std::time::Instant::now();
            let result = trace(n, n, &img, &params, &Limits::default(), &mut budget);
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            let steps = u64::MAX - budget.left();
            match result {
                Ok(t) => {
                    let nodes: usize = t
                        .groups
                        .iter()
                        .flat_map(|g| &g.paths)
                        .map(|p| p.segments.len() + usize::from(!p.closed))
                        .sum();
                    let dev = if matches!(mode, Mode::Threshold { .. }) {
                        let lum: Vec<u8> = img.chunks(4).map(|c| c[0]).collect();
                        let b = bitmap::threshold(n as usize, n as usize, &lum, otsu(&lum));
                        let paths = decompose(&b, 4, &mut Budget::new(u64::MAX)).unwrap();
                        format!("{:.2}", deviation(&t, &paths))
                    } else {
                        "n/a".to_owned()
                    };
                    println!(
                        "S5 | {name:<9} | {label:<10} | {:>7} segments | {nodes:>7} nodes | max dev {dev:>5} px | {ms:>8.0} ms | {steps:>11} steps",
                        t.segments()
                    );
                }
                Err(e) => {
                    println!("S5 | {name:<9} | {label:<10} | {e} | {ms:.0} ms | {steps} steps")
                }
            }
        }
    }
}

/// #858: choosing colours, and the outer edge.
mod choosing {
    use super::*;

    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const RED: [u8; 4] = [220, 20, 20, 255];
    const BLUE: [u8; 4] = [20, 20, 220, 255];
    const CLEAR: [u8; 4] = [0, 0, 0, 0];

    fn image(f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        (0..60)
            .flat_map(|y| (0..60).map(move |x| (x, y)))
            .flat_map(|(x, y)| f(x, y))
            .collect()
    }

    fn inside(x: u32, y: u32, from: u32, to: u32) -> bool {
        (from..to).contains(&x) && (from..to).contains(&y)
    }

    /// White page, a red square with a white square in its middle.
    fn ring(x: u32, y: u32) -> [u8; 4] {
        if inside(x, y, 10, 50) && !inside(x, y, 20, 40) {
            RED
        } else {
            WHITE
        }
    }

    /// Red and blue blocks side by side on white.
    fn touching(x: u32, y: u32) -> [u8; 4] {
        match (inside(x, y, 10, 50), x < 30) {
            (true, true) => RED,
            (true, false) => BLUE,
            _ => WHITE,
        }
    }

    fn palette(rgba: &[u8], count: u8) -> Palette {
        find_colours(
            60,
            60,
            rgba,
            count,
            &Picking::default(),
            Filters::default(),
            &Limits::default(),
            &mut Budget::new(u64::MAX),
        )
        .unwrap()
    }

    fn traced(p: &Palette, off: Option<u16>, outer: Option<Outer>) -> Traced {
        let params = Params {
            mode: Mode::Colours { count: 3 },
            off,
            outer,
            ..Params::default()
        };
        trace_palette(p, &params, &Limits::default(), &mut Budget::new(u64::MAX)).unwrap()
    }

    fn bit(p: &Palette, rgb: [u8; 4]) -> u16 {
        let near = |c: [u8; 3]| (0..3).all(|i| c[i].abs_diff(rgb[i]) < 10);
        1 << p.found().iter().find(|f| near(f.colour)).unwrap().number
    }

    #[test]
    fn the_white_page_starts_left_out_and_nothing_else_does() {
        let p = palette(&image(touching), 3);
        assert_eq!(p.found().len(), 3);
        assert_eq!(p.background(), bit(&p, WHITE));
        assert_eq!(traced(&p, None, None).groups.len(), 2);
        // White in the middle of a red page is not the background.
        let p = palette(
            &image(|x, y| if inside(x, y, 20, 40) { WHITE } else { RED }),
            2,
        );
        assert_eq!(p.background(), 0);
    }

    #[test]
    fn an_unticked_colour_adds_nothing_and_the_others_stay_as_they_were() {
        let p = palette(&image(touching), 3);
        let all = traced(&p, Some(0), None);
        let without = traced(&p, Some(bit(&p, RED)), None);
        assert_eq!(without.groups.len(), all.groups.len() - 1);
        for g in &without.groups {
            assert!(all.groups.contains(g), "{:?}", g.colour);
        }
        assert!(traced(&p, Some(u16::MAX), None).groups.is_empty());
    }

    #[test]
    fn finding_first_traces_an_opaque_picture_as_before() {
        let rgba = image(touching);
        let params = Params {
            mode: Mode::Colours { count: 3 },
            ..Params::default()
        };
        let before = trace(
            60,
            60,
            &rgba,
            &params,
            &Limits::default(),
            &mut Budget::new(u64::MAX),
        )
        .unwrap();
        assert_eq!(traced(&palette(&rgba, 3), Some(0), None), before);
    }

    #[test]
    fn white_inside_a_shape_can_be_ticked_back() {
        let p = palette(&image(ring), 2);
        let red_only = traced(&p, None, None);
        assert_eq!(red_only.groups.len(), 1);
        assert_eq!(red_only.groups[0].paths.len(), 2, "outside and hole");
        assert_eq!(traced(&p, Some(0), None).groups.len(), 2);
    }

    #[test]
    fn the_outer_edge_of_a_ring_is_one_path() {
        let p = palette(&image(ring), 2);
        for outer in [Outer::Each, Outer::Around] {
            let t = traced(&p, None, Some(outer));
            assert_eq!(t.groups.len(), 1, "{outer:?}");
            assert_eq!(t.groups[0].paths.len(), 1, "{outer:?}");
        }
        // And in a one-colour mode.
        let params = Params {
            outer: Some(Outer::Each),
            ..Params::default()
        };
        let t = trace(
            60,
            60,
            &image(ring),
            &params,
            &Limits::default(),
            &mut Budget::new(u64::MAX),
        )
        .unwrap();
        assert_eq!(t.groups[0].paths.len(), 1);
    }

    #[test]
    fn touching_colours_have_one_edge_around_and_one_each() {
        let p = palette(&image(touching), 3);
        let each = traced(&p, None, Some(Outer::Each));
        assert_eq!(each.groups.len(), 2);
        assert!(each.groups.iter().all(|g| g.paths.len() == 1));
        let around = traced(&p, None, Some(Outer::Around));
        assert_eq!(around.groups.len(), 1);
        assert_eq!(around.groups[0].colour, [0, 0, 0]);
        assert_eq!(around.groups[0].paths.len(), 1);
    }

    #[test]
    fn see_through_pixels_are_no_colour() {
        let p = palette(
            &image(|x, y| if inside(x, y, 10, 50) { RED } else { CLEAR }),
            2,
        );
        assert!(
            p.found().iter().all(|f| f.colour[1] < 100),
            "{:?}",
            p.found()
        );
        assert_eq!(p.background(), 0);
        assert_eq!(traced(&p, None, None).segments(), 4);
        let empty = palette(&image(|_, _| CLEAR), 4);
        assert!(empty.found().is_empty());
        assert!(traced(&empty, None, Some(Outer::Around)).groups.is_empty());
    }

    #[test]
    fn the_search_and_the_outlines_keep_to_the_budget_and_stop_when_told() {
        let rgba = image(ring);
        let off = Filters::default();
        let limits = Limits::default();
        let short = find_colours(
            60,
            60,
            &rgba,
            2,
            &Picking::default(),
            off,
            &limits,
            &mut Budget::new(100),
        );
        assert_eq!(short.unwrap_err(), TraceError::Budget);
        let p = palette(&rgba, 2);
        let params = Params {
            mode: Mode::Colours { count: 2 },
            outer: Some(Outer::Around),
            ..Params::default()
        };
        let short = trace_palette(&p, &params, &Limits::default(), &mut Budget::new(100));
        assert_eq!(short.unwrap_err(), TraceError::Budget);
    }

    fn asked(rgba: &[u8], count: u8, picking: &Picking<'_>, filters: Filters) -> Palette {
        find_colours(
            60,
            60,
            rgba,
            count,
            picking,
            filters,
            &Limits::default(),
            &mut Budget::new(u64::MAX),
        )
        .unwrap()
    }

    /// `count` colours in all, the picked ones among them.
    fn with_picked(rgba: &[u8], count: u8, picked: &[[u8; 3]]) -> Palette {
        let picking = Picking {
            colours: picked,
            rest: Rest::Fill,
            only: false,
        };
        asked(rgba, count, &picking, Filters::default())
    }

    const YELLOW: [u8; 4] = [240, 210, 40, 255];
    const GREEN: [u8; 4] = [30, 160, 60, 255];

    /// Blue, red and yellow blocks on white, and a small green dot in the
    /// blue one.
    fn five(x: u32, y: u32) -> [u8; 4] {
        let block = |x0: u32, y0: u32| (x0..x0 + 22).contains(&x) && (y0..y0 + 22).contains(&y);
        if (12..16).contains(&x) && (12..16).contains(&y) {
            GREEN
        } else if block(4, 4) {
            BLUE
        } else if block(34, 4) {
            RED
        } else if block(4, 34) {
            YELLOW
        } else {
            WHITE
        }
    }

    fn only(rgba: &[u8], count: u8, picked: &[[u8; 3]], filters: Filters) -> Traced {
        let picking = Picking {
            colours: picked,
            rest: Rest::Add,
            only: true,
        };
        traced(&asked(rgba, count, &picking, filters), None, None)
    }

    /// Least and most x and y of every point of `group`.
    fn extent(group: &Group) -> [f64; 4] {
        let mut e = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for s in group.paths.iter().flat_map(|p| &p.segments) {
            let ends = match *s {
                Seg::Line(a, b) => [a, b],
                Seg::Cubic(a, _, _, b) => [a, b],
            };
            for p in ends {
                e = [e[0].min(p.x), e[1].min(p.y), e[2].max(p.x), e[3].max(p.y)];
            }
        }
        e
    }

    #[test]
    fn a_pick_that_is_not_listed_adds_one_and_moves_no_other_colour() {
        let rgba = image(five);
        let before: Vec<[u8; 3]> = palette(&rgba, 4).found().iter().map(|f| f.colour).collect();
        assert!(!before.contains(&rgb(GREEN)), "{before:?}");
        let picking = Picking {
            colours: &[rgb(GREEN)],
            ..Picking::default()
        };
        let p = asked(&rgba, 4, &picking, Filters::default());
        assert_eq!(p.rest(), before);
        assert_eq!(p.found().len(), 5);
        assert_eq!(p.merged(), 0);
        // Held, the same again.
        let held = Picking {
            rest: Rest::Held(p.rest()),
            ..picking
        };
        assert_eq!(
            colours(&asked(&rgba, 9, &held, Filters::default())),
            colours(&p)
        );
    }

    #[test]
    fn a_pick_that_is_listed_leaves_the_number() {
        let rgba = image(touching);
        let picking = Picking {
            colours: &[rgb(RED)],
            ..Picking::default()
        };
        let p = asked(&rgba, 3, &picking, Filters::default());
        assert_eq!(p.merged(), 1);
        assert_eq!(p.found().len(), 3);
    }

    #[test]
    fn at_sixteen_a_pick_takes_the_place_of_the_nearest() {
        let held: Vec<[u8; 3]> = (0..16).map(|i| [i * 16, 0, 0]).collect();
        let picking = Picking {
            colours: &[[81, 30, 0]],
            rest: Rest::Held(&held),
            only: false,
        };
        let p = asked(&image(touching), 16, &picking, Filters::default());
        assert_eq!(p.dropped(), Some([80, 0, 0]));
        assert_eq!(p.found().len(), 16);
    }

    #[test]
    fn only_the_picked_colours_leaves_out_all_else() {
        let rgba = image(five);
        for count in [2, 4, 9] {
            let t = only(&rgba, count, &[rgb(GREEN)], Filters::default());
            assert_eq!(t.groups.len(), 1, "{count}");
            assert_eq!(t.groups[0].paths.len(), 1, "{count}");
            let e = extent(&t.groups[0]);
            assert!((e[2] - e[0] - 4.0).abs() < 1.5, "{e:?}");
        }
        let t = only(&rgba, 2, &[rgb(RED), rgb(YELLOW)], Filters::default());
        assert_eq!(t.groups.len(), 2);
        assert!(t.groups.iter().all(|g| g.paths.len() == 1));
    }

    #[test]
    fn a_grainy_picture_keeps_the_picked_area_whole() {
        for grain in [4u32, 10, 18, 28] {
            // The same every run: scattered, not random.
            let rgba = image(|x, y| {
                let c = five(x, y);
                let n = |k: u32| {
                    let h = (x * 374_761 + y * 668_265 + k * 2_246_822).wrapping_mul(2_654_435_761);
                    i32::try_from((h >> 16) % (2 * grain + 1)).unwrap() - grain as i32
                };
                let v = |k: usize| (i32::from(c[k]) + n(k as u32)).clamp(0, 255) as u8;
                [v(0), v(1), v(2), c[3]]
            });
            for count in [2, 4] {
                let t = only(&rgba, count, &[rgb(RED)], Filters::default());
                assert_eq!(t.groups.len(), 1, "grain {grain}, {count}");
                assert_eq!(t.groups[0].paths.len(), 1, "grain {grain}, {count}");
                let e = extent(&t.groups[0]);
                assert!((e[2] - e[0] - 22.0).abs() < 2.0, "grain {grain}: {e:?}");
            }
        }
    }

    #[test]
    fn of_two_close_blues_only_the_picked_one_is_traced() {
        const PALE: [u8; 4] = [50, 90, 230, 255];
        let rgba = image(|x, y| match (inside(x, y, 10, 50), x < 30) {
            (true, true) => BLUE,
            (true, false) => PALE,
            _ => WHITE,
        });
        for count in [2, 3, 6] {
            let t = only(&rgba, count, &[rgb(BLUE)], Filters::default());
            let e = extent(&t.groups[0]);
            assert!((e[2] - e[0] - 20.0).abs() < 1.5, "{count}: {e:?}");
        }
    }

    #[test]
    fn a_soft_edge_is_where_it_is_with_every_colour_traced() {
        let rgba = image(five);
        for radius in [1, 2, 3] {
            let soft = Filters {
                low: Some(radius),
                ..Filters::default()
            };
            let all = traced(&asked(&rgba, 5, &Picking::default(), soft), None, None);
            for pick in [RED, BLUE, YELLOW] {
                let one = only(&rgba, 2, &[rgb(pick)], soft);
                let near = |c: [u8; 3]| (0..3).all(|i| c[i].abs_diff(pick[i]) < 30);
                let want = extent(all.groups.iter().find(|g| near(g.colour)).unwrap());
                let got = extent(&one.groups[0]);
                for i in 0..4 {
                    assert!(
                        (got[i] - want[i]).abs() <= 1.0,
                        "radius {radius}, {pick:?}: {got:?} not {want:?}"
                    );
                }
            }
        }
    }

    fn colours(p: &Palette) -> Vec<([u8; 3], bool)> {
        p.found().iter().map(|f| (f.colour, f.picked)).collect()
    }

    fn rgb(c: [u8; 4]) -> [u8; 3] {
        [c[0], c[1], c[2]]
    }

    #[test]
    fn picked_colours_come_first_and_count_towards_the_number() {
        let rgba = image(touching);
        // A colour that isn't in the picture stays as it was typed.
        let typed = [200, 40, 40];
        let p = with_picked(&rgba, 3, &[typed]);
        assert_eq!(colours(&p)[0], (typed, true));
        let found: Vec<[u8; 3]> = p.found()[1..].iter().map(|f| f.colour).collect();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.contains(&rgb(WHITE)) && found.contains(&rgb(BLUE)));
        // The red goes to the picked colour, its nearest.
        assert_eq!(traced(&p, None, None).groups.len(), 2, "white is off");
    }

    #[test]
    fn as_many_as_were_picked_trace_with_only_those() {
        let rgba = image(touching);
        let picked = [rgb(RED), rgb(BLUE)];
        let p = with_picked(&rgba, 2, &picked);
        assert_eq!(colours(&p), [(rgb(RED), true), (rgb(BLUE), true)]);
        // A picked colour is never taken for the background.
        assert_eq!(p.background(), 0);
        let one = with_picked(&rgba, 1, &[rgb(WHITE)]);
        assert_eq!(colours(&one), [(rgb(WHITE), true)]);
        assert_eq!(one.background(), 0);
        assert_eq!(traced(&one, None, None).segments(), 4, "the whole page");
    }

    #[test]
    fn a_small_detail_automatic_finding_misses_is_kept_once_picked() {
        // A dot of 9 pixels in 3600: too small to be found.
        let rgba = image(|x, y| {
            if (2..5).contains(&x) && (2..5).contains(&y) {
                GREEN
            } else {
                touching(x, y)
            }
        });
        assert!(!colours(&palette(&rgba, 4)).contains(&(rgb(GREEN), false)));
        let p = with_picked(&rgba, 4, &[rgb(GREEN)]);
        assert_eq!(colours(&p)[0], (rgb(GREEN), true));
        assert_eq!(p.found().len(), 4);
    }

    #[test]
    fn the_picked_list_takes_sixteen_and_each_colour_once() {
        let mut p = crate::Picked::default();
        for i in 0..16 {
            assert!(p.add([i * 15, 0, 0]));
        }
        assert!(p.add([2, 1, 0]), "all but the first: there already");
        assert_eq!(p.as_slice().len(), 16);
        assert!(!p.add([0, 200, 0]), "no room");
        p.remove(0);
        p.remove(99);
        assert_eq!(p.as_slice().len(), 15);
        assert_eq!(p.as_slice()[0], [15, 0, 0]);
        let mut a = crate::Picked::default();
        a.add([9, 9, 9]);
        a.remove(0);
        assert_eq!(a, crate::Picked::default());
    }

    #[test]
    fn a_sample_is_the_middle_of_the_five_by_five_inside_the_picture() {
        // Black on the left of x = 10, white from there, a red speck, and a
        // see-through bottom half.
        let rgba = image(|x, y| match (x, y) {
            (_, 30..) => CLEAR,
            (20, 20) => RED,
            (..10, _) => [0, 0, 0, 255],
            _ => WHITE,
        });
        let s = crate::Sampler::new(
            60,
            60,
            &rgba,
            Filters::default(),
            &Limits::default(),
            &mut Budget::new(u64::MAX),
        )
        .unwrap();
        assert_eq!(s.at(20.5, 20.5), Some([255; 3]), "no speck");
        assert_eq!(s.at(10.5, 5.5), Some([255; 3]), "no mixed colour");
        assert_eq!(s.at(9.5, 5.5), Some([0; 3]));
        assert_eq!(s.at(0.0, 0.0), Some([0; 3]), "the corner");
        assert_eq!(
            s.at(40.5, 29.5),
            Some([255; 3]),
            "see-through doesn't count"
        );
        assert_eq!(s.at(40.5, 30.5), None, "a see-through spot");
        assert_eq!(s.at(-0.5, 5.0), None);
        assert_eq!(s.at(60.0, 5.0), None);
    }

    /// A low pass takes noise out, and a high pass finds a square on paper
    /// that gets darker across the picture.
    #[test]
    fn filters_clean_the_picture_before_it_is_traced() {
        let run = |rgba: &[u8], filters: Filters| {
            let params = Params {
                speckle: 0,
                filters,
                ..Params::default()
            };
            let limits = Limits::default();
            let mut budget = Budget::new(u64::MAX);
            trace(60, 60, rgba, &params, &limits, &mut budget).unwrap()
        };
        // Single dark dots, scattered over the white page.
        let noisy = image(|x, y| {
            if inside(x, y, 20, 40) || (x % 9 == 4 && y % 9 == 4 && !inside(x, y, 15, 45)) {
                [0, 0, 0, 255]
            } else {
                WHITE
            }
        });
        let low = Filters {
            low: Some(3),
            high: None,
        };
        assert!(run(&noisy, Filters::default()).groups[0].paths.len() > 10);
        assert_eq!(run(&noisy, low).groups[0].paths.len(), 1);
        // Paper from light to dark: one level takes the dark side for ink.
        let shaded = image(|x, y| {
            let paper = 240 - (x * 3) as u8;
            let v = if inside(x, y, 6, 14) {
                paper - 60
            } else {
                paper
            };
            [v, v, v, 255]
        });
        let high = Filters {
            low: None,
            high: Some(12),
        };
        let span = |t: &Traced| {
            t.groups[0]
                .paths
                .iter()
                .flat_map(|p| &p.segments)
                .map(|s| s.at(0.0).x)
                .fold(0.0, f64::max)
        };
        assert!(span(&run(&shaded, Filters::default())) > 40.0);
        let found = run(&shaded, high);
        assert_eq!(found.groups[0].paths.len(), 1);
        assert!(span(&found) < 16.0, "{}", span(&found));
    }
}
