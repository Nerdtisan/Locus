// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Stroke width view with caps and joins (#428, ADR 0019 S3): each
//! object's stroke as triangles from `locus-stroke`, curves joined end to
//! end as export joins them. Built in world millimetres once per scene and
//! kept until the object changes, so panning and zooming only map points.
//! Each object shows in its own colour at its own opacity, every point of it
//! covered once (#600); so do the strokes of one path whose style changes
//! along it, together (#619).

use crate::scene::{Item, Patched, Scene, Shape};
use egui::Color32;
use locus_doc::Stroke as StrokeColour;
use locus_doc::strokes::DocStroke;
use locus_doc::{Document, EntityId, LayerId, LineStyle, Operation, Style};
use locus_geom::{Piece, Vec2};
use locus_region::Seg;
use locus_stroke::{Chain, Limits, chains};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// World tolerance of the canvas mesh, mm: under half a pixel up to
/// 100 px/mm, and cheap (an arc of 50 mm radius is ~220 steps a turn).
const TOL: f64 = 0.005;

/// The tolerance a hairline's centreline is flattened to at `px_per_mm`, mm:
/// under a quarter of a pixel, never finer than [`TOL`]. Thousands of small
/// circles at the mesh's own tolerance made 450,000 points to tessellate
/// every frame (#732). A power of two, so a small zoom keeps the lines made.
fn hair_tol(px_per_mm: f64) -> f64 {
    (0.25 / px_per_mm).log2().floor().exp2().max(TOL)
}

/// Narrower than this many pixels, a plain or dashed stroke shows as a
/// one-pixel line faded by its width (#617): its triangles would fall
/// between the samples and parts of the line would vanish.
const HAIRLINE_PX: f64 = 1.0;

/// Triangles by colour, in paint order; `None` is the stroke's own.
type Tris = Vec<(Option<[u8; 3]>, Vec<[Vec2; 3]>)>;

/// What one object's triangles were made of.
#[derive(Debug, Clone, PartialEq)]
struct Of {
    width: f64,
    line: LineStyle,
    /// The brush's definition: `LineStyle`'s `==` compares only the use, so
    /// without it an edited brush kept its old triangles (#615).
    brush: Option<std::sync::Arc<locus_stroke::Brush>>,
    /// One path, or a text's outlines.
    chains: Vec<Chain>,
}

impl Of {
    fn new(width: f64, line: LineStyle, chains: Vec<Chain>) -> Self {
        let brush = line.brush.as_ref().and_then(|u| u.resolved.clone());
        Self {
            width,
            line,
            brush,
            chains,
        }
    }
}

impl Of {
    /// Shown as a hairline at `px_per_mm` physical pixels a millimetre?
    /// Only strokes whose look is their centreline: no brush, extra
    /// strokes or width profile.
    fn hairline(&self, px_per_mm: f64) -> bool {
        let l = &self.line;
        self.width * px_per_mm < HAIRLINE_PX
            && l.brush.is_none()
            && l.extra.is_empty()
            && l.varying().is_none()
    }
}

/// One object's stroke, or the strokes of one path painted as one (#619).
#[derive(Debug, Clone)]
struct Drawn {
    of: Vec<Of>,
    /// For each of `of`: the scene items its one chain runs along, each
    /// backwards or not. Empty for text, cut curves and joined shapes,
    /// which only a refresh can make.
    from: Vec<Vec<(usize, bool)>>,
    /// The triangles of those `meshed`, every point covered once.
    tris: Tris,
    /// Which of `of` the triangles are of: hairlines are drawn as lines.
    meshed: Vec<bool>,
    colour: [u8; 3],
    opacity: f64,
    /// On a Draw layer: not a kerf.
    ink: bool,
    layer: LayerId,
    /// Each one's centrelines (dashes apart) in world mm, made the first
    /// time it shows as a hairline, to `centre_tol`.
    centre: Vec<Option<Vec<Vec<Vec2>>>>,
    centre_tol: f64,
}

impl Drawn {
    fn alpha(&self) -> f64 {
        self.opacity.clamp(0.0, 1.0)
    }

    /// Brings the triangles up to date with what shows as a hairline at
    /// `px_per_mm`. A lone object's are made whole and kept through every
    /// zoom, as none of them show while it is a hairline.
    fn mesh(&mut self, px_per_mm: f64) {
        let thick: Vec<bool> = self.of.iter().map(|o| !o.hairline(px_per_mm)).collect();
        if !thick.contains(&true) || thick == self.meshed {
            return;
        }
        self.tris = match self.of.as_slice() {
            [one] => triangles(one),
            many => {
                let mut tris = Vec::new();
                let shown = many.iter().zip(&thick).filter(|(_, t)| **t);
                locus_stroke::mesh_group(
                    shown.map(|(o, _)| (o.chains.as_slice(), o.width, &o.line)),
                    TOL,
                    &Limits::default(),
                    &mut tris,
                );
                vec![(None, tris)]
            }
        };
        self.meshed = thick;
    }
}

/// A Bézier's control points, to the bit.
type Curve = [u64; 8];

/// Each Bézier's pieces as [`segs`] fits them, kept while the curve is drawn:
/// fitting a large trace again took over a second after every edit (#732).
/// Keyed by the curve's own points, so no other curve can be given them.
#[derive(Debug, Default)]
struct Fits {
    /// Those the last refresh used.
    now: HashMap<Curve, Box<[Seg]>>,
    /// Those the refresh before used and the last one did not, so that an
    /// Undo straight after a change finds them.
    before: HashMap<Curve, Box<[Seg]>>,
    /// `before` as it was, while a refresh runs: that Undo's own refresh
    /// looks here.
    older: HashMap<Curve, Box<[Seg]>>,
    /// Curves fitted by the last refresh.
    #[cfg(test)]
    made: usize,
}

impl Fits {
    fn begin(&mut self) {
        self.older = std::mem::take(&mut self.before);
        self.before = std::mem::take(&mut self.now);
        #[cfg(test)]
        {
            self.made = 0;
        }
    }

    /// Drops what neither this refresh nor the one before used.
    fn end(&mut self) {
        self.older = HashMap::new();
    }

    /// [`segs`] of `shape`.
    fn segs(&mut self, shape: &Shape) -> Vec<Seg> {
        let Shape::Cubic(c) = shape else {
            return segs(shape);
        };
        let [a, b, c, d] = [c.p0, c.c0, c.c1, c.p1].map(|p| [p.x.to_bits(), p.y.to_bits()]);
        let key = [a[0], a[1], b[0], b[1], c[0], c[1], d[0], d[1]];
        self.now
            .entry(key)
            .or_insert_with(|| {
                let kept = self.before.remove(&key);
                kept.or_else(|| self.older.remove(&key)).unwrap_or_else(|| {
                    #[cfg(test)]
                    {
                        self.made += 1;
                    }
                    segs(shape).into_boxed_slice()
                })
            })
            .to_vec()
    }
}

/// One stroke to draw: its first curve, layer, style, what its triangles are
/// made of, and the scene items its chain runs along.
type Stroked = (EntityId, LayerId, Style, Of, Vec<(usize, bool)>);

/// Does the preview stroke `item`'s curve? A boolean's replaced sources
/// (#602) aren't stroked, nor is an outline the user hid (#698).
fn stroked(doc: &Document, scene: &Scene, item: &Item) -> bool {
    !(item.construction
        || scene.replaced.curves.contains(&item.id)
        || scene.unstroked.contains(&item.id)
        || doc.stroke_width(item.id) <= 0.0)
}

/// Triangles of the stroke preview, cached per scene and per object.
#[derive(Debug, Default)]
pub(crate) struct StrokeMesh {
    /// The scene stamp the triangles were built for.
    stamp: Option<u64>,
    /// With each object's first curve, bottom layer first, as fills paint.
    drawn: Vec<(EntityId, Drawn)>,
    /// Objects, by their first curve, not to draw this time (#755).
    pub(crate) skip: std::collections::BTreeSet<EntityId>,
    /// Where see-through strokes of one path overlap, on layers shown, while
    /// the document keeps overlaps (#619).
    joints: Vec<Vec2>,
    /// Where each scene item's chain is, in `drawn` and in its `of`.
    at: HashMap<usize, (usize, usize)>,
    /// The Béziers' arcs, so that only a changed curve is fitted again.
    fits: Fits,
}

