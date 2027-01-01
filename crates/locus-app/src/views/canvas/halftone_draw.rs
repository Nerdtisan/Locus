// SPDX-License-Identifier: AGPL-3.0-or-later

//! Halftone fills on the canvas (#1043). The dots come from the function the
//! exports use ([`locus_export::halftone`]), are made again only when their
//! region or fill changes, and are cut into triangles in drawing units, so a
//! pan or a zoom only moves them to the screen.

use crate::state::AppState;
use crate::view::View;
use egui::{Color32, Mesh, Painter, Rect};
use locus_doc::gradient::Frame;
use locus_doc::halftone::{DotPattern, Halftone};
use locus_geom::{Aabb, Vec2};
use locus_region::{Area, Loop, RegionKey};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

/// Curves are drawn within this of their true shape, screen points.
const SAG_PT: f64 = 0.2;

/// One dot as triangles, in drawing units.
struct DotMesh {
    bounds: Aabb,
    points: Vec<Vec2>,
    triangles: Vec<[u32; 3]>,
}

/// The dots of one region, with what they were made from.
pub(crate) struct RegionDots {
    area: Area,
    halftone: Halftone,
    frame: Frame,
    pub(crate) made: Result<Dots, Refused>,
    /// How long they took to make, ms (#1055).
    pub(crate) took: f64,
    /// The triangles, and the zoom step they are fine enough for.
    mesh: Mutex<Option<(i32, Arc<Vec<DotMesh>>)>>,
}

use locus_export::halftone::{Dots, Refused};

/// A region's dots, and why they aren't drawn if the file has too many.
#[derive(Clone)]
pub(crate) struct ShownDots {
    pub(crate) dots: Arc<RegionDots>,
    pub(crate) refused: Option<Refused>,
    /// Dots from before the drag now going on: for the picture only.
    pub(crate) held: bool,
}

/// What a box of the Inspector is being dragged over, not yet stored.
#[derive(Debug, Clone)]
pub(crate) struct HalftoneLive {
    pub(crate) pass: u64,
    pub(crate) pieces: Vec<(RegionKey, Halftone)>,
}

/// Every halftone on the canvas, by the piece's key.
pub(crate) struct Halftones {
    stamp: u64,
    preview: Vec<(RegionKey, Halftone)>,
    pub(crate) by_key: BTreeMap<RegionKey, ShownDots>,
}

/// A clock in milliseconds, to see what the dots cost.
#[cfg(not(target_arch = "wasm32"))]
fn now_ms() -> f64 {
    static FIRST: std::sync::LazyLock<std::time::Instant> =
        std::sync::LazyLock::new(std::time::Instant::now);
    FIRST.elapsed().as_secs_f64() * 1e3
}

#[cfg(target_arch = "wasm32")]
fn now_ms() -> f64 {
    js_sys::Date::now()
}

/// Dots that took longer than this to make stay as they are while a button
/// is down, and are made anew on release, ms (#1055).
fn slow_ms() -> f64 {
    #[cfg(test)]
    return test_hooks::SLOW_MS.get();
    #[cfg(not(test))]
    30.0
}

/// Tests run slow, unoptimised code: nothing is slow unless a test says so.
#[cfg(test)]
pub(super) mod test_hooks {
    use std::cell::Cell;

    thread_local! {
        pub(in crate::views::canvas) static SLOW_MS: Cell<f64> = const { Cell::new(f64::MAX) };
        /// How many times a region's dots have been made.
        pub(in crate::views::canvas) static MADE: Cell<usize> = const { Cell::new(0) };
        /// A small number of cut dots to check one by one.
        pub(in crate::views::canvas) static MANY_CUT: Cell<Option<usize>> =
            const { Cell::new(None) };
        /// A small line limit for the dots' counts.
        pub(in crate::views::canvas) static MARK_LIMIT: Cell<Option<usize>> =
            const { Cell::new(None) };
    }
}

