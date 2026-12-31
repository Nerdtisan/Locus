// SPDX-License-Identifier: AGPL-3.0-or-later

//! Boolean recipes through the Sketcher (#123; SPEC §6.3, §10, §11): results
//! follow edits to their sources, keep true arcs, and report missing sources.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::f64::consts::PI;
use locus_doc::boolean::Idle;
use locus_doc::{Boolean, BooleanError, Command, Document, EntityId, Geom, Sketcher};
use locus_geom::Vec2;
use locus_region::{BoolOp, RegionKey, Seg};

fn add(s: &mut Sketcher, geom: Geom) -> EntityId {
    s.apply(&Command::AddEntity {
        layer: Document::default_layer(),
        construction: false,
        style: Default::default(),
        geom,
    })
    .unwrap()
    .entities[0]
}

fn pt(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
    add(
        s,
        Geom::Point {
            pos: Vec2::new(x, y),
        },
    )
}

/// A 40 × 20 plate and a Ø10 circle centred on its top-right corner.
/// Returns (circle, circle centre point).
fn plate_and_circle(s: &mut Sketcher) -> (EntityId, EntityId) {
    let p = [
        pt(s, 0.0, 0.0),
        pt(s, 40.0, 0.0),
        pt(s, 40.0, 20.0),
        pt(s, 0.0, 20.0),
    ];
    for i in 0..4 {
        add(
            s,
            Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            },
        );
    }
    let c = pt(s, 40.0, 20.0);
    let circle = add(
        s,
        Geom::Circle {
            center: c,
            radius: 5.0,
        },
    );
    (circle, c)
}

/// Keys of the regions that contain each probe.
fn keys_at(s: &Sketcher, probes: &[(f64, f64)]) -> Vec<RegionKey> {
    probes
        .iter()
        .map(|&(x, y)| {
            let q = Vec2::new(x, y);
            s.regions()
                .iter()
                .find(|r| r.contains(q))
                .unwrap()
                .key
                .clone()
        })
        .collect()
}

fn result(s: &Sketcher) -> Result<locus_region::Area, BooleanError> {
    s.boolean_results().values().next().unwrap().clone()
}

#[test]
fn subtract_follows_source_edits_and_keeps_arcs() {
    let mut s = Sketcher::new(Document::new());
    let (circle, centre) = plate_and_circle(&mut s);
    assert_eq!(s.regions().len(), 3);
    // Plate = the faces inside the rectangle; tool = the faces inside the circle.
    let targets = keys_at(&s, &[(10.0, 10.0), (38.0, 18.0)]);
    let tools = keys_at(&s, &[(38.0, 18.0), (42.0, 22.0)]);
    let id = s
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets,
                tools,
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    let area = result(&s).unwrap();
    assert!((area.area() - (800.0 - 25.0 * PI / 4.0)).abs() < 1e-9);

    // Edit the source: a bigger circle. The keys survive, the result follows.
    s.apply(&Command::ModifyEntity {
        id: circle,
        geom: Geom::Circle {
            center: centre,
            radius: 8.0,
        },
    })
    .unwrap();
    let area = result(&s).unwrap();
    assert!((area.area() - (800.0 - 64.0 * PI / 4.0)).abs() < 1e-9);
    // One exact arc of radius 8 (no flattening), plus four lines.
    let arcs: Vec<f64> = area
        .edges()
        .filter_map(|e| match e.seg {
            Seg::Arc { radius, .. } => Some(radius),
            Seg::Line { .. } => None,
        })
        .collect();
    assert_eq!(arcs.len(), 1);
    assert!((arcs[0] - 8.0).abs() < 1e-12);
    assert_eq!(area.edges().count(), 5);

    // Move the circle away: its faces are gone, so the recipe reports it.
    s.apply(&Command::ModifyEntity {
        id: centre,
        geom: Geom::Point {
            pos: Vec2::new(100.0, 100.0),
        },
    })
    .unwrap();
    assert!(matches!(result(&s), Err(BooleanError::MissingRegions(m)) if !m.is_empty()));
    // Undo brings the sources, and the result, back.
    s.undo().unwrap();
    assert!(result(&s).is_ok());
    assert!(s.document().boolean(id).is_some());
}

