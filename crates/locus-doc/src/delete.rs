// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deleting a selection (SPEC §4 rule 5, §11).
//!
//! [`Command::DeleteEntity`] refuses while anything still references the
//! entity, so a user-level "delete" has to say what goes with it. This plans
//! that as one [`Command::Compound`] — a single undo step: the selected
//! entities, everything built on them (a deleted point takes its lines), the
//! constraints that mention any of them, and the points the removed curves
//! leave orphaned.
//!
//! Recipes go with them (#365): deleting a recipe's output (an offset, a
//! pattern copy) removes that recipe, and deleting a source removes the
//! recipes built on it, and any recipe built on their output in turn.
//!
//! **Helpers** (#603) go with the shape a tool made them for: a centre
//! rectangle's diagonal and centre, a polygon's circle and centre, a 2-point
//! circle's diameter, a 3-point circle's points and a text's baseline. They
//! are recognised by structure, not by a stored link, so older files work
//! too: construction curves tied to the deleted shape exactly as its tool
//! ties them ([`helpers`]). A helper something else uses stays. The same
//! structure drawn by hand counts as well, as nothing tells it apart.

use crate::command::Command;
use crate::constraint::Constraint;
use crate::document::Document;
use crate::entity::{EntityKind, Geom};
use crate::ids::{ConstraintId, EntityId, RecipeId};
use locus_geom::{EXPORT_TOL, Vec2};
use std::collections::BTreeSet;

/// A planned delete: the one-step command, and the recipes it removes that
/// were picked only through a source (the UI asks before those, #365).
#[derive(Debug, Clone, PartialEq)]
pub struct DeletePlan {
    pub command: Command,
    /// Recipes removed because something they are built on goes.
    pub dependent_recipes: Vec<RecipeId>,
}

/// Plans deleting `ids`; `None` when none of them exists. Unknown IDs are
/// ignored. Refusals that only the document can know (a locked layer, an
/// entity owned by a pattern recipe) surface when the command is applied.
#[must_use]
pub fn delete_entities(doc: &Document, ids: &[EntityId]) -> Option<Command> {
    delete_plan(doc, ids).map(|p| p.command)
}

