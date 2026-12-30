// SPDX-License-Identifier: AGPL-3.0-or-later
//! The gradient editor under the Inspector's region Fill fields (#436, M6
//! design §6): Type, Rotate with shape, Reverse, Angle, Ratio and the
//! stops. With several regions selected, what they share is shown, the rest
//! reads "—", and an edit changes **only that part** of each region's own
//! gradient ([`GradientPatch`]).

use crate::theme::LengthField as _;
use egui::{DragValue, Ui};
use locus_doc::gradient::{Gradient, GradientKind, GradientMachine, MAX_STOPS, Stop};
use locus_doc::region_fill::RegionFill;
use locus_doc::{LayerId, Operation, OperationKind};
use locus_export::MachineProfile;
use locus_export::gradient_expand::{DEFAULT_BANDS, ExpandGradient, MAX_BANDS, MIN_BANDS};
use locus_export::profile::MachineKind;
use locus_geom::Vec2;

/// The gradient types, with no gradient as Solid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Type {
    Solid,
    Linear,
    Radial,
    Elliptical,
    Conic,
    /// Dots, not a gradient (#1043): its settings are `halftone_ui`'s.
    Halftone,
}

impl Type {
    fn name(self) -> &'static str {
        match self {
            Type::Solid => "Solid",
            Type::Linear => "Linear",
            Type::Radial => "Radial",
            Type::Elliptical => "Elliptical",
            Type::Conic => "Conic",
            Type::Halftone => "Halftone",
        }
    }

    fn of(g: Option<&Gradient>) -> Self {
        match g.map(|g| g.kind) {
            None => Type::Solid,
            Some(GradientKind::Linear) => Type::Linear,
            Some(GradientKind::Radial) => Type::Radial,
            Some(GradientKind::Elliptical { .. }) => Type::Elliptical,
            Some(GradientKind::Conic) => Type::Conic,
        }
    }

    fn of_fill(f: Option<&RegionFill>) -> Self {
        match f {
            Some(f) if f.halftone.is_some() => Type::Halftone,
            f => Type::of(f.and_then(|f| f.gradient.as_deref())),
        }
    }
}

/// An edit of the parts of a gradient that changed.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct GradientPatch {
    kind: Option<Type>,
    rotate: Option<bool>,
    /// The direction, degrees, in the frame.
    angle: Option<f64>,
    ratio: Option<f64>,
    /// The two handles' places in the frame (#642: typed, as dragged).
    from: Option<Vec2>,
    to: Option<Vec2>,
    stops: Option<Vec<Stop>>,
    /// Swap the ends, after the stops.
    reverse: bool,
    /// What machines do with it.
    machine: Option<GradientMachine>,
    /// Write the hatch as lines in every format (#599).
    always: Option<bool>,
    /// A hatch's dark spacing, mm, keeping each region's other settings
    /// (#620); the light spacing grows to it if smaller.
    dark_spacing: Option<f64>,
    /// Makes every region without a gradient one, filled first if it isn't,
    /// with this on machines and its Lines setting (#599, #620); the
    /// others keep their own.
    pub(crate) make: Option<(GradientMachine, bool)>,
    /// Makes a solid region a (linear) gradient: a preset was picked.
    start: bool,
}

impl GradientPatch {
    /// The edit that gives a gradient `g`'s colours, and its type only
    /// `with_type` (#580).
    fn from_preset(g: &Gradient, with_type: bool) -> Self {
        Self {
            kind: with_type.then(|| Type::of(Some(g))),
            ratio: match g.kind {
                GradientKind::Elliptical { ratio } if with_type => Some(ratio),
                _ => None,
            },
            stops: Some(g.stops.clone()),
            start: true,
            ..Self::default()
        }
    }

    /// Lines in every format (#599).
    pub(crate) fn always_lines() -> Self {
        Self {
            always: Some(true),
            ..Self::default()
        }
    }

    /// A hatch's dark spacing that fits the limit (#620).
    pub(crate) fn dark_spacing(mm: f64) -> Self {
        Self {
            dark_spacing: Some(mm),
            ..Self::default()
        }
    }

    /// Back to a solid colour.
    /// The edit takes the gradient away.
    fn is_solid(&self) -> bool {
        matches!(self.kind, Some(Type::Solid | Type::Halftone))
    }

    /// The fill type chosen, if it was.
    pub(crate) fn chosen(&self) -> Option<Type> {
        self.kind
    }

    /// `g` (or a new gradient from `base`) with this edit; `None` is solid.
    pub(crate) fn apply(&self, g: Option<&Gradient>, base: [u8; 3]) -> Option<Gradient> {
        if self.is_solid() {
            return None;
        }
        let was = Type::of(g);
        // Only choosing a type or a preset makes a solid region a gradient.
        let mut out = match g {
            Some(g) => g.clone(),
            None if self.kind.is_some() || self.start || self.make.is_some() => {
                Gradient::linear_from(base)
            }
            None => return None,
        };
        if let Some(t) = self.kind {
            out.kind = match t {
                Type::Radial => GradientKind::Radial,
                Type::Elliptical => match out.kind {
                    GradientKind::Elliptical { ratio } => GradientKind::Elliptical { ratio },
                    _ => GradientKind::Elliptical { ratio: 0.6 },
                },
                Type::Conic => GradientKind::Conic,
                Type::Solid | Type::Linear | Type::Halftone => GradientKind::Linear,
            };
            // Round kinds start from the middle.
            if t != Type::Linear && matches!(was, Type::Solid | Type::Linear) {
                out.from = Vec2::new(0.5, 0.5);
                out.to = Vec2::new(1.0, 0.5);
            }
        }
        if let Some(r) = self.rotate {
            out.rotate_with_shape = r;
        }
        if let Some(deg) = self.angle {
            set_angle(&mut out, deg);
        }
        if let Some(p) = self.from {
            out.from = p;
        }
        if let Some(p) = self.to {
            out.to = p;
        }
        if let (Some(r), GradientKind::Elliptical { ratio }) = (self.ratio, &mut out.kind) {
            *ratio = r.clamp(0.01, 1.0);
        }
        if let Some(s) = &self.stops {
            out.stops.clone_from(s);
        }
        let made = self.make.filter(|_| g.is_none());
        if let Some(m) = self.machine.or(made.map(|(m, _)| m)) {
            out.machine = m;
        }
        if let Some(a) = self.always.or(made.map(|(_, a)| a)) {
            out.hatch_always = a;
        }
        if let (
            Some(v),
            GradientMachine::Hatch {
                min_spacing,
                max_spacing,
                ..
            },
        ) = (self.dark_spacing, &mut out.machine)
        {
            *min_spacing = v;
            *max_spacing = max_spacing.max(v);
        }
        if self.reverse {
            for s in &mut out.stops {
                s.pos = 1.0 - s.pos;
            }
            out.stops.reverse();
        }
        Some(out)
    }

    /// Keep what was edited before and add this frame's edits.
    pub(crate) fn merge(&mut self, e: GradientPatch) {
        if e.is_solid() || self.is_solid() && (e.kind.is_some() || e.start || e.make.is_some()) {
            *self = e;
            return;
        }
        self.kind = e.kind.or(self.kind);
        self.start |= e.start;
        self.make = e.make.or(self.make);
        self.always = e.always.or(self.always);
        self.rotate = e.rotate.or(self.rotate);
        self.angle = e.angle.or(self.angle);
        self.ratio = e.ratio.or(self.ratio);
        self.from = e.from.or(self.from);
        self.to = e.to.or(self.to);
        self.machine = e.machine.or(self.machine);
        self.dark_spacing = e.dark_spacing.or(self.dark_spacing);
        if e.stops.is_some() {
            // The stops shown already had the reversal.
            self.stops = e.stops;
            self.reverse = e.reverse;
        } else {
            self.reverse ^= e.reverse;
        }
    }
}