#[test]
fn add_edit_remove_and_undo() {
    let mut s = Sketcher::new(Document::new());
    plate_and_circle(&mut s);
    let all: Vec<RegionKey> = s.regions().iter().map(|r| r.key.clone()).collect();
    let union = Boolean {
        op: BoolOp::Union,
        targets: all.clone(),
        tools: vec![],
        result: None,
        follow: None,
        picked: None,
        old_search: false,
    };
    let id = s
        .apply(&Command::AddBoolean {
            boolean: union.clone(),
        })
        .unwrap()
        .booleans[0];
    let u = result(&s).unwrap();
    assert_eq!(u.loops.len(), 1);
    assert!((u.area() - (800.0 + 75.0 * PI / 4.0)).abs() < 1e-9);

    let inter = Boolean {
        op: BoolOp::Intersect,
        targets: all[..1].to_vec(),
        tools: all.clone(),
        result: None,
        follow: None,
        picked: None,
        old_search: false,
    };
    s.apply(&Command::EditBoolean {
        id,
        boolean: inter.clone(),
    })
    .unwrap();
    // The command layer adds the picks (#866).
    let stored = s.document().boolean(id).map(|b| Boolean {
        picked: None,
        ..b.clone()
    });
    assert_eq!(stored, Some(inter.clone()));
    s.undo().unwrap();
    let back = s.document().boolean(id).map(|b| Boolean {
        picked: None,
        ..b.clone()
    });
    assert_eq!(back, Some(union.clone()));

    s.apply(&Command::RemoveBoolean { id }).unwrap();
    assert!(s.document().booleans().is_empty() && s.boolean_results().is_empty());
    s.undo().unwrap();
    let back = s.document().boolean(id).map(|b| Boolean {
        picked: None,
        ..b.clone()
    });
    assert_eq!(back, Some(union.clone()));

    // Bad recipes are refused without a history entry.
    let before = s.editor().can_redo();
    let bad = Command::AddBoolean {
        boolean: Boolean {
            op: BoolOp::Subtract,
            targets: all,
            tools: vec![],
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        },
    };
    assert!(s.apply(&bad).is_err());
    assert_eq!(s.document().booleans().len(), 1);
    assert_eq!(s.editor().can_redo(), before);
}

#[test]
fn recipes_round_trip_through_the_file() {
    let mut s = Sketcher::new(Document::new());
    plate_and_circle(&mut s);
    let all: Vec<RegionKey> = s.regions().iter().map(|r| r.key.clone()).collect();
    s.apply(&Command::AddBoolean {
        boolean: Boolean {
            op: BoolOp::Union,
            targets: all,
            tools: vec![],
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        },
    })
    .unwrap();
    let text = locus_doc::file::save(s.document()).unwrap();
    let loaded = Sketcher::new(locus_doc::file::load(&text).unwrap());
    assert_eq!(loaded.document(), s.document());
    assert_eq!(loaded.boolean_results(), s.boolean_results());
    assert_eq!(locus_doc::file::save(loaded.document()).unwrap(), text);
}

// --- #602: the result as a real shape --------------------------------------

fn on(keep_sources: bool) -> Option<locus_doc::boolean::BooleanResult> {
    Some(locus_doc::boolean::BooleanResult {
        style: Default::default(),
        keep_sources,
        fill_over: false,
    })
}

/// The plate less the circle, with its result on. Returns (boolean, circle).
fn plate_less_circle(s: &mut Sketcher, tools: &[(f64, f64)]) -> (locus_doc::BooleanId, EntityId) {
    let (circle, _) = plate_and_circle(s);
    let targets = keys_at(s, &[(10.0, 10.0), (38.0, 18.0)]);
    let tools = keys_at(s, tools);
    let id = s
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets,
                tools,
                result: on(false),
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    (id, circle)
}

fn result_keys(s: &Sketcher, id: locus_doc::BooleanId) -> Vec<RegionKey> {
    s.regions()
        .iter()
        .filter(|r| r.key.bounds == [id.get()])
        .map(|r| r.key.clone())
        .collect()
}