/// [`delete_entities`] with the recipes it takes along (#365).
#[must_use]
pub fn delete_plan(doc: &Document, ids: &[EntityId]) -> Option<DeletePlan> {
    let mut gone: BTreeSet<EntityId> = ids
        .iter()
        .copied()
        .filter(|i| doc.entity(*i).is_some())
        .collect();
    if gone.is_empty() {
        return None;
    }
    // A picked recipe output means "remove that recipe".
    let picked_recipes: BTreeSet<RecipeId> =
        gone.iter().filter_map(|i| doc.driven_by(*i)).collect();
    let mut recipes: BTreeSet<RecipeId> = BTreeSet::new();
    // Everything built on a doomed entity goes too: entities that use it,
    // and recipes that use it or own it, whose outputs then go as well.
    let mut queue: Vec<EntityId> = gone.iter().copied().collect();
    while let Some(id) = queue.pop() {
        for dep in doc.dependents(id).0 {
            if gone.insert(dep) {
                queue.push(dep);
            }
        }
        for rid in doc.recipes_involving(id) {
            if recipes.insert(rid)
                && let Some(r) = doc.recipe(rid)
            {
                for inst in r.instances() {
                    if gone.insert(inst) {
                        queue.push(inst);
                    }
                }
            }
        }
    }
    // A removed recipe's outputs go with the recipe, not one by one.
    let owned: BTreeSet<EntityId> = recipes
        .iter()
        .filter_map(|r| doc.recipe(*r))
        .flat_map(|r| r.instances().collect::<Vec<_>>())
        .collect();
    let recipe_constraints: BTreeSet<ConstraintId> = recipes
        .iter()
        .filter_map(|r| doc.recipe(*r))
        .flat_map(|r| r.constraints.iter().copied())
        .collect();
    let (curves, loose) = helpers(doc, &gone);
    gone.extend(curves);
    // Points only the doomed curves used would be left dangling.
    let curve_points: BTreeSet<EntityId> = gone
        .iter()
        .filter_map(|i| doc.entity(*i))
        .flat_map(|e| e.geom.point_refs())
        .collect();
    for p in curve_points {
        if !gone.contains(&p) && doc.dependents(p).0.iter().all(|e| gone.contains(e)) {
            gone.insert(p);
        }
    }
    // Helpers' own points, unless something else uses them.
    for p in loose {
        if !gone.contains(&p) && unused(doc, p, &gone) {
            gone.insert(p);
        }
    }
    let mut constraints: BTreeSet<ConstraintId> = BTreeSet::new();
    for id in &gone {
        constraints.extend(doc.dependents(*id).1);
    }
    constraints.retain(|c| !recipe_constraints.contains(c));
    // Recipes built on another's output first, so each removal is allowed.
    let mut order: Vec<RecipeId> = Vec::new();
    let mut left: Vec<RecipeId> = recipes.iter().copied().collect();
    while !left.is_empty() {
        let before = left.len();
        left.retain(|rid| {
            let outs: Vec<EntityId> = doc
                .recipe(*rid)
                .map(|r| r.instances().collect())
                .unwrap_or_default();
            let used_by_left = recipes.iter().any(|other| {
                other != rid
                    && !order.contains(other)
                    && doc
                        .recipe(*other)
                        .is_some_and(|o| outs.iter().any(|i| o.inputs(doc).contains(i)))
            });
            if used_by_left {
                true
            } else {
                order.push(*rid);
                false
            }
        });
        if left.len() == before {
            // A cycle can't happen; keep going rather than loop.
            order.append(&mut left);
        }
    }
    // Curves first, points last: a point is removable once its curves are.
    let (points, curves): (Vec<EntityId>, Vec<EntityId>) = gone
        .iter()
        .filter(|i| !owned.contains(i))
        .partition(|i| doc.entity(**i).map(|e| e.geom.kind()) == Some(EntityKind::Point));
    let commands = constraints
        .into_iter()
        .map(|id| Command::RemoveConstraint { id })
        .chain(order.iter().map(|id| Command::RemoveRecipe { id: *id }))
        .chain(
            curves
                .into_iter()
                .chain(points)
                .map(|id| Command::DeleteEntity { id }),
        )
        .collect();
    Some(DeletePlan {
        command: Command::Compound {
            label: "Delete".to_owned(),
            commands,
        },
        dependent_recipes: order
            .into_iter()
            .filter(|r| !picked_recipes.contains(r))
            .collect(),
    })
}

