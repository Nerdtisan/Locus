// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linear and circular patterns (SPEC §6.2.1, #168, #169, ADR 0011).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use locus_doc::{
    Axis, Command, Constraint, DocError, Document, EntityId, Geom, LinearDir, RecipeId, RecipeKind,
    Sketcher,
};
use locus_geom::Vec2;

const L: locus_doc::LayerId = Document::default_layer();

fn pt(s: &mut Sketcher, x: f64, y: f64) -> EntityId {
    s.apply(&Command::AddEntity {
        layer: L,
        construction: false,
        style: Default::default(),
        geom: Geom::Point {
            pos: Vec2::new(x, y),
        },
    })
    .unwrap()
    .entities[0]
}

fn dir(axis: Axis, count: &str, spacing: &str) -> LinearDir {
    LinearDir {
        axis,
        count: count.to_owned(),
        spacing: spacing.to_owned(),
        symmetric: false,
    }
}

fn add(s: &mut Sketcher, kind: RecipeKind, sources: &[EntityId]) -> Result<RecipeId, DocError> {
    s.apply(&Command::AddRecipe {
        kind,
        sources: sources.to_vec(),
    })
    .map(|a| a.recipes[0])
}

/// Positions of a recipe's live copies of its (single) source point.
fn copies(s: &Sketcher, r: RecipeId) -> Vec<Vec2> {
    s.document()
        .recipe(r)
        .unwrap()
        .instances()
        .map(|e| s.document().point_pos(e).unwrap())
        .collect()
}

fn near(a: Vec2, x: f64, y: f64) -> bool {
    (a.x - x).abs() < 1e-6 && (a.y - y).abs() < 1e-6
}

fn set(s: &mut Sketcher, n: &str, e: &str) -> Result<(), DocError> {
    s.apply(&Command::SetParameter {
        name: n.to_owned(),
        expr: e.to_owned(),
    })
    .map(|_| ())
}

#[test]
fn linear_pattern_follows_the_source_and_parameters() {
    let mut s = Sketcher::new(Document::new());
    set(&mut s, "n", "3").unwrap();
    set(&mut s, "pitch", "10").unwrap();
    let p = pt(&mut s, 5.0, 5.0);
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::X, "n", "pitch"),
            dir2: None,
        },
        &[p],
    )
    .unwrap();
    let c = copies(&s, r);
    assert_eq!(c.len(), 2);
    assert!(near(c[0], 15.0, 5.0) && near(c[1], 25.0, 5.0));
    // Editing the source moves every copy.
    s.apply(&Command::ModifyEntity {
        id: p,
        geom: Geom::Point {
            pos: Vec2::new(5.0, 8.0),
        },
    })
    .unwrap();
    assert!(near(copies(&s, r)[1], 25.0, 8.0));
    // A parameter change adds a copy, in one undo step; undo restores exactly.
    let before = s.document().clone();
    set(&mut s, "n", "4").unwrap();
    assert_eq!(copies(&s, r).len(), 3);
    s.undo().unwrap();
    // Everything is back exactly; only the ID counter, which never goes
    // back (ADR 0003), has moved on.
    let d = s.document();
    assert_eq!(d.entities(), before.entities());
    assert_eq!(d.recipes(), before.recipes());
    assert_eq!(d.parameters(), before.parameters());
    s.redo().unwrap();
    assert_eq!(copies(&s, r).len(), 3);
}

#[test]
fn shrinking_then_growing_reuses_the_recipes_own_ids() {
    let mut s = Sketcher::new(Document::new());
    set(&mut s, "n", "4").unwrap();
    let p = pt(&mut s, 0.0, 0.0);
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::Y, "n", "2"),
            dir2: None,
        },
        &[p],
    )
    .unwrap();
    let ids: Vec<_> = s.document().recipe(r).unwrap().instances().collect();
    set(&mut s, "n", "2").unwrap();
    assert_eq!(copies(&s, r).len(), 1);
    let next = s.document().next_id();
    // Nothing else may be handed those IDs while they are unused.
    let other = pt(&mut s, 50.0, 50.0);
    assert!(other.get() >= next);
    set(&mut s, "n", "4").unwrap();
    let again: Vec<_> = s.document().recipe(r).unwrap().instances().collect();
    assert_eq!(ids, again, "same IDs come back");
}

#[test]
fn grid_symmetric_and_suppress() {
    let mut s = Sketcher::new(Document::new());
    let p = pt(&mut s, 0.0, 0.0);
    let mut d1 = dir(Axis::X, "3", "10");
    d1.symmetric = true;
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: d1,
            dir2: Some(dir(Axis::Y, "2", "5")),
        },
        &[p],
    )
    .unwrap();
    // 3 x 2 grid minus the source.
    assert_eq!(copies(&s, r).len(), 5);
    assert!(copies(&s, r).iter().any(|c| near(*c, -10.0, 0.0)));
    assert!(copies(&s, r).iter().any(|c| near(*c, 10.0, 5.0)));
    s.apply(&Command::SetInstanceSuppressed {
        id: r,
        index: 0,
        suppressed: true,
    })
    .unwrap();
    assert_eq!(copies(&s, r).len(), 4);
    s.undo().unwrap();
    assert_eq!(copies(&s, r).len(), 5);
    assert!(
        s.apply(&Command::SetInstanceSuppressed {
            id: r,
            index: 99,
            suppressed: true
        })
        .is_err()
    );
}