#[test]
fn a_result_is_a_region_on_its_first_targets_layer() {
    let mut s = Sketcher::new(Document::new());
    let (id, _) = plate_less_circle(&mut s, &[(38.0, 18.0), (42.0, 22.0)]);
    assert_eq!(s.regions().len(), 4);
    let r = s
        .regions()
        .iter()
        .find(|r| r.key.bounds == [id.get()])
        .unwrap();
    assert_eq!(r.key.index, 0);
    assert!((r.area() - (800.0 - 25.0 * PI / 4.0)).abs() < 1e-9);
    assert_eq!(
        locus_doc::regions::layer_of(s.document(), r),
        Some(Document::default_layer())
    );
    // Plain `regions(doc)` (what export uses) sees it too.
    assert_eq!(locus_doc::regions::regions(s.document()), s.regions());
    // The overlay result is unchanged.
    assert!(result(&s).is_ok());
    // A result is not a letter, whatever its edges came from.
    assert!(!locus_doc::text_regions::is_text(s.document(), r));
}

#[test]
fn a_results_fill_is_an_ordinary_region_fill() {
    let mut s = Sketcher::new(Document::new());
    let (id, _) = plate_less_circle(&mut s, &[(38.0, 18.0), (42.0, 22.0)]);
    let fill = locus_doc::region_fill::RegionFill::colour([10, 20, 30]);
    s.apply(&Command::SetRegionFill {
        regions: result_keys(&s, id),
        fill: Some(fill.clone()),
    })
    .unwrap();
    let i = s
        .regions()
        .iter()
        .position(|r| r.key.bounds == [id.get()])
        .unwrap();
    assert_eq!(s.region_fills()[i], Some(fill));
    // Saved and loaded, the fill is kept (not an orphan).
    let text = locus_doc::file::save(s.document()).unwrap();
    let loaded = locus_doc::file::load(&text).unwrap();
    assert_eq!(&loaded, s.document());
    // Removing the boolean orphans it; loading drops it.
    s.apply(&Command::RemoveBoolean { id }).unwrap();
    let text = locus_doc::file::save(s.document()).unwrap();
    assert!(
        locus_doc::file::load(&text)
            .unwrap()
            .region_fills()
            .is_empty()
    );
}

#[test]
fn the_sources_are_replaced_unless_kept() {
    let mut s = Sketcher::new(Document::new());
    let (id, circle) = plate_less_circle(&mut s, &[(38.0, 18.0), (42.0, 22.0)]);
    let rep = locus_doc::boolean::replaced(s.document(), s.regions());
    // Every source region, and every curve (each bounds only sources).
    assert_eq!(rep.regions.len(), 3);
    assert_eq!(rep.curves.len(), 5);
    assert!(rep.curves.contains(&circle));
    assert!(rep.regions.iter().all(|k| k.bounds != [id.get()]));

    s.apply(&Command::SetBooleanResult {
        id,
        result: on(true),
    })
    .unwrap();
    assert!(locus_doc::boolean::replaced(s.document(), s.regions()).is_empty());
    // Back to an overlay: nothing replaced, no result region.
    s.apply(&Command::SetBooleanResult { id, result: None })
        .unwrap();
    assert!(locus_doc::boolean::replaced(s.document(), s.regions()).is_empty());
    assert!(result_keys(&s, id).is_empty());
    // Each is one undo step.
    s.undo().unwrap();
    s.undo().unwrap();
    assert_eq!(locus_doc::boolean::replaced(s.document(), s.regions()), rep);
}

/// A circle subtracted only where it overlaps the plate was not picked
/// whole, so it is not a source: it stays as it is, and the outline leaves
/// the stretch along it to the circle (owner, 2026-12-23, #866).
#[test]
fn a_curve_bounding_another_region_is_left_whole() {
    let mut s = Sketcher::new(Document::new());
    // Tool: only the lens, so the circle's outer part is in neither operand.
    let (_, circle) = plate_less_circle(&mut s, &[(38.0, 18.0)]);
    let rep = locus_doc::boolean::replaced(s.document(), s.regions());
    assert_eq!(rep.regions.len(), 2);
    assert!(!rep.curves.contains(&circle));
    assert!(!rep.kept.contains_key(&circle));
    // All four sides of the plate: the outline is what is left of them.
    assert_eq!(rep.curves.len(), 4);
}

