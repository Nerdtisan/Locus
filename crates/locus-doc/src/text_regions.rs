// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regions made from a text's letters (#538, SPEC §6.3, §9, format v34).
//!
//! With **Create regions** on ([`TextData::create_regions`]), each closed
//! outline of the text (a letter, or a letter's part such as an "i"'s dot)
//! is a region with its counters as holes. The regions are keyed by the text
//! entity, and by the outline's place in the text (`RegionKey::index`), so
//! they follow the text through every move, rotation, scale and path.
//!
//! Letters are regions of their own: they neither split nor are split by
//! other shapes on the layer, or by one another. So a fill can't be lost to
//! a shape drawn near the text, and region detection never sees a long
//! text's many curves (#512).
//!
//! With **Cut out** ([`TextData::cut_out`], #564) the shapes' regions behind
//! the letters, on the same layer, lose the letters from their **areas**
//! ([`cut_out`]): their fills, booleans and gradient hatch have
//! letter-shaped holes, and a counter (the inside of an "o") is still the
//! shape's. The shape stays one region under its own key, so no fill ever
//! moves as the text is edited, or the choice is changed.
//!
//! An edit to the words renumbers the outlines. [`carry`] moves stored
//! fills along: outlines with the same shape in the same order are the same
//! letter.

use std::collections::BTreeMap;

use locus_geom::{Aabb, EXPORT_TOL, Piece, Vec2};
use locus_region::{Area, Edge, Loop, Region, RegionKey, SNAP, Seg};
use locus_text::Contour;

use crate::document::Document;
use crate::entity::Geom;
use crate::ids::{EntityId, LayerId};
use crate::text::{TextData, frame};

/// Most outlines one text makes regions of. A longer text makes none, and
/// says so ([`problem`]).
pub const MAX_TEXT_REGIONS: usize = 2_000;

/// One outline: which of its group's contours bound it and which are holes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Outline {
    outer: usize,
    holes: Vec<usize>,
}

/// A contour as a closed loop of lines and arcs, each edge on `source`.
/// `None` for an open or empty one.
fn to_loop(c: &Contour, source: u64) -> Option<Loop> {
    if !c.closed || c.segs.is_empty() {
        return None;
    }
    let mut edges = Vec::new();
    let mut push = |seg: Seg| {
        if seg.length() > SNAP {
            edges.push(Edge { seg, source });
        }
    };
    let mut from = c.start;
    for (s, cubic) in c.segs.iter().zip(c.cubics()) {
        match s {
            locus_text::Seg::Line { end } => push(Seg::Line { a: from, b: *end }),
            locus_text::Seg::Cubic { .. } => {
                for (piece, back) in cubic.to_pieces_oriented(EXPORT_TOL) {
                    push(match piece {
                        Piece::Line(l) => Seg::Line { a: l.a, b: l.b },
                        Piece::Arc(a) => {
                            let arc = Seg::Arc {
                                center: a.center,
                                radius: a.radius(),
                                start: a.start_angle(),
                                sweep: a.sweep(),
                            };
                            if back { arc.reversed() } else { arc }
                        }
                    });
                }
            }
        }
        from = s.end();
    }
    push(Seg::Line {
        a: from,
        b: c.start,
    });
    (edges.len() >= 2).then_some(Loop { edges })
}

/// The outlines among `loops` (one glyph's, or a whole text's) by nesting:
/// an outline inside an even number of others is solid, and the next ones in
/// are its holes. In the order of the loops.
fn outlines(loops: &[Option<Loop>]) -> Vec<Outline> {
    let boxes: Vec<Option<Aabb>> = loops
        .iter()
        .map(|l| l.as_ref().and_then(Loop::bbox))
        .collect();
    let inside = |i: usize, j: usize| -> bool {
        let (Some(l), Some(bi), Some(bj)) = (&loops[j], boxes[i], boxes[j]) else {
            return false;
        };
        let contains = bj.min.x <= bi.min.x
            && bj.min.y <= bi.min.y
            && bj.max.x >= bi.max.x
            && bj.max.y >= bi.max.y;
        let Some(p) = loops[i].as_ref().and_then(|l| l.edges.first()) else {
            return false;
        };
        contains && l.winding(p.seg.at(0.5)) != 0
    };
    // Only an outline that starts left of another, by no more than the
    // widest one, can hold it: in text that is a handful per line.
    let mut by_left: Vec<(f64, usize)> = boxes
        .iter()
        .enumerate()
        .filter_map(|(i, b)| b.map(|b| (b.min.x, i)))
        .collect();
    by_left.sort_by(|a, b| a.0.total_cmp(&b.0));
    let widest = boxes
        .iter()
        .flatten()
        .map(|b| b.max.x - b.min.x)
        .fold(0.0, f64::max);
    let parents: Vec<Vec<usize>> = (0..loops.len())
        .map(|i| {
            let Some(b) = boxes[i] else {
                return Vec::new();
            };
            let from = by_left.partition_point(|(x, _)| *x < b.min.x - widest);
            let to = by_left.partition_point(|(x, _)| *x <= b.min.x);
            by_left[from..to]
                .iter()
                .map(|(_, j)| *j)
                .filter(|j| *j != i && inside(i, *j))
                .collect()
        })
        .collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); loops.len()];
    for (i, p) in parents.iter().enumerate() {
        for j in p {
            if p.len() == parents[*j].len() + 1 {
                children[*j].push(i);
            }
        }
    }
    (0..loops.len())
        .filter(|i| loops[*i].is_some() && parents[*i].len().is_multiple_of(2))
        .map(|i| Outline {
            outer: i,
            holes: std::mem::take(&mut children[i]),
        })
        .collect()
}