#[test]
fn circular_pattern_full_and_partial() {
    let mut s = Sketcher::new(Document::new());
    let c = pt(&mut s, 0.0, 0.0);
    let p = pt(&mut s, 10.0, 0.0);
    let r = add(
        &mut s,
        RecipeKind::Circular {
            centre: c,
            count: "4".to_owned(),
            angle: "360".to_owned(),
            symmetric: false,
            rotate: true,
        },
        &[p],
    )
    .unwrap();
    let v = copies(&s, r);
    assert_eq!(v.len(), 3);
    assert!(near(v[0], 0.0, 10.0) && near(v[1], -10.0, 0.0) && near(v[2], 0.0, -10.0));
    // 90 degrees across 3 copies: 0, 45, 90.
    let q = pt(&mut s, 10.0, 0.0);
    let r2 = add(
        &mut s,
        RecipeKind::Circular {
            centre: c,
            count: "3".to_owned(),
            angle: "90".to_owned(),
            symmetric: false,
            rotate: false,
        },
        &[q],
    )
    .unwrap();
    let w = copies(&s, r2);
    assert_eq!(w.len(), 2);
    let k = std::f64::consts::FRAC_1_SQRT_2 * 10.0;
    assert!(near(w[0], k, k) && near(w[1], 0.0, 10.0));
}

#[test]
fn instances_are_driven_and_never_dragged() {
    let mut s = Sketcher::new(Document::new());
    let p = pt(&mut s, 0.0, 0.0);
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::X, "3", "10"),
            dir2: None,
        },
        &[p],
    )
    .unwrap();
    let inst = s.document().recipe(r).unwrap().instances().next().unwrap();
    assert!(matches!(s.begin_drag(inst), Err(DocError::Driven { .. })));
    // Instances take constraints since ADR 0015 (second solve phase).
    s.apply(&Command::AddConstraint {
        constraint: Constraint::Fix { point: inst },
    })
    .unwrap();
    assert!(matches!(
        s.apply(&Command::DeleteEntity { id: inst }),
        Err(DocError::RecipeInUse { .. })
    ));
    // A constraint that refers to an instance keeps the recipe from being removed.
    assert!(s.apply(&Command::RemoveRecipe { id: r }).is_err());
    // A parameter the pattern uses can't be deleted; renaming follows.
    set(&mut s, "k", "3").unwrap();
    let src2 = pt(&mut s, 100.0, 100.0);
    let r2 = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::Y, "k", "4"),
            dir2: None,
        },
        &[src2],
    )
    .unwrap();
    assert!(matches!(
        s.apply(&Command::RemoveParameter {
            name: "k".to_owned()
        }),
        Err(DocError::ParameterInUse { .. })
    ));
    s.apply(&Command::RenameParameter {
        from: "k".to_owned(),
        to: "rows".to_owned(),
    })
    .unwrap();
    match &s.document().recipe(r2).unwrap().kind {
        RecipeKind::Linear { dir1, .. } => assert_eq!(dir1.count, "rows"),
        _ => panic!(),
    }
    // Explode leaves plain geometry.
    s.apply(&Command::ExplodeRecipe { id: r }).unwrap();
    assert!(s.document().driven_by(inst).is_none());
    s.begin_drag(inst).unwrap();
    s.cancel_drag();
}

#[test]
fn limits_and_bad_expressions_are_refused() {
    let mut s = Sketcher::new(Document::new());
    let p = pt(&mut s, 0.0, 0.0);
    let big = |n: &str| RecipeKind::Linear {
        dir1: dir(Axis::X, n, "1"),
        dir2: None,
    };
    assert!(matches!(
        add(&mut s, big("20000"), &[p]),
        Err(DocError::InstanceLimit { .. })
    ));
    assert!(add(&mut s, big("10001"), &[p]).is_ok());
    let mut s = Sketcher::new(Document::new());
    let p = pt(&mut s, 0.0, 0.0);
    assert!(add(&mut s, big("0"), &[p]).is_err());
    assert!(add(&mut s, big("nope"), &[p]).is_err());
    let doc_before = s.document().clone();
    assert!(add(&mut s, big("1 /"), &[p]).is_err());
    assert_eq!(*s.document(), doc_before);
}

#[test]
fn patterns_round_trip_through_the_file() {
    let mut s = Sketcher::new(Document::new());
    let p = pt(&mut s, 1.0, 2.0);
    let c = pt(&mut s, 0.0, 0.0);
    add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::X, "3", "10"),
            dir2: Some(dir(Axis::Y, "2", "5")),
        },
        &[p],
    )
    .unwrap();
    let r = add(
        &mut s,
        RecipeKind::Circular {
            centre: c,
            count: "5".to_owned(),
            angle: "360".to_owned(),
            symmetric: false,
            rotate: true,
        },
        &[p],
    )
    .unwrap();
    s.apply(&Command::SetInstanceSuppressed {
        id: r,
        index: 1,
        suppressed: true,
    })
    .unwrap();
    let text = locus_doc::file::save(s.document()).unwrap();
    let back = locus_doc::file::load(&text).unwrap();
    assert_eq!(&back, s.document());
    assert_eq!(locus_doc::file::save(&back).unwrap(), text);
}

