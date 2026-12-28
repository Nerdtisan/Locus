// SPDX-License-Identifier: AGPL-3.0-or-later

//! Convert a boolean's result to shapes (#602, SPEC 6.3; owner 2026-12-08,
//! option A): the result's outline becomes plain curves with its fill, and
//! the boolean goes, as one [`Command`] (one undo step) made of the
//! ordinary commands, so nothing here touches the document.
//!
//! The picture and the cut stay as they were: the source curves the boolean
//! replaces are deleted, one it cuts in part (#866) becomes new curves for
//! what is left, and the sources' fills are cleared. With Keep sources on,
//! the sources stay, as they were drawn.

use std::collections::{BTreeMap, BTreeSet};

use locus_doc::boolean::{Stretch, replaced_by, result_of};
use locus_doc::recipe::RecipeKind;
use locus_doc::region_fill::interior_point;
use locus_doc::{BooleanId, Command, Document, Editor, EntityId, Geom};
use locus_region::{Edge, Region, RegionKey};

use crate::gradient_expand::curves;

/// The command converting boolean `id`'s result to shapes, or why not.
///
/// # Errors
/// A sentence for the user.
pub fn convert_to_shapes(doc: &Document, id: BooleanId) -> Result<Command, String> {
    let b = doc.boolean(id).ok_or("The boolean is gone")?;
    let result = b.result.as_ref().ok_or("Make it a shape first")?;
    let others = || doc.booleans().iter().filter(|(o, _)| **o != id);
    let uses = |b: &locus_doc::Boolean, f: &dyn Fn(&RegionKey) -> bool| {
        b.targets.iter().chain(&b.tools).any(f)
    };
    // Its result's keys would go, and that boolean with them.
    if others().any(|(_, o)| uses(o, &|k| k.bounds == [id.get()])) {
        return Err("Another boolean uses this one: convert or remove it first".to_owned());
    }
    let regions = locus_doc::regions::regions(doc);
    let fills = locus_doc::region_fill::resolve(doc, &regions);
    let results: Vec<(&Region, Option<&locus_doc::region_fill::RegionFill>)> = regions
        .iter()
        .zip(&fills)
        .filter(|(r, _)| result_of(doc, &r.key) == Some(id))
        .map(|(r, f)| (r, f.as_ref()))
        .collect();
    let Some((first, _)) = results.first() else {
        return Err("Nothing to convert: the boolean has no result right now".to_owned());
    };
    let layer = locus_doc::regions::layer_of(doc, first).ok_or("The result is gone")?;
    if doc.layer(layer).is_some_and(|l| l.locked) {
        return Err("The result's layer is locked".to_owned());
    }
    let sources: BTreeSet<&RegionKey> = b.targets.iter().chain(&b.tools).collect();
    let keep_sources = result.keep_sources;
    // What the boolean takes from its source curves: what export leaves
    // out (#866).
    let mut gone: BTreeSet<u64> = BTreeSet::new();
    let mut trimmed = BTreeMap::new();
    let mut unpicked = locus_doc::boolean::Replaced::default();
    if !keep_sources {
        if others().any(|(_, o)| uses(o, &|k| sources.contains(k))) {
            return Err(
                "Another boolean uses the same shapes: remove it, or turn on Keep sources"
                    .to_owned(),
            );
        }
        let cut = replaced_by(doc, &regions, id);
        gone = cut.curves.iter().map(|e| e.get()).collect();
        trimmed = cut.kept.clone();
        unpicked = cut;
        let cut_by = |k: &RegionKey| {
            k.bounds
                .iter()
                .any(|b| trimmed.contains_key(&EntityId::new(*b)))
        };
        if others().any(|(_, o)| uses(o, &cut_by)) {
            return Err(
                "Another boolean uses a shape that shares a side: remove it first".to_owned(),
            );
        }
    }
    // The result's outline, but not along a letter that stays drawn.
    let mut edges: Vec<Edge> = Vec::new();
    for (r, _) in &results {
        for e in std::iter::once(&r.outer)
            .chain(&r.holes)
            .flat_map(|l| unpicked.split_at_unpicked(id, l).edges)
        {
            let source = EntityId::new(e.source);
            let stays = !keep_sources && !gone.contains(&e.source) && doc.text(source).is_some();
            if !stays {
                // A shape that wasn't picked stays, with its own lines.
                if !unpicked.along_unpicked(doc, id, &e.seg) {
                    edges.push(e);
                }
                continue;
            }
            // Letters never split other shapes, so a kept letter can't
            // make the hole unless the text cuts out (#564).
            if doc.text(source).is_some_and(|(t, _, _)| !t.cut_out) {
                return Err(
                    "Turn on Cut out for the text, or convert the text to curves first".to_owned(),
                );
            }
        }
    }
    if edges.len() * 4 > locus_doc::MAX_INSTANCE_ENTITIES {
        return Err("This result has too many curves to convert".to_owned());
    }

    // Offsets of the shape stay as ordinary lines (#939).
    let mut commands: Vec<Command> = doc
        .recipes()
        .iter()
        .filter(|(_, r)| matches!(r.kind, RecipeKind::Offset { of, .. } if of == Some(id)))
        .map(|(rid, _)| Command::ExplodeRecipe { id: *rid })
        .collect();
    // Fills first, while their regions exist: the sources' (option A) and
    // the result's own, which moves to the new shape below.
    let cleared: Vec<RegionKey> = doc
        .region_fills()
        .keys()
        .filter(|k| k.bounds == [id.get()] || (!keep_sources && sources.contains(k)))
        .cloned()
        .collect();
    if !cleared.is_empty() {
        commands.push(Command::SetRegionFill {
            regions: cleared,
            fill: None,
        });
    }
    commands.push(Command::RemoveBoolean { id });
    let ids: Vec<EntityId> = gone
        .iter()
        .map(|s| EntityId::new(*s))
        .chain(trimmed.keys().copied())
        .collect();
    if let Some(plan) = locus_doc::delete::delete_plan(doc, &ids) {
        if !plan.dependent_recipes.is_empty() {
            return Err(
                "Offsets or patterns are built on its shapes: remove them first".to_owned(),
            );
        }
        commands.push(plan.command);
    }
    let outline = curves(layer, &edges, &result.style, doc.next_id());
    let next = doc.next_id()
        + outline
            .iter()
            .filter(|c| matches!(c, Command::AddEntity { .. }))
            .count() as u64;
    commands.extend(outline);
    commands.extend(left_over(doc, &trimmed, next));
    // The new shapes' regions, as those commands make them: each takes the
    // fill of the result region it is.
    let mut ed = Editor::new(doc.clone());
    ed.apply(&Command::Compound {
        label: String::new(),
        commands: commands.clone(),
    })
    .map_err(|e| e.to_string())?;
    let after = ed.document();
    let made = locus_doc::regions::regions(after);
    for (r, fill) in &results {
        let (Some(fill), Some(p)) = (fill, interior_point(r)) else {
            continue;
        };
        let Some(new) = made
            .iter()
            .filter(|n| locus_doc::regions::layer_of(after, n) == Some(layer))
            .filter(|n| !locus_doc::text_regions::is_text(after, n) && n.contains(p))
            .min_by(|a, b| a.area().abs().total_cmp(&b.area().abs()))
        else {
            continue;
        };
        commands.push(Command::SetRegionFill {
            regions: vec![new.key.clone()],
            fill: Some((*fill).clone()),
        });
    }
    // A shape sharing a side with a trimmed curve keeps its fill: its
    // region is now bounded by other curves.
    for (r, fill) in regions.iter().zip(&fills) {
        let cut = r
            .key
            .bounds
            .iter()
            .any(|b| trimmed.contains_key(&EntityId::new(*b)));
        let (false, true, Some(fill), Some(p)) =
            (sources.contains(&r.key), cut, fill, interior_point(r))
        else {
            continue;
        };
        let on = locus_doc::regions::layer_of(doc, r);
        if let Some(new) = made
            .iter()
            .filter(|n| locus_doc::regions::layer_of(after, n) == on)
            .filter(|n| !locus_doc::text_regions::is_text(after, n) && n.contains(p))
            .min_by(|a, b| a.area().abs().total_cmp(&b.area().abs()))
        {
            commands.push(Command::SetRegionFill {
                regions: vec![new.key.clone()],
                fill: Some(fill.clone()),
            });
        }
    }
    Ok(Command::Compound {
        label: "Convert to shapes".to_owned(),
        commands,
    })
}