/// The groups of contours nested among themselves: a path's glyphs one by
/// one (each about its own origin), else the whole layout.
fn groups(t: &TextData) -> Vec<&[Contour]> {
    match &t.path {
        Some(p) => p.run.glyphs.iter().map(|g| &g.contours[..]).collect(),
        None => vec![&t.layout.contours[..]],
    }
}

/// How many outlines the text has, up to one past [`MAX_TEXT_REGIONS`].
fn count(t: &TextData) -> usize {
    let mut n = 0;
    for g in groups(t) {
        // More contours than any text with the allowed outlines: not worth
        // nesting them (untrusted input).
        if g.len() > MAX_TEXT_REGIONS * 8 {
            return MAX_TEXT_REGIONS + 1;
        }
        let loops: Vec<Option<Loop>> = g.iter().map(|c| to_loop(c, 0)).collect();
        n += outlines(&loops).len();
        if n > MAX_TEXT_REGIONS {
            return MAX_TEXT_REGIONS + 1;
        }
    }
    n
}

/// Why this text makes no regions even with the option on, in words; `None`
/// when it does. Single-line fonts have no closed outlines.
#[must_use]
pub fn problem(t: &TextData) -> Option<&'static str> {
    if groups(t).iter().all(|g| !g.iter().any(|c| c.closed)) {
        return Some("Single-line fonts have no closed outlines to make regions from.");
    }
    (count(t) > MAX_TEXT_REGIONS)
        .then_some("The text is too long to make regions from: split it into shorter texts.")
}

/// Does region `r` come from a text's letters?
#[must_use]
pub fn is_text(doc: &Document, r: &Region) -> bool {
    // A boolean's result keeps its sources' edges (#602), letters' too.
    crate::boolean::result_of(doc, &r.key).is_none()
        && r.outer.edges.first().is_some_and(|e| {
            doc.entity(EntityId::new(e.source))
                .is_some_and(|e| matches!(e.geom, Geom::Text { .. }))
        })
}

/// Text `id`'s regions on the page, in outline order.
#[must_use]
pub(crate) fn of(doc: &Document, id: EntityId) -> Vec<Region> {
    let Some((t, anchor, dir)) = doc.text(id) else {
        return Vec::new();
    };
    if !t.create_regions || problem(t).is_some() {
        return Vec::new();
    }
    let Some(placed) = placed(doc, t, anchor, dir) else {
        return Vec::new();
    };
    let source = id.get();
    let mut out = Vec::new();
    let mut index = 0u32;
    for (local, placed) in groups(t).into_iter().zip(placed) {
        let nested: Vec<Option<Loop>> = local.iter().map(|c| to_loop(c, source)).collect();
        let found = outlines(&nested);
        let loops: Option<Vec<Option<Loop>>> =
            placed.map(|p| p.iter().map(|c| to_loop(c, source)).collect());
        for o in found {
            if let Some(loops) = &loops
                && let Some(outer) = loops.get(o.outer).and_then(Option::as_ref)
            {
                let turned = |l: &Loop, ccw: bool| {
                    if (l.area() > 0.0) == ccw {
                        l.clone()
                    } else {
                        l.reversed()
                    }
                };
                out.push(Region {
                    key: RegionKey {
                        bounds: vec![source],
                        index,
                    },
                    outer: turned(outer, true),
                    holes: o
                        .holes
                        .iter()
                        .filter_map(|h| loops.get(*h).and_then(Option::as_ref))
                        .map(|l| turned(l, false))
                        .collect(),
                });
            }
            index += 1;
        }
    }
    out
}

