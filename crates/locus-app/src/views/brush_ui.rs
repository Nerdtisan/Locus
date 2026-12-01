// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Style section's **Brush** row (#430, M6 design §3): pick one of the
//! document's brushes, make a calligraphic nib, and edit the nib the
//! selection is drawn with. Every change is one command (SPEC §11).

use crate::state::AppState;
use crate::views::style::Shared;
use egui::{Pos2, Sense, Stroke, Ui, vec2};
use locus_doc::{
    ArtColour, ArtFit, Brush, BrushId, BrushKind, BrushUse, Command, Document, EntityId,
    StylePatch, Variation,
};
use locus_stroke::{MAX_BRUSH_SCALE, MAX_NIB_SIZE, MIN_BRUSH_SCALE, MIN_NIB_SIZE};

/// What the Brush row asks for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ask {
    /// Draw with this, or with the plain stroke.
    Use(Option<BrushUse>),
    /// Make a calligraphic nib and draw with it.
    New,
    /// Change a brush for every object drawn with it.
    Edit(BrushId, Brush),
}

/// A new nib's size for strokes `width` mm wide: twice that, so the thick
/// parts are clearly wider than the plain stroke was and the thin ones
/// clearly thinner, and never too fine to see (owner test, #430).
fn nib_size(width: f64) -> f64 {
    (2.0 * width).clamp(2.0, MAX_NIB_SIZE)
}

/// A new nib for strokes `width` mm wide: 45°, a fifth as thick as it is
/// wide.
pub(crate) fn new_nib(doc: &Document, width: f64) -> Brush {
    let name = (1..)
        .map(|i| format!("Nib {i}"))
        .find(|name| doc.brushes().values().all(|b| b.name != *name));
    Brush {
        name: name.unwrap_or_default(),
        uid: 0,
        kind: BrushKind::Calligraphic {
            angle: core::f64::consts::FRAC_PI_4,
            roundness: 0.2,
            size: nib_size(width),
            variation: Variation::Fixed,
        },
    }
}

/// A number committed when it is let go or typed: one undo step (#560).
fn typed(
    ui: &mut Ui,
    salt: &str,
    v: &mut f64,
    speed: f64,
    range: core::ops::RangeInclusive<f64>,
    suffix: &str,
    tip: &str,
) -> bool {
    let (r, edit) = crate::theme::number(ui, salt, *v, true, |f| {
        f.speed(speed).range(range).max_decimals(3).suffix(suffix)
    });
    r.on_hover_text(tip);
    match edit {
        Some(crate::theme::Edit::Done(x)) if x != *v => {
            *v = x;
            true
        }
        _ => false,
    }
}

/// The nib, drawn at its angle in a small box.
pub(crate) fn preview(ui: &mut Ui, angle: f64, roundness: f64) {
    let (r, resp) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 3.0, ui.visuals().extreme_bg_color);
    let (s, c) = angle.sin_cos();
    let a = f64::from(r.width()) * 0.42;
    let b = (a * roundness).max(0.75);
    let pts: Vec<Pos2> = (0..48)
        .map(|i| {
            let (sp, cp) = (f64::from(i) * core::f64::consts::TAU / 48.0).sin_cos();
            let (x, y) = (a * cp, b * sp);
            // Screen y runs down.
            #[allow(clippy::cast_possible_truncation)]
            let d = vec2((x * c - y * s) as f32, -(x * s + y * c) as f32);
            r.center() + d
        })
        .collect();
    p.add(egui::Shape::convex_polygon(
        pts,
        ui.visuals().strong_text_color(),
        Stroke::NONE,
    ));
    resp.on_hover_text("The nib: it keeps this angle all along the path");
}

/// The fields of a brush; the edited definition when one changed.
pub(crate) fn fields(ui: &mut Ui, brush: &Brush) -> Option<Brush> {
    match brush.kind {
        BrushKind::Calligraphic { .. } => nib_fields(ui, brush),
        BrushKind::Art { .. } => art_fields(ui, brush),
    }
}

