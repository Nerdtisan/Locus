// SPDX-License-Identifier: AGPL-3.0-or-later
//! The Style section's **Brush** row (#430, M6 design §3): pick one of the
//! document's brushes, make a calligraphic nib, and edit the nib the
//! selection is drawn with. Every change is one command (SPEC §11).

use crate::state::AppState;
use crate::theme::LengthField as _;
use crate::views::canvas::SizeTarget;
use crate::views::style::Shared;
use egui::{Pos2, Sense, Stroke, Ui, vec2};
use locus_doc::{
    ArtColour, ArtFit, Artwork, Brush, BrushId, BrushKind, BrushUse, Command, Document, EntityId,
    PatternFit, Span, StylePatch, Variation,
};
use locus_stroke::{
    BrushTweaks, ColourJitter, JitterEach, ListColour, ListOrder, MAX_BRUSH_SCALE,
    MAX_COLOURS_LIMIT, MAX_JITTER_HUE, MAX_LIST_COLOURS, MAX_LIST_WEIGHT, MAX_NIB_SIZE,
    MAX_PATTERN_SPACING, MAX_SCATTER_OFFSET, MAX_SCATTER_SIZE, MIN_BRUSH_SCALE, MIN_NIB_SIZE,
    MIN_SCATTER_SIZE, MIN_SCATTER_SPACING, ScatterSide,
};

/// What the Brush row asks for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ask {
    /// Draw with this, or with the plain stroke.
    Use(Option<BrushUse>),
    /// Make a calligraphic nib and draw with it.
    New,
    /// Change a brush for every object drawn with it.
    Edit(BrushId, Brush),
    /// Draw these this many mm wide (#625).
    Size(SizeTarget, f64),
    /// Draw every line with this brush so wide, mm.
    SizeAll(BrushId, f64),
    /// Draw the selected path with this: a setting changed for it alone.
    Line(BrushUse),
}

/// A new nib's size for strokes `width` mm wide: twice that, so the thick
/// parts are clearly wider than the plain stroke was and the thin ones
/// clearly thinner, and never too fine to see (owner test, #430).
fn nib_size(width: f64) -> f64 {
    (2.0 * width).clamp(2.0, MAX_NIB_SIZE)
}

/// A new nib for strokes `width` mm wide: 45°, a fifth as thick as it is
/// wide, and sized by a pen's pressure (#688; a mouse stroke draws it at its
/// plain size). The Inspector's and the Brushes panel's "New nib" both use it.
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
            variation: Variation::Pressure { amount: 0.8 },
        },
    }
}

