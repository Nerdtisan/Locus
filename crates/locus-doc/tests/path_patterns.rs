// SPDX-License-Identifier: AGPL-3.0-or-later

//! Patterns on a path (#629, SPEC §6.2.1).
#![allow(clippy::unwrap_used)]

use locus_doc::recipe::{RecipeKind, Rotation, Spread};
use locus_doc::{Command, DocError, Document, EntityId, Geom, RecipeId, Sketcher};
use locus_geom::Vec2;

fn v(x: f64, y: f64) -> Vec2 {
    Vec2::new(x, y)
}

fn add(sk: &mut Sketcher, geom: Geom) -> EntityId {
    sk.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

fn point(sk: &mut Sketcher, p: Vec2) -> EntityId {
    add(sk, Geom::Point { pos: p })
}

fn line(sk: &mut Sketcher, a: Vec2, b: Vec2) -> EntityId {
    let (start, end) = (point(sk, a), point(sk, b));
    add(sk, Geom::Line { start, end })
}

fn circle(sk: &mut Sketcher, c: Vec2, radius: f64) -> EntityId {
    let center = point(sk, c);
    add(sk, Geom::Circle { center, radius })
}

/// Lines joined end to end through `at`.
fn chain(sk: &mut Sketcher, at: &[Vec2], closed: bool) -> Vec<EntityId> {
    let pts: Vec<EntityId> = at.iter().map(|p| point(sk, *p)).collect();
    let n = if closed { pts.len() } else { pts.len() - 1 };
    (0..n)
        .map(|i| {
            let (start, end) = (pts[i], pts[(i + 1) % pts.len()]);
            add(sk, Geom::Line { start, end })
        })
        .collect()
}

struct P {
    spread: Spread,
    start: &'static str,
    end: &'static str,
    offset: &'static str,
    rotation: Rotation,
    flip: bool,
}

fn count(n: &str) -> P {
    P {
        spread: Spread::Count(n.to_owned()),
        start: "0",
        end: "0",
        offset: "0",
        rotation: Rotation::Along,
        flip: false,
    }
}

fn every(mm: &str) -> P {
    P {
        spread: Spread::Spacing(mm.to_owned()),
        ..count("1")
    }
}

fn kind(curves: &[EntityId], p: &P) -> RecipeKind {
    RecipeKind::AlongPath {
        curves: curves.to_vec(),
        spread: p.spread.clone(),
        start: p.start.to_owned(),
        end: p.end.to_owned(),
        offset: p.offset.to_owned(),
        rotation: p.rotation,
        flip: p.flip,
        reverse: false,
    }
}

fn pattern(
    sk: &mut Sketcher,
    curves: &[EntityId],
    sources: &[EntityId],
    p: &P,
) -> Result<RecipeId, DocError> {
    Ok(sk
        .apply(&Command::AddRecipe {
            kind: kind(curves, p),
            sources: sources.to_vec(),
        })?
        .recipes[0])
}

/// Where the copies of a one-circle pattern have their centres.
fn centres(sk: &Sketcher, id: RecipeId) -> Vec<Vec2> {
    let doc = sk.document();
    let r = doc.recipe(id).unwrap();
    r.instances()
        .filter_map(|e| Some(doc.circle(e)?.center))
        .collect()
}

fn assert_at(got: &[Vec2], want: &[(f64, f64)]) {
    assert_eq!(got.len(), want.len(), "{got:?}");
    for (g, w) in got.iter().zip(want) {
        assert!(g.distance(v(w.0, w.1)) < 0.05, "{got:?} is not {want:?}");
    }
}

/// A 100 mm path along x and a small circle well away from it.
fn setup() -> (Sketcher, EntityId, EntityId) {
    let mut sk = Sketcher::new(Document::new());
    let path = line(&mut sk, v(0.0, 0.0), v(100.0, 0.0));
    let src = circle(&mut sk, v(-50.0, 80.0), 3.0);
    (sk, path, src)
}

#[test]
fn a_count_is_spread_from_end_to_end() {
    let (mut sk, path, src) = setup();
    let id = pattern(&mut sk, &[path], &[src], &count("5")).unwrap();
    assert_at(
        &centres(&sk, id),
        &[
            (0.0, 0.0),
            (25.0, 0.0),
            (50.0, 0.0),
            (75.0, 0.0),
            (100.0, 0.0),
        ],
    );
}

#[test]
fn start_and_end_come_in_from_the_ends() {
    let (mut sk, path, src) = setup();
    let p = P {
        start: "10",
        end: "30",
        ..count("3")
    };
    let id = pattern(&mut sk, &[path], &[src], &p).unwrap();
    assert_at(&centres(&sk, id), &[(10.0, 0.0), (40.0, 0.0), (70.0, 0.0)]);
}

#[test]
fn spacing_fits_as_many_as_there_is_room_for() {
    let (mut sk, path, src) = setup();
    let id = pattern(&mut sk, &[path], &[src], &every("40")).unwrap();
    assert_at(&centres(&sk, id), &[(0.0, 0.0), (40.0, 0.0), (80.0, 0.0)]);
}

#[test]
fn a_path_shorter_than_the_spacing_gets_one_copy() {
    let mut sk = Sketcher::new(Document::new());
    let path = line(&mut sk, v(0.0, 0.0), v(0.5, 0.0));
    let src = circle(&mut sk, v(-50.0, 80.0), 3.0);
    let id = pattern(&mut sk, &[path], &[src], &every("40")).unwrap();
    assert_at(&centres(&sk, id), &[(0.0, 0.0)]);
}

#[test]
fn offset_is_to_the_left_and_flip_travels_the_other_way() {
    let (mut sk, path, src) = setup();
    let p = P {
        offset: "7",
        start: "10",
        end: "40",
        ..count("2")
    };
    let id = pattern(&mut sk, &[path], &[src], &p).unwrap();
    assert_at(&centres(&sk, id), &[(10.0, 7.0), (60.0, 7.0)]);
    let p = P { flip: true, ..p };
    sk.apply(&Command::EditRecipe {
        id,
        kind: kind(&[path], &p),
    })
    .unwrap();
    assert_at(&centres(&sk, id), &[(90.0, -7.0), (40.0, -7.0)]);
}

/// The automatic left-to-right reversal and the user's flip are stored
/// apart, and travel is the two together.
#[test]
fn flip_is_relative_to_the_stored_reversal() {
    let (mut sk, path, src) = setup();
    let p = P {
        start: "10",
        end: "40",
        ..count("2")
    };
    let id = pattern(&mut sk, &[path], &[src], &p).unwrap();
    for (flip, reverse, first) in [(false, true, 90.0), (true, true, 10.0)] {
        let mut k = kind(&[path], &p);
        if let RecipeKind::AlongPath {
            flip: f,
            reverse: r,
            ..
        } = &mut k
        {
            (*f, *r) = (flip, reverse);
        }
        sk.apply(&Command::EditRecipe { id, kind: k }).unwrap();
        assert!((centres(&sk, id)[0].x - first).abs() < 0.05);
        let text = locus_doc::file::save(sk.document()).unwrap();
        assert!(text.contains("reverse: true"), "{text}");
        assert_eq!(&locus_doc::file::load(&text).unwrap(), sk.document());
    }
}

#[test]
fn a_closed_path_is_spread_all_round_and_start_moves_the_first() {
    let mut sk = Sketcher::new(Document::new());
    let square = chain(
        &mut sk,
        &[v(0.0, 0.0), v(0.0, 100.0), v(100.0, 100.0), v(100.0, 0.0)],
        true,
    );
    let src = circle(&mut sk, v(-200.0, 80.0), 3.0);
    let id = pattern(&mut sk, &square, &[src], &count("4")).unwrap();
    let got = centres(&sk, id);
    assert_eq!(got.len(), 4);
    for i in 0..4 {
        assert!(
            (got[i].distance(got[(i + 1) % 4]) - 100.0).abs() < 0.05,
            "{got:?}"
        );
    }
    // Spacing that divides the way round doesn't double up on the first.
    sk.apply(&Command::EditRecipe {
        id,
        kind: kind(&square, &every("100")),
    })
    .unwrap();
    assert_eq!(centres(&sk, id).len(), 4);
    let first = centres(&sk, id)[0];
    let p = P {
        start: "450",
        ..count("4")
    };
    sk.apply(&Command::EditRecipe {
        id,
        kind: kind(&square, &p),
    })
    .unwrap();
    assert!((centres(&sk, id)[0].distance(first) - 50.0).abs() < 0.05);
}

#[test]
fn copies_turn_with_the_path_or_keep_upright() {
    let mut sk = Sketcher::new(Document::new());
    // Along x, then up.
    let path = chain(
        &mut sk,
        &[v(0.0, 0.0), v(100.0, 0.0), v(100.0, 100.0)],
        false,
    );
    let src = line(&mut sk, v(-60.0, 80.0), v(-40.0, 80.0));
    for rotation in [Rotation::Along, Rotation::FromStart, Rotation::Upright] {
        let turn = rotation != Rotation::Upright;
        let p = P {
            start: "50",
            end: "50",
            rotation,
            ..count("2")
        };
        let id = pattern(&mut sk, &path, &[src], &p).unwrap();
        let doc = sk.document();
        let spans: Vec<Vec2> = doc
            .recipe(id)
            .unwrap()
            .instances()
            .filter_map(|e| doc.line(e).map(|l| l.b - l.a))
            .collect();
        assert_eq!(spans.len(), 2);
        let upright = spans.iter().all(|d| d.y.abs() < 1e-6);
        let one_turned = spans.iter().filter(|d| d.x.abs() < 1e-6).count() == 1;
        assert!(if turn { one_turned } else { upright }, "{turn}: {spans:?}");
        sk.undo().unwrap();
    }
}

/// Each copy lies along the path at its own point, whatever the path's
/// direction at its start, and Flip direction doesn't turn them over.
#[test]
fn a_turned_copy_lies_along_the_path_at_its_own_point() {
    let mut sk = Sketcher::new(Document::new());
    // Up, then along x.
    let path = chain(
        &mut sk,
        &[v(0.0, 0.0), v(0.0, 100.0), v(100.0, 100.0)],
        false,
    );
    let src = line(&mut sk, v(-260.0, 380.0), v(-240.0, 380.0));
    for flip in [false, true] {
        let p = P {
            start: "50",
            end: "50",
            flip,
            ..count("2")
        };
        let id = pattern(&mut sk, &path, &[src], &p).unwrap();
        let doc = sk.document();
        let lines: Vec<(Vec2, Vec2)> = doc
            .recipe(id)
            .unwrap()
            .instances()
            .filter_map(|e| doc.line(e).map(|l| ((l.a + l.b) * 0.5, l.b - l.a)))
            .collect();
        assert_eq!(lines.len(), 2);
        for (mid, span) in lines {
            let want = if mid.y > 99.0 {
                v(20.0, 0.0)
            } else {
                v(0.0, 20.0)
            };
            assert!(span.distance(want) < 0.05, "{flip}: {mid:?} {span:?}");
        }
        sk.undo().unwrap();
    }
}

/// On the same path, Turn from start keeps the first copy at the sources'
/// own angle and turns the next from there; Upright turns neither.
#[test]
fn from_start_and_upright_measure_from_the_sources_angle() {
    let mut sk = Sketcher::new(Document::new());
    let path = chain(
        &mut sk,
        &[v(0.0, 0.0), v(0.0, 100.0), v(100.0, 100.0)],
        false,
    );
    let src = line(&mut sk, v(-260.0, 380.0), v(-240.0, 380.0));
    for (rotation, top) in [
        (Rotation::FromStart, v(0.0, -20.0)),
        (Rotation::Upright, v(20.0, 0.0)),
    ] {
        let p = P {
            start: "50",
            end: "50",
            rotation,
            ..count("2")
        };
        let id = pattern(&mut sk, &path, &[src], &p).unwrap();
        let doc = sk.document();
        let lines: Vec<(Vec2, Vec2)> = doc
            .recipe(id)
            .unwrap()
            .instances()
            .filter_map(|e| doc.line(e).map(|l| ((l.a + l.b) * 0.5, l.b - l.a)))
            .collect();
        assert_eq!(lines.len(), 2);
        for (mid, span) in lines {
            let want = if mid.y > 99.0 { top } else { v(20.0, 0.0) };
            assert!(span.distance(want) < 0.05, "{rotation:?}: {mid:?} {span:?}");
        }
        sk.undo().unwrap();
    }
}

#[test]
fn an_object_already_on_the_start_gets_no_copy_on_top_of_it() {
    let mut sk = Sketcher::new(Document::new());
    let path = line(&mut sk, v(0.0, 0.0), v(100.0, 0.0));
    let src = circle(&mut sk, v(0.0, 0.0), 3.0);
    let id = pattern(&mut sk, &[path], &[src], &count("3")).unwrap();
    assert_at(&centres(&sk, id), &[(50.0, 0.0), (100.0, 0.0)]);
}

#[test]
fn a_path_that_crosses_itself_is_followed() {
    let mut sk = Sketcher::new(Document::new());
    let path = chain(
        &mut sk,
        &[v(0.0, 0.0), v(100.0, 100.0), v(100.0, 0.0), v(0.0, 100.0)],
        false,
    );
    let src = circle(&mut sk, v(-200.0, 80.0), 3.0);
    let id = pattern(&mut sk, &path, &[src], &count("7")).unwrap();
    assert_eq!(centres(&sk, id).len(), 7);
}

#[test]
fn editing_the_path_and_the_object_moves_the_copies() {
    let (mut sk, path, src) = setup();
    let id = pattern(&mut sk, &[path], &[src], &count("3")).unwrap();
    let Geom::Line { end, .. } = sk.document().entity(path).unwrap().geom else {
        panic!()
    };
    sk.apply(&Command::ModifyEntity {
        id: end,
        geom: Geom::Point { pos: v(0.0, 60.0) },
    })
    .unwrap();
    assert_at(&centres(&sk, id), &[(0.0, 0.0), (0.0, 30.0), (0.0, 60.0)]);
    let Geom::Circle { center, .. } = sk.document().entity(src).unwrap().geom else {
        panic!()
    };
    sk.apply(&Command::ModifyEntity {
        id: src,
        geom: Geom::Circle {
            center,
            radius: 9.0,
        },
    })
    .unwrap();
    let doc = sk.document();
    let radii: Vec<f64> = doc
        .recipe(id)
        .unwrap()
        .instances()
        .filter_map(|e| Some(doc.circle(e)?.radius))
        .collect();
    assert_eq!(radii, [9.0; 3]);
}

#[test]
fn changing_the_count_down_and_up_keeps_the_copies_ids() {
    let (mut sk, path, src) = setup();
    let id = pattern(&mut sk, &[path], &[src], &count("5")).unwrap();
    let ids = |sk: &Sketcher| -> Vec<EntityId> {
        sk.document().recipe(id).unwrap().instances().collect()
    };
    let five = ids(&sk);
    for n in ["2", "5"] {
        sk.apply(&Command::EditRecipe {
            id,
            kind: kind(&[path], &count(n)),
        })
        .unwrap();
    }
    assert_eq!(ids(&sk), five);
}

#[test]
fn it_is_one_undo_step() {
    let (mut sk, path, src) = setup();
    let before = sk.document().clone();
    let id = pattern(&mut sk, &[path], &[src], &count("5")).unwrap();
    sk.undo().unwrap();
    assert!(sk.document().recipe(id).is_none());
    assert_eq!(
        sk.document().entities().iter().count(),
        before.entities().iter().count()
    );
}

#[test]
fn save_load_save_is_byte_identical() {
    let (mut sk, path, src) = setup();
    pattern(&mut sk, &[path], &[src], &count("5")).unwrap();
    let text = locus_doc::file::save(sk.document()).unwrap();
    let again = locus_doc::file::save(&locus_doc::file::load(&text).unwrap()).unwrap();
    assert_eq!(text, again);
}

#[test]
fn every_rotation_round_trips() {
    for rotation in [Rotation::Along, Rotation::FromStart, Rotation::Upright] {
        let (mut sk, path, src) = setup();
        let p = P {
            rotation,
            ..count("3")
        };
        pattern(&mut sk, &[path], &[src], &p).unwrap();
        let text = locus_doc::file::save(sk.document()).unwrap();
        let doc = locus_doc::file::load(&text).unwrap();
        assert_eq!(&doc, sk.document());
        assert_eq!(locus_doc::file::save(&doc).unwrap(), text);
    }
}

#[test]
fn more_than_the_instance_limit_is_refused() {
    let (mut sk, path, src) = setup();
    for p in [count("10001"), every("0.001")] {
        let e = pattern(&mut sk, &[path], &[src], &p).unwrap_err();
        assert!(matches!(e, DocError::InstanceLimit { .. }), "{e:?}");
    }
    assert!(sk.document().recipes().is_empty());
}

#[test]
fn what_cannot_be_drawn_is_refused_and_leaves_nothing() {
    let (mut sk, path, src) = setup();
    let flat = line(&mut sk, v(5.0, 5.0), v(5.0, 5.0));
    let apart = line(&mut sk, v(500.0, 500.0), v(600.0, 500.0));
    let cases: Vec<(Vec<EntityId>, P)> = vec![
        (vec![flat], count("3")),
        (
            vec![path],
            P {
                start: "60",
                end: "60",
                ..count("3")
            },
        ),
        (
            vec![path],
            P {
                start: "-5",
                ..count("3")
            },
        ),
        (vec![path], every("0")),
        (vec![path], count("0")),
        (
            vec![path],
            P {
                offset: "nonsense +",
                ..count("3")
            },
        ),
        (vec![path, apart], count("3")),
        (vec![src], count("3")),
        (vec![], count("3")),
    ];
    for (i, (curves, p)) in cases.iter().enumerate() {
        assert!(pattern(&mut sk, curves, &[src], p).is_err(), "case {i}");
        assert!(sk.document().recipes().is_empty(), "case {i}");
    }
}

#[test]
fn deleting_the_path_leaves_a_document_that_still_saves() {
    let (mut sk, path, src) = setup();
    pattern(&mut sk, &[path], &[src], &count("3")).unwrap();
    // Refused, or taken with its pattern: either way nothing dangles.
    let _ = sk.apply(&Command::DeleteEntity { id: path });
    let text = locus_doc::file::save(sk.document()).unwrap();
    locus_doc::file::load(&text).unwrap();
}
