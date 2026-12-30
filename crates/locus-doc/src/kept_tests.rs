// SPDX-License-Identifier: AGPL-3.0-or-later

//! The regions a [`Sketcher`] keeps between edits (ADR 0025, #811) are
//! always those of a full search, through real commands.

use crate::layer_links::RegionLinks;
use crate::operation::OperationKind;
use crate::region_fill::RegionFill;
use crate::style::{Fill, Style};
use crate::{Command, Document, EntityId, Geom, LayerId, LayerProps, Sketcher};
use locus_geom::Vec2;
use locus_region::RegionKey;
use proptest::prelude::*;

/// The kept regions are what a fresh full search of the document makes.
fn same(s: &Sketcher) {
    assert_eq!(s.regions(), crate::regions::regions(s.document()));
    assert_eq!(s.region_mismatches(), 0);
}

fn add(s: &mut Sketcher, layer: LayerId, geom: Geom) -> EntityId {
    s.apply(&Command::AddEntity {
        layer,
        construction: false,
        geom,
        style: Style::default(),
    })
    .unwrap()
    .entities[0]
}

fn point(s: &mut Sketcher, layer: LayerId, x: f64, y: f64) -> EntityId {
    add(
        s,
        layer,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    )
}

/// Four lines sharing their corners; returns the lines.
fn rect(s: &mut Sketcher, layer: LayerId, x: f64, y: f64, w: f64, h: f64) -> Vec<EntityId> {
    let p = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)].map(|(x, y)| point(s, layer, x, y));
    (0..4)
        .map(|i| {
            add(
                s,
                layer,
                Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                },
            )
        })
        .collect()
}

fn circle(s: &mut Sketcher, layer: LayerId, x: f64, y: f64, radius: f64) -> EntityId {
    let center = point(s, layer, x, y);
    add(s, layer, Geom::Circle { center, radius })
}

fn layer(s: &mut Sketcher, name: &str) -> LayerId {
    s.apply(&Command::AddLayer {
        name: name.to_owned(),
        colour: [1, 2, 3],
        operation: OperationKind::Draw.default_operation(),
    })
    .unwrap()
    .layers[0]
}

#[test]
fn moving_deleting_undo_and_redo_search_around_the_edit() {
    let (mut s, l) = row();
    let lines = rect(&mut s, l, 2.0, 2.0, 3.0, 3.0);
    let filled = key_at(&s, 42.0, 2.0);
    s.apply(&Command::SetRegionFill {
        regions: vec![filled],
        fill: Some(RegionFill {
            fill: Fill::Colour([9, 9, 9]),
            opacity: 1.0,
            gradient: None,
            halftone: None,
        }),
    })
    .unwrap();
    let corner = match s.document().entity(lines[0]).map(|e| e.geom.clone()) {
        Some(Geom::Line { start, .. }) => start,
        _ => panic!("a line"),
    };
    let fill_stayed = |s: &Sketcher| {
        let i = s
            .regions()
            .iter()
            .position(|r| r.contains(Vec2::new(42.0, 2.0)));
        assert!(s.region_fills()[i.unwrap()].is_some());
    };
    let around = |s: &mut Sketcher, what: &str, edit: &dyn Fn(&mut Sketcher)| {
        let before = s.added_searches();
        edit(s);
        assert!(s.added_searches() > before, "{what}");
        same(s);
        fill_stayed(s);
    };
    around(&mut s, "a drag", &|s| {
        s.begin_drag(corner).unwrap();
        s.drag_to(Vec2::new(-3.0, -3.0)).unwrap();
        s.end_drag().unwrap();
    });
    around(&mut s, "undo", &|s| {
        s.undo().unwrap();
    });
    around(&mut s, "redo", &|s| {
        s.redo().unwrap();
    });
    around(&mut s, "a delete", &|s| {
        s.apply(&Command::DeleteEntity { id: lines[0] }).unwrap();
    });
}

/// A row of squares and one layer.
fn row() -> (Sketcher, LayerId) {
    let mut s = Sketcher::new(Document::new());
    let first = s.document().layer_order()[0];
    for i in 0..10 {
        rect(&mut s, first, f64::from(i) * 20.0, 0.0, 10.0, 10.0);
    }
    same(&s);
    (s, first)
}

fn key_at(s: &Sketcher, x: f64, y: f64) -> RegionKey {
    s.regions()
        .iter()
        .find(|r| r.contains(Vec2::new(x, y)))
        .map(|r| r.key.clone())
        .unwrap()
}