// ── Constraints onto pattern instances: the second solve phase (ADR 0015) ──

fn inst_pt(s: &Sketcher, r: RecipeId, k: usize) -> EntityId {
    s.document().recipe(r).unwrap().instances().nth(k).unwrap()
}

fn row(s: &mut Sketcher) -> (EntityId, RecipeId) {
    set(s, "pitch", "10").unwrap();
    set(s, "n", "3").unwrap();
    let p = pt(s, 0.0, 0.0);
    let r = add(
        s,
        RecipeKind::Linear {
            dir1: dir(Axis::X, "n", "pitch"),
            dir2: None,
        },
        &[p],
    )
    .unwrap();
    (p, r)
}

/// A free point tied to an instance follows it when the pattern changes.
#[test]
fn a_free_point_can_be_made_coincident_with_an_instance() {
    let mut s = Sketcher::new(Document::new());
    let (_, r) = row(&mut s);
    let inst = inst_pt(&s, r, 1);
    let at = s.document().point_pos(inst).unwrap();
    let q = pt(&mut s, 3.0, 4.0);
    s.apply(&Command::AddConstraint {
        constraint: Constraint::Coincident { a: q, b: inst },
    })
    .unwrap();
    assert!(near(s.document().point_pos(q).unwrap(), at.x, at.y));
    // The pattern changes; the constraint holds again after the re-solve.
    set(&mut s, "pitch", "15").unwrap();
    let at = s.document().point_pos(inst).unwrap();
    assert!(near(s.document().point_pos(q).unwrap(), at.x, at.y));
    // One undo step undoes the pitch and the follower together.
    s.undo().unwrap();
    let at = s.document().point_pos(inst).unwrap();
    assert!(near(s.document().point_pos(q).unwrap(), at.x, at.y));
    assert!((at.x - 10.0).abs() < 1e-6 || (at.x - 20.0).abs() < 1e-6);
}

/// Driving and driven dimensions to an instance are exact, not stale.
#[test]
fn dimensions_to_an_instance_are_enforced_and_measured() {
    let mut s = Sketcher::new(Document::new());
    let (_, r) = row(&mut s);
    let inst = inst_pt(&s, r, 1);
    let q = pt(&mut s, 3.0, 4.0);
    let driving = s
        .apply(&Command::AddConstraint {
            constraint: Constraint::Distance {
                a: q,
                b: inst,
                dim: locus_doc::Dimension::driving(5.0),
            },
        })
        .unwrap()
        .constraints[0];
    let d = |s: &Sketcher| {
        (s.document().point_pos(q).unwrap() - s.document().point_pos(inst).unwrap()).length()
    };
    assert!((d(&s) - 5.0).abs() < 1e-6, "{}", d(&s));
    // Changing the pitch keeps the distance.
    set(&mut s, "pitch", "25").unwrap();
    assert!((d(&s) - 5.0).abs() < 1e-6);
    // Switch to a reference dimension: it reports the measured value, and
    // re-measures when the pattern moves the instance.
    s.apply(&Command::SetDriven {
        id: driving,
        driven: true,
    })
    .unwrap();
    let shown = |s: &Sketcher| {
        s.document()
            .constraint(driving)
            .unwrap()
            .dimension()
            .unwrap()
            .value
    };
    assert!((shown(&s) - d(&s)).abs() < 1e-6);
    let before = shown(&s);
    set(&mut s, "pitch", "30").unwrap();
    assert!((shown(&s) - d(&s)).abs() < 1e-6);
    assert!(
        (shown(&s) - before).abs() > 1.0,
        "the measurement followed the pattern"
    );
}

/// Phase 2 holds the pattern and its sources fixed: a constraint that would
/// need them to move is refused with the document untouched.
#[test]
fn a_constraint_that_would_move_the_pattern_is_refused() {
    let mut s = Sketcher::new(Document::new());
    let (p, r) = row(&mut s);
    let inst = inst_pt(&s, r, 1);
    let f = pt(&mut s, 50.0, 50.0);
    s.apply(&Command::AddConstraint {
        constraint: Constraint::Fix { point: f },
    })
    .unwrap();
    let before = s.document().clone();
    let depth = s.editor().can_undo();
    let bad = s.apply(&Command::AddConstraint {
        constraint: Constraint::Distance {
            a: f,
            b: inst,
            dim: locus_doc::Dimension::driving(1.0),
        },
    });
    match bad {
        Err(DocError::PatternHeld {
            instances, sources, ..
        }) => {
            assert_eq!(instances, vec![inst]);
            assert_eq!(sources, vec![p]);
        }
        other => panic!("fixed point and fixed instance cannot satisfy 1 mm: {other:?}"),
    }
    // Nothing changed (a refused command still burns an ID, ADR 0003).
    assert_eq!(s.document().entities(), before.entities());
    assert_eq!(s.document().constraints(), before.constraints());
    assert_eq!(s.editor().can_undo(), depth);
    // The source never moved.
    assert!(near(s.document().point_pos(p).unwrap(), 0.0, 0.0));
}