/// Loops as triangles (even-odd, so holes stay open): the space between each
/// pair of neighbouring corner heights, cut into trapezoids.
fn triangulate(loops: &[Vec<Vec2>]) -> (Vec<Vec2>, Vec<[u32; 3]>) {
    let mut points = Vec::new();
    let mut triangles = Vec::new();
    #[allow(clippy::cast_possible_truncation)]
    let index = |points: &Vec<Vec2>| points.len() as u32;
    // A lone convex loop is a fan.
    if let [one] = loops
        && convex(one)
    {
        points.extend_from_slice(one);
        for i in 1..index(&points).saturating_sub(1) {
            triangles.push([0, i, i + 1]);
        }
        return (points, triangles);
    }
    let edges: Vec<(Vec2, Vec2)> = loops
        .iter()
        .flat_map(|l| l.iter().zip(l.iter().cycle().skip(1)))
        .map(|(a, b)| if a.y <= b.y { (*a, *b) } else { (*b, *a) })
        .collect();
    let mut heights: Vec<f64> = edges.iter().flat_map(|e| [e.0.y, e.1.y]).collect();
    heights.sort_by(f64::total_cmp);
    heights.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    for band in heights.windows(2) {
        let (lo, hi) = (band[0], band[1]);
        let mid = f64::midpoint(lo, hi);
        let x = |e: &(Vec2, Vec2), y: f64| e.0.x + (e.1.x - e.0.x) * (y - e.0.y) / (e.1.y - e.0.y);
        let mut across: Vec<&(Vec2, Vec2)> = edges
            .iter()
            .filter(|e| e.0.y < mid && e.1.y > mid)
            .collect();
        across.sort_by(|a, b| x(a, mid).total_cmp(&x(b, mid)));
        for pair in across.as_chunks::<2>().0 {
            let n = index(&points);
            points.extend([
                Vec2::new(x(pair[0], lo), lo),
                Vec2::new(x(pair[1], lo), lo),
                Vec2::new(x(pair[1], hi), hi),
                Vec2::new(x(pair[0], hi), hi),
            ]);
            triangles.push([n, n + 1, n + 2]);
            triangles.push([n, n + 2, n + 3]);
        }
    }
    (points, triangles)
}

fn convex(pts: &[Vec2]) -> bool {
    let n = pts.len();
    let turn = |i: usize| (pts[(i + 1) % n] - pts[i]).cross(pts[(i + 2) % n] - pts[(i + 1) % n]);
    n >= 3 && ((0..n).all(|i| turn(i) >= -1e-12) || (0..n).all(|i| turn(i) <= 1e-12))
}

impl RegionDots {
    fn new(area: Area, halftone: Halftone, frame: Frame) -> Self {
        #[cfg(test)]
        test_hooks::MADE.set(test_hooks::MADE.get() + 1);
        let started = now_ms();
        let made = locus_export::halftone::dots(&area, &halftone, &frame);
        let took = now_ms() - started;
        Self {
            took,
            area,
            halftone,
            frame,
            made,
            mesh: Mutex::new(None),
        }
    }

    /// What these dots were made with.
    #[cfg(test)]
    pub(crate) fn settings(&self) -> &Halftone {
        &self.halftone
    }

    /// The triangles for a zoom of `pt_per_mm`: finer curves as it grows.
    fn mesh(&self, pt_per_mm: f64) -> Arc<Vec<DotMesh>> {
        #[allow(clippy::cast_possible_truncation)]
        let step = (pt_per_mm.max(1e-6).log2() / 2.0).ceil() as i32;
        let mut kept = self.mesh.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((s, mesh)) = &*kept
            && *s == step
        {
            return mesh.clone();
        }
        let sag = SAG_PT / 4_f64.powi(step);
        let mut out = Vec::new();
        if let Ok(dots) = &self.made {
            let mut from = 0;
            for &to in &dots.ends {
                let loops: Vec<Vec<Vec2>> = dots.loops[from..to]
                    .iter()
                    .map(|l: &Loop| {
                        let mut pts = l.flatten(sag);
                        pts.dedup_by(|a, b| a.distance(*b) < 1e-9);
                        pts
                    })
                    .collect();
                from = to;
                let (points, triangles) = triangulate(&loops);
                let Some(first) = points.first() else {
                    continue;
                };
                let bounds = points.iter().fold(Aabb::from_point(*first), |mut b, p| {
                    b = b.union(Aabb::from_point(*p));
                    b
                });
                out.push(DotMesh {
                    bounds,
                    points,
                    triangles,
                });
            }
        }
        let out = Arc::new(out);
        *kept = Some((step, out.clone()));
        out
    }