fn angle_of(g: &Gradient) -> f64 {
    let d = g.to - g.from;
    d.y.atan2(d.x).to_degrees()
}

/// Turn `from` → `to` to `deg`: about their middle when linear, else about
/// the centre.
fn set_angle(g: &mut Gradient, deg: f64) {
    let d = g.to - g.from;
    let u = Vec2::from_angle(deg.to_radians());
    if matches!(g.kind, GradientKind::Linear) {
        let mid = g.from.lerp(g.to, 0.5);
        let half = d.length() / 2.0;
        g.from = mid - u * half;
        g.to = mid + u * half;
    } else {
        g.to = g.from + u * d.length();
    }
}

/// A new stop at `pos` along `g`, in the colour there; `false` when full.
pub(crate) fn insert_stop(g: &mut Gradient, pos: f64) -> bool {
    if g.stops.len() >= MAX_STOPS {
        return false;
    }
    let pos = pos.clamp(0.0, 1.0);
    let (c, opacity) = g.colour(pos);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let colour = c.map(|v| v.round().clamp(0.0, 255.0) as u8);
    let at = g.stops.partition_point(|s| s.pos <= pos);
    g.stops.insert(
        at,
        Stop {
            pos,
            colour,
            opacity,
        },
    );
    true
}

/// The value all of `v` share, if they do.
fn same<T: PartialEq>(mut v: impl Iterator<Item = T>) -> Option<T> {
    let first = v.next()?;
    v.all(|x| x == first).then_some(first)
}

pub(crate) fn differ(ui: &mut Ui) {
    ui.weak("—")
        .on_hover_text("The selected regions differ: editing this sets it on all of them");
}

/// The fields for the selected regions' fills. Returns this frame's edit.
/// Nothing is shown while none of them is filled.
pub(crate) fn fields(
    ui: &mut Ui,
    shown: &[Option<RegionFill>],
    fallback: [u8; 3],
) -> Option<GradientPatch> {
    let first = shown.iter().flatten().find(|f| f.painted().is_some())?;
    let base = first.fill.colour().unwrap_or(fallback);
    let kind = same(shown.iter().map(|f| Type::of_fill(f.as_ref())));
    let mut out = GradientPatch::default();
    crate::theme::form_row(ui, "Type", |ui| {
        let choices = [
            Type::Solid,
            Type::Linear,
            Type::Radial,
            Type::Elliptical,
            Type::Conic,
            Type::Halftone,
        ]
        .map(|t| (Some(t), t.name()));
        if let Some(t) = crate::theme::segmented(ui, kind, &choices) {
            out.kind = t;
        }
        if kind.is_none() {
            differ(ui);
        }
    });
    let gs: Vec<&Gradient> = shown
        .iter()
        .flatten()
        .filter_map(|f| f.gradient.as_deref())
        .collect();
    if let Some(g) = gs.first() {
        // First, where it shows without scrolling (#620: at the owner's
        // screen size it sat below the Inspector's edge).
        skipped_row(ui, shown.len(), &gs, &mut out);
        gradient_rows(ui, &gs, g, &mut out);
    }
    // What this frame shows for the first one tells a real edit from none.
    let before = first.gradient.as_deref();
    let changed = out != GradientPatch::default()
        && (shown.len() > 1 || out.kind.is_some() || out.apply(before, base).as_ref() != before);
    changed.then_some(out)
}

/// `add` within what shows of the pane: a wide row above widens the column
/// past the edge, and anything that wraps with it (#599).
fn fitted(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let width = (ui.clip_rect().right() - ui.cursor().left()).min(ui.available_width());
    ui.scope(|ui| {
        ui.set_max_width(width.max(60.0));
        add(ui);
    });
}

/// `text` wrapped to what shows of the pane.
pub(crate) fn wrapped(ui: &mut Ui, text: impl Into<egui::RichText>) {
    fitted(ui, |ui| {
        ui.add(egui::Label::new(text.into()).wrap());
    });
}

/// The selected regions without a gradient, which its settings skip (#599).
fn skipped_row(ui: &mut Ui, total: usize, gs: &[&Gradient], out: &mut GradientPatch) {
    let n = total - gs.len();
    if n == 0 {
        return;
    }
    let hatched = gs.iter().find(|g| is_hatched(g));
    let what = if hatched.is_some() {
        "Hatch needs a gradient"
    } else {
        "These settings need a gradient"
    };
    let warn = ui.visuals().warn_fg_color;
    wrapped(
        ui,
        egui::RichText::new(format!("{what}: {n} of {total} regions skipped.")).color(warn),
    );
    let label = if n == 1 {
        "Make it a gradient"
    } else {
        "Make them gradients"
    };
    if ui
        .small_button(label)
        .on_hover_text("From its own colour to white, with the hatch of the others")
        .clicked()
    {
        out.make = Some(hatched.map_or((GradientMachine::None, false), |g| {
            (g.machine, g.hatch_always)
        }));
    }
}

fn is_hatched(g: &Gradient) -> bool {
    matches!(g.machine, GradientMachine::Hatch { .. })
}