/// Shown with a Pen pressure nib until a pen has reported pressure (#688).
pub(crate) const PEN_HINT: &str = "No pen pressure seen yet. Paint a stroke with the pen. If it stays plain, turn on Use Windows Ink in the pen's driver settings (Wacom: Tablet Properties, Mapping).";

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
    let units = crate::theme::units(ui);
    let (r, edit) = crate::theme::number(ui, salt, *v, true, |f| {
        f.speed(speed)
            .range(range)
            .max_decimals(3)
            .unit(suffix, units)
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

/// A whole number from `1` to `max`, shown without decimals, committed as
/// [`typed`] commits.
fn typed_count(ui: &mut Ui, salt: &str, v: &mut u32, max: u32, tip: &str) -> bool {
    let (r, edit) = crate::theme::number(ui, salt, f64::from(*v), true, |f| {
        f.speed(0.1).range(1.0..=f64::from(max)).fixed_decimals(0)
    });
    r.on_hover_text(tip);
    match edit {
        Some(crate::theme::Edit::Done(x)) => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let n = x.round().clamp(1.0, f64::from(max)) as u32;
            let changed = n != *v;
            *v = n;
            changed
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

/// Makes artwork of the selected shapes, or says why it can't.
pub(crate) type FromSelection<'a> = &'a dyn Fn() -> Result<Artwork, String>;

/// The fields of a brush; the edited definition when one changed. Without
/// `make` (the Style section) a pattern's tiles are shown but not set.
pub(crate) fn fields(ui: &mut Ui, brush: &Brush, make: Option<FromSelection<'_>>) -> Option<Brush> {
    match brush.kind {
        BrushKind::Calligraphic { .. } => nib_fields(ui, brush, true),
        BrushKind::Art { .. } => art_fields(ui, brush),
        BrushKind::Pattern { .. } => pattern_fields(ui, brush, make),
        BrushKind::Scatter { .. } => scatter_fields(ui, brush, make),
    }
}

/// A row of choices with hints; did it change?
fn choice<T: Copy + PartialEq>(ui: &mut Ui, v: &mut T, of: &[(T, &str, &str)]) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        for &(x, label, tip) in of {
            if ui
                .selectable_label(*v == x, label)
                .on_hover_text(tip)
                .clicked()
                && *v != x
            {
                *v = x;
                changed = true;
            }
        }
    });
    changed
}

/// One number of a scatter brush: Fixed with one field, Random with two.
/// `scale` is what is shown for 1, `widen` how far Random opens at first.
fn span_row(
    ui: &mut Ui,
    name: &str,
    tip: &str,
    v: &mut Span,
    (range, scale, widen, suffix): (core::ops::RangeInclusive<f64>, f64, f64, &str),
) -> bool {
    let mut changed = false;
    ui.weak(name).on_hover_text(tip);
    ui.horizontal(|ui| {
        let mut random = !v.is_fixed();
        let modes = [
            (false, "Fixed", "The same for every copy"),
            (true, "Random", "Each copy its own, between the two numbers"),
        ];
        if choice(ui, &mut random, &modes) {
            let mid = (v.min + v.max) * 0.5;
            let (lo, hi) = (*range.start() / scale, *range.end() / scale);
            *v = if random {
                Span {
                    min: (mid - widen).clamp(lo, hi),
                    max: (mid + widen).clamp(lo, hi),
                }
            } else {
                Span::fixed(mid)
            };
            changed = true;
        }
        let speed = scale * widen * 0.02;
        let (mut a, mut b) = (v.min * scale, v.max * scale);
        if v.is_fixed() {
            if typed(ui, name, &mut a, speed, range, suffix, tip) {
                *v = Span::fixed(a / scale);
                changed = true;
            }
        } else {
            let (lo, hi) = (*range.start(), *range.end());
            let least = format!("{name}-min");
            if typed(ui, &least, &mut a, speed, lo..=b, suffix, "The least") {
                v.min = a / scale;
                changed = true;
            }
            ui.weak("to");
            let most = format!("{name}-max");
            if typed(ui, &most, &mut b, speed, a..=hi, suffix, "The most") {
                v.max = b / scale;
                changed = true;
            }
        }
    });
    ui.end_row();
    changed
}

/// The fields of a scatter brush (#432).
fn scatter_fields(ui: &mut Ui, brush: &Brush, make: Option<FromSelection<'_>>) -> Option<Brush> {
    let mut kind = brush.kind.clone();
    let BrushKind::Scatter {
        art,
        size,
        spacing,
        offset,
        rotation,
        along,
        side,
        colour,
        jitter,
        max_colours,
    } = &mut kind
    else {
        return None;
    };
    let mut changed = false;
    egui::Grid::new("scatter-fields")
        .num_columns(2)
        .show(ui, |ui| {
            let pc = (
                MIN_SCATTER_SIZE * 100.0..=MAX_SCATTER_SIZE * 100.0,
                100.0,
                0.3,
                " %",
            );
            changed |= span_row(ui, "Copy size", "Of the artwork's own size", size, pc);
            let widen = spacing.min * 0.5;
            let mm = (MIN_SCATTER_SPACING..=MAX_SCATTER_OFFSET, 1.0, widen, " mm");
            let tip = "From one copy to the next along the path, before the brush's scale";
            changed |= span_row(ui, "Spacing", tip, spacing, mm);
            ui.weak("Which side");
            let sides = [
                (
                    ScatterSide::On,
                    "On the line",
                    "Copies sit where Offset puts them",
                ),
                (
                    ScatterSide::Left,
                    "Left",
                    "Every copy wholly to the left of the line, as the line was drawn",
                ),
                (
                    ScatterSide::Right,
                    "Right",
                    "Every copy wholly to the right of the line, as the line was drawn",
                ),
                (
                    ScatterSide::Both,
                    "Both",
                    "Copies left and right of the line by turns",
                ),
            ];
            changed |= choice(ui, side, &sides);
            ui.end_row();
            let mm = (-MAX_SCATTER_OFFSET..=MAX_SCATTER_OFFSET, 1.0, 1.0, " mm");
            let tip = "From the path: + to its left, − to its right";
            changed |= span_row(ui, "Offset", tip, offset, mm);
            let deg = (-360.0..=360.0, 180.0 / core::f64::consts::PI, 0.5, "°");
            changed |= span_row(ui, "Rotation", "Counter-clockwise", rotation, deg);
            ui.weak("Rotation from");
            let bases = [
                (true, "Path", "Copies turn with the path's direction"),
                (false, "Page", "Copies keep their direction on the page"),
            ];
            changed |= choice(ui, along, &bases);
            ui.end_row();
            ui.weak("Colours");
            changed |= colour_row(ui, colour);
            ui.end_row();
            changed |= jitter_rows(ui, jitter, max_colours);
            ui.weak("Artwork");
            ui.horizontal(|ui| {
                tile_picture(ui, "scatter-art", art);
                if let Some(make) = make {
                    changed |= set_tile(ui, make, |a| *art = a);
                }
            });
            ui.end_row();
        });
    tile_error(ui, changed);
    changed.then(|| Brush {
        kind,
        ..brush.clone()
    })
}

/// A scatter brush's colour jitter (#622): Off, Random or From a list,
/// their settings, and Max colours while it is on. Was anything changed?
/// Random colour jitter as first picked (#622). Some lightness too: black
/// or grey strokes have no hue to turn, and Random should show at once.
fn random_jitter() -> ColourJitter {
    ColourJitter::Random {
        hue: 30.0,
        saturation: 0.2,
        lightness: 0.2,
        any: false,
        each: JitterEach::Shift,
    }
}

fn jitter_rows(ui: &mut Ui, jitter: &mut ColourJitter, max_colours: &mut u32) -> bool {
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Off,
        Random,
        List,
    }
    let mut changed = false;
    let was = match jitter {
        ColourJitter::Off => Mode::Off,
        ColourJitter::Random { .. } => Mode::Random,
        ColourJitter::List { .. } => Mode::List,
    };
    let mut mode = was;
    ui.weak("Colour jitter");
    choice(
        ui,
        &mut mode,
        &[
            (Mode::Off, "Off", "Every copy in the colours above"),
            (
                Mode::Random,
                "Random",
                "Each copy's colours changed at random within the ranges below",
            ),
            (
                Mode::List,
                "From a list",
                "Each copy painted in one colour from a list",
            ),
        ],
    );
    ui.end_row();
    if mode != was {
        *jitter = match mode {
            Mode::Off => ColourJitter::Off,
            Mode::Random => random_jitter(),
            Mode::List => ColourJitter::List {
                colours: vec![
                    ListColour {
                        rgb: [220, 60, 60],
                        weight: 1,
                    },
                    ListColour {
                        rgb: [60, 120, 220],
                        weight: 1,
                    },
                ],
                order: ListOrder::InOrder,
            },
        };
        changed = true;
    }
    match jitter {
        ColourJitter::Off => return changed,
        ColourJitter::Random {
            hue,
            saturation,
            lightness,
            any,
            each,
        } => {
            ui.weak("Hue ±");
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!*any, |ui| {
                    let tip = "How far each copy's hue may turn either way";
                    changed |= typed(ui, "jitter-hue", hue, 0.5, 0.0..=MAX_JITTER_HUE, "°", tip);
                })
                .response
                .on_disabled_hover_text("Untick Any colour to set it");
                changed |= crate::theme::checkbox(ui, any, "Any colour")
                    .on_hover_text("Any hue at all, whatever Hue ± says")
                    .changed();
            });
            ui.end_row();
            for (label, salt, v, tip) in [
                (
                    "Saturation ±",
                    "jitter-saturation",
                    saturation,
                    "How much more or less vivid each copy may be",
                ),
                (
                    "Lightness ±",
                    "jitter-lightness",
                    lightness,
                    "How much lighter or darker each copy may be",
                ),
            ] {
                ui.weak(label);
                let mut pc = *v * 100.0;
                if typed(ui, salt, &mut pc, 0.3, 0.0..=100.0, " %", tip) {
                    *v = pc / 100.0;
                    changed = true;
                }
                ui.end_row();
            }
            ui.weak("Several colours");
            changed |= choice(
                ui,
                each,
                &[
                    (
                        JitterEach::Shift,
                        "Shift together",
                        "Artwork of several colours keeps them apart: all change by the same amount",
                    ),
                    (
                        JitterEach::One,
                        "One colour per copy",
                        "Each copy is painted in one colour: its first shape's, changed",
                    ),
                ],
            );
            ui.end_row();
        }
        ColourJitter::List { colours, order } => {
            ui.weak("Colours");
            ui.vertical(|ui| {
                let mut remove = None;
                let many = colours.len() > 1;
                for (i, c) in colours.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        let sw = crate::theme::swatch(ui, &mut c.rgb).on_hover_text("This colour");
                        changed |= crate::theme::named(sw, &format!("Colour {}", i + 1)).changed();
                        ui.add_enabled_ui(*order == ListOrder::Random, |ui| {
                            changed |= typed_count(
                                ui,
                                &format!("jitter-weight-{i}"),
                                &mut c.weight,
                                MAX_LIST_WEIGHT,
                                "How often, against the others: 2 is twice as often as 1",
                            );
                        })
                        .response
                        .on_disabled_hover_text("Set Order to Random to use it");
                        if many
                            && ui
                                .small_button("Remove")
                                .on_hover_text("Take this colour off the list")
                                .clicked()
                        {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    colours.remove(i);
                    changed = true;
                }
                if colours.len() < MAX_LIST_COLOURS
                    && ui
                        .small_button("Add colour")
                        .on_hover_text("Add a colour to the list")
                        .clicked()
                {
                    let last = colours.last().map_or([128; 3], |c| c.rgb);
                    colours.push(ListColour {
                        rgb: last,
                        weight: 1,
                    });
                    changed = true;
                }
            });
            ui.end_row();
            ui.weak("Order");
            changed |= choice(
                ui,
                order,
                &[
                    (
                        ListOrder::InOrder,
                        "In order",
                        "The colours one after another, round again at the end",
                    ),
                    (
                        ListOrder::Random,
                        "Random",
                        "The colours at random, as often as their weights say",
                    ),
                ],
            );
            ui.end_row();
        }
    }
    ui.weak("Max colours");
    ui.vertical(|ui| {
        let tip = "The most different colours on one path; past it, a copy takes the nearest colour already used";
        changed |= typed_count(ui, "jitter-max", max_colours, MAX_COLOURS_LIMIT, tip);
        ui.weak("Higher values may slow drawing and make exports larger.");
    });
    ui.end_row();
    changed
}