/// The contours of each of `t`'s groups as placed on the page; `None` in
/// the list for a glyph its path has no room for, `None` altogether when
/// the text can't be placed.
fn placed(
    doc: &Document,
    t: &TextData,
    anchor: EntityId,
    dir: EntityId,
) -> Option<Vec<Option<Vec<Contour>>>> {
    Some(match &t.path {
        Some(p) => match crate::path_text::path(doc, &p.curves, p.flip) {
            Ok((pts, closed)) => {
                crate::path_text::bend_glyphs(p, t.align, t.tracking, &pts, closed)
            }
            // A broken path leaves the text straight (#392); its letters
            // aren't the path's glyphs then, so there are no regions.
            Err(_) => return None,
        },
        None => {
            let (Some(a), Some(d)) = (doc.point_pos(anchor), doc.point_pos(dir)) else {
                return None;
            };
            vec![Some(t.layout.transformed(&frame(a, d)).contours)]
        }
    })
}

/// A text's outlines as placed (#613, New from selection): each filled
/// outline with its holes, outer first, and the open contours of a
/// single-line font. Curves stay curves.
pub(crate) fn placed_shapes(doc: &Document, id: EntityId) -> (Vec<Vec<Contour>>, Vec<Contour>) {
    let mut filled = Vec::new();
    let mut open = Vec::new();
    let Some((t, anchor, dir)) = doc.text(id) else {
        return (filled, open);
    };
    let Some(placed) = placed(doc, t, anchor, dir) else {
        return (filled, open);
    };
    for (local, placed) in groups(t).into_iter().zip(placed) {
        let Some(placed) = placed else { continue };
        if local.len() > MAX_TEXT_REGIONS * 8 {
            continue;
        }
        let nested: Vec<Option<Loop>> = local.iter().map(|c| to_loop(c, 0)).collect();
        for o in outlines(&nested) {
            let Some(outer) = placed.get(o.outer) else {
                continue;
            };
            filled.push(
                std::iter::once(outer.clone())
                    .chain(o.holes.iter().filter_map(|h| placed.get(*h).cloned()))
                    .collect(),
            );
        }
        open.extend(
            placed
                .into_iter()
                .filter(|c| !c.closed && !c.segs.is_empty()),
        );
    }
    (filled, open)
}

/// Every text's regions, reusing `cache` for texts that haven't changed.
#[derive(Debug, Default, Clone)]
pub(crate) struct TextCache(std::collections::HashMap<EntityId, Cached>);

#[derive(Debug, Clone)]
struct Cached {
    text: TextData,
    /// Where it stands: its points, and its path's polyline.
    at: (Option<Vec2>, Option<Vec2>, Vec<Vec2>),
    regions: Vec<Region>,
}

/// Add the regions of every visible text to `out`.
pub(crate) fn add(doc: &Document, cache: &mut TextCache, out: &mut Vec<Region>) {
    let mut kept = std::collections::HashMap::new();
    for (id, e) in doc.entities().iter() {
        let Geom::Text { anchor, dir, text } = &e.geom else {
            continue;
        };
        if !text.create_regions || e.construction || !doc.layer(e.layer).is_some_and(|l| l.visible)
        {
            continue;
        }
        let pts = text.path.as_ref().map_or_else(Vec::new, |p| {
            crate::path_text::path(doc, &p.curves, p.flip).map_or_else(|_| Vec::new(), |(p, _)| p)
        });
        let at = (doc.point_pos(*anchor), doc.point_pos(*dir), pts);
        let c = match cache.0.remove(&id) {
            Some(c) if c.at == at && c.text == **text => c,
            _ => Cached {
                text: (**text).clone(),
                at,
                regions: of(doc, id),
            },
        };
        out.extend(c.regions.iter().cloned());
        kept.insert(id, c);
    }
    cache.0 = kept;
}

