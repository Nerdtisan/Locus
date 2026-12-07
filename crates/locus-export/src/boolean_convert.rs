// SPDX-License-Identifier: AGPL-3.0-or-later

//! Convert a boolean's result to shapes (#602, SPEC 6.3; owner 2026-12-08,
//! option A): the result's outline becomes plain curves with its fill, and
//! the boolean goes, as one [`Command`] (one undo step) made of the
//! ordinary commands, so nothing here touches the document.
//!
//! The picture and the cut stay as they were: the source curves that only
//! outlined this boolean's sources are deleted, and the sources' fills
//! cleared. A curve that also outlines something else stays and isn't
//! repeated. With Keep sources on, the sources stay, as they were drawn.

use std::collections::BTreeSet;

use locus_doc::boolean::result_of;
use locus_doc::region_fill::interior_point;
use locus_doc::{BooleanId, Command, Document, Editor, EntityId};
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
    // The curves that only outline its sources (as for what is replaced,
    // over the regions that aren't results).
    let mut gone: BTreeSet<u64> = BTreeSet::new();
    if !keep_sources {
        if others().any(|(_, o)| uses(o, &|k| sources.contains(k))) {
            return Err(
                "Another boolean uses the same shapes: remove it, or turn on Keep sources"
                    .to_owned(),
            );
        }
        let mut keep: BTreeSet<u64> = BTreeSet::new();
        for r in regions.iter().filter(|r| result_of(doc, &r.key).is_none()) {
            let set = if sources.contains(&r.key) {
                &mut gone
            } else {
                &mut keep
            };
            for e in std::iter::once(&r.outer)
                .chain(&r.holes)
                .flat_map(|l| &l.edges)
            {
                set.insert(e.source);
            }
        }
        gone.retain(|s| !keep.contains(s) && doc.entity(EntityId::new(*s)).is_some());
    }
    // The result's outline, but not along a curve that stays drawn.
    let mut edges: Vec<Edge> = Vec::new();
    for (r, _) in &results {
        for e in std::iter::once(&r.outer)
            .chain(&r.holes)
            .flat_map(|l| &l.edges)
        {
            let source = EntityId::new(e.source);
            let stays = !keep_sources
                && !gone.contains(&e.source)
                && doc.entity(source).is_some_and(|x| !x.construction);
            if !stays {
                edges.push(e.clone());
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

    let mut commands = Vec::new();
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
    let ids: Vec<EntityId> = gone.iter().map(|s| EntityId::new(*s)).collect();
    if let Some(plan) = locus_doc::delete::delete_plan(doc, &ids) {
        if !plan.dependent_recipes.is_empty() {
            return Err(
                "Offsets or patterns are built on its shapes: remove them first".to_owned(),
            );
        }
        commands.push(plan.command);
    }
    commands.extend(curves(layer, &edges, &result.style, doc.next_id()));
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
    Ok(Command::Compound {
        label: "Convert to shapes".to_owned(),
        commands,
    })
}
