// SPDX-License-Identifier: AGPL-3.0-or-later

//! The strokes a document's curves make (SPEC §4, #579): which curves run on
//! into each other, by the one rule of [`locus_stroke::walk`].
//!
//! Curves of one layer and one style, the width profile aside, share
//! junctions. Two that meet alone are one stroke when their profiles match
//! too and neither strokes alone (#527, **This curve**). Leaving the profile
//! out of the junction means putting a profile on a branch never changes
//! how its neighbours run.

use crate::document::Document;
use crate::entity::{Entity, Geom};
use crate::ids::{EntityId, LayerId};
use crate::operation::Operation;
use crate::style::Style;
use locus_geom::Vec2;
use locus_stroke::{LineStyle, WidthProfile, walk};
use std::collections::BTreeMap;

/// One stroke: its curves in travel order, each with whether it is
/// travelled backwards.
#[derive(Debug, Clone, PartialEq)]
pub struct DocStroke {
    pub layer: LayerId,
    /// The curves' style as drawn ([`Document::drawn_style`]).
    pub style: Style,
    pub curves: Vec<(EntityId, bool)>,
    pub closed: bool,
}

/// Where a path passes from one see-through stroke to another (#619): the
/// spot that darkens while the document keeps overlaps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrokeJoint {
    pub layer: LayerId,
    pub at: Vec2,
    /// The curves that meet there, one of each stroke.
    pub curves: (EntityId, EntityId),
}

/// The curves of strokes that could merge, and the paths they make.
struct Paths {
    /// Each curve's stroke, as its place in the list given.
    of: Vec<usize>,
    ids: Vec<EntityId>,
    ends: Vec<Option<(Vec2, Vec2)>>,
    walks: Vec<locus_stroke::Walk>,
}

/// A part of a stroke: its curves, each with whether it is travelled
/// backwards, and whether the part is closed.
pub type Run = (Vec<(EntityId, bool)>, bool);

impl DocStroke {
    /// The parts whose curves are all `picked`: all of it, or each run of
    /// them, which is then a path of its own.
    pub fn runs(&self, picked: &dyn Fn(EntityId) -> bool) -> Vec<Run> {
        let mut curves = self.curves.clone();
        let mut closed = self.closed;
        if let Some(gap) = curves.iter().position(|(id, _)| !picked(*id)) {
            // A loop with a gap runs from the gap round.
            if closed {
                curves.rotate_left(gap);
            }
            closed = false;
        }
        let mut out: Vec<Run> = Vec::new();
        let mut open = false;
        for c in curves {
            let on = picked(c.0);
            if on && !open {
                out.push((Vec::new(), closed));
            }
            open = on;
            if let Some((run, _)) = out.last_mut().filter(|_| on) {
                run.push(c);
            }
        }
        out
    }
}

/// `style` without its width profile, and the profile that strokes: what
/// decides whether curves share junctions, and whether two join.
#[must_use]
pub fn split_profile(style: &Style) -> (Style, Option<WidthProfile>) {
    let profile = style.line.varying().cloned();
    let base = Style {
        line: LineStyle {
            profile: None,
            ..style.line.clone()
        },
        ..style.clone()
    };
    (base, profile)
}

/// Do two curves of one base style, meeting alone, make one stroke?
#[must_use]
pub fn profiles_join(a: Option<&WidthProfile>, b: Option<&WidthProfile>) -> bool {
    a == b && !a.is_some_and(|p| p.alone)
}

struct Curve {
    id: EntityId,
    profile: Option<WidthProfile>,
    style: Style,
    ends: Option<(Vec2, Vec2)>,
}