fn gradient_rows(ui: &mut Ui, gs: &[&Gradient], g: &Gradient, out: &mut GradientPatch) {
    let rotate = same(gs.iter().map(|g| g.rotate_with_shape));
    crate::theme::whole_controls(ui, |ui| {
        let mut r = rotate.unwrap_or(false);
        if crate::theme::checkbox(ui, &mut r, "Rotate with shape")
            .on_hover_text(
                "Follows Rotate and Mirror. Reshaping by dragging points refits the gradient to the new outline.",
            )
            .changed()
        {
            out.rotate = Some(r);
        }
        if rotate.is_none() {
            differ(ui);
        }
        if ui
            .button("Reverse")
            .on_hover_text("Swap the gradient's ends")
            .clicked()
        {
            out.reverse = true;
        }
    });
    crate::theme::form_row(ui, "Angle", |ui| {
        let angle = same(gs.iter().map(|g| angle_of(g)));
        let mut deg = angle.unwrap_or_else(|| angle_of(g));
        if ui
            .add(
                DragValue::new(&mut deg)
                    .update_while_editing(false)
                    .speed(1.0)
                    .suffix("°"),
            )
            .on_hover_text("The gradient's direction in its frame")
            .changed()
        {
            out.angle = Some(deg);
        }
        if angle.is_none() {
            differ(ui);
        }
        let ratios: Vec<f64> = gs
            .iter()
            .filter_map(|g| match g.kind {
                GradientKind::Elliptical { ratio } => Some(ratio),
                _ => None,
            })
            .collect();
        if let Some(r) = ratios.first() {
            ui.label("Ratio");
            let mut pct = *r * 100.0;
            if ui
                .add(
                    DragValue::new(&mut pct)
                        .update_while_editing(false)
                        .range(1.0..=100.0)
                        .suffix(" %"),
                )
                .changed()
            {
                out.ratio = Some(pct / 100.0);
            }
            if same(ratios.iter()).is_none() {
                differ(ui);
            }
        }
    });
    // The handles' places, typed: percent of the region's box, as the
    // handles on the canvas drag them (#642).
    let round = !matches!(g.kind, GradientKind::Linear);
    let (from_name, to_name) = if round {
        ("Centre", "Edge")
    } else {
        ("Start", "End")
    };
    for (name, which) in [(from_name, 0), (to_name, 1)] {
        crate::theme::form_row(ui, name, |ui| {
            let pick = |g: &Gradient| if which == 0 { g.from } else { g.to };
            let shared = |f: fn(Vec2) -> f64| same(gs.iter().map(|g| f(pick(g)).to_bits()));
            let mut at = pick(g);
            let mut edited = false;
            for (axis, get) in [
                ("X", (|p: Vec2| p.x) as fn(Vec2) -> f64),
                ("Y", |p: Vec2| p.y),
            ] {
                let mut pct = get(at) * 100.0;
                let r = ui.add(
                    DragValue::new(&mut pct)
                        .update_while_editing(false)
                        .speed(0.5)
                        .suffix(" %"),
                );
                let r = crate::theme::named(r, &format!("Gradient {} {axis}", name.to_lowercase()));
                if r.changed() {
                    if axis == "X" {
                        at.x = pct / 100.0;
                    } else {
                        at.y = pct / 100.0;
                    }
                    edited = true;
                }
                if shared(get).is_none() {
                    differ(ui);
                }
            }
            if edited {
                if which == 0 {
                    out.from = Some(at);
                } else {
                    out.to = Some(at);
                }
            }
        });
    }
    let shared = same(gs.iter().map(|g| &g.stops)).is_some();
    if !shared {
        ui.horizontal(|ui| {
            ui.label("Stops");
            differ(ui);
        });
    }
    let mut next = g.clone();
    let mut remove = None;
    for (i, s) in next.stops.iter_mut().enumerate() {
        crate::theme::whole_controls(ui, |ui| {
            let sw = crate::theme::swatch(ui, &mut s.colour);
            crate::theme::named(sw, &format!("Stop {} colour", i + 1));
            let mut pos = s.pos * 100.0;
            if ui
                .add(
                    DragValue::new(&mut pos)
                        .update_while_editing(false)
                        .range(0.0..=100.0)
                        .suffix(" %"),
                )
                .on_hover_text("Where the stop sits along the gradient")
                .changed()
            {
                s.pos = (pos / 100.0).clamp(0.0, 1.0);
            }
            let mut op = s.opacity * 100.0;
            if ui
                .add(
                    DragValue::new(&mut op)
                        .update_while_editing(false)
                        .range(0.0..=100.0)
                        .prefix("α ")
                        .suffix(" %"),
                )
                .on_hover_text("The stop's opacity")
                .changed()
            {
                s.opacity = (op / 100.0).clamp(0.0, 1.0);
            }
            if ui
                .small_button("✕")
                .on_hover_text("Delete this stop")
                .clicked()
            {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove.filter(|_| next.stops.len() > 2) {
        next.stops.remove(i);
    }
    next.stops.sort_by(|a, b| a.pos.total_cmp(&b.pos));
    if next.stops.len() < MAX_STOPS
        && ui
            .button("+ Add stop")
            .on_hover_text(
                "A stop halfway along the widest gap; or double-click the line on the canvas",
            )
            .clicked()
    {
        let widest = next
            .stops
            .windows(2)
            .max_by(|a, b| (a[1].pos - a[0].pos).total_cmp(&(b[1].pos - b[0].pos)))
            .map_or(0.5, |w| (w[0].pos + w[1].pos) / 2.0);
        insert_stop(&mut next, widest);
    }
    if next.stops != g.stops {
        out.stops = Some(next.stops);
    }
    machine_rows(ui, gs, g, out);
}

/// The presets every user has: name, colours along the gradient.
fn built_in() -> Vec<(&'static str, Gradient)> {
    let of = |stops: &[(f64, [u8; 3], f64)]| {
        let mut g = Gradient::linear_from([0; 3]);
        g.stops = stops
            .iter()
            .map(|&(pos, colour, opacity)| Stop {
                pos,
                colour,
                opacity,
            })
            .collect();
        g
    };
    let black = [0, 0, 0];
    vec![
        (
            "Black to white",
            of(&[(0.0, black, 1.0), (1.0, [255, 255, 255], 1.0)]),
        ),
        ("Fade out", of(&[(0.0, black, 1.0), (1.0, black, 0.0)])),
        (
            "Sunset",
            of(&[
                (0.0, [60, 20, 90], 1.0),
                (0.5, [220, 80, 70], 1.0),
                (1.0, [255, 205, 110], 1.0),
            ]),
        ),
        (
            "Sky",
            of(&[(0.0, [30, 90, 180], 1.0), (1.0, [205, 230, 250], 1.0)]),
        ),
        (
            "Steel",
            of(&[
                (0.0, [90, 98, 108], 1.0),
                (0.45, [225, 230, 235], 1.0),
                (0.55, [200, 206, 212], 1.0),
                (1.0, [85, 92, 100], 1.0),
            ]),
        ),
    ]
}

/// What a preset keeps of the gradients in the selection, each once: their
/// type and colours (#598).
fn distinct(shown: &[Option<RegionFill>]) -> Vec<Gradient> {
    let mut out: Vec<Gradient> = Vec::new();
    for g in shown
        .iter()
        .flatten()
        .filter(|f| f.painted().is_some())
        .filter_map(|f| f.gradient.as_deref())
    {
        if !out.iter().any(|o| o.kind == g.kind && o.stops == g.stops) {
            out.push(g.clone());
        }
    }
    out
}

/// A gradient's colours along its length, as a small picture.
pub(crate) fn strip(ui: &mut Ui, g: &Gradient) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(egui::vec2(36.0, 12.0), egui::Sense::click());
    paint_strip(
        ui.painter(),
        r,
        g,
        ui.visuals().widgets.noninteractive.bg_stroke,
    );
    resp
}

/// [`strip`], drawn in `r`.
fn paint_strip(p: &egui::Painter, r: egui::Rect, g: &Gradient, outline: egui::Stroke) {
    const N: u16 = 24;
    p.rect_filled(r, 2.0, egui::Color32::WHITE);
    for i in 0..N {
        let (c, a) = g.colour((f64::from(i) + 0.5) / f64::from(N));
        // On white, as it prints.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let [red, green, blue] =
            c.map(|v| (v * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8);
        let w = r.width() / f32::from(N);
        let x = r.left() + f32::from(i) * w;
        p.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x, r.top()),
                egui::pos2(x + w + 0.5, r.bottom()).min(r.max),
            ),
            0.0,
            egui::Color32::from_rgb(red, green, blue),
        );
    }
    p.rect_stroke(r, 2.0, outline, egui::StrokeKind::Inside);
}

/// What a preset sets besides colours.
fn sets(g: &Gradient, with_type: bool) -> &'static str {
    if with_type {
        Type::of(Some(g)).name()
    } else {
        "Colours"
    }
}

/// What picking a preset sets (#598).
fn preset_tip(g: &Gradient, with_type: bool) -> String {
    let sets = sets(g, with_type);
    if with_type {
        format!("{sets}. Picking it sets the colours and this type")
    } else {
        format!("{sets}. Picking it sets the colours only: the gradient keeps its type")
    }
}

/// The Presets menu's text boxes and choices between frames.
#[derive(Debug, Clone, Default)]
struct PresetMenu {
    name: String,
    with_type: bool,
    /// Which of the selection's gradients to save.
    which: usize,
    /// The preset being renamed, and its new name.
    rename: Option<(usize, String)>,
    /// The saved preset last right-clicked: its actions show below the grid.
    focus: Option<usize>,
}

