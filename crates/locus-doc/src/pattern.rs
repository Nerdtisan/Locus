// SPDX-License-Identifier: AGPL-3.0-or-later

//! Linear and circular patterns (SPEC §6.2.1, #168, #169, ADR 0011).
//!
//! The copies are ordinary entities with the recipe's own IDs (see the ID
//! policy in `crate::recipe`) but they are not solver variables: after every
//! command and solve, [`regenerate`] re-evaluates the pattern's expressions,
//! creates or removes copies to match the count, and writes every copy's
//! positions from its sources' solved positions, in the same undo step.

use crate::command::{Patch, record};
use crate::document::Document;
use crate::entity::{Entity, EntityKind};
use crate::error::DocError;
use crate::ids::{EntityId, RecipeId};
use crate::recipe::{self, MAX_INSTANCE_ENTITIES, MAX_INSTANCES, Recipe, RecipeKind};
use std::collections::BTreeSet;

/// Bring recipe `rid`'s copies in line with the document: right number of
/// copies, right IDs, right positions. A pattern whose expressions don't
/// evaluate right now (a source was deleted, say) is left as it is; the
/// command that caused it is refused elsewhere.
pub(crate) fn regenerate(
    doc: &mut Document,
    rid: RecipeId,
    patches: &mut Vec<Patch>,
) -> Result<(), DocError> {
    let Some(r) = doc.recipe(rid).cloned() else {
        return Ok(());
    };
    if !r.kind.is_pattern() {
        return Ok(());
    }
    let mut next = r.clone();
    next.sources = effective_sources(doc, rid, &r.sources);
    // Nothing left to copy (an offset that makes no curves now): the
    // pattern goes with its copies.
    if next.sources.is_empty() {
        for k in 0..r.pool.len() {
            if r.is_live(k) {
                remove_copy(doc, &r.pool[k], patches)?;
            }
        }
        record(
            doc,
            patches,
            Patch::Recipe {
                id: rid,
                before: Some(r),
                after: None,
            },
        );
        return Ok(());
    }
    // A count or spacing that no longer evaluates is the feature's failure
    // (#446): reported, with the last good copies kept by the caller.
    let slots = recipe::slots(doc, &next.kind, &next.sources)?;
    let cl: Vec<EntityId> = recipe::copied(doc, &next.kind, &next.sources)
        .into_iter()
        .collect();
    // Each copy maps the closure by position, so when its size changes (an
    // offset's output changed shape) the old copies can't be reused: remove
    // them and start a fresh pool. Plain sources never change size.
    if next.pool.first().is_some_and(|set| set.len() != cl.len()) {
        for k in 0..r.pool.len() {
            if r.is_live(k) {
                remove_copy(doc, &r.pool[k], patches)?;
            }
        }
        next.pool.clear();
        next.active = 0;
    }
    let n = slots.len();
    if n > MAX_INSTANCES || n.saturating_mul(cl.len()) > MAX_INSTANCE_ENTITIES {
        return Err(DocError::InstanceLimit {
            requested: n,
            limit: MAX_INSTANCES,
        });
    }
    // The recipe keeps every ID it ever allocated; only grow the pool.
    while next.pool.len() < n {
        let mut set = Vec::with_capacity(cl.len());
        for _ in &cl {
            set.push(EntityId::new(doc.alloc_id()?));
        }
        next.pool.push(set);
    }
    next.active = n;
    next.suppressed.retain(|k| *k < n);
    // Points before the shapes that refer to them.
    let mut order: Vec<usize> = (0..cl.len()).collect();
    order.sort_by_key(|i| {
        doc.entity(cl[*i])
            .map_or(1, |e| u8::from(e.geom.kind() != EntityKind::Point))
    });
    #[allow(clippy::needless_range_loop)]
    for k in 0..next.pool.len().max(next.active) {
        let set = &next.pool[k];
        let want = next.is_live(k);
        let have = set.first().is_some_and(|id| doc.entity(*id).is_some());
        if !want {
            if have {
                remove_copy(doc, set, patches)?;
            }
            continue;
        }
        let Some(xf) = slots.get(k).copied() else {
            continue;
        };
        let map = |id: EntityId| {
            cl.iter()
                .position(|c| *c == id)
                .and_then(|i| set.get(i).copied())
                .unwrap_or(id)
        };
        for i in &order {
            let Some(src) = doc.entity(cl[*i]).cloned() else {
                continue;
            };
            let id = set[*i];
            // A copy keeps the style and construction it was given (#421);
            // a new copy takes its source's, unless Include style is off
            // (#536).
            let (style, construction) = doc.entity(id).map_or_else(
                || {
                    let style = if next.include_style {
                        src.style.clone()
                    } else {
                        crate::style::Style::default()
                    };
                    (style, src.construction)
                },
                |e| (e.style.clone(), e.construction),
            );
            let e = Entity {
                layer: src.layer,
                construction,
                geom: recipe::copy_geom(&src.geom, xf, &map),
                style,
            };
            if doc.entity(id) != Some(&e) {
                let before = doc.entity(id).cloned();
                record(
                    doc,
                    patches,
                    Patch::Entity {
                        id,
                        before,
                        after: Some(e),
                    },
                );
            }
        }
    }
    if next != r {
        record(
            doc,
            patches,
            Patch::Recipe {
                id: rid,
                before: Some(r),
                after: Some(next),
            },
        );
    }
    Ok(())
}