/// A curve's ends in its own direction; the inner `None` is closed on
/// itself. The outer `None` isn't a curve that strokes.
pub(crate) fn ends(doc: &Document, id: EntityId, e: &Entity) -> Option<Option<(Vec2, Vec2)>> {
    if e.construction {
        return None;
    }
    let (a, b) = match e.geom {
        Geom::Point { .. } | Geom::Text { .. } => return None,
        Geom::Circle { .. } => return doc.circle(id).map(|_| None),
        Geom::Line { .. } => doc.line(id).map(|l| (l.a, l.b))?,
        Geom::Arc { start, end, .. } | Geom::Bezier { start, end, .. } => {
            (doc.point_pos(start)?, doc.point_pos(end)?)
        }
    };
    Some((a.distance(b) > locus_region::SNAP).then_some((a, b)))
}

/// Curves sharing junctions, in first-seen order.
fn groups(doc: &Document) -> Vec<(LayerId, Style, Vec<Curve>)> {
    let mut out: Vec<(LayerId, Style, Vec<Curve>)> = Vec::new();
    for (id, e) in doc.entities().iter() {
        let Some(ends) = ends(doc, id, e) else {
            continue;
        };
        let style = doc.drawn_style(e);
        let (base, profile) = split_profile(&style);
        let c = Curve {
            id,
            profile,
            style,
            ends,
        };
        match out.iter_mut().find(|(l, s, _)| *l == e.layer && *s == base) {
            Some((_, _, v)) => v.push(c),
            None => out.push((e.layer, base, vec![c])),
        }
    }
    out
}

impl Document {
    /// Every stroke of the document's curves, text and construction aside.
    #[must_use]
    pub fn strokes(&self) -> Vec<DocStroke> {
        let mut out = Vec::new();
        for (layer, _, curves) in groups(self) {
            let e: Vec<_> = curves.iter().map(|c| c.ends).collect();
            let joins = |i: usize, j: usize| {
                profiles_join(curves[i].profile.as_ref(), curves[j].profile.as_ref())
            };
            for w in walk(&e, joins) {
                let Some(first) = w.items.first().map(|(i, _)| &curves[*i]) else {
                    continue;
                };
                out.push(DocStroke {
                    layer,
                    style: first.style.clone(),
                    curves: w.items.iter().map(|&(i, b)| (curves[i].id, b)).collect(),
                    closed: w.closed,
                });
            }
        }
        out
    }

    /// The stroke `id` is part of; `None` when it doesn't stroke.
    #[must_use]
    pub fn stroke_of(&self, id: EntityId) -> Option<DocStroke> {
        self.strokes()
            .into_iter()
            .find(|s| s.curves.iter().any(|(c, _)| *c == id))
    }

    /// The curves a **Whole chain** profile set on `id` runs along (#527):
    /// its stroke if every curve had that profile. Empty when `id` doesn't
    /// stroke.
    #[must_use]
    pub fn profile_chain(&self, id: EntityId) -> Vec<EntityId> {
        let Some((_, _, curves)) = groups(self)
            .into_iter()
            .find(|(_, _, v)| v.iter().any(|c| c.id == id))
        else {
            return Vec::new();
        };
        let e: Vec<_> = curves.iter().map(|c| c.ends).collect();
        walk(&e, |_, _| true)
            .into_iter()
            .map(|w| w.items.iter().map(|&(i, _)| curves[i].id).collect())
            .find(|v: &Vec<EntityId>| v.contains(&id))
            .unwrap_or_default()
    }

    /// Do strokes of one path keep their overlaps where its style changes
    /// (#619)? Normally they merge.
    #[must_use]
    pub fn keeps_overlaps(&self) -> bool {
        self.keep_overlaps
    }