/// **Set from selection**: was the artwork set?
fn set_tile(ui: &mut Ui, make: FromSelection<'_>, set: impl FnOnce(Artwork)) -> bool {
    let b = ui
        .small_button("Set from selection")
        .on_hover_text("Select the shapes on the canvas, then click: they become this artwork");
    if b.clicked() {
        match make() {
            Ok(art) => {
                set(art);
                return true;
            }
            Err(e) => ui.data_mut(|d| {
                d.insert_temp(egui::Id::unique(TILE_ERROR), e);
            }),
        }
    }
    false
}

/// Why the last tile could not be set, until something is.
fn tile_error(ui: &mut Ui, changed: bool) {
    if changed {
        ui.data_mut(|d| d.remove::<String>(egui::Id::unique(TILE_ERROR)));
    }
    if let Some(e) = ui.data(|d| d.get_temp::<String>(egui::Id::unique(TILE_ERROR))) {
        ui.colored_label(ui.visuals().warn_fg_color, e);
    }
}

/// The fields of a pattern brush (#433): fit, spacing, colours and tiles.
fn pattern_fields(ui: &mut Ui, brush: &Brush, make: Option<FromSelection<'_>>) -> Option<Brush> {
    let mut kind = brush.kind.clone();
    let BrushKind::Pattern {
        side,
        outer,
        inner,
        start,
        end,
        fit,
        spacing,
        colour,
        offset,
        mirror,
    } = &mut kind
    else {
        return None;
    };
    let mut changed = false;
    egui::Grid::new("pattern-fields")
        .num_columns(2)
        .show(ui, |ui| {
            ui.weak("Fit");
            let fits = [
                (
                    PatternFit::Stretch,
                    "Stretch",
                    "The nearest whole number of tiles, stretched or squeezed to fill each side",
                ),
                (
                    PatternFit::AddSpace,
                    "Add space",
                    "Tiles at their own size, with even gaps between them",
                ),
                (
                    PatternFit::Approximate,
                    "Approximate",
                    "Tiles at their own size and spacing, centred on each side of the path",
                ),
            ];
            changed |= choice(ui, fit, &fits);
            ui.end_row();
            ui.weak("Spacing");
            // The owner, #617: lines that run through a tile (a rope's
            // edges) stop at each gap.
            let tip = "Gap between side tiles, before the brush's scale. Lines that run through a tile stop at each gap, so a continuous brush (a rope, a frame) shows breaks.";
            let range = 0.0..=MAX_PATTERN_SPACING;
            changed |= typed(ui, "spacing", spacing, 0.05, range, " mm", tip);
            ui.end_row();
            ui.weak("Distance from the line");
            let tip = "Moves the tiles off the line: + to its left, − to its right";
            let range = -MAX_PATTERN_SPACING..=MAX_PATTERN_SPACING;
            changed |= typed(ui, "tile-offset", offset, 0.05, range, " mm", tip);
            ui.end_row();
            ui.weak("Mirror");
            changed |= crate::theme::checkbox(ui, mirror, "Every second tile")
                .on_hover_text("Every second tile is flipped to the other side of the line")
                .changed();
            ui.end_row();
            ui.weak("Colours");
            changed |= colour_row(ui, colour);
            ui.end_row();
        });
    ui.weak("Tiles");
    // The side tile is always there: shown as a slot that can't be cleared.
    let mut whole = Some(side.clone());
    egui::Grid::new("pattern-tiles")
        .num_columns(4)
        .show(ui, |ui| {
            let slots: [(&str, &str, &mut Option<Artwork>, bool); 5] = [
                ("Side", "Repeated along the path", &mut whole, false),
                (
                    "Outer corner",
                    "On corners where the tiles' top (left of the path) is outside",
                    outer,
                    true,
                ),
                (
                    "Inner corner",
                    "On corners where the tiles' top (left of the path) is inside",
                    inner,
                    true,
                ),
                ("Start", "At the start of an open path", start, true),
                ("End", "At the end of an open path", end, true),
            ];
            for (name, tip, slot, clears) in slots {
                ui.weak(name).on_hover_text(tip);
                match slot {
                    Some(art) => tile_picture(ui, name, art),
                    None => {
                        ui.weak("none").on_hover_text(if name.ends_with("corner") {
                            "Without a corner tile the side tiles are mitred to meet there"
                        } else {
                            "Without an end tile the side tiles run to the path's end"
                        });
                    }
                }
                if let Some(make) = make {
                    changed |= set_tile(ui, make, |art| *slot = Some(art));
                    if clears && slot.is_some() && ui.small_button("Clear").clicked() {
                        *slot = None;
                        changed = true;
                    }
                }
                ui.end_row();
            }
        });
    if let Some(art) = whole {
        *side = art;
    }
    tile_error(ui, changed);
    if make.is_none() {
        ui.weak("Set the tiles in the Brushes pane (B).");
    }
    changed.then(|| Brush {
        kind,
        ..brush.clone()
    })
}

/// Why a tile could not be set.
const TILE_ERROR: &str = "brush-tile-error";

/// A tile on its own, on a straight path.
fn tile_picture(ui: &mut Ui, salt: &str, art: &Artwork) {
    let b = as_drawn(art);
    ui.push_id(salt, |ui| {
        let path = locus_region::Seg::Line {
            a: locus_geom::Vec2::ZERO,
            b: locus_geom::Vec2::new(art.length, 0.0),
        };
        let make = || meshed(&b, vec![path], art.length, [0; 3]);
        drawn(ui, &b, vec2(48.0, 26.0), Sense::hover(), make)
            .on_hover_text("The tile; the path runs left to right");
    });
}

/// `art` as a brush that draws it as it is along a straight path.
fn as_drawn(art: &Artwork) -> Brush {
    Brush {
        name: String::new(),
        uid: 0,
        kind: BrushKind::Art {
            taper: Default::default(),
            art: art.clone(),
            fit: ArtFit::Stretch,
            start_len: 0.0,
            end_len: 0.0,
            colour: ArtColour::Keep,
        },
    }
}

/// A kept end of an art brush: its start or its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kept {
    Start,
    End,
}

impl Kept {
    /// Where on the artwork its handle is, mm from the artwork's start.
    fn at(self, len: f64, start: f64, end: f64) -> f64 {
        match self {
            Self::Start => start,
            Self::End => len - end,
        }
    }

    /// The kept lengths with this handle moved to `x`, mm along the
    /// artwork; the two handles never cross.
    fn moved(self, x: f64, len: f64, start: f64, end: f64) -> (f64, f64) {
        match self {
            Self::Start => (x.clamp(0.0, (len - end).max(0.0)), end),
            Self::End => (start, (len - x).clamp(0.0, (len - start).max(0.0))),
        }
    }
}