pub(crate) fn segs(shape: &Shape) -> Vec<Seg> {
    let arc = |a: &locus_geom::Arc| Seg::Arc {
        center: a.center,
        radius: a.radius(),
        start: a.start_angle(),
        sweep: a.sweep(),
    };
    match shape {
        Shape::Point(_) => Vec::new(),
        Shape::Line(l) => vec![Seg::Line { a: l.a, b: l.b }],
        Shape::Arc(a) => vec![arc(a)],
        Shape::Circle(c) => vec![Seg::Arc {
            center: c.center,
            radius: c.radius,
            start: 0.0,
            sweep: core::f64::consts::TAU,
        }],
        Shape::Cubic(c) => c
            .to_pieces_oriented(TOL)
            .into_iter()
            .map(|(p, back)| match p {
                Piece::Line(l) => Seg::Line { a: l.a, b: l.b },
                Piece::Arc(a) => {
                    if back {
                        arc(&a).reversed()
                    } else {
                        arc(&a)
                    }
                }
            })
            .collect(),
    }
}

impl StrokeMesh {
    /// Lets go of the arcs: the next drawing's curves are its own.
    pub(crate) fn forget_fits(&mut self) {
        self.fits = Fits::default();
    }

    /// Brings the triangles up to date: Draw layers with each object's width
    /// and line style; Cut layers with their kerf as a round beam (as before
    /// M6). Objects that didn't change keep theirs.
    pub(crate) fn refresh(&mut self, stamp: u64, doc: &Document, scene: &Scene) {
        if self.stamp == Some(stamp) {
            return;
        }
        self.stamp = Some(stamp);
        let mut was: HashMap<EntityId, Drawn> = self.drawn.drain(..).collect();
        let rank: HashMap<LayerId, usize> = doc
            .layer_order()
            .into_iter()
            .enumerate()
            .map(|(i, l)| (l, i))
            .collect();
        let strokes = doc.strokes();
        // Strokes of one path that merge (#619) are drawn where the first
        // of them is, as export paints them.
        let merged = doc.merged_strokes(&strokes);
        self.joints.clear();
        if doc.keeps_overlaps() {
            self.joints.extend(
                doc.stroke_joints(&strokes)
                    .into_iter()
                    .filter(|j| doc.layer(j.layer).is_some_and(|l| l.visible))
                    .map(|j| j.at),
            );
        }
        let mut groups: HashMap<EntityId, usize> = HashMap::new();
        self.fits.begin();
        let mut objects = objects(doc, scene, strokes, &mut self.fits);
        self.fits.end();
        objects.sort_by_key(|(_, layer, ..)| rank.get(layer).copied());
        for (id, layer, style, mut of, from) in objects {
            let Some(l) = doc.layer(layer) else { continue };
            let colour = match style.stroke {
                StrokeColour::ByLayer => l.colour,
                StrokeColour::Colour(c) => c,
            };
            // Jittered copies start from the stroke colour (#622), so a new
            // colour draws them anew.
            if of.line.jitters_colour() {
                of.line = of.line.with_stroke_colour(colour);
            }
            if let Some(g) = merged.get(&id) {
                if let Some((_, d)) = groups.get(g).and_then(|i| self.drawn.get_mut(*i)) {
                    d.of.push(of);
                    d.from.push(from);
                    continue;
                }
                groups.insert(*g, self.drawn.len());
            }
            let drawn = Drawn {
                of: vec![of],
                from: vec![from],
                tris: Vec::new(),
                meshed: Vec::new(),
                colour,
                opacity: style.opacity,
                ink: matches!(l.operation, Operation::Draw),
                layer,
                centre: Vec::new(),
                centre_tol: 0.0,
            };
            self.drawn.push((id, drawn));
        }
        for (id, d) in &mut self.drawn {
            match was.remove(id) {
                Some(old) if old.of == d.of => {
                    (d.tris, d.meshed, d.centre) = (old.tris, old.meshed, old.centre);
                    d.centre_tol = old.centre_tol;
                }
                _ => d.centre.resize(d.of.len(), None),
            }
        }
        self.at.clear();
        for (i, (_, d)) in self.drawn.iter().enumerate() {
            for (o, from) in d.from.iter().enumerate() {
                self.at.extend(from.iter().map(|&(item, _)| (item, (i, o))));
            }
        }
    }

    /// The scene's items have new places (#1041), each from `went` by its
    /// old one. None of the items a stroke runs along is ever taken away.
    pub(crate) fn moved_items(&mut self, went: &[Option<usize>]) {
        let new = |old: usize| went.get(old).copied().flatten();
        self.at = std::mem::take(&mut self.at)
            .into_iter()
            .filter_map(|(item, at)| Some((new(item)?, at)))
            .collect();
        for (_, drawn) in &mut self.drawn {
            for (item, _) in drawn.from.iter_mut().flatten() {
                if let Some(n) = new(*item) {
                    *item = n;
                }
            }
        }
    }

    /// Which scene items the chains run along, to compare.
    #[cfg(test)]
    pub(crate) fn places(&self) -> String {
        let at: std::collections::BTreeMap<_, _> = self.at.iter().collect();
        let from: Vec<_> = self.drawn.iter().map(|(id, d)| (id, &d.from)).collect();
        format!("{at:?}{from:?}")
    }

    /// [`refresh`](Self::refresh) after a drag frame that only reshaped the
    /// scene's `patched` items (#732): the strokes running along them are
    /// made again, and no others are looked at.
    ///
    /// False when it can't tell, leaving the bands as they were, for the
    /// next refresh to make them all.
    pub(crate) fn patch(
        &mut self,
        was: u64,
        stamp: u64,
        doc: &Document,
        scene: &Scene,
        patched: &Patched,
    ) -> bool {
        // Joints are marked where the strokes are, so they move too.
        if self.stamp != Some(was) || patched.joined || !self.joints.is_empty() {
            return false;
        }
        let mut moved = BTreeSet::new();
        for &i in &patched.items {
            let item = &scene.items[i];
            if matches!(item.shape, Shape::Point(_)) {
                continue;
            }
            match self.at.get(&i) {
                Some(&at) => {
                    moved.insert(at);
                }
                // Stroked, but not by a chain made of items.
                None if stroked(doc, scene, item) => return false,
                None => {}
            }
        }
        let mut chains = Vec::with_capacity(moved.len());
        for (i, o) in moved {
            let mut segs = Vec::new();
            for &(item, back) in &self.drawn[i].1.from[o] {
                let piece = self.fits.segs(&scene.items[item].shape);
                // A curve dragged to nothing drops out of its stroke.
                if piece.is_empty() {
                    return false;
                }
                if back {
                    segs.extend(piece.iter().rev().map(Seg::reversed));
                } else {
                    segs.extend(piece);
                }
            }
            chains.push((i, o, segs));
        }
        for (i, o, segs) in chains {
            let d = &mut self.drawn[i].1;
            if let Some(chain) = d.of[o].chains.first_mut() {
                chain.segs = segs;
            }
            d.meshed.clear();
            d.tris.clear();
            d.centre[o] = None;
        }
        self.stamp = Some(stamp);
        true
    }

    /// Are the bands those of the scene with this stamp?
    #[cfg(test)]
    pub(crate) fn is_of(&self, stamp: u64) -> bool {
        self.stamp == Some(stamp)
    }

    /// Everything drawn at `px_per_mm`, to compare.
    #[cfg(test)]
    pub(crate) fn drawn_at(&mut self, px_per_mm: f64) -> String {
        let tris: Vec<_> = self
            .parts(false, px_per_mm)
            .map(|(t, c)| (t.to_vec(), c))
            .collect();
        let hair: Vec<_> = self
            .hairlines(false, px_per_mm, |_| true)
            .into_iter()
            .map(|(l, c)| (l.to_vec(), c))
            .collect();
        format!("{tris:?}{hair:?}")
    }

    /// The triangles by colour, in paint order; only kerfs when `kerfs`.
    /// Strokes thinner than a pixel at `px_per_mm` are left to
    /// [`StrokeMesh::hairlines`].
    #[cfg(test)]
    pub(crate) fn parts(
        &mut self,
        kerfs: bool,
        px_per_mm: f64,
    ) -> impl Iterator<Item = (&[[Vec2; 3]], Color32)> {
        self.parts_where(kerfs, px_per_mm, |_| true)
    }

    /// [`parts`](Self::parts) of the layers `keep` picks.
    pub(crate) fn parts_where(
        &mut self,
        kerfs: bool,
        px_per_mm: f64,
        keep: impl Fn(LayerId) -> bool,
    ) -> impl Iterator<Item = (&[[Vec2; 3]], Color32)> {
        for (_, d) in &mut self.drawn {
            if !(kerfs && d.ink) {
                d.mesh(px_per_mm);
            }
        }
        let skip = &self.skip;
        self.drawn
            .iter()
            .filter(move |(id, _)| !skip.contains(id))
            .map(|(_, d)| d)
            .filter(move |d| keep(d.layer))
            .filter(move |d| !(kerfs && d.ink) && !d.of.iter().all(|o| o.hairline(px_per_mm)))
            .flat_map(|d| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let a = (d.alpha() * 255.0).round() as u8;
                d.tris.iter().map(move |(c, t)| {
                    let [r, g, b] = c.unwrap_or(d.colour);
                    (t.as_slice(), Color32::from_rgba_unmultiplied(r, g, b, a))
                })
            })
    }
}

