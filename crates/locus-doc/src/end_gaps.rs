// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ends that stop just short of a Bézier close an area all the same (#1010,
//! SPEC §7). Region detection sees a Bézier as arcs within `EXPORT_TOL` of it
//! (ADR 0008), so an end on the curve may stop short of them. A tiny piece
//! joins it, for the search alone: nothing drawn or exported as a line has it,
//! and no line's end moves.

use crate::document::Document;
use crate::entity::Geom;
use crate::ids::EntityId;
use locus_geom::{EXPORT_TOL, Line, Vec2};
use locus_region::{Curve, SNAP, Seg, Shape, crossings};
use std::collections::{BTreeMap, HashMap};

/// How far short of a Bézier's arcs an end may stop: an end saved before
/// snapping was exact is up to `EXPORT_TOL` off the curve, and the arcs are
/// up to `EXPORT_TOL` off it too.
pub const JOIN_REACH: f64 = 2.0 * EXPORT_TOL;

/// An end this near a crossing of its own curve with the Bézier has passed
/// through it, not stopped short.
const PASSED: f64 = 100.0 * JOIN_REACH;

struct End {
    at: Vec2,
    /// The curves ending here.
    curves: Vec<usize>,
    keys: Vec<u64>,
}

fn seg(shape: Shape) -> Option<Seg> {
    Some(match shape {
        Shape::Line(l) => Seg::Line { a: l.a, b: l.b },
        Shape::Arc(a) if !a.is_degenerate() => Seg::Arc {
            center: a.center,
            radius: a.radius(),
            start: a.start_angle(),
            sweep: a.sweep(),
        },
        Shape::Circle(c) => Seg::Arc {
            center: c.center,
            radius: c.radius,
            start: 0.0,
            sweep: std::f64::consts::TAU,
        },
        Shape::Arc(_) => return None,
    })
}

/// Adds the joining pieces to `curves`, each after the chain it joins and
/// under that Bézier's key. With `by_layer`, ends join curves of their own
/// layer only.
pub(crate) fn close(doc: &Document, curves: &mut Vec<Curve>, by_layer: bool) {
    // The key's layer, and whether it is a Bézier.
    let mut about: HashMap<u64, (u64, bool)> = HashMap::new();
    let mut any = false;
    for c in curves.iter() {
        about.entry(c.key).or_insert_with(|| {
            let e = doc.entity(EntityId::new(c.key));
            let bezier = e.is_some_and(|e| matches!(e.geom, Geom::Bezier { .. }));
            any |= bezier;
            let layer = e.map_or(0, |e| if by_layer { e.layer.get() } else { 0 });
            (u64::from(layer), bezier)
        });
    }
    if !any {
        return;
    }

    // Every end, per layer, one entry per place.
    let mut raw: Vec<(u64, Vec2, u64, usize)> = Vec::new();
    let mut chains: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, c) in curves.iter().enumerate() {
        let (layer, bezier) = about[&c.key];
        if bezier {
            chains.entry(c.key).or_default().push(i);
            continue;
        }
        match c.shape {
            Shape::Line(l) => raw.extend([(layer, l.a, c.key, i), (layer, l.b, c.key, i)]),
            Shape::Arc(a) => raw.extend([(layer, a.start, c.key, i), (layer, a.end, c.key, i)]),
            Shape::Circle(_) => {}
        }
    }
    for (&key, chain) in &chains {
        if let Some(c) = doc.cubic(EntityId::new(key)) {
            let layer = about[&key].0;
            raw.push((layer, c.p0, key, chain[0]));
            raw.push((layer, c.p1, key, chain[chain.len() - 1]));
        }
    }
    raw.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.x.total_cmp(&b.1.x))
            .then(a.1.y.total_cmp(&b.1.y))
            .then(a.2.cmp(&b.2))
    });
    let mut ends: BTreeMap<u64, Vec<End>> = BTreeMap::new();
    for (layer, at, key, curve) in raw {
        let list = ends.entry(layer).or_default();
        match list.last_mut() {
            Some(e) if e.at == at => {
                e.curves.push(curve);
                e.keys.push(key);
            }
            _ => list.push(End {
                at,
                curves: vec![curve],
                keys: vec![key],
            }),
        }
    }

    // The nearest Bézier arc to each end, and the ends already on one.
    let mut near: BTreeMap<(u64, usize), (f64, Vec2, u64)> = BTreeMap::new();
    let mut touching: std::collections::HashSet<(u64, usize)> = std::collections::HashSet::new();
    for c in curves.iter() {
        let (layer, bezier) = about[&c.key];
        let Some(list) = ends.get(&layer).filter(|_| bezier) else {
            continue;
        };
        let (min, max) = match c.shape {
            Shape::Line(l) => (
                Vec2::new(l.a.x.min(l.b.x), l.a.y.min(l.b.y)),
                Vec2::new(l.a.x.max(l.b.x), l.a.y.max(l.b.y)),
            ),
            Shape::Arc(a) => {
                let b = a.bbox();
                (b.min, b.max)
            }
            Shape::Circle(_) => continue,
        };
        let from = list.partition_point(|e| e.at.x < min.x - JOIN_REACH);
        for (i, e) in list.iter().enumerate().skip(from) {
            if e.at.x > max.x + JOIN_REACH {
                break;
            }
            if e.at.y < min.y - JOIN_REACH || e.at.y > max.y + JOIN_REACH || e.keys.contains(&c.key)
            {
                continue;
            }
            let q = match c.shape {
                Shape::Line(l) => l.closest_point(e.at),
                Shape::Arc(a) => a.closest_point(e.at),
                Shape::Circle(_) => continue,
            };
            let d = q.distance(e.at);
            if d <= SNAP {
                touching.insert((layer, i));
            } else if d <= JOIN_REACH && near.get(&(layer, i)).is_none_or(|n| d < n.0) {
                near.insert((layer, i), (d, q, c.key));
            }
        }
    }

    let mut add: HashMap<usize, Vec<Curve>> = HashMap::new();
    for ((layer, i), (_, q, key)) in near {
        if touching.contains(&(layer, i)) {
            continue;
        }
        let end = &ends[&layer][i];
        let chain = &chains[&key];
        let passed = end.curves.iter().any(|&own| {
            seg(curves[own].shape).is_some_and(|own| {
                chain.iter().any(|&p| {
                    seg(curves[p].shape).is_some_and(|p| {
                        crossings(&own, &p)
                            .iter()
                            .any(|x| x.distance(end.at) <= PASSED)
                    })
                })
            })
        });
        if !passed {
            add.entry(chain[chain.len() - 1]).or_default().push(Curve {
                key,
                shape: Shape::Line(Line::new(end.at, q)),
            });
        }
    }
    if add.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(curves.len() + add.len());
    for (i, c) in curves.drain(..).enumerate() {
        out.push(c);
        out.extend(add.remove(&i).into_iter().flatten());
    }
    *curves = out;
}