/// Presets ▾: apply one, keep one of the selection's gradients as one, or
/// update, rename or delete one of the user's. A preset sets the colours;
/// each region keeps its own type and ends, unless the preset was saved with
/// its type (#580). Every row shows its colours and type (#598).
pub(crate) fn presets_row(
    ui: &mut Ui,
    shown: &[Option<RegionFill>],
    settings: &mut crate::settings::Settings,
) -> Option<GradientPatch> {
    shown.iter().flatten().find(|f| f.painted().is_some())?;
    let choices = distinct(shown);
    let id = egui::Id::unique("locus.gradient.preset_name");
    let mut state: PresetMenu = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    // The first preset's gradient while the choice no longer exists.
    let which = state.which.min(choices.len().saturating_sub(1));
    let current = choices.get(which).cloned();
    let mut pick: Option<(Gradient, bool)> = None;
    let mut delete = None;
    let mut update = None;
    let mut renamed = None;
    let mut moved: Option<(usize, isize)> = None;
    let mut cancel_rename = false;
    // It holds a text box, so only a click outside or a pick closes it (#570).
    let menu = egui::containers::menu::MenuButton::new("Presets ▾").config(
        egui::containers::menu::MenuConfig::new()
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
    );
    let top = ui.cursor().top();
    let anchor = egui::Rect::from_x_y_ranges(
        ui.cursor().x_range(),
        top..=top + ui.spacing().interact_size.y,
    );
    let room = crate::theme::menu_room(ui.ctx(), Some(anchor));
    menu.ui(ui, |ui| {
        crate::theme::menu_body(ui, room, |ui| {
            ui.set_min_width(240.0);
            let outline = ui.visuals().widgets.noninteractive.bg_stroke;
            let built = built_in();
            let cells: Vec<crate::theme::PresetCell<'_>> = built
                .iter()
                .map(|(name, g)| crate::theme::PresetCell {
                    name,
                    tip: preset_tip(g, false),
                    selected: false,
                })
                .collect();
            let paint = |p: &egui::Painter, r: egui::Rect, i: usize| {
                paint_strip(p, r, &built[i].1, outline)
            };
            if let Some(crate::theme::Click::Pick(i)) =
                crate::theme::preset_grid(ui, &cells, &paint)
            {
                pick = Some((built[i].1.clone(), false));
                ui.close();
            }
            let saved = &settings.library.gradients;
            if !saved.is_empty() {
                ui.separator();
                ui.weak("Yours (right-click for more)");
                let cells: Vec<crate::theme::PresetCell<'_>> = saved
                    .iter()
                    .map(|p| crate::theme::PresetCell {
                        name: &p.name,
                        tip: preset_tip(&p.gradient, p.with_type),
                        selected: false,
                    })
                    .collect();
                let paint = |pt: &egui::Painter, r: egui::Rect, i: usize| {
                    paint_strip(pt, r, &saved[i].gradient, outline);
                };
                let count = saved.len();
                match crate::theme::preset_grid(ui, &cells, &paint) {
                    Some(crate::theme::Click::Pick(i)) => {
                        pick = Some((saved[i].gradient.clone(), saved[i].with_type));
                        ui.close();
                    }
                    // A right-click picks it out, and what can be done with it
                    // shows below, so no menu opens inside this one.
                    Some(crate::theme::Click::More(i)) => state.focus = Some(i),
                    None => {}
                }
                if let Some(i) = state.focus.filter(|i| *i < count && state.rename.is_none()) {
                    ui.horizontal_wrapped(|ui| {
                        ui.weak(format!("{}:", saved[i].name));
                        if let Some(g) = &current
                            && ui
                                .small_button("Update")
                                .on_hover_text(format!(
                                    "Save the {} gradient below over this preset",
                                    Type::of(Some(g)).name()
                                ))
                                .clicked()
                        {
                            update = Some(i);
                        }
                        if ui.small_button("Rename").clicked() {
                            state.rename = Some((i, saved[i].name.clone()));
                        }
                        if ui
                            .add_enabled(i > 0, egui::Button::new("Earlier").small())
                            .on_hover_text("Move it earlier in the list")
                            .on_disabled_hover_text("It is the first")
                            .clicked()
                        {
                            moved = Some((i, -1));
                        }
                        if ui
                            .add_enabled(i + 1 < count, egui::Button::new("Later").small())
                            .on_hover_text("Move it later in the list")
                            .on_disabled_hover_text("It is the last")
                            .clicked()
                        {
                            moved = Some((i, 1));
                        }
                        if ui.small_button("Delete").clicked() {
                            delete = Some(i);
                        }
                    });
                }
                if let Some((i, name)) = state.rename.as_mut() {
                    let i = *i;
                    ui.horizontal(|ui| {
                        ui.weak("Rename to");
                        let r = ui.add(
                            egui::TextEdit::singleline(name)
                                .id(id.with("rename"))
                                .char_limit(crate::settings::MAX_PRESET_NAME)
                                .desired_width(110.0),
                        );
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let esc = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
                        if ui.button("Rename").clicked() || enter {
                            renamed = Some((i, name.clone()));
                        }
                        // Esc leaves the name as it was (#517).
                        if esc {
                            cancel_rename = true;
                        }
                    });
                }
            }
            let Some(g) = &current else { return };
            ui.separator();
            if choices.len() > 1 {
                ui.label("The selected regions differ. Save which?");
                for (i, c) in choices.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let on = strip(ui, c).clicked();
                        let name = Type::of(Some(c)).name();
                        if ui.selectable_label(i == which, name).clicked() || on {
                            state.which = i;
                        }
                    });
                }
            } else {
                ui.horizontal(|ui| {
                    strip(ui, g);
                    ui.weak(Type::of(Some(g)).name());
                });
            }
            let exists = settings
                .library
                .gradients
                .iter()
                .any(|p| p.name == state.name.trim());
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut state.name)
                        .id(id.with("edit"))
                        .hint_text("Save as…")
                        .char_limit(crate::settings::MAX_PRESET_NAME)
                        .desired_width(110.0),
                );
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let save = if exists { "Replace" } else { "Save" };
                if (ui.button(save).clicked() || enter)
                    && settings.keep_gradient(&state.name, g, state.with_type)
                {
                    state.name.clear();
                }
            });
            crate::theme::checkbox(ui, &mut state.with_type, "Colours and type").on_hover_text(
                "Off: the preset sets colours only. On: it also sets the gradient's type.",
            );
            ui.weak(if state.with_type {
                format!(
                    "Saves the colours and the type {}.",
                    Type::of(Some(g)).name()
                )
            } else {
                "Saves the colours only.".to_owned()
            });
            if exists {
                let warn = ui.visuals().warn_fg_color;
                ui.colored_label(warn, "Replaces the preset with this name.");
            }
        });
    });
    if let (Some(i), Some(g)) = (update, &current) {
        settings.library.gradients[i].gradient = g.clone();
    }
    if let Some((i, name)) = renamed
        && settings.rename_gradient(i, &name)
    {
        state.rename = None;
    }
    if let Some(i) = delete {
        settings.library.gradients.remove(i);
        state.rename = None;
        state.focus = None;
    }
    if let Some((i, by)) = moved
        && settings.move_gradient(i, by)
    {
        state.focus = i.checked_add_signed(by);
        state.rename = None;
    }
    if cancel_rename {
        state.rename = None;
    }
    ui.data_mut(|d| d.insert_temp(id, state));
    pick.map(|(g, with_type)| GradientPatch::from_preset(&g, with_type))
}

/// Expand the selected regions' gradients to geometry (one undo step).
pub(crate) fn expand_row(ui: &mut Ui, shown: &[Option<RegionFill>]) -> Option<ExpandGradient> {
    let gs: Vec<&Gradient> = shown
        .iter()
        .flatten()
        .filter(|f| f.painted().is_some())
        .filter_map(|f| f.gradient.as_deref())
        .collect();
    if gs.is_empty() {
        return None;
    }
    let id = egui::Id::unique("locus.gradient.bands");
    let mut n: u32 = ui.data(|d| d.get_temp(id)).unwrap_or(DEFAULT_BANDS);
    let mut out = None;
    crate::theme::whole_controls(ui, |ui| {
        if ui
            .button("Expand to bands")
            .on_hover_text("Replace the gradient with plain curves and solid fills")
            .clicked()
        {
            out = Some(ExpandGradient::Bands(n));
        }
        if ui
            .add(
                DragValue::new(&mut n)
                    .update_while_editing(false)
                    .range(MIN_BANDS..=MAX_BANDS),
            )
            .on_hover_text("How many bands")
            .changed()
        {
            ui.data_mut(|d| d.insert_temp(id, n));
        }
        let hatched = gs
            .iter()
            .any(|g| matches!(g.machine, GradientMachine::Hatch { .. }));
        if hatched
            && ui
                .button("Expand to hatch")
                .on_hover_text("Replace the gradient with its hatch, as plain lines")
                .clicked()
        {
            out = Some(ExpandGradient::Hatch);
        }
    });
    out
}