/// Constraints onto instances survive a save and load, and the instance can
/// be removed only after the constraint is.
#[test]
fn instance_constraints_round_trip_and_guard_the_pattern() {
    let mut s = Sketcher::new(Document::new());
    let (_, r) = row(&mut s);
    let inst = inst_pt(&s, r, 1);
    let q = pt(&mut s, 1.0, 1.0);
    let c = s
        .apply(&Command::AddConstraint {
            constraint: Constraint::Coincident { a: q, b: inst },
        })
        .unwrap()
        .constraints[0];
    let text = locus_doc::file::save(s.document()).unwrap();
    let loaded = Sketcher::new(locus_doc::file::load(&text).unwrap());
    let at = loaded.document().point_pos(inst).unwrap();
    assert!(near(loaded.document().point_pos(q).unwrap(), at.x, at.y));
    // Shrinking the pattern so the instance would go away is refused while
    // the constraint refers to it (nothing is dropped silently).
    assert!(matches!(
        set(&mut s, "n", "2"),
        Err(DocError::EntityInUse { .. })
    ));
    s.apply(&Command::RemoveConstraint { id: c }).unwrap();
    set(&mut s, "n", "2").unwrap();
}

/// Dragging a source moves its copies; the follower catches up when the drag
/// ends, in the same undo step (ADR 0015).
#[test]
fn a_follower_catches_up_after_a_source_drag() {
    let mut s = Sketcher::new(Document::new());
    let (p, r) = row(&mut s);
    let inst = inst_pt(&s, r, 0);
    let q = pt(&mut s, 3.0, 4.0);
    s.apply(&Command::AddConstraint {
        constraint: Constraint::Coincident { a: q, b: inst },
    })
    .unwrap();
    s.begin_drag(p).unwrap();
    s.drag_to(Vec2::new(5.0, 7.0)).unwrap();
    s.end_drag().unwrap();
    let at = s.document().point_pos(inst).unwrap();
    assert!(near(at, 15.0, 7.0), "{at:?}");
    assert!(near(s.document().point_pos(q).unwrap(), at.x, at.y));
    s.undo().unwrap();
    let at = s.document().point_pos(inst).unwrap();
    assert!(near(s.document().point_pos(q).unwrap(), at.x, at.y));
    assert!(near(at, 10.0, 0.0), "{at:?}");
}

/// Circular patterns take constraints the same way.
#[test]
fn a_follower_tracks_a_circular_pattern_instance() {
    let mut s = Sketcher::new(Document::new());
    let c = pt(&mut s, 0.0, 0.0);
    let p = pt(&mut s, 10.0, 0.0);
    set(&mut s, "ang", "90").unwrap();
    let r = add(
        &mut s,
        RecipeKind::Circular {
            centre: c,
            count: "4".to_owned(),
            angle: "ang * 4".to_owned(),
            symmetric: false,
            rotate: true,
        },
        &[p],
    )
    .unwrap();
    let inst = inst_pt(&s, r, 0);
    let q = pt(&mut s, 1.0, 1.0);
    s.apply(&Command::AddConstraint {
        constraint: Constraint::Coincident { a: q, b: inst },
    })
    .unwrap();
    let at = s.document().point_pos(inst).unwrap();
    assert!(near(s.document().point_pos(q).unwrap(), at.x, at.y));
    // Move the pattern's centre point: the follower follows (the centre is
    // held fixed during phase 2 but moves in phase 1 through its own constraints).
    s.apply(&Command::ModifyEntity {
        id: c,
        geom: Geom::Point {
            pos: Vec2::new(5.0, 5.0),
        },
    })
    .unwrap();
    let at = s.document().point_pos(inst).unwrap();
    assert!(near(s.document().point_pos(q).unwrap(), at.x, at.y));
}

// ── Patterning a shape that has an offset (#221) ──

/// A 20 × 10 rectangle of lines and an offset of it, 2 mm outward. Returns
/// the rectangle's lines and the offset recipe.
fn offset_rectangle(s: &mut Sketcher) -> (Vec<EntityId>, RecipeId) {
    let p = [
        pt(s, 0.0, 0.0),
        pt(s, 20.0, 0.0),
        pt(s, 20.0, 10.0),
        pt(s, 0.0, 10.0),
    ];
    let mut lines = Vec::new();
    for i in 0..4 {
        let a = s
            .apply(&Command::AddEntity {
                layer: L,
                construction: false,
                style: Default::default(),
                geom: Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                },
            })
            .unwrap();
        lines.push(a.entities[0]);
    }
    let off = add(
        s,
        RecipeKind::Offset {
            distance: 2.0,
            sharp: true,
            expr: None,
            of: None,
        },
        &lines,
    )
    .unwrap();
    (lines, off)
}

