// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a layer's **Cut by** and **Knock out by** do (#597): a sentence per
//! linked layer, the cut lines and holes marked on the canvas for a moment,
//! and **See the result**, which hides the linked layers' fills (view only).

use std::sync::Arc;

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Ui, pos2, vec2};
use locus_doc::gradient::{Frame, Gradient, GradientMachine};
use locus_doc::region_fill::RegionFill;
use locus_doc::{Document, EntityId, LayerId, Operation};
use locus_geom::Vec2;
use locus_region::{Area, BoolOp, Loop, Region, boolean};

use super::regions::{FLAT_PT, Tints, outline};
use crate::state::AppState;

/// How long a link just ticked stays marked on the canvas, s.
const FLASH_S: f64 = 2.5;

/// A sentence about one link, and whether it does anything.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LinkNote {
    pub works: bool,
    pub text: String,
}

/// What a layer's links do, worked out from its regions.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct LinkFacts {
    pub cut: Vec<LinkNote>,
    pub knock: Vec<LinkNote>,
    /// The other layers' curves that divide the layer's regions.
    pub lines: Vec<Vec<Vec2>>,
    /// What is taken out of the layer's fills, and lines across it.
    pub holes: Vec<Loop>,
    pub hatch: Vec<(Vec2, Vec2)>,
}

/// View state: never part of the document.
#[derive(Debug, Default)]
pub(crate) struct LinkView {
    /// Marked on the canvas until this time (egui's, s).
    until: f64,
    layer: Option<LayerId>,
    /// See the result, of this layer.
    result: Option<LayerId>,
    facts: Option<(u64, LayerId, Arc<LinkFacts>)>,
}

fn area(r: &Region) -> Area {
    Area {
        loops: std::iter::once(&r.outer).chain(&r.holes).cloned().collect(),
    }
}

fn apart(a: &Region, b: &Region) -> bool {
    match (a.outer.bbox(), b.outer.bbox()) {
        (Some(a), Some(b)) => {
            a.max.x <= b.min.x || b.max.x <= a.min.x || a.max.y <= b.min.y || b.max.y <= a.min.y
        }
        _ => true,
    }
}

/// Why `other` can't act on `layer` at all.
fn off(doc: &Document, layer: LayerId, other: LayerId) -> Option<String> {
    [layer, other].into_iter().find_map(|id| {
        let l = doc.layer(id)?;
        (!l.visible).then(|| format!("No effect: {} is hidden.", l.name))
    })
}