/// The stretches of `trimmed` curves as new curves, each on its curve's
/// layer in its style. `next` is the ID the first new entity will get.
fn left_over(
    doc: &Document,
    trimmed: &BTreeMap<EntityId, Vec<Stretch>>,
    mut next: u64,
) -> Vec<Command> {
    let mut commands = Vec::new();
    for (id, stretches) in trimmed {
        let Some(was) = doc.entity(*id) else {
            continue;
        };
        for s in stretches {
            let mut add = |geom, style| {
                let made = EntityId::new(next);
                next += 1;
                commands.push(Command::AddEntity {
                    layer: was.layer,
                    construction: false,
                    geom,
                    style,
                });
                made
            };
            let mut point = |pos| add(Geom::Point { pos }, Default::default());
            let geom = match *s {
                Stretch::Line(l) => Geom::Line {
                    start: point(l.a),
                    end: point(l.b),
                },
                Stretch::Arc(a) => Geom::Arc {
                    center: point(a.center),
                    start: point(a.start),
                    end: point(a.end),
                },
                Stretch::Cubic(c) => Geom::Bezier {
                    start: point(c.p0),
                    start_ctrl: point(c.c0),
                    end_ctrl: point(c.c1),
                    end: point(c.p1),
                },
            };
            add(geom, was.style.clone());
        }
    }
    commands
}