/// The fields of an art brush (#431).
fn art_fields(ui: &mut Ui, brush: &Brush) -> Option<Brush> {
    let mut kind = brush.kind.clone();
    let BrushKind::Art {
        art,
        fit,
        start_len,
        end_len,
        colour,
    } = &mut kind
    else {
        return None;
    };
    let mut changed = false;
    egui::Grid::new("art-fields").num_columns(2).show(ui, |ui| {
        ui.weak("Fit");
        ui.horizontal(|ui| {
            for (v, label, tip) in [
                (
                    ArtFit::Stretch,
                    "Stretch",
                    "Stretched to the path's length, at the artwork's own height",
                ),
                (
                    ArtFit::Proportional,
                    "Proportional",
                    "Scaled to the path's length, height and all",
                ),
            ] {
                if ui
                    .selectable_label(*fit == v, label)
                    .on_hover_text(tip)
                    .clicked()
                    && *fit != v
                {
                    *fit = v;
                    changed = true;
                }
            }
        });
        ui.end_row();
        if *fit == ArtFit::Stretch {
            ui.weak("Keep start");
            let most = 0.0..=art.length;
            let tip = "This much of the artwork's start isn't stretched (an arrow's tail)";
            changed |= typed(ui, "art-start", start_len, 0.05, most.clone(), " mm", tip);
            ui.end_row();
            ui.weak("Keep end");
            let tip = "This much of the artwork's end isn't stretched (an arrow's head)";
            changed |= typed(ui, "art-end", end_len, 0.05, most, " mm", tip);
            ui.end_row();
        }
        ui.weak("Colours");
        changed |= colour_row(ui, colour);
        ui.end_row();
    });
    changed.then(|| Brush {
        kind,
        ..brush.clone()
    })
}

/// The artwork's own colours, or the stroke's.
fn colour_row(ui: &mut Ui, colour: &mut ArtColour) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        for (v, label, tip) in [
            (
                ArtColour::Keep,
                "Artwork's own",
                "Painted in the colours it was drawn in",
            ),
            (
                ArtColour::Tint,
                "Stroke colour",
                "Painted in each object's stroke colour",
            ),
        ] {
            if ui
                .selectable_label(*colour == v, label)
                .on_hover_text(tip)
                .clicked()
                && *colour != v
            {
                *colour = v;
                changed = true;
            }
        }
    });
    changed
}

/// A brush's picture along an S-curve, or a nib's shape, `size` large.
pub(crate) fn picture(ui: &mut Ui, brush: &Brush, size: egui::Vec2) {
    if let BrushKind::Calligraphic {
        angle, roundness, ..
    } = brush.kind
    {
        preview(ui, angle, roundness);
        return;
    }
    let (r, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, 3.0, ui.visuals().extreme_bg_color);
    // Meshed once and kept until the brush changes.
    type Kept = std::sync::Arc<(Brush, Vec<[locus_geom::Vec2; 3]>)>;
    let key = resp.id.with("brush-picture");
    let kept = ui
        .data(|d| d.get_temp::<Kept>(key))
        .filter(|k| k.0 == *brush)
        .unwrap_or_else(|| std::sync::Arc::new((brush.clone(), sample(brush))));
    ui.data_mut(|d| d.insert_temp(key, kept.clone()));
    let pts = || kept.1.iter().flatten();
    let Some(b) = pts()
        .map(|p| locus_geom::Aabb::from_points(*p, *p))
        .reduce(locus_geom::Aabb::union)
    else {
        return;
    };
    let room = r.shrink(4.0);
    let k = (f64::from(room.width()) / b.width().max(1e-9))
        .min(f64::from(room.height()) / b.height().max(1e-9));
    let mid = b.min.lerp(b.max, 0.5);
    let mut mesh = egui::Mesh::default();
    for t in &kept.1 {
        let Ok(i) = u32::try_from(mesh.vertices.len()) else {
            break;
        };
        for q in t {
            #[allow(clippy::cast_possible_truncation)]
            let d = vec2(((q.x - mid.x) * k) as f32, -((q.y - mid.y) * k) as f32);
            mesh.colored_vertex(r.center() + d, ui.visuals().strong_text_color());
        }
        mesh.add_triangle(i, i + 1, i + 2);
    }
    p.add(mesh);
    resp.on_hover_text("How it looks along a curve");
}

/// The brush along an S-curve about as long as suits its artwork.
fn sample(brush: &Brush) -> Vec<[locus_geom::Vec2; 3]> {
    use locus_geom::Vec2;
    let len = match &brush.kind {
        BrushKind::Calligraphic { size, .. } => size * 10.0,
        BrushKind::Art { art, .. } => art.length * 1.2,
    };
    // Two arcs of 100°, one each way.
    let sweep = 100f64.to_radians();
    let radius = len * 0.5 / sweep;
    let first = locus_region::Seg::Arc {
        center: Vec2::ZERO,
        radius,
        start: core::f64::consts::FRAC_PI_2 + sweep * 0.5,
        sweep: -sweep,
    };
    let join = first.end();
    let out = join * (1.0 / radius);
    let second = locus_region::Seg::Arc {
        center: join + out * radius,
        radius,
        start: (-out).angle(),
        sweep,
    };
    let chain = locus_stroke::Chain {
        segs: vec![first, second],
        closed: false,
    };
    let mut u = BrushUse::new(0);
    u.resolved = Some(std::sync::Arc::new(brush.clone()));
    let style = locus_doc::LineStyle {
        brush: Some(u),
        ..locus_doc::LineStyle::default()
    };
    let mut tris = Vec::new();
    let limits = locus_stroke::Limits {
        triangles: 40_000,
        ..locus_stroke::Limits::default()
    };
    if locus_stroke::mesh(&chain, 1.0, &style, len / 400.0, &limits, &mut tris).is_err() {
        tris.clear();
    }
    tris
}

