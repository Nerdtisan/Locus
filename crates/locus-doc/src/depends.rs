// SPDX-License-Identifier: AGPL-3.0-or-later

//! What joined shapes and recipes are made from (#939; SPEC §6.2, §6.3).
//!
//! Recipes used to take only what older recipes made, so no walk of them could
//! go round. An offset of a joined shape breaks that: the shape may name, or
//! follow, curves the offset made. This is the one place that walks both kinds,
//! so Mirror and Pattern can join it later.

use crate::boolean::{Boolean, result_of};
use crate::document::Document;
use crate::error::DocError;
use crate::follow::Source;
use crate::ids::{BooleanId, EntityId, RecipeId};
use crate::recipe::RecipeKind;
use crate::region_fill::interior_point;
use locus_region::RegionKey;
use std::collections::{BTreeMap, BTreeSet};

/// What a command says when it would make a loop.
pub(crate) const LOOP: &str = "A joined shape can't use an offset made from it";

/// A joined shape or a recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Node {
    Boolean(BooleanId),
    Recipe(RecipeId),
}

/// Whether `start` is made, through any number of steps, from something made
/// from `start`. Every node is visited once, so a loop elsewhere ends too.
pub(crate) fn on_itself(doc: &Document, start: Node) -> bool {
    reaches(doc, &doc.driven_entities(), start, start)
}

/// The curves made from the joined shape `id`: its offsets' copies and all
/// that is built on those (#939). The shape ignores them when it looks for
/// its sources and its holes, or an offset inside it would cut it up, move
/// it, and be made again.
pub(crate) fn made_from_shape(doc: &Document, id: BooleanId) -> BTreeSet<u64> {
    let joined = doc
        .recipes()
        .values()
        .any(|r| matches!(r.kind, RecipeKind::Offset { of: Some(_), .. }));
    if !joined {
        return BTreeSet::new();
    }
    let driven = doc.driven_entities();
    doc.recipes()
        .iter()
        .filter(|(rid, _)| reaches(doc, &driven, Node::Recipe(**rid), Node::Boolean(id)))
        .flat_map(|(_, r)| r.instances().map(EntityId::get))
        .collect()
}

/// `b`, an edit of joined shape `id`, as it would be had the shape no offset
/// (#939): a piece its offset cut off an area is that area, and the offset's
/// own outlines are not followed.
///
/// # Errors
/// [`DocError::Invalid`] ([`LOOP`]) when a pick is an area that only the
/// offset makes.
pub(crate) fn without_own(doc: &Document, id: BooleanId, b: &Boolean) -> Result<Boolean, DocError> {
    let own = made_from_shape(doc, id);
    let mut b = b.clone();
    if own.is_empty() {
        return Ok(b);
    }
    if let Some(f) = &mut b.follow {
        for side in [&mut f.targets, &mut f.tools] {
            side.retain_mut(|s| match s {
                Source::Shape { outline, holes } => {
                    holes.retain(|h| !h.iter().all(|c| own.contains(c)));
                    !outline.iter().all(|c| own.contains(c))
                }
                Source::Region(_) => true,
            });
        }
    }
    let cut = |k: &RegionKey| k.bounds.iter().any(|c| own.contains(c));
    if !b.targets.iter().chain(&b.tools).any(cut) {
        return Ok(b);
    }
    let looped = || DocError::Invalid(LOOP.to_owned());
    let now = crate::regions::regions(doc);
    let mut bare = doc.clone();
    for c in &own {
        bare.entities.remove(EntityId::new(*c));
    }
    let clean = crate::regions::regions(&bare);
    for side in [&mut b.targets, &mut b.tools] {
        let mut out: Vec<RegionKey> = Vec::new();
        for k in side.iter() {
            let k = if cut(k) {
                let piece = now.iter().find(|r| r.key == *k).ok_or_else(looped)?;
                let at = interior_point(piece).ok_or_else(looped)?;
                let layer = crate::regions::layer_of(doc, piece);
                clean
                    .iter()
                    .filter(|r| {
                        result_of(&bare, &r.key).is_none()
                            && crate::regions::layer_of(&bare, r) == layer
                            && r.contains(at)
                    })
                    .min_by(|a, b| a.area().abs().total_cmp(&b.area().abs()))
                    .ok_or_else(looped)?
                    .key
                    .clone()
            } else {
                k.clone()
            };
            if !out.contains(&k) {
                out.push(k);
            }
        }
        *side = out;
    }
    Ok(b)
}