/// The offset's lines (its instances also include their end points).
fn offset_lines(s: &Sketcher, off: RecipeId) -> Vec<EntityId> {
    let doc = s.document();
    doc.recipe(off)
        .unwrap()
        .instances()
        .filter(|e| doc.line(*e).is_some())
        .collect()
}

/// Every curve of a recipe's copies, as their points' x range.
fn copy_xs(s: &Sketcher, r: RecipeId) -> Vec<f64> {
    let doc = s.document();
    doc.recipe(r)
        .unwrap()
        .instances()
        .filter_map(|e| doc.point_pos(e))
        .map(|p| p.x)
        .collect()
}

/// Regression (#221): selecting a profile and its offset and patterning
/// them was refused, because the offset's curves are another recipe's
/// instances (`DocError::Driven`). A pattern may now copy an offset's
/// output; it follows the offset, undoes in one step and round-trips.
#[test]
fn a_profile_and_its_offset_can_be_patterned() {
    let mut s = Sketcher::new(Document::new());
    let (lines, off) = offset_rectangle(&mut s);
    let offset_curves = offset_lines(&s, off);
    assert_eq!(offset_curves.len(), 4);
    let mut sources = lines.clone();
    sources.extend(&offset_curves);
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::X, "3", "40"),
            dir2: None,
        },
        &sources,
    )
    .expect("a pattern may copy an offset's curves");
    // Two copies of 8 lines and their 8 points.
    assert_eq!(s.document().recipe(r).unwrap().instances().count(), 2 * 16);
    let xs = copy_xs(&s, r);
    // The offset reaches x = -2 and 22; its copies 38 … 62 and 78 … 102.
    assert!(xs.iter().any(|x| (x - 38.0).abs() < 1e-6), "{xs:?}");
    assert!(xs.iter().any(|x| (x - 102.0).abs() < 1e-6), "{xs:?}");
    // Changing the offset distance moves the copies of the offset.
    s.apply(&Command::EditRecipe {
        id: off,
        kind: RecipeKind::Offset {
            distance: 3.0,
            sharp: true,
            expr: None,
            of: None,
        },
    })
    .unwrap();
    let xs = copy_xs(&s, r);
    assert!(xs.iter().any(|x| (x - 37.0).abs() < 1e-6), "{xs:?}");
    assert!(!xs.iter().any(|x| (x - 38.0).abs() < 1e-6), "{xs:?}");
    // Round corners change the offset's shape (arcs join the lines): the
    // copies are rebuilt to match, and the file still validates.
    let before = s.document().recipe(r).unwrap().instances().count();
    s.apply(&Command::EditRecipe {
        id: off,
        kind: RecipeKind::Offset {
            distance: 3.0,
            sharp: false,
            expr: None,
            of: None,
        },
    })
    .unwrap();
    let after = s.document().recipe(r).unwrap().instances().count();
    assert!(after > before, "{before} → {after}");
    let arcs = s
        .document()
        .recipe(r)
        .unwrap()
        .instances()
        .filter(|e| s.document().arc(*e).is_some())
        .count();
    assert_eq!(arcs, 2 * 4, "each copy has the offset's four corner arcs");
    // Save → load → save is byte-identical.
    let text = locus_doc::file::save(s.document()).unwrap();
    let back = locus_doc::file::load(&text).unwrap();
    assert_eq!(&back, s.document());
    assert_eq!(locus_doc::file::save(&back).unwrap(), text);
    // Undo steps back through both edits, then removes the pattern.
    s.undo().unwrap();
    s.undo().unwrap();
    s.undo().unwrap();
    assert!(s.document().recipe(r).is_none());
    assert!(s.document().recipe(off).is_some());
}

#[test]
fn an_offset_used_by_a_pattern_cannot_be_removed_but_can_be_exploded() {
    let mut s = Sketcher::new(Document::new());
    let (_, off) = offset_rectangle(&mut s);
    let curves = offset_lines(&s, off);
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::Y, "2", "30"),
            dir2: None,
        },
        &curves,
    )
    .unwrap();
    // Removing the offset would leave the pattern with nothing to copy.
    assert!(matches!(
        s.apply(&Command::RemoveRecipe { id: off }),
        Err(DocError::RecipeInUse { .. })
    ));
    // Exploding it keeps its curves, so the pattern keeps working.
    s.apply(&Command::ExplodeRecipe { id: off }).unwrap();
    assert!(s.document().recipe(r).is_some());
    assert_eq!(s.document().recipe(r).unwrap().instances().count(), 8);
}

#[test]
fn a_mirror_still_refuses_offset_curves() {
    // A mirror's copies are solved, and offset curves aren't solver
    // variables, so a mirror of them could never hold.
    let mut s = Sketcher::new(Document::new());
    let (_, off) = offset_rectangle(&mut s);
    let curves = offset_lines(&s, off);
    let (a, b) = (pt(&mut s, -10.0, 0.0), pt(&mut s, -10.0, 10.0));
    let axis = s
        .apply(&Command::AddEntity {
            layer: L,
            construction: true,
            style: Default::default(),
            geom: Geom::Line { start: a, end: b },
        })
        .unwrap()
        .entities[0];
    assert!(matches!(
        add(&mut s, RecipeKind::Mirror { axis }, &curves),
        Err(DocError::Driven { .. })
    ));
}