    /// Draw the dots that can be seen.
    pub(crate) fn draw(&self, painter: &Painter, view: &View, rect: Rect, colour: Color32) {
        let dots = self.mesh(view.pt_per_mm);
        let seen = Aabb::from_points(
            view.to_world(rect.left_top(), rect),
            view.to_world(rect.right_bottom(), rect),
        );
        let mut mesh = Mesh::default();
        for d in dots.iter() {
            if d.bounds.max.x < seen.min.x
                || d.bounds.min.x > seen.max.x
                || d.bounds.max.y < seen.min.y
                || d.bounds.min.y > seen.max.y
            {
                continue;
            }
            #[allow(clippy::cast_possible_truncation)]
            let base = mesh.vertices.len() as u32;
            for p in &d.points {
                mesh.colored_vertex(view.to_screen(*p, rect), colour);
            }
            for [a, b, c] in &d.triangles {
                mesh.add_triangle(base + a, base + b, base + c);
            }
        }
        painter.add(mesh);
    }
}

impl AppState {
    /// The dots of every halftone, kept until the drawing or a handle being
    /// dragged changes; a region whose outline and fill are as they were
    /// keeps its dots.
    pub(crate) fn halftones(&self, ctx: &egui::Context) -> Arc<Halftones> {
        let stamp = self.doc.scene_stamp;
        let preview = self.halftone_preview_now(ctx);
        // Painting may be given the regions from before the latest strokes
        // (#795) under the same stamp, so its dots are kept apart from the
        // ones every other reader gets, as the cover's are.
        let stale = self.doc.paint_accepts_stale_regions.get();
        let slot = |stale: bool| egui::Id::unique(("locus.halftones", stale));
        let id = slot(stale);
        let kept: Option<Arc<Halftones>> = ctx.data(|d| d.get_temp(id));
        let down = ctx.input(|i| i.pointer.any_down());
        // Old dots held through a drag are made anew once it is over, even
        // where nothing else has changed (a cancelled one).
        if let Some(k) = &kept
            && k.stamp == stamp
            && k.preview == preview
            && (down || k.by_key.values().all(|s| !s.held))
        {
            return k.clone();
        }
        let other: Option<Arc<Halftones>> = ctx.data(|d| d.get_temp(slot(!stale)));
        let old: Vec<&Halftones> = kept.iter().chain(&other).map(Arc::as_ref).collect();
        let next = Arc::new(self.make_halftones(stamp, preview, &old, down));
        ctx.data_mut(|d| d.insert_temp(id, next.clone()));
        next
    }

    /// What cutting the holes of the regions `keys` comes to, for the line
    /// under the tick box. `None` while none of them asks for holes. While
    /// dots are held through a drag (#1055), the last said, and `true`: for
    /// the panel to show greyed, and nothing else to read.
    pub(crate) fn hole_counts(
        &self,
        ctx: &egui::Context,
        keys: &[RegionKey],
    ) -> (Option<HoleCounts>, bool) {
        let shown = self.halftones(ctx);
        let id = egui::Id::unique("locus.halftone.holes");
        let last = ctx.data(|d| d.get_temp::<Arc<(HoleStamp, Option<HoleCounts>)>>(id));
        if shown.by_key.values().any(|s| s.held) {
            return (last.filter(|k| k.0.2 == keys).and_then(|k| k.1), true);
        }
        let stamp = (shown.stamp, shown.preview.clone(), keys.to_vec());
        if let Some(kept) = last
            && kept.0 == stamp
        {
            return (kept.1, false);
        }
        let doc = self.doc.sketcher.document();
        let mut counts: Option<HoleCounts> = None;
        let mut seen = std::collections::BTreeSet::new();
        for k in keys {
            let key = self.piece_key(k);
            let Some(s) = shown.by_key.get(&key) else {
                continue;
            };
            let h = &s.dots.halftone;
            if !h.cut_holes || !seen.insert(key) {
                continue;
            }
            let c = counts.get_or_insert_default();
            let rule = self
                .region(k)
                .and_then(|r| locus_doc::regions::layer_of(doc, r))
                .and_then(|l| doc.layer(l))
                .and_then(|l| locus_export::halftone::hole_rule(&l.operation, h.keep));
            let Some(rule) = rule else {
                c.other_layers = true;
                continue;
            };
            if s.refused.is_some() {
                continue;
            }
            match locus_export::halftone::holes(&s.dots.area, h, &s.dots.frame, rule) {
                Ok(made) => {
                    c.cutting = true;
                    if made.smaller > 0 {
                        c.kept = match c.kept {
                            None => Some((h.keep, h.keep)),
                            Some((a, b)) => Some((a.min(h.keep), b.max(h.keep))),
                        };
                    }
                    if h.pattern == DotPattern::Line {
                        c.slots += made.loops.len();
                    } else {
                        c.holes += made.loops.len();
                    }
                    c.small += made.small;
                    c.edge += made.edge;
                    c.smaller += made.smaller;
                }
                Err(why) => c.refused = Some(why),
            }
        }
        ctx.data_mut(|d| d.insert_temp(id, Arc::new((stamp, counts))));
        (counts, false)
    }