/// What `layer`'s links do to its regions, as they are now.
pub(crate) fn facts(
    doc: &Document,
    regions: &[Region],
    fills: &[Option<RegionFill>],
    layer: LayerId,
) -> LinkFacts {
    let mut out = LinkFacts::default();
    let Some(l) = doc.layer(layer) else {
        return out;
    };
    let name = |id: LayerId| doc.layer(id).map_or_else(String::new, |l| l.name.clone());
    let painted = |i: usize| {
        fills
            .get(i)
            .and_then(Option::as_ref)
            .is_some_and(|f| f.painted().is_some())
    };
    let layers: Vec<Option<LayerId>> = regions
        .iter()
        .map(|r| locus_doc::regions::layer_of(doc, r))
        .collect();
    let of = |id: LayerId| {
        layers
            .iter()
            .enumerate()
            .filter(move |(_, l)| **l == Some(id))
            .map(|(i, _)| i)
    };
    // Cut by: edges of this layer's regions on another layer's curves. An
    // edge between two pieces is found twice.
    let mut seen = std::collections::BTreeSet::new();
    let mut lined: std::collections::BTreeSet<LayerId> = std::collections::BTreeSet::new();
    for i in of(layer) {
        let r = &regions[i];
        for e in std::iter::once(&r.outer)
            .chain(&r.holes)
            .flat_map(|l| &l.edges)
        {
            let Some(from) = doc.entity(EntityId::new(e.source)).map(|e| e.layer) else {
                continue;
            };
            if from == layer {
                continue;
            }
            lined.insert(from);
            let m = e.seg.at(0.5);
            #[allow(clippy::cast_possible_truncation)]
            let at = ((m.x * 1e4).round() as i64, (m.y * 1e4).round() as i64);
            if seen.insert((e.source, at)) {
                out.lines
                    .push((0..=16).map(|k| e.seg.at(f64::from(k) / 16.0)).collect());
            }
        }
    }
    let (all, me) = (doc.layers_interact(), &l.name);
    if all {
        let names: Vec<String> = lined.iter().map(|o| name(*o)).collect();
        out.cut.push(if names.is_empty() {
            LinkNote {
                works: false,
                text: format!("No effect: no other layer's shape crosses {me}'s regions."),
            }
        } else {
            LinkNote {
                works: true,
                text: format!(
                    "All layers interact: the outlines of {} split {me}'s regions. Click each piece to fill it.",
                    names.join(", ")
                ),
            }
        });
    } else {
        for o in &l.regions.cut_by {
            let other = name(*o);
            let text = if lined.contains(o) {
                format!("{other}'s outlines split {me}'s regions: click each piece to fill it.")
            } else if let Some(why) = off(doc, layer, *o) {
                why
            } else {
                format!("No effect: no shape on {other} crosses {me}'s regions.")
            };
            out.cut.push(LinkNote {
                works: lined.contains(o),
                text,
            });
        }
    }
    // Knock out by: what each takes out of this layer's fills.
    let engrave = matches!(l.operation, Operation::Engrave(_));
    let order = doc.layer_order();
    let rank = |id: LayerId| order.iter().position(|o| *o == id);
    for o in &l.regions.knockout_by {
        let other = name(*o);
        let (mut overlaps, mut holes, mut covered) = (false, Vec::new(), false);
        for i in of(layer) {
            for k in of(*o) {
                if apart(&regions[i], &regions[k]) {
                    continue;
                }
                let both = boolean(&area(&regions[i]), &area(&regions[k]), BoolOp::Intersect);
                if both.loops.is_empty() {
                    continue;
                }
                overlaps = true;
                if painted(i) || engrave {
                    covered |= painted(k);
                    holes.push(both);
                }
            }
        }
        let what = if engrave { "engraving" } else { "fill" };
        let text = if !holes.is_empty() {
            let mut t = format!("{other}'s shapes are removed from {me}'s {what}.");
            if covered && !engrave {
                t += &if rank(*o) > rank(layer) {
                    format!(
                        " {other}'s own fill covers the hole: hide {other}, or turn on See the result."
                    )
                } else {
                    format!(" {other}'s own fill shows through the hole.")
                };
            }
            t
        } else if let Some(why) = off(doc, layer, *o) {
            why
        } else if overlaps {
            format!("No effect: the part of {me} under {other} has no fill to take away.")
        } else if of(*o).next().is_none() {
            format!("No effect: {other} has no closed shape.")
        } else {
            format!("No effect: no shape on {other} overlaps {me}'s shapes.")
        };
        out.knock.push(LinkNote {
            works: !holes.is_empty(),
            text,
        });
        for h in holes {
            out.hatch.extend(stripes(&h));
            out.holes.extend(h.loops);
        }
    }
    out
}

/// Lines across `a`, about 12 of them.
fn stripes(a: &Area) -> Vec<(Vec2, Vec2)> {
    let Some(b) = a
        .loops
        .iter()
        .filter_map(Loop::bbox)
        .reduce(locus_geom::Aabb::union)
    else {
        return Vec::new();
    };
    let spacing = ((b.max - b.min).length() / 14.0).max(0.1);
    let mut g = Gradient::linear_from([0, 0, 0]);
    for s in &mut g.stops {
        s.colour = [0, 0, 0];
    }
    g.machine = GradientMachine::Hatch {
        min_spacing: spacing,
        max_spacing: spacing,
        angle: 45.0,
    };
    let Some(frame) = Frame::fit(&[b.min, b.max], 0.0, false) else {
        return Vec::new();
    };
    // About 14 lines across: never near the limit, so none is no lines.
    locus_export::gradient_hatch::hatch(a.clone(), &g, &frame, 1.0)
        .unwrap_or_default()
        .iter()
        .map(|p| (p.start(), p.end()))
        .collect()
}