/// The fields of a calligraphic brush.
fn nib_fields(ui: &mut Ui, brush: &Brush) -> Option<Brush> {
    let BrushKind::Calligraphic {
        angle,
        roundness,
        size,
        variation,
    } = brush.kind
    else {
        return None;
    };
    let (mut deg, mut pc) = (angle.to_degrees(), roundness * 100.0);
    let (mut mm, mut var) = (size, variation);
    let mut changed = false;
    ui.horizontal(|ui| {
        preview(ui, angle, roundness);
        egui::Grid::new("nib-fields").num_columns(2).show(ui, |ui| {
            ui.weak("Angle");
            let tip = "The nib's angle on the page";
            changed |= typed(ui, "angle", &mut deg, 0.5, -720.0..=720.0, "°", tip);
            ui.end_row();
            ui.weak("Roundness");
            let tip = "0 % is a flat nib, 100 % a round one";
            changed |= typed(ui, "round", &mut pc, 0.5, 0.0..=100.0, " %", tip);
            ui.end_row();
            ui.weak("Size");
            let size = MIN_NIB_SIZE..=MAX_NIB_SIZE;
            changed |= typed(ui, "size", &mut mm, 0.05, size, " mm", "The nib's width");
            ui.end_row();
            ui.weak("Variation");
            ui.horizontal(|ui| {
                let mut on = matches!(var, Variation::Random { .. });
                if crate::theme::checkbox(ui, &mut on, "Random")
                    .on_hover_text("Each object gets its own size, from its seed")
                    .changed()
                {
                    var = if on {
                        Variation::Random { amount: 0.3 }
                    } else {
                        Variation::Fixed
                    };
                    changed = true;
                }
                if let Variation::Random { amount } = &mut var {
                    let mut p = *amount * 100.0;
                    let tip = "How far the size may vary";
                    if typed(ui, "vary", &mut p, 0.5, 0.0..=100.0, " %", tip) {
                        *amount = (p / 100.0).clamp(0.0, 1.0);
                        changed = true;
                    }
                }
            });
            ui.end_row();
        });
    });
    changed.then(|| Brush {
        kind: BrushKind::Calligraphic {
            angle: deg.to_radians(),
            roundness: (pc / 100.0).clamp(0.0, 1.0),
            size: mm,
            variation: var,
        },
        ..brush.clone()
    })
}

/// The Brush row for the selection (or the current style).
pub(crate) fn row(ui: &mut Ui, doc: &Document, shared: &Shared) -> Option<Ask> {
    let mut ask = None;
    let current = shared.brush.clone().flatten();
    let name = match (&shared.brush, &current) {
        (None, _) => "—",
        (Some(_), None) => "None",
        (_, Some(u)) => doc
            .brush(BrushId::new(u.brush))
            .map_or("Missing brush", |b| b.name.as_str()),
    };
    ui.horizontal(|ui| {
        ui.label("Brush");
        egui::ComboBox::from_id_salt("style-brush")
            .selected_text(name)
            .show_ui(ui, |ui| {
                let none = shared.brush == Some(None);
                if ui.selectable_label(none, "None").clicked() && !none {
                    ask = Some(Ask::Use(None));
                }
                for (id, b) in doc.brushes() {
                    let on = current.as_ref().is_some_and(|u| u.brush == id.get());
                    if ui.selectable_label(on, &b.name).clicked() && !on {
                        ask = Some(Ask::Use(Some(BrushUse::new(id.get()))));
                    }
                }
                ui.separator();
                if ui.selectable_label(false, "New calligraphic nib").clicked() {
                    ask = Some(Ask::New);
                }
            });
    });
    let Some(u) = current else {
        return ask;
    };
    let Some(brush) = doc.brush(BrushId::new(u.brush)) else {
        return ask;
    };
    ui.horizontal(|ui| {
        let mut pc = u.scale * 100.0;
        ui.weak("Scale");
        let range = MIN_BRUSH_SCALE * 100.0..=MAX_BRUSH_SCALE * 100.0;
        if typed(
            ui,
            "scale",
            &mut pc,
            0.5,
            range,
            " %",
            "For these objects only",
        ) {
            ask = Some(Ask::Use(Some(BrushUse {
                scale: pc / 100.0,
                ..u.clone()
            })));
        }
        let random = matches!(
            brush.kind,
            BrushKind::Calligraphic {
                variation: Variation::Random { .. },
                ..
            }
        );
        if random
            && ui
                .button("Reseed")
                .on_hover_text("Another random size")
                .clicked()
        {
            ask = Some(Ask::Use(Some(BrushUse {
                seed: u.seed.wrapping_add(1),
                ..u.clone()
            })));
        }
    });
    if !matches!(brush.kind, BrushKind::Calligraphic { .. }) {
        ui.horizontal(|ui| {
            let mut next = u.clone();
            let along = crate::theme::checkbox(ui, &mut next.flip_along, "Flip along")
                .on_hover_text("The artwork runs the other way along the path")
                .changed();
            let across = crate::theme::checkbox(ui, &mut next.flip_across, "Flip across")
                .on_hover_text("The artwork is mirrored to the other side of the path")
                .changed();
            if along || across {
                ask = Some(Ask::Use(Some(next)));
            }
        });
    }
    if let Some(b) = fields(ui, brush) {
        ask = Some(Ask::Edit(BrushId::new(u.brush), b));
    }
    let n = doc.brush_users(BrushId::new(u.brush)).len();
    if n > 1 {
        ui.weak(format!(
            "Editing the brush changes all {n} objects drawn with it."
        ));
    }
    ask
}