    /// What a pen or an engraver does with the dots of the regions `keys`,
    /// for the lines beside the fill (#1043). `pen` is a plotter's. While
    /// dots are held through a drag, the last said, and `true`, as for
    /// [`Self::hole_counts`].
    pub(crate) fn mark_counts(
        &self,
        ctx: &egui::Context,
        keys: &[RegionKey],
        pen: Option<f64>,
    ) -> (Option<MarkCounts>, bool) {
        let shown = self.halftones(ctx);
        let id = egui::Id::unique("locus.halftone.marks");
        let last = ctx.data(|d| d.get_temp::<Arc<(MarkStamp, Option<MarkCounts>)>>(id));
        if shown.by_key.values().any(|s| s.held) {
            let of = |k: &MarkStamp| k.0.2 == keys && k.1 == pen.map(f64::to_bits);
            return (last.filter(|k| of(&k.0)).and_then(|k| k.1), true);
        }
        let stamp = (
            (shown.stamp, shown.preview.clone(), keys.to_vec()),
            pen.map(f64::to_bits),
        );
        if let Some(kept) = last
            && kept.0 == stamp
        {
            return (kept.1, false);
        }
        let doc = self.doc.sketcher.document();
        let mut counts: Option<MarkCounts> = None;
        // One budget for the selection; the job's own is the last word.
        let mut left = mark_budget();
        let mut seen = std::collections::BTreeSet::new();
        // Each selected region's dots, once, with its layer.
        let mut marked = Vec::new();
        for k in keys {
            let key = self.piece_key(k);
            let Some(s) = shown.by_key.get(&key) else {
                continue;
            };
            let Some(layer) = self
                .region(k)
                .and_then(|r| locus_doc::regions::layer_of(doc, r))
                .and_then(|l| doc.layer(l))
            else {
                continue;
            };
            if !seen.insert(key) || s.refused.is_some() {
                continue;
            }
            let Ok(made) = &s.dots.made else {
                continue;
            };
            marked.push((made, layer));
        }
        // With many cut dots, checking each would hold up the window.
        let cut: usize = marked
            .iter()
            .map(|(made, _)| locus_export::cut_dots(made))
            .sum();
        let rough = cut > many_cut();
        for (made, layer) in marked {
            let Some(note) = locus_export::dot_note(
                made,
                layer.operation,
                layer.plot_fill,
                pen,
                &mut left,
                rough,
            ) else {
                continue;
            };
            let c = counts.get_or_insert_default();
            let n = if note.pen {
                c.outlines |= layer.plot_fill != locus_doc::PlotFill::OutlineHatch;
                &mut c.drawn
            } else {
                &mut c.engraved
            };
            n[usize::from(note.lines)] += note.dots;
            if note.over && note.pen {
                c.over_pen = Some(note.lines);
            }
            c.over_engrave |= note.over && !note.pen;
            if !rough {
                c.touched += note.touched;
                c.single += note.single;
            } else if note.dots > 0 {
                // (Dots left out over a limit have nothing to check.)
                let u = c.unchecked.get_or_insert(Unchecked {
                    lines: true,
                    ..Unchecked::default()
                });
                // A pen may touch a dot; an engraver's hatch may miss one.
                u.pen |= pen.is_some();
                u.engraved |= !note.pen;
                u.lines &= note.lines;
            }
        }
        ctx.data_mut(|d| d.insert_temp(id, Arc::new((stamp, counts))));
        (counts, false)
    }