/// The artwork with its kept start and end as two handles (#613, design
/// §5). A handle shows where it is dragged and commits when let go, as the
/// number fields do; the new start and end lengths then.
fn kept_ends(ui: &mut Ui, art: &Artwork, start: f64, end: f64) -> Option<(f64, f64)> {
    let b = as_drawn(art);
    let len = art.length;
    let path = locus_region::Seg::Line {
        a: locus_geom::Vec2::ZERO,
        b: locus_geom::Vec2::new(len, 0.0),
    };
    let resp = ui
        .push_id("art-kept-ends", |ui| {
            let make = || meshed(&b, vec![path], len, [0; 3]);
            drawn(ui, &b, vec2(220.0, 48.0), Sense::hover(), make)
        })
        .inner;
    let r = resp.rect;
    // Where `drawn` put the artwork, from the triangles it keeps.
    type Meshed = std::sync::Arc<(Brush, Vec<ColourMesh>)>;
    let tris: Vec<[locus_geom::Vec2; 3]> = ui
        .data(|d| d.get_temp::<Meshed>(resp.id.with("brush-picture")))
        .map(|k| k.1.iter().flat_map(|(_, t)| t.iter().copied()).collect())
        .unwrap_or_default();
    let (mid, k) = frame(&tris, r)?;
    #[allow(clippy::cast_possible_truncation)]
    let to_screen = |x: f64| r.center().x + ((x - mid.x) * k) as f32;
    let to_art = |sx: f32| mid.x + f64::from(sx - r.center().x) / k;
    let accent = ui.visuals().hyperlink_color;
    let shade = accent.gamma_multiply(0.18);
    let p = ui.painter_at(r);
    let mut out = None;
    for which in [Kept::Start, Kept::End] {
        let id = resp.id.with(which);
        let live: Option<f64> = ui.data(|d| d.get_temp(id));
        let x = live.unwrap_or_else(|| which.at(len, start, end));
        let sx = to_screen(x);
        let hit = egui::Rect::from_center_size(Pos2::new(sx, r.center().y), vec2(12.0, r.height()));
        let h = ui.interact(hit, id, Sense::drag());
        if h.hovered() || h.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if h.dragged()
            && let Some(q) = h.interact_pointer_pos()
        {
            let (s, e) = which.moved(to_art(q.x), len, start, end);
            ui.data_mut(|d| d.insert_temp(id, which.at(len, s, e)));
        }
        if h.drag_stopped() {
            ui.data_mut(|d| d.remove::<f64>(id));
            if let Some(x) = live {
                let moved = which.moved(x, len, start, end);
                if moved != (start, end) {
                    out = Some(moved);
                }
            }
        }
        let kept = match which {
            Kept::Start => egui::Rect::from_x_y_ranges(r.left()..=sx, r.y_range()),
            Kept::End => egui::Rect::from_x_y_ranges(sx..=r.right(), r.y_range()),
        };
        p.rect_filled(kept, 0.0, shade);
        let width = if h.hovered() || h.dragged() { 3.0 } else { 2.0 };
        p.line_segment(
            [Pos2::new(sx, r.top()), Pos2::new(sx, r.bottom())],
            Stroke::new(width, accent),
        );
        // A tab at the top to grab.
        p.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(sx - 5.0, r.top()),
                Pos2::new(sx + 5.0, r.top()),
                Pos2::new(sx, r.top() + 7.0),
            ],
            accent,
            Stroke::NONE,
        ));
        h.on_hover_text(match which {
            Kept::Start => "Drag: how much of the artwork's start isn't stretched",
            Kept::End => "Drag: how much of the artwork's end isn't stretched",
        });
    }
    out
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
        taper,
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
        for (name, id, v, tip) in [
            (
                "Taper start",
                "taper-start",
                &mut taper.start,
                "How much of the line, from its start, the brush takes to grow from a point",
            ),
            (
                "Taper end",
                "taper-end",
                &mut taper.end,
                "How much of the line, up to its end, the brush takes to narrow to a point",
            ),
        ] {
            ui.weak(name);
            let mut pc = *v * 100.0;
            if typed(ui, id, &mut pc, 0.5, 0.0..=100.0, " %", tip) {
                *v = pc / 100.0;
                changed = true;
            }
            ui.end_row();
        }
        if *fit == ArtFit::Stretch {
            ui.weak("Kept ends");
            if let Some((s, e)) = kept_ends(ui, art, *start_len, *end_len) {
                (*start_len, *end_len) = (s, e);
                changed = true;
            }
            ui.end_row();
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
    changed |= choice(
        ui,
        colour,
        &[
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
        ],
    );
    changed
}

/// What kind of brush it is, in the words the Brushes pane uses everywhere
/// (#616): "Pattern" alone also names the Pattern tool.
pub(crate) fn kind_name(kind: &BrushKind) -> &'static str {
    match kind {
        BrushKind::Calligraphic { .. } => "Nib brush",
        BrushKind::Art { .. } => "Art brush",
        BrushKind::Scatter { .. } => "Scatter brush",
        BrushKind::Pattern { .. } => "Pattern brush",
    }
}

/// An area that is one click target with everything in it (#616): hover
/// highlight, `on` shown as selected, Tab to reach it and Enter or Space to
/// click it. `id` must be unique in the frame.
pub(crate) fn card(
    ui: &mut Ui,
    id: egui::Id,
    on: bool,
    add: impl FnOnce(&mut Ui),
) -> egui::Response {
    card_sensing(ui, id, on, Sense::click(), add)
}

/// [`card`] sensing `sense` as well, e.g. a drag.
pub(crate) fn card_sensing(
    ui: &mut Ui,
    id: egui::Id,
    on: bool,
    sense: Sense,
    add: impl FnOnce(&mut Ui),
) -> egui::Response {
    ui.scope_builder(egui::UiBuilder::new().scope_id(id).sense(sense), |ui| {
        // Last frame's interaction: the background goes under the content.
        let r = ui.response();
        let v = ui.style().interact_selectable(&r, on);
        let fill = if on || r.hovered() || r.has_focus() {
            v.weak_bg_fill
        } else {
            egui::Color32::TRANSPARENT
        };
        let bg = ui.painter().add(egui::Shape::Noop);
        egui::Frame::new()
            .inner_margin(egui::Margin::same(2))
            .show(ui, add);
        let rect = ui.min_rect();
        ui.painter().set(
            bg,
            egui::epaint::RectShape::new(rect, 3.0, fill, v.bg_stroke, egui::StrokeKind::Inside),
        );
    })
    .response
}

/// The brush along an S-curve and along a straight line (#616: a tile bent
/// along a curve can be hard to recognise), side by side, `width` across.
pub(crate) fn samples(ui: &mut Ui, brush: &Brush, width: f32) {
    if let BrushKind::Calligraphic {
        angle, roundness, ..
    } = brush.kind
    {
        preview(ui, angle, roundness);
        return;
    }
    let size = vec2(((width - 8.0) * 0.5).max(40.0), 70.0);
    // Larger on hover or Tab focus (#665, as #655): each picture is a
    // focus stop of its own and shows itself [`ENLARGE`] times larger.
    let focus = Sense::focusable_noninteractive();
    let base = picture_base(ui);
    ui.horizontal(|ui| {
        let curve = drawn(ui, brush, size, focus, || sample_parts(brush, base));
        larger_on_hover(&curve, |ui| {
            larger(ui, brush, size, "How it looks along a curve", || {
                sample_parts(brush, base)
            });
        });
        let line = drawn(ui, brush, size, focus, || straight_parts(brush, base));
        larger_on_hover(&line, |ui| {
            larger(
                ui,
                brush,
                size,
                "How it looks along a straight line",
                || straight_parts(brush, base),
            );
        });
    });
}

/// `tip` while `r` is hovered or has keyboard focus (#655).
fn larger_on_hover(r: &egui::Response, tip: impl FnOnce(&mut Ui)) {
    if r.has_focus() {
        r.show_tooltip_ui(tip);
    } else {
        r.clone().on_hover_ui(tip);
    }
}

/// `caption` over the picture `make` gives, [`ENLARGE`] times `size`.
fn larger(
    ui: &mut Ui,
    brush: &Brush,
    size: egui::Vec2,
    caption: &str,
    make: impl FnOnce() -> Vec<ColourMesh>,
) {
    ui.label(caption);
    drawn(ui, brush, size * ENLARGE, Sense::hover(), make);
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
    // Larger on hover (#655): the card holding the picture shows
    // [`enlarged`] in its own tooltip, since egui shows one tooltip at a
    // time and the card's opens first.
    let base = picture_base(ui);
    drawn(ui, brush, size, Sense::hover(), || {
        sample_parts(brush, base)
    });
}