/// If a source goes, nothing is replaced and there is no result region:
/// a failed boolean never drops geometry.
#[test]
fn a_failed_boolean_replaces_nothing() {
    let mut s = Sketcher::new(Document::new());
    let (id, circle) = plate_less_circle(&mut s, &[(38.0, 18.0), (42.0, 22.0)]);
    s.apply(&Command::DeleteEntity { id: circle }).unwrap();
    assert!(result_keys(&s, id).is_empty());
    assert!(locus_doc::boolean::replaced(s.document(), s.regions()).is_empty());
}

/// A boolean may use another's result (#602); it is evaluated after it, and
/// a cycle is refused.
#[test]
fn chains_evaluate_in_order_and_cycles_are_refused() {
    let mut s = Sketcher::new(Document::new());
    let (first, _) = plate_less_circle(&mut s, &[(38.0, 18.0), (42.0, 22.0)]);
    let mut keys = result_keys(&s, first);
    keys.extend(keys_at(&s, &[(42.0, 22.0)]));
    let second = s
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Union,
                targets: keys,
                tools: vec![],
                result: on(false),
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    let r = s
        .regions()
        .iter()
        .find(|r| r.key.bounds == [second.get()])
        .unwrap();
    // The plate less the lens, and the circle's outer three quarters, which
    // touch at two points only: two outer loops, or one pinched loop.
    let got: f64 = s
        .regions()
        .iter()
        .filter(|r| r.key.bounds == [second.get()])
        .map(locus_region::Region::area)
        .sum();
    let want = 800.0 - 25.0 * PI / 4.0 + 75.0 * PI / 4.0;
    assert!((got - want).abs() < 1e-9, "{got}");
    // Its layer follows the chain to the plate's.
    assert_eq!(
        locus_doc::regions::layer_of(s.document(), r),
        Some(Document::default_layer())
    );
    // The first result is now a replaced source of the second.
    let rep = locus_doc::boolean::replaced(s.document(), s.regions());
    assert!(rep.regions.contains(&result_keys(&s, first)[0]));

    // The first using the second's result: a cycle, refused.
    let mut b = s.document().boolean(first).unwrap().clone();
    b.tools.extend(result_keys(&s, second));
    let edit = Command::EditBoolean {
        id: first,
        boolean: b,
    };
    assert!(s.apply(&edit).is_err());
    // Using its own result is refused too.
    let mut b = s.document().boolean(second).unwrap().clone();
    b.targets.extend(result_keys(&s, second));
    let edit = Command::EditBoolean {
        id: second,
        boolean: b,
    };
    assert!(s.apply(&edit).is_err());
}

/// A result's outline style is checked like an object's.
#[test]
fn a_results_style_is_checked() {
    let mut s = Sketcher::new(Document::new());
    let (id, _) = plate_less_circle(&mut s, &[(38.0, 18.0)]);
    let bad = locus_doc::boolean::BooleanResult {
        style: locus_doc::style::Style {
            width: -1.0,
            ..Default::default()
        },
        keep_sources: false,
        fill_over: false,
    };
    let set = Command::SetBooleanResult {
        id,
        result: Some(bad),
    };
    assert!(s.apply(&set).is_err());
}

// --- #645: sources follow edits that change their curves -------------------

/// A 40 × 20 plate split by an upright line at x = 10. Returns the line's
/// top point.
fn split_plate(s: &mut Sketcher) -> EntityId {
    let p = [
        pt(s, 0.0, 0.0),
        pt(s, 40.0, 0.0),
        pt(s, 40.0, 20.0),
        pt(s, 0.0, 20.0),
    ];
    for i in 0..4 {
        add(
            s,
            Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            },
        );
    }
    let (a, b) = (pt(s, 10.0, 0.0), pt(s, 10.0, 20.0));
    add(s, Geom::Line { start: a, end: b });
    b
}

/// The union of both halves of the plate, and the one of the right half.
fn two_unions(s: &mut Sketcher) -> [locus_doc::BooleanId; 2] {
    let both = keys_at(s, &[(5.0, 10.0), (30.0, 10.0)]);
    let right = keys_at(s, &[(30.0, 10.0)]);
    [both, right].map(|targets| {
        s.apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Union,
                targets,
                tools: vec![],
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0]
    })
}