/// #364: placed text can be patterned, linearly and round a centre; each
/// copy is a text placed at its instance anchor.
#[test]
fn text_can_be_patterned() {
    use locus_text::{Align, BundledFont, BundledProvider, FontRef};
    for circular in [false, true] {
        let mut s = Sketcher::new(Document::new());
        let a = pt(&mut s, 0.0, 0.0);
        let d = pt(&mut s, 10.0, 0.0);
        let text = locus_doc::TextData::new(
            "Hi",
            FontRef::bundled(BundledFont::Figtree),
            8.0,
            Align::Left,
            1.0,
            &BundledProvider,
        )
        .unwrap();
        let t = s
            .apply(&Command::AddEntity {
                layer: L,
                construction: false,
                style: Default::default(),
                geom: Geom::Text {
                    anchor: a,
                    dir: d,
                    text: Box::new(text),
                },
            })
            .unwrap()
            .entities[0];
        let kind = if circular {
            let c = pt(&mut s, 0.0, -30.0);
            RecipeKind::Circular {
                centre: c,
                count: "4".to_owned(),
                angle: "360".to_owned(),
                symmetric: false,
                rotate: true,
            }
        } else {
            RecipeKind::Linear {
                dir1: dir(Axis::X, "3", "25"),
                dir2: None,
            }
        };
        let r = add(&mut s, kind, &[t]).unwrap_or_else(|e| panic!("circular {circular}: {e}"));
        let doc = s.document();
        let texts = doc
            .recipe(r)
            .unwrap()
            .instances()
            .filter(|e| doc.text(*e).is_some())
            .count();
        assert_eq!(texts, if circular { 3 } else { 2 }, "circular {circular}");
    }
}

/// #367: a circular pattern whose centre is a point of the patterned
/// shape (e.g. a line patterned round its own end, like spokes).
#[test]
fn a_circular_pattern_round_a_point_of_its_own_shape() {
    let mut s = Sketcher::new(Document::new());
    let a = pt(&mut s, 0.0, 0.0);
    let b = pt(&mut s, 10.0, 0.0);
    let l = s
        .apply(&Command::AddEntity {
            layer: L,
            construction: false,
            style: Default::default(),
            geom: Geom::Line { start: a, end: b },
        })
        .unwrap()
        .entities[0];
    let r = add(
        &mut s,
        RecipeKind::Circular {
            centre: a,
            count: "4".to_owned(),
            angle: "360".to_owned(),
            symmetric: false,
            rotate: true,
        },
        &[l],
    )
    .unwrap_or_else(|e| panic!("refused: {e}"));
    let doc = s.document();
    let lines = doc
        .recipe(r)
        .unwrap()
        .instances()
        .filter(|e| doc.line(*e).is_some())
        .count();
    assert_eq!(lines, 3);
}

// ── Construction on recipe outputs (#421) ──

fn construction(s: &Sketcher, id: EntityId) -> bool {
    s.document().entity(id).unwrap().construction
}

/// Regression (#421): an offset's curves can be made construction in one
/// undo step, and stay construction when the offset regenerates.
#[test]
fn offset_curves_can_be_made_construction_and_keep_it() {
    let mut s = Sketcher::new(Document::new());
    let (lines, off) = offset_rectangle(&mut s);
    let curves = offset_lines(&s, off);
    let before = s.document().clone();
    s.apply(&Command::SetConstruction {
        entities: curves.clone(),
        construction: true,
    })
    .expect("recipe outputs may be made construction");
    assert!(curves.iter().all(|c| construction(&s, *c)));
    assert!(lines.iter().all(|l| !construction(&s, *l)), "sources stay");
    assert_eq!(s.editor().undo_label(), Some("Make construction"));
    // Regenerating: a new distance, then a source edit.
    s.apply(&Command::EditRecipe {
        id: off,
        kind: RecipeKind::Offset {
            distance: 3.0,
            sharp: true,
            expr: None,
            of: None,
        },
    })
    .unwrap();
    assert!(curves.iter().all(|c| construction(&s, *c)), "kept on edit");
    let corner = match s.document().entity(lines[1]).unwrap().geom {
        Geom::Line { end, .. } => end,
        _ => unreachable!(),
    };
    s.apply(&Command::ModifyEntity {
        id: corner,
        geom: Geom::Point {
            pos: Vec2::new(25.0, 10.0),
        },
    })
    .unwrap();
    assert!(
        offset_lines(&s, off).iter().all(|c| construction(&s, *c)),
        "kept when the source moves"
    );
    // The flag round-trips through the file.
    let text = locus_doc::file::save(s.document()).unwrap();
    assert_eq!(&locus_doc::file::load(&text).unwrap(), s.document());
    // One undo per step, back to where it started.
    s.undo().unwrap();
    s.undo().unwrap();
    s.undo().unwrap();
    assert_eq!(s.document().entities(), before.entities());
    // Toggling a single offset curve works too.
    s.apply(&Command::ToggleConstruction { id: curves[0] })
        .unwrap();
    assert!(construction(&s, curves[0]));
}