impl AppState {
    /// [`facts`] of `layer`, kept until the document changes.
    pub(crate) fn link_facts(&mut self, layer: LayerId) -> Arc<LinkFacts> {
        let stamp = self.doc.scene_stamp;
        if let Some((s, l, f)) = &self.view.links.facts
            && (*s, *l) == (stamp, layer)
        {
            return f.clone();
        }
        let sk = &self.doc.sketcher;
        let f = Arc::new(facts(sk.document(), sk.regions(), sk.region_fills(), layer));
        self.view.links.facts = Some((stamp, layer, f.clone()));
        f
    }

    /// Mark what `layer`'s links do on the canvas: for a moment when one was
    /// just ticked, else while the row is hovered.
    pub(crate) fn mark_links(&mut self, ui: &Ui, layer: LayerId, ticked: bool) {
        let now = ui.input(|i| i.time);
        let v = &mut self.view.links;
        if v.layer != Some(layer) {
            v.until = 0.0;
        }
        v.layer = Some(layer);
        v.until = v.until.max(now + if ticked { FLASH_S } else { 0.3 });
        ui.ctx().request_repaint();
    }

    /// Is See the result on for `layer`?
    pub(crate) fn see_result(&self, layer: LayerId) -> bool {
        self.view.links.result == Some(layer)
    }

    pub(crate) fn set_see_result(&mut self, layer: LayerId, on: bool) {
        self.view.links.result = on.then_some(layer);
    }

    /// The layer whose result is shown, while it is the Browser's pick.
    pub(crate) fn seen_result(&self) -> Option<LayerId> {
        self.view
            .links
            .result
            .filter(|l| self.view.browser_layer == Some(*l))
    }

    /// The layers whose fills See the result hides: the linked ones, while
    /// the layer is the Browser's pick.
    pub(crate) fn hidden_fills(&self) -> Vec<LayerId> {
        let Some(id) = self.seen_result() else {
            return Vec::new();
        };
        let doc = self.doc.sketcher.document();
        let Some(l) = doc.layer(id) else {
            return Vec::new();
        };
        let mut v = doc.cutters(id);
        v.extend(&l.regions.knockout_by);
        v
    }

    /// The cut lines and holes, while they are marked.
    pub(crate) fn draw_links(&self, painter: &Painter, rect: Rect, dark: bool) {
        let v = &self.view.links;
        let now = painter.ctx().input(|i| i.time);
        let Some((stamp, layer, f)) = &v.facts else {
            return;
        };
        if now >= v.until || v.layer != Some(*layer) || *stamp != self.doc.scene_stamp {
            return;
        }
        painter
            .ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(v.until - now));
        let t = Tints::themed(painter.ctx(), dark);
        let view = &self.view.camera;
        for (a, b) in &f.hatch {
            painter.line_segment(
                [view.to_screen(*a, rect), view.to_screen(*b, rect)],
                Stroke::new(1.5, t.tool),
            );
        }
        outline(painter, view, rect, &f.holes, Stroke::new(3.0, t.tool));
        for l in &f.lines {
            let pts: Vec<Pos2> = l.iter().map(|p| view.to_screen(*p, rect)).collect();
            painter.extend(Shape::dashed_line(
                &pts,
                Stroke::new(3.0, t.target),
                8.0 + FLAT_PT as f32,
                5.0,
            ));
        }
    }

    /// The sentences under Cut by or Knock out by.
    pub(crate) fn link_notes(ui: &mut Ui, notes: &[LinkNote]) {
        for n in notes {
            let text = egui::RichText::new(&n.text);
            let text = if n.works {
                text.weak()
            } else {
                text.color(ui.visuals().warn_fg_color)
            };
            crate::views::gradient_ui::wrapped(ui, text);
        }
    }
}