fn area_of(s: &Sketcher, id: locus_doc::BooleanId) -> f64 {
    match &s.boolean_results()[&id] {
        Ok(a) => a.area(),
        Err(e) => panic!("boolean {id:?}: {e}"),
    }
}

fn reloaded(s: &Sketcher) -> Sketcher {
    let text = locus_doc::file::save(s.document()).unwrap();
    Sketcher::new(locus_doc::file::load(&text).unwrap())
}

#[test]
fn a_source_split_by_a_new_line_moves_to_its_pieces() {
    let mut s = Sketcher::new(Document::new());
    split_plate(&mut s);
    let [both, right] = two_unions(&mut s);
    let was = s.document().boolean(right).unwrap().clone();
    // A second upright line splits the right half: its key stops matching.
    let (a, b) = (pt(&mut s, 25.0, 0.0), pt(&mut s, 25.0, 20.0));
    add(&mut s, Geom::Line { start: a, end: b });
    assert_eq!(s.document().boolean(right).unwrap().targets.len(), 2);
    assert!((area_of(&s, both) - 800.0).abs() < 1e-9);
    assert!((area_of(&s, right) - 600.0).abs() < 1e-9);
    // Still there after a save and reload.
    let back = reloaded(&s);
    assert!((area_of(&back, both) - 800.0).abs() < 1e-9);
    assert!((area_of(&back, right) - 600.0).abs() < 1e-9);
    // Undo takes the line and the move back together.
    s.undo().unwrap();
    assert_eq!(s.document().boolean(right), Some(&was));
    assert!((area_of(&s, right) - 600.0).abs() < 1e-9);
}

#[test]
fn a_drag_that_splits_a_source_keeps_it() {
    let mut s = Sketcher::new(Document::new());
    split_plate(&mut s);
    let [both, right] = two_unions(&mut s);
    // A line below the plate, then its end dragged up through the right
    // half (as a Bézier handle crossed another curve in #645).
    let (a, b) = (pt(&mut s, 25.0, -5.0), pt(&mut s, 50.0, -5.0));
    add(&mut s, Geom::Line { start: a, end: b });
    s.begin_drag(b).unwrap();
    s.drag_to(Vec2::new(25.0, 25.0)).unwrap();
    s.end_drag().unwrap();
    assert_eq!(s.document().boolean(right).unwrap().targets.len(), 2);
    assert!((area_of(&s, both) - 800.0).abs() < 1e-9);
    assert!((area_of(&s, right) - 600.0).abs() < 1e-9);
    let back = reloaded(&s);
    assert!((area_of(&back, both) - 800.0).abs() < 1e-9);
    assert!((area_of(&back, right) - 600.0).abs() < 1e-9);
    // One undo step: the drag and the moved sources.
    s.undo().unwrap();
    assert_eq!(s.document().boolean(right).unwrap().targets.len(), 1);
    assert!((area_of(&s, right) - 600.0).abs() < 1e-9);
}

#[test]
fn a_source_merged_into_a_bigger_face_still_warns() {
    let mut s = Sketcher::new(Document::new());
    let top = split_plate(&mut s);
    let [both, right] = two_unions(&mut s);
    // Drag the dividing line's top end out below the plate: the halves are
    // one face now. Three quarters of it was the right half, so that source
    // follows it; the left half is no face of its own any more, so the
    // union of both halves says so rather than quietly becoming the plate.
    s.begin_drag(top).unwrap();
    s.drag_to(Vec2::new(10.0, -10.0)).unwrap();
    s.end_drag().unwrap();
    assert!((area_of(&s, right) - 800.0).abs() < 1e-9);
    assert!(matches!(
        &s.boolean_results()[&both],
        Err(BooleanError::MissingRegions(m)) if m.len() == 1
    ));
}