/// Regression (#421): a pattern copy keeps the construction it was given
/// when the pattern regenerates; new copies take the source's.
#[test]
fn a_pattern_copy_keeps_construction_through_regeneration() {
    let mut s = Sketcher::new(Document::new());
    set(&mut s, "n", "3").unwrap();
    let p = pt(&mut s, 5.0, 5.0);
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::X, "n", "10"),
            dir2: None,
        },
        &[p],
    )
    .unwrap();
    let first = inst_pt(&s, r, 0);
    s.apply(&Command::SetConstruction {
        entities: vec![first],
        construction: true,
    })
    .unwrap();
    s.apply(&Command::ModifyEntity {
        id: p,
        geom: Geom::Point {
            pos: Vec2::new(5.0, 8.0),
        },
    })
    .unwrap();
    set(&mut s, "n", "4").unwrap();
    assert!(construction(&s, first), "kept through regeneration");
    let others: Vec<EntityId> = s
        .document()
        .recipe(r)
        .unwrap()
        .instances()
        .filter(|e| *e != first)
        .collect();
    assert_eq!(others.len(), 2);
    assert!(others.iter().all(|e| !construction(&s, *e)));
    // A source and its copies selected together all end up construction:
    // the command is absolute, so no copy is flipped twice.
    let mut all = vec![p, first];
    all.extend(&others);
    s.apply(&Command::SetConstruction {
        entities: all.clone(),
        construction: true,
    })
    .unwrap();
    assert!(all.iter().all(|e| construction(&s, *e)));
    // Making the source normal brings its copies with it.
    s.apply(&Command::SetConstruction {
        entities: vec![p],
        construction: false,
    })
    .unwrap();
    assert!(all.iter().all(|e| !construction(&s, *e)));
}

// ── Patterning a mirrored shape (#472) ──

/// Regression (#472): a mirror's copies were refused as pattern sources
/// (`DocError::Driven`), so the pattern tool's preview stayed empty. A
/// pattern may now copy a mirror's output, picked one for one; the copies
/// follow the source through the mirror, the mirror can't be removed from
/// under the pattern, and a pattern of that pattern stays within the
/// instance limits (§6.2.1).
#[test]
fn a_mirrored_shape_can_be_patterned() {
    let mut s = Sketcher::new(Document::new());
    let (lines, _) = offset_rectangle(&mut s);
    // A vertical mirror line at x = 30: the copy spans x 40 … 60.
    let (a, b) = (pt(&mut s, 30.0, -10.0), pt(&mut s, 30.0, 40.0));
    let axis = s
        .apply(&Command::AddEntity {
            layer: L,
            construction: true,
            style: Default::default(),
            geom: Geom::Line { start: a, end: b },
        })
        .unwrap()
        .entities[0];
    let m = add(&mut s, RecipeKind::Mirror { axis }, &lines).unwrap();
    let mirrored: Vec<EntityId> = {
        let doc = s.document();
        doc.recipe(m)
            .unwrap()
            .instances()
            .filter(|e| doc.line(*e).is_some())
            .collect()
    };
    assert_eq!(mirrored.len(), 4);
    // Three copies running back along x (a negative spacing), and only
    // the picked curves: two of the mirror's four lines.
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::X, "3", "-30"),
            dir2: None,
        },
        &mirrored[..2],
    )
    .expect("a pattern may copy a mirror's curves");
    let lines_copied = |s: &Sketcher| {
        let doc = s.document();
        doc.recipe(r)
            .unwrap()
            .instances()
            .filter(|e| doc.line(*e).is_some())
            .count()
    };
    assert_eq!(
        lines_copied(&s),
        2 * 2,
        "two copies of the two picked lines"
    );
    // Every copied point is a mirrored point 30 or 60 mm back along x.
    let follows = |s: &Sketcher| {
        let doc = s.document();
        let from: Vec<Vec2> = doc
            .recipe(m)
            .unwrap()
            .instances()
            .filter_map(|e| doc.point_pos(e))
            .collect();
        doc.recipe(r)
            .unwrap()
            .instances()
            .filter_map(|e| doc.point_pos(e))
            .all(|p| {
                from.iter()
                    .any(|q| [30.0, 60.0].iter().any(|d| near(p, q.x - d, q.y)))
            })
    };
    assert!(follows(&s));
    // Moving the source moves the mirror, and the pattern follows it.
    let xs = copy_xs(&s, r);
    let Some(Geom::Line { start: p0, .. }) = s.document().entity(lines[0]).map(|e| e.geom.clone())
    else {
        panic!("a source line")
    };
    s.apply(&Command::ModifyEntity {
        id: p0,
        geom: Geom::Point {
            pos: Vec2::new(-5.0, 0.0),
        },
    })
    .unwrap();
    let moved = copy_xs(&s, r);
    assert_ne!(moved, xs, "the copies moved");
    assert!(follows(&s), "and still copy the mirror");
    // The mirror can't go while the pattern copies it.
    assert!(matches!(
        s.apply(&Command::RemoveRecipe { id: m }),
        Err(DocError::RecipeInUse { .. })
    ));
    // A pattern of the pattern works, and is bounded like any other.
    let curves: Vec<EntityId> = {
        let doc = s.document();
        doc.recipe(r)
            .unwrap()
            .instances()
            .filter(|e| doc.line(*e).is_some())
            .collect()
    };
    let rr = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::Y, "2", "50"),
            dir2: None,
        },
        &curves,
    );
    assert!(rr.is_ok(), "{rr:?}");
    assert!(matches!(
        add(
            &mut s,
            RecipeKind::Linear {
                dir1: dir(Axis::Y, "20000", "50"),
                dir2: None,
            },
            &mirrored,
        ),
        Err(DocError::InstanceLimit { .. })
    ));
    // Save → load → save is byte-identical.
    let text = locus_doc::file::save(s.document()).unwrap();
    let back = locus_doc::file::load(&text).unwrap();
    assert_eq!(&back, s.document());
    assert_eq!(locus_doc::file::save(&back).unwrap(), text);
}