/// The hatch a gradient starts with.
const HATCH: GradientMachine = GradientMachine::Hatch {
    min_spacing: 0.3,
    max_spacing: 2.0,
    angle: 45.0,
};

/// On machines: nothing, or lines by how dark the gradient is. Power has no
/// machine profile to run on yet, so it is shown off with that reason (ADR
/// 0019 decision 4).
fn machine_rows(ui: &mut Ui, gs: &[&Gradient], g: &Gradient, out: &mut GradientPatch) {
    let shared = same(gs.iter().map(|g| is_hatched(g)));
    crate::theme::form_row(ui, "On machines", |ui| {
        let choices = [(Some(false), "None"), (Some(true), "Hatch")];
        if let Some(Some(on)) = crate::theme::segmented(ui, shared, &choices) {
            out.machine = Some(if on { HATCH } else { GradientMachine::None });
        }
        ui.add_enabled(false, egui::Button::new("Power").small())
            .on_disabled_hover_text(
                "Laser power by darkness needs a machine profile with greyscale support; none of the profiles has it yet.",
            );
        if shared.is_none() {
            differ(ui);
        }
    });
    let GradientMachine::Hatch {
        mut min_spacing,
        mut max_spacing,
        mut angle,
    } = g.machine
    else {
        return;
    };
    // A row each, so every label shows in a narrow pane (#572).
    let field = |ui: &mut Ui, v: &mut f64, tip: &str| {
        ui.add(
            DragValue::new(v)
                .update_while_editing(false)
                .range(0.02..=100.0)
                .speed(0.02)
                .length(crate::theme::units(ui)),
        )
        .on_hover_text(tip)
        .changed()
    };
    let mut a = false;
    let mut b = false;
    let mut c = false;
    egui::Grid::new("locus.gradient.hatch_rows")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Dark spacing");
            a = field(
                ui,
                &mut min_spacing,
                "Between lines where the gradient is darkest",
            );
            ui.end_row();
            ui.label("Light spacing");
            b = field(
                ui,
                &mut max_spacing,
                "Between lines where it is lightest (white has none)",
            );
            ui.end_row();
            ui.label("Hatch angle");
            c = ui
                .add(
                    DragValue::new(&mut angle)
                        .update_while_editing(false)
                        .speed(1.0)
                        .suffix("°"),
                )
                .on_hover_text("The lines' angle")
                .changed();
            ui.end_row();
        });
    if a || b || c {
        if a {
            max_spacing = max_spacing.max(min_spacing);
        } else {
            min_spacing = min_spacing.min(max_spacing);
        }
        out.machine = Some(GradientMachine::Hatch {
            min_spacing,
            max_spacing,
            angle,
        });
    }
    if same(gs.iter().map(|g| g.machine)).is_none() {
        differ(ui);
    }
    let always = same(gs.iter().map(|g| g.hatch_always));
    fitted(ui, |ui| {
        crate::theme::form_row(ui, "Lines", |ui| {
            for (v, label, tip) in [
                (
                    false,
                    "When needed",
                    "Lines where the machine or the format can't draw a gradient; SVG, PDF and PNG keep the gradient",
                ),
                (
                    true,
                    "Always",
                    "Lines in every format, SVG, PDF and PNG too, in place of the gradient",
                ),
            ] {
                if ui
                    .selectable_label(always == Some(v), label)
                    .on_hover_text(tip)
                    .clicked()
                {
                    out.always = Some(v);
                }
            }
            if always.is_none() {
                differ(ui);
            }
        });
    });
}

/// Are a hatched gradient's lines written for this layer and profile? The
/// rule the note, the preview's legend and the canvas share (#599).
pub(crate) fn hatch_written(
    op: &Operation,
    always: bool,
    profile: Option<&MachineProfile>,
) -> bool {
    if crate::views::canvas::hatch_ignored(op) || !op.is_exportable() {
        return false;
    }
    always
        || matches!(op, Operation::Engrave(_))
        || profile.is_some_and(|p| p.machine == MachineKind::Plotter || !p.keeps_fills())
}

/// Why they aren't, on a layer that could draw them.
pub(crate) fn hatch_kept(layer: &str, profile: Option<&MachineProfile>) -> String {
    match profile {
        Some(p) => format!(
            "{layer}'s hatched gradient stays a gradient, with no lines: {} writes {}.",
            p.name,
            p.format.to_uppercase()
        ),
        None => format!(
            "{layer}'s hatched gradient stays a gradient in SVG, PDF and PNG (no machine profile is set); DXF and HPGL draw lines."
        ),
    }
}

/// A layer with hatched gradients in the selection.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HatchUse {
    pub layer: LayerId,
    pub name: String,
    pub op: Operation,
    /// Lines: Always.
    pub always: bool,
    pub regions: usize,
    /// Too dense to make (#620), with the largest spacing that fits.
    pub too_dense: Option<locus_export::gradient_hatch::TooDense>,
}

/// What a hatch note's button asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum HatchFix {
    Operation(LayerId, OperationKind),
    /// Lines: Always, on the selected regions.
    Always,
    /// Dark spacing, mm, on the selected regions (#620).
    DarkSpacing(f64),
}

/// Where one layer's hatch is drawn with the profile in use (#572), and the
/// operations that would draw it when this one doesn't.
pub(crate) fn hatch_note(
    u: &HatchUse,
    profile: Option<&MachineProfile>,
) -> (String, Vec<OperationKind>) {
    let (layer, kind) = (&u.name, u.op.kind());
    if crate::views::canvas::hatch_ignored(&u.op) || !u.op.is_exportable() {
        let machine = profile.map_or(MachineKind::Generic, |p| p.machine);
        let to = [OperationKind::Engrave, OperationKind::Draw]
            .into_iter()
            .filter(|k| machine.offers(*k))
            .collect();
        return (
            format!(
                "{layer} is a {} layer, so this hatch is ignored.",
                kind.name()
            ),
            to,
        );
    }
    if !hatch_written(&u.op, u.always, profile) {
        return (hatch_kept(layer, profile), Vec::new());
    }
    // Never "drawn as lines" when there are none (#620).
    if let Some(e) = u.too_dense {
        return (
            format!(
                "{layer}: too dense to hatch ({} lines), so no lines are drawn or written. A Dark spacing of {:.2} mm fits.",
                e.lines, e.fits
            ),
            Vec::new(),
        );
    }
    let why = match (kind, profile) {
        (OperationKind::Engrave, _) => "an Engrave layer: drawn as lines.".to_owned(),
        (_, Some(p)) if p.machine == MachineKind::Plotter => {
            "your profile is a pen plotter: drawn as lines.".to_owned()
        }
        (_, Some(p)) if !p.keeps_fills() => format!(
            "your profile writes {}: drawn as lines.",
            p.format.to_uppercase()
        ),
        _ => "drawn as lines in every format.".to_owned(),
    };
    (format!("{layer}: {why}"), Vec::new())
}