/// The colour a picture's stroke-coloured artwork jitters from (#622): the
/// theme's accent, which has a hue to move where the text colour has none.
/// The full accent, not the soft selection fill, so the copies read
/// clearly on the picture's background.
fn picture_base(ui: &Ui) -> [u8; 3] {
    let c = ui.visuals().hyperlink_color;
    [c.r(), c.g(), c.b()]
}

/// How much larger the hover preview is than the picture it enlarges (#655).
pub(crate) const ENLARGE: f32 = 4.0;

/// `brush` along the same curve as its picture, [`ENLARGE`] times `size`,
/// for a tooltip (#655). Meshed once per brush like the picture, so
/// resting on a picture stays cheap; an edited brush is meshed again.
pub(crate) fn enlarged(ui: &mut Ui, brush: &Brush, size: egui::Vec2) {
    if let BrushKind::Calligraphic {
        angle, roundness, ..
    } = brush.kind
    {
        preview(ui, angle, roundness);
        return;
    }
    let caption = if brush.name.is_empty() {
        "How it looks along a curve".to_owned()
    } else {
        format!("{} along a curve", brush.name)
    };
    let base = picture_base(ui);
    larger(ui, brush, size, &caption, || sample_parts(brush, base));
}

/// Triangles in a box `size` large, made once for a brush, sensing `sense`.
/// Shapes of their own colour are drawn in it (#613), and so are jittered
/// copies (#622); shapes in the stroke's colour are drawn in the text
/// colour.
fn drawn(
    ui: &mut Ui,
    brush: &Brush,
    size: egui::Vec2,
    sense: Sense,
    make: impl FnOnce() -> Vec<ColourMesh>,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(size, sense);
    let p = ui.painter_at(r);
    p.rect_filled(r, 3.0, ui.visuals().extreme_bg_color);
    // Meshed once and kept until the brush changes.
    type Kept = std::sync::Arc<(Brush, Vec<ColourMesh>)>;
    let key = resp.id.with("brush-picture");
    let kept = ui
        .data(|d| d.get_temp::<Kept>(key))
        .filter(|k| k.0 == *brush)
        .unwrap_or_else(|| std::sync::Arc::new((brush.clone(), make())));
    ui.data_mut(|d| d.insert_temp(key, kept.clone()));
    let text = ui.visuals().strong_text_color();
    let all: Vec<[locus_geom::Vec2; 3]> =
        kept.1.iter().flat_map(|(_, t)| t.iter().copied()).collect();
    let colours = kept.1.iter().flat_map(|(c, t)| {
        let c = match c {
            Some([r, g, b]) => egui::Color32::from_rgb(*r, *g, *b),
            _ => text,
        };
        std::iter::repeat_n(c, t.len())
    });
    let mut mesh = egui::Mesh::default();
    for (t, c) in fitted(&all, r).into_iter().zip(colours) {
        let Ok(i) = u32::try_from(mesh.vertices.len()) else {
            break;
        };
        for q in t {
            mesh.colored_vertex(q, c);
        }
        mesh.add_triangle(i, i + 1, i + 2);
    }
    p.add(mesh);
    resp
}

/// Canvas triangles of one colour; `None` is the stroke's.
type ColourMesh = locus_stroke::ColourMesh;

/// All of `parts`' triangles.
#[cfg(test)]
fn flat(parts: Vec<ColourMesh>) -> Vec<[locus_geom::Vec2; 3]> {
    parts.into_iter().flat_map(|(_, t)| t).collect()
}

/// Where [`fitted`] puts `tris` in `r`: their middle in mm and the scale,
/// points per mm.
fn frame(tris: &[[locus_geom::Vec2; 3]], r: egui::Rect) -> Option<(locus_geom::Vec2, f64)> {
    let b = tris
        .iter()
        .flatten()
        .map(|p| locus_geom::Aabb::from_points(*p, *p))
        .reduce(locus_geom::Aabb::union)?;
    let room = r.shrink(4.0);
    let k = (f64::from(room.width()) / b.width().max(1e-9))
        .min(f64::from(room.height()) / b.height().max(1e-9));
    Some((b.min.lerp(b.max, 0.5), k))
}

/// Triangles in mm, scaled and centred into `r` with a 4 pt margin, y up.
fn fitted(tris: &[[locus_geom::Vec2; 3]], r: egui::Rect) -> Vec<[Pos2; 3]> {
    let Some((mid, k)) = frame(tris, r) else {
        return Vec::new();
    };
    #[allow(clippy::cast_possible_truncation)]
    let at = |q: &locus_geom::Vec2| {
        r.center() + vec2(((q.x - mid.x) * k) as f32, -((q.y - mid.y) * k) as f32)
    };
    tris.iter().map(|t| t.each_ref().map(at)).collect()
}

/// How long a sample path suits the brush's artwork, mm.
fn sample_len(brush: &Brush) -> f64 {
    match &brush.kind {
        BrushKind::Calligraphic { size, .. } => size * 10.0,
        BrushKind::Art { art, .. } => art.length * 1.2,
        BrushKind::Scatter {
            art, spacing, size, ..
        } => {
            let gap = (spacing.min + spacing.max) * 0.5;
            (gap * 9.0).max(art.length * size.max * 3.0)
        }
        BrushKind::Pattern { side, spacing, .. } => (side.length + spacing) * 7.0,
    }
}

/// The brush along a straight line.
#[cfg(test)]
pub(crate) fn straight(brush: &Brush) -> Vec<[locus_geom::Vec2; 3]> {
    flat(straight_parts(brush, [0; 3]))
}

/// [`straight`] by colour, stroke-coloured artwork jittering from `base`.
fn straight_parts(brush: &Brush, base: [u8; 3]) -> Vec<ColourMesh> {
    let len = sample_len(brush);
    let a = locus_geom::Vec2::ZERO;
    let b = locus_geom::Vec2::new(len, 0.0);
    meshed(brush, vec![locus_region::Seg::Line { a, b }], len, base)
}

/// The brush along an S-curve about as long as suits its artwork.
#[cfg(test)]
fn sample(brush: &Brush) -> Vec<[locus_geom::Vec2; 3]> {
    flat(sample_parts(brush, [0; 3]))
}

/// [`sample`] by colour, stroke-coloured artwork jittering from `base`.
fn sample_parts(brush: &Brush, base: [u8; 3]) -> Vec<ColourMesh> {
    use locus_geom::Vec2;
    let len = sample_len(brush);
    if let BrushKind::Pattern { outer, inner, .. } = &brush.kind
        && (outer.is_some() || inner.is_some())
    {
        // One corner each way.
        let p = [(0.0, 0.0), (0.4, 0.0), (0.4, -0.3), (0.8, -0.3)];
        let p = p.map(|(x, y)| Vec2::new(x, y) * (len * 1.5));
        let segs = p
            .windows(2)
            .map(|w| locus_region::Seg::Line { a: w[0], b: w[1] })
            .collect();
        return meshed(brush, segs, len, base);
    }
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
    meshed(brush, vec![first, second], len, base)
}

