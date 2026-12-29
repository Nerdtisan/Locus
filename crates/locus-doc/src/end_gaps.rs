// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ends that stop just short of a Bézier close an area all the same (#1010,
//! SPEC §7). Region detection sees a Bézier as arcs within `EXPORT_TOL` of it
//! (ADR 0008), so an end on the curve may stop short of them. A tiny piece
//! joins it, for the search alone: nothing drawn or exported as a line has it,
//! and no line's end moves.

use crate::boolean::{replaced_by, result_of};
use crate::document::Document;
use crate::entity::Geom;
use crate::ids::EntityId;
use crate::ids::{BooleanId, LayerId};
use crate::region_fill::{RegionFill, interior_point, resolve_stored};
use crate::regions::{RegionCache, key_layer, layer_of, regions_with};
use locus_geom::{Cubic, EXPORT_TOL, Line, Vec2};
use locus_region::{Curve, SNAP, Seg, Shape, crossings};
use locus_region::{Region, RegionKey};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How far short of a Bézier's arcs an end may stop: an end saved before
/// snapping was exact is up to `EXPORT_TOL` off the curve, and the arcs are
/// up to `EXPORT_TOL` off it too.
pub const JOIN_REACH: f64 = 2.0 * EXPORT_TOL;

/// An end this near a crossing of its own curve with the Bézier has passed
/// through it, not stopped short.
const PASSED: f64 = 100.0 * JOIN_REACH;

/// A place where curves end.
struct End {
    layer: u64,
    at: Vec2,
    /// The first curve ending here and its key, then any others.
    first: (usize, u64),
    more: Vec<(usize, u64)>,
    /// A Bézier's own end is here.
    bezier: bool,
}

impl End {
    fn curves(&self) -> impl Iterator<Item = (usize, u64)> + '_ {
        std::iter::once(self.first).chain(self.more.iter().copied())
    }

    /// Joined to a Bézier's own end by another curve: it needs no piece.
    fn joined(&self) -> bool {
        self.bezier && self.more.iter().any(|m| m.1 != self.first.1)
    }
}

/// A Bézier whose arcs were just listed: what [`close`] would otherwise look
/// up again, for each of thousands.
pub(crate) struct Known {
    pub(crate) key: u64,
    pub(crate) layer: u64,
    pub(crate) curve: Cubic,
}

/// A Bézier's arcs within the list, and a box they lie in.
struct Chain {
    key: u64,
    layer: u64,
    from: usize,
    to: usize,
    min: Vec2,
    max: Vec2,
}

/// A quick hash of a place's bits: tens of thousands are looked up per edit,
/// and the standard one is most of that time.
#[derive(Default)]
struct Mix(u64);

impl std::hash::Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

#[derive(Default)]
struct Ends {
    at: HashMap<(u64, u64, u64), usize, std::hash::BuildHasherDefault<Mix>>,
    list: Vec<End>,
}