/// The construction curves that tools made for the curves in `gone`, and
/// points that were only there for them. A curve is listed only if nothing
/// but the deleted shape uses it; the points still have to be checked.
fn helpers(doc: &Document, gone: &BTreeSet<EntityId>) -> (Vec<EntityId>, Vec<EntityId>) {
    let shape: Vec<(EntityId, &crate::entity::Entity)> = gone
        .iter()
        .filter_map(|i| doc.entity(*i).map(|e| (*i, e)))
        .filter(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
        .collect();
    let points: BTreeSet<EntityId> = shape
        .iter()
        .flat_map(|(_, e)| e.geom.point_refs())
        .collect();
    // How many of the shape's own curves end at a point.
    let ends = |p: EntityId| {
        shape
            .iter()
            .filter(|(_, e)| !e.construction && e.geom.point_refs().contains(&p))
            .count()
    };
    let (mut curves, mut loose) = (Vec::new(), Vec::new());
    for (id, e) in doc.entities().iter() {
        let tied = e.construction
            && !gone.contains(&id)
            // A locked or other layer's curve isn't this shape's.
            && shape.iter().any(|(_, s)| s.layer == e.layer)
            && doc.driven_by(id).is_none()
            && doc.recipes_involving(id).is_empty();
        if !tied {
            continue;
        }
        let used: Vec<&Constraint> = doc
            .dependents(id)
            .1
            .into_iter()
            .filter_map(|c| doc.constraint(c))
            .collect();
        let mid = used.iter().find_map(|c| match c {
            Constraint::Midpoint { point, line } if *line == id => Some(*point),
            _ => None,
        });
        let made = match e.geom {
            Geom::Line { start, end } => {
                // A text's baseline.
                let text = shape.iter().any(|(_, s)| {
                    matches!(s.geom, Geom::Text { anchor, dir, .. }
                        if anchor == start && dir == end)
                });
                // A centre rectangle's diagonal: its ends are corners.
                let diagonal = mid.is_some() && ends(start) >= 2 && ends(end) >= 2;
                // A 2-point circle's diameter, through its centre.
                let diameter = mid.is_some_and(|m| {
                    shape
                        .iter()
                        .any(|(_, s)| matches!(s.geom, Geom::Circle { center, .. } if center == m))
                });
                text || diagonal || diameter
            }
            Geom::Circle { .. } => {
                // A polygon's circle: through its corners, or touched by its
                // sides, three or more.
                let n = used
                    .iter()
                    .filter(|c| match c {
                        Constraint::PointOnCurve { point, curve } => {
                            *curve == id && points.contains(point)
                        }
                        Constraint::Tangent { a, b } => {
                            (*b == id && gone.contains(a)) || (*a == id && gone.contains(b))
                        }
                        _ => false,
                    })
                    .count();
                n >= 3
            }
            _ => false,
        };
        if !made || !doc.dependents(id).0.iter().all(|d| gone.contains(d)) {
            continue;
        }
        let own = e.geom.point_refs();
        let inside = |q: &EntityId| {
            *q == id || gone.contains(q) || points.contains(q) || own.contains(q) || mid == Some(*q)
        };
        if used.iter().all(|c| c.references().iter().all(inside)) {
            curves.push(id);
            loose.extend(own.into_iter().chain(mid));
        }
    }
    // A 3-point circle's three points, on it and nothing else.
    for (id, e) in &shape {
        if e.construction || !matches!(e.geom, Geom::Circle { .. }) {
            continue;
        }
        let on: BTreeSet<EntityId> = doc
            .dependents(*id)
            .1
            .into_iter()
            .filter_map(|c| match doc.constraint(c) {
                Some(Constraint::PointOnCurve { point, curve }) if curve == id => Some(*point),
                _ => None,
            })
            .collect();
        let free = |p: &EntityId| doc.dependents(*p).0.is_empty() && unused(doc, *p, gone);
        if on.len() == 3 && on.iter().all(free) {
            loose.extend(on);
        }
    }
    (curves, loose)
}

/// Does nothing but what is in `gone` use point `p`? Being fixed at the
/// origin, as a tool does to a point placed there (#335), doesn't count.
fn unused(doc: &Document, p: EntityId, gone: &BTreeSet<EntityId>) -> bool {
    let (entities, constraints) = doc.dependents(p);
    let at_origin = || {
        doc.point_pos(p)
            .is_some_and(|q| q.distance(Vec2::ZERO) <= EXPORT_TOL)
    };
    entities.iter().all(|e| gone.contains(e))
        && doc.recipes_involving(p).is_empty()
        && constraints
            .into_iter()
            .filter_map(|c| doc.constraint(c))
            .all(|c| match c {
                Constraint::Fix { .. } => at_origin(),
                // Tied to something that goes, and to nothing that stays.
                c => {
                    let mut others = c.references().into_iter().filter(|q| *q != p);
                    others.any(|q| gone.contains(&q))
                        && c.references().iter().all(|q| *q == p || gone.contains(q))
                }
            })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::command::Editor;

    fn add(ed: &mut Editor, geom: Geom) -> EntityId {
        ed.apply(&Command::AddEntity {
            layer: Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    }

    /// Two lines sharing the middle point, the first horizontal.
    fn polyline(ed: &mut Editor) -> ([EntityId; 3], [EntityId; 2]) {
        let p = [(0.0, 0.0), (4.0, 0.0), (4.0, 3.0)].map(|(x, y)| {
            add(
                ed,
                Geom::Point {
                    pos: Vec2::new(x, y),
                },
            )
        });
        let l0 = add(
            ed,
            Geom::Line {
                start: p[0],
                end: p[1],
            },
        );
        let l1 = add(
            ed,
            Geom::Line {
                start: p[1],
                end: p[2],
            },
        );
        ed.apply(&Command::AddConstraint {
            constraint: Constraint::Horizontal { line: l0 },
        })
        .unwrap();
        (p, [l0, l1])
    }

    #[test]
    fn deleting_a_line_takes_its_constraints_and_private_points_in_one_step() {
        let mut ed = Editor::new(Document::new());
        let (p, l) = polyline(&mut ed);
        let before = ed.document().clone();
        let cmd = delete_entities(ed.document(), &[l[0]]).unwrap();
        ed.apply(&cmd).unwrap();
        assert!(ed.document().entity(l[0]).is_none());
        assert!(ed.document().constraints().is_empty());
        assert!(ed.document().entity(p[0]).is_none(), "private endpoint");
        assert!(
            ed.document().entity(p[1]).is_some(),
            "shared endpoint stays"
        );
        assert!(ed.document().entity(l[1]).is_some());
        // A single undo restores everything: it was one step.
        ed.undo().unwrap();
        let mut now = ed.document().clone();
        now.next_id = before.next_id;
        assert_eq!(now, before);
    }

    #[test]
    fn deleting_a_shared_point_takes_both_lines() {
        let mut ed = Editor::new(Document::new());
        let (p, l) = polyline(&mut ed);
        let cmd = delete_entities(ed.document(), &[p[1]]).unwrap();
        ed.apply(&cmd).unwrap();
        for id in [p[0], p[1], p[2], l[0], l[1]] {
            assert!(ed.document().entity(id).is_none());
        }
        assert!(ed.document().constraints().is_empty());
    }

    /// #365: deleting an offset's output removes the offset; deleting its
    /// source removes the source and the offset (and a pattern of the
    /// offset) in one undo step.
    #[test]
    fn deleting_an_offset_or_its_source_takes_the_recipes() {
        use crate::recipe::{Axis, LinearDir, RecipeKind};
        use crate::solve::Sketcher;
        let build = || {
            let mut ed = Editor::new(Document::new());
            let (_, lines) = polyline(&mut ed);
            let mut sk = Sketcher::new(ed.document().clone());
            let off = sk
                .apply(&Command::AddRecipe {
                    kind: RecipeKind::Offset {
                        distance: 2.0,
                        sharp: true,
                        expr: None,
                        of: None,
                    },
                    sources: lines.to_vec(),
                })
                .unwrap()
                .recipes[0];
            (sk, lines, off)
        };
        // The output: only the offset goes.
        let (mut sk, lines, off) = build();
        let out: EntityId = sk
            .document()
            .recipe(off)
            .unwrap()
            .instances()
            .next()
            .unwrap();
        let plan = delete_plan(sk.document(), &[out]).unwrap();
        assert!(plan.dependent_recipes.is_empty(), "the user picked it");
        sk.apply(&plan.command).unwrap();
        assert!(sk.document().recipes().is_empty());
        assert!(lines.iter().all(|l| sk.document().entity(*l).is_some()));
        // The source, with a pattern of the offset on top: everything goes.
        let (mut sk, lines, off) = build();
        let outs: Vec<EntityId> = sk.document().recipe(off).unwrap().instances().collect();
        sk.apply(&Command::AddRecipe {
            kind: RecipeKind::Linear {
                dir1: LinearDir {
                    axis: Axis::X,
                    count: "2".to_owned(),
                    spacing: "50".to_owned(),
                    symmetric: false,
                },
                dir2: None,
            },
            sources: outs,
        })
        .unwrap();
        let plan = delete_plan(sk.document(), &[lines[0]]).unwrap();
        assert_eq!(
            plan.dependent_recipes.len(),
            2,
            "the offset and the pattern"
        );
        sk.apply(&plan.command).unwrap();
        assert!(sk.document().recipes().is_empty());
        assert!(sk.document().entity(lines[0]).is_none());
        // One undo step brings it all back.
        sk.undo().unwrap();
        assert_eq!(sk.document().recipes().len(), 2);
    }

    #[test]
    fn nothing_to_delete_is_none() {
        let doc = Document::new();
        assert!(delete_entities(&doc, &[]).is_none());
        assert!(delete_entities(&doc, &[EntityId::new(42)]).is_none());
    }
}