#[test]
fn fills_and_booleans_stay_when_shapes_are_added_across_them() {
    let (mut s, l) = row();
    rect(&mut s, l, 5.0, 5.0, 10.0, 10.0);
    let filled = key_at(&s, 42.0, 2.0);
    s.apply(&Command::SetRegionFill {
        regions: vec![filled.clone()],
        fill: Some(RegionFill {
            fill: Fill::Colour([9, 9, 9]),
            opacity: 1.0,
            gradient: None,
            halftone: None,
        }),
    })
    .unwrap();
    let union = s
        .apply(&Command::AddBoolean {
            boolean: crate::Boolean {
                op: locus_region::BoolOp::Union,
                targets: vec![key_at(&s, 2.0, 2.0)],
                tools: vec![key_at(&s, 13.0, 13.0)],
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    let before = s.added_searches();
    // Across the filled square and across the boolean's sources.
    circle(&mut s, l, 50.0, 10.0, 6.0);
    same(&s);
    rect(&mut s, l, 8.0, -3.0, 20.0, 6.0);
    same(&s);
    assert!(s.added_searches() > before, "searched around the additions");
    let i = s
        .regions()
        .iter()
        .position(|r| r.contains(Vec2::new(42.0, 2.0)));
    assert!(s.region_fills()[i.unwrap()].is_some(), "the fill stayed");
    assert!(s.boolean_results().contains_key(&union));
    // As a file that is saved and opened again has it.
    let again = Sketcher::new(s.document().clone());
    assert_eq!(again.regions(), s.regions());
    assert_eq!(again.region_fills(), s.region_fills());
}

#[test]
fn a_difference_from_a_full_search_is_counted_and_searched_again() {
    let (mut s, l) = row();
    let mut full = crate::regions::regions(s.document());
    assert!(!s.check_regions(&full));
    assert!(!s.heal_regions());
    full.pop();
    assert!(s.check_regions(&full));
    assert_eq!(s.region_mismatches(), 1);
    assert!(s.heal_regions());
    assert_eq!(s.regions(), crate::regions::regions(s.document()));
    assert!(!s.heal_regions());
    // And it goes on keeping them afterwards.
    rect(&mut s, l, 2.0, 2.0, 3.0, 3.0);
    let before = s.added_searches();
    rect(&mut s, l, 22.0, 2.0, 3.0, 3.0);
    assert!(s.added_searches() > before);
    assert_eq!(s.regions(), crate::regions::regions(s.document()));
}

#[test]
fn a_curve_moved_from_a_cut_layer_to_its_cutter_cuts_it_anew() {
    let mut s = Sketcher::new(Document::new());
    let base = s.document().layer_order()[0];
    let knife = layer(&mut s, "knife");
    s.apply(&Command::SetLayerRegions {
        id: base,
        links: RegionLinks {
            cut_by: vec![knife],
            knockout_by: Vec::new(),
        },
    })
    .unwrap();
    rect(&mut s, base, 0.0, 0.0, 10.0, 10.0);
    let ring = circle(&mut s, base, 10.0, 5.0, 3.0);
    // The knife has a curve already, so the layer is divided before the
    // move; the two layers' curves together read the same after it.
    circle(&mut s, knife, 50.0, 50.0, 3.0);
    same(&s);
    s.apply(&Command::MoveToLayer {
        entities: vec![ring],
        layer: knife,
    })
    .unwrap();
    same(&s);
}

#[derive(Debug, Clone)]
enum Edit {
    Rect(u8, i8, i8, u8, u8),
    Circle(u8, i8, i8, u8),
    /// Move the n-th curve to the m-th layer.
    ToLayer(u8, u8),
    Operation(u8, u8),
    Visible(u8),
    /// Layer n's regions are cut by layer m.
    CutBy(u8, u8),
    Construction(u8),
    /// Move the n-th point (and so reshape what hangs on it).
    MovePoint(u8, i8, i8),
    /// Drag the n-th point, through the solver.
    Drag(u8, i8, i8),
    Radius(u8, u8),
    Delete(u8),
    Undo,
    Redo,
}

fn edit() -> impl Strategy<Value = Edit> {
    let at = -2..30i8;
    prop_oneof![
        6 => (0..3u8, at.clone(), at.clone(), 1..9u8, 1..9u8)
            .prop_map(|(l, x, y, w, h)| Edit::Rect(l, x, y, w, h)),
        4 => (0..3u8, at.clone(), at, 1..6u8).prop_map(|(l, x, y, r)| Edit::Circle(l, x, y, r)),
        1 => (any::<u8>(), 0..3u8).prop_map(|(n, l)| Edit::ToLayer(n, l)),
        1 => (0..3u8, any::<u8>()).prop_map(|(l, o)| Edit::Operation(l, o)),
        1 => (0..3u8).prop_map(Edit::Visible),
        1 => (0..3u8, 0..3u8).prop_map(|(a, b)| Edit::CutBy(a, b)),
        1 => any::<u8>().prop_map(Edit::Construction),
        2 => (any::<u8>(), -4..5i8, -4..5i8).prop_map(|(n, x, y)| Edit::MovePoint(n, x, y)),
        2 => (any::<u8>(), -4..5i8, -4..5i8).prop_map(|(n, x, y)| Edit::Drag(n, x, y)),
        1 => (any::<u8>(), 1..6u8).prop_map(|(n, r)| Edit::Radius(n, r)),
        2 => any::<u8>().prop_map(Edit::Delete),
        2 => Just(Edit::Undo),
        1 => Just(Edit::Redo),
    ]
}

/// `floor` is the history depth below which undoing would take the layers
/// away.
fn run(s: &mut Sketcher, layers: &[LayerId], floor: usize, e: &Edit) {
    let on = |n: u8| layers[usize::from(n) % layers.len()];
    let nth = |s: &Sketcher, n: u8| {
        let curves: Vec<EntityId> = s
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
            .map(|(id, _)| id)
            .collect();
        curves.get(usize::from(n) % curves.len().max(1)).copied()
    };
    let grid = |v: i8| f64::from(v) * 2.0;
    let point_at = |s: &Sketcher, n: u8| {
        let points: Vec<(EntityId, Vec2)> = s
            .document()
            .entities()
            .iter()
            .filter_map(|(id, e)| match e.geom {
                Geom::Point { pos } => Some((id, pos)),
                _ => None,
            })
            .collect();
        points.get(usize::from(n) % points.len().max(1)).copied()
    };
    // A command the document refuses changes nothing.
    match *e {
        Edit::Rect(l, x, y, w, h) => {
            rect(
                s,
                on(l),
                grid(x),
                grid(y),
                f64::from(w) * 2.0,
                f64::from(h) * 2.0,
            );
        }
        Edit::Circle(l, x, y, r) => {
            circle(s, on(l), grid(x), grid(y), f64::from(r) * 2.0);
        }
        Edit::ToLayer(n, l) => {
            if let Some(id) = nth(s, n) {
                let _ = s.apply(&Command::MoveToLayer {
                    entities: vec![id],
                    layer: on(l),
                });
            }
        }
        Edit::Operation(l, o) => {
            let kinds = [OperationKind::Draw, OperationKind::Cut];
            let _ = s.apply(&Command::SetLayerProps {
                id: on(l),
                props: LayerProps {
                    operation: Some(kinds[usize::from(o) % 2].default_operation()),
                    ..LayerProps::default()
                },
            });
        }
        Edit::Visible(l) => {
            let visible = s.document().layer(on(l)).is_some_and(|d| d.visible);
            let _ = s.apply(&Command::SetLayerProps {
                id: on(l),
                props: LayerProps {
                    visible: Some(!visible),
                    ..LayerProps::default()
                },
            });
        }
        Edit::CutBy(a, b) => {
            let _ = s.apply(&Command::SetLayerRegions {
                id: on(a),
                links: RegionLinks {
                    cut_by: vec![on(b)],
                    knockout_by: Vec::new(),
                },
            });
        }
        Edit::Construction(n) => {
            if let Some(id) = nth(s, n) {
                let _ = s.apply(&Command::ToggleConstruction { id });
            }
        }
        Edit::MovePoint(n, x, y) => {
            if let Some((id, at)) = point_at(s, n) {
                let pos = at + Vec2::new(grid(x), grid(y));
                let _ = s.apply(&Command::ModifyEntity {
                    id,
                    geom: Geom::Point { pos },
                });
            }
        }
        Edit::Drag(n, x, y) => {
            if let Some((id, at)) = point_at(s, n)
                && s.begin_drag(id).is_ok()
            {
                let _ = s.drag_to(at + Vec2::new(grid(x), grid(y)));
                let _ = s.end_drag();
            }
        }
        Edit::Radius(n, r) => {
            let circle = nth(s, n).and_then(|id| match s.document().entity(id)?.geom {
                Geom::Circle { center, .. } => Some((id, center)),
                _ => None,
            });
            if let Some((id, center)) = circle {
                let radius = f64::from(r) * 2.0;
                let _ = s.apply(&Command::ModifyEntity {
                    id,
                    geom: Geom::Circle { center, radius },
                });
            }
        }
        Edit::Delete(n) => {
            if let Some(id) = nth(s, n) {
                let _ = s.apply(&Command::DeleteEntity { id });
            }
        }
        Edit::Undo => {
            if s.editor().undo_depth() > floor {
                let _ = s.undo();
            }
        }
        Edit::Redo => {
            let _ = s.redo();
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        // Each case is a whole editing session: fewer of them than usual,
        // unless PROPTEST_CASES asks for more.
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(48),
        ..ProptestConfig::default()
    })]

    #[test]
    fn any_edits_keep_the_regions_of_a_full_search(
        edits in prop::collection::vec(edit(), 1..25),
    ) {
        let mut s = Sketcher::new(Document::new());
        let first = s.document().layer_order()[0];
        let layers = [first, layer(&mut s, "b"), layer(&mut s, "c")];
        let floor = s.editor().undo_depth();
        for e in &edits {
            run(&mut s, &layers, floor, e);
            same(&s);
        }
    }
}