/// Whether `from` is made, through one or more steps, from `target`.
fn reaches(
    doc: &Document,
    driven: &BTreeMap<EntityId, RecipeId>,
    from: Node,
    target: Node,
) -> bool {
    let mut stack = made_from(doc, driven, from);
    let mut seen = BTreeSet::new();
    while let Some(next) = stack.pop() {
        if next == target {
            return true;
        }
        if seen.insert(next) {
            stack.extend(made_from(doc, driven, next));
        }
    }
    false
}

/// What `node` is made from directly. `driven` is which recipe made which
/// entity.
fn made_from(doc: &Document, driven: &BTreeMap<EntityId, RecipeId>, node: Node) -> Vec<Node> {
    let owner = |id: u64| driven.get(&EntityId::new(id)).map(|r| Node::Recipe(*r));
    match node {
        Node::Boolean(id) => {
            let Some(b) = doc.boolean(id) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for key in picked_from(b) {
                match result_of(doc, key) {
                    Some(used) => out.push(Node::Boolean(used)),
                    None => out.extend(key.bounds.iter().filter_map(|id| owner(*id))),
                }
            }
            for source in b.follow.iter().flat_map(|f| f.sources()) {
                if let Source::Shape { outline, holes } = source {
                    let curves = outline.iter().chain(holes.iter().flatten());
                    out.extend(curves.filter_map(|id| owner(*id)));
                }
            }
            out
        }
        Node::Recipe(id) => {
            let Some(r) = doc.recipe(id) else {
                return Vec::new();
            };
            if let RecipeKind::Offset { of: Some(of), .. } = r.kind {
                return vec![Node::Boolean(of)];
            }
            r.sources
                .iter()
                .chain(&r.kind.references())
                .filter_map(|e| owner(e.get()))
                .collect()
        }
    }
}