    /// The see-through strokes painted as one (#619): each curve of such a
    /// group, with the group's lowest id. `strokes` is [`Document::strokes`].
    ///
    /// A path whose cap, join, dashes or profile changes along it is several
    /// strokes, and below 100 % opacity their overlap would be darker than
    /// the rest. The canvas and every writer that has opacity paint a group
    /// opaque, then fade it once. Only Draw layers have opacity, and a
    /// stroke that paints colours of its own is left out: which colour is on
    /// top would change.
    ///
    /// Empty when the document keeps overlaps, and never holds a path of one
    /// style or at 100 %: those are painted as they always were.
    #[must_use]
    pub fn merged_strokes(&self, strokes: &[DocStroke]) -> BTreeMap<EntityId, EntityId> {
        let mut out = BTreeMap::new();
        if !self.keep_overlaps {
            for mine in self.mergeable(strokes) {
                self.group_paths(strokes, &mine, &mut out);
            }
        }
        out
    }

    /// Where the strokes of [`Document::merged_strokes`]'s groups meet along
    /// their paths, whether the document merges or keeps their overlaps: the
    /// points the canvas marks while it keeps them. `strokes` is
    /// [`Document::strokes`].
    #[must_use]
    pub fn stroke_joints(&self, strokes: &[DocStroke]) -> Vec<StrokeJoint> {
        let mut out = Vec::new();
        for mine in self.mergeable(strokes) {
            let p = self.paths(strokes, &mine);
            for w in &p.walks {
                // A loop also meets where it closes.
                let last = w.items.last().filter(|_| w.closed);
                let next = w.items.iter().skip(1).chain(w.items.first());
                let n = w.items.len() - usize::from(last.is_none());
                for (a, b) in w.items.iter().zip(next).take(n) {
                    if p.of[a.0] == p.of[b.0] {
                        continue;
                    }
                    let Some((start, end)) = p.ends[a.0] else {
                        continue;
                    };
                    out.push(StrokeJoint {
                        layer: strokes[mine[p.of[a.0]]].layer,
                        at: if a.1 { start } else { end },
                        curves: (p.ids[a.0], p.ids[b.0]),
                    });
                }
            }
        }
        out
    }

    /// The strokes whose overlaps could merge, as places in `strokes`: lists
    /// of two or more of one layer, colour and opacity.
    fn mergeable(&self, strokes: &[DocStroke]) -> Vec<Vec<usize>> {
        let merges = |s: &DocStroke| {
            s.style.opacity < 1.0
                && !s.style.stroke_off
                && s.style.line.extra.iter().all(|x| x.colour.is_none())
                && !s.style.line.jitters_colour()
                && s.style.line.artwork_colours().iter().all(Option::is_none)
                && self
                    .layer(s.layer)
                    .is_some_and(|l| matches!(l.operation, Operation::Draw))
        };
        let mut left: Vec<usize> = (0..strokes.len())
            .filter(|i| merges(&strokes[*i]))
            .collect();
        let mut out = Vec::new();
        while let Some(&i) = left.first() {
            let s = &strokes[i];
            let same = |j: &usize| {
                let o = &strokes[*j];
                o.layer == s.layer
                    && o.style.stroke == s.style.stroke
                    && o.style.opacity == s.style.opacity
            };
            let (mine, rest): (Vec<usize>, _) = left.iter().partition(|j| same(j));
            left = rest;
            if mine.len() > 1 {
                out.push(mine);
            }
        }
        out
    }

    /// The connected paths `strokes[mine]` run through.
    fn paths(&self, strokes: &[DocStroke], mine: &[usize]) -> Paths {
        let (mut of, mut ids, mut e) = (Vec::new(), Vec::new(), Vec::new());
        for (k, i) in mine.iter().enumerate() {
            for (id, _) in &strokes[*i].curves {
                if let Some(x) = self.entity(*id).and_then(|x| ends(self, *id, x)) {
                    of.push(k);
                    ids.push(*id);
                    e.push(x);
                }
            }
        }
        let walks = walk(&e, |_, _| true);
        Paths {
            of,
            ids,
            ends: e,
            walks,
        }
    }