/// The hatch's note for each use, with a button per way to get the lines.
pub(crate) fn hatch_notes(
    ui: &mut Ui,
    uses: &[HatchUse],
    profile: Option<&MachineProfile>,
) -> Option<HatchFix> {
    let mut out = None;
    let total: usize = uses.iter().map(|u| u.regions).sum();
    for u in uses {
        let (mut text, to) = hatch_note(u, profile);
        if total > 1 {
            let s = if u.regions == 1 { "" } else { "s" };
            text = format!("{} region{s}. {text}", u.regions);
        }
        let warn = ui.visuals().warn_fg_color;
        if let (Some(e), true) = (u.too_dense, hatch_written(&u.op, u.always, profile)) {
            wrapped(ui, egui::RichText::new(text).color(warn));
            fitted(ui, |ui| {
                let set = format!("Set Dark spacing to {:.2} mm", e.fits);
                if ui
                    .small_button(set)
                    .on_hover_text("On the selected regions; their other hatch settings stay")
                    .clicked()
                {
                    out = Some(HatchFix::DarkSpacing(e.fits));
                }
            });
            continue;
        }
        if hatch_written(&u.op, u.always, profile) {
            wrapped(ui, egui::RichText::new(text).weak());
            continue;
        }
        wrapped(ui, egui::RichText::new(text).color(warn));
        fitted(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for k in &to {
                    if ui
                        .small_button(format!("Make it {}", k.name()))
                        .on_hover_text("Change the whole layer's operation")
                        .clicked()
                    {
                        out = Some(HatchFix::Operation(u.layer, *k));
                    }
                }
                let ignored = crate::views::canvas::hatch_ignored(&u.op) || !u.op.is_exportable();
                if !ignored
                    && ui
                        .small_button("Always write lines")
                        .on_hover_text("Lines in every format, in place of the gradient")
                        .clicked()
                {
                    out = Some(HatchFix::Always);
                }
            });
        });
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;

    fn red() -> Gradient {
        Gradient::linear_from([200, 0, 0])
    }

    /// #642: the two handles' places can be typed, each on its own, and
    /// the rest of the gradient stays.
    #[test]
    fn a_handles_place_can_be_set_by_value() {
        let g = red();
        let to = Vec2::new(0.9, 0.2);
        let moved = GradientPatch {
            to: Some(to),
            ..GradientPatch::default()
        }
        .apply(Some(&g), [0, 0, 0])
        .unwrap_or_else(|| panic!("a gradient"));
        assert_eq!((moved.from, moved.to), (g.from, to), "only the end moved");
        assert_eq!(moved.stops, g.stops);
        // Two edits in a frame keep both.
        let mut both = GradientPatch {
            from: Some(Vec2::new(0.1, 0.1)),
            ..GradientPatch::default()
        };
        both.merge(GradientPatch {
            to: Some(to),
            ..GradientPatch::default()
        });
        let g2 = both
            .apply(Some(&g), [0, 0, 0])
            .unwrap_or_else(|| panic!("a gradient"));
        assert_eq!((g2.from, g2.to), (Vec2::new(0.1, 0.1), to));
    }

    /// #436: an edit of one part leaves the rest of each region's gradient
    /// alone, and only choosing a type makes a solid region a gradient.
    #[test]
    fn an_edit_changes_only_its_own_part() {
        let mut blue = Gradient::linear_from([0, 0, 200]);
        blue.kind = GradientKind::Radial;
        let turn = GradientPatch {
            angle: Some(90.0),
            ..GradientPatch::default()
        };
        for g in [red(), blue] {
            let t = turn.apply(Some(&g), [0; 3]).unwrap();
            assert_eq!((t.kind, &t.stops), (g.kind, &g.stops));
            assert!((angle_of(&t) - 90.0).abs() < 1e-9);
        }
        assert_eq!(turn.apply(None, [0; 3]), None, "solid stays solid");
        let conic = GradientPatch {
            kind: Some(Type::Conic),
            ..GradientPatch::default()
        };
        let c = conic.apply(None, [1, 2, 3]).unwrap();
        assert_eq!(c.kind, GradientKind::Conic);
        assert_eq!(c.stops[0].colour, [1, 2, 3]);
        assert_eq!(
            conic.apply(Some(&red()), [0; 3]).unwrap().stops,
            red().stops
        );
        let solid = GradientPatch {
            kind: Some(Type::Solid),
            ..GradientPatch::default()
        };
        assert_eq!(solid.apply(Some(&red()), [0; 3]), None);
    }

    /// Presets are valid, and set colours without moving the ends or, unless
    /// saved with it, the type (#580). A solid region becomes Linear.
    #[test]
    fn presets_keep_the_type_and_the_ends() {
        let kinds = [
            GradientKind::Linear,
            GradientKind::Radial,
            GradientKind::Elliptical { ratio: 0.4 },
            GradientKind::Conic,
        ];
        let mut presets: Vec<_> = built_in().into_iter().map(|(_, g)| (g, false)).collect();
        let mut conic = red();
        conic.kind = GradientKind::Conic;
        presets.extend([(conic.clone(), false), (conic, true)]);
        for (p, with_type) in presets {
            assert!(p.validate().is_ok());
            let patch = GradientPatch::from_preset(&p, with_type);
            for kind in kinds {
                let mut g = Gradient::linear_from([0, 0, 200]);
                g.kind = kind;
                g.from = Vec2::new(0.3, 0.2);
                g.to = Vec2::new(0.4, 0.9);
                let out = patch.apply(Some(&g), [0; 3]).unwrap();
                assert_eq!(out.kind, if with_type { p.kind } else { kind });
                assert_eq!(out.stops, p.stops);
                if !with_type {
                    assert_eq!((out.from, out.to), (g.from, g.to));
                }
            }
            let new = patch.apply(None, [0; 3]).unwrap();
            assert_eq!(new.stops, p.stops);
            assert_eq!(
                new.kind,
                if with_type {
                    p.kind
                } else {
                    GradientKind::Linear
                }
            );
            // After Solid, too.
            let mut held = GradientPatch {
                kind: Some(Type::Solid),
                ..GradientPatch::default()
            };
            held.merge(patch);
            assert_eq!(held.apply(Some(&red()), [0; 3]).unwrap().stops, p.stops);
        }
    }

    /// #570: the Presets menu stays open while its Save as box is clicked
    /// and typed in, saves on Enter, and closes on a pick.
    #[test]
    fn the_presets_menu_keeps_open_for_its_text_box() {
        let ctx = egui::Context::default();
        let mut settings = crate::settings::Settings::default();
        let shown = vec![Some(RegionFill {
            gradient: Some(Box::new(red())),
            ..RegionFill::colour([200, 0, 0])
        })];
        let mut time = 0.0;
        let mut frame = |settings: &mut crate::settings::Settings, events: Vec<egui::Event>| {
            time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 600.0),
                )),
                time: Some(time),
                events,
                ..egui::RawInput::default()
            };
            let mut out = None;
            let _ = ctx
                .run_ui(input, |ui| {
                    out = presets_row(ui, &shown, settings);
                })
                .cleared();
            out
        };
        let click = |at: egui::Pos2| {
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            [
                vec![egui::Event::PointerMoved(at), press(true)],
                vec![press(false)],
                vec![],
                vec![],
            ]
        };
        let edit = egui::Id::unique("locus.gradient.preset_name").with("edit");
        frame(&mut settings, vec![]);
        for e in click(egui::pos2(20.0, 12.0)) {
            frame(&mut settings, e);
        }
        assert!(egui::Popup::is_any_open(&ctx), "opened");
        let at = ctx.read_response(edit).unwrap().rect.center();
        for e in click(at) {
            frame(&mut settings, e);
        }
        assert!(egui::Popup::is_any_open(&ctx), "a click in the box");
        assert!(ctx.memory(|m| m.has_focus(edit)));
        frame(&mut settings, vec![egui::Event::Text("Mine".to_owned())]);
        let enter = |pressed| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut settings, vec![enter(true)]);
        frame(&mut settings, vec![enter(false)]);
        let saved = &settings.library.gradients;
        assert_eq!(saved.len(), 1);
        assert_eq!(
            (saved[0].name.as_str(), saved[0].with_type),
            ("Mine", false)
        );
        // A restart reads it back, from the library file (#571).
        let text = locus_export::library::write(&settings.library);
        let (back, _) = locus_export::library::parse(&text).unwrap();
        assert_eq!(back.gradients, settings.library.gradients);
        // Outside closes it.
        for e in click(egui::pos2(580.0, 580.0)) {
            frame(&mut settings, e);
        }
        assert!(!egui::Popup::is_any_open(&ctx));
    }

    /// #598: in the real menu, with a Linear and a Conic region selected:
    /// both are named, the one picked is the one saved, with its type, and
    /// saving over a name replaces it.
    #[test]
    fn a_mixed_selection_saves_the_gradient_picked() {
        type Texts = Vec<(String, egui::Rect)>;
        type Frame<'a> = dyn FnMut(&mut crate::settings::Settings, Vec<egui::Event>) -> Texts + 'a;
        let ctx = egui::Context::default();
        let mut settings = crate::settings::Settings::default();
        let of = |kind, colour| {
            let mut g = Gradient::linear_from(colour);
            g.kind = kind;
            Some(RegionFill {
                gradient: Some(Box::new(g)),
                ..RegionFill::colour(colour)
            })
        };
        let shown = vec![
            Some(RegionFill::colour([1, 2, 3])),
            of(GradientKind::Linear, [200, 0, 0]),
            of(GradientKind::Conic, [0, 0, 200]),
        ];
        let mut time = 0.0;
        let mut frame = |settings: &mut crate::settings::Settings, events: Vec<egui::Event>| {
            time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 600.0),
                )),
                time: Some(time),
                events,
                ..egui::RawInput::default()
            };
            let out = ctx
                .run_ui(input, |ui| {
                    presets_row(ui, &shown, settings);
                })
                .cleared();
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some((
                        t.galley.text().to_owned(),
                        egui::Rect::from_min_size(t.pos, t.galley.size()),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let click = |at: egui::Pos2| {
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            [
                vec![egui::Event::PointerMoved(at), press(true)],
                vec![press(false)],
                vec![],
                vec![],
            ]
        };
        let edit = egui::Id::unique("locus.gradient.preset_name").with("edit");
        frame(&mut settings, vec![]);
        for e in click(egui::pos2(20.0, 12.0)) {
            frame(&mut settings, e);
        }
        let press = |what: &str, settings: &mut crate::settings::Settings, frame: &mut Frame| {
            let texts = frame(settings, vec![]);
            let at = texts.iter().rfind(|(t, _)| t == what);
            let at = at.unwrap_or_else(|| panic!("{what} in {texts:?}")).1;
            for e in click(at.center()) {
                frame(settings, e);
            }
        };
        let type_name = |settings: &mut crate::settings::Settings, frame: &mut Frame| {
            frame(settings, vec![]);
            let at = ctx.read_response(edit).unwrap().rect.center();
            for e in click(at) {
                frame(settings, e);
            }
            frame(settings, vec![egui::Event::Text("Mine".to_owned())]);
        };
        press("Colours and type", &mut settings, &mut frame);
        press("Conic", &mut settings, &mut frame);
        type_name(&mut settings, &mut frame);
        press("Save", &mut settings, &mut frame);
        let p = settings.library.gradients[0].clone();
        assert_eq!((p.gradient.kind, p.with_type), (GradientKind::Conic, true));
        // Over it, from the other one.
        press("Linear", &mut settings, &mut frame);
        type_name(&mut settings, &mut frame);
        press("Replace", &mut settings, &mut frame);
        assert_eq!(settings.library.gradients.len(), 1);
        let p = settings.library.gradients[0].clone();
        assert_eq!((p.gradient.kind, p.with_type), (GradientKind::Linear, true));
        // Update from the Conic one again.
        press("Conic", &mut settings, &mut frame);
        // A right-click on your own preset shows what can be done with it.
        let texts = frame(&mut settings, vec![]);
        let cell = texts.iter().rfind(|(t, _)| t == "Mine").unwrap().1;
        let at = egui::pos2(cell.center().x, cell.top() - 14.0);
        let secondary = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut settings, vec![egui::Event::PointerMoved(at)]);
        frame(&mut settings, vec![secondary(true)]);
        frame(&mut settings, vec![secondary(false)]);
        press("Update", &mut settings, &mut frame);
        assert_eq!(
            settings.library.gradients[0].gradient.kind,
            GradientKind::Conic
        );
    }

    /// #598: renaming keeps names unique and valid.
    #[test]
    fn presets_are_renamed() {
        let mut s = crate::settings::Settings::default();
        assert!(s.keep_gradient("A", &red(), true) && s.keep_gradient("B", &red(), false));
        assert!(!s.rename_gradient(0, "B") && !s.rename_gradient(0, "  "));
        assert!(!s.rename_gradient(9, "C"));
        assert!(s.rename_gradient(0, " C ") && s.rename_gradient(0, "C"));
        assert_eq!(s.library.gradients[0].name, "C");
        assert!(s.library.gradients[0].with_type);
    }

    /// #892: in the narrowest pane the gradient's rows wrap whole.
    #[test]
    fn rows_wrap_whole_controls_in_a_narrow_pane() {
        use crate::testutil::{assert_whole, narrow_texts};
        let mut g = red();
        g.machine = HATCH;
        insert_stop(&mut g, 0.5);
        let shown = [Some(RegionFill {
            gradient: Some(Box::new(g)),
            ..RegionFill::colour([200, 0, 0])
        })];
        let texts = narrow_texts(|ui| {
            fields(ui, &shown, [0; 3]);
            expand_row(ui, &shown);
        });
        assert_whole(
            &texts,
            &[
                "Rotate with shape",
                "Reverse",
                "✕",
                "Expand to bands",
                "Expand to hatch",
            ],
        );
        let over: Vec<_> = texts
            .iter()
            .filter(|t| t.1 > crate::testutil::NARROWEST)
            .collect();
        assert!(over.is_empty(), "cut off: {over:?}");
    }

    /// Held edits build up; Reverse twice is nothing; solid drops the rest.
    #[test]
    fn edits_merge() {
        let reverse = GradientPatch {
            reverse: true,
            ..GradientPatch::default()
        };
        let mut p = reverse.clone();
        let r = p.apply(Some(&red()), [0; 3]).unwrap();
        assert_eq!(r.stops[0].colour, [255, 255, 255]);
        assert!(r.validate().is_ok());
        p.merge(reverse);
        assert_eq!(p.apply(Some(&red()), [0; 3]), Some(red()));
        p.merge(GradientPatch {
            kind: Some(Type::Solid),
            ..GradientPatch::default()
        });
        assert_eq!(p.apply(Some(&red()), [0; 3]), None);
        p.merge(GradientPatch {
            kind: Some(Type::Linear),
            ..GradientPatch::default()
        });
        assert_eq!(p.apply(None, [200, 0, 0]), Some(red()));
    }

    #[test]
    fn inserted_stops_take_the_colour_there() {
        let mut g = Gradient::linear_from([0, 0, 0]);
        assert!(insert_stop(&mut g, 0.5));
        assert_eq!(g.stops[1].colour, [128, 128, 128]);
        assert!(g.validate().is_ok());
        while insert_stop(&mut g, 0.3) {}
        assert_eq!(g.stops.len(), MAX_STOPS);
        assert!(g.validate().is_ok());
    }

    /// #572: next to Hatch, what it does here: on this layer, with this
    /// profile.
    #[test]
    fn the_hatch_note_fits_the_layer_and_the_profile() {
        let find = |id: &str, format: &str| {
            let mut p = locus_export::profile::find(id, &[]).unwrap();
            p.format = format.to_owned();
            p
        };
        let cut = OperationKind::Cut.default_operation();
        let u = |name: &str, op: Operation, always: bool| HatchUse {
            layer: locus_doc::Document::default_layer(),
            name: name.to_owned(),
            op,
            always,
            regions: 1,
            too_dense: None,
        };
        let (text, to) = hatch_note(&u("Layer 1", cut, false), None);
        assert_eq!(text, "Layer 1 is a Cut layer, so this hatch is ignored.");
        assert_eq!(to, [OperationKind::Engrave, OperationKind::Draw]);
        // Only what the machine can run.
        let (_, to) = hatch_note(&u("L", cut, false), Some(&find("cricut", "svg")));
        assert!(!to.contains(&OperationKind::Engrave), "{to:?}");
        let says = |op: OperationKind, p: Option<&MachineProfile>| {
            let (t, to) = hatch_note(&u("L", op.default_operation(), false), p);
            assert!(to.is_empty());
            t
        };
        let dxf = find("lightburn", "dxf");
        assert!(says(OperationKind::Draw, Some(&dxf)).contains("writes DXF: drawn"));
        let svg = find("generic-svg", "svg");
        assert!(says(OperationKind::Draw, Some(&svg)).contains("writes SVG"));
        assert!(says(OperationKind::Draw, Some(&svg)).contains("stays a gradient"));
        for p in [None, Some(&svg)] {
            let draw = OperationKind::Draw.default_operation();
            let (t, _) = hatch_note(&u("L", draw, true), p);
            assert!(t.contains("lines in every format"), "{t}");
        }
        assert!(says(OperationKind::Draw, None).contains("no machine profile"));
        assert!(says(OperationKind::Engrave, None).contains("drawn as lines"));
    }

    /// #572: choosing Hatch works with one region and with two, in a narrow
    /// pane too, and shows the spacing rows.
    #[test]
    fn choosing_hatch_shows_its_rows() {
        for (n, width) in [(1, 320.0), (2, 320.0), (1, 150.0), (2, 150.0)] {
            let ctx = egui::Context::default();
            let mut shown: Vec<Option<RegionFill>> = (0..n)
                .map(|i| {
                    Some(RegionFill {
                        gradient: Some(Box::new(Gradient::linear_from([i * 90, 0, 0]))),
                        ..RegionFill::colour([0, 0, 0])
                    })
                })
                .collect();
            let mut time = 0.0;
            // A frame: the edit, and every text drawn with its place.
            let mut frame = |shown: &[Option<RegionFill>], events: Vec<egui::Event>| {
                time += 0.1;
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 900.0),
                    )),
                    time: Some(time),
                    events,
                    ..egui::RawInput::default()
                };
                let mut edit = None;
                let out = ctx
                    .run_ui(input, |ui| edit = fields(ui, shown, [0; 3]))
                    .cleared();
                let mut texts = Vec::new();
                for s in &out.shapes {
                    if let egui::Shape::Text(t) = &s.shape {
                        let at = egui::Rect::from_min_size(t.pos, t.galley.size());
                        texts.push((t.galley.text().to_owned(), at));
                    }
                }
                (edit, texts)
            };
            let find = |texts: &[(String, egui::Rect)], what: &str| {
                texts.iter().find(|(t, _)| t == what).map(|(_, r)| *r)
            };
            frame(&shown, vec![]);
            let (_, texts) = frame(&shown, vec![]);
            assert!(find(&texts, "Dark spacing").is_none());
            let at = find(&texts, "Hatch").unwrap().center();
            assert!(at.x < width, "Hatch is in the pane: {n} {width} {at:?}");
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let mut edit = None;
            for e in [
                vec![egui::Event::PointerMoved(at)],
                vec![press(true)],
                vec![press(false)],
                vec![],
            ] {
                edit = edit.or(frame(&shown, e).0);
            }
            let edit = edit.unwrap();
            for f in shown.iter_mut().flatten() {
                let g = edit.apply(f.gradient.as_deref(), [0; 3]).unwrap();
                assert_eq!(g.machine, HATCH);
                f.gradient = Some(Box::new(g));
            }
            frame(&shown, vec![]);
            let (_, texts) = frame(&shown, vec![]);
            for label in ["Dark spacing", "Light spacing", "Hatch angle"] {
                let at = find(&texts, label).unwrap();
                assert!(at.right() <= width, "{label} at {at:?} in {width}");
            }
        }
    }

    /// #599: with a solid and an empty region selected too, the Inspector
    /// says they're skipped, and Make them gradients gives all the hatch.
    #[test]
    fn regions_without_a_gradient_are_named_and_made_gradients() {
        let mut g = red();
        g.machine = HATCH;
        let shown = [
            Some(RegionFill {
                gradient: Some(Box::new(g)),
                ..RegionFill::colour([200, 0, 0])
            }),
            Some(RegionFill::colour([0, 0, 200])),
            None,
        ];
        for width in [320.0, 150.0] {
            let ctx = egui::Context::default();
            let mut texts = Vec::new();
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 900.0),
                    )),
                    ..egui::RawInput::default()
                };
                let use_ = HatchUse {
                    layer: locus_doc::Document::default_layer(),
                    name: "Layer 1".to_owned(),
                    op: OperationKind::Draw.default_operation(),
                    always: false,
                    regions: 1,
                    too_dense: None,
                };
                let svg = locus_export::profile::find("generic-svg", &[]).unwrap();
                let out = ctx
                    .run_ui(input, |ui| {
                        fields(ui, &shown, [0; 3]);
                        hatch_notes(ui, std::slice::from_ref(&use_), Some(&svg));
                    })
                    .cleared();
                texts = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => {
                            Some((t.galley.text().to_owned(), t.pos.x + t.galley.size().x))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
            }
            for what in [
                "2 of 3 regions skipped",
                "Make them gradients",
                "stays a gradient",
                "Always",
            ] {
                let (_, right) = texts.iter().find(|(t, _)| t.contains(what)).unwrap();
                assert!(*right <= width, "{what} ends at {right} in {width}");
            }
        }
        // #620: too dense says so, never "drawn as lines", with a button
        // that fits, in a narrow pane too.
        for width in [320.0, 150.0] {
            let ctx = egui::Context::default();
            let dense = HatchUse {
                layer: locus_doc::Document::default_layer(),
                name: "Layer 1".to_owned(),
                op: OperationKind::Draw.default_operation(),
                always: true,
                regions: 1,
                too_dense: Some(locus_export::gradient_hatch::TooDense {
                    lines: 848_528,
                    fits: 0.35,
                }),
            };
            let mut texts = Vec::new();
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 900.0),
                    )),
                    ..egui::RawInput::default()
                };
                let out = ctx
                    .run_ui(input, |ui| {
                        hatch_notes(ui, std::slice::from_ref(&dense), None);
                    })
                    .cleared();
                texts = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => {
                            Some((t.galley.text().to_owned(), t.pos.x + t.galley.size().x))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
            }
            assert!(texts.iter().all(|(t, _)| !t.contains("drawn as lines")));
            for what in [
                "too dense to hatch (848528 lines)",
                "Set Dark spacing to 0.35 mm",
            ] {
                let (_, right) = texts.iter().find(|(t, _)| t.contains(what)).unwrap();
                assert!(*right <= width, "{what} ends at {right} in {width}");
            }
        }
        // With the hatch's Lines setting too, or its canvas label says it
        // isn't drawn while the other's is (#620).
        let make = GradientPatch {
            make: Some((HATCH, true)),
            ..GradientPatch::default()
        };
        let made = make.apply(None, [0, 0, 200]).unwrap();
        assert_eq!(
            (made.machine, made.hatch_always, made.stops[0].colour),
            (HATCH, true, [0, 0, 200])
        );
        let kept = make.apply(Some(&red()), [0; 3]).unwrap();
        assert_eq!(kept, red(), "a gradient is left as it is");
    }
}