/// What cut-out letters leave of each region (#564): its area less the
/// letters of the texts on its layer that are cut out; `None` where they
/// take nothing. One entry per region. Letters themselves are never cut.
#[must_use]
pub fn cut_out(doc: &Document, regions: &[Region]) -> Vec<Option<Area>> {
    struct Letter<'a> {
        region: &'a Region,
        bbox: Aabb,
    }
    let mut letters: BTreeMap<LayerId, Vec<Letter<'_>>> = BTreeMap::new();
    let mut text = vec![false; regions.len()];
    for (region, t) in regions.iter().zip(&mut text) {
        // A boolean's result (#602) was made from its sources less their
        // cut-out letters already: like a letter, nothing is cut from it.
        if crate::boolean::result_of(doc, &region.key).is_some() {
            *t = true;
            continue;
        }
        let source = region.outer.edges.first().map(|e| EntityId::new(e.source));
        let Some(e) = source.and_then(|id| doc.entity(id)) else {
            continue;
        };
        if let Geom::Text { text, .. } = &e.geom {
            *t = true;
            if let Some(bbox) = region.outer.bbox().filter(|_| text.cut_out) {
                letters
                    .entry(e.layer)
                    .or_default()
                    .push(Letter { region, bbox });
            }
        }
    }
    if letters.is_empty() {
        return vec![None; regions.len()];
    }
    let touch = |a: &Aabb, b: &Aabb| {
        a.min.x <= b.max.x && b.min.x <= a.max.x && a.min.y <= b.max.y && b.min.y <= a.max.y
    };
    regions
        .iter()
        .zip(&text)
        .map(|(r, is_letter)| {
            if *is_letter {
                return None;
            }
            let on_layer = letters.get(&crate::regions::layer_of(doc, r)?)?;
            let b = r.outer.bbox()?;
            let edges: Vec<(Aabb, &Edge)> = std::iter::once(&r.outer)
                .chain(&r.holes)
                .flat_map(|l| &l.edges)
                .map(|e| (e.seg.bbox(), e))
                .collect();
            let mut area = r.to_area();
            let mut crossing = Vec::new();
            let mut any = false;
            for l in on_layer.iter().filter(|l| touch(&l.bbox, &b)) {
                // A letter whose box no edge of the shape comes near is
                // wholly inside or outside: no boolean needed, however long
                // the text (#512).
                if edges.iter().any(|(e, _)| touch(e, &l.bbox)) {
                    crossing.push(l.region);
                } else if r.contains(l.region.outer.edges[0].seg.at(0.5)) {
                    let loops = std::iter::once(&l.region.outer).chain(&l.region.holes);
                    area.loops.extend(loops.map(Loop::reversed));
                    any = true;
                }
            }
            if !crossing.is_empty() {
                let cut = crossing.iter().map(|l| l.to_area()).collect::<Vec<_>>();
                let cut = locus_region::union_all(&cut);
                area = locus_region::boolean(&area, &cut, locus_region::BoolOp::Subtract);
                any = true;
            }
            any.then_some(area)
        })
        .collect()
}

/// An outline's shape, whatever its size and place: its contours measured
/// from its first point, in ems, rounded.
fn signature(t: &TextData, group: &[Contour], o: &Outline) -> Vec<i64> {
    let origin = group[o.outer].start;
    let mut out = Vec::new();
    for c in std::iter::once(o.outer).chain(o.holes.iter().copied()) {
        let c = &group[c];
        let mut put = |p: Vec2| {
            for v in [p.x - origin.x, p.y - origin.y] {
                #[allow(clippy::cast_possible_truncation)]
                out.push((v / t.size * 1e4).round() as i64);
            }
        };
        put(c.start);
        for s in &c.segs {
            match s {
                locus_text::Seg::Line { end } => put(*end),
                locus_text::Seg::Cubic { c0, c1, end } => {
                    put(*c0);
                    put(*c1);
                    put(*end);
                }
            }
        }
        out.push(i64::MIN); // between contours
    }
    out
}

fn signatures(t: &TextData) -> Vec<Vec<i64>> {
    let mut out = Vec::new();
    for g in groups(t) {
        let loops: Vec<Option<Loop>> = g.iter().map(|c| to_loop(c, 0)).collect();
        out.extend(outlines(&loops).iter().map(|o| signature(t, g, o)));
    }
    out
}