/// #446 part 3: a feature whose regeneration fails (here a pattern pushed
/// past the instance limit by a parameter) keeps its last good copies and
/// reports why; the parameter change still applies, and fixing it clears
/// the failure.
#[test]
fn a_failing_feature_keeps_its_copies_and_reports_why() {
    let mut s = Sketcher::new(Document::new());
    s.apply(&Command::SetParameter {
        name: "n".into(),
        expr: "3".into(),
    })
    .unwrap();
    let p = pt(&mut s, 0.0, 0.0);
    let r = add(
        &mut s,
        RecipeKind::Linear {
            dir1: dir(Axis::X, "n", "5"),
            dir2: None,
        },
        &[p],
    )
    .unwrap();
    let copies = |s: &Sketcher| s.document().recipe(r).unwrap().instances().count();
    assert_eq!(copies(&s), 2);
    assert!(s.editor().recipe_failures().is_empty());
    s.apply(&Command::SetParameter {
        name: "n".into(),
        expr: "20000".into(),
    })
    .unwrap();
    assert_eq!(copies(&s), 2, "the last good copies stay");
    let why = s.editor().recipe_failures().get(&r).cloned();
    assert!(why.is_some_and(|w| !w.is_empty()));
    s.apply(&Command::SetParameter {
        name: "n".into(),
        expr: "4".into(),
    })
    .unwrap();
    assert_eq!(copies(&s), 3);
    assert!(s.editor().recipe_failures().is_empty());
}

/// Regression (#515): changing an offset regenerated its curves, so the
/// region between a shape and its offset got a new key and lost its fill
/// and gradient. The fill now follows the region, in the same undo step.
#[test]
fn a_fill_bounded_by_an_offset_survives_editing_it() {
    use locus_doc::gradient::Gradient;
    use locus_doc::region_fill::RegionFill;
    let mut s = Sketcher::new(Document::new());
    let (_, off) = offset_rectangle(&mut s);
    let ring_of = |s: &Sketcher| {
        let curves = offset_lines(s, off);
        s.regions()
            .iter()
            .position(|r| {
                r.key
                    .bounds
                    .iter()
                    .any(|b| curves.iter().any(|c| c.get() == *b))
                    && r.holes.len() == 1
            })
            .expect("the ring between the rectangle and its offset")
    };
    let ring = s.regions()[ring_of(&s)].key.clone();
    let fill = RegionFill {
        fill: locus_doc::Fill::Colour([200, 30, 30]),
        opacity: 1.0,
        gradient: Some(Box::new(Gradient::linear_from([200, 30, 30]))),
        halftone: None,
    };
    s.apply(&Command::SetRegionFill {
        regions: vec![ring],
        fill: Some(fill.clone()),
    })
    .unwrap();
    let edits = [
        RecipeKind::Offset {
            distance: 3.0,
            sharp: true,
            expr: None,
            of: None,
        },
        // Round corners: new arcs, so the ring's bounding curves change.
        RecipeKind::Offset {
            distance: 3.0,
            sharp: false,
            expr: None,
            of: None,
        },
        RecipeKind::Offset {
            distance: 4.5,
            sharp: false,
            expr: None,
            of: None,
        },
    ];
    for kind in edits {
        s.apply(&Command::EditRecipe {
            id: off,
            kind: kind.clone(),
        })
        .unwrap();
        let i = ring_of(&s);
        assert_eq!(
            s.region_fills()[i].as_ref(),
            Some(&fill),
            "the ring keeps its fill after {kind:?}"
        );
        assert_eq!(
            s.document().region_fills().len(),
            1,
            "one stored fill, moved, not copied"
        );
    }
    // Undo puts each step back, fill included.
    s.undo().unwrap();
    let i = ring_of(&s);
    assert_eq!(s.region_fills()[i].as_ref(), Some(&fill));
}