#[test]
fn a_file_with_a_lost_source_finds_it_again_on_load() {
    // What an older build saved (#645): the right half's key from before a
    // second line split it.
    let mut s = Sketcher::new(Document::new());
    split_plate(&mut s);
    let right = keys_at(&s, &[(30.0, 10.0)]);
    let (a, b) = (pt(&mut s, 25.0, 0.0), pt(&mut s, 25.0, 20.0));
    add(&mut s, Geom::Line { start: a, end: b });
    let id = s
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Union,
                targets: right,
                tools: vec![],
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    assert!(s.boolean_results()[&id].is_err());
    let back = reloaded(&s);
    assert!((area_of(&back, id) - 600.0).abs() < 1e-9);
}

#[test]
fn a_source_that_is_really_gone_still_warns_after_a_reload() {
    let mut s = Sketcher::new(Document::new());
    let (circle, centre) = plate_and_circle(&mut s);
    let tools = keys_at(&s, &[(38.0, 18.0), (42.0, 22.0)]);
    let targets = keys_at(&s, &[(10.0, 10.0)]);
    let id = s
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets,
                tools,
                result: None,
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    s.apply(&Command::ModifyEntity {
        id: centre,
        geom: Geom::Point {
            pos: Vec2::new(100.0, 100.0),
        },
    })
    .unwrap();
    let _ = circle;
    let back = reloaded(&s);
    assert!(matches!(
        &back.boolean_results()[&id],
        Err(BooleanError::MissingRegions(m)) if !m.is_empty()
    ));
    assert!(back.document().boolean(id).is_some());
}

// --- #602: a result's fills follow its pieces --------------------------------

/// A 160 × 60 plate less the "t" of a text "test" over it, with the result
/// on and filled blue. Turning on the text's Cut out (#564) cuts every
/// letter from the plate, so the result gains pieces (the counter inside
/// the "e") that sort before the plate: its fill must stay on the plate,
/// and the new pieces, which were part of the plate, take it too.
#[test]
fn a_results_fill_stays_on_its_pieces_when_they_change() {
    use locus_doc::region_fill::RegionFill;
    use locus_text::{Align, BundledFont, BundledProvider, FontRef};
    let mut s = Sketcher::new(Document::new());
    let p = [
        pt(&mut s, 0.0, 0.0),
        pt(&mut s, 160.0, 0.0),
        pt(&mut s, 160.0, 60.0),
        pt(&mut s, 0.0, 60.0),
    ];
    for i in 0..4 {
        add(
            &mut s,
            Geom::Line {
                start: p[i],
                end: p[(i + 1) % 4],
            },
        );
    }
    let (anchor, dir) = (pt(&mut s, 10.0, 15.0), pt(&mut s, 20.0, 15.0));
    let mut text = locus_doc::TextData::new(
        "test",
        FontRef::bundled(BundledFont::Figtree),
        30.0,
        Align::Left,
        1.0,
        &BundledProvider,
    )
    .unwrap();
    text.create_regions = true;
    let tid = add(
        &mut s,
        Geom::Text {
            anchor,
            dir,
            text: Box::new(text.clone()),
        },
    );
    let plate = keys_at(&s, &[(150.0, 50.0)]);
    let letter: Vec<RegionKey> = s
        .regions()
        .iter()
        .filter(|r| r.key.bounds == [tid.get()])
        .min_by(|a, b| {
            let x = |r: &locus_region::Region| r.outer.bbox().unwrap().min.x;
            x(a).total_cmp(&x(b))
        })
        .map(|r| r.key.clone())
        .into_iter()
        .collect();
    let id = s
        .apply(&Command::AddBoolean {
            boolean: Boolean {
                op: BoolOp::Subtract,
                targets: plate,
                tools: letter,
                result: on(false),
                follow: None,
                picked: None,
                old_search: false,
            },
        })
        .unwrap()
        .booleans[0];
    let blue = RegionFill::colour([0, 0, 200]);
    s.apply(&Command::SetRegionFill {
        regions: result_keys(&s, id),
        fill: Some(blue.clone()),
    })
    .unwrap();
    assert_eq!(result_keys(&s, id).len(), 1);
    let fills_before = s.document().region_fills().clone();
    text.cut_out = true;
    s.apply(&Command::ModifyEntity {
        id: tid,
        geom: Geom::Text {
            anchor,
            dir,
            text: Box::new(text),
        },
    })
    .unwrap();
    let pieces: Vec<usize> = s
        .regions()
        .iter()
        .enumerate()
        .filter(|(_, r)| r.key.bounds == [id.get()])
        .map(|(i, _)| i)
        .collect();
    assert!(pieces.len() > 1, "Cut out splits the result");
    for i in pieces {
        assert_eq!(s.region_fills()[i], Some(blue.clone()), "piece {i}");
    }
    // One undo step takes the text and the fills back together.
    s.undo().unwrap();
    assert_eq!(s.document().region_fills(), &fills_before);
}