impl StrokeMesh {
    /// The strokes thinner than a pixel at `px_per_mm` (#617): centrelines
    /// in world mm, each with its colour faded by how much of a pixel the
    /// stroke covers, so a thin line fades instead of breaking up.
    pub(crate) fn hairlines(
        &mut self,
        kerfs: bool,
        px_per_mm: f64,
        keep: impl Fn(LayerId) -> bool,
    ) -> Vec<(&[Vec<Vec2>], Color32)> {
        let mut out = Vec::new();
        let tol = hair_tol(px_per_mm);
        for (id, d) in &mut self.drawn {
            if (kerfs && d.ink) || !keep(d.layer) || self.skip.contains(id) {
                continue;
            }
            let ([r, g, b], opacity) = (d.colour, d.alpha());
            if d.centre_tol != tol {
                d.centre.iter_mut().for_each(|c| *c = None);
                d.centre_tol = tol;
            }
            for (of, centre) in d.of.iter().zip(&mut d.centre) {
                if !of.hairline(px_per_mm) {
                    continue;
                }
                let centre = centre.get_or_insert_with(|| centrelines(of, tol));
                let a = (of.width * px_per_mm / HAIRLINE_PX).clamp(0.0, 1.0);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let a = (a * opacity * 255.0).round() as u8;
                out.push((
                    centre.as_slice(),
                    Color32::from_rgba_unmultiplied(r, g, b, a),
                ));
            }
        }
        out
    }
}

/// An object's centrelines in world mm, to `tol`: its dashes, or its whole
/// paths.
fn centrelines(of: &Of, tol: f64) -> Vec<Vec<Vec2>> {
    let limits = Limits::default();
    let mut out = Vec::new();
    for c in &of.chains {
        let runs = match &of.line.dash {
            Some(d) => locus_stroke::dashes(c, d, &limits).unwrap_or_default(),
            None => vec![c.clone()],
        };
        for r in runs {
            let mut pts: Vec<Vec2> = Vec::new();
            for seg in &r.segs {
                seg.flatten_into(tol, &mut pts);
            }
            // `flatten_into` leaves each piece's end to the next one.
            if let Some(last) = r.segs.last() {
                pts.push(last.end());
            }
            pts.dedup();
            if pts.len() > 1 {
                out.push(pts);
            }
        }
    }
    out
}

/// Every object with a stroke to show: its first curve, layer, style and
/// what its triangles are made of.
fn objects(
    doc: &Document,
    scene: &Scene,
    strokes: Vec<DocStroke>,
    fits: &mut Fits,
) -> Vec<Stroked> {
    // Each curve's pieces, as the scene shows it; text apart, whose contours
    // are strokes of their own.
    let mut shown: HashMap<EntityId, (usize, Vec<Seg>)> = HashMap::new();
    let mut text: BTreeMap<EntityId, Vec<Vec<Seg>>> = BTreeMap::new();
    // Curves a boolean replaces in part (#866): each stretch left is a
    // stroke's chain of its own, so dashes start again at the cut.
    let mut cut: BTreeMap<EntityId, Vec<Vec<Seg>>> = BTreeMap::new();
    for (i, item) in scene.items.iter().enumerate() {
        if !stroked(doc, scene, item) {
            continue;
        }
        if let Some(left) = scene.replaced.kept.get(&item.id) {
            let left = left.iter().map(|s| fits.segs(&Shape::from(*s))).collect();
            cut.insert(item.id, left);
            continue;
        }
        let s = fits.segs(&item.shape);
        if s.is_empty() {
            continue;
        }
        if item.text {
            text.entry(item.id).or_default().push(s);
        } else {
            shown.insert(item.id, (i, s));
        }
    }
    let line_of = |layer: LayerId, style: &Style| match doc.layer(layer).map(|l| &l.operation) {
        Some(Operation::Draw) => style.line.clone(),
        _ => LineStyle::default(),
    };
    let mut out = Vec::new();
    for s in strokes {
        let mut chain = Chain {
            segs: Vec::new(),
            closed: s.closed,
        };
        let (mut width, mut first) = (0.0, None);
        let mut from = Vec::new();
        for (id, back) in &s.curves {
            let Some((item, segs)) = shown.get(id) else {
                continue;
            };
            from.push((*item, *back));
            first.get_or_insert(*id);
            width = doc.stroke_width(*id);
            if *back {
                chain.segs.extend(segs.iter().rev().map(Seg::reversed));
            } else {
                chain.segs.extend_from_slice(segs);
            }
        }
        // A layer is shown or hidden whole, and so is a stroke.
        if let Some(id) = first {
            let of = Of::new(width, line_of(s.layer, &s.style), vec![chain]);
            out.push((id, s.layer, s.style, of, from));
        }
    }
    for (id, items) in text {
        let Some(e) = doc.entity(id) else { continue };
        let style = doc.drawn_style(e);
        let of = Of::new(
            doc.stroke_width(id),
            line_of(e.layer, &style),
            chains(items),
        );
        out.push((id, e.layer, style, of, Vec::new()));
    }
    for (id, stretches) in cut {
        let Some(e) = doc.entity(id) else { continue };
        let style = doc.drawn_style(e);
        let chains = stretches
            .into_iter()
            .map(|segs| Chain {
                segs,
                closed: false,
            })
            .collect();
        let of = Of::new(doc.stroke_width(id), line_of(e.layer, &style), chains);
        out.push((id, e.layer, style, of, Vec::new()));
    }
    // Booleans' results (#602), each one object in its own style.
    for r in scene.results.iter().filter(|r| !r.style.stroke_off) {
        let chains = r
            .paths
            .iter()
            .map(locus_export::pipeline::path_chain)
            .collect();
        let of = Of::new(r.style.width, line_of(r.layer, &r.style), chains);
        out.push((r.tag, r.layer, r.style.clone(), of, Vec::new()));
    }
    out
}

/// One object's triangles, by colour: an artwork brush's copies are
/// placed once and split by colour after (#622).
fn triangles(of: &Of) -> Tris {
    // A stroke over the bounds is left out of the preview; export reports
    // it (§6.2.1).
    locus_stroke::mesh_by_colour(&of.chains, of.width, &of.line, TOL, &Limits::default())
        .unwrap_or_default()
}

/// The paths the selection's extra strokes follow (#429): each extra
/// stroke's offset path, as polylines in world mm. `patch` is an Inspector
/// edit not yet committed, so the guides move live while it is typed.
pub(crate) fn guides(
    doc: &Document,
    ids: &[locus_doc::EntityId],
    patch: Option<&locus_doc::StylePatch>,
) -> Vec<Vec<Vec2>> {
    let mut out = Vec::new();
    for id in ids {
        let Some(e) = doc.entity(*id) else {
            continue;
        };
        let style = match patch {
            Some(p) => e.style.clone().patched(p),
            None => e.style.clone(),
        };
        if style.line.extra.is_empty() {
            continue;
        }
        let shape = match &e.geom {
            locus_doc::Geom::Line { .. } => doc.line(*id).map(Shape::Line),
            locus_doc::Geom::Arc { .. } => doc.arc(*id).map(Shape::Arc),
            locus_doc::Geom::Circle { .. } => doc.circle(*id).map(Shape::Circle),
            locus_doc::Geom::Bezier { .. } => doc.cubic(*id).map(Shape::Cubic),
            _ => None,
        };
        let Some(shape) = shape else {
            continue;
        };
        let segs = segs(&shape);
        let closed = matches!(shape, Shape::Circle(_));
        let chain = locus_stroke::Chain { segs, closed };
        let Ok(strokes) =
            locus_stroke::layer_strokes(&chain, style.width, &style.line, &Limits::default())
        else {
            continue;
        };
        for ls in strokes.into_iter().skip(1) {
            for c in ls.chains {
                let mut pts = Vec::new();
                for sg in &c.segs {
                    sg.flatten_into(TOL * 4.0, &mut pts);
                }
                if let Some(last) = c.segs.last() {
                    pts.push(last.end());
                }
                out.push(pts);
            }
        }
    }
    out
}