    /// Adds the groups among `strokes[mine]`, all of one layer, colour and
    /// opacity: the strokes each connected path runs through.
    fn group_paths(
        &self,
        strokes: &[DocStroke],
        mine: &[usize],
        out: &mut BTreeMap<EntityId, EntityId>,
    ) {
        let Paths { of, walks, .. } = self.paths(strokes, mine);
        // A stroke may run on past a junction its path ends at, so one
        // stroke can link two paths.
        let mut group: Vec<usize> = (0..mine.len()).collect();
        for w in walks {
            for pair in w.items.windows(2) {
                let (a, b) = (group[of[pair[0].0]], group[of[pair[1].0]]);
                if a != b {
                    for g in &mut group {
                        if *g == b {
                            *g = a;
                        }
                    }
                }
            }
        }
        let mut sets: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (k, g) in group.iter().enumerate() {
            sets.entry(*g).or_default().push(mine[k]);
        }
        for set in sets.values().filter(|s| s.len() > 1) {
            let ids = || {
                set.iter()
                    .flat_map(|i| strokes[*i].curves.iter().map(|(id, _)| *id))
            };
            if let Some(lead) = ids().min() {
                out.extend(ids().map(|id| (id, lead)));
            }
        }
    }

    /// The connected path `id` looks part of (#619): the curves of its
    /// layer, colour and opacity that run on into it, whatever their cap,
    /// join, alignment, dashes or profile. Empty when `id` doesn't stroke.
    #[must_use]
    pub fn path_of(&self, id: EntityId) -> Vec<EntityId> {
        let Some(own) = self.entity(id).map(|e| (e.layer, self.drawn_style(e))) else {
            return Vec::new();
        };
        let same = |e: &Entity| {
            let s = self.drawn_style(e);
            e.layer == own.0 && s.stroke == own.1.stroke && s.opacity == own.1.opacity
        };
        let mut ids = Vec::new();
        let mut e = Vec::new();
        for (i, ent) in self.entities().iter() {
            if let Some(ends) = ends(self, i, ent).filter(|_| same(ent)) {
                ids.push(i);
                e.push(ends);
            }
        }
        walk(&e, |_, _| true)
            .into_iter()
            .map(|w| w.items.iter().map(|&(i, _)| ids[i]).collect())
            .find(|v: &Vec<EntityId>| v.contains(&id))
            .unwrap_or_default()
    }