/// Where each of `old`'s entries went in `new`: the longest run of equal
/// entries in the same order.
fn matching(old: &[Vec<i64>], new: &[Vec<i64>]) -> BTreeMap<usize, usize> {
    let mut out = BTreeMap::new();
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    out.extend((0..head).map(|i| (i, i)));
    out.extend((1..=tail).map(|k| (old.len() - k, new.len() - k)));
    let (a, b) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
    // Longest common subsequence of what is between (both at most
    // MAX_TEXT_REGIONS long).
    let w = b.len() + 1;
    let mut best = vec![0u16; (a.len() + 1) * w];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            best[i * w + j] = if a[i] == b[j] {
                best[(i + 1) * w + j + 1] + 1
            } else {
                best[(i + 1) * w + j].max(best[i * w + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            out.insert(head + i, head + j);
            i += 1;
            j += 1;
        } else if best[(i + 1) * w + j] >= best[i * w + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// Where the fills of text `id`'s letters go when it changes from `before`
/// to `after`: for each outline, its new place (`None`: the letter is gone).
/// Empty when nothing moves.
pub(crate) fn carry(
    id: EntityId,
    before: &TextData,
    after: &TextData,
) -> BTreeMap<RegionKey, Option<RegionKey>> {
    if !(before.create_regions && after.create_regions)
        || problem(before).is_some()
        || problem(after).is_some()
    {
        return BTreeMap::new();
    }
    let (old, new) = (signatures(before), signatures(after));
    if old == new {
        return BTreeMap::new();
    }
    let mut to = matching(&old, &new);
    if to.is_empty() && old.len() == new.len() {
        // Every shape changed (another font): letter by letter.
        to.extend((0..old.len()).map(|i| (i, i)));
    }
    let key = |i: usize| RegionKey {
        bounds: vec![id.get()],
        index: u32::try_from(i).unwrap_or(u32::MAX),
    };
    (0..old.len())
        .map(|i| (key(i), to.get(&i).map(|j| key(*j))))
        .filter(|(a, b)| Some(a) != b.as_ref())
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::command::Command;
    use crate::region_fill::RegionFill;
    use crate::solve::Sketcher;
    use crate::testutil::{line, pt};
    use locus_text::{Align, BundledFont, BundledProvider, FontRef};

    fn data(content: &str, font: BundledFont) -> TextData {
        let mut t = TextData::new(
            content,
            FontRef::bundled(font),
            20.0,
            Align::Left,
            1.0,
            &BundledProvider,
        )
        .unwrap();
        t.create_regions = true;
        t
    }

    /// A document with `content` placed at (0, 0).
    fn placed(content: &str) -> (Sketcher, EntityId) {
        let mut d = Document::new();
        let (anchor, dir) = (pt(&mut d, 0.0, 0.0), pt(&mut d, 10.0, 0.0));
        let id = crate::testutil::add(
            &mut d,
            Geom::Text {
                anchor,
                dir,
                text: Box::new(data(content, BundledFont::Figtree)),
            },
        );
        (Sketcher::new(d), id)
    }

    fn edit(sk: &mut Sketcher, id: EntityId, with: impl FnOnce(&mut TextData)) {
        let (t, anchor, dir) = sk.document().text(id).unwrap();
        let text = Box::new(t.edited(&BundledProvider, with).unwrap());
        sk.apply(&Command::ModifyEntity {
            id,
            geom: Geom::Text { anchor, dir, text },
        })
        .unwrap();
    }

    fn fill(sk: &mut Sketcher, i: usize, c: [u8; 3]) {
        let key = sk.regions()[i].key.clone();
        sk.apply(&Command::SetRegionFill {
            regions: vec![key],
            fill: Some(RegionFill::colour(c)),
        })
        .unwrap();
    }

    fn painted(sk: &Sketcher) -> Vec<Option<[u8; 3]>> {
        sk.region_fills()
            .iter()
            .map(|f| f.as_ref().and_then(RegionFill::painted))
            .collect()
    }

    /// Letters in text order with their counters as holes; an "i" is two.
    #[test]
    fn letters_are_regions_with_their_counters_as_holes() {
        let (sk, id) = placed("oBi");
        let holes: Vec<usize> = sk.regions().iter().map(|r| r.holes.len()).collect();
        assert_eq!(holes, [1, 2, 0, 0]);
        for (i, r) in sk.regions().iter().enumerate() {
            assert_eq!(r.key.bounds, [id.get()]);
            assert_eq!(r.key.index as usize, i);
            assert!(r.area() > 0.0 && r.outer.area() > 0.0);
            assert!(r.holes.iter().all(|h| h.area() < 0.0));
            assert!(is_text(sk.document(), r));
        }
        let o = &sk.regions()[0];
        let b = o.outer.bbox().unwrap();
        assert!(!o.contains(b.min.lerp(b.max, 0.5)), "the counter is open");
        // Off by default, and off for construction and hidden text.
        let (mut sk, id) = placed("o");
        edit(&mut sk, id, |t| t.create_regions = false);
        assert!(sk.regions().is_empty());
        sk.undo().unwrap();
        assert_eq!(sk.regions().len(), 1);
        sk.apply(&Command::ToggleConstruction { id }).unwrap();
        assert!(sk.regions().is_empty());
    }

    /// The regions and their fills follow a move, a turn and a new size.
    #[test]
    fn regions_follow_the_text() {
        let (mut sk, id) = placed("oo");
        fill(&mut sk, 1, [9, 0, 0]);
        let was = sk.regions()[1].outer.bbox().unwrap();
        let t = crate::transform::Transform::Move(Vec2::new(5.0, 7.0));
        let plan = crate::transform::transform(sk.document(), &[id], t, false).unwrap();
        sk.apply(&plan.command).unwrap();
        let now = sk.regions()[1].outer.bbox().unwrap();
        assert!((now.min - was.min).distance(Vec2::new(5.0, 7.0)) < 1e-6);
        edit(&mut sk, id, |t| t.size = 40.0);
        let big = sk.regions()[1].outer.bbox().unwrap();
        assert!(((big.max.x - big.min.x) / (now.max.x - now.min.x) - 2.0).abs() < 0.01);
        assert_eq!(painted(&sk), [None, Some([9, 0, 0])]);
    }

    /// Fills stay with their letters when the words change, and go with
    /// letters that go; undo puts them back.
    #[test]
    fn fills_stay_with_their_letters() {
        let (mut sk, id) = placed("CAT");
        for (i, c) in [[1, 0, 0], [2, 0, 0], [3, 0, 0]].into_iter().enumerate() {
            fill(&mut sk, i, c);
        }
        edit(&mut sk, id, |t| "SCATS".clone_into(&mut t.content));
        let (a, b, c) = (Some([1, 0, 0]), Some([2, 0, 0]), Some([3, 0, 0]));
        assert_eq!(painted(&sk), [None, a, b, c, None]);
        edit(&mut sk, id, |t| "CT".clone_into(&mut t.content));
        assert_eq!(painted(&sk), [a, c]);
        sk.undo().unwrap();
        assert_eq!(painted(&sk), [None, a, b, c, None], "one undo step");
        // Another font: letter by letter.
        edit(&mut sk, id, |t| "CAT".clone_into(&mut t.content));
        let other = BundledFont::ALL
            .into_iter()
            .find(|f| !f.is_single_line() && *f != BundledFont::Figtree);
        if let Some(f) = other {
            edit(&mut sk, id, |t| t.font = FontRef::bundled(f));
            if sk.regions().len() == 3 {
                assert_eq!(painted(&sk), [a, b, c]);
            }
        }
    }

    /// On a path the letters are bent along it; one with no room makes no
    /// region, and keeps its number (so the rest keep their fills).
    #[test]
    fn regions_follow_text_on_a_path() {
        let (mut sk, id) = placed("ooo");
        fill(&mut sk, 0, [1, 0, 0]);
        let mut d = sk.document().clone();
        let (a, b) = (pt(&mut d, 0.0, 100.0), pt(&mut d, 0.0, 200.0));
        let l = line(&mut d, a, b);
        let mut sk = Sketcher::new(d);
        let bind = |t: &mut TextData| {
            t.path = Some(Box::new(crate::path_text::TextPath::new(vec![l])));
        };
        edit(&mut sk, id, bind);
        assert_eq!(sk.regions().len(), 3);
        assert!(
            sk.regions()
                .iter()
                .all(|r| r.outer.bbox().unwrap().max.x < 1.0),
            "left of a line going up"
        );
        assert_eq!(painted(&sk)[0], Some([1, 0, 0]));
        sk.apply(&Command::ModifyEntity {
            id: b,
            geom: Geom::Point {
                pos: Vec2::new(0.0, 112.0),
            },
        })
        .unwrap();
        assert!(sk.regions().len() < 3);
        assert_eq!(painted(&sk)[0], Some([1, 0, 0]));
    }

    /// Letters don't split or fill with the shapes around them.
    #[test]
    fn letters_stand_apart_from_other_shapes() {
        let (sk, _) = placed("o");
        let mut d = sk.document().clone();
        let p = [
            pt(&mut d, -50.0, -50.0),
            pt(&mut d, 50.0, -50.0),
            pt(&mut d, 50.0, 50.0),
            pt(&mut d, -50.0, 50.0),
        ];
        for i in 0..4 {
            line(&mut d, p[i], p[(i + 1) % 4]);
        }
        let rs = crate::regions::regions(&d);
        assert_eq!(rs.len(), 2);
        let rect = rs.iter().find(|r| !is_text(&d, r)).unwrap();
        assert!((rect.area() - 10_000.0).abs() < 1e-6);
    }

    /// A letter's region takes part in booleans.
    #[test]
    fn letters_work_in_booleans() {
        let (sk, _) = placed("oo");
        let key = |i: usize| sk.regions()[i].key.clone();
        let b = crate::boolean::Boolean {
            op: locus_region::BoolOp::Union,
            targets: vec![key(0)],
            tools: vec![key(1)],
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        };
        let mut sk2 = Sketcher::new(sk.document().clone());
        assert!(sk2.apply(&Command::AddBoolean { boolean: b }).is_ok());
    }

    /// A filled 100 × 100 square behind the text, whose letters are filled
    /// too.
    fn on_a_square(content: &str, at: (f64, f64)) -> (Sketcher, EntityId) {
        let (sk, id) = placed(content);
        let mut d = sk.document().clone();
        let (x, y) = at;
        let p = [
            pt(&mut d, x, y),
            pt(&mut d, x + 100.0, y),
            pt(&mut d, x + 100.0, y + 100.0),
            pt(&mut d, x, y + 100.0),
        ];
        for i in 0..4 {
            line(&mut d, p[i], p[(i + 1) % 4]);
        }
        let mut sk = Sketcher::new(d);
        for i in 0..sk.regions().len() {
            fill(&mut sk, i, [i as u8 + 1, 0, 0]);
        }
        (sk, id)
    }

    fn square_area(sk: &Sketcher) -> f64 {
        let d = sk.document();
        let i = sk.regions().iter().position(|r| !is_text(d, r)).unwrap();
        match &sk.knocked_out()[i] {
            Some(a) => a.loops.iter().map(Loop::area).sum(),
            None => sk.regions()[i].area(),
        }
    }

    fn letters_area(sk: &Sketcher) -> f64 {
        let d = sk.document();
        let of_text = sk.regions().iter().filter(|r| is_text(d, r));
        of_text.map(Region::area).sum()
    }

    /// #564: Cut out takes exactly the letters out of the square (counters
    /// stay), inside it and across its edge; fills survive switching,
    /// editing and moving; one undo step each.
    #[test]
    fn letters_are_cut_out_of_the_shapes_behind() {
        for at in [(-20.0, -20.0), (5.0, -20.0)] {
            let (mut sk, id) = on_a_square("oBx", at);
            let fills = painted(&sk);
            assert!((square_area(&sk) - 10_000.0).abs() < 1e-6, "Separate");
            edit(&mut sk, id, |t| t.cut_out = true);
            let cut = 10_000.0 - square_area(&sk);
            let all = letters_area(&sk);
            if at.0 < 0.0 {
                assert!((cut - all).abs() < 1e-6, "{cut} {all}");
            } else {
                assert!(cut > 0.2 * all && cut < all - 1.0, "only what is over it");
            }
            assert_eq!(painted(&sk), fills);
            assert_eq!(sk.regions().len(), 4, "still one square");
            edit(&mut sk, id, |t| "oxBo".clone_into(&mut t.content));
            assert!((square_area(&sk) - 10_000.0).abs() > 1.0);
            sk.undo().unwrap();
            edit(&mut sk, id, |t| t.cut_out = false);
            assert!((square_area(&sk) - 10_000.0).abs() < 1e-6);
            assert_eq!(painted(&sk), fills, "and back");
            sk.undo().unwrap();
            assert!((10_000.0 - square_area(&sk) - cut).abs() < 1e-6, "one step");
        }
    }

    /// A counter is still the square's; the letter isn't.
    #[test]
    fn counters_stay_the_shapes() {
        let (mut sk, id) = on_a_square("o", (-20.0, -20.0));
        edit(&mut sk, id, |t| t.cut_out = true);
        let d = sk.document();
        let i = sk.regions().iter().position(|r| !is_text(d, r)).unwrap();
        let area = sk.knocked_out()[i].clone().unwrap();
        let o = sk.regions().iter().find(|r| is_text(d, r)).unwrap();
        let b = o.outer.bbox().unwrap();
        let inside = |q: Vec2| area.loops.iter().filter(|l| l.winding(q) != 0).count() % 2 == 1;
        assert!(inside(b.min.lerp(b.max, 0.5)), "the counter");
        let stroke = Vec2::new(b.min.x + 0.6, (b.min.y + b.max.y) / 2.0);
        assert!(o.contains(stroke) && !inside(stroke), "the letter");
        assert!(inside(b.min - Vec2::new(1.0, 1.0)), "around it");
    }

    /// Overlapping letters (on a tight path) are cut once, and booleans use
    /// the cut area.
    #[test]
    fn overlapping_letters_and_booleans() {
        let (mut sk, id) = on_a_square("ooo", (-20.0, -20.0));
        edit(&mut sk, id, |t| {
            t.cut_out = true;
            t.tracking = -6.0;
        });
        let cut = 10_000.0 - square_area(&sk);
        assert!(cut > 10.0 && cut < letters_area(&sk) + 1e-6);
        let d = sk.document();
        let key = |text: bool| {
            let mut rs = sk.regions().iter();
            rs.find(|r| is_text(d, r) == text).unwrap().key.clone()
        };
        let boolean = crate::boolean::Boolean {
            op: locus_region::BoolOp::Union,
            targets: vec![key(false)],
            tools: Vec::new(),
            result: None,
            follow: None,
            picked: None,
            old_search: false,
        };
        let mut sk = Sketcher::new(d.clone());
        sk.apply(&Command::AddBoolean { boolean }).unwrap();
        let (_, area) = sk.boolean_results().iter().next().unwrap();
        let got: f64 = area.as_ref().unwrap().loops.iter().map(Loop::area).sum();
        assert!(
            (got - square_area(&sk)).abs() < 1.0,
            "{got} {}",
            square_area(&sk)
        );
    }

    /// Other layers' shapes aren't cut, and neither is anything while the
    /// text makes no regions.
    #[test]
    fn only_its_own_layer_is_cut() {
        let (mut sk, id) = on_a_square("o", (-20.0, -20.0));
        edit(&mut sk, id, |t| {
            t.cut_out = true;
            t.create_regions = false;
        });
        assert!(sk.knocked_out().iter().all(Option::is_none));
        edit(&mut sk, id, |t| t.create_regions = true);
        assert!(sk.knocked_out().iter().any(Option::is_some));
        let l2 = sk
            .apply(&Command::AddLayer {
                name: "Two".to_owned(),
                colour: [0, 0, 0],
                operation: crate::operation::Operation::Draw,
            })
            .unwrap()
            .layers[0];
        sk.apply(&Command::MoveToLayer {
            entities: vec![id],
            layer: l2,
        })
        .unwrap();
        assert!((square_area(&sk) - 10_000.0).abs() < 1e-6);
    }

    /// A long text inside a shape takes no boolean: it stays quick (#512).
    #[test]
    fn a_long_text_is_cut_without_booleans() {
        let (sk, id) = placed(&"Letters o ".repeat(12));
        let mut d = sk.document().clone();
        let p = [
            pt(&mut d, -900.0, -900.0),
            pt(&mut d, 9000.0, -900.0),
            pt(&mut d, 9000.0, 900.0),
            pt(&mut d, -900.0, 900.0),
        ];
        for i in 0..4 {
            line(&mut d, p[i], p[(i + 1) % 4]);
        }
        let mut sk = Sketcher::new(d);
        let i = (0..sk.regions().len())
            .find(|i| !is_text(sk.document(), &sk.regions()[*i]))
            .unwrap();
        fill(&mut sk, i, [1, 1, 1]);
        edit(&mut sk, id, |t| t.cut_out = true);
        let whole = 9900.0 * 1800.0;
        assert!((whole - square_area(&sk) - letters_area(&sk)).abs() < 1e-3);
        // Composed, not computed: the letters' own edges.
        let d = sk.document();
        let i = sk.regions().iter().position(|r| !is_text(d, r)).unwrap();
        let loops = sk.knocked_out()[i].as_ref().unwrap().loops.len();
        let letters: usize = sk
            .regions()
            .iter()
            .filter(|r| is_text(d, r))
            .map(|r| 1 + r.holes.len())
            .sum();
        assert_eq!(loops, 1 + letters);
    }

    #[test]
    fn single_line_and_endless_texts_say_why_not() {
        let t = data("abc", BundledFont::HersheySans);
        assert!(problem(&t).unwrap().contains("Single-line"));
        assert!(problem(&data("abc", BundledFont::Figtree)).is_none());
        let long = data(&"i ".repeat(1500), BundledFont::Figtree);
        assert!(problem(&long).unwrap().contains("too long"));
    }

    #[test]
    fn matching_finds_the_same_letters_in_order() {
        let v = |s: &str| -> Vec<Vec<i64>> { s.bytes().map(|b| vec![i64::from(b)]).collect() };
        let m = matching(&v("abcd"), &v("xbcyd"));
        assert_eq!(m, BTreeMap::from([(1, 1), (2, 2), (3, 4)]));
        assert!(matching(&v(""), &v("abc")).is_empty());
        assert_eq!(
            matching(&v("aa"), &v("aaa")),
            BTreeMap::from([(0, 0), (1, 1)])
        );
    }
}