/// The brush along `segs` by colour, for a picture that shows about `len`
/// mm; stroke-coloured artwork jitters from `base` (#622).
fn meshed(brush: &Brush, segs: Vec<locus_region::Seg>, len: f64, base: [u8; 3]) -> Vec<ColourMesh> {
    let chain = locus_stroke::Chain {
        segs,
        closed: false,
    };
    let mut u = BrushUse::new(0);
    u.resolved = Some(std::sync::Arc::new(brush.clone()));
    let style = locus_doc::LineStyle {
        brush: Some(u),
        ..locus_doc::LineStyle::default()
    }
    .with_stroke_colour(base);
    let limits = locus_stroke::Limits {
        triangles: 40_000,
        ..locus_stroke::Limits::default()
    };
    locus_stroke::mesh_by_colour(&[chain], 1.0, &style, len / 400.0, &limits).unwrap_or_default()
}

/// The fields of a calligraphic brush.
/// `with_size`: show the nib's own Size. A single line's size is the Size
/// box above the fields.
fn nib_fields(ui: &mut Ui, brush: &Brush, with_size: bool) -> Option<Brush> {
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
            if with_size {
                ui.weak("Size");
                let size = MIN_NIB_SIZE..=MAX_NIB_SIZE;
                let tip = "The nib's width, for every line drawn with it";
                changed |= typed(ui, "size", &mut mm, 0.05, size, " mm", tip);
                ui.end_row();
            }
            ui.weak("Variation");
            ui.horizontal(|ui| {
                // The amount carries over between Random and Pen pressure.
                let amount = match var {
                    Variation::Random { amount } | Variation::Pressure { amount } => amount,
                    Variation::Fixed => 0.0,
                };
                let shown = match var {
                    Variation::Fixed => "Fixed",
                    Variation::Random { .. } => "Random",
                    Variation::Pressure { .. } => "Pen pressure",
                };
                let combo = crate::theme::pick_one(
egui::ComboBox::from_id_salt("nib-variation")
                    .selected_text(shown),
ui,
|ui| {
                        for (name, tip, next) in [
                            ("Fixed", "Every line has the nib's size", Variation::Fixed),
                            (
                                "Random",
                                "Each object gets its own size, from its seed",
                                Variation::Random {
                                    amount: if amount > 0.0 { amount } else { 0.3 },
                                },
                            ),
                            (
                                "Pen pressure",
                                "The nib grows and shrinks with how hard a pen pressed (Paint brush with a pen); lines with no pen pressure stay the nib's size",
                                Variation::Pressure {
                                    amount: if amount > 0.0 { amount } else { 0.6 },
                                },
                            ),
                        ] {
                            let on = name == shown;
                            if ui.selectable_label(on, name).on_hover_text(tip).clicked() && !on {
                                var = next;
                                changed = true;
                            }
                        }
                    });
                crate::theme::named(combo.response, "Variation");
                if let Variation::Random { amount } | Variation::Pressure { amount } = &mut var {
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
    // Under the fields, wrapped: in the grid it ran off the panel.
    if matches!(var, Variation::Pressure { .. }) && !crate::touch::pen_pressure_seen(ui.ctx()) {
        ui.add(egui::Label::new(egui::RichText::new(PEN_HINT).weak()).wrap());
    }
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

/// A use of brush `id` with a seed no other use has, so that each time it is
/// applied it looks its own (ADR 0019 decision 3).
pub(crate) fn new_use(doc: &Document, id: BrushId) -> BrushUse {
    let mut u = BrushUse::new(id.get());
    if doc.brush(id).is_some_and(|b| b.kind.is_random()) {
        u.seed = doc
            .brush_users(id)
            .iter()
            .filter_map(|e| doc.entity(*e)?.style.line.brush.as_ref())
            .map(|b| b.seed)
            .max()
            .map_or(0, |s| s.wrapping_add(1));
    }
    u
}

/// The Brush row for the selection (or the current style).
pub(crate) fn row(
    ui: &mut Ui,
    doc: &Document,
    shared: &Shared,
    size: Option<&SizeTarget>,
    // The Edit switch, when objects are selected; `None` for the current
    // style, which edits the brush.
    edit_all: Option<&mut bool>,
) -> Option<Ask> {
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
        let combo = crate::theme::pick_one(
            crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt("style-brush"), ui)
                .selected_text(name),
            ui,
            |ui| {
                let none = shared.brush == Some(None);
                if ui.selectable_label(none, "None").clicked() && !none {
                    ask = Some(Ask::Use(None));
                }
                for (id, b) in doc.brushes() {
                    let on = current.as_ref().is_some_and(|u| u.brush == id.get());
                    if ui.selectable_label(on, &b.name).clicked() && !on {
                        ask = Some(Ask::Use(Some(new_use(doc, *id))));
                    }
                }
                ui.separator();
                if ui.selectable_label(false, "New calligraphic nib").clicked() {
                    ask = Some(Ask::New);
                }
            },
        );
        crate::theme::named(combo.response, "Brush");
    });
    let Some(u) = current else {
        return ask;
    };
    let Some(def) = doc.brush(BrushId::new(u.brush)) else {
        return ask;
    };
    // #625: edits go to this line, or to every line with the brush.
    let mut this_line = false;
    let switch = edit_all.is_some();
    if let Some(all) = edit_all {
        ui.horizontal_wrapped(|ui| {
            ui.weak("Edit:");
            let options = [(false, "this line"), (true, "all lines with this brush")];
            if let Some(v) = crate::theme::segmented(ui, *all, &options) {
                *all = v;
            }
        });
        this_line = !*all;
    }
    // As this line draws it, while it is what is being edited.
    let mut brush = def.clone();
    if this_line && let Some(t) = &u.tweaks {
        t.apply(&mut brush.kind);
    }
    // One Size box, in the same place in both modes; the switch decides
    // which lines it sizes.
    let all_lines = switch && !this_line;
    ui.horizontal(|ui| {
        if let Some(target) = size {
            // One Size for every kind of brush (#625), in place of Width.
            let mut mm = target.size();
            ui.weak("Size");
            if typed(
                ui,
                "size",
                &mut mm,
                0.05,
                target.range(),
                " mm",
                if all_lines {
                    "How wide the brush draws, for every line with this brush"
                } else {
                    "How wide the brush draws, for this line only. Or drag the round handle beside the line"
                },
            ) {
                ask = Some(if all_lines {
                    Ask::SizeAll(BrushId::new(u.brush), mm)
                } else {
                    Ask::Size(target.clone(), mm)
                });
            }
        } else {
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
        }
        if brush.kind.is_random()
            && ui
                .button("Reseed")
                .on_hover_text("Draw its random numbers again")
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
    if this_line {
        let edited = match brush.kind {
            BrushKind::Calligraphic { .. } => nib_fields(ui, &brush, false),
            _ => fields(ui, &brush, None),
        };
        if let Some(b) = edited {
            ask = Some(line_edit(&u, def, &b));
        }
        if let Some(reset) = reset_rows(ui, &u) {
            ask = Some(reset);
        }
    } else {
        // The current style has the Size box above; a nib's own would be a
        // second one.
        let edited = match brush.kind {
            BrushKind::Calligraphic { .. } => nib_fields(ui, &brush, size.is_none()),
            _ => fields(ui, &brush, None),
        };
        if let Some(b) = edited {
            ask = Some(Ask::Edit(BrushId::new(u.brush), b));
        }
    }
    // Paths, not the points that carry the brush with them (#765).
    let n = super::brushes::brush_paths(doc, BrushId::new(u.brush));
    if n > 1 && !this_line {
        ui.weak(format!(
            "Editing the brush changes all {n} objects drawn with it."
        ));
    }
    ask
}

/// `u` with these settings of its own, or none.
fn with_tweaks(u: &BrushUse, t: BrushTweaks) -> BrushUse {
    BrushUse {
        tweaks: (t != BrushTweaks::default()).then(|| Box::new(t)),
        ..u.clone()
    }
}

/// What an edit of a line's brush settings asks for. `edited` is the brush
/// as the line draws it, changed. What a line can't have for itself (the
/// artwork) goes to the brush.
fn line_edit(u: &BrushUse, def: &Brush, edited: &Brush) -> Ask {
    let mut was = def.kind.clone();
    if let Some(t) = &u.tweaks {
        t.apply(&mut was);
    }
    let (changed, _) = BrushTweaks::between(&was, &edited.kind);
    if changed == BrushTweaks::default() {
        let (_, shared) = BrushTweaks::between(&def.kind, &edited.kind);
        return Ask::Edit(
            BrushId::new(u.brush),
            Brush {
                kind: shared,
                ..edited.clone()
            },
        );
    }
    let (own, _) = BrushTweaks::between(&def.kind, &edited.kind);
    Ask::Line(with_tweaks(u, own))
}

/// The settings this line has for itself, each with a Reset.
fn reset_rows(ui: &mut Ui, u: &BrushUse) -> Option<Ask> {
    let t = u.tweaks.as_deref()?;
    let mut ask = None;
    for setting in t.settings() {
        ui.horizontal(|ui| {
            ui.weak(format!("{}: changed for this line", setting.name()));
            if ui
                .small_button("Reset")
                .on_hover_text("Use the brush's own setting again")
                .clicked()
            {
                let mut next = t.clone();
                next.reset(setting);
                ask = Some(Ask::Line(with_tweaks(u, next)));
            }
        });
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
            Ask::Size(target, mm) => self.set_brush_size(&target, mm),
            Ask::SizeAll(id, mm) => self.set_brush_size_for_all(id, mm),
            Ask::Line(u) => {
                // The whole path, so it stays one stroke.
                let path = self.brush_size_target().map(|t| t.ids);
                let entities = path.filter(|p| !p.is_empty());
                self.apply_reporting(&Command::SetStyle {
                    entities: entities.unwrap_or_else(|| ids.to_vec()),
                    patch: StylePatch {
                        brush: Some(Some(u)),
                        ..StylePatch::default()
                    },
                });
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
    use crate::testutil::Cleared as _;

    fn nib_of(angle: f64, size: f64) -> Brush {
        Brush {
            name: "Nib".to_owned(),
            uid: 0,
            kind: BrushKind::Calligraphic {
                angle,
                roundness: 0.2,
                size,
                variation: Variation::Fixed,
            },
        }
    }

    /// #625: with "this line", a changed setting stays on the line and the
    /// brush is untouched; changing it back drops it.
    #[test]
    fn editing_this_line_leaves_the_brush_alone() {
        let def = nib_of(0.5, 3.0);
        let u = BrushUse::new(7);
        let Ask::Line(own) = line_edit(&u, &def, &nib_of(1.0, 3.0)) else {
            panic!("a line edit");
        };
        assert_eq!(own.tweaks.as_ref().unwrap().angle, Some(1.0));
        let Ask::Line(back) = line_edit(&own, &def, &nib_of(0.5, 3.0)) else {
            panic!("a line edit");
        };
        assert!(back.tweaks.is_none());
    }

    /// #765: a line's end points carry its brush but aren't counted.
    #[test]
    fn the_shared_note_counts_lines_not_points() {
        let mut ed = locus_doc::Editor::new(Document::new());
        let id = ed
            .apply(&Command::AddBrush {
                brush: nib_of(0.5, 3.0),
                apply: Vec::new(),
            })
            .unwrap()
            .brushes[0];
        let mut style = locus_doc::Style::default();
        style.line.brush = Some(BrushUse::new(id.get()));
        let mut add = |geom| {
            ed.apply(&Command::AddEntity {
                layer: Document::default_layer(),
                construction: false,
                geom,
                style: style.clone(),
            })
            .unwrap()
            .entities[0]
        };
        for y in [0.0, 20.0] {
            let [start, end] = [0.0, 10.0].map(|x| {
                add(locus_doc::Geom::Point {
                    pos: locus_geom::Vec2::new(x, y),
                })
            });
            add(locus_doc::Geom::Line { start, end });
        }
        assert_eq!(ed.document().brush_users(id).len(), 6);
        assert_eq!(super::super::brushes::brush_paths(ed.document(), id), 2);
    }

    /// What a line can't have for itself still edits the brush, without
    /// taking the line's own settings with it.
    #[test]
    fn a_shared_setting_edits_the_brush_without_the_lines_own() {
        let def = nib_of(0.5, 3.0);
        let mut u = BrushUse::new(7);
        u.tweaks = Some(Box::new(BrushTweaks {
            angle: Some(1.0),
            ..BrushTweaks::default()
        }));
        let Ask::Edit(id, b) = line_edit(&u, &def, &nib_of(1.0, 8.0)) else {
            panic!("a brush edit");
        };
        assert_eq!(id, BrushId::new(7));
        assert_eq!(b.kind, nib_of(0.5, 8.0).kind);
    }

    /// #625 (owner, b10): two lines on one brush at different scales. With
    /// "all lines with this brush", Size sizes both, in one undo step.
    #[test]
    fn size_for_all_lines_sizes_every_line_with_the_brush() {
        use locus_doc::Geom;
        let mut app = AppState::default();
        let brush = locus_export::brushes::starters()
            .into_iter()
            .find(|b| b.name == "Dots")
            .unwrap();
        let natural = brush.kind.natural_size(None).unwrap();
        app.apply_reporting(&Command::AddBrush {
            brush,
            apply: Vec::new(),
        });
        let id = *app.document().brushes().keys().next().unwrap();
        let add = |app: &mut AppState, geom, brush: Option<BrushUse>| {
            let mut style = locus_doc::Style::default();
            style.line.brush = brush;
            app.doc
                .sketcher
                .apply(&Command::AddEntity {
                    layer: Document::default_layer(),
                    construction: false,
                    geom,
                    style,
                })
                .unwrap()
                .entities[0]
        };
        let line = |app: &mut AppState, y: f64, scale: f64| {
            let p = |x| Geom::Point {
                pos: locus_geom::Vec2::new(x, y),
            };
            let (start, end) = (add(app, p(0.0), None), add(app, p(400.0), None));
            let mut u = BrushUse::new(id.get());
            u.scale = scale;
            add(app, Geom::Line { start, end }, Some(u))
        };
        let lines = [line(&mut app, 0.0, 50.0), line(&mut app, 200.0, 30.0)];
        let scales = |app: &AppState| {
            lines.map(|l| {
                let e = app.document().entity(l).unwrap();
                e.style.line.brush.as_ref().unwrap().scale
            })
        };
        app.brush_ask(&lines[..1], Ask::SizeAll(id, 40.0));
        for s in scales(&app) {
            assert!((s * natural - 40.0).abs() < 1e-9, "{s}");
        }
        app.undo();
        assert_eq!(scales(&app), [50.0, 30.0]);
    }

    /// #613: the kept-end handles stay on the artwork and never cross.
    #[test]
    fn kept_end_handles_stay_apart() {
        let (len, start, end) = (10.0, 2.0, 3.0);
        assert_eq!(Kept::Start.at(len, start, end), 2.0);
        assert_eq!(Kept::End.at(len, start, end), 7.0);
        assert_eq!(Kept::Start.moved(4.0, len, start, end), (4.0, 3.0));
        assert_eq!(Kept::Start.moved(9.0, len, start, end), (7.0, 3.0));
        assert_eq!(Kept::Start.moved(-1.0, len, start, end), (0.0, 3.0));
        assert_eq!(Kept::End.moved(6.0, len, start, end), (2.0, 4.0));
        assert_eq!(Kept::End.moved(1.0, len, start, end), (2.0, 8.0));
        assert_eq!(Kept::End.moved(12.0, len, start, end), (2.0, 0.0));
    }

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

    /// #678: a document brush in the drawing style never carries over to
    /// another document, even one with an unrelated brush at the same id.
    #[test]
    fn opening_a_document_clears_the_drawing_brush() {
        let mut other = AppState::default();
        other.brush_ask(&[], Ask::New);
        let theirs = other.document().clone();
        let mut app = AppState::default();
        app.brush_ask(&[], Ask::New);
        let id = *app.document().brushes().keys().next().unwrap();
        assert!(theirs.brush(id).is_some(), "the same id in both documents");
        assert!(app.drawing_style().line.brush.is_some());
        app.load(theirs);
        assert_eq!(app.doc.current_style.line.brush, None);
        assert_eq!(app.drawing_style().line.brush, None);
        app.load(Document::new());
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

    /// #617: the bundled brushes' pictures, as the row (64 x 34) and the
    /// samples (150 x 70) draw them, lose no line: no pixel at least half
    /// covered is left blank with the window's samples. One sample at the
    /// pixel centre (the build the owner had) loses Rope's and Frame's lines.
    #[test]
    fn pictures_keep_every_line() {
        use crate::render::coverage::{CENTRE, lost, pattern};
        let samples = pattern(crate::render::MSAA_SAMPLES);
        let mut before = 0;
        for b in locus_export::brushes::starters() {
            if matches!(b.kind, BrushKind::Calligraphic { .. }) {
                continue;
            }
            for (what, tris, w, h) in [
                ("row", sample(&b), 64, 34),
                ("curve", sample(&b), 150, 70),
                ("straight", straight(&b), 150, 70),
            ] {
                #[allow(clippy::cast_precision_loss)]
                let r = egui::Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32));
                let px = fitted(&tris, r);
                let n = lost(&px, w, h, samples, 0.5);
                assert_eq!(n, 0, "{} {what}: {n} pixels lost", b.name);
                if matches!(b.name.as_str(), "Rope" | "Frame") {
                    before += lost(&px, w, h, CENTRE, 0.5);
                }
            }
        }
        assert!(before > 0, "the cause: centre sampling loses lines");
    }

    /// #665 (owner, build A3): a five-line star drawn 0.4 mm wide in a long
    /// dash, made into an art brush with Keep line style. The picture must
    /// show a thin, hollow star, not a solid blob: little of the box inked.
    /// #665: a new brush's previews keep its lines' widths to scale. A
    /// star 60 mm across drawn with 0.4 mm dashed lines pictures as a thin
    /// outline; the same lines on a star 0.6 mm across fill it, as the
    /// brush would draw it (the owner's "blob": the canvas showed the lines
    /// thin only because Stroke width was off).
    #[test]
    fn a_new_brush_preview_keeps_line_widths_to_scale() {
        for (across, keep, most, least) in [
            (60.0, false, 0.05, 0.0),
            (60.0, true, 0.05, 0.0),
            (0.6, true, 1.0, 0.2),
        ] {
            let brush = dashed_star_brush(across, keep);
            for (what, tris) in [("curve", sample(&brush)), ("straight", straight(&brush))] {
                let inked = inked(&tris);
                assert!(
                    (least..most).contains(&inked),
                    "{across} mm, keep {keep}, {what}: {:.0} % inked",
                    inked * 100.0
                );
            }
        }
    }

    /// How much of a 150 × 70 point preview `tris` ink.
    fn inked(tris: &[[locus_geom::Vec2; 3]]) -> f32 {
        use crate::render::coverage::{pattern, raster};
        let (w, h) = (150, 70);
        #[allow(clippy::cast_precision_loss)]
        let r = egui::Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32));
        let px = raster(&fitted(tris, r), w, h, pattern(4));
        #[allow(clippy::cast_precision_loss)]
        let n = (w * h) as f32;
        px.iter().sum::<f32>() / n
    }

    /// An Art brush made from a five-pointed star `across` mm, drawn as
    /// five 0.4 mm lines dashed 8/3 mm, as New from selection makes it.
    fn dashed_star_brush(across: f64, keep_style: bool) -> Brush {
        use locus_doc::{Command, Document, Editor, Geom, Style};
        use locus_geom::Vec2;
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let dash = locus_stroke::Dash::new(&[8.0, 3.0], 0.0, Default::default()).unwrap();
        let style = Style {
            width: 0.4,
            line: locus_doc::LineStyle {
                dash: Some(dash),
                ..locus_doc::LineStyle::default()
            },
            ..Style::default()
        };
        let mut add = |geom, style: Style| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                geom,
                style,
            })
            .unwrap()
            .entities[0]
        };
        let pts: Vec<_> = (0..5)
            .map(|i| {
                let a = core::f64::consts::FRAC_PI_2 + f64::from(i) * core::f64::consts::TAU / 5.0;
                add(
                    Geom::Point {
                        pos: Vec2::new(a.cos(), a.sin()) * (across * 0.5),
                    },
                    Style::default(),
                )
            })
            .collect();
        // Each point joined to the next but one.
        let mut ids: Vec<_> = (0..5)
            .map(|i| {
                add(
                    Geom::Line {
                        start: pts[i],
                        end: pts[(i + 2) % 5],
                    },
                    style.clone(),
                )
            })
            .collect();
        // A box selection holds the points too.
        ids.extend(&pts);
        let doc = ed.into_document();
        let art = locus_doc::brush_art::artwork(
            &doc,
            &ids,
            locus_doc::brush_art::ArtDir::Right,
            false,
            keep_style,
        )
        .unwrap();
        Brush {
            name: String::new(),
            uid: 0,
            kind: BrushKind::Art {
                taper: Default::default(),
                art,
                fit: locus_stroke::ArtFit::Stretch,
                start_len: 0.0,
                end_len: 0.0,
                colour: locus_stroke::ArtColour::Keep,
            },
        }
    }

    /// #622 A5: Random, as first picked, changes black copies at once (the
    /// owner's strokes are often black, which has no hue to turn).
    #[test]
    fn random_as_picked_shows_on_black() {
        let mut dots = locus_export::brushes::starters()
            .into_iter()
            .find(|b| b.name == "Dots")
            .unwrap();
        let BrushKind::Scatter { jitter, .. } = &mut dots.kind else {
            panic!("Dots is a scatter brush");
        };
        *jitter = random_jitter();
        let mut u = BrushUse::new(1);
        u.resolved = Some(std::sync::Arc::new(dots));
        let line = locus_stroke::LineStyle {
            brush: Some(u),
            ..locus_stroke::LineStyle::default()
        }
        .with_stroke_colour([0, 0, 0]);
        let path = locus_stroke::Chain {
            segs: vec![locus_region::Seg::Line {
                a: locus_geom::Vec2::ZERO,
                b: locus_geom::Vec2::new(100.0, 0.0),
            }],
            closed: false,
        };
        let used = line.art_colours_along(&[path], &locus_stroke::Limits::default());
        assert!(used.len() > 3, "{used:?}");
    }

    /// #622 A5: counts read as whole numbers ("64", not "64.0").
    #[test]
    fn counts_show_no_decimals() {
        let ctx = egui::Context::default();
        let mut n = 64;
        let out = ctx
            .run_ui(egui::RawInput::default(), |ui| {
                typed_count(ui, "n", &mut n, 1024, "");
            })
            .cleared();
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t == "64"), "{texts:?}");
    }
}