/// Delete one copy, unless something outside it still refers to it.
/// The sources a pattern copies now (#221). Plain sources stay as they
/// are. A source that is another recipe's instance (an offset curve) stands
/// for that recipe's whole current output: an offset's curves change in
/// number and kind as it regenerates (round corners add arcs), so the
/// pattern copies all of them rather than the IDs that existed when it was
/// made. A mirror's copies (#472) are solved one for one with their
/// sources, so they stay as picked, like plain sources. Sources that no
/// longer exist are dropped.
fn effective_sources(doc: &Document, rid: RecipeId, sources: &[EntityId]) -> Vec<EntityId> {
    let driven = doc.driven_entities();
    let mut out: BTreeSet<EntityId> = BTreeSet::new();
    let mut from: BTreeSet<RecipeId> = BTreeSet::new();
    for s in sources {
        let regenerated = |r: &RecipeId| doc.recipe(*r).is_some_and(|x| !x.kind.solved());
        match driven.get(s) {
            Some(r) if *r != rid && regenerated(r) => {
                from.insert(*r);
            }
            _ if doc.entity(*s).is_some() => {
                out.insert(*s);
            }
            _ => {}
        }
    }
    for r in from {
        if let Some(rec) = doc.recipe(r) {
            out.extend(rec.instances().filter(|e| {
                doc.entity(*e)
                    .is_some_and(|x| x.geom.kind() != EntityKind::Point)
            }));
        }
    }
    out.into_iter().collect()
}

fn remove_copy(
    doc: &mut Document,
    set: &[EntityId],
    patches: &mut Vec<Patch>,
) -> Result<(), DocError> {
    for id in set {
        let (ents, cons) = doc.dependents(*id);
        let ents: Vec<_> = ents.into_iter().filter(|e| !set.contains(e)).collect();
        if !ents.is_empty() || !cons.is_empty() {
            return Err(DocError::EntityInUse {
                id: *id,
                entities: ents,
                constraints: cons,
            });
        }
    }
    for id in set {
        let before = doc.entity(*id).cloned();
        if before.is_some() {
            record(
                doc,
                patches,
                Patch::Entity {
                    id: *id,
                    before,
                    after: None,
                },
            );
        }
    }
    Ok(())
}

/// A fresh, empty pattern recipe (copies are created by [`regenerate`]).
#[must_use]
pub(crate) fn empty(kind: crate::recipe::RecipeKind, sources: Vec<EntityId>) -> Recipe {
    Recipe {
        kind,
        sources,
        pool: Vec::new(),
        active: 0,
        suppressed: std::collections::BTreeSet::new(),
        feature_suppressed: false,
        constraints: Vec::new(),
        include_fill: false,
        include_style: true,
        offset_style: None,
    }
}

/// Set what a pattern's, mirror's or offset's copies take from their source
/// (#536, #563): turning **Include style** on gives every copy its source's style, and off the
/// default style; **Include region fill** is resolved when fills are
/// ([`crate::region_fill::resolve`]).
pub(crate) fn set_include(
    doc: &mut Document,
    rid: RecipeId,
    fill: bool,
    style: bool,
    patches: &mut Vec<Patch>,
) -> Result<(), DocError> {
    let before = doc.recipe(rid).ok_or(DocError::UnknownRecipe(rid))?.clone();
    if !before.can_include() {
        return Err(DocError::Invalid(
            "only patterns, mirrors and offsets can include the source's fill and style".to_owned(),
        ));
    }
    let offset = matches!(before.kind, RecipeKind::Offset { .. });
    let changed = style != before.follows_style();
    let after = Recipe {
        include_fill: fill,
        include_style: if offset { before.include_style } else { style },
        offset_style: if offset && changed {
            Some(style)
        } else {
            before.offset_style
        },
        ..before.clone()
    };
    if after == before {
        return Ok(());
    }
    if changed && offset {
        // An offset's curves aren't copies one for one: they take the first
        // source's style, as new ones do.
        // A joined shape's offset takes the shape's own (#939).
        let joined = match before.kind {
            RecipeKind::Offset { of: Some(of), .. } => doc
                .boolean(of)
                .and_then(|b| b.result.as_ref())
                .map(|r| r.style.clone()),
            _ => None,
        };
        let of = joined
            .or_else(|| {
                before
                    .sources
                    .iter()
                    .find_map(|s| doc.entity(*s))
                    .map(|e| e.style.clone())
            })
            .filter(|_| style)
            .unwrap_or_default();
        let curves: Vec<EntityId> = before.instances().collect();
        for id in curves {
            let Some(was) = doc
                .entity(id)
                .filter(|e| e.geom.kind() != EntityKind::Point)
            else {
                continue;
            };
            let now = Entity {
                style: of.clone(),
                ..was.clone()
            };
            if now != *was {
                let p = Patch::Entity {
                    id,
                    before: Some(was.clone()),
                    after: Some(now),
                };
                record(doc, patches, p);
            }
        }
    } else if changed {
        let cl = recipe::copied(doc, &before.kind, &before.sources);
        let live = (0..before.pool.len()).filter(|k| before.is_live(*k));
        let pairs: Vec<(EntityId, EntityId)> = live
            .flat_map(|k| cl.iter().copied().zip(before.pool[k].iter().copied()))
            .collect();
        for (src, copy) in pairs {
            let (Some(s), Some(was)) = (doc.entity(src), doc.entity(copy)) else {
                continue;
            };
            let now = Entity {
                style: if style {
                    s.style.clone()
                } else {
                    crate::style::Style::default()
                },
                ..was.clone()
            };
            if now != *was {
                let p = Patch::Entity {
                    id: copy,
                    before: Some(was.clone()),
                    after: Some(now),
                };
                record(doc, patches, p);
            }
        }
    }
    record(
        doc,
        patches,
        Patch::Recipe {
            id: rid,
            before: Some(before),
            after: Some(after),
        },
    );
    Ok(())
}