impl crate::state::AppState {
    /// Marks where a see-through path's style changes while the document
    /// keeps overlaps (#619): a small diamond over each darker joint. Screen
    /// only, and only while **Stroke width** shows the overlaps.
    pub(crate) fn draw_joint_marks(&self, frame: &crate::render::Frame<'_>) {
        const R: f32 = 5.0;
        if !self.stroke_preview() {
            return;
        }
        for p in &self.doc.stroke_mesh.borrow().joints {
            let c = frame.view.to_screen(*p, frame.rect);
            if !frame.rect.expand(R).contains(c) {
                continue;
            }
            let at = |x, y| c + egui::vec2(x, y);
            frame.painter.add(egui::Shape::convex_polygon(
                vec![at(0.0, -R), at(R, 0.0), at(0.0, R), at(-R, 0.0)],
                frame.pal.background,
                egui::Stroke::new(1.5, frame.pal.hover),
            ));
        }
    }

    /// Draw the selection's extra-stroke guides (#429): thin dashed lines in
    /// the selection colour along each extra stroke's path, following any
    /// Inspector edit live.
    pub(crate) fn draw_stroke_guides(&self, frame: &crate::render::Frame<'_>, ctx: &egui::Context) {
        let ids: Vec<locus_doc::EntityId> = self.selection.items.iter().collect();
        if ids.is_empty() {
            return;
        }
        let pending: Option<(Vec<locus_doc::EntityId>, locus_doc::StylePatch)> =
            ctx.data(|d| d.get_temp(egui::Id::unique(crate::views::style::PENDING)));
        let patch = pending
            .as_ref()
            .filter(|(sel, _)| *sel == ids)
            .map(|(_, p)| p);
        let doc = self.doc.sketcher.document();
        let stroke = egui::Stroke::new(1.0, frame.pal.selected);
        for pts in guides(doc, &ids, patch) {
            frame.world_polyline(&pts, stroke, true);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use locus_doc::{Cap, Command, Editor, Geom};
    use locus_stroke::{ProfilePreset, WidthProfile};
    use std::collections::BTreeSet;

    /// All the preview's triangles.
    fn triangles(doc: &Document, scene: &Scene) -> Vec<[Vec2; 3]> {
        let mut m = StrokeMesh::default();
        m.refresh(1, doc, scene);
        m.parts(false, f64::INFINITY)
            .flat_map(|(t, _)| t.to_vec())
            .collect()
    }

    /// #619: joints are marked only while the document keeps overlaps, and
    /// not on a hidden layer.
    #[test]
    fn joints_are_marked_while_overlaps_are_kept() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut add = |geom, cap| {
            let mut style = locus_doc::Style {
                opacity: 0.4,
                ..Default::default()
            };
            style.line.cap = cap;
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let mid = Vec2::new(10.0, 0.0);
        let [a, b, c] = [Vec2::ZERO, mid, Vec2::new(10.0, 10.0)]
            .map(|pos| add(Geom::Point { pos }, Cap::Round));
        add(Geom::Line { start: a, end: b }, Cap::Round);
        add(Geom::Line { start: b, end: c }, Cap::Square);
        let marks = |ed: &Editor| {
            let mut m = StrokeMesh::default();
            m.refresh(1, ed.document(), &scene_of(ed.document()));
            m.joints
        };
        assert!(marks(&ed).is_empty(), "merged");
        ed.apply(&Command::SetKeepOverlaps { on: true }).unwrap();
        assert_eq!(marks(&ed), [mid]);
        ed.apply(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                visible: Some(false),
                ..Default::default()
            },
        })
        .unwrap();
        assert!(marks(&ed).is_empty(), "hidden layer");
    }

    /// The definition edit #615 makes to each kind of brush: one field that
    /// changes what the canvas shows.
    fn edited(b: &locus_stroke::Brush) -> locus_stroke::Brush {
        use locus_stroke::{ArtFit, BrushKind, Span};
        let mut b = b.clone();
        match &mut b.kind {
            BrushKind::Calligraphic { size, .. } => *size *= 2.0,
            BrushKind::Art { fit, .. } => *fit = ArtFit::Proportional,
            BrushKind::Pattern { spacing, .. } => *spacing += 3.0,
            BrushKind::Scatter { size, .. } => {
                *size = Span {
                    min: 1.15,
                    max: 2.32,
                }
            }
        }
        b
    }

    /// #615: editing a brush's definition (not its use) changes the canvas,
    /// for every bundled brush and both objects drawn with it, and undo
    /// brings the old triangles back. The kept mesh must always match one
    /// made from nothing.
    #[test]
    fn brush_edits_reach_the_canvas() {
        for brush in locus_export::brushes::starters() {
            let mut ed = Editor::new(Document::new());
            let layer = Document::default_layer();
            ed.apply(&Command::SetLayerProps {
                id: layer,
                props: locus_doc::LayerProps {
                    operation: Some(Operation::Draw),
                    ..locus_doc::LayerProps::default()
                },
            })
            .unwrap();
            let mut ids = Vec::new();
            for y in [0.0, 30.0] {
                let mut pt = |x: f64| {
                    ed.apply(&Command::AddEntity {
                        layer,
                        construction: false,
                        style: Style::default(),
                        geom: Geom::Point {
                            pos: Vec2::new(x, y + x / 4.0),
                        },
                    })
                    .unwrap()
                    .entities[0]
                };
                let (start, end) = (pt(0.0), pt(80.0));
                let style = Style {
                    width: 1.0,
                    ..Style::default()
                };
                let line = Geom::Line { start, end };
                ids.push(
                    ed.apply(&Command::AddEntity {
                        layer,
                        construction: false,
                        style,
                        geom: line,
                    })
                    .unwrap()
                    .entities[0],
                );
            }
            let id = ed
                .apply(&Command::AddBrush {
                    brush: brush.clone(),
                    apply: ids,
                })
                .unwrap()
                .brushes[0];
            let mut m = StrokeMesh::default();
            let mut stamp = 0;
            let mut shown = |ed: &Editor, m: &mut StrokeMesh| {
                stamp += 1;
                let scene = Scene::build(ed.document(), &BTreeSet::new(), &BTreeSet::new());
                m.refresh(stamp, ed.document(), &scene);
                let kept: Vec<_> = m
                    .parts(false, f64::INFINITY)
                    .flat_map(|(t, _)| t.to_vec())
                    .collect();
                assert_eq!(kept, triangles(ed.document(), &scene), "{}", brush.name);
                kept
            };
            let before = shown(&ed, &mut m);
            assert!(!before.is_empty(), "{}", brush.name);
            ed.apply(&Command::EditBrush {
                id,
                brush: edited(&brush),
            })
            .unwrap();
            let after = shown(&ed, &mut m);
            assert_ne!(before, after, "{}: the edit shows", brush.name);
            ed.undo().unwrap();
            assert_eq!(shown(&ed, &mut m), before, "{}: undo", brush.name);
        }
    }

