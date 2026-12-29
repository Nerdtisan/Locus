// SPDX-License-Identifier: AGPL-3.0-or-later
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Shapes inside and across a joined shape, and its **Fill over holes**
//! setting (#870, SPEC §6.3): what is filled and engraved where.

use locus_doc::boolean::{BooleanResult, result_of};
use locus_doc::region_fill::RegionFill;
use locus_doc::{
    Boolean, BooleanId, Command, Document, EngraveMode, EngraveParams, EntityId, Geom, LayerId,
    Operation, Sketcher, regions::regions,
};
use locus_export::{ExportModel, Shape, prepare};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey};

const YELLOW: [u8; 3] = [255, 220, 0];
const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];

fn add_on(s: &mut Sketcher, layer: LayerId, geom: Geom) -> EntityId {
    s.apply(&Command::AddEntity {
        layer,
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

fn point(s: &mut Sketcher, layer: LayerId, x: f64, y: f64) -> EntityId {
    add_on(
        s,
        layer,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    )
}

fn rect(s: &mut Sketcher, layer: LayerId, [x0, y0, x1, y1]: [f64; 4]) {
    let p = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| point(s, layer, x, y));
    for i in 0..4 {
        add_on(
            s,
            layer,
            Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            },
        );
    }
}

/// The circle's centre point.
fn circle(s: &mut Sketcher, layer: LayerId, (x, y): (f64, f64), radius: f64) -> EntityId {
    let center = point(s, layer, x, y);
    add_on(s, layer, Geom::Circle { center, radius });
    center
}

fn face(s: &Sketcher, layer: LayerId, p: (f64, f64)) -> RegionKey {
    regions(s.document())
        .into_iter()
        .filter(|r| {
            result_of(s.document(), &r.key).is_none()
                && locus_doc::regions::layer_of(s.document(), r) == Some(layer)
                && r.contains(Vec2::new(p.0, p.1))
        })
        .min_by(|a, b| a.area().total_cmp(&b.area()))
        .unwrap()
        .key
}

fn fill(s: &mut Sketcher, key: RegionKey, colour: [u8; 3]) {
    s.apply(&Command::SetRegionFill {
        regions: vec![key],
        fill: Some(RegionFill::colour(colour)),
    })
    .unwrap();
}

struct Joined {
    s: Sketcher,
    id: BooleanId,
    layer: LayerId,
}

fn engrave() -> Operation {
    Operation::Engrave(EngraveParams {
        hatch_spacing: 1.0,
        hatch_angle: 0.0,
        mode: EngraveMode::Fill,
        ..Default::default()
    })
}

/// Two overlapping 100 mm squares joined, filled yellow, on a layer doing
/// `operation`.
fn joined(follow: bool, operation: Operation) -> Joined {
    let mut s = Sketcher::new(Document::new());
    let layer = s
        .apply(&Command::AddLayer {
            name: "Art".to_owned(),
            colour: [0, 0, 0],
            operation,
        })
        .unwrap()
        .layers[0];
    rect(&mut s, layer, [0.0, 0.0, 100.0, 100.0]);
    rect(&mut s, layer, [60.0, 60.0, 160.0, 160.0]);
    let both = face(&s, layer, (80.0, 80.0));
    let boolean = Boolean {
        op: BoolOp::Union,
        targets: vec![face(&s, layer, (10.0, 10.0)), both.clone()],
        tools: vec![face(&s, layer, (150.0, 150.0)), both],
        result: Some(BooleanResult {
            style: Default::default(),
            keep_sources: false,
            fill_over: false,
        }),
        follow: None,
        picked: None,
        old_search: false,
    };
    let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
    s.apply(&Command::SetBooleanFollow { id, on: follow })
        .unwrap();
    let key = RegionKey {
        bounds: vec![id.get()],
        index: 0,
    };
    fill(&mut s, key, YELLOW);
    Joined { s, id, layer }
}

fn fill_over(j: &mut Joined, on: bool) {
    let mut result =
        j.s.document()
            .boolean(j.id)
            .unwrap()
            .result
            .clone()
            .unwrap();
    result.fill_over = on;
    j.s.apply(&Command::SetBooleanResult {
        id: j.id,
        result: Some(result),
    })
    .unwrap();
}

fn model(j: &Joined) -> ExportModel {
    prepare(j.s.document(), false).model
}

fn polyline(shape: &Shape) -> Vec<Vec2> {
    let n = 256;
    match shape {
        Shape::Line(l) => vec![l.a, l.b],
        Shape::Circle(c) => (0..=n)
            .map(|i| {
                let a = f64::from(i) / f64::from(n) * std::f64::consts::TAU;
                c.center + Vec2::new(a.cos(), a.sin()) * c.radius
            })
            .collect(),
        Shape::Arc(a) => {
            let c = a.center;
            let from = (a.start - c).y.atan2((a.start - c).x);
            let to = (a.end - c).y.atan2((a.end - c).x);
            let sweep = (to - from).rem_euclid(std::f64::consts::TAU);
            let r = (a.start - c).length();
            (0..=n)
                .map(|i| {
                    let t = from + sweep * f64::from(i) / f64::from(n);
                    c + Vec2::new(t.cos(), t.sin()) * r
                })
                .collect()
        }
        Shape::Cubic(_) => unreachable!("no Béziers here"),
    }
}

/// The colour on top at `p`, by the even-odd rule the writers use.
fn painted(m: &ExportModel, p: (f64, f64)) -> Option<[u8; 3]> {
    let inside = |shape: &Shape| {
        polyline(shape)
            .windows(2)
            .filter(|w| {
                (w[0].y > p.1) != (w[1].y > p.1)
                    && p.0 < w[0].x + (p.1 - w[0].y) / (w[1].y - w[0].y) * (w[1].x - w[0].x)
            })
            .count()
    };
    m.fills
        .iter()
        .rfind(|f| {
            f.paths
                .iter()
                .flat_map(|q| &q.segs)
                .map(|s| inside(&s.shape))
                .sum::<usize>()
                % 2
                == 1
        })
        .map(|f| f.colour)
}

/// How many hatch lines pass through `p`, whose `y` is on the hatch grid.
fn engraved(m: &ExportModel, p: (f64, f64)) -> usize {
    m.layers
        .iter()
        .flat_map(|l| &l.paths)
        .flat_map(|q| &q.segs)
        .filter(|s| match s.shape {
            Shape::Line(l) => {
                (l.a.y - p.1).abs() < 1e-6
                    && (l.b.y - p.1).abs() < 1e-6
                    && l.a.x.min(l.b.x) < p.0
                    && p.0 < l.a.x.max(l.b.x)
            }
            _ => false,
        })
        .count()
}

/// What is on each point of a Draw layer, and how often each is engraved.
fn look(
    follow: bool,
    over: bool,
    draw: impl Fn(&mut Sketcher, LayerId),
    at: &[(f64, f64)],
) -> (Vec<Option<[u8; 3]>>, Vec<usize>) {
    let mut d = joined(follow, Operation::Draw);
    draw(&mut d.s, d.layer);
    fill_over(&mut d, over);
    let colours = at.iter().map(|&p| painted(&model(&d), p)).collect();
    let mut e = joined(follow, engrave());
    draw(&mut e.s, e.layer);
    fill_over(&mut e, over);
    let lines = at.iter().map(|&p| engraved(&model(&e), p)).collect();
    (colours, lines)
}

/// A point of the joined shape away from everything, and one off it.
const BODY: (f64, f64) = (10.0, 80.0);
const OFF: (f64, f64) = (-40.0, 80.0);
const DISC: (f64, f64) = (30.0, 30.0);

fn check(
    what: &str,
    draw: impl Fn(&mut Sketcher, LayerId),
    at: &[(f64, f64)],
    want: impl Fn(bool) -> (Vec<Option<[u8; 3]>>, Vec<usize>),
) {
    let mut wrong = Vec::new();
    for follow in [true, false] {
        for over in [false, true] {
            let got = look(follow, over, &draw, at);
            if got != want(over) {
                wrong.push(format!(
                    "{what}, follow {follow}, over {over}: {got:?}, want {:?}",
                    want(over)
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_shape_drawn_inside_is_left_out_or_covered() {
    check(
        "inside",
        |s, l| {
            circle(s, l, DISC, 10.0);
        },
        &[DISC, BODY, OFF],
        |over| {
            let disc = over.then_some(YELLOW);
            (
                vec![disc, Some(YELLOW), None],
                vec![usize::from(over), 1, 0],
            )
        },
    );
}

#[test]
fn a_shape_inside_keeps_its_own_fill_either_way() {
    check(
        "inside, filled",
        |s, l| {
            circle(s, l, DISC, 10.0);
            let k = face(s, l, DISC);
            fill(s, k, RED);
        },
        &[DISC, BODY],
        |over| (vec![Some(RED), Some(YELLOW)], vec![usize::from(over), 1]),
    );
}

#[test]
fn touching_the_outline_from_inside_is_inside() {
    check(
        "touching",
        |s, l| {
            circle(s, l, (10.0, 30.0), 10.0);
        },
        &[(10.0, 30.0), BODY],
        |over| {
            (
                vec![over.then_some(YELLOW), Some(YELLOW)],
                vec![usize::from(over), 1],
            )
        },
    );
}

#[test]
fn an_unfilled_crossing_shape_is_covered_inside() {
    check(
        "crossing",
        |s, l| {
            circle(s, l, (0.0, 30.0), 10.0);
        },
        &[(5.0, 30.0), (-5.0, 30.0), BODY],
        |_| (vec![Some(YELLOW), None, Some(YELLOW)], vec![1, 1, 1]),
    );
}

#[test]
fn a_filled_shape_dragged_across_shows_its_fill_all_over() {
    check(
        "crossing, filled",
        |s, l| {
            let c = circle(s, l, DISC, 10.0);
            let k = face(s, l, DISC);
            fill(s, k, RED);
            s.apply(&Command::ModifyEntity {
                id: c,
                geom: Geom::Point {
                    pos: Vec2::new(0.0, 30.0),
                },
            })
            .unwrap();
        },
        &[(5.0, 30.0), (-5.0, 30.0), BODY],
        |_| (vec![Some(RED), Some(RED), Some(YELLOW)], vec![1, 1, 1]),
    );
}

#[test]
fn a_hole_in_a_hole_is_empty_with_it() {
    check(
        "nested",
        |s, l| {
            circle(s, l, DISC, 15.0);
            circle(s, l, DISC, 5.0);
        },
        &[DISC, (42.0, 30.0), BODY],
        |over| {
            let inner = over.then_some(YELLOW);
            (
                vec![inner, inner, Some(YELLOW)],
                vec![usize::from(over), usize::from(over), 1],
            )
        },
    );
}

#[test]
fn lines_drawn_across_change_nothing_and_a_crossed_hole_stays_a_hole() {
    check(
        "crossed by lines",
        |s, l| {
            circle(s, l, DISC, 10.0);
            for x in [26.0, 33.0, 47.0] {
                let a = point(s, l, x, -20.0);
                let b = point(s, l, x + 2.0, 180.0);
                add_on(s, l, Geom::Line { start: a, end: b });
            }
        },
        &[(24.0, 30.0), (30.0, 30.0), (38.0, 30.0), BODY],
        |over| {
            let disc = over.then_some(YELLOW);
            let n = usize::from(over);
            (vec![disc, disc, disc, Some(YELLOW)], vec![n, n, n, 1])
        },
    );
}

/// A source filled before the join hides its fill; a shape drawn across it
/// later picks that fill up inside, which is not a fill of its own.
#[test]
fn a_hidden_fill_picked_up_by_a_crossing_shape_does_not_show() {
    for follow in [true, false] {
        for over in [false, true] {
            let mut s = Sketcher::new(Document::new());
            let l = Document::default_layer();
            rect(&mut s, l, [0.0, 0.0, 100.0, 100.0]);
            let square = face(&s, l, DISC);
            fill(&mut s, square.clone(), BLUE);
            let boolean = Boolean {
                op: BoolOp::Union,
                targets: vec![square],
                tools: Vec::new(),
                result: Some(BooleanResult {
                    style: Default::default(),
                    keep_sources: false,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            };
            let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
            s.apply(&Command::SetBooleanFollow { id, on: follow })
                .unwrap();
            let key = RegionKey {
                bounds: vec![id.get()],
                index: 0,
            };
            fill(&mut s, key, YELLOW);
            circle(&mut s, l, (0.0, 30.0), 10.0);
            let mut j = Joined { s, id, layer: l };
            fill_over(&mut j, over);
            let m = model(&j);
            assert_eq!(painted(&m, (5.0, 30.0)), Some(YELLOW), "{follow} {over}");
            assert_eq!(painted(&m, (-5.0, 30.0)), None, "{follow} {over}");
        }
    }
}

/// A joined shape, and a hole in it, act as an ordinary area does on linked
/// layers: **Cut by** and **Layers interact** change neither its fill nor its
/// engraving, **Knocked out by** takes the other layer's area from both.
#[test]
fn linked_layers_treat_a_joined_shape_and_its_hole_as_ordinary_areas() {
    for link in ["cut by", "interact", "knock out"] {
        for follow in [true, false] {
            for over in [false, true] {
                let at = [DISC, (30.0, 26.0), BODY, (30.0, 50.0)];
                let mut got = Vec::new();
                for operation in [Operation::Draw, engrave()] {
                    let mut j = joined(follow, operation);
                    circle(&mut j.s, j.layer, DISC, 10.0);
                    let other =
                        j.s.apply(&Command::AddLayer {
                            name: "Other".to_owned(),
                            colour: [0, 0, 0],
                            operation: Operation::Draw,
                        })
                        .unwrap()
                        .layers[0];
                    // Across the hole's upper half and beyond it.
                    rect(&mut j.s, other, [-20.0, 28.0, 80.0, 60.0]);
                    let only = |on: bool| if on { vec![other] } else { Vec::new() };
                    j.s.apply(&Command::SetLayerRegions {
                        id: j.layer,
                        links: locus_doc::layer_links::RegionLinks {
                            cut_by: only(link == "cut by"),
                            knockout_by: only(link == "knock out"),
                        },
                    })
                    .unwrap();
                    if link == "interact" {
                        j.s.apply(&Command::SetLayersInteract { on: true }).unwrap();
                    }
                    fill_over(&mut j, over);
                    let m = model(&j);
                    got.push(at.map(|p| {
                        if matches!(operation, Operation::Draw) {
                            usize::from(painted(&m, p).is_some())
                        } else {
                            engraved(&m, p)
                        }
                    }));
                }
                let knocked = link == "knock out";
                let disc = usize::from(over && !knocked);
                let low = usize::from(over);
                let body = 1;
                let above = usize::from(!knocked);
                let want = [disc, low, body, above];
                assert_eq!(got, [want, want], "{link}, follow {follow}, over {over}");
            }
        }
    }
}

/// A fill of its own outside the joined shape shows all over it, even when
/// the part inside had picked up a hidden source's fill.
#[test]
fn a_crossing_shapes_own_fill_beats_one_picked_up_from_a_hidden_source() {
    for follow in [true, false] {
        let mut s = Sketcher::new(Document::new());
        let l = Document::default_layer();
        rect(&mut s, l, [0.0, 0.0, 100.0, 100.0]);
        let square = face(&s, l, DISC);
        fill(&mut s, square.clone(), BLUE);
        let boolean = Boolean {
            op: BoolOp::Union,
            targets: vec![square],
            tools: Vec::new(),
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        s.apply(&Command::SetBooleanFollow { id, on: follow })
            .unwrap();
        let key = RegionKey {
            bounds: vec![id.get()],
            index: 0,
        };
        fill(&mut s, key, YELLOW);
        let c = circle(&mut s, l, (-40.0, 30.0), 10.0);
        let k = face(&s, l, (-40.0, 30.0));
        fill(&mut s, k, RED);
        s.apply(&Command::ModifyEntity {
            id: c,
            geom: Geom::Point {
                pos: Vec2::new(0.0, 30.0),
            },
        })
        .unwrap();
        let m = model(&Joined { s, id, layer: l });
        assert_eq!(painted(&m, (-5.0, 30.0)), Some(RED), "{follow}");
        assert_eq!(painted(&m, (5.0, 30.0)), Some(RED), "{follow}");
        assert_eq!(painted(&m, (50.0, 50.0)), Some(YELLOW), "{follow}");
    }
}

/// The four quarters of a circle centred on an inside corner of the joined
/// shape, where the two squares' sides cross: three inside it, one outside.
const CORNER: (f64, f64) = (100.0, 60.0);
const OUTSIDE_QUARTER: (f64, f64) = (104.0, 56.0);
const INSIDE_QUARTERS: [(f64, f64); 3] = [(96.0, 56.0), (96.0, 64.0), (104.0, 64.0)];
const QUARTERS: [(f64, f64); 4] = [
    OUTSIDE_QUARTER,
    INSIDE_QUARTERS[0],
    INSIDE_QUARTERS[1],
    INSIDE_QUARTERS[2],
];

/// The face a click at `p` takes on the canvas: the smallest there that
/// isn't hidden under a result.
fn clicked(s: &Sketcher, p: (f64, f64)) -> RegionKey {
    let replaced = locus_doc::boolean::replaced(s.document(), s.regions());
    s.regions()
        .iter()
        .filter(|r| r.contains(Vec2::new(p.0, p.1)))
        .min_by(|a, b| {
            let under = |r: &locus_region::Region| replaced.hides(&r.key);
            under(a)
                .cmp(&under(b))
                .then(a.area().abs().total_cmp(&b.area().abs()))
        })
        .unwrap()
        .key
        .clone()
}

/// The four quarters' colours, on the canvas and in the export.
/// One point's colour on the canvas and in the export.
type Seen = (Option<[u8; 3]>, Option<[u8; 3]>);

fn quarters(j: &Joined) -> [Seen; 4] {
    let replaced = locus_doc::boolean::replaced(j.s.document(), j.s.regions());
    let m = model(j);
    QUARTERS.map(|p| {
        let key = clicked(&j.s, p);
        let i = j.s.regions().iter().position(|r| r.key == key).unwrap();
        let canvas = j.s.region_fills()[i].as_ref().and_then(RegionFill::painted);
        assert!(!replaced.regions.contains(&key), "{p:?} is hidden");
        (canvas, painted(&m, p))
    })
}

const ALL_RED: [Seen; 4] = [(Some(RED), Some(RED)); 4];
/// The piece outside the squares red, and nothing else.
const OUTSIDE_RED: [Seen; 4] = [
    (Some(RED), Some(RED)),
    (None, Some(YELLOW)),
    (None, Some(YELLOW)),
    (None, Some(YELLOW)),
];
/// The piece inside red: the three quarters the hidden lines part.
const INSIDE_RED: [Seen; 4] = [
    (None, None),
    (Some(RED), Some(RED)),
    (Some(RED), Some(RED)),
    (Some(RED), Some(RED)),
];

#[test]
fn a_circle_on_an_inside_corner_is_two_pieces() {
    let mut wrong = Vec::new();
    for follow in [true, false] {
        for over in [false, true] {
            // Filled inside, then dragged there.
            let mut j = joined(follow, Operation::Draw);
            let c = circle(&mut j.s, j.layer, DISC, 10.0);
            let k = clicked(&j.s, DISC);
            fill(&mut j.s, k, RED);
            fill_over(&mut j, over);
            j.s.begin_drag(c).unwrap();
            j.s.drag_to(Vec2::new(CORNER.0, CORNER.1)).unwrap();
            j.s.end_drag().unwrap();
            let got = quarters(&j);
            if got != ALL_RED {
                wrong.push(format!("drag, follow {follow}, over {over}: {got:?}"));
            }
            j.s.undo().unwrap();
            assert_eq!(painted(&model(&j), DISC), Some(RED), "undo {follow} {over}");
            j.s.redo().unwrap();
            if quarters(&j) != ALL_RED {
                wrong.push(format!("redo, follow {follow}, over {over}"));
            }
            // Drawn across, a click colours the piece it lands on.
            for at in QUARTERS {
                let mut j = joined(follow, Operation::Draw);
                fill_over(&mut j, over);
                circle(&mut j.s, j.layer, CORNER, 10.0);
                let k = clicked(&j.s, at);
                fill(&mut j.s, k, RED);
                let got = quarters(&j);
                let want = if at == OUTSIDE_QUARTER {
                    OUTSIDE_RED
                } else {
                    INSIDE_RED
                };
                if got != want {
                    wrong.push(format!(
                        "click {at:?}, follow {follow}, over {over}: {got:?}"
                    ));
                }
                // One step back takes all of it off, and leaves the yellow.
                j.s.undo().unwrap();
                let m = model(&j);
                assert_eq!(painted(&m, OUTSIDE_QUARTER), None, "{at:?}");
                for p in INSIDE_QUARTERS {
                    assert_eq!(painted(&m, p), Some(YELLOW), "{at:?} {p:?}");
                }
                assert_eq!(painted(&m, BODY), Some(YELLOW));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The same when the squares had fills of their own before the join, which
/// their pieces under the circle still carry.
#[test]
fn hidden_source_fills_dont_show_through_a_circle() {
    for follow in [true, false] {
        let mut s = Sketcher::new(Document::new());
        let l = Document::default_layer();
        rect(&mut s, l, [0.0, 0.0, 100.0, 100.0]);
        rect(&mut s, l, [60.0, 60.0, 160.0, 160.0]);
        for p in [(10.0, 10.0), (150.0, 150.0), (80.0, 80.0)] {
            let k = face(&s, l, p);
            fill(&mut s, k, BLUE);
        }
        let both = face(&s, l, (80.0, 80.0));
        let boolean = Boolean {
            op: BoolOp::Union,
            targets: vec![face(&s, l, (10.0, 10.0)), both.clone()],
            tools: vec![face(&s, l, (150.0, 150.0)), both],
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        s.apply(&Command::SetBooleanFollow { id, on: follow })
            .unwrap();
        fill(
            &mut s,
            RegionKey {
                bounds: vec![id.get()],
                index: 0,
            },
            YELLOW,
        );
        circle(&mut s, l, CORNER, 10.0);
        let k = clicked(&s, OUTSIDE_QUARTER);
        fill(&mut s, k, RED);
        assert_eq!(
            quarters(&Joined { s, id, layer: l }),
            OUTSIDE_RED,
            "{follow}"
        );
    }
}

/// A square hole flush against the outline, whose edge there runs on past it:
/// every millimetre of line is exported once.
#[test]
fn a_hole_flush_with_the_outline_leaves_no_line_out_or_doubled() {
    for (a, b) in [
        ([0.0, 0.0, 30.0, 30.0], [20.0, 20.0, 30.0, 30.0]),
        ([0.0, 10.0, 30.0, 40.0], [20.0, 20.0, 30.0, 30.0]),
    ] {
        let mut s = Sketcher::new(Document::new());
        let l = Document::default_layer();
        rect(&mut s, l, a);
        rect(&mut s, l, b);
        let inside = |r: [f64; 4]| face(&s, l, (r[0] + 5.0, r[1] + 5.0));
        let boolean = Boolean {
            op: BoolOp::Subtract,
            targets: vec![inside(a), inside(b)],
            tools: vec![inside(b)],
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        s.apply(&Command::SetBooleanFollow { id, on: true })
            .unwrap();
        rect(&mut s, l, [10.0, 20.0, 20.0, 30.0]);
        // Lengths along y = 20 and y = 30, a millimetre at a time.
        let m = model(&Joined { s, id, layer: l });
        for y in [20.0, 30.0] {
            for i in 10..30 {
                let p = Vec2::new(f64::from(i) + 0.5, y);
                let times = m
                    .layers
                    .iter()
                    .flat_map(|l| &l.paths)
                    .flat_map(|path| &path.segs)
                    .filter(|seg| {
                        let (u, v) = (seg.start(), seg.end());
                        u.y == y && v.y == y && u.x.min(v.x) <= p.x && p.x <= u.x.max(v.x)
                    })
                    .count();
                // Once: the hole's own sides, and the notch's beside it. The
                // corner notch leaves no outline above it.
                let none = y == a[3] && i >= 20;
                assert_eq!(times, usize::from(!none), "{a:?} at {p:?}");
            }
        }
    }
}

/// A circle drawn across what a Subtract took away, which had a fill before
/// the join, shows none of it: it has no fill of its own.
#[test]
fn a_hidden_fill_never_surfaces_on_a_circle_without_one() {
    for follow in [true, false] {
        let mut s = Sketcher::new(Document::new());
        let l = Document::default_layer();
        rect(&mut s, l, [0.0, 0.0, 100.0, 100.0]);
        rect(&mut s, l, [60.0, 60.0, 160.0, 160.0]);
        for p in [(150.0, 150.0), (80.0, 80.0)] {
            let k = face(&s, l, p);
            fill(&mut s, k, BLUE);
        }
        let both = face(&s, l, (80.0, 80.0));
        let boolean = Boolean {
            op: BoolOp::Subtract,
            targets: vec![face(&s, l, (10.0, 10.0)), both.clone()],
            tools: vec![face(&s, l, (150.0, 150.0)), both],
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let id = s.apply(&Command::AddBoolean { boolean }).unwrap().booleans[0];
        s.apply(&Command::SetBooleanFollow { id, on: follow })
            .unwrap();
        // Half on the joined shape, half on what was taken away.
        circle(&mut s, l, (60.0, 80.0), 10.0);
        let j = Joined { s, id, layer: l };
        let m = model(&j);
        for p in [(54.0, 76.0), (54.0, 84.0), (66.0, 76.0), (66.0, 84.0)] {
            assert_eq!(painted(&m, p), None, "{follow} {p:?}");
            let shown = j.s.regions().iter().enumerate().filter(|(_, r)| {
                r.contains(Vec2::new(p.0, p.1))
                    && !locus_doc::boolean::replaced(j.s.document(), j.s.regions())
                        .regions
                        .contains(&r.key)
            });
            for (i, _) in shown {
                let fill = j.s.region_fills()[i].as_ref();
                assert_eq!(fill.and_then(RegionFill::painted), None, "{follow} {p:?}");
            }
        }
    }
}

/// The outlines of every layer, all but the hatch (which is at 45°), in no
/// particular order or direction: the order stage sequences them round the
/// hatch.
fn outlines_of(m: &ExportModel) -> Vec<Vec<String>> {
    m.layers
        .iter()
        .map(|l| {
            let mut lines: Vec<String> = l
                .paths
                .iter()
                .flat_map(|q| &q.segs)
                .filter_map(|s| {
                    let (a, b) = (s.start(), s.end());
                    let upright_or_level = (a.x - b.x).abs() < 1e-6 || (a.y - b.y).abs() < 1e-6;
                    let mut ends = [format!("{a:?}"), format!("{b:?}")];
                    ends.sort();
                    upright_or_level.then(|| ends.join(" "))
                })
                .collect();
            lines.sort();
            lines
        })
        .collect()
}

/// A box on a 10 mm grid, so that sides often run along one another.
fn grid_box() -> impl proptest::strategy::Strategy<Value = [f64; 4]> {
    use proptest::prelude::*;
    (0..6, 0..6, 1..4, 1..4)
        .prop_map(|(x, y, w, h)| [x, y, x + w, y + h].map(|v| f64::from(v) * 10.0))
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

    /// Neither a fill nor ticking **Fill over holes** changes an outline on any layer,
    /// with the hole picked with the shape or drawn later, filled or not.
    #[test]
    fn the_box_never_changes_an_outline(
        a in grid_box(), b in grid_box(), c in grid_box(), d in grid_box(),
        op in 0usize..3, layer in 0usize..4,
        first in proptest::bool::ANY, follow in proptest::bool::ANY,
        filled in proptest::bool::ANY,
    ) {
        let op = [BoolOp::Union, BoolOp::Subtract, BoolOp::Intersect][op];
        let operation = [
            Operation::Cut(Default::default()),
            Operation::Draw,
            Operation::Score,
            Operation::Engrave(EngraveParams {
                hatch_spacing: 1.0,
                hatch_angle: 45.0,
                mode: EngraveMode::LineFill,
                ..Default::default()
            }),
        ][layer]
            ;
        proptest::prop_assume!(a != b);
        let mut s = Sketcher::new(Document::new());
        let l = s
            .apply(&Command::AddLayer { name: "Art".to_owned(), colour: [0, 0, 0], operation })
            .unwrap()
            .layers[0];
        rect(&mut s, l, a);
        rect(&mut s, l, b);
        if first {
            rect(&mut s, l, c);
        }
        let inside = |s: &Sketcher, [x0, y0, x1, y1]: [f64; 4]| -> Vec<RegionKey> {
            s.regions()
                .iter()
                .filter(|r| {
                    locus_doc::region_fill::interior_point(r)
                        .is_some_and(|p| p.x > x0 && p.x < x1 && p.y > y0 && p.y < y1)
                })
                .map(|r| r.key.clone())
                .collect()
        };
        let boolean = Boolean {
            op,
            targets: inside(&s, a),
            tools: inside(&s, b),
            result: Some(BooleanResult {
                style: Default::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        };
        let Ok(applied) = s.apply(&Command::AddBoolean { boolean }) else {
            return Ok(());
        };
        let id = applied.booleans[0];
        if s.apply(&Command::SetBooleanFollow { id, on: follow }).is_err() {
            return Ok(());
        }
        if !first {
            rect(&mut s, l, c);
        }
        rect(&mut s, l, d);
        let mut j = Joined { s, id, layer: l };
        let unfilled = outlines_of(&model(&j));
        if filled {
            for key in inside(&j.s, c) {
                if result_of(j.s.document(), &key).is_none() {
                    fill(&mut j.s, key, RED);
                }
            }
        }
        let off = outlines_of(&model(&j));
        // Nor does a fill: what is cut is the same filled or not.
        proptest::prop_assert_eq!(&off, &unfilled);
        fill_over(&mut j, true);
        proptest::prop_assert_eq!(outlines_of(&model(&j)), off);
    }
}

/// The outline of [`joined`]'s two squares, as one.
const UNION: [(f64, f64); 8] = [
    (0.0, 0.0),
    (100.0, 0.0),
    (100.0, 60.0),
    (160.0, 60.0),
    (160.0, 160.0),
    (60.0, 160.0),
    (60.0, 100.0),
    (0.0, 100.0),
];

fn off_line(p: Vec2, a: Vec2, b: Vec2) -> f64 {
    let d = b - a;
    let t = ((p - a).dot(d) / d.dot(d).max(1e-12)).clamp(0.0, 1.0);
    p.distance(a.lerp(b, t))
}

/// What is wrong with the lines of `m`, where they should be the outline of
/// the joined squares and the circle, each once: a line twice, one missing or
/// one that shouldn't be there.
fn lines_wrong(m: &ExportModel, circle: (Vec2, f64)) -> Option<String> {
    let twice = locus_export::validate::validate(m)
        .issues
        .iter()
        .filter(|i| i.message.contains("double cut"))
        .count();
    if twice > 0 {
        return Some(format!("{twice} lines twice"));
    }
    let drawn: Vec<(Vec2, Vec2)> = m
        .layers
        .iter()
        .flat_map(|l| &l.paths)
        .flat_map(|q| &q.segs)
        .flat_map(|s| {
            let line = polyline(&s.shape);
            line.windows(2).map(|w| (w[0], w[1])).collect::<Vec<_>>()
        })
        .collect();
    let outline: Vec<(Vec2, Vec2)> = (0..UNION.len())
        .map(|i| {
            let (a, b) = (UNION[i], UNION[(i + 1) % UNION.len()]);
            (Vec2::new(a.0, a.1), Vec2::new(b.0, b.1))
        })
        .collect();
    let (centre, r) = circle;
    let round = |i: u32| {
        let a = f64::from(i) / 180.0 * std::f64::consts::PI;
        centre + Vec2::new(a.cos(), a.sin()) * r
    };
    let near = |p: Vec2, of: &[(Vec2, Vec2)]| of.iter().any(|&(a, b)| off_line(p, a, b) < 0.05);
    let along = |(a, b): (Vec2, Vec2)| {
        let n = (a.distance(b)).ceil() as u32 + 1;
        (0..n).map(move |i| a.lerp(b, (f64::from(i) + 0.5) / f64::from(n)))
    };
    if let Some(p) = outline
        .iter()
        .flat_map(|&e| along(e))
        .chain((0..360).map(round))
        .find(|&p| !near(p, &drawn))
    {
        return Some(format!("no line at {p:?}"));
    }
    drawn
        .iter()
        .flat_map(|&e| along(e))
        .find(|&p| !near(p, &outline) && (p.distance(centre) - r).abs() > 0.05)
        .map(|p| format!("a line at {p:?}"))
}

/// Where the circle of radius `r` at `centre` is not all red, or red spills
/// out of it, on the canvas and in the export.
fn red_wrong(j: &Joined, (centre, r): (Vec2, f64)) -> Option<String> {
    let m = model(j);
    for i in 0..8 {
        let a = (f64::from(i) + 0.4) / 4.0 * std::f64::consts::PI;
        for (share, red) in [(0.3, true), (0.85, true), (1.2, false)] {
            let p = centre + Vec2::new(a.cos(), a.sin()) * (r * share);
            let seen = painted(&m, (p.x, p.y));
            if (seen == Some(RED)) != red {
                return Some(format!("export {seen:?} at {p:?}"));
            }
            if !red {
                continue;
            }
            let key = clicked(&j.s, (p.x, p.y));
            let n = j.s.regions().iter().position(|g| g.key == key).unwrap();
            let canvas = j.s.region_fills()[n].as_ref().and_then(RegionFill::painted);
            if canvas != Some(RED) {
                return Some(format!("canvas {canvas:?} at {p:?}"));
            }
        }
    }
    None
}

/// Colour every piece of a circle red, a click at a time.
fn redden(j: &mut Joined, (centre, r): (Vec2, f64)) {
    for i in 0..8 {
        let a = (f64::from(i) + 0.4) / 4.0 * std::f64::consts::PI;
        for share in [0.3, 0.85] {
            let p = centre + Vec2::new(a.cos(), a.sin()) * (r * share);
            let key = clicked(&j.s, (p.x, p.y));
            fill(&mut j.s, key, RED);
        }
    }
}

fn drag(j: &mut Joined, point: EntityId, to: (f64, f64)) {
    j.s.begin_drag(point).unwrap();
    j.s.drag_to(Vec2::new(to.0, to.1)).unwrap();
    j.s.end_drag().unwrap();
}

fn follow(j: &mut Joined, on: bool) {
    j.s.apply(&Command::SetBooleanFollow { id: j.id, on })
        .unwrap();
}

/// Where circles go: corners, crossings of a side, inside and outside.
const PLACES: [(f64, f64); 10] = [
    (60.0, 100.0),
    (100.0, 60.0),
    (0.0, 0.0),
    (0.0, 50.0),
    (100.0, 30.0),
    (60.0, 130.0),
    (80.0, 80.0),
    (30.0, 30.0),
    (-50.0, 50.0),
    (130.0, 30.0),
];

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]

    /// A circle on a corner or across a side of a joined shape, drawn there
    /// or dragged there, filled on any piece: no line twice, none missing,
    /// and its fill all over it, whatever **Follow shapes** and **Fill over
    /// holes** are then set to.
    #[test]
    fn a_circle_keeps_its_lines_and_its_fill(
        from in 0usize..10, via in proptest::option::of(0usize..10),
        to in proptest::option::of(0usize..10), r in 0usize..3,
        filled in proptest::bool::weighted(0.8),
        fill_last in proptest::bool::ANY,
        off_first in proptest::bool::ANY, off_after in proptest::bool::ANY,
        back_on in proptest::bool::ANY, over in proptest::bool::ANY,
    ) {
        let r = [7.5, 12.5, 25.0][r];
        let mut j = joined(!off_first, Operation::Draw);
        let mut at = PLACES[from];
        let c = circle(&mut j.s, j.layer, at, r);
        let click = |j: &mut Joined, at: (f64, f64)| redden(j, (Vec2::new(at.0, at.1), r));
        if filled && !fill_last {
            click(&mut j, at);
        }
        for stop in [via, to].into_iter().flatten() {
            at = PLACES[stop];
            drag(&mut j, c, at);
        }
        if filled && fill_last {
            // Off the circle, the click would fill the joined shape.
            click(&mut j, at);
        }
        if off_after && !off_first {
            follow(&mut j, false);
        }
        if back_on && (off_after || off_first) {
            follow(&mut j, true);
        }
        fill_over(&mut j, over);
        // A drag that changes which lines cross a shape can drop the fill
        // from some or all of it, joined or not (#515): filled before one,
        // only a circle that still has it on every piece is judged.
        let dragged = via.is_some() || to.is_some();
        let filled = filled
            && (fill_last
                || !dragged
                || j.s.regions()
                    .iter()
                    .filter(|g| {
                        locus_doc::region_fill::interior_point(g)
                            .is_some_and(|p| p.distance(Vec2::new(at.0, at.1)) < r)
                    })
                    .all(|g| {
                        let n = j.s.regions().iter().position(|x| x.key == g.key).unwrap();
                        j.s.region_fills()[n].as_ref().and_then(RegionFill::painted) == Some(RED)
                    }));
        let disc = (Vec2::new(at.0, at.1), r);
        proptest::prop_assert_eq!(lines_wrong(&model(&j), disc), None);
        if filled {
            proptest::prop_assert_eq!(red_wrong(&j, disc), None);
        }
        // Another edit works the sources out again.
        circle(&mut j.s, j.layer, (300.0, 300.0), 5.0);
        if filled {
            proptest::prop_assert_eq!(red_wrong(&j, disc), None);
        }
    }
}

fn point_at(s: &Sketcher, p: (f64, f64)) -> EntityId {
    s.document()
        .entities()
        .iter()
        .find(|(id, _)| {
            s.document()
                .point_pos(*id)
                .is_some_and(|at| at.distance(Vec2::new(p.0, p.1)) < 1e-6)
        })
        .map(|(id, _)| id)
        .unwrap()
}

/// The owner's drawing: a square's side dragged onto the other's, so the two
/// run along one another at the corner the circle is on.
#[test]
fn a_circle_where_two_sides_run_together_writes_no_line_twice() {
    for on in [true, false] {
        let mut j = joined(on, Operation::Draw);
        for y in [0.0, 100.0] {
            let p = point_at(&j.s, (0.0, y));
            drag(&mut j, p, (60.0, y));
        }
        circle(&mut j.s, j.layer, (60.0, 100.0), 10.0);
        redden(&mut j, (Vec2::new(60.0, 100.0), 10.0));
        let twice = locus_export::validate::validate(&model(&j))
            .issues
            .iter()
            .filter(|i| i.message.contains("double cut"))
            .count();
        assert_eq!(twice, 0, "follow {on}");
        assert_eq!(red_wrong(&j, (Vec2::new(60.0, 100.0), 10.0)), None);
    }
}

/// A circle left on a side that then moves away stays itself: its inner half
/// was a source, and the whole circle must not take that half's place.
#[test]
fn a_circle_left_behind_by_a_side_is_not_joined() {
    for off_first in [true, false] {
        let mut j = joined(!off_first, Operation::Draw);
        let c = circle(&mut j.s, j.layer, DISC, 10.0);
        let k = clicked(&j.s, DISC);
        fill(&mut j.s, k, RED);
        if !off_first {
            follow(&mut j, false);
        }
        drag(&mut j, c, (0.2, 50.0));
        for y in [0.0, 100.0] {
            let p = point_at(&j.s, (0.0, y));
            drag(&mut j, p, (60.0, y));
        }
        assert_eq!(
            red_wrong(&j, (Vec2::new(0.2, 50.0), 10.0)),
            None,
            "off first {off_first}"
        );
    }
}

/// Turning **Follow shapes** off and on again takes in no circle drawn since:
/// followed, it would no longer be cut. And one that hidden lines split takes
/// its fill all over.
#[test]
fn following_again_leaves_a_circle_its_line_and_its_fill() {
    for from in [(80.0, 80.0), (60.0, 100.0)] {
        let mut j = joined(true, Operation::Draw);
        let c = circle(&mut j.s, j.layer, from, 25.0);
        drag(&mut j, c, (80.0, 80.0));
        let disc = (Vec2::new(80.0, 80.0), 25.0);
        follow(&mut j, false);
        follow(&mut j, true);
        assert_eq!(lines_wrong(&model(&j), disc), None, "{from:?}");
        let k = clicked(&j.s, (90.0, 90.0));
        fill(&mut j.s, k, RED);
        assert_eq!(red_wrong(&j, disc), None, "{from:?}");
    }
}