    /// Every path of [`Self::path_of`] at once, walking the entities once.
    /// Each curve that strokes is in exactly one (#633): asking `path_of`
    /// for each of a large selection is quadratic.
    #[must_use]
    pub fn all_paths(&self) -> Vec<Vec<EntityId>> {
        // The curves that may run on into each other: layer, colour, opacity.
        type Group = (
            (LayerId, crate::style::Stroke, f64),
            Vec<EntityId>,
            Vec<Option<(Vec2, Vec2)>>,
        );
        let mut groups: Vec<Group> = Vec::new();
        for (i, ent) in self.entities().iter() {
            let Some(ends) = ends(self, i, ent) else {
                continue;
            };
            let s = self.drawn_style(ent);
            let key = (ent.layer, s.stroke, s.opacity);
            let k = groups
                .iter()
                .position(|(q, ..)| *q == key)
                .unwrap_or_else(|| {
                    groups.push((key, Vec::new(), Vec::new()));
                    groups.len() - 1
                });
            groups[k].1.push(i);
            groups[k].2.push(ends);
        }
        groups
            .iter()
            .flat_map(|(_, ids, e)| {
                walk(e, |_, _| true)
                    .into_iter()
                    .map(|w| w.items.iter().map(|&(i, _)| ids[i]).collect())
            })
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::command::{Command, Editor};
    use locus_stroke::ProfilePreset;

    fn tapered(alone: bool) -> Style {
        let mut s = Style::default();
        s.line.profile = Some(WidthProfile {
            alone,
            ..ProfilePreset::TaperEnd.profile(0)
        });
        s
    }

    /// Lines out of the origin, one per style.
    fn star(styles: &[Style]) -> (Editor, Vec<EntityId>) {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom, style: Style| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let o = add(Geom::Point { pos: Vec2::ZERO }, Style::default());
        let mut ids = Vec::new();
        for (i, s) in styles.iter().enumerate() {
            let pos = Vec2::new(10.0 * (i as f64 - 1.0), 10.0);
            let end = add(Geom::Point { pos }, Style::default());
            ids.push(add(Geom::Line { start: o, end }, s.clone()));
        }
        (ed, ids)
    }

    fn sizes(ed: &Editor) -> Vec<usize> {
        ed.document()
            .strokes()
            .iter()
            .map(|s| s.curves.len())
            .collect()
    }

    #[test]
    fn two_curves_join_and_three_end() {
        let p = Style::default();
        let (ed, ids) = star(&[p.clone(), p.clone()]);
        assert_eq!(sizes(&ed), [2]);
        assert_eq!(ed.document().profile_chain(ids[1]).len(), 2);
        let (ed, ids) = star(&[p.clone(), p.clone(), p]);
        assert_eq!(sizes(&ed), [1, 1, 1]);
        assert_eq!(ed.document().profile_chain(ids[1]), [ids[1]]);
    }

    /// A profile on one branch leaves the others as they ran (#579).
    #[test]
    fn a_profile_on_a_branch_keeps_the_junction() {
        let p = Style::default();
        let (ed, _) = star(&[tapered(false), p.clone(), p]);
        assert_eq!(sizes(&ed), [1, 1, 1]);
    }

    /// Another style's curve is no part of the stroke.
    #[test]
    fn another_style_is_no_junction() {
        let p = Style::default();
        let thick = Style {
            width: 3.0,
            ..Style::default()
        };
        let (ed, _) = star(&[p.clone(), thick, p]);
        let mut n = sizes(&ed);
        n.sort_unstable();
        assert_eq!(n, [1, 2]);
    }

    #[test]
    fn alone_curves_stroke_alone() {
        let (ed, ids) = star(&[tapered(true), tapered(true)]);
        assert_eq!(sizes(&ed), [1, 1]);
        // Whole chain would run through both.
        assert_eq!(ed.document().profile_chain(ids[0]).len(), 2);
        let (ed, _) = star(&[tapered(false), tapered(false)]);
        assert_eq!(sizes(&ed), [2]);
    }

    /// #619: two sides of one outline with different caps are two strokes,
    /// but one path.
    #[test]
    fn a_path_runs_across_style_changes_but_not_colours() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Style::default(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let p: Vec<EntityId> = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (20.0, 10.0)]
            .into_iter()
            .map(|(x, y)| {
                add(Geom::Point {
                    pos: Vec2::new(x, y),
                })
            })
            .collect();
        let l: Vec<EntityId> = (0..3)
            .map(|i| {
                add(Geom::Line {
                    start: p[i],
                    end: p[i + 1],
                })
            })
            .collect();
        let set = |ed: &mut Editor, id, patch| {
            ed.apply(&Command::SetStyle {
                entities: vec![id],
                patch,
            })
            .unwrap();
        };
        set(
            &mut ed,
            l[1],
            crate::style::StylePatch {
                cap: Some(locus_stroke::Cap::Butt),
                ..Default::default()
            },
        );
        let doc = ed.document();
        assert_eq!(
            doc.strokes().len(),
            3,
            "the butt side is a stroke of its own"
        );
        let mut path = doc.path_of(l[0]);
        path.sort();
        assert_eq!(path, l, "one path");
        set(
            &mut ed,
            l[2],
            crate::style::StylePatch {
                stroke: Some(crate::style::Stroke::Colour([255, 0, 0])),
                ..Default::default()
            },
        );
        let mut path = ed.document().path_of(l[1]);
        path.sort();
        assert_eq!(path, l[..2], "another colour is another path");
        assert!(ed.document().path_of(p[0]).is_empty(), "a point");
    }