    fn make_halftones(
        &self,
        stamp: u64,
        preview: Vec<(RegionKey, Halftone)>,
        old: &[&Halftones],
        down: bool,
    ) -> Halftones {
        let regions = self.regions();
        let fills = self.region_fills_of_regions();
        let areas = if fills
            .iter()
            .any(|f| f.as_ref().is_some_and(|f| f.halftone.is_some()))
        {
            locus_export::halftone::painted(
                self.doc.sketcher.document(),
                regions,
                fills,
                self.knocked_out_regions(),
                &self.doc.scene.replaced,
            )
        } else {
            Vec::new()
        };
        let made: Vec<(RegionKey, Arc<RegionDots>, bool)> = areas
            .into_iter()
            .map(|a| {
                let key = self.piece_key(&regions[a.region].key);
                let (mut halftone, mut frame) = (a.halftone.clone(), a.frame);
                // While a handle or a box is dragged, what it makes.
                if let Some((_, h)) = preview.iter().find(|(k, _)| *k == key) {
                    halftone = h.clone();
                    let r = self
                        .piece_shape(&regions[a.region].key)
                        .unwrap_or(&regions[a.region]);
                    frame = locus_doc::gradient::region_frame_at(r, h.frame_angle, h.frame_flip)
                        .unwrap_or(frame);
                }
                let same = old.iter().filter_map(|o| o.by_key.get(&key)).find(|s| {
                    s.dots.halftone == halftone && s.dots.frame == frame && s.dots.area == a.area
                });
                // While a button is down, slow dots wait for its release.
                let held = || {
                    old.iter()
                        .find_map(|o| o.by_key.get(&key))
                        .filter(|s| down && s.dots.took > slow_ms())
                };
                let (dots, held) = match same {
                    Some(s) => (s.dots.clone(), false),
                    None => match held() {
                        Some(s) => (s.dots.clone(), true),
                        None => (Arc::new(RegionDots::new(a.area, halftone, frame)), false),
                    },
                };
                (key, dots, held)
            })
            .collect();
        let counts: Vec<_> = made
            .iter()
            .map(|(_, d, _)| (d.made.as_ref().ok().map(|m| m.count), d.halftone.spacing))
            .collect();
        let limit = locus_export::halftone::file_limit(&counts);
        let by_key = made
            .into_iter()
            .zip(limit)
            .map(|((key, dots, held), refused)| {
                let refused = refused
                    .map(Refused::TooMany)
                    .or_else(|| dots.made.as_ref().err().copied());
                let shown = ShownDots {
                    dots,
                    refused,
                    held,
                };
                (key, shown)
            })
            .collect();
        Halftones {
            stamp,
            preview,
            by_key,
        }
    }
}

type HoleStamp = (u64, Vec<(RegionKey, Halftone)>, Vec<RegionKey>);

type MarkStamp = (HoleStamp, Option<u64>);

/// The dots of the selected halftones that a pen draws or an engraver marks.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct MarkCounts {
    /// Dots, then lines.
    pub drawn: [usize; 2],
    pub engraved: [usize; 2],
    /// No wider than the pen: one touch each.
    pub touched: usize,
    /// No hatch line crosses them: one line each.
    pub single: usize,
    /// A plotter layer that draws outlines only.
    pub outlines: bool,
    /// Over a pen's limit, for lines (`true`) or dots.
    pub over_pen: Option<bool>,
    pub over_engrave: bool,
    /// Too many cut dots to say which are touched or single.
    pub unchecked: Option<Unchecked>,
}

/// What wasn't checked, one dot at a time.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Unchecked {
    pub pen: bool,
    pub engraved: bool,
    /// All of them lines.
    pub lines: bool,
}

impl MarkCounts {
    /// The lines said under the fields.
    pub(crate) fn said(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (n, to) in [(self.drawn, "draw"), (self.engraved, "engrave")] {
            for (n, one) in n.into_iter().zip(["dot", "line"]) {
                if n > 0 {
                    let s = if n == 1 { "" } else { "s" };
                    out.push(format!("{n} {one}{s} to {to}."));
                }
            }
        }
        if self.touched > 0 {
            out.push(format!(
                "{} no wider than the pen: drawn one pen wide, wider than shown.",
                self.touched
            ));
        }
        if self.single > 0 {
            out.push(format!("{} engraved as one line.", self.single));
        }
        if let Some(u) = self.unchecked {
            let what = if u.lines { "lines" } else { "dots" };
            let says = match (u.pen, u.engraved) {
                (true, false) => "drawn wider than shown",
                (false, _) => "engraved as one line",
                (true, true) => "drawn wider than shown or engraved as one line",
            };
            out.push(format!(
                "Too many cut {what} to check here. The Export window says how many are {says}."
            ));
        }
        out
    }

    /// The file's own warnings, for what is over a limit.
    pub(crate) fn warnings(&self) -> Vec<String> {
        let pen = self
            .over_pen
            .map(|lines| locus_export::over_words(true, if lines { "lines" } else { "dots" }));
        let engrave = self
            .over_engrave
            .then(|| locus_export::over_words(false, "dots"));
        pen.into_iter()
            .chain(engrave)
            .map(|w| {
                let mut letters = w.chars();
                let first = letters.next().map(|c| c.to_ascii_uppercase());
                format!("{}.", first.into_iter().chain(letters).collect::<String>())
            })
            .collect()
    }
}