/// The tooltip's little picture: two overlapping squares, before and after.
pub(crate) fn picture(ui: &mut Ui, knock: bool) {
    let (r, _) = ui.allocate_exact_size(vec2(150.0, 60.0), egui::Sense::hover());
    let p = ui.painter();
    let ink = ui.visuals().text_color();
    let line = Stroke::new(1.5, ink);
    let (blue, other) = (
        Color32::from_rgb(90, 140, 220),
        Color32::from_rgb(230, 150, 60),
    );
    for (x, after) in [(4.0, false), (90.0, true)] {
        let at = |dx: f32, dy: f32| pos2(r.left() + x + dx, r.top() + 4.0 + dy);
        let a = Rect::from_min_max(at(0.0, 0.0), at(34.0, 34.0));
        let b = Rect::from_min_max(at(18.0, 18.0), at(52.0, 52.0));
        p.rect_filled(a, 0.0, blue);
        if after {
            let both = a.intersect(b);
            p.rect_filled(
                both,
                0.0,
                if knock {
                    ui.visuals().window_fill
                } else {
                    other
                },
            );
        }
        p.rect_stroke(a, 0.0, line, egui::StrokeKind::Middle);
        p.rect_stroke(b, 0.0, line, egui::StrokeKind::Middle);
    }
    p.text(
        pos2(r.left() + 72.0, r.center().y),
        egui::Align2::CENTER_CENTER,
        "→",
        egui::FontId::proportional(16.0),
        ink,
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::settings::Units;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};
    use locus_doc::{Command, RegionLinks};

    const L1: LayerId = Document::default_layer();

    fn rect(c: &mut AppState, lo: (f64, f64), hi: (f64, f64)) {
        c.set_tool(Tool::RectCorner);
        for p in [Vec2::new(lo.0, lo.1), Vec2::new(hi.0, hi.1)] {
            c.tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        c.set_tool(Tool::Select);
    }

    /// Layer 1 with a square, and Two over it with one at `at`.
    fn app(at: f64) -> (AppState, LayerId) {
        let mut c = AppState::default();
        c.load(Document::new());
        rect(&mut c, (0.0, 0.0), (20.0, 20.0));
        assert!(c.apply_reporting(&Command::AddLayer {
            name: "Two".to_owned(),
            colour: [0, 0, 0],
            operation: Operation::Draw,
        }));
        let doc = c.doc.sketcher.document();
        let l2 = *doc.layers().keys().find(|l| **l != L1).unwrap();
        let mut ids = Vec::new();
        for (x, y) in [(0.0, 0.0), (20.0, 0.0), (20.0, 20.0), (0.0, 20.0)] {
            let pos = Vec2::new(at + x, at + y);
            let made = c.doc.sketcher.apply(&Command::AddEntity {
                layer: l2,
                construction: false,
                style: Default::default(),
                geom: locus_doc::Geom::Point { pos },
            });
            ids.push(made.unwrap().entities[0]);
        }
        for i in 0..4 {
            c.doc
                .sketcher
                .apply(&Command::AddEntity {
                    layer: l2,
                    construction: false,
                    style: Default::default(),
                    geom: locus_doc::Geom::Line {
                        start: ids[i],
                        end: ids[(i + 1) % 4],
                    },
                })
                .unwrap();
        }
        (c, l2)
    }

    fn fill(c: &mut AppState, layer: LayerId) {
        let doc = c.doc.sketcher.document();
        let regions = c
            .regions()
            .iter()
            .filter(|r| locus_doc::regions::layer_of(doc, r) == Some(layer))
            .map(|r| r.key.clone())
            .collect();
        assert!(c.apply_reporting(&Command::SetRegionFill {
            regions,
            fill: Some(RegionFill::colour([10, 20, 30])),
        }));
    }

    fn link(c: &mut AppState, cut: &[LayerId], knock: &[LayerId]) {
        assert!(c.apply_reporting(&Command::SetLayerRegions {
            id: L1,
            links: RegionLinks {
                cut_by: cut.to_vec(),
                knockout_by: knock.to_vec(),
            },
        }));
    }

    /// #597: both filled: the pieces and the hole are there, and it says
    /// what covers the hole.
    #[test]
    fn both_filled_is_explained_and_marked() {
        let (mut c, l2) = app(10.0);
        fill(&mut c, L1);
        fill(&mut c, l2);
        link(&mut c, &[l2], &[l2]);
        let f = c.link_facts(L1);
        assert!(f.cut[0].works && f.knock[0].works, "{f:?}");
        assert!(f.cut[0].text.starts_with("Two's outlines split"));
        assert!(f.knock[0].text.contains("covers the hole"));
        assert_eq!(f.lines.len(), 2, "the two edges inside");
        let hole: f64 = f.holes.iter().map(Loop::area).sum();
        assert!((hole - 100.0).abs() < 1e-6);
        assert!(f.hatch.len() > 5);
    }

    #[test]
    fn a_link_without_effect_says_why() {
        // Knocked out, but nothing filled.
        let (mut c, l2) = app(10.0);
        link(&mut c, &[], &[l2]);
        let f = c.link_facts(L1);
        assert!(!f.knock[0].works && f.knock[0].text.contains("no fill"));
        // One filled: a hole, and nothing covers it.
        fill(&mut c, L1);
        let f = c.link_facts(L1);
        assert!(f.knock[0].works && !f.knock[0].text.contains("covers"));
        // Apart.
        let (mut c, l2) = app(100.0);
        fill(&mut c, L1);
        link(&mut c, &[l2], &[l2]);
        let f = c.link_facts(L1);
        assert!(f.cut[0].text.contains("crosses") && !f.cut[0].works);
        assert!(f.knock[0].text.contains("overlaps") && !f.knock[0].works);
        // Hidden.
        let (mut c, l2) = app(10.0);
        fill(&mut c, L1);
        link(&mut c, &[l2], &[l2]);
        assert!(c.apply_reporting(&Command::SetLayerProps {
            id: l2,
            props: locus_doc::LayerProps {
                visible: Some(false),
                ..Default::default()
            },
        }));
        let f = c.link_facts(L1);
        for n in [&f.cut[0], &f.knock[0]] {
            assert!(!n.works && n.text.contains("Two is hidden"), "{n:?}");
        }
    }

    /// See the result hides the linked layers' fills on the canvas only, and
    /// ends with the Browser's pick; the marks go after a moment.
    #[test]
    fn see_the_result_and_the_marks_are_view_only() {
        let (mut c, l2) = app(10.0);
        fill(&mut c, L1);
        fill(&mut c, l2);
        link(&mut c, &[], &[l2]);
        c.view.display.fills = true;
        let before = c.doc.sketcher.document().clone();
        let draw = |c: &mut AppState, mark: bool, time: f64, ctx: &egui::Context| {
            let r = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 300.0));
            let input = egui::RawInput {
                screen_rect: Some(r),
                time: Some(time),
                ..Default::default()
            };
            let out = ctx
                .run_ui(input, |ui| {
                    if mark {
                        c.link_facts(L1);
                        c.mark_links(ui, L1, true);
                    }
                    c.draw_regions(ui.painter(), r, false);
                })
                .cleared();
            let meshes = out
                .shapes
                .iter()
                .filter(|s| matches!(s.shape, Shape::Mesh(_)))
                .count();
            let lines = out
                .shapes
                .iter()
                .filter(|s| matches!(s.shape, Shape::LineSegment { .. }))
                .count();
            (meshes, lines)
        };
        let ctx = egui::Context::default();
        let (both, _) = draw(&mut c, false, 1.0, &ctx);
        c.view.browser_layer = Some(L1);
        c.set_see_result(L1, true);
        let (one, _) = draw(&mut c, false, 1.1, &ctx);
        assert!(one < both, "{one} of {both}");
        c.view.browser_layer = None;
        assert_eq!(draw(&mut c, false, 1.2, &ctx).0, both);
        let (_, marked) = draw(&mut c, true, 2.0, &ctx);
        assert!(marked > 5);
        assert_eq!(draw(&mut c, false, 2.0 + FLASH_S + 0.1, &ctx).1, 0);
        assert_eq!(c.doc.sketcher.document(), &before);
    }
}