/// The regions that say what `b` was made from. A boolean's `targets` also
/// name whatever pieces have since been drawn across those, so they count
/// only where nothing better was kept: a follow keeps its shapes, and a
/// picked boolean its picks.
fn picked_from(b: &Boolean) -> Vec<&RegionKey> {
    if let Some(f) = &b.follow {
        return f
            .sources()
            .filter_map(|s| match s {
                Source::Region(k) => Some(k),
                Source::Shape { .. } => None,
            })
            .collect();
    }
    match &b.picked {
        Some(p) => p.targets.iter().chain(&p.tools).map(|a| &a.key).collect(),
        None => b.targets.iter().chain(&b.tools).collect(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::boolean::BooleanResult;
    use crate::entity::Geom;
    use crate::follow::Follow;
    use crate::recipe::Recipe;
    use crate::testutil::{add, line, pt};
    use crate::{Command, DocError, Editor};
    use locus_region::BoolOp;

    fn key(ids: &[u64]) -> RegionKey {
        RegionKey {
            bounds: ids.to_vec(),
            index: 0,
        }
    }

    fn joined(doc: &mut Document, targets: Vec<RegionKey>) -> BooleanId {
        let id = BooleanId::new(doc.alloc_id().unwrap());
        doc.booleans.insert(
            id,
            Boolean {
                op: BoolOp::Union,
                targets,
                tools: Vec::new(),
                result: Some(BooleanResult {
                    style: Default::default(),
                    keep_sources: false,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            },
        );
        id
    }

    fn circle(doc: &mut Document, x: f64) -> u64 {
        let c = pt(doc, x, 0.0);
        add(
            doc,
            Geom::Circle {
                center: c,
                radius: 5.0,
            },
        )
        .get()
    }

    /// An offset of `of` that has made one line, as regeneration will.
    fn offset(doc: &mut Document, of: BooleanId) -> (RecipeId, u64) {
        let a = pt(doc, 0.0, 40.0);
        let b = pt(doc, 10.0, 40.0);
        let made = line(doc, a, b);
        let id = RecipeId::new(doc.alloc_id().unwrap());
        doc.recipes.insert(
            id,
            Recipe {
                kind: RecipeKind::Offset {
                    distance: 1.0,
                    sharp: true,
                    expr: None,
                    of: Some(of),
                },
                sources: Vec::new(),
                pool: vec![vec![made]],
                active: 1,
                suppressed: Default::default(),
                constraints: Vec::new(),
                feature_suppressed: false,
                include_fill: false,
                include_style: true,
                offset_style: None,
            },
        );
        (id, made.get())
    }

    #[test]
    fn a_shape_and_its_offset_are_no_loop_until_the_shape_uses_it() {
        let mut doc = Document::new();
        let c = circle(&mut doc, 0.0);
        let shape = joined(&mut doc, vec![key(&[c])]);
        let (recipe, made) = offset(&mut doc, shape);
        assert!(!on_itself(&doc, Node::Boolean(shape)));
        assert!(!on_itself(&doc, Node::Recipe(recipe)));

        doc.booleans.get_mut(&shape).unwrap().targets = vec![key(&[c]), key(&[made])];
        assert!(on_itself(&doc, Node::Boolean(shape)));
        assert!(on_itself(&doc, Node::Recipe(recipe)));
    }

    #[test]
    fn a_followed_outline_or_a_pick_makes_the_loop_too() {
        let mut doc = Document::new();
        let c = circle(&mut doc, 0.0);
        let shape = joined(&mut doc, vec![key(&[c])]);
        let (_, made) = offset(&mut doc, shape);
        let mut followed = doc.clone();
        followed.booleans.get_mut(&shape).unwrap().follow = Some(Follow {
            targets: vec![Source::Shape {
                outline: vec![made],
                holes: Vec::new(),
            }],
            tools: Vec::new(),
        });
        assert!(on_itself(&followed, Node::Boolean(shape)));

        doc.booleans.get_mut(&shape).unwrap().picked = Some(crate::boolean::Picked {
            removes: Vec::new(),
            targets: vec![crate::boolean::PickedArea {
                key: key(&[made]),
                left: Vec::new(),
            }],
            tools: Vec::new(),
        });
        assert!(on_itself(&doc, Node::Boolean(shape)));
    }

    #[test]
    fn a_loop_through_a_second_shape_is_found() {
        let mut doc = Document::new();
        let c = circle(&mut doc, 0.0);
        let first = joined(&mut doc, vec![key(&[c])]);
        let (recipe, made) = offset(&mut doc, first);
        let second = joined(&mut doc, vec![key(&[made])]);
        assert!(!on_itself(&doc, Node::Boolean(second)));

        doc.booleans.get_mut(&first).unwrap().targets = vec![key(&[second.get()])];
        assert!(on_itself(&doc, Node::Boolean(first)));
        assert!(on_itself(&doc, Node::Boolean(second)));
        assert!(on_itself(&doc, Node::Recipe(recipe)));
        // Something beside the loop is not on it.
        let other = joined(&mut doc, vec![key(&[second.get()])]);
        assert!(!on_itself(&doc, Node::Boolean(other)));
    }

    /// A shape, its offset, and a second shape made of the offset's copies.
    fn chain() -> (Document, BooleanId, RecipeId, u64, BooleanId) {
        let mut doc = Document::new();
        let c = circle(&mut doc, 0.0);
        let first = joined(&mut doc, vec![key(&[c])]);
        let (recipe, made) = offset(&mut doc, first);
        let second = joined(&mut doc, vec![key(&[made])]);
        (doc, first, recipe, made, second)
    }

    fn refused(ed: &mut Editor, cmd: &Command) {
        let before = ed.document().clone();
        let err = ed.apply(cmd).unwrap_err();
        assert!(matches!(&err, DocError::Invalid(m) if m == LOOP), "{err:?}");
        assert_eq!(ed.document(), &before);
    }

    #[test]
    fn a_command_that_would_make_a_loop_is_refused_and_changes_nothing() {
        let (doc, first, recipe, made, second) = chain();
        let mut ed = Editor::new(doc);
        let mut own = ed.document().boolean(first).unwrap().clone();
        own.targets.push(key(&[made]));
        refused(
            &mut ed,
            &Command::EditBoolean {
                id: first,
                boolean: own,
            },
        );
        refused(
            &mut ed,
            &Command::EditRecipe {
                id: recipe,
                kind: RecipeKind::Offset {
                    distance: 1.0,
                    sharp: true,
                    expr: None,
                    of: Some(second),
                },
            },
        );
    }

    /// Opening a file never fails on a loop: the offset keeps its last copies.
    #[test]
    fn a_file_with_a_loop_still_opens() {
        let (mut doc, first, _, made, _) = chain();
        doc.booleans.get_mut(&first).unwrap().targets = vec![key(&[made])];
        let text = crate::file::save(&doc).unwrap();
        assert_eq!(crate::file::load(&text).unwrap(), doc);
    }
}