/// The most cut dots checked one by one.
fn many_cut() -> usize {
    #[cfg(test)]
    if let Some(n) = test_hooks::MANY_CUT.get() {
        return n;
    }
    locus_export::MANY_CUT
}

/// The lines the selection's dots may take.
fn mark_budget() -> locus_export::DotBudget {
    #[cfg(test)]
    if let Some(n) = test_hooks::MARK_LIMIT.get() {
        return locus_export::DotBudget { pen: n, engrave: n };
    }
    locus_export::DotBudget::default()
}

/// The holes of the selected halftones.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct HoleCounts {
    pub holes: usize,
    pub slots: usize,
    pub small: usize,
    pub edge: usize,
    pub smaller: usize,
    /// The least and most asked to be kept by those with smaller ones.
    pub kept: Option<(f64, f64)>,
    /// Some region's layer cuts holes.
    pub cutting: bool,
    /// Some region's layer doesn't.
    pub other_layers: bool,
    /// Why a region that should be cut has no holes.
    pub refused: Option<Refused>,
}

impl HoleCounts {
    /// The lines said under the tick box.
    pub(crate) fn said(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.cutting {
            let many = |n: usize, one: &str| {
                let s = if n == 1 { "" } else { "s" };
                format!("{n} {one}{s}")
            };
            out.push(match (self.holes, self.slots) {
                (holes, 0) => format!("{} to cut.", many(holes, "hole")),
                (0, slots) => format!("{} to cut.", many(slots, "slot")),
                (holes, slots) => format!(
                    "{} and {} to cut.",
                    many(holes, "hole"),
                    many(slots, "slot")
                ),
            });
            if self.smaller > 0 {
                let kept = self.kept.into_iter().flat_map(|(a, b)| [a, b]);
                let why = locus_export::halftone::to_keep(kept);
                out.push(format!("{} cut smaller than shown, {why}.", self.smaller));
            }
            if self.small > 0 {
                out.push(format!("{} too small to cut, left out.", self.small));
            }
            if self.edge > 0 {
                out.push(format!("{} left out at the edge.", self.edge));
            }
        }
        if let Some(why) = self.refused {
            let why = why.to_string();
            let mut rest = why.chars();
            let first: String = rest.by_ref().take(1).flat_map(char::to_uppercase).collect();
            out.push(format!("{first}{}.", rest.as_str()));
        }
        if self.other_layers {
            out.push("Holes are cut only on Cut and Drag knife layers.".to_owned());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area_of(points: &[Vec2], triangles: &[[u32; 3]]) -> f64 {
        triangles
            .iter()
            .map(|[a, b, c]| {
                let (a, b, c) = (
                    points[*a as usize],
                    points[*b as usize],
                    points[*c as usize],
                );
                (b - a).cross(c - a).abs() / 2.0
            })
            .sum()
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Vec<Vec2> {
        vec![
            Vec2::new(x, y),
            Vec2::new(x + w, y),
            Vec2::new(x + w, y + h),
            Vec2::new(x, y + h),
        ]
    }

    #[test]
    fn triangles_keep_holes_open_and_follow_dents() {
        let (p, t) = triangulate(&[rect(0.0, 0.0, 4.0, 4.0)]);
        assert_eq!(t.len(), 2);
        assert!((area_of(&p, &t) - 16.0).abs() < 1e-9);
        let mut hole = rect(1.0, 1.0, 2.0, 2.0);
        hole.reverse();
        let (p, t) = triangulate(&[rect(0.0, 0.0, 4.0, 4.0), hole]);
        assert!((area_of(&p, &t) - 12.0).abs() < 1e-9);
        // An L shape isn't convex.
        let l = vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(2.0, 0.0),
            Vec2::new(2.0, 1.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(1.0, 2.0),
            Vec2::new(0.0, 2.0),
        ];
        assert!(!convex(&l));
        let (p, t) = triangulate(&[l]);
        assert!((area_of(&p, &t) - 3.0).abs() < 1e-9);
    }

    /// Every painted triangle of `colour`, on screen.
    fn painted(shape: &egui::Shape, colour: Color32, out: &mut Vec<[egui::Pos2; 3]>) {
        match shape {
            egui::Shape::Vec(all) => all.iter().for_each(|s| painted(s, colour, out)),
            egui::Shape::Mesh(m) => {
                for t in m.indices.chunks(3) {
                    let v = |i: usize| m.vertices[t[i] as usize];
                    if v(0).color == colour {
                        out.push([v(0).pos, v(1).pos, v(2).pos]);
                    }
                }
            }
            _ => {}
        }
    }

    fn holds(t: &[egui::Pos2; 3], p: egui::Pos2) -> bool {
        let side =
            |a: egui::Pos2, b: egui::Pos2| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        let s = [side(t[0], t[1]), side(t[1], t[2]), side(t[2], t[0])];
        s.iter().all(|v| *v >= -1e-3) || s.iter().all(|v| *v <= 1e-3)
    }

    /// The dots are in the frame: on the first one, after a pan and after a
    /// zoom, with a hole left clear.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_painted_frame_holds_the_dots() {
        use crate::testutil::Cleared as _;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};

        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let click = |c: &mut AppState, tool, at: [Vec2; 2]| {
            c.set_tool(tool);
            for p in at {
                c.tool_event(
                    ToolEvent::Click(Pick::free(p)),
                    None,
                    crate::settings::Units::Mm,
                );
            }
        };
        let middle = Vec2::new(20.0, 20.0);
        click(
            &mut c,
            Tool::RectCorner,
            [Vec2::ZERO, Vec2::new(40.0, 40.0)],
        );
        click(&mut c, Tool::Circle, [middle, Vec2::new(28.0, 20.0)]);
        c.set_tool(Tool::Select);
        let key = c
            .regions()
            .iter()
            .find(|r| !r.holes.is_empty())
            .map(|r| r.key.clone())
            .unwrap();
        let colour = Color32::from_rgb(200, 0, 0);
        assert!(c.apply_reporting(&locus_doc::Command::SetRegionFill {
            regions: vec![key],
            fill: Some(locus_doc::region_fill::RegionFill {
                halftone: Some(Box::default()),
                ..locus_doc::region_fill::RegionFill::colour([200, 0, 0])
            }),
        }));
        c.view.display.fills = true;
        c.view.display.profiles = false;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
        let ctx = egui::Context::default();
        let views = [
            (8.0, middle),
            (8.0, Vec2::new(32.0, 14.0)),
            (20.0, Vec2::new(8.0, 30.0)),
        ];
        for (zoom, centre) in views {
            c.view.camera.pt_per_mm = zoom;
            c.view.camera.center = centre;
            let out = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    c.draw_regions(ui.painter(), rect, false);
                })
                .cleared();
            let mut triangles = Vec::new();
            for s in &out.shapes {
                painted(&s.shape, colour, &mut triangles);
            }
            let shown = c.halftones(&ctx);
            let dots = &shown.by_key.values().next().unwrap().dots;
            let mut seen = 0;
            for d in dots.mesh(zoom).iter() {
                let at = d.bounds.min.lerp(d.bounds.max, 0.5);
                let p = c.view.camera.to_screen(at, rect);
                // Whole circles: their middles are painted.
                let size = d.bounds.max - d.bounds.min;
                if rect.contains(p) && (size.x - size.y).abs() < 1e-3 {
                    seen += 1;
                    assert!(
                        triangles.iter().any(|t| holds(t, p)),
                        "no dot at {at:?}, zoom {zoom}"
                    );
                }
            }
            assert!(seen > 20, "{seen} dots on show at zoom {zoom}");
            let hole = c.view.camera.to_screen(middle, rect);
            assert!(!triangles.iter().any(|t| holds(t, hole)), "zoom {zoom}");
        }
    }

    /// The canvas's own triangles keep upright dots apart at any angle.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn upright_dots_stay_apart_on_the_canvas() {
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};

        let from = |p: egui::Pos2, a: egui::Pos2, b: egui::Pos2| {
            let d = b - a;
            let t = ((p - a).dot(d) / d.length_sq().max(1e-12)).clamp(0.0, 1.0);
            p.distance(a + d * t)
        };
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(12.0, 12.0)] {
            c.tool_event(
                ToolEvent::Click(Pick::free(p)),
                None,
                crate::settings::Units::Mm,
            );
        }
        let key = c.regions()[0].key.clone();
        c.view.display.fills = true;
        let ctx = egui::Context::default();
        for pattern in [DotPattern::Square, DotPattern::Diamond] {
            for angle in [0.0, 15.0, 30.0, 45.0, 60.0, 75.0, 90.0] {
                assert!(c.apply_reporting(&locus_doc::Command::SetRegionFill {
                    regions: vec![key.clone()],
                    fill: Some(locus_doc::region_fill::RegionFill {
                        halftone: Some(Box::new(Halftone {
                            pattern,
                            angle,
                            tone: locus_doc::halftone::Tone::Even,
                            largest: 1.9,
                            ..Halftone::default()
                        })),
                        ..locus_doc::region_fill::RegionFill::colour([0, 0, 0])
                    }),
                }));
                let shown = c.halftones(&ctx);
                let meshes = shown.by_key.values().next().unwrap().dots.mesh(8.0);
                assert!(meshes.len() > 20, "{pattern:?} {angle}");
                let mut least = f32::MAX;
                for (i, a) in meshes.iter().enumerate() {
                    for (j, b) in meshes.iter().enumerate() {
                        let middle = |d: &DotMesh| d.bounds.min.lerp(d.bounds.max, 0.5);
                        if i == j || middle(a).distance(middle(b)) > 4.0 {
                            continue;
                        }
                        let at = |v: Vec2| egui::pos2(v.x as f32, v.y as f32);
                        for p in &a.points {
                            for t in &b.triangles {
                                let v = |k: usize| at(b.points[t[k] as usize]);
                                for k in 0..3 {
                                    least = least.min(from(at(*p), v(k), v((k + 1) % 3)));
                                }
                            }
                        }
                    }
                }
                assert!(least >= 0.1 - 1e-3, "{pattern:?} {angle}: {least}");
            }
        }
    }

    /// A stroke that splits a halftone region: the dots painted before the
    /// pause don't stay once the regions are worked out, and nothing but
    /// painting is ever given them.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn dots_of_stale_regions_do_not_outlive_the_pause() {
        use crate::testutil::Cleared as _;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};

        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::ZERO, Vec2::new(40.0, 20.0)] {
            c.tool_event(
                ToolEvent::Click(Pick::free(p)),
                None,
                crate::settings::Units::Mm,
            );
        }
        c.set_tool(Tool::Select);
        let key = c.regions()[0].key.clone();
        assert!(c.apply_reporting(&locus_doc::Command::SetRegionFill {
            regions: vec![key],
            fill: Some(locus_doc::region_fill::RegionFill {
                halftone: Some(Box::default()),
                ..locus_doc::region_fill::RegionFill::colour([0, 0, 0])
            }),
        }));
        c.view.display.fills = true;
        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
        let paint = |c: &AppState| {
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    c.draw_regions(ui.painter(), rect, false);
                })
                .cleared();
            c.doc.paint_accepts_stale_regions.set(true);
            let shown = c.halftones(&ctx);
            c.doc.paint_accepts_stale_regions.set(false);
            shown
        };
        let areas = |h: &Halftones| {
            h.by_key
                .values()
                .map(|s| s.dots.area.clone())
                .collect::<Vec<_>>()
        };
        let before = areas(&paint(&c));

        // A line across the middle, as a stroke is committed.
        let mut ends = Vec::new();
        for y in [-5.0, 25.0] {
            let pos = Vec2::new(20.0, y);
            c.apply(&locus_doc::Command::AddEntity {
                layer: locus_doc::Document::default_layer(),
                construction: false,
                style: Default::default(),
                geom: locus_doc::Geom::Point { pos },
            })
            .unwrap();
            let id = c
                .document()
                .entities()
                .iter()
                .find(|(id, _)| c.document().point_pos(*id) == Some(pos))
                .map(|(id, _)| id)
                .unwrap();
            ends.push(id);
        }
        c.apply_stroke(&locus_doc::Command::AddEntity {
            layer: locus_doc::Document::default_layer(),
            construction: false,
            style: Default::default(),
            geom: locus_doc::Geom::Line {
                start: ends[0],
                end: ends[1],
            },
        })
        .unwrap();
        assert!(c.doc.sketcher.regions_pending());
        assert_eq!(areas(&paint(&c)), before, "painting waits");

        // The pause.
        for time in [1.0, 2.0] {
            let input = egui::RawInput {
                time: Some(time),
                ..egui::RawInput::default()
            };
            let _ = ctx.run_ui(input, |ui| c.drive_regions(ui.ctx())).cleared();
        }
        assert!(!c.doc.sketcher.regions_pending());
        let fresh = areas(&c.halftones(&ctx));
        assert_ne!(fresh, before);
        assert_eq!(areas(&paint(&c)), fresh);
    }
}