    /// #600: each object shows in its own colour and opacity, and only the
    /// objects that changed are made again.
    #[test]
    fn objects_keep_their_colour_and_unchanged_ones_their_triangles() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let add = |ed: &mut Editor, y: f64, style: Style| {
            let mut pt = |x: f64| {
                ed.apply(&Command::AddEntity {
                    layer,
                    construction: false,
                    style: Style::default(),
                    geom: Geom::Point {
                        pos: Vec2::new(x, y),
                    },
                })
                .unwrap()
                .entities[0]
            };
            let (start, end) = (pt(0.0), pt(10.0));
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom: Geom::Line { start, end },
            })
            .unwrap()
            .entities[0]
        };
        add(&mut ed, 0.0, Style::default());
        let red = Style {
            stroke: StrokeColour::Colour([200, 10, 20]),
            opacity: 0.5,
            ..Style::default()
        };
        let id = add(&mut ed, 5.0, red);
        let show = |m: &mut StrokeMesh, ed: &Editor, stamp| {
            let scene = Scene::build(ed.document(), &BTreeSet::new(), &BTreeSet::new());
            m.refresh(stamp, ed.document(), &scene);
            m.parts(false, f64::INFINITY)
                .map(|(t, c)| (t.as_ptr(), c))
                .collect::<Vec<_>>()
        };
        let mut m = StrokeMesh::default();
        let a = show(&mut m, &ed, 1);
        let [r, g, b] = ed.document().layer(layer).unwrap().colour;
        assert_eq!(a[0].1, Color32::from_rgba_unmultiplied(r, g, b, 255));
        assert_eq!(a[1].1, Color32::from_rgba_unmultiplied(200, 10, 20, 128));
        ed.apply(&Command::SetStyle {
            entities: vec![id],
            patch: locus_doc::StylePatch {
                width: Some(3.0),
                ..locus_doc::StylePatch::default()
            },
        })
        .unwrap();
        let b = show(&mut m, &ed, 2);
        assert_eq!(a[0], b[0], "kept");
        assert_ne!(a[1].0, b[1].0);
        assert_eq!(
            m.parts(true, f64::INFINITY).count(),
            0,
            "a Draw layer has no kerf"
        );
    }

    /// `n` Béziers apart from each other, with each one's points and itself.
    fn beziers(n: u32) -> (Editor, Vec<([EntityId; 4], EntityId)>) {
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
        let curves = (0..n)
            .map(|i| {
                let y = f64::from(i) * 20.0;
                let at = [(0.0, 0.0), (3.0, 9.0), (7.0, -9.0), (10.0, 0.0)];
                let [start, start_ctrl, end_ctrl, end] = at.map(|(x, dy)| {
                    add(Geom::Point {
                        pos: Vec2::new(x, y + dy),
                    })
                });
                let curve = add(Geom::Bezier {
                    start,
                    start_ctrl,
                    end_ctrl,
                    end,
                });
                ([start, start_ctrl, end_ctrl, end], curve)
            })
            .collect();
        (ed, curves)
    }

    /// Refreshes `m`, checks it against a mesh made from nothing, and says
    /// how many curves it fitted.
    fn fitted(m: &mut StrokeMesh, ed: &Editor, stamp: &mut u64) -> usize {
        *stamp += 1;
        let scene = scene_of(ed.document());
        m.refresh(*stamp, ed.document(), &scene);
        let made = m.fits.made;
        let kept: Vec<_> = m
            .parts(false, f64::INFINITY)
            .flat_map(|(t, _)| t.to_vec())
            .collect();
        assert_eq!(kept, triangles(ed.document(), &scene));
        made
    }

    /// #732: after an edit only the curves that changed are fitted with arcs
    /// again, and the triangles are those of fitting all of them.
    #[test]
    fn only_changed_curves_are_fitted_again() {
        let (mut ed, curves) = beziers(40);
        let (mut m, mut stamp) = (StrokeMesh::default(), 0);
        assert_eq!(fitted(&mut m, &ed, &mut stamp), 40);
        assert_eq!(fitted(&mut m, &ed, &mut stamp), 0, "nothing changed");
        let to = |x, y| Geom::Point {
            pos: Vec2::new(x, y),
        };
        // A control point moved: one curve is reshaped.
        let ctrl = curves[3].0[1];
        ed.apply(&Command::ModifyEntity {
            id: ctrl,
            geom: to(4.0, 75.0),
        })
        .unwrap();
        assert_eq!(fitted(&mut m, &ed, &mut stamp), 1, "reshaped");
        ed.undo().unwrap();
        assert_eq!(fitted(&mut m, &ed, &mut stamp), 0, "its arcs were kept");
        // A whole curve moved.
        let moved = [(1.0, 1.0), (4.0, 10.0), (8.0, -8.0), (11.0, 1.0)];
        ed.apply(&Command::Compound {
            label: "Move".to_owned(),
            commands: curves[0]
                .0
                .iter()
                .zip(moved)
                .map(|(id, (x, y))| Command::ModifyEntity {
                    id: *id,
                    geom: to(x, y),
                })
                .collect(),
        })
        .unwrap();
        assert_eq!(fitted(&mut m, &ed, &mut stamp), 1, "moved");
        ed.apply(&Command::DeleteEntity { id: curves[7].1 })
            .unwrap();
        assert_eq!(fitted(&mut m, &ed, &mut stamp), 0, "deleted");
        ed.undo().unwrap();
        assert_eq!(fitted(&mut m, &ed, &mut stamp), 0, "and back");
        // Gone for longer than that, its arcs are dropped.
        ed.apply(&Command::DeleteEntity { id: curves[7].1 })
            .unwrap();
        fitted(&mut m, &ed, &mut stamp);
        fitted(&mut m, &ed, &mut stamp);
        assert_eq!(m.fits.now.len() + m.fits.before.len(), 39);
        ed.undo().unwrap();
        assert_eq!(fitted(&mut m, &ed, &mut stamp), 1);
    }

    /// #732: another drawing, with the same ids, gets its own arcs.
    #[test]
    fn another_drawing_gets_its_own_arcs() {
        let (first, _) = beziers(5);
        let (mut other, curves) = beziers(8);
        other
            .apply(&Command::ModifyEntity {
                id: curves[2].0[2],
                geom: Geom::Point {
                    pos: Vec2::new(6.0, 25.0),
                },
            })
            .unwrap();
        let (mut m, mut stamp) = (StrokeMesh::default(), 0);
        fitted(&mut m, &first, &mut stamp);
        // Curves that are the same to the bit keep theirs; the rest are new.
        assert_eq!(fitted(&mut m, &other, &mut stamp), 4);
        m.forget_fits();
        assert_eq!(fitted(&mut m, &other, &mut stamp), 8);
    }

    /// A 10 mm line, 2 mm wide, with square caps: the preview reaches 1 mm
    /// past each end (#428).
    /// #429: an extra stroke's guide sits at its offset, and a pending
    /// Inspector edit moves it before it is committed.
    #[test]
    fn guides_follow_extra_strokes_and_pending_edits() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut pt = |x: f64| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Style::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, 0.0),
                },
            })
            .unwrap()
            .entities[0]
        };
        let (a, b) = (pt(0.0), pt(10.0));
        let mut style = Style::default();
        style.line.extra = vec![locus_doc::StrokeLayer {
            offset: 2.0,
            ..locus_doc::StrokeLayer::default()
        }];
        let id = ed
            .apply(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom: Geom::Line { start: a, end: b },
            })
            .unwrap()
            .entities[0];
        let g = guides(ed.document(), &[id], None);
        assert_eq!(g.len(), 1);
        assert!(g[0].iter().all(|p| (p.y - 2.0).abs() < 1e-9));
        let patch = locus_doc::StylePatch {
            extra: Some(vec![locus_doc::StrokeLayer {
                offset: -3.0,
                ..locus_doc::StrokeLayer::default()
            }]),
            ..locus_doc::StylePatch::default()
        };
        let g = guides(ed.document(), &[id], Some(&patch));
        assert!(g[0].iter().all(|p| (p.y + 3.0).abs() < 1e-9));
    }

    #[test]
    fn square_caps_reach_past_the_ends() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut pt = |x: f64| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Style::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, 0.0),
                },
            })
            .unwrap()
            .entities[0]
        };
        let (a, b) = (pt(0.0), pt(10.0));
        let mut style = Style {
            width: 2.0,
            ..Style::default()
        };
        style.line.cap = Cap::Square;
        ed.apply(&Command::AddEntity {
            layer,
            construction: false,
            style,
            geom: Geom::Line { start: a, end: b },
        })
        .unwrap();
        let doc = ed.document();
        let scene = Scene::build(doc, &BTreeSet::new(), &BTreeSet::new());
        let tris = triangles(doc, &scene);
        let xs = tris.iter().flatten().map(|p| p.x);
        let (lo, hi) = xs.fold((f64::MAX, f64::MIN), |(l, h), x| (l.min(x), h.max(x)));
        assert!(
            (lo + 1.0).abs() < 1e-9 && (hi - 11.0).abs() < 1e-9,
            "{lo} {hi}"
        );
    }

    /// A closed rectangle of four connected lines, 1 mm wide, each with a
    /// tapering profile that strokes alone or not.
    fn rect_tris(alone: bool) -> Vec<[Vec2; 3]> {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let mut pt = |x: f64, y: f64| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Style::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, y),
                },
            })
            .unwrap()
            .entities[0]
        };
        let p = [pt(0.0, 0.0), pt(10.0, 0.0), pt(10.0, 10.0), pt(0.0, 10.0)];
        let mut style = Style {
            width: 1.0,
            ..Style::default()
        };
        style.line.profile = Some(WidthProfile {
            alone,
            ..ProfilePreset::TaperBoth.profile(1)
        });
        for i in 0..4 {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: style.clone(),
                geom: Geom::Line {
                    start: p[i],
                    end: p[(i + 1) % 4],
                },
            })
            .unwrap();
        }
        let doc = ed.document();
        let scene = Scene::build(doc, &BTreeSet::new(), &BTreeSet::new());
        triangles(doc, &scene)
    }

    /// #527: sides with a "This curve" profile each taper on their own;
    /// without it the rectangle is one stroke whose profile runs round it.
    #[test]
    fn alone_profiles_stroke_each_side_separately() {
        let chained = rect_tris(false);
        let alone = rect_tris(true);
        assert!(!chained.is_empty() && !alone.is_empty());
        assert_ne!(chained, alone);
        // Four sides each taper to nothing at every corner; one closed chain
        // is at its widest half way round.
        let covers = |tris: &[[Vec2; 3]]| {
            let p = Vec2::new(10.3, 10.3);
            tris.iter().any(|t| {
                let s = [0, 1, 2].map(|k| (t[(k + 1) % 3] - t[k]).cross(p - t[k]));
                s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
            })
        };
        assert!(covers(&chained) && !covers(&alone));
    }

    /// One curve of a junction: its ends, and what runs between them.
    #[derive(Clone, Copy)]
    enum C {
        Line((f64, f64), (f64, f64)),
        /// Counter-clockwise about the first point.
        Arc((f64, f64), (f64, f64), (f64, f64)),
        Bezier((f64, f64), (f64, f64), (f64, f64), (f64, f64)),
    }

    /// The curves drawn in `order`, 2 mm wide, tapering along each stroke.
    fn junction(curves: &[C], order: &[usize]) -> Editor {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        ed.apply(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                operation: Some(Operation::Draw),
                ..locus_doc::LayerProps::default()
            },
        })
        .unwrap();
        let mut style = Style {
            width: 2.0,
            ..Style::default()
        };
        style.line.cap = Cap::Butt;
        style.line.profile = Some(ProfilePreset::TaperEnd.profile(0));
        let mut at: Vec<((f64, f64), EntityId)> = Vec::new();
        let add = |ed: &mut Editor, geom, style: Style| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom,
            })
            .unwrap()
            .entities[0]
        };
        for &i in order {
            let mut pt = |ed: &mut Editor, p: (f64, f64)| match at.iter().find(|(q, _)| *q == p) {
                Some((_, id)) => *id,
                None => {
                    let pos = Vec2::new(p.0, p.1);
                    let id = add(ed, Geom::Point { pos }, Style::default());
                    at.push((p, id));
                    id
                }
            };
            let geom = match curves[i] {
                C::Line(a, b) => Geom::Line {
                    start: pt(&mut ed, a),
                    end: pt(&mut ed, b),
                },
                C::Arc(c, a, b) => Geom::Arc {
                    center: pt(&mut ed, c),
                    start: pt(&mut ed, a),
                    end: pt(&mut ed, b),
                },
                C::Bezier(a, ac, bc, b) => Geom::Bezier {
                    start: pt(&mut ed, a),
                    start_ctrl: pt(&mut ed, ac),
                    end_ctrl: pt(&mut ed, bc),
                    end: pt(&mut ed, b),
                },
            };
            add(&mut ed, geom, style.clone());
        }
        ed
    }

    const STEP: f64 = 0.1;

    /// The samples of a 24 mm square the canvas covers.
    fn canvas_covers(doc: &Document) -> BTreeSet<(i32, i32)> {
        let scene = Scene::build(doc, &BTreeSet::new(), &BTreeSet::new());
        let mut out = BTreeSet::new();
        for t in triangles(doc, &scene) {
            let b = locus_geom::Aabb::from_points(t[0], t[1])
                .union(locus_geom::Aabb::from_points(t[2], t[2]));
            let (lo, hi) = (b.min, b.max);
            let cell = |v: f64| (v / STEP) as i32;
            for i in cell(lo.x) - 1..=cell(hi.x) + 1 {
                for j in cell(lo.y) - 1..=cell(hi.y) + 1 {
                    let p = sample(i, j);
                    let s = [0, 1, 2].map(|k| (t[(k + 1) % 3] - t[k]).cross(p - t[k]));
                    if s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0) {
                        out.insert((i, j));
                    }
                }
            }
        }
        out
    }

    /// Off the grid the test curves sit on.
    fn sample(i: i32, j: i32) -> Vec2 {
        Vec2::new(f64::from(i) * STEP + 0.0131, f64::from(j) * STEP + 0.0173)
    }

    /// The samples the exported outlines cover.
    fn export_covers(doc: &Document) -> BTreeSet<(i32, i32)> {
        covered(&locus_export::collect(doc))
    }

    /// The samples `m`'s exported outlines cover.
    fn covered(m: &locus_export::ExportModel) -> BTreeSet<(i32, i32)> {
        let mut out = BTreeSet::new();
        for l in &m.layers {
            for p in &l.paths {
                let loops: Vec<Vec<Vec2>> = l
                    .outline(p)
                    .unwrap()
                    .iter()
                    .map(|o| {
                        let mut pts = Vec::new();
                        for s in &locus_export::pipeline::path_chain(o).segs {
                            s.flatten_into(1e-3, &mut pts);
                        }
                        pts
                    })
                    .collect();
                for i in -120..120 {
                    for j in -120..120 {
                        let q = sample(i, j);
                        let crossings: usize = loops
                            .iter()
                            .map(|v| {
                                (0..v.len())
                                    .filter(|&k| {
                                        let (a, b) = (v[k], v[(k + 1) % v.len()]);
                                        (a.y > q.y) != (b.y > q.y)
                                            && q.x < a.x + (q.y - a.y) / (b.y - a.y) * (b.x - a.x)
                                    })
                                    .count()
                            })
                            .sum();
                        if crossings % 2 == 1 {
                            out.insert((i, j));
                        }
                    }
                }
            }
        }
        out
    }

    /// #579: at T, Y and X junctions, a loop with a tail and where a line,
    /// an arc and a Bézier meet, the canvas covers what export writes, and
    /// neither depends on the order the curves were drawn in.
    #[test]
    fn canvas_and_export_agree_at_junctions() {
        let o = (0.0, 0.0);
        let cases: Vec<(&str, Vec<C>)> = vec![
            (
                "T",
                vec![
                    C::Line((-10.0, 0.0), o),
                    C::Line(o, (10.0, 0.0)),
                    C::Line(o, (0.0, -8.0)),
                ],
            ),
            (
                "Y",
                vec![
                    C::Line((0.0, -8.0), o),
                    C::Line(o, (-6.0, 6.0)),
                    C::Line(o, (6.0, 6.0)),
                ],
            ),
            (
                "X",
                vec![
                    C::Line((-8.0, 0.0), o),
                    C::Line(o, (8.0, 0.0)),
                    C::Line((0.0, -8.0), o),
                    C::Line(o, (0.0, 8.0)),
                ],
            ),
            (
                "loop with a tail",
                vec![
                    C::Line(o, (6.0, 0.0)),
                    C::Line((6.0, 0.0), (6.0, 6.0)),
                    C::Line((6.0, 6.0), (0.0, 6.0)),
                    C::Line((0.0, 6.0), o),
                    C::Line(o, (-8.0, -3.0)),
                ],
            ),
            (
                "line, arc and Bézier",
                vec![
                    C::Line((-8.0, 0.0), o),
                    C::Arc((0.0, 5.0), o, (5.0, 5.0)),
                    C::Bezier(o, (2.0, -5.0), (6.0, -1.0), (9.0, -6.0)),
                ],
            ),
        ];
        for (name, curves) in cases {
            let n = curves.len();
            let mut first: Option<BTreeSet<(i32, i32)>> = None;
            for r in 0..n {
                // Rotations, each also backwards.
                let mut order: Vec<usize> = (0..n).map(|k| (k + r) % n).collect();
                for _ in 0..2 {
                    let ed = junction(&curves, &order);
                    let canvas = canvas_covers(ed.document());
                    let export = export_covers(ed.document());
                    let apart = canvas.symmetric_difference(&export).count();
                    assert!(
                        apart * 200 < canvas.len(),
                        "{name} {order:?}: {apart} of {}",
                        canvas.len()
                    );
                    let f = first.get_or_insert_with(|| canvas.clone());
                    assert_eq!(*f, canvas, "{name} {order:?}");
                    order.reverse();
                }
            }
        }
    }

    /// #617: under a pixel wide, a plain or dashed stroke leaves the
    /// triangles and shows as a whole hairline faded by its width (a dashed
    /// one as its dashes); a brush keeps its triangles.
    #[test]
    fn strokes_under_a_pixel_are_faded_hairlines() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        ed.apply(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                operation: Some(Operation::Draw),
                ..locus_doc::LayerProps::default()
            },
        })
        .unwrap();
        let pt = |ed: &mut Editor, x: f64, y: f64| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style: Style::default(),
                geom: Geom::Point {
                    pos: Vec2::new(x, y),
                },
            })
            .unwrap()
            .entities[0]
        };
        let (a, b) = (pt(&mut ed, 0.0, 0.0), pt(&mut ed, 30.0, 9.0));
        let (c, d) = (pt(&mut ed, 0.0, 20.0), pt(&mut ed, 30.0, 20.0));
        let thin = Style {
            width: 0.1,
            ..Style::default()
        };
        let mut dashed = Style {
            width: 0.2,
            ..Style::default()
        };
        dashed.line.dash = Some(
            locus_stroke::Dash::new(&[1.0, 1.0], 0.0, locus_stroke::DashAlign::default()).unwrap(),
        );
        for (start, end, style) in [(a, b, thin), (c, d, dashed)] {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom: Geom::Line { start, end },
            })
            .unwrap();
        }
        let scene = Scene::build(ed.document(), &BTreeSet::new(), &BTreeSet::new());
        let mut m = StrokeMesh::default();
        m.refresh(1, ed.document(), &scene);
        // At 3 px/mm both are under a pixel.
        assert_eq!(m.parts(false, 3.0).count(), 0);
        let hair = m.hairlines(false, 3.0, |_| true);
        assert_eq!(hair.len(), 2);
        let (lines, colour) = &hair[0];
        assert_eq!(lines.len(), 1, "one whole line");
        assert_eq!(colour.a(), 77, "0.3 of a pixel");
        assert!(hair[1].0.len() >= 14, "the dashes, {}", hair[1].0.len());
        // At 20 px/mm both are triangles again.
        assert!(m.hairlines(false, 20.0, |_| true).is_empty());
        assert_eq!(m.parts(false, 20.0).count(), 2);
    }

    /// #732: a hairline is flattened for the screen, not to the mesh's
    /// tolerance: thousands of small circles are tessellated every frame.
    #[test]
    fn hairlines_have_only_the_points_the_screen_shows() {
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        ed.apply(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                operation: Some(Operation::Draw),
                ..locus_doc::LayerProps::default()
            },
        })
        .unwrap();
        let add = |ed: &mut Editor, style: Style, geom: Geom| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let center = add(&mut ed, Style::default(), Geom::Point { pos: Vec2::ZERO });
        let thin = Style {
            width: 0.01,
            ..Style::default()
        };
        add(
            &mut ed,
            thin,
            Geom::Circle {
                center,
                radius: 5.0,
            },
        );
        let scene = Scene::build(ed.document(), &BTreeSet::new(), &BTreeSet::new());
        let mut m = StrokeMesh::default();
        m.refresh(1, ed.document(), &scene);
        // The most a chord of the circle's hairline strays from it, in
        // pixels, and how many points it has.
        let mut at = |px_per_mm: f64| {
            let hair = m.hairlines(false, px_per_mm, |_| true);
            let pts = &hair[0].0[0];
            let sag = pts
                .windows(2)
                .map(|w| 5.0 - ((w[0] + w[1]) * 0.5).length())
                .fold(0.0, f64::max);
            (sag * px_per_mm, pts.len())
        };
        let (sag, far) = at(1.0);
        assert!(sag <= 0.25 && far <= 20, "{sag} px, {far} points");
        // Zoomed in, the same circle is made again, with more.
        let (sag, near) = at(40.0);
        assert!(sag <= 0.25 && near > far, "{sag} px, {near} points");
        assert_eq!(at(1.0).1, far);
    }

    /// #732: the tolerance is of real pixels, so at 200 % scaling a circle
    /// is no more cornered than at 100 %.
    #[test]
    fn hairlines_are_flattened_for_real_pixels() {
        use crate::state::AppState;
        use crate::testutil::Cleared as _;
        let mut c = AppState::default();
        c.load(Document::new());
        let layer = Document::default_layer();
        let center = EntityId::new(c.document().next_id());
        let thin = Style {
            width: 0.01,
            ..Style::default()
        };
        for (style, geom) in [
            (Style::default(), Geom::Point { pos: Vec2::ZERO }),
            (
                thin,
                Geom::Circle {
                    center,
                    radius: 40.0,
                },
            ),
        ] {
            assert!(c.apply_reporting(&Command::AddEntity {
                layer,
                construction: false,
                style,
                geom,
            }));
        }
        assert!(c.apply_reporting(&Command::SetLayerProps {
            id: layer,
            props: locus_doc::LayerProps {
                operation: Some(Operation::Draw),
                ..locus_doc::LayerProps::default()
            },
        }));
        c.set_stroke_preview(true);
        c.view.auto_fit = false;
        c.view.camera.center = Vec2::ZERO;
        c.view.camera.pt_per_mm = 4.0;
        // The hairline's points, and the most a chord of it strays from the
        // circle, in real pixels.
        let drawn = |c: &mut AppState, ppp: f32| {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(ppp);
            let mut out = None;
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    ..egui::RawInput::default()
                };
                let settings = crate::settings::Settings::default();
                let mut status = crate::app::Status::default();
                out = Some(
                    ctx.run_ui(input, |ui| c.canvas_ui(ui, &settings, &mut status))
                        .cleared(),
                );
            }
            let at = c.view.camera.to_screen(Vec2::ZERO, c.view.rect);
            let r = 40.0 * c.view.camera.pt_per_mm as f32;
            let lines: Vec<Vec<egui::Pos2>> = out
                .unwrap()
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Path(p)
                        if matches!(p.stroke.color, egui::epaint::ColorMode::Solid(c) if c.a() < 30) =>
                    {
                        Some(p.points.clone())
                    }
                    _ => None,
                })
                .collect();
            // The painter may cut the circle into several runs.
            assert!(!lines.is_empty(), "a hairline at {ppp}");
            let sag = lines
                .iter()
                .flat_map(|l| l.windows(2))
                .map(|w| r - (w[0] + (w[1] - w[0]) * 0.5).distance(at))
                .fold(0.0, f32::max);
            (sag * ppp, lines.iter().map(Vec::len).sum::<usize>())
        };
        let (sag, at_one) = drawn(&mut c, 1.0);
        assert!(sag <= 0.26, "{sag} px at 100 %");
        let (sag, at_two) = drawn(&mut c, 2.0);
        assert!(sag <= 0.26, "{sag} px at 200 %");
        assert!(at_two > at_one, "{at_two} points, {at_one} at 100 %");
    }

    /// #617: the canvas loses no line at 3 to 40 px/mm: a 0.1 mm line, a
    /// dashed 0.2 mm line, and Rope and Frame, flat and slanted. No pixel a
    /// quarter covered or more is left blank with the window's samples.
    #[test]
    fn thin_lines_never_drop_out() {
        use crate::render::coverage::{lost, pattern};
        let samples = pattern(crate::render::MSAA_SAMPLES);
        let line = |w: f64, line: LineStyle| Of::new(w, line, Vec::new());
        let mut cases: Vec<(String, Of)> = vec![
            ("0.1 mm".to_owned(), line(0.1, LineStyle::default())),
            (
                "dashed".to_owned(),
                line(
                    0.2,
                    LineStyle {
                        dash: Some(
                            locus_stroke::Dash::new(
                                &[1.0, 0.6],
                                0.0,
                                locus_stroke::DashAlign::default(),
                            )
                            .unwrap(),
                        ),
                        ..LineStyle::default()
                    },
                ),
            ),
        ];
        for b in locus_export::brushes::starters() {
            if matches!(b.name.as_str(), "Rope" | "Frame") {
                let mut u = locus_stroke::BrushUse::new(1);
                u.resolved = Some(std::sync::Arc::new(b.clone()));
                let style = LineStyle {
                    brush: Some(u),
                    ..LineStyle::default()
                };
                cases.push((b.name.clone(), line(1.0, style)));
            }
        }
        for (name, mut of) in cases {
            for slope in [0.0, 0.3] {
                let (a, b) = (Vec2::new(0.0, 0.0), Vec2::new(30.0, 30.0 * slope));
                of.chains = vec![Chain {
                    segs: vec![Seg::Line { a, b }],
                    closed: false,
                }];
                let tris: Vec<[Vec2; 3]> = super::triangles(&of)
                    .into_iter()
                    .flat_map(|(_, t)| t)
                    .collect();
                assert!(!tris.is_empty(), "{name}");
                for zoom in [3.0, 5.0, 10.0, 40.0] {
                    if of.line.brush.is_none() && of.width * zoom < HAIRLINE_PX {
                        // A hairline: see the next test.
                        continue;
                    }
                    // Off the pixel grid, as the view rarely sits on it.
                    #[allow(clippy::cast_possible_truncation)]
                    let px: Vec<[egui::Pos2; 3]> = tris
                        .iter()
                        .map(|t| {
                            t.map(|p| {
                                egui::pos2(
                                    ((p.x + 5.0) * zoom + 0.37) as f32,
                                    ((20.0 - p.y) * zoom + 20.29) as f32,
                                )
                            })
                        })
                        .collect();
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let (w, h) = ((45.0 * zoom) as usize, (30.0 * zoom + 40.0) as usize);
                    let n = lost(&px, w, h, samples, 0.25);
                    assert_eq!(n, 0, "{name} slope {slope} at {zoom} px/mm: {n} lost");
                }
            }
        }
    }

    /// #636: a random scatter brush is laid along the same path on the
    /// canvas and in what File > Export writes (after travel ordering), on
    /// a line, lines that end nearer the origin than they start (export
    /// would reverse them to save travel), and a closed square.
    #[test]
    fn a_random_scatter_is_the_same_on_the_canvas_and_in_export() {
        let leaves = locus_export::brushes::starters()
            .into_iter()
            .find(|b| b.name == "Leaves")
            .unwrap();
        let cases: Vec<(&str, Vec<C>)> = vec![
            ("line", vec![C::Line((-10.0, 0.0), (10.0, 0.0))]),
            ("line backwards", vec![C::Line((10.0, 0.0), (-10.0, 0.0))]),
            (
                "line towards the origin",
                vec![C::Line((-10.0, 3.0), (1.0, 3.0))],
            ),
            (
                "line back towards it",
                vec![C::Line((10.0, -3.0), (-1.0, -3.0))],
            ),
            (
                "square",
                vec![
                    C::Line((-8.0, -8.0), (8.0, -8.0)),
                    C::Line((8.0, -8.0), (8.0, 8.0)),
                    C::Line((8.0, 8.0), (-8.0, 8.0)),
                    C::Line((-8.0, 8.0), (-8.0, -8.0)),
                ],
            ),
        ];
        for (name, curves) in cases {
            let order: Vec<usize> = (0..curves.len()).collect();
            let mut ed = junction(&curves, &order);
            let lines: Vec<EntityId> = ed
                .document()
                .entities()
                .iter()
                .filter(|(_, e)| matches!(e.geom, Geom::Line { .. }))
                .map(|(id, _)| id)
                .collect();
            ed.apply(&Command::AddBrush {
                brush: leaves.clone(),
                apply: lines,
            })
            .unwrap();
            let canvas = canvas_covers(ed.document());
            let written = locus_export::prepare_for(ed.document(), false, None).model;
            let export = covered(&written);
            let apart = canvas.symmetric_difference(&export).count();
            assert!(
                apart * 50 < canvas.len(),
                "{name}: {apart} of {} samples differ",
                canvas.len()
            );
        }
    }

    fn scene_of(doc: &Document) -> Scene {
        Scene::build(doc, &BTreeSet::new(), &BTreeSet::new())
    }

    /// A corner of two lines 6 mm wide in `styles`' caps and joins at 40 %.
    fn corner(styles: [(Cap, locus_doc::Join); 2], opacity: f64) -> Editor {
        let mut ed = Editor::new(Document::new());
        let mut add = |geom, style| {
            ed.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                style,
                geom,
            })
            .unwrap()
            .entities[0]
        };
        let p = [(0.0, 0.0), (20.0, 0.0), (20.0, 20.0)].map(|(x, y)| {
            let pos = Vec2::new(x, y);
            add(Geom::Point { pos }, Style::default())
        });
        for (i, (cap, join)) in styles.into_iter().enumerate() {
            let mut style = Style {
                width: 6.0,
                opacity,
                stroke: StrokeColour::Colour([200, 0, 0]),
                ..Style::default()
            };
            (style.line.cap, style.line.join) = (cap, join);
            let (start, end) = (p[i], p[i + 1]);
            add(Geom::Line { start, end }, style);
        }
        ed
    }

    /// What the canvas paints at each pixel centre of the `n`-pixel-wide
    /// square from `lo` to `hi`: how many triangles cover it.
    fn layers_at(doc: &Document, lo: Vec2, hi: Vec2, n: u32) -> Vec<usize> {
        let tris = triangles(doc, &scene_of(doc));
        let k = (hi.x - lo.x) / f64::from(n);
        let inside = |[a, b, c]: &[Vec2; 3], p: Vec2| {
            let s = [(a, b), (b, c), (c, a)].map(|(u, v)| (*v - *u).cross(p - *u));
            s.iter().all(|s| *s > 0.0) || s.iter().all(|s| *s < 0.0)
        };
        (0..n * n)
            .map(|i| {
                let (x, y) = (f64::from(i % n) + 0.5, f64::from(i / n) + 0.5);
                let p = Vec2::new(lo.x + x * k, hi.y - y * k);
                tris.iter().filter(|t| inside(t, p)).count()
            })
            .collect()
    }

    /// #619: the canvas, the PNG and the SVG paint a path whose caps change
    /// the same, with its overlap merged or kept, for every cap and join.
    #[test]
    fn canvas_png_and_svg_agree_on_overlaps() {
        use locus_doc::Join;
        // Off the pixel grid, so no centre is on an edge.
        let (lo, hi, n) = (Vec2::new(-7.03, -7.03), Vec2::new(28.07, 28.07), 117_u32);
        let joins = [Join::Round, Join::Bevel, Join::Miter { limit: 4.0 }];
        for cap in [Cap::Butt, Cap::Round, Cap::Square] {
            for join in joins {
                let other = [Cap::Round, Cap::Square][usize::from(cap == Cap::Round)];
                let mut ed = corner([(cap, join), (other, join)], 0.4);
                for keep in [false, true] {
                    ed.apply(&Command::SetKeepOverlaps { on: keep }).unwrap();
                    let doc = ed.document();
                    let canvas = layers_at(doc, lo, hi, n);
                    let model = locus_export::prepare(doc, false).model;
                    let png = locus_export::png::view(&model, lo, hi, (n, n), true).unwrap();
                    let (_, page) = model.page().unwrap();
                    let svg = String::from_utf8(locus_export::to_svg_model(&model)).unwrap();
                    let tree = locus_import::svg_picture::sharp_source(&svg).unwrap();
                    let u = |x: f64| ((x - page.min.x) / page.width()) as f32;
                    let v = |y: f64| ((page.max.y - y) / page.height()) as f32;
                    let uv = [u(lo.x), v(hi.y), u(hi.x), v(lo.y)];
                    let svg = locus_import::svg_picture::draw_part(&tree, uv, n, n).unwrap();
                    let mut seen = [0; 3];
                    for (i, count) in canvas.iter().enumerate() {
                        let (a, b) = (png[i * 4 + 3], svg[i * 4 + 3]);
                        // Edges blend; inside, one or two coats of 40 %.
                        let want = match a {
                            0 => 0,
                            102 => 1,
                            163 => 2,
                            _ => continue,
                        };
                        let what = format!("{cap:?} {join:?} keep {keep} pixel {i}");
                        assert_eq!(*count, want, "canvas, {what}");
                        assert!(a.abs_diff(b) <= 1, "svg {b}, png {a}, {what}");
                        seen[want] += 1;
                    }
                    assert!(seen[0] > 1000 && seen[1] > 1000, "{seen:?}");
                    assert_eq!(seen[2] > 50, keep, "{cap:?} {join:?} {seen:?}");
                }
            }
        }
    }

    /// #619: one style, and any path at 100 %, keep today's triangles, one
    /// drawing an object, whatever the setting.
    #[test]
    fn one_style_and_full_opacity_keep_their_mesh() {
        use locus_doc::Join::Round;
        for (second, opacity, strokes) in [(Cap::Round, 0.4, 1), (Cap::Square, 1.0, 2)] {
            let mut ed = corner([(Cap::Round, Round), (second, Round)], opacity);
            let mut each = Vec::new();
            for keep in [false, true] {
                ed.apply(&Command::SetKeepOverlaps { on: keep }).unwrap();
                let doc = ed.document();
                let mut m = StrokeMesh::default();
                m.refresh(1, doc, &scene_of(doc));
                assert_eq!(m.drawn.len(), strokes);
                assert!(m.drawn.iter().all(|(_, d)| d.of.len() == 1));
                each.push(triangles(doc, &scene_of(doc)));
            }
            assert!(!each[0].is_empty() && each[0] == each[1]);
        }
    }

    /// A merged path with a stroke thinner than a pixel: that one is a
    /// hairline, the other triangles, and zooming in brings both back.
    #[test]
    fn a_thin_stroke_of_a_merged_path_is_a_hairline() {
        let mut ed = corner([(Cap::Round, locus_doc::Join::Round); 2], 0.4);
        let thin = ed.document().strokes()[0].curves[0].0;
        ed.apply(&Command::SetStyle {
            entities: vec![thin],
            patch: locus_doc::style::StylePatch {
                width: Some(0.1),
                ..Default::default()
            },
        })
        .unwrap();
        let doc = ed.document();
        let mut m = StrokeMesh::default();
        m.refresh(1, doc, &scene_of(doc));
        assert_eq!(m.drawn.len(), 1, "one group");
        let count = |m: &mut StrokeMesh, k| m.parts(false, k).map(|(t, _)| t.len()).sum::<usize>();
        let far = count(&mut m, 2.0);
        assert_eq!(m.hairlines(false, 2.0, |_| true).len(), 1);
        let near = count(&mut m, 100.0);
        assert!(m.hairlines(false, 100.0, |_| true).is_empty());
        assert!(far > 0 && near > far, "{far} then {near}");
        assert_eq!(count(&mut m, 2.0), far);
        // Both too thin: lines only.
        assert_eq!(count(&mut m, 0.01), 0);
        assert_eq!(m.hairlines(false, 0.01, |_| true).len(), 2);
    }
}