    /// #619: two curves in different caps at 40 % are one group, by their
    /// lowest id; one style, 100 %, or the document's setting leaves none.
    #[test]
    fn see_through_strokes_of_one_path_merge() {
        let style = |cap, opacity| {
            let mut s = Style {
                opacity,
                ..Style::default()
            };
            s.line.cap = cap;
            s
        };
        use locus_stroke::Cap::{Round, Square};
        let groups = |ed: &Editor| {
            let doc = ed.document();
            doc.merged_strokes(&doc.strokes())
        };
        let (mut ed, ids) = star(&[style(Round, 0.4), style(Square, 0.4)]);
        let want: BTreeMap<_, _> = ids.iter().map(|id| (*id, ids[0])).collect();
        assert_eq!(groups(&ed), want);
        ed.apply(&Command::SetKeepOverlaps { on: true }).unwrap();
        assert!(groups(&ed).is_empty());
        assert!(ed.undo().is_ok());
        assert_eq!(groups(&ed), want, "undone");
        // A hidden outline paints nothing.
        ed.apply(&Command::SetStyle {
            entities: vec![ids[0]],
            patch: crate::style::StylePatch {
                stroke_on: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
        assert!(groups(&ed).is_empty());
        for (a, b) in [
            (style(Round, 0.4), style(Round, 0.4)),
            (style(Round, 1.0), style(Square, 1.0)),
            (style(Round, 0.4), style(Square, 0.5)),
        ] {
            assert!(groups(&star(&[a, b]).0).is_empty());
        }
        // Three curves at a point: no path runs through it.
        let (ed, _) = star(&[style(Round, 0.4), style(Square, 0.4), style(Round, 0.4)]);
        assert!(groups(&ed).is_empty());
    }

    /// #619: the joints are where the path's style changes, the closing one
    /// of a loop too, whether overlaps are kept or merged; none at 100 %.
    #[test]
    fn joints_are_where_the_style_changes() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let see_through = Style {
            opacity: 0.4,
            ..Style::default()
        };
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: see_through.clone(),
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let at = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        let at = at.map(|(x, y)| Vec2::new(x, y));
        let p = at.map(|pos| add(Geom::Point { pos }));
        // The second side runs against the others.
        let sides = [(0, 1), (2, 1), (2, 3), (3, 0)].map(|(a, b)| {
            add(Geom::Line {
                start: p[a],
                end: p[b],
            })
        });
        let joints = |ed: &Editor| {
            let doc = ed.document();
            let mut j = doc.stroke_joints(&doc.strokes());
            j.sort_by(|a, b| (a.at.x, a.at.y).partial_cmp(&(b.at.x, b.at.y)).unwrap());
            j.iter().map(|j| j.at).collect::<Vec<_>>()
        };
        assert!(joints(&ed).is_empty(), "one style");
        let set = |ed: &mut Editor, entities, patch| {
            ed.apply(&Command::SetStyle { entities, patch }).unwrap();
        };
        let butt = || crate::style::StylePatch {
            cap: Some(locus_stroke::Cap::Butt),
            ..Default::default()
        };
        for (i, want) in [
            (0, [at[0], at[1]]),
            (1, [at[1], at[2]]),
            (2, [at[3], at[2]]),
            (3, [at[0], at[3]]),
        ] {
            set(&mut ed, vec![sides[i]], butt());
            assert_eq!(joints(&ed), want, "side {i}");
            ed.apply(&Command::SetKeepOverlaps { on: true }).unwrap();
            assert_eq!(joints(&ed), want, "side {i}, kept");
            ed.undo().unwrap();
            ed.undo().unwrap();
        }
        set(&mut ed, vec![sides[1]], butt());
        let opaque = crate::style::StylePatch {
            opacity: Some(1.0),
            ..Default::default()
        };
        set(&mut ed, sides.to_vec(), opaque);
        assert!(joints(&ed).is_empty(), "opaque");
    }
}