impl AppState {
    /// Run what the Brush row asked for, on `ids` (none: the current style).
    pub(crate) fn brush_ask(&mut self, ids: &[EntityId], ask: Ask) {
        match ask {
            Ask::Use(u) if ids.is_empty() => self.doc.current_style.line.brush = u,
            Ask::Use(u) => {
                self.apply_reporting(&Command::SetStyle {
                    entities: ids.to_vec(),
                    patch: StylePatch {
                        brush: Some(u),
                        ..StylePatch::default()
                    },
                });
            }
            Ask::New => {
                let nib = new_nib(self.document(), self.stroke_width_of(ids));
                self.add_brush(nib, ids);
            }
            Ask::Edit(id, brush) => {
                self.apply_reporting(&Command::EditBrush { id, brush });
            }
        }
    }

    /// The widest stroke of `ids` (none: the current style's).
    pub(crate) fn stroke_width_of(&self, ids: &[EntityId]) -> f64 {
        ids.iter()
            .filter_map(|id| self.document().entity(*id).map(|e| e.style.width))
            .fold(None, |m: Option<f64>, w| Some(m.map_or(w, |m| m.max(w))))
            .unwrap_or(self.doc.current_style.width)
    }

    /// The style new geometry is drawn with: the current style, without a
    /// brush the document no longer has (an undone **New**).
    pub(crate) fn drawing_style(&self) -> locus_doc::Style {
        let mut s = self.doc.current_style.clone();
        let gone = s
            .line
            .brush
            .as_ref()
            .is_some_and(|u| self.document().brush(BrushId::new(u.brush)).is_none());
        if gone {
            s.line.brush = None;
        }
        s
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// #430: a nib is made and applied in one step; the current style never
    /// names a brush that is gone.
    #[test]
    fn new_applies_in_one_step_and_the_current_style_stays_valid() {
        let mut app = AppState::default();
        app.brush_ask(&[], Ask::New);
        let id = *app.document().brushes().keys().next().unwrap();
        assert_eq!(
            app.drawing_style().line.brush,
            Some(BrushUse::new(id.get()))
        );
        app.undo();
        assert!(app.document().brushes().is_empty());
        assert_eq!(app.drawing_style().line.brush, None);
    }

    /// Editing the nib is one undo step for every object.
    #[test]
    fn edits_go_through_one_command() {
        let mut app = AppState::default();
        app.brush_ask(&[], Ask::New);
        let id = *app.document().brushes().keys().next().unwrap();
        let mut b = app.document().brush(id).unwrap().clone();
        b.name = "Wide".to_owned();
        app.brush_ask(&[], Ask::Edit(id, b));
        assert_eq!(app.document().brush(id).unwrap().name, "Wide");
        assert_eq!(new_nib(app.document(), 0.4).name, "Nib 1");
        app.undo();
        assert_eq!(app.document().brush(id).unwrap().name, "Nib 1");
        assert_eq!(new_nib(app.document(), 0.4).name, "Nib 2");
    }

    /// #430 (owner test): a new nib starts from the object's stroke, so a
    /// brush never makes it thinner all along.
    #[test]
    fn a_new_nib_is_wider_than_the_stroke_it_replaces() {
        assert_eq!(nib_size(0.4), 2.0);
        assert_eq!(nib_size(3.57), 7.14);
        assert_eq!(nib_size(1000.0), MAX_NIB_SIZE);
        let mut app = AppState::default();
        app.doc.current_style.width = 3.0;
        app.brush_ask(&[], Ask::New);
        let b = app.document().brushes().values().next().unwrap();
        assert!(matches!(b.kind, BrushKind::Calligraphic { size, .. } if size == 6.0));
    }
}