/// #706: a subtract says when it takes nothing away: the sides are apart, or
/// only touch. Regions of two layers may overlap without sharing a key.
#[test]
fn a_subtract_that_cuts_nothing_says_so() {
    let mut s = Sketcher::new(Document::new());
    plate_and_circle(&mut s);
    let keys = keys_at(&s, &[(1.0, 1.0), (39.0, 19.0), (42.0, 22.0)]);
    let layer = s
        .apply(&Command::AddLayer {
            name: "Other".to_owned(),
            colour: [0, 0, 0],
            operation: locus_doc::Operation::Draw,
        })
        .unwrap()
        .layers[0];
    let center = pt(&mut s, 5.0, 10.0);
    s.apply(&Command::AddEntity {
        layer,
        construction: false,
        style: Default::default(),
        geom: Geom::Circle {
            center,
            radius: 2.0,
        },
    })
    .unwrap();
    let hole = s
        .regions()
        .iter()
        .find(|r| (r.area() - 4.0 * PI).abs() < 1e-6)
        .unwrap()
        .key
        .clone();
    let nothing = |op, targets: &[&RegionKey], tools: &[&RegionKey]| {
        Boolean {
            op,
            targets: targets.iter().map(|k| (*k).clone()).collect(),
            tools: tools.iter().map(|k| (*k).clone()).collect(),
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        }
        .cuts_nothing(s.regions(), s.cut_out())
    };
    let [plate, corner, outside] = [&keys[0], &keys[1], &keys[2]];
    let apart = Some(Idle::Apart);
    assert_eq!(nothing(BoolOp::Subtract, &[plate], &[corner]), apart);
    assert_eq!(nothing(BoolOp::Subtract, &[plate], &[outside]), apart);
    assert_eq!(
        nothing(BoolOp::Subtract, &[plate, corner], &[corner, outside]),
        None
    );
    assert_eq!(
        nothing(BoolOp::Subtract, &[plate], &[&hole]),
        None,
        "another layer's"
    );
    assert_eq!(nothing(BoolOp::Subtract, &[outside], &[&hole]), apart);
    assert_eq!(
        nothing(BoolOp::Subtract, &[&hole], &[plate]),
        None,
        "nothing left"
    );
    assert_eq!(nothing(BoolOp::Union, &[plate], &[corner]), None);
}

/// #1054: what is cut away lies in holes of what is kept, or some of it
/// doesn't.
#[test]
fn a_tool_in_a_hole_of_what_is_kept_is_told_apart() {
    let mut s = Sketcher::new(Document::new());
    plate_and_circle(&mut s);
    for x in [5.0, 15.0] {
        let center = pt(&mut s, x, 10.0);
        add(
            &mut s,
            Geom::Circle {
                center,
                radius: 2.0,
            },
        );
    }
    // The plate with two holes, the discs in them, and the circle's part
    // outside the plate.
    let keys = keys_at(&s, &[(1.0, 1.0), (5.0, 10.0), (15.0, 10.0), (42.0, 22.0)]);
    let idle = |tools: &[&RegionKey]| {
        Boolean {
            op: BoolOp::Subtract,
            targets: vec![keys[0].clone()],
            tools: tools.iter().map(|k| (*k).clone()).collect(),
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        }
        .cuts_nothing(s.regions(), s.cut_out())
    };
    assert_eq!(idle(&[&keys[1]]), Some(Idle::InHoles));
    assert_eq!(idle(&[&keys[1], &keys[2]]), Some(Idle::InHoles));
    assert_eq!(idle(&[&keys[3]]), Some(Idle::Apart));
    assert_eq!(idle(&[&keys[1], &keys[3]]), Some(Idle::Apart), "mixed");
}