impl Ends {
    fn add(&mut self, layer: u64, at: Vec2, curve: usize, key: u64, bezier: bool) {
        // -0.0 and 0.0 are one place.
        let bits = (layer, (at.x + 0.0).to_bits(), (at.y + 0.0).to_bits());
        let next = self.list.len();
        let i = *self.at.entry(bits).or_insert(next);
        if i == next {
            self.list.push(End {
                layer,
                at,
                first: (curve, key),
                more: Vec::new(),
                bezier,
            });
        } else {
            let end = &mut self.list[i];
            end.more.push((curve, key));
            end.bezier |= bezier;
        }
    }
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

/// Where a line's or an arc's curve ends: the ends that may be joined to a
/// Bézier, as Béziers' own ends may.
fn ends_of(shape: Shape) -> Option<[Vec2; 2]> {
    match shape {
        Shape::Line(l) => Some([l.a, l.b]),
        Shape::Arc(a) => Some([a.start, a.end]),
        Shape::Circle(_) => None,
    }
}

/// Adds the joining pieces to `curves`, each after the chain it joins and
/// under that Bézier's key. With `by_layer`, ends join curves of their own
/// layer only.
/// `known` are Béziers in the order their arcs are listed; any other curve
/// is looked up in `doc`.
pub(crate) fn close(doc: &Document, curves: &mut Vec<Curve>, known: &[Known], by_layer: bool) {
    let mut ends = Ends::default();
    ends.at.reserve(2 * known.len());
    ends.list.reserve(2 * known.len());
    let mut chains: Vec<Chain> = Vec::new();
    let grow = Vec2::new(JOIN_REACH + EXPORT_TOL, JOIN_REACH + EXPORT_TOL);
    // One entity's curves lie together. Lines and arcs are set aside: with
    // no Bézier there is nothing to join.
    let open = old_way(doc);
    let mut from = 0;
    let mut next = 0;
    let mut plain: Vec<(usize, usize, u64)> = Vec::new();
    while from < curves.len() {
        let key = curves[from].key;
        let to = from + curves[from..].iter().take_while(|c| c.key == key).count();
        let bezier = if let Some(k) = known.get(next).filter(|k| k.key == key) {
            next += 1;
            (!open.contains(&k.layer)).then_some((if by_layer { k.layer } else { 0 }, k.curve))
        } else {
            let id = EntityId::new(key);
            match doc.entity(id) {
                Some(e) => {
                    let layer = if by_layer { e.layer.get() } else { 0 };
                    if matches!(e.geom, Geom::Bezier { .. }) {
                        let joins = !open.contains(&e.layer.get());
                        doc.cubic(id).filter(|_| joins).map(|c| (layer, c))
                    } else {
                        plain.push((from, to, layer));
                        None
                    }
                }
                None => None,
            }
        };
        if let Some((layer, c)) = bezier {
            let all = [c.p0, c.c0, c.c1, c.p1];
            let min = all
                .iter()
                .fold(c.p0, |m, p| Vec2::new(m.x.min(p.x), m.y.min(p.y)));
            let max = all
                .iter()
                .fold(c.p0, |m, p| Vec2::new(m.x.max(p.x), m.y.max(p.y)));
            ends.add(layer, c.p0, from, key, true);
            ends.add(layer, c.p1, to - 1, key, true);
            chains.push(Chain {
                key,
                layer,
                from,
                to,
                min: min - grow,
                max: max + grow,
            });
        }
        from = to;
    }
    if chains.is_empty() {
        return;
    }
    for (from, to, layer) in plain {
        for (i, c) in curves.iter().enumerate().take(to).skip(from) {
            for at in ends_of(c.shape).into_iter().flatten() {
                ends.add(layer, at, i, c.key, false);
            }
        }
    }
    let mut loose = ends.list;
    loose.retain(|e| !e.joined());
    loose.sort_unstable_by(|a, b| {
        a.layer
            .cmp(&b.layer)
            .then(a.at.x.total_cmp(&b.at.x))
            .then(a.at.y.total_cmp(&b.at.y))
    });

    // The nearest Bézier arc to each open end, and the ends already on one.
    let mut near: BTreeMap<usize, (f64, Vec2, usize)> = BTreeMap::new();
    let mut touching: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for (n, chain) in chains.iter().enumerate() {
        let start = loose.partition_point(|e| (e.layer, e.at.x) < (chain.layer, chain.min.x));
        for (i, e) in loose.iter().enumerate().skip(start) {
            if e.layer != chain.layer || e.at.x > chain.max.x {
                break;
            }
            if e.at.y < chain.min.y || e.at.y > chain.max.y || e.curves().any(|c| c.1 == chain.key)
            {
                continue;
            }
            for c in &curves[chain.from..chain.to] {
                let q = match c.shape {
                    Shape::Line(l) => l.closest_point(e.at),
                    Shape::Arc(a) => a.closest_point(e.at),
                    Shape::Circle(_) => continue,
                };
                let d = q.distance(e.at);
                if d <= SNAP {
                    touching.insert(i);
                } else if d <= JOIN_REACH && near.get(&i).is_none_or(|x| d < x.0) {
                    near.insert(i, (d, q, n));
                }
            }
        }
    }

    let mut add: HashMap<usize, Vec<Curve>> = HashMap::new();
    for (i, (_, q, n)) in near {
        if touching.contains(&i) {
            continue;
        }
        let end = &loose[i];
        let chain = &chains[n];
        let arcs = &curves[chain.from..chain.to];
        let passed = end.curves().any(|(own, _)| {
            seg(curves[own].shape).is_some_and(|own| {
                arcs.iter().any(|p| {
                    seg(p.shape).is_some_and(|p| {
                        crossings(&own, &p)
                            .iter()
                            .any(|x| x.distance(end.at) <= PASSED)
                    })
                })
            })
        });
        if !passed {
            add.entry(chain.to - 1).or_default().push(Curve {
                key: chain.key,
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

/// Whether [`close`] could add anything, to these curves or to any part of
/// them: some end of a line, arc or Bézier lies within reach of a Bézier it
/// is not an end of. No arcs are fitted, so a file with none such costs
/// nothing to tell apart. It may say yes where nothing is then added.
fn may_join(doc: &Document) -> bool {
    let mut ends = Ends::default();
    let mut curves: Vec<(u64, Cubic)> = Vec::new();
    for (id, e) in doc.entities().iter().filter(|(_, e)| !e.construction) {
        let (key, layer) = (id.get(), e.layer.get());
        let at = match e.geom {
            Geom::Line { .. } => doc.line(id).and_then(|l| ends_of(Shape::Line(l))),
            Geom::Arc { .. } => doc.arc(id).and_then(|a| ends_of(Shape::Arc(a))),
            Geom::Bezier { .. } => doc.cubic(id).map(|c| {
                curves.push((key, c));
                [c.p0, c.p1]
            }),
            _ => None,
        };
        let bezier = matches!(e.geom, Geom::Bezier { .. });
        for p in at.into_iter().flatten() {
            ends.add(layer, p, 0, key, bezier);
        }
    }
    let mut all = ends.list;
    all.sort_unstable_by(|a, b| a.at.x.total_cmp(&b.at.x));
    // The arcs lie within EXPORT_TOL of their Bézier.
    let reach = JOIN_REACH + EXPORT_TOL;
    curves.iter().any(|(key, c)| {
        let points = [c.p0, c.c0, c.c1, c.p1];
        let fold = |of: fn(f64, f64) -> f64| {
            points
                .iter()
                .fold(c.p0, |m, p| Vec2::new(of(m.x, p.x), of(m.y, p.y)))
        };
        let (min, max) = (fold(f64::min), fold(f64::max));
        let start = all.partition_point(|e| e.at.x < min.x - reach);
        all[start..]
            .iter()
            .take_while(|e| e.at.x <= max.x + reach)
            .filter(|e| e.at.y >= min.y - reach && e.at.y <= max.y + reach)
            .any(|e| {
                e.curves().all(|(_, own)| own != *key)
                    && c.closest_point(e.at).distance(e.at) <= reach
            })
    })
}

/// The layers whose ends are left open (#1010): those of a boolean saved
/// before v58 that joining would change, and those that work with them.
pub(crate) fn old_way(doc: &Document) -> BTreeSet<u64> {
    let mut out: BTreeSet<u64> = doc
        .booleans()
        .values()
        .filter(|b| b.old_search)
        .flat_map(|b| b.targets.iter().chain(&b.tools))
        .filter_map(|k| key_layer(doc, k))
        .map(|l| l.get())
        .collect();
    let mut grew = !out.is_empty();
    while grew {
        grew = false;
        for l in doc.layers().keys() {
            for other in doc.cutters(*l) {
                let (a, b) = (l.get(), other.get());
                if out.contains(&a) != out.contains(&b) {
                    out.extend([a, b]);
                    grew = true;
                }
            }
        }
    }
    out
}

/// What the fills must be in `now`, where areas are closed that weren't in
/// `was`: every part takes the look of the area it came out of. `None` takes
/// a stored fill away.
pub(crate) fn closing_fills(
    was: &Document,
    old: &[Region],
    now: &Document,
    new: &[Region],
) -> Vec<(RegionKey, Option<RegionFill>)> {
    let old_fills = resolve_stored(was, old);
    let places: Vec<(Option<LayerId>, f64)> = old
        .iter()
        .map(|r| (layer_of(was, r), r.area().abs()))
        .collect();
    // A boolean's result lies over its sources: it is what was seen there.
    let results: Vec<bool> = old
        .iter()
        .map(|r| result_of(was, &r.key).is_some())
        .collect();
    // A region holds nothing outside its outline's box, and most of
    // thousands are told apart by that alone.
    let boxes: Vec<_> = old.iter().map(|r| r.outer.bbox()).collect();
    let near = |i: usize, p: Vec2| {
        boxes[i].is_some_and(|b| {
            p.x >= b.min.x - EXPORT_TOL
                && p.y >= b.min.y - EXPORT_TOL
                && p.x <= b.max.x + EXPORT_TOL
                && p.y <= b.max.y + EXPORT_TOL
        })
    };
    let seen_as = |r: &Region| -> Option<usize> {
        let p = interior_point(r)?;
        let layer = layer_of(now, r);
        let smallest = |result: bool| {
            (0..old.len())
                .filter(|&i| results[i] == result && places[i].0 == layer)
                .filter(|&i| near(i, p) && old[i].contains(p))
                .min_by(|&a, &b| places[a].1.total_cmp(&places[b].1))
        };
        smallest(true).or_else(|| smallest(false))
    };
    // An old key that is no longer an area must not linger, or it would
    // colour shapes drawn there later.
    let mut out: Vec<(RegionKey, Option<RegionFill>)> = old
        .iter()
        .filter(|r| new.binary_search_by(|n| n.key.cmp(&r.key)).is_err())
        .filter(|r| now.region_fills.contains_key(&r.key))
        .map(|r| (r.key.clone(), None))
        .collect();
    let mut left = now.clone();
    for (key, _) in &out {
        left.region_fills.remove(key);
    }
    for (r, look) in new.iter().zip(resolve_stored(&left, new)) {
        // A result's own faces are coloured by their own keys.
        if result_of(now, &r.key).is_some() {
            continue;
        }
        if let Some(i) = seen_as(r)
            && look != old_fills[i]
        {
            let fill = old_fills[i].clone().unwrap_or_else(RegionFill::unfilled);
            out.push((r.key.clone(), Some(fill)));
        }
    }
    out
}

/// What a boolean makes and takes away: its results' areas and holes, the
/// size of what it evaluates to, and the lines it replaces.
fn made_by(doc: &Document, found: &[Region], id: BooleanId) -> (Vec<(i64, usize)>, String) {
    let round = |a: f64| (a.abs() * 100.0).round() as i64;
    let mut results: Vec<(i64, usize)> = found
        .iter()
        .filter(|r| result_of(doc, &r.key) == Some(id))
        .map(|r| (round(r.area()), r.holes.len()))
        .collect();
    results.sort_unstable();
    if let Some(Ok(area)) = doc.boolean(id).map(|b| b.evaluate(found, &[])) {
        results.push((round(area.area()), area.loops.len()));
    }
    let lines = replaced_by(doc, found, id);
    (results, format!("{:?} {:?}", lines.curves, lines.kept))
}

/// Files before v58 (#1010): an end stopping just short of a Bézier left its
/// area open. A boolean that joining would change keeps its layer as it was;
/// elsewhere every newly closed part takes the fill of the area it came out
/// of, so a saved drawing looks, prints and cuts as it did.
pub(crate) fn migrate_bezier_joins(doc: &mut Document) {
    // Only fills and booleans can change: otherwise search nothing.
    if (doc.region_fills.is_empty() && doc.booleans.is_empty()) || !may_join(doc) {
        return;
    }
    let hidden = doc.layers.values().any(|l| !l.visible);
    let saved = hidden.then(|| doc.clone());
    join_old(doc);
    if let Some(saved) = saved {
        join_hidden(doc, saved);
    }
}

/// A hidden layer is searched only while visible, and changes as much once it
/// is shown: migrate once more with every layer shown, and keep what that
/// finds only where it changes nothing seen on opening. Of several hidden
/// layers, only all of them shown together is searched.
fn join_hidden(doc: &mut Document, saved: Document) {
    let mut shown = saved.clone();
    for l in shown.layers.values_mut() {
        l.visible = true;
    }
    join_old(&mut shown);
    let fills: Vec<(RegionKey, Option<RegionFill>)> = saved
        .region_fills
        .keys()
        .chain(shown.region_fills.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        // What the first pass changed stands.
        .filter(|k| {
            let was = saved.region_fills.get(*k);
            shown.region_fills.get(*k) != was && doc.region_fills.get(*k) == was
        })
        .map(|k| (k.clone(), shown.region_fills.get(k).cloned()))
        .collect();
    let flags: Vec<BooleanId> = shown
        .booleans
        .iter()
        .filter(|(id, b)| b.old_search && doc.boolean(**id).is_some_and(|b| !b.old_search))
        .map(|(id, _)| *id)
        .collect();
    if fills.is_empty() && flags.is_empty() {
        return;
    }
    let mut cache = RegionCache::default();
    let found = regions_with(doc, &mut cache);
    // What must go on being seen: the drawing as the first pass left it.
    let first = seen(doc, &found);
    let before = doc.clone();
    let searches = searches_for(doc.entities.len());
    flag_hidden(doc, &flags, &found, &first, &mut cache, searches);
    take_fills(doc, &fills, &mut |doc| {
        let now = seen(doc, &found);
        (now != first).then(|| {
            found
                .iter()
                .zip(now.0.iter().zip(&first.0))
                .filter(|(_, (a, b))| a != b)
                .map(|(r, _)| r.key.clone())
                .collect()
        })
    });
    // Checked once more as it stands, searched again.
    let now = regions_with(doc, &mut cache);
    if now != found || seen(doc, &now) != first {
        *doc = before;
    }
}

type Seen = (Vec<Option<RegionFill>>, Vec<(Vec<(i64, usize)>, String)>);

/// Everything the second pass could change on screen or in output.
fn seen(doc: &Document, found: &[Region]) -> Seen {
    let shapes = doc
        .booleans
        .keys()
        .map(|&id| made_by(doc, found, id))
        .collect();
    (crate::region_fill::resolve(doc, found), shapes)
}

fn flag(doc: &mut Document, ids: &[BooleanId], on: bool) {
    for id in ids {
        if let Some(b) = doc.booleans.get_mut(id) {
            b.old_search = on;
        }
    }
}

/// The most searches of the drawing the marks may cost: one per set of layers
/// that work together. A search of a very large drawing takes about a second,
/// so it has [`MIN_SEARCHES`]; a smaller one has as many more as search the
/// same [`SEARCH_WORK`] entities altogether. Past it, an old drawing with that
/// many sets of linked layers needing the mark may show a joined shape on a
/// hidden layer with its new outline once that layer is shown.
fn searches_for(entities: usize) -> usize {
    (SEARCH_WORK / entities.max(1)).max(MIN_SEARCHES)
}

const MIN_SEARCHES: usize = 4;
const SEARCH_WORK: usize = 400_000;

/// The most fill tries, each about a tenth of a second at worst on a very
/// large drawing.
const MAX_TRIES: usize = 16;

/// Marks the hidden layers' `ids` where that changes nothing seen. A mark that
/// opens no visible layer's ends can't, and costs no search; those that open
/// the same visible layers are one search between them. Past `searches` the
/// visible drawing wins and they stay unmarked.
fn flag_hidden(
    doc: &mut Document,
    ids: &[BooleanId],
    found: &[Region],
    first: &Seen,
    cache: &mut RegionCache,
    searches: usize,
) {
    let visible = |doc: &Document| -> BTreeSet<u64> {
        old_way(doc)
            .into_iter()
            .filter(|&l| doc.layer(LayerId::new(l)).is_some_and(|l| l.visible))
            .collect()
    };
    let open = visible(doc);
    let mut groups: BTreeMap<BTreeSet<u64>, Vec<BooleanId>> = BTreeMap::new();
    for &id in ids {
        flag(doc, &[id], true);
        let opens: BTreeSet<u64> = visible(doc).difference(&open).copied().collect();
        flag(doc, &[id], false);
        groups.entry(opens).or_default().push(id);
    }
    flag(
        doc,
        &groups.remove(&BTreeSet::new()).unwrap_or_default(),
        true,
    );
    for set in groups.values().take(searches) {
        flag(doc, set, true);
        let now = regions_with(doc, cache);
        if now != found || seen(doc, &now) != *first {
            flag(doc, set, false);
        }
    }
}

type Fill = (RegionKey, Option<RegionFill>);

/// Takes those of `fills` that change nothing seen. `look` answers `None` when
/// the drawing looks as it did, else the areas that changed colour. Fills
/// named by those are left out together; only what can't be told so is tried
/// by halves. Past [`MAX_TRIES`] the rest are left out.
fn take_fills(
    doc: &mut Document,
    fills: &[Fill],
    look: &mut dyn FnMut(&Document) -> Option<BTreeSet<RegionKey>>,
) {
    let base = doc.region_fills.clone();
    let put = |doc: &mut Document, set: &[Fill]| {
        doc.region_fills = base.clone();
        for (key, fill) in set {
            match fill {
                Some(f) => doc.region_fills.insert(key.clone(), f.clone()),
                None => doc.region_fills.remove(key),
            };
        }
    };
    let mut fills = fills.to_vec();
    let mut tries = 0;
    loop {
        put(doc, &fills);
        tries += 1;
        let Some(differ) = look(doc) else {
            return;
        };
        let had = fills.len();
        fills.retain(|(key, _)| !differ.contains(key));
        if fills.len() == had || tries >= MAX_TRIES {
            break;
        }
    }
    let kept = sift(&fills, MAX_TRIES - tries, &mut |set| {
        put(doc, set);
        look(doc).is_none()
    });
    put(doc, &kept);
}

/// The `items` that `ok` accepts, with those accepted before them: the whole
/// list at once, and each refused list in two halves, asking at most `tries`
/// times. What is not asked about is left out.
fn sift<T: Clone>(items: &[T], tries: usize, ok: &mut dyn FnMut(&[T]) -> bool) -> Vec<T> {
    fn go<T: Clone>(
        items: &[T],
        kept: &mut Vec<T>,
        tries: &mut usize,
        ok: &mut dyn FnMut(&[T]) -> bool,
    ) {
        if items.is_empty() || *tries == 0 {
            return;
        }
        *tries -= 1;
        let before = kept.len();
        kept.extend_from_slice(items);
        if ok(kept) {
            return;
        }
        kept.truncate(before);
        if items.len() > 1 {
            let (a, b) = items.split_at(items.len() / 2);
            go(a, kept, tries, ok);
            go(b, kept, tries, ok);
        }
    }
    let mut kept = Vec::new();
    let mut tries = tries;
    go(items, &mut kept, &mut tries, ok);
    kept
}

/// [`migrate_bezier_joins`] for the layers now visible, once some end may
/// join. The whole drawing is searched twice, or once more if a boolean keeps
/// its layer as it was.
fn join_old(doc: &mut Document) {
    // Without the joins: what the file's own build saw.
    let mut unjoined = RegionCache::unjoined();
    let old = regions_with(doc, &mut unjoined);
    // The Béziers' arcs are the same with and without the joins.
    let mut joined = unjoined.arcs_only();
    let mut now = regions_with(doc, &mut joined);
    if !doc.booleans.is_empty() {
        // On a boolean's layers, `old` is what flagging every one would give.
        let mut all = doc.clone();
        for b in all.booleans.values_mut() {
            b.old_search = true;
        }
        let changed: Vec<BooleanId> = doc
            .booleans
            .keys()
            .copied()
            .filter(|&id| made_by(doc, &now, id) != made_by(&all, &old, id))
            .collect();
        for id in &changed {
            if let Some(b) = doc.booleans.get_mut(id) {
                b.old_search = true;
            }
        }
        if !changed.is_empty() && !doc.region_fills.is_empty() {
            now = regions_with(doc, &mut joined);
        }
    }
    if doc.region_fills.is_empty() {
        return;
    }
    for (key, fill) in closing_fills(doc, &old, doc, &now) {
        match fill {
            Some(f) => doc.region_fills.insert(key, f),
            None => doc.region_fills.remove(&key),
        };
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::region_fill::RegionFill;
    use crate::regions::{fits, regions};
    use crate::{Command, LayerId, Sketcher, Style};
    use locus_geom::Cubic;

    fn v(x: f64, y: f64) -> Vec2 {
        Vec2::new(x, y)
    }

    fn add(s: &mut Sketcher, geom: Geom) -> EntityId {
        let layer: LayerId = *s.document().layers().keys().next().unwrap();
        s.apply(&Command::AddEntity {
            layer,
            construction: false,
            style: Style::default(),
            geom,
        })
        .unwrap()
        .entities[0]
    }

    fn point(s: &mut Sketcher, pos: Vec2) -> EntityId {
        add(s, Geom::Point { pos })
    }

    fn line(s: &mut Sketcher, a: EntityId, b: EntityId) -> EntityId {
        add(s, Geom::Line { start: a, end: b })
    }

    /// A Bézier from (-50, 0) to (50, 0), bent by `y`.
    fn bent(s: &mut Sketcher, y: f64) -> (EntityId, Cubic) {
        let q = [v(-50.0, 0.0), v(-20.0, y), v(20.0, y), v(50.0, 0.0)];
        let [start, start_ctrl, end_ctrl, end] = q.map(|p| point(s, p));
        let id = add(
            s,
            Geom::Bezier {
                start,
                start_ctrl,
                end_ctrl,
                end,
            },
        );
        (id, Cubic::new(q[0], q[1], q[2], q[3]))
    }

    /// Two lines from (0, 70) down to the curve, their ends `gap` above it.
    /// Returns the apex and the two ends.
    fn triangle(s: &mut Sketcher, c: &Cubic, ta: f64, tb: f64, gap: f64) -> [EntityId; 3] {
        let top = point(s, v(0.0, 70.0));
        let [a, b] = [ta, tb].map(|t| point(s, c.eval(t) + v(0.0, gap)));
        line(s, top, a);
        line(s, top, b);
        [top, a, b]
    }

    fn closed(s: &Sketcher, at: Vec2) -> bool {
        s.regions().iter().any(|r| r.contains(at))
    }

    fn mid(s: &Sketcher, ids: [EntityId; 3]) -> Vec2 {
        let [a, b, c] = ids.map(|id| s.document().point_pos(id).unwrap());
        (a + b + c) * (1.0 / 3.0)
    }

    #[test]
    fn ends_just_short_of_a_bezier_close_the_area() {
        for y in [30.0, -30.0] {
            for gap in [0.0, 0.0015, -0.0015] {
                for k in 0..10 {
                    let k = f64::from(k);
                    let mut s = Sketcher::new(Document::new());
                    let (_, c) = bent(&mut s, y);
                    let ids = triangle(&mut s, &c, 0.12 + 0.02 * k, 0.88 - 0.02 * k, gap);
                    assert!(closed(&s, mid(&s, ids)), "bend {y}, gap {gap}, {k}");
                }
            }
            let mut s = Sketcher::new(Document::new());
            let (_, c) = bent(&mut s, y);
            let ids = triangle(&mut s, &c, 0.2, 0.8, 0.01);
            assert!(!closed(&s, mid(&s, ids)), "a real gap stays open");
        }
    }

    #[test]
    fn an_end_on_a_bezier_joint_closes_the_area() {
        let mut s = Sketcher::new(Document::new());
        let (_, c) = bent(&mut s, 30.0);
        let ids = triangle(&mut s, &c, 0.0, 1.0, 0.0);
        assert!(closed(&s, mid(&s, ids)));
    }

    #[test]
    fn a_line_ending_on_a_joining_line_keeps_its_areas() {
        let mut s = Sketcher::new(Document::new());
        let (_, c) = bent(&mut s, -30.0);
        let [top, a, b] = triangle(&mut s, &c, 0.2, 0.8, 0.0015);
        let pos = |s: &Sketcher, id| s.document().point_pos(id).unwrap();
        let (top, a, b) = (pos(&s, top), pos(&s, a), pos(&s, b));
        let p = point(&mut s, top.lerp(a, 0.5));
        let q = point(&mut s, top.lerp(b, 0.5));
        line(&mut s, p, q);
        for at in [top.lerp(a.lerp(b, 0.5), 0.2), top.lerp(a.lerp(b, 0.5), 0.8)] {
            assert!(closed(&s, at), "{at:?}");
        }
    }

    #[test]
    fn a_shared_end_that_overshoots_adds_no_sliver() {
        for y in [30.0, -30.0] {
            let mut s = Sketcher::new(Document::new());
            let (_, c) = bent(&mut s, y);
            let end = point(&mut s, c.eval(0.4) + v(0.0, -0.0015));
            for from in [v(-30.0, 60.0), v(25.0, 65.0)] {
                let from = point(&mut s, from);
                line(&mut s, from, end);
            }
            let ids = s
                .document()
                .entities()
                .iter()
                .map(|(id, _)| id.get())
                .collect();
            let drawn = crate::regions::curves_as_drawn(s.document(), &ids);
            let before = locus_region::detect(&drawn).len();
            println!("sliver areas without joining, bend {y}: {before}");
            assert_eq!(s.regions().len(), before, "bend {y}");
        }
    }

    /// A drawing saved with the area still open, its surroundings filled:
    /// the colour was stored against the area as the old search found it,
    /// which is what a drawing with the ends further off gives.
    #[test]
    fn a_stored_fill_stays_on_both_parts_once_the_area_closes() {
        let red = RegionFill::colour([200, 0, 0]);
        for island in [false, true] {
            let draw = |gap: f64| {
                let mut s = Sketcher::new(Document::new());
                let (_, c) = bent(&mut s, -30.0);
                // Either the curve lies inside a square, or it spans one.
                let (l, r) = if island { (-60.0, 60.0) } else { (-50.0, 50.0) };
                let corners = [v(l, -40.0), v(r, -40.0), v(r, 90.0), v(l, 90.0)];
                let p = if island {
                    corners.map(|q| point(&mut s, q))
                } else {
                    let ends = [v(-50.0, 0.0), v(50.0, 0.0)].map(|at| {
                        s.document()
                            .entities()
                            .iter()
                            .find(|(_, e)| matches!(e.geom, Geom::Point { pos } if pos == at))
                            .unwrap()
                            .0
                    });
                    let q = [corners[2], corners[3]].map(|q| point(&mut s, q));
                    [ends[0], ends[1], q[0], q[1]]
                };
                for i in usize::from(!island)..4 {
                    line(&mut s, p[i], p[(i + 1) % 4]);
                }
                let ids = triangle(&mut s, &c, 0.2, 0.8, gap);
                (s, ids)
            };
            let around = v(-45.0, 80.0);
            let (mut open, _) = draw(0.01);
            let key = open
                .regions()
                .iter()
                .find(|g| g.contains(around))
                .unwrap()
                .key
                .clone();
            open.apply(&Command::SetRegionFill {
                regions: vec![key.clone()],
                fill: Some(red.clone()),
            })
            .unwrap();
            let (s, ids) = draw(0.0015);
            let mut saved = s.document().clone();
            saved.region_fills.insert(key, red.clone());
            migrate_bezier_joins(&mut saved);
            let loaded = Sketcher::new(saved);
            let filled = |at: Vec2| {
                loaded
                    .regions()
                    .iter()
                    .zip(loaded.regions_maybe_stale().region_fills())
                    .any(|(g, f)| g.contains(at) && f.as_ref() == Some(&red))
            };
            let inside = mid(&loaded, ids);
            assert!(closed(&loaded, inside), "island {island}");
            assert!(filled(around), "island {island}: around");
            assert!(filled(inside), "island {island}: the closed part");
        }
    }

    /// The regions kept from edit to edit are those of a fresh load.
    #[test]
    fn random_edits_match_a_fresh_search() {
        let mut seed = 0x1010_u64;
        let mut rand = move |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        let mut s = Sketcher::new(Document::new());
        let curves = [bent(&mut s, 30.0), bent(&mut s, -30.0)];
        let mut lines: Vec<(EntityId, [EntityId; 2])> = Vec::new();
        for step in 0..250 {
            match rand(6) {
                0 | 1 => {
                    let gap = [0.0, 0.0015, -0.0015, 0.01][rand(4) as usize];
                    let t = rand(1000) as f64 / 1000.0;
                    let on = point(&mut s, curves[rand(2) as usize].1.eval(t) + v(0.0, gap));
                    let from = match lines.last() {
                        Some(l) if rand(2) == 0 => l.1[0],
                        _ => point(&mut s, v(rand(120) as f64 - 60.0, rand(100) as f64 - 50.0)),
                    };
                    lines.push((line(&mut s, from, on), [from, on]));
                }
                2 if !lines.is_empty() => {
                    let l = lines[rand(lines.len() as u64) as usize];
                    let id = l.1[rand(2) as usize];
                    if let Some(pos) = s.document().point_pos(id) {
                        let by = v(rand(9) as f64 - 4.0, rand(9) as f64 - 4.0) * 0.001;
                        let geom = Geom::Point { pos: pos + by };
                        let _ = s.apply(&Command::ModifyEntity { id, geom });
                    }
                }
                3 if !lines.is_empty() => {
                    let l = lines[rand(lines.len() as u64) as usize];
                    let _ = s.apply(&Command::DeleteEntity { id: l.0 });
                }
                4 => {
                    // Bend a curve a little.
                    let (id, _) = curves[rand(2) as usize];
                    let Some(Geom::Bezier { start_ctrl, .. }) =
                        s.document().entity(id).map(|e| e.geom.clone())
                    else {
                        continue;
                    };
                    let pos = s.document().point_pos(start_ctrl).unwrap();
                    let geom = Geom::Point {
                        pos: pos + v(0.0, rand(3) as f64 - 1.0),
                    };
                    let _ = s.apply(&Command::ModifyEntity {
                        id: start_ctrl,
                        geom,
                    });
                }
                _ => {
                    if rand(3) == 0 {
                        let _ = s.redo();
                    } else {
                        let _ = s.undo();
                    }
                }
            }
            let fresh = crate::regions::regions(s.document());
            let kept = s.regions();
            assert_eq!(
                kept.iter().map(|r| &r.key).collect::<Vec<_>>(),
                fresh.iter().map(|r| &r.key).collect::<Vec<_>>(),
                "step {step}"
            );
            for (a, b) in kept.iter().zip(&fresh) {
                assert!(
                    (a.area() - b.area()).abs() < 1e-6,
                    "step {step}: {:?}",
                    a.key
                );
            }
        }
    }

    /// The reach, at its limit: distances from the arcs the search uses.
    #[test]
    fn the_reach_ends_at_two_export_tolerances() {
        assert!((JOIN_REACH - 0.002).abs() < 1e-12);
        for y in [30.0, -30.0] {
            for (gap, joins) in [(0.0019, true), (0.0021, false), (0.003, false)] {
                let mut s = Sketcher::new(Document::new());
                let (id, _) = bent(&mut s, y);
                let arcs = crate::regions::curves_as_drawn(s.document(), &[id.get()].into());
                // A point `gap` off an arc, on the side the lines come from.
                let off = |x: f64| {
                    let mid = |c: &Curve| seg(c.shape).unwrap().at(0.5);
                    let arc = arcs
                        .iter()
                        .min_by(|a, b| (mid(a).x - x).abs().total_cmp(&(mid(b).x - x).abs()))
                        .unwrap();
                    let at = mid(arc);
                    let normal = match arc.shape {
                        Shape::Arc(a) => at - a.center,
                        Shape::Line(l) => (l.b - l.a).perp(),
                        Shape::Circle(_) => unreachable!(),
                    };
                    let up = normal * (normal.y.signum() / normal.length());
                    at + up * gap
                };
                let ends = [off(-25.0), off(25.0)];
                let top = point(&mut s, v(0.0, 70.0));
                for end in ends {
                    let end = point(&mut s, end);
                    line(&mut s, top, end);
                }
                let inside = (v(0.0, 70.0) + ends[0] + ends[1]) * (1.0 / 3.0);
                assert_eq!(closed(&s, inside), joins, "bend {y}, gap {gap}");
            }
        }
    }

    /// Lines drawn across a filled area between two curves, each end just
    /// short: the area divides, and every part keeps its colour.
    #[test]
    fn lines_between_two_curves_divide_the_area_and_keep_its_colour() {
        let red = RegionFill::colour([200, 0, 0]);
        let mut s = Sketcher::new(Document::new());
        let (_, low) = bent(&mut s, -30.0);
        let (_, high) = bent(&mut s, 30.0);
        let key = s.regions()[0].key.clone();
        s.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(red.clone()),
        })
        .unwrap();
        for (k, t) in [0.3, 0.5, 0.7].into_iter().enumerate() {
            let a = point(&mut s, low.eval(t) + v(0.0, 0.0015));
            let b = point(&mut s, high.eval(t) + v(0.0, -0.0015));
            line(&mut s, a, b);
            assert_eq!(s.regions().len(), k + 2);
        }
        for sketch in [&s, &Sketcher::new(s.document().clone())] {
            sketch.settle_regions();
            assert_eq!(sketch.regions().len(), 4);
            let fills = sketch.regions_maybe_stale().region_fills();
            assert!(fills.iter().all(|f| f.as_ref() == Some(&red)), "{fills:?}");
        }
    }

    /// A flagged layer keeps its ends open, and so does one that works with
    /// it; another joins its own.
    #[test]
    fn a_flagged_layer_leaves_its_neighbours_joined() {
        let mut s = Sketcher::new(Document::new());
        let (_, c) = bent(&mut s, 30.0);
        let first = triangle(&mut s, &c, 0.2, 0.8, 0.0015);
        let at = mid(&s, first);
        s.apply(&Command::AddLayer {
            name: "Second".into(),
            colour: [0, 0, 0],
            operation: crate::Operation::Draw,
        })
        .unwrap();
        let second_layer = *s.document().layers().keys().max().unwrap();
        // The same shape, 200 to the right, on the second layer.
        let by = v(200.0, 0.0);
        let mut put = |geom| {
            s.apply(&Command::AddEntity {
                layer: second_layer,
                construction: false,
                style: Style::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let q = [c.p0, c.c0, c.c1, c.p1].map(|p| put(Geom::Point { pos: p + by }));
        put(Geom::Bezier {
            start: q[0],
            start_ctrl: q[1],
            end_ctrl: q[2],
            end: q[3],
        });
        let top = put(Geom::Point {
            pos: v(0.0, 70.0) + by,
        });
        for t in [0.2, 0.8] {
            let end = put(Geom::Point {
                pos: c.eval(t) + v(0.0, 0.0015) + by,
            });
            put(Geom::Line { start: top, end });
        }
        let other = at + by;
        assert!(closed(&s, at) && closed(&s, other));
        let mut doc = s.document().clone();
        let key = crate::regions::regions(&doc)
            .into_iter()
            .find(|r| r.contains(at))
            .unwrap()
            .key;
        let id = crate::BooleanId::new(doc.alloc_id().unwrap());
        doc.booleans.insert(
            id,
            crate::boolean::Boolean {
                op: locus_region::BoolOp::Union,
                targets: vec![key],
                tools: Vec::new(),
                result: None,
                follow: None,
                picked: None,
                old_search: true,
            },
        );
        let found = |doc: &Document, p: Vec2| {
            let regions = crate::regions::regions(doc);
            regions.iter().any(|r| r.contains(p))
        };
        assert!(!found(&doc, at), "the flagged layer stays open");
        assert!(found(&doc, other), "the other joins");
        doc.layers_interact = true;
        assert!(
            !found(&doc, at) && !found(&doc, other),
            "they work together"
        );
    }

    /// Where the check says nothing can join, nothing does: the whole
    /// migration changes nothing, and every part of the drawing is as drawn.
    #[test]
    fn a_skipped_file_is_one_the_migration_leaves_alone() {
        let mut seed = 0x58_u64;
        let mut rand = move |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        let reach = JOIN_REACH + EXPORT_TOL;
        let gaps = [0.0, JOIN_REACH, reach - 1e-6, reach, reach + 1e-6, 0.01];
        let (mut skipped, mut run) = (0, 0);
        for round in 0..300 {
            let mut s = Sketcher::new(Document::new());
            let (_, c) = bent(&mut s, 30.0);
            let gap = gaps[rand(6) as usize] * if rand(2) == 0 { 1.0 } else { -1.0 };
            let t = rand(1000) as f64 / 1000.0;
            let on = match rand(4) {
                // At, or just off, the curve's own end.
                0 => c.p1 + v(gap, 0.0),
                _ => {
                    let d = c.derivative(t);
                    c.eval(t) + v(-d.y, d.x) * (gap / d.length())
                }
            };
            let [a, b] = [on, v(rand(60) as f64 - 30.0, 60.0)].map(|p| point(&mut s, p));
            match rand(3) {
                0 => {
                    let centre = point(&mut s, on + v(5.0, 0.0));
                    let end = point(&mut s, on + v(5.0, 5.0));
                    add(
                        &mut s,
                        Geom::Arc {
                            center: centre,
                            start: a,
                            end,
                        },
                    );
                }
                1 => {
                    // Another curve ending there.
                    let ctrl = [v(0.0, 80.0), v(20.0, 80.0)].map(|p| point(&mut s, p));
                    add(
                        &mut s,
                        Geom::Bezier {
                            start: a,
                            start_ctrl: ctrl[0],
                            end_ctrl: ctrl[1],
                            end: b,
                        },
                    );
                }
                _ => {
                    line(&mut s, a, b);
                }
            }
            let mut doc = s.document().clone();
            let keys: Vec<_> = crate::regions::regions(&doc)
                .into_iter()
                .map(|r| r.key)
                .collect();
            for key in keys {
                doc.region_fills
                    .insert(key, RegionFill::colour([200, 0, 0]));
            }
            if may_join(&doc) {
                run += 1;
                continue;
            }
            skipped += 1;
            let mut full = doc.clone();
            join_old(&mut full);
            assert_eq!(full, doc, "round {round} gap {gap}");
            let ids: BTreeSet<u64> = doc.entities().iter().map(|(id, _)| id.get()).collect();
            for leave_out in &ids {
                let mut part = ids.clone();
                part.remove(leave_out);
                assert_eq!(
                    crate::regions::region_curves_of(&doc, &part),
                    crate::regions::curves_as_drawn(&doc, &part),
                    "round {round} gap {gap} without {leave_out}"
                );
            }
        }
        assert!(skipped > 30 && run > 30, "{skipped} {run}");
    }

    #[test]
    fn a_hidden_layer_is_migrated_too() {
        let mut s = Sketcher::new(Document::new());
        let (_, c) = bent(&mut s, 30.0);
        let ids = triangle(&mut s, &c, 0.2, 0.8, 0.0015);
        let at = mid(&s, ids);
        let mut doc = s.document().clone();
        let square = [
            v(-60.0, -40.0),
            v(60.0, -40.0),
            v(60.0, 90.0),
            v(-60.0, 90.0),
        ];
        let mut ed = Sketcher::new(doc.clone());
        let q = square.map(|p| point(&mut ed, p));
        for i in 0..4 {
            line(&mut ed, q[i], q[(i + 1) % 4]);
        }
        doc = ed.document().clone();
        let mut open = doc.clone();
        let mut unjoined = RegionCache::unjoined();
        let outer = regions_with(&open, &mut unjoined)
            .into_iter()
            .find(|r| r.contains(v(-55.0, 80.0)))
            .unwrap()
            .key;
        open.region_fills
            .insert(outer, RegionFill::colour([200, 0, 0]));
        let layer = *open.layers.keys().next().unwrap();
        let shown =
            |doc: &mut Document, visible| doc.layers.get_mut(&layer).unwrap().visible = visible;
        let mut hidden = open.clone();
        shown(&mut hidden, false);
        migrate_bezier_joins(&mut hidden);
        shown(&mut hidden, true);
        migrate_bezier_joins(&mut open);
        assert_eq!(hidden, open);
        let regions = regions(&hidden);
        let fills = crate::region_fill::resolve(&hidden, &regions);
        let filled = regions
            .iter()
            .zip(&fills)
            .any(|(r, f)| r.contains(at) && f.is_some());
        assert!(filled, "the part closed on the hidden layer");
    }

    /// A square on a second layer, filled, and on the first a triangle whose
    /// ends stop short of the bent curve.
    fn hidden_pair(interact: bool) -> (Document, crate::LayerId, Vec2) {
        let mut s = Sketcher::new(Document::new());
        let first = *s.document().layers().keys().next().unwrap();
        let (_, c) = bent(&mut s, 30.0);
        let ids = triangle(&mut s, &c, 0.2, 0.8, 0.0015);
        let at = mid(&s, ids);
        // The area around it, whose colour the newly closed part must take.
        let q = [
            v(-60.0, -40.0),
            v(60.0, -40.0),
            v(60.0, 90.0),
            v(-60.0, 90.0),
        ];
        let q = q.map(|p| point(&mut s, p));
        for i in 0..4 {
            line(&mut s, q[i], q[(i + 1) % 4]);
        }
        let mut doc = s.document().clone();
        let second = crate::LayerId::new(doc.alloc_id().unwrap());
        let layer = doc.layers[&first].clone();
        doc.layers.insert(second, layer);
        let mut s = Sketcher::new(doc);
        let q = [v(90.0, 0.0), v(110.0, 0.0), v(110.0, 20.0), v(90.0, 20.0)];
        let q = q.map(|p| point(&mut s, p));
        for i in 0..4 {
            line(&mut s, q[i], q[(i + 1) % 4]);
        }
        let mut doc = s.document().clone();
        let square: Vec<EntityId> = doc
            .entities
            .iter()
            .filter(|(_, e)| matches!(e.geom, Geom::Line { .. }))
            .map(|(id, _)| id)
            .collect();
        for id in &square[square.len() - 4..] {
            doc.entities.get_mut(*id).unwrap().layer = second;
        }
        doc.layers_interact = interact;
        for r in regions_with(&doc, &mut RegionCache::unjoined()) {
            doc.region_fills
                .insert(r.key, RegionFill::colour([200, 0, 0]));
        }
        (doc, first, at)
    }

    fn painted(doc: &Document, at: Vec2) -> bool {
        let found = regions(doc);
        let fills = crate::region_fill::resolve(doc, &found);
        found
            .iter()
            .zip(&fills)
            .any(|(r, f)| r.contains(at) && f.is_some())
    }

    #[test]
    fn showing_a_hidden_layer_after_opening_shows_it_coloured() {
        for interact in [false, true] {
            let (doc, first, at) = hidden_pair(interact);
            let mut hidden = doc.clone();
            hidden.layers.get_mut(&first).unwrap().visible = false;
            let before = regions(&hidden);
            let fills = crate::region_fill::resolve(&hidden, &before);
            migrate_bezier_joins(&mut hidden);
            assert_eq!(regions(&hidden), before, "interact {interact}");
            assert_eq!(crate::region_fill::resolve(&hidden, &before), fills);
            hidden.layers.get_mut(&first).unwrap().visible = true;
            assert!(painted(&hidden, at), "interact {interact}");
        }
    }

    #[test]
    fn a_joined_shape_on_a_hidden_layer_keeps_its_layer() {
        let (mut doc, first, _) = hidden_pair(false);
        let around = regions_with(&doc, &mut RegionCache::unjoined())
            .into_iter()
            .find(|r| r.contains(v(-55.0, 80.0)))
            .unwrap()
            .key;
        let id = BooleanId::new(doc.alloc_id().unwrap());
        doc.booleans.insert(
            id,
            crate::boolean::Boolean {
                op: locus_region::BoolOp::Union,
                targets: vec![around],
                tools: Vec::new(),
                result: Some(crate::boolean::BooleanResult {
                    style: Style::default(),
                    keep_sources: false,
                    fill_over: false,
                }),
                follow: None,
                picked: None,
                old_search: false,
            },
        );
        doc.layers.get_mut(&first).unwrap().visible = false;
        let before = regions(&doc);
        migrate_bezier_joins(&mut doc);
        assert!(doc.boolean(id).unwrap().old_search);
        assert_eq!(regions(&doc), before);
    }

    /// The hidden layer has nothing to join: the second pass stores nothing.
    #[test]
    fn a_hidden_layer_with_nothing_to_join_adds_nothing() {
        let (mut open, first, _) = hidden_pair(false);
        let second = *open.layers.keys().find(|l| **l != first).unwrap();
        let mut hidden = open.clone();
        hidden.layers.get_mut(&second).unwrap().visible = false;
        migrate_bezier_joins(&mut hidden);
        migrate_bezier_joins(&mut open);
        hidden.layers.get_mut(&second).unwrap().visible = true;
        assert_eq!(hidden, open);
    }

    #[test]
    fn refused_among_many_are_found_by_halves_as_one_by_one() {
        let items: Vec<u32> = (0..200).collect();
        let fine = |n: &u32| ![3, 41, 42, 199].contains(n);
        let mut tries = 0;
        let kept = sift(&items, 1000, &mut |set| {
            tries += 1;
            set.iter().all(fine)
        });
        let one_by_one: Vec<u32> = items.iter().copied().filter(fine).collect();
        assert_eq!(kept, one_by_one);
        assert!(tries < 60, "{tries}");
        // Out of tries, what was not asked about is left out.
        let kept = sift(&items, 10, &mut |set| set.iter().all(fine));
        assert!(kept.iter().all(fine) && kept.len() < one_by_one.len());
    }

    /// A drawing with areas, and `n` new fills of no area of it.
    fn with_new_fills(n: u64) -> (Document, Vec<Fill>) {
        let (doc, _, _) = hidden_pair(false);
        let mut key = doc.region_fills.keys().next().unwrap().clone();
        let fills = (0..n)
            .map(|i| {
                key.bounds = vec![u64::MAX - i];
                (key.clone(), Some(RegionFill::colour([0, 0, 200])))
            })
            .collect();
        (doc, fills)
    }

    fn has(doc: &Document, fill: &Fill) -> bool {
        doc.region_fills.contains_key(&fill.0)
    }

    #[test]
    fn everything_refused_leaves_the_drawing_exactly_as_it_was() {
        let (before, fills) = with_new_fills(300);
        let mut doc = before.clone();
        let mut tries = 0;
        take_fills(&mut doc, &fills, &mut |d| {
            tries += 1;
            fills.iter().any(|f| has(d, f)).then(BTreeSet::new)
        });
        assert_eq!(doc, before);
        assert_eq!(
            crate::file::save(&doc).unwrap(),
            crate::file::save(&before).unwrap()
        );
        assert!(tries <= MAX_TRIES, "{tries}");
    }

    #[test]
    fn fills_named_as_changed_are_dropped_together_and_the_rest_halved() {
        let (before, fills) = with_new_fills(200);
        // Named: dropped at once, in one more try.
        let mut doc = before.clone();
        let mut tries = 0;
        take_fills(&mut doc, &fills, &mut |d| {
            tries += 1;
            let bad: BTreeSet<_> = fills[..150]
                .iter()
                .filter(|f| has(d, f))
                .map(|f| f.0.clone())
                .collect();
            (!bad.is_empty()).then_some(bad)
        });
        assert_eq!(tries, 2);
        assert!(!fills[..150].iter().any(|f| has(&doc, f)));
        assert!(fills[150..].iter().all(|f| has(&doc, f)));
        // Two fine alone but not together: one is kept, the other not.
        let mut doc = before.clone();
        take_fills(&mut doc, &fills[..8], &mut |d| {
            (has(d, &fills[1]) && has(d, &fills[6])).then(BTreeSet::new)
        });
        assert!(has(&doc, &fills[1]) && !has(&doc, &fills[6]));
        assert_eq!(fills[..8].iter().filter(|f| has(&doc, f)).count(), 7);
    }

    #[test]
    fn marking_twenty_shapes_on_a_hidden_layer_costs_no_search_each() {
        let searches = |shapes: u64| {
            let (mut doc, first, _) = hidden_pair(false);
            let around = regions_with(&doc, &mut RegionCache::unjoined())
                .into_iter()
                .find(|r| r.contains(v(-55.0, 80.0)))
                .unwrap()
                .key;
            for _ in 0..shapes {
                let id = BooleanId::new(doc.alloc_id().unwrap());
                doc.booleans.insert(id, union_of(around.clone()));
            }
            doc.layers.get_mut(&first).unwrap().visible = false;
            let at = fits::SEARCHES.with(std::cell::Cell::get);
            migrate_bezier_joins(&mut doc);
            assert_eq!(
                doc.booleans.values().filter(|b| b.old_search).count() as u64,
                shapes
            );
            fits::SEARCHES.with(std::cell::Cell::get) - at
        };
        assert_eq!(searches(20), searches(1));
    }

    fn union_of(target: RegionKey) -> crate::boolean::Boolean {
        crate::boolean::Boolean {
            op: locus_region::BoolOp::Union,
            targets: vec![target],
            tools: Vec::new(),
            result: Some(crate::boolean::BooleanResult {
                style: Style::default(),
                keep_sources: false,
                fill_over: false,
            }),
            follow: None,
            picked: None,
            old_search: false,
        }
    }

    /// A mark that would open a visible layer's ends costs a search; with
    /// none left it is left off, and nothing seen differs.
    #[test]
    fn past_the_searches_nothing_seen_on_opening_differs() {
        let (mut doc, first, _) = hidden_pair(true);
        let around = regions_with(&doc, &mut RegionCache::unjoined())
            .into_iter()
            .find(|r| r.contains(v(-55.0, 80.0)))
            .unwrap()
            .key;
        let id = BooleanId::new(doc.alloc_id().unwrap());
        doc.booleans.insert(id, union_of(around));
        // The shape's layer is shown and the one working with it hidden, so
        // that marking the shape opens a visible layer.
        let second = *doc.layers.keys().find(|l| **l != first).unwrap();
        let square = regions_with(&doc, &mut RegionCache::unjoined())
            .into_iter()
            .find(|r| r.contains(v(100.0, 10.0)))
            .unwrap()
            .key;
        let on_hidden = BooleanId::new(doc.alloc_id().unwrap());
        doc.booleans.insert(on_hidden, union_of(square));
        doc.layers.get_mut(&second).unwrap().visible = false;
        let mut cache = RegionCache::default();
        let found = regions_with(&doc, &mut cache);
        let what = seen(&doc, &found);
        let before = doc.clone();
        flag_hidden(&mut doc, &[on_hidden], &found, &what, &mut cache, 0);
        assert_eq!(doc, before);
        assert_eq!(regions_with(&doc, &mut cache), found);
        assert_eq!(seen(&doc, &found), what);
        assert!(searches_for(96_600) == MIN_SEARCHES && searches_for(1_000) == 400);
    }
}
