// SPDX-License-Identifier: AGPL-3.0-or-later
//! Making a colour scheme (#623, #1085): points on a colour wheel that hold
//! a rule, or the colours seen in the selection or the whole drawing. The
//! colours show before anything is saved; saving makes an ordinary scheme of
//! the library, so nothing here touches the document.

use crate::state::AppState;
use crate::theme;
use crate::views::colour_wheel::{self, Dot, Turned, Wheel, from_hsl, to_hsl};
use crate::views::colours::{clean, hex_box};
use egui::{ComboBox, RichText, TextEdit, Ui};
use locus_doc::style::Stroke;
use locus_doc::{EntityId, Operation};
use locus_export::library::{LibColour, MAX_NAME, MAX_SCHEME_COLOURS};
use locus_region::RegionKey;
use std::collections::{BTreeMap, BTreeSet};

/// Channels of two colours no further apart than this make them one, as
/// Auto trace's picked colours do (it holds only 16, so isn't used here).
const SAME: u8 = 4;

/// Channels closer together than this have no hue to speak of.
const GREY: u8 = 8;

/// The colour a maker starts from until one has been used.
pub(super) const START: [u8; 3] = [31, 111, 209];

/// The most colours that each get a point and a hex box of their own; of
/// more, the wheel shows the most used and the one chosen.
const OWN: usize = 16;

/// Light to dark's lightness steps.
const STEPS: [f64; 5] = [0.85, 0.68, 0.5, 0.32, 0.16];

/// The names on screen, in order.
pub(super) const RULES: [(&str, Rule); 6] = [
    ("Opposite", Rule::Opposite),
    ("Neighbours", Rule::Neighbours),
    ("Three spaced", Rule::Three),
    ("Four spaced", Rule::Four),
    ("Light to dark", Rule::LightToDark),
    ("Move each freely", Rule::Free),
];

const NO_HUE: &str = "Greys, black and white have no hue: drag a point outwards to give it one.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    Opposite,
    Neighbours,
    Three,
    Four,
    LightToDark,
    Free,
}

impl Rule {
    fn name(self) -> &'static str {
        RULES
            .iter()
            .find(|(_, r)| *r == self)
            .map_or("Scheme", |(name, _)| name)
    }

    /// Each point's turn of the hue from the start colour.
    fn turns(self) -> &'static [f64] {
        match self {
            Rule::Opposite => &[0.0, 180.0],
            Rule::Neighbours => &[-30.0, 0.0, 30.0],
            Rule::Three => &[0.0, 120.0, 240.0],
            Rule::Four => &[0.0, 90.0, 180.0, 270.0],
            Rule::LightToDark | Rule::Free => &[0.0],
        }
    }

    /// Where the start colour sits among the points.
    fn home(self) -> usize {
        usize::from(self == Rule::Neighbours)
    }
}

/// One colour of the set. The hue, strength and lightness are kept beside
/// the colour, so that at black, white or grey the hue doesn't jump to red.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Swatch {
    h: f64,
    s: f64,
    l: f64,
    pub rgb: [u8; 3],
}

impl Swatch {
    fn at(h: f64, s: f64, l: f64) -> Self {
        let h = h.rem_euclid(360.0);
        Self {
            h,
            s,
            l,
            rgb: from_hsl(h, s, l),
        }
    }

    /// A colour given as it is: a grey keeps the hue it had (`was`).
    fn typed(rgb: [u8; 3], was: f64) -> Self {
        let (h, s, l) = to_hsl(rgb);
        let h = if s == 0.0 { was } else { h };
        Self { h, s, l, rgb }
    }
}

/// The set that `rule` makes with `p` as its point `at`, and which point
/// `p` then is. Light to dark has one: `p` takes the step nearest its
/// lightness, so it is in the set.
pub(super) fn lay(rule: Rule, at: usize, p: Swatch) -> (Vec<Swatch>, usize) {
    if rule == Rule::Free {
        return (vec![p], 0);
    }
    if rule == Rule::LightToDark {
        let near = (0..STEPS.len())
            .min_by(|&a, &b| (STEPS[a] - p.l).abs().total_cmp(&(STEPS[b] - p.l).abs()))
            .unwrap_or(2);
        let shade = |(i, &step): (usize, &f64)| match i == near {
            true => p,
            false => Swatch::at(p.h, p.s, step),
        };
        return (STEPS.iter().enumerate().map(shade).collect(), near);
    }
    let turns = rule.turns();
    let at = at.min(turns.len() - 1);
    let one = |(i, &turn): (usize, &f64)| match i == at {
        true => p,
        false => Swatch::at(p.h + turn - turns[at], p.s, p.l),
    };
    (turns.iter().enumerate().map(one).collect(), at)
}

/// A click in another window keeps what was typed in a box here, as in the
/// floating Inspector (#1081): the box is left, and gives its value, before
/// the click can change what it shows.
fn leaves_its_box(ui: &Ui) {
    let away = !ui.ctx().embed_viewports() && ui.input(|i| i.viewport().focused == Some(false));
    if away
        && ui.ctx().text_edit_focused()
        && let Some(id) = ui.memory(|m| m.focused())
    {
        ui.memory_mut(|m| m.surrender_focus(id));
    }
}

fn is_grey(rgb: [u8; 3]) -> bool {
    let [r, g, b] = rgb;
    r.max(g).max(b) - r.min(g).min(b) < GREY
}

/// Colours gathered from a drawing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Gathered {
    /// Most used first.
    pub colours: Vec<[u8; 3]>,
    /// How many were left out as near-identical to one that is kept.
    pub joined: usize,
    /// How many didn't fit in a scheme.
    pub cut: usize,
}

/// The most used first, near-identical ones joined, at most a scheme's.
pub(super) fn gather(uses: &BTreeMap<[u8; 3], usize>) -> Gathered {
    let mut all: Vec<_> = uses.iter().collect();
    all.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let mut out = Gathered::default();
    for (&c, _) in all {
        let same = |k: &[u8; 3]| (0..3).all(|i| k[i].abs_diff(c[i]) <= SAME);
        // A full list is kept, so each is compared with that many at most.
        if out.colours.iter().any(same) {
            out.joined += 1;
        } else if out.colours.len() == MAX_SCHEME_COLOURS {
            out.cut += 1;
        } else {
            out.colours.push(c);
        }
    }
    out
}

/// What the canvas shows, colour by colour, with how many things show it: a
/// layer's colour once, however many objects take it. With `selection`, only
/// what is selected.
pub(super) fn colours_seen(app: &AppState, selection: bool) -> BTreeMap<[u8; 3], usize> {
    let sk = &app.doc.sketcher;
    let doc = sk.document();
    let picked: BTreeSet<EntityId> = app.selection.items.iter().collect();
    let areas: &BTreeSet<RegionKey> = &app.selection.regions.selected;
    let wanted = |id: EntityId| !selection || picked.contains(&id);
    let mut uses: BTreeMap<[u8; 3], usize> = BTreeMap::new();
    let mut add = |c: [u8; 3]| *uses.entry(c).or_default() += 1;

    let model = locus_export::pipeline::collect_visible(
        doc,
        sk.regions(),
        sk.region_fills(),
        sk.knocked_out(),
    );
    for layer in &model.layers {
        let mut by_layer = false;
        for path in &layer.paths {
            let sources = |id: EntityId| {
                wanted(id)
                    || model
                        .results
                        .get(&id)
                        .is_some_and(|s| s.iter().any(|&i| wanted(i)))
            };
            if !path.segs.iter().any(|s| sources(s.entity)) {
                continue;
            }
            let own = path.segs.first().is_some_and(|s| {
                let style = layer.styles.get(&s.entity);
                style.is_some_and(|s| s.stroke != Stroke::ByLayer)
            });
            let c = layer.paint(path).stroke;
            if !own && path.paint.is_none() && c == layer.colour {
                by_layer = true;
            } else {
                add(c);
            }
        }
        if by_layer {
            add(layer.colour);
        }
    }

    // Lines of a Reference layer are seen, and aren't in the model.
    for (id, e) in doc.entities().iter() {
        let Some(layer) = doc.layer(e.layer) else {
            continue;
        };
        if layer.visible
            && layer.operation == Operation::Reference
            && !e.construction
            && !e.style.stroke_off
            && !matches!(e.geom, locus_doc::Geom::Point { .. })
            && wanted(id)
        {
            add(match e.style.stroke {
                Stroke::Colour(c) => c,
                Stroke::ByLayer => layer.colour,
            });
        }
    }

    // What a boolean replaces isn't painted (SPEC §6.3), and a piece of
    // faces is painted once: as the export does it.
    let regions = sk.regions();
    let replaced = locus_doc::boolean::replaced(doc, regions);
    let knocked = sk.knocked_out();
    for (i, fill) in sk.region_fills().iter().enumerate() {
        let Some(fill) = fill else { continue };
        if replaced.regions.contains(&regions[i].key) {
            continue;
        }
        let Some((region, left)) = replaced.pieces.painted(regions, i, knocked) else {
            continue;
        };
        if left.is_some_and(|area| area.loops.is_empty()) {
            continue;
        }
        let shown = locus_doc::regions::layer_of(doc, region)
            .and_then(|l| doc.layer(l))
            .is_some_and(|l| l.visible);
        let outline = || region.outer.edges.iter().map(|e| EntityId::new(e.source));
        let picked_too =
            !selection || areas.contains(&region.key) || outline().all(|id| picked.contains(&id));
        if !shown || !picked_too {
            continue;
        }
        match (&fill.gradient, fill.painted()) {
            (Some(g), _) => g.stops.iter().for_each(|s| add(s.colour)),
            (None, Some(c)) => add(c),
            (None, None) => {}
        }
    }
    uses
}

/// Where a new scheme's colours come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Colour,
    Selection,
    Drawing,
}

const SOURCES: [(&str, Source); 3] = [
    ("A colour", Source::Colour),
    ("The selection", Source::Selection),
    ("The drawing", Source::Drawing),
];

/// The "Make a scheme" window's contents, while it is open.
#[derive(Debug)]
pub(super) struct Maker {
    from: Source,
    rule: Rule,
    /// Every colour of the set, in the order it is saved.
    set: Vec<Swatch>,
    chosen: usize,
    /// The set still follows the selection or the drawing: nothing of it
    /// has been changed here.
    follows: bool,
    /// What was gathered, and for which drawing and selection.
    seen: Option<(Seen, Gathered)>,
    /// The name typed, if one was.
    name: Option<String>,
    wheel: Wheel,
    /// The drawing last seen, to know when another takes its place.
    drawing: Option<u64>,
    /// The height of everything but the wheel, as last drawn.
    rest: Option<f32>,
}

type Seen = (u64, bool, Vec<EntityId>, BTreeSet<RegionKey>);

impl Default for Maker {
    fn default() -> Self {
        Self::new(START)
    }
}

/// A scheme to be saved: its name and its colours.
#[derive(Debug)]
pub(super) struct Made {
    pub name: String,
    pub colours: Vec<LibColour>,
}

/// What ends the panel.
#[derive(Debug)]
pub(super) enum Done {
    Save(Made),
    Cancel,
}

impl Maker {
    /// Three spaced from `colour`.
    pub fn new(colour: [u8; 3]) -> Self {
        let (set, chosen) = lay(Rule::Three, 0, Swatch::typed(colour, 0.0));
        Self {
            from: Source::Colour,
            rule: Rule::Three,
            set,
            chosen,
            follows: false,
            seen: None,
            name: None,
            wheel: Wheel::default(),
            drawing: None,
            rest: None,
        }
    }

    /// The chosen colour, for the next maker to start from.
    pub fn colour(&self) -> Option<[u8; 3]> {
        self.set.get(self.chosen).map(|p| p.rgb)
    }

    fn start_from(&mut self, from: Source) {
        self.from = from;
        self.follows = from != Source::Colour;
        self.seen = None;
        if self.set.is_empty() && from == Source::Colour {
            self.rule = Rule::Three;
            (self.set, self.chosen) = lay(Rule::Three, 0, Swatch::typed(START, 0.0));
        }
    }

    /// A rule takes the chosen colour as its start.
    fn set_rule(&mut self, rule: Rule) {
        let Some(&p) = self.set.get(self.chosen) else {
            return;
        };
        if rule == self.rule {
            return;
        }
        self.rule = rule;
        self.follows = false;
        if rule != Rule::Free {
            (self.set, self.chosen) = lay(rule, rule.home(), p);
        }
    }

    /// Point `i` becomes `p`; with a rule, the others go with it.
    fn put(&mut self, i: usize, p: Swatch) {
        if i >= self.set.len() {
            return;
        }
        self.follows = false;
        if self.rule == Rule::Free {
            self.set[i] = p;
            self.chosen = i;
        } else {
            (self.set, self.chosen) = lay(self.rule, i, p);
        }
    }

    /// Follows the selection or the drawing.
    fn gather_from(&mut self, app: &AppState) {
        if !self.follows {
            return;
        }
        let selection = self.from == Source::Selection;
        let (items, areas) = match selection {
            true => (
                app.selection.items.iter().collect(),
                app.selection.regions.selected.clone(),
            ),
            false => (Vec::new(), BTreeSet::new()),
        };
        let now: Seen = (app.doc.scene_stamp, selection, items, areas);
        // A drag changes the drawing every frame: gather once, after it.
        let stale = self
            .seen
            .as_ref()
            .is_none_or(|(was, _)| was.1 != selection || (*was != now && !app.tools.dragging));
        if !stale {
            return;
        }
        let got = gather(&colours_seen(app, selection));
        self.set = got.colours.iter().map(|&c| Swatch::typed(c, 0.0)).collect();
        self.chosen = 0;
        self.rule = Rule::Free;
        self.seen = Some((now, got));
    }

    /// The name the scheme gets if none is typed.
    fn offered(&self) -> &'static str {
        match self.from {
            Source::Selection => "Selection",
            Source::Drawing => "Drawing",
            Source::Colour if self.rule == Rule::Free => "Scheme",
            Source::Colour => self.rule.name(),
        }
    }

    fn made(&self) -> Made {
        let typed = self.name.as_deref().map(clean).unwrap_or_default();
        Made {
            name: match typed.is_empty() {
                true => self.offered().to_owned(),
                false => typed,
            },
            colours: self
                .set
                .iter()
                .map(|p| LibColour {
                    name: String::new(),
                    rgb: p.rgb,
                })
                .collect(),
        }
    }

    /// The points the wheel shows, by their place in the set.
    fn shown(&self) -> Vec<usize> {
        if self.rule == Rule::LightToDark {
            return vec![self.chosen];
        }
        let mut shown: Vec<usize> = (0..self.set.len().min(OWN)).collect();
        if self.chosen >= OWN {
            shown.push(self.chosen);
        }
        shown
    }

    /// The window's contents; `Some` once it is to be saved or closed.
    pub fn ui(&mut self, ui: &mut Ui, app: &AppState, room: bool) -> Option<Done> {
        leaves_its_box(ui);
        self.other_drawing(app.doc.generation);
        let tall = ui.available_height();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::follow_focus_in(ui, |ui| self.panel(ui, app, room, tall))
            })
            .inner
    }

    /// New or Open: what came from the last drawing is gathered again.
    fn other_drawing(&mut self, drawing: u64) {
        if self
            .drawing
            .replace(drawing)
            .is_some_and(|was| was != drawing)
            && self.from != Source::Colour
        {
            self.follows = true;
            self.seen = None;
        }
    }

    fn panel(&mut self, ui: &mut Ui, app: &AppState, room: bool, tall: f32) -> Option<Done> {
        let top = ui.cursor().top();
        self.choices_ui(ui);
        self.gather_from(app);
        let was = self.clone_set();
        if self.set.is_empty() {
            ui.add_space(4.0);
            ui.weak(match self.from {
                Source::Selection => "Nothing selected shows a colour.",
                _ => "The drawing shows no colour.",
            });
            return ui.button("Cancel").clicked().then_some(Done::Cancel);
        }
        // The wheel takes the height the rest leaves it.
        let side = self.rest.map_or(colour_wheel::SIZE, |rest| {
            (tall - rest).clamp(colour_wheel::LEAST, colour_wheel::MOST)
        });
        let side = side.min(ui.available_width()).max(colour_wheel::LEAST);
        let turned = self.wheel_ui(ui, side);
        let lightness = self.slider_ui(ui);
        self.notes_ui(ui);
        let (typed, picked) = self.squares_ui(ui);
        // The boxes first: a value left in one by this very press was typed
        // before the press did anything.
        if let Some((i, rgb)) = typed {
            let was = self.set.get(i).map_or(0.0, |p| p.h);
            self.put(i, Swatch::typed(rgb, was));
        }
        if let Some(l) = lightness
            && let Some(&p) = self.set.get(self.chosen)
        {
            self.put(self.chosen, Swatch::at(p.h, p.s, l));
        }
        if let Some((point, to)) = turned {
            match (to, self.set.get(point).copied()) {
                (Some((h, s)), Some(p)) => self.put(point, Swatch::at(h, s, p.l)),
                _ if self.rule != Rule::LightToDark => self.chosen = point,
                _ => {}
            }
        }
        if let Some(i) = picked
            && self.rule != Rule::LightToDark
        {
            self.chosen = i.min(self.set.len().saturating_sub(1));
        }
        // The wheel was drawn before what this frame changed.
        if was != self.clone_set() {
            ui.ctx().request_repaint();
        }
        let done = self.end_ui(ui, room);
        let rest = ui.min_rect().bottom() - top - side;
        if self.rest.is_none_or(|was| (was - rest).abs() > 0.5) {
            self.rest = Some(rest);
            ui.ctx().request_repaint();
        }
        done
    }

    /// The chosen point and its colour, to tell whether a frame changed them.
    fn clone_set(&self) -> (usize, Option<Swatch>, usize) {
        (
            self.chosen,
            self.set.get(self.chosen).copied(),
            self.set.len(),
        )
    }

    fn choices_ui(&mut self, ui: &mut Ui) {
        let (mut from, mut rule) = (None, None);
        ui.columns(2, |cols| {
            let ui = &mut cols[0];
            let label = ui.label("Start from");
            let now = SOURCES.iter().find(|(_, s)| *s == self.from);
            let combo = ComboBox::from_id_salt("locus.colours.from")
                .width(ui.available_width())
                .truncate()
                .selected_text(now.map_or("", |(name, _)| name));
            theme::pick_one(combo, ui, |ui| {
                for (name, source) in SOURCES {
                    // Taking the same one again follows it afresh.
                    if ui.selectable_label(source == self.from, name).clicked() {
                        from = Some(source);
                    }
                }
            })
            .response
            .labelled_by(label.id);
            let ui = &mut cols[1];
            let label = ui.label("Rule");
            ui.add_enabled_ui(!self.set.is_empty(), |ui| {
                let combo = ComboBox::from_id_salt("locus.colours.rule")
                    .width(ui.available_width())
                    .truncate()
                    .selected_text(self.rule.name());
                theme::pick_one(combo, ui, |ui| {
                    for (name, r) in RULES {
                        if ui.selectable_label(r == self.rule, name).clicked() {
                            rule = Some(r);
                        }
                    }
                })
                .response
                .labelled_by(label.id);
            });
        });
        if let Some(from) = from {
            self.start_from(from);
        }
        if let Some(rule) = rule {
            self.set_rule(rule);
        }
    }

    /// The point chosen or moved, by its place in the set.
    fn wheel_ui(&mut self, ui: &mut Ui, side: f32) -> Option<(usize, Option<(f64, f64)>)> {
        let shown = self.shown();
        let dots: Vec<Dot> = shown
            .iter()
            .filter_map(|&i| self.set.get(i))
            .map(|p| Dot {
                hue: p.h,
                strength: p.s,
                colour: p.rgb,
            })
            .collect();
        let chosen = shown.iter().position(|&i| i == self.chosen).unwrap_or(0);
        let (resp, turned) = ui
            .vertical_centered(|ui| self.wheel.ui(ui, &dots, chosen, side))
            .inner;
        if let Some(p) = self.set.get(self.chosen) {
            let said = format!(
                "Colour wheel. Point {} of {}, {}, hue {:.0} degrees, strength {:.0}%",
                self.chosen + 1,
                self.set.len(),
                theme::hex(p.rgb),
                p.h,
                p.s * 100.0
            );
            let on = ui.is_enabled();
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, on, said.clone()));
            theme::named(resp, &said);
        }
        let Turned { point, to } = turned?;
        shown.get(point).map(|&i| (i, to))
    }

    /// Dark to Light; the new lightness once it is moved.
    fn slider_ui(&self, ui: &mut Ui) -> Option<f64> {
        let mut l = self.set.get(self.chosen)?.l;
        let mut moved = false;
        ui.add_enabled_ui(self.rule != Rule::LightToDark, |ui| {
            ui.horizontal(|ui| {
                ui.label("Dark");
                ui.spacing_mut().slider_width = (ui.available_width() - 48.0).max(60.0);
                let slider = egui::Slider::new(&mut l, 0.0..=1.0).show_value(false);
                let resp = theme::slider(ui, slider);
                moved = resp.changed();
                theme::named(resp, "Lightness");
                ui.label("Light");
            });
        });
        moved.then_some(l)
    }

    fn notes_ui(&self, ui: &mut Ui) {
        let turning = !matches!(self.rule, Rule::Free | Rule::LightToDark);
        if turning && self.colour().is_some_and(is_grey) {
            ui.weak(NO_HUE);
        }
        if self.from != Source::Colour
            && self.rule == Rule::Free
            && let Some((_, got)) = &self.seen
        {
            if got.joined > 0 {
                ui.weak(format!("Near-identical colours joined: {}.", got.joined));
            }
            if got.cut > 0 {
                ui.weak(format!(
                    "A scheme holds {MAX_SCHEME_COLOURS}: the {} least used are left out.",
                    got.cut
                ));
            }
        }
        if self.set.len() > OWN {
            ui.weak(format!(
                "The wheel shows the {OWN} most used of {} colours.",
                self.set.len()
            ));
        }
    }

    /// The colours as squares, with a hex box each, or one box for the
    /// chosen one where there are many. What was typed, and what was clicked.
    fn squares_ui(&self, ui: &mut Ui) -> (Option<(usize, [u8; 3])>, Option<usize>) {
        let (mut typed, mut picked) = (None, None);
        let many = self.set.len() > OWN;
        let size = if many { 18.0 } else { 28.0 };
        let mut square = |ui: &mut Ui, i: usize, p: &Swatch| {
            let id = egui::Id::unique(("locus.colours.made", i));
            let colour = LibColour {
                name: String::new(),
                rgb: p.rgb,
            };
            let on = i == self.chosen;
            let tile = theme::colour_tile(ui, id, &colour, size, on);
            if on {
                // Not by colour alone: the chosen one has a second ring.
                let ring = egui::Stroke::new(1.5, ui.visuals().text_color());
                ui.painter()
                    .rect_stroke(tile.rect.expand(1.5), 5, ring, egui::StrokeKind::Outside);
            }
            let chosen = if on { ", chosen" } else { "" };
            let said = format!("Colour {}, {}{chosen}", i + 1, theme::hex(p.rgb));
            if theme::named(tile, &said).clicked() {
                picked = Some(i);
            }
        };
        let mut field = |ui: &mut Ui, i: usize, p: &Swatch| {
            let mut rgb = p.rgb;
            let hex = ui.push_id(("locus.colours.hex", many, i), |ui| hex_box(ui, &mut rgb));
            let name = match many {
                true => "Hex of the chosen colour".to_owned(),
                false => format!("Hex of colour {}", i + 1),
            };
            theme::named(hex.inner, &name);
            if rgb != p.rgb {
                typed = Some((i, rgb));
            }
        };
        ui.add_space(4.0);
        if many {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                for (i, p) in self.set.iter().enumerate() {
                    square(ui, i, p);
                }
            });
            // One box, whichever colour is chosen: what is typed goes to
            // the colour it was typed for, as the choice changes after.
            if let Some(p) = self.set.get(self.chosen) {
                field(ui, self.chosen, p);
            }
        } else {
            const CELL: f32 = 72.0;
            let gap = ui.spacing().item_spacing.x;
            let across = (((ui.available_width() + gap) / (CELL + gap)) as usize).max(1);
            let shade = self.rule == Rule::LightToDark;
            for (row, set) in self.set.chunks(across).enumerate() {
                ui.horizontal_top(|ui| {
                    for (n, p) in set.iter().enumerate() {
                        let i = row * across + n;
                        ui.vertical(|ui| {
                            ui.set_width(CELL);
                            square(ui, i, p);
                            // Light to dark has one start colour; the other
                            // shades follow from it.
                            if shade && i != self.chosen {
                                ui.monospace(theme::hex(p.rgb));
                            } else {
                                field(ui, i, p);
                            }
                        });
                    }
                });
            }
        }
        (typed, picked)
    }

    fn end_ui(&mut self, ui: &mut Ui, room: bool) -> Option<Done> {
        let mut done = None;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let label = ui.label("Name");
            let mut name = self
                .name
                .clone()
                .unwrap_or_else(|| self.offered().to_owned());
            let field = ui.add(
                TextEdit::singleline(&mut name)
                    .char_limit(MAX_NAME)
                    .desired_width(f32::INFINITY),
            );
            if field.changed() {
                self.name = Some(name);
            }
            theme::named(field.labelled_by(label.id), "Scheme name");
        });
        ui.horizontal_wrapped(|ui| {
            let save = egui::Button::new(RichText::new("Save scheme"));
            if ui
                .add_enabled(room, save)
                .on_disabled_hover_text("There is no room for another scheme")
                .clicked()
            {
                done = Some(Done::Save(self.made()));
            }
            if ui.button("Cancel").clicked() {
                done = Some(Done::Cancel);
            }
        });
        done
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};
    use crate::views::colour_wheel::{past_rim, point_in};
    use locus_doc::Command;
    use locus_geom::Vec2;

    const RED: [u8; 3] = [255, 0, 0];

    fn rgbs(rule: Rule, base: [u8; 3]) -> Vec<[u8; 3]> {
        let (set, _) = lay(rule, rule.home(), Swatch::typed(base, 0.0));
        set.iter().map(|p| p.rgb).collect()
    }

    #[test]
    fn rules_turn_the_hue_and_keep_the_base() {
        assert_eq!(rgbs(Rule::Opposite, RED), [RED, [0, 255, 255]]);
        assert_eq!(rgbs(Rule::Three, RED), [RED, [0, 255, 0], [0, 0, 255]]);
        assert_eq!(
            rgbs(Rule::Neighbours, RED),
            [[255, 0, 128], RED, [255, 128, 0]]
        );
        assert_eq!(rgbs(Rule::Four, RED).len(), 4);
        let shades = rgbs(Rule::LightToDark, RED);
        assert_eq!(shades.len(), 5);
        assert_eq!(shades[2], RED);
        assert!(shades.windows(2).all(|w| to_hsl(w[0]).2 > to_hsl(w[1]).2));
    }

    /// #1085: whichever point is moved, the others stand at the rule's turns
    /// from it, with its strength and lightness.
    #[test]
    fn every_rule_holds_for_every_point_moved() {
        for (_, rule) in RULES {
            if matches!(rule, Rule::Free | Rule::LightToDark) {
                continue;
            }
            let turns = rule.turns();
            for at in 0..turns.len() {
                let mut m = Maker::new([31, 111, 209]);
                m.set_rule(rule);
                let p = Swatch::at(77.0, 0.6, 0.4);
                m.put(at, p);
                assert_eq!(m.set[at], p, "{rule:?} {at}");
                for (i, q) in m.set.iter().enumerate() {
                    let want = (77.0 + turns[i] - turns[at]).rem_euclid(360.0);
                    assert!((q.h - want).abs() < 1e-9, "{rule:?} {at} {i}");
                    assert_eq!((q.s, q.l), (0.6, 0.4), "{rule:?} {at} {i}");
                }
            }
        }
    }

    #[test]
    fn once_round_the_wheel_gives_the_same_colours() {
        let mut m = Maker::new([200, 120, 40]);
        let before: Vec<_> = m.set.iter().map(|p| p.rgb).collect();
        for _ in 0..360 {
            let p = m.set[1];
            m.put(1, Swatch::at(p.h + 1.0, p.s, p.l));
        }
        assert_eq!(m.set.iter().map(|p| p.rgb).collect::<Vec<_>>(), before);
    }

    /// #1085: black, white and grey don't turn the hue to red.
    #[test]
    fn greys_keep_the_hue_they_had() {
        let mut m = Maker::new([0, 0, 255]);
        for l in [0.0, 1.0] {
            let p = m.set[0];
            m.put(0, Swatch::at(p.h, p.s, l));
            assert_eq!(m.set[0].h, 240.0);
            m.put(0, Swatch::at(p.h, p.s, 0.5));
            assert_eq!(m.set[0].rgb, [0, 0, 255]);
        }
        for grey in [[0, 0, 0], [255, 255, 255], [128, 128, 128]] {
            m.put(0, Swatch::typed(grey, m.set[0].h));
            assert_eq!(m.set[0].rgb, grey, "typed as given");
            assert_eq!(m.set[0].h, 240.0);
            // With a rule, every point is the same grey.
            assert!(m.set.iter().all(|p| p.rgb == grey), "{:?}", m.set);
        }
    }

    #[test]
    fn a_typed_colour_comes_back_as_typed() {
        let mut m = Maker::new(RED);
        for (_, rule) in RULES {
            m.set_rule(rule);
            for rgb in [[1, 2, 3], [254, 1, 128], [127, 128, 127], [250, 251, 249]] {
                let i = m.chosen;
                let was = m.set[i].h;
                m.put(i, Swatch::typed(rgb, was));
                assert_eq!(m.set[m.chosen].rgb, rgb, "{rule:?}");
            }
        }
    }

    #[test]
    fn changing_the_rule_starts_from_the_chosen_colour() {
        let mut m = Maker::new(RED);
        m.chosen = 2;
        m.set_rule(Rule::Neighbours);
        assert_eq!((m.chosen, m.set[1].rgb), (1, [0, 0, 255]));
        m.set_rule(Rule::Free);
        let before = m.set.clone();
        m.put(0, Swatch::at(10.0, 1.0, 0.5));
        assert_eq!(&m.set[1..], &before[1..], "only the one moved");
    }

    #[test]
    fn near_colours_join_and_a_long_list_is_cut() {
        let uses = BTreeMap::from([([10, 10, 10], 1), ([12, 9, 14], 3), ([200, 0, 0], 2)]);
        let got = gather(&uses);
        assert_eq!(got.colours, [[12, 9, 14], [200, 0, 0]]);
        assert_eq!((got.joined, got.cut), (1, 0));
        // 300 colours, none near another.
        let many = (0..300u32)
            .map(|i| ([(i % 20) as u8 * 10, (i / 20) as u8 * 10, 0], 1))
            .collect();
        let got = gather(&many);
        assert_eq!(got.colours.len(), MAX_SCHEME_COLOURS);
        assert_eq!((got.joined, got.cut), (0, 300 - MAX_SCHEME_COLOURS));
    }

    fn draw(app: &mut AppState, a: (f64, f64), b: (f64, f64)) {
        app.set_tool(Tool::RectCorner);
        for p in [a, b] {
            let click = ToolEvent::Click(Pick::free(Vec2::new(p.0, p.1)));
            app.tool_event(click, None, crate::settings::Units::Mm);
        }
        app.set_tool(Tool::Select);
    }

    #[test]
    fn the_drawing_gives_its_layer_colour_once_and_its_fills() {
        let mut app = AppState::default();
        draw(&mut app, (0.0, 0.0), (10.0, 10.0));
        draw(&mut app, (20.0, 0.0), (30.0, 10.0));
        app.rebuild();
        let layer = app.document().layer(app.active_layer()).unwrap().colour;
        // Eight lines, one layer colour.
        assert_eq!(colours_seen(&app, false), BTreeMap::from([(layer, 1)]));
        assert!(colours_seen(&app, true).is_empty());

        let region = app.region_at(Vec2::new(5.0, 5.0)).unwrap();
        assert!(app.apply_reporting(&Command::SetRegionFill {
            regions: vec![region.clone()],
            fill: Some(locus_doc::region_fill::RegionFill::colour(RED)),
        }));
        app.rebuild();
        assert_eq!(colours_seen(&app, false)[&RED], 1);
        app.selection.regions.selected.insert(region);
        assert_eq!(colours_seen(&app, true), BTreeMap::from([(RED, 1)]));
    }

    #[test]
    fn a_booleans_hidden_sources_give_no_colour() {
        const GREEN: [u8; 3] = [0, 200, 0];
        const BLUE: [u8; 3] = [0, 0, 255];
        let mut app = AppState::default();
        draw(&mut app, (0.0, 0.0), (10.0, 10.0));
        draw(&mut app, (20.0, 0.0), (30.0, 10.0));
        app.rebuild();
        let fill = |app: &mut AppState, key: RegionKey, c: [u8; 3]| {
            assert!(app.apply_reporting(&Command::SetRegionFill {
                regions: vec![key],
                fill: Some(locus_doc::region_fill::RegionFill::colour(c)),
            }));
            app.rebuild();
        };
        let at = |app: &AppState, x: f64| app.region_at(Vec2::new(x, 5.0)).unwrap();
        let (a, b) = (at(&app, 5.0), at(&app, 25.0));
        fill(&mut app, a.clone(), RED);
        fill(&mut app, b.clone(), GREEN);
        app.selection.regions.selected.insert(a);
        app.start_combine(locus_region::BoolOp::Union);
        app.combine_click(Some(b));
        app.finish_combine();
        app.rebuild();
        let id = *app.document().booleans().keys().next().unwrap();
        for key in app.body_keys(id) {
            fill(&mut app, key, BLUE);
        }
        app.selection.regions.selected.clear();
        let seen = colours_seen(&app, false);
        assert!(
            !seen.contains_key(&RED) && !seen.contains_key(&GREEN),
            "{seen:?}"
        );
        assert!(seen.contains_key(&BLUE), "{seen:?}");
    }

    /// Not a test: what gathering the drawing's colours costs on the large
    /// example. Run in release with `--ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    #[allow(clippy::print_stdout)]
    fn time_colours_seen() {
        let mut app = AppState::default();
        app.load(crate::demo::stress(5000));
        app.rebuild();
        let mut ms: Vec<f64> = (0..15)
            .map(|_| {
                let t = std::time::Instant::now();
                let seen = std::hint::black_box(colours_seen(&app, false));
                assert!(!seen.is_empty());
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        println!(
            "colours_seen: {} entities, {} regions, median {:.1} ms, worst {:.1} ms",
            app.document().entities().len(),
            app.regions().len(),
            ms[7],
            ms[14]
        );
    }

    /// The panel alone on a screen, driven by pointer and keys.
    struct Bench {
        ctx: egui::Context,
        maker: Maker,
        app: AppState,
        done: Option<Done>,
        clock: f64,
        size: egui::Vec2,
    }

    impl Bench {
        fn new(maker: Maker, app: AppState) -> Self {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut bench = Self {
                ctx,
                maker,
                app,
                done: None,
                clock: 0.0,
                size: egui::vec2(320.0, 1400.0),
            };
            bench.settle();
            bench
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.clock += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size)),
                time: Some(self.clock),
                events,
                focused: true,
                ..Default::default()
            };
            self.ctx
                .run_ui(input, |ui| {
                    if let Some(done) = self.maker.ui(ui, &self.app, true) {
                        self.done = Some(done);
                    }
                })
                .cleared()
        }

        fn settle(&mut self) {
            for _ in 0..3 {
                self.frame(Vec::new());
            }
        }

        /// Where the control a screen reader calls `name…` is.
        fn find(&mut self, name: &str) -> Option<egui::Rect> {
            let out = self.frame(Vec::new());
            let tree = out.platform_output.accesskit_update.unwrap();
            tree.nodes
                .iter()
                .find(|(_, n)| n.label().is_some_and(|l| l.starts_with(name)))
                .and_then(|(_, n)| n.bounds())
                .map(|b| {
                    egui::Rect::from_min_max(
                        egui::pos2(b.x0 as f32, b.y0 as f32),
                        egui::pos2(b.x1 as f32, b.y1 as f32),
                    )
                })
        }

        fn rect(&mut self, name: &str) -> egui::Rect {
            self.find(name).unwrap_or_else(|| panic!("no {name}"))
        }

        fn button(&mut self, pos: egui::Pos2, button: egui::PointerButton, pressed: bool) {
            self.frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }

        fn down(&mut self, pos: egui::Pos2) {
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.button(pos, egui::PointerButton::Primary, true);
        }

        fn move_to(&mut self, pos: egui::Pos2) {
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(Vec::new());
        }

        fn up(&mut self, pos: egui::Pos2) {
            self.button(pos, egui::PointerButton::Primary, false);
            self.settle();
        }

        fn click(&mut self, name: &str) {
            let at = self.rect(name).center();
            self.down(at);
            self.up(at);
        }

        fn hues(&self) -> Vec<f64> {
            self.maker.set.iter().map(|p| p.h.round()).collect()
        }
    }

    #[test]
    fn a_point_is_dragged_and_only_its_own_release_ends_it() {
        let mut b = Bench::new(Maker::new(RED), AppState::default());
        let wheel = b.rect("Colour wheel");
        let (from, to) = (point_in(wheel, 0.0, 1.0), point_in(wheel, 90.0, 0.5));
        b.down(from);
        assert_eq!(
            b.hues(),
            [0.0, 120.0, 240.0],
            "a press on a point moves nothing"
        );
        b.move_to(point_in(wheel, 45.0, 0.8));
        // Another button pressed and let go in the middle of the drag.
        for pressed in [true, false] {
            b.button(to, egui::PointerButton::Middle, pressed);
        }
        assert!(b.maker.wheel.dragging());
        b.move_to(to);
        assert_eq!(b.hues(), [90.0, 210.0, 330.0]);
        assert!(
            (b.maker.set[0].s - 0.5).abs() < 0.02,
            "{:?}",
            b.maker.set[0]
        );
        // Past the rim it stays at the rim, and a release out there ends it.
        let out = past_rim(wheel, 180.0);
        b.move_to(out);
        assert_eq!(b.maker.set[0].s, 1.0);
        let off = egui::pos2(900.0, 900.0);
        b.move_to(off);
        b.up(off);
        assert!(!b.maker.wheel.dragging());
        let left = b.hues();
        b.move_to(from);
        assert_eq!(b.hues(), left, "nothing follows after the release");
    }

    #[test]
    fn a_press_away_from_the_points_takes_the_chosen_one_there() {
        let mut b = Bench::new(Maker::new(RED), AppState::default());
        let wheel = b.rect("Colour wheel");
        let at = point_in(wheel, 60.0, 0.6);
        b.down(at);
        b.up(at);
        assert_eq!(b.hues(), [60.0, 180.0, 300.0]);
        // The corners round the disc do nothing.
        let corner = wheel.left_top() + egui::vec2(2.0, 2.0);
        b.down(corner);
        b.up(corner);
        assert_eq!(b.hues(), [60.0, 180.0, 300.0]);
    }

    #[test]
    fn the_wheels_arrows_turn_and_strengthen() {
        let mut b = Bench::new(Maker::new(RED), AppState::default());
        let wheel = b.rect("Colour wheel");
        let at = point_in(wheel, 0.0, 1.0);
        b.down(at);
        b.up(at);
        for (key, modifiers) in [
            (egui::Key::ArrowRight, egui::Modifiers::NONE),
            (egui::Key::ArrowRight, egui::Modifiers::SHIFT),
            (egui::Key::ArrowDown, egui::Modifiers::SHIFT),
        ] {
            b.frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }]);
            b.settle();
        }
        assert_eq!(b.hues(), [16.0, 136.0, 256.0]);
        assert!((b.maker.set[0].s - 0.9).abs() < 1e-9);
    }

    /// #1085: one click on Save takes a hex value that wasn't finished.
    #[test]
    fn save_takes_the_value_left_in_a_hex_box() {
        let mut b = Bench::new(Maker::new(RED), AppState::default());
        b.click("Hex of colour 2");
        b.frame(vec![egui::Event::Text("#fa0".to_owned())]);
        assert_eq!(b.maker.set[1].rgb, [0, 255, 0], "three digits wait");
        b.click("Save scheme");
        let Some(Done::Save(made)) = b.done.take() else {
            panic!("nothing saved");
        };
        assert_eq!(made.name, "Three spaced");
        assert_eq!(made.colours[1].rgb, [0xff, 0xaa, 0x00]);
    }

    /// A drawing with `n` filled squares, each its own colour.
    fn squares(n: u8, step: u8) -> AppState {
        let mut app = AppState::default();
        for i in 0..n {
            let x = f64::from(i) * 20.0;
            draw(&mut app, (x, 0.0), (x + 10.0, 10.0));
        }
        app.rebuild();
        for i in 0..n {
            let region = app
                .region_at(Vec2::new(f64::from(i) * 20.0 + 5.0, 5.0))
                .unwrap();
            assert!(app.apply_reporting(&Command::SetRegionFill {
                regions: vec![region],
                fill: Some(locus_doc::region_fill::RegionFill::colour([
                    255,
                    i * step,
                    0
                ])),
            }));
            app.rebuild();
        }
        app
    }

    #[test]
    fn the_drawing_fills_the_wheel_until_a_point_is_moved() {
        let mut m = Maker::new(RED);
        m.start_from(Source::Drawing);
        let mut b = Bench::new(m, squares(3, 40));
        let found = b.maker.set.len();
        assert!(found >= 3 && b.maker.follows);
        assert_eq!(b.maker.rule, Rule::Free);
        let wheel = b.rect("Colour wheel");
        let at = point_in(wheel, 200.0, 0.4);
        b.down(at);
        b.up(at);
        assert!(!b.maker.follows);
        assert_eq!(b.maker.set.len(), found);
        assert_eq!(b.maker.offered(), "Drawing");
        b.click("Save scheme");
        assert!(matches!(b.done, Some(Done::Save(m)) if m.colours.len() == found));
    }

    #[test]
    fn an_empty_selection_offers_no_save() {
        let mut m = Maker::new(RED);
        m.start_from(Source::Selection);
        let mut b = Bench::new(m, AppState::default());
        assert!(b.find("Save scheme").is_none());
        assert!(b.find("Colour wheel").is_none());
        b.click("Cancel");
        assert!(matches!(b.done, Some(Done::Cancel)));
    }

    /// `n` colours, none near another, as if gathered.
    fn many(n: usize) -> Maker {
        let mut m = Maker::new(RED);
        m.rule = Rule::Free;
        m.set = (0..n)
            .map(|i| Swatch::typed([(i % 16) as u8 * 16, (i / 16) as u8 * 16, 90], 0.0))
            .collect();
        m.chosen = 0;
        m
    }

    #[test]
    fn over_sixteen_colours_show_one_hex_box_and_are_all_saved() {
        for n in [17, 256] {
            let mut b = Bench::new(many(n), AppState::default());
            assert_eq!(b.maker.shown().len(), 16, "{n}");
            assert!(b.find("Hex of colour 1").is_none());
            assert!(b.find("Hex of the chosen colour").is_some());
            b.click("Colour 17, ");
            assert_eq!(b.maker.chosen, 16);
            assert_eq!(b.maker.shown().len(), 17, "the chosen one too");
            b.click("Save scheme");
            assert!(matches!(&b.done, Some(Done::Save(m)) if m.colours.len() == n));
        }
    }

    /// A value typed for one colour goes to it, though the press that ends
    /// the typing chooses another.
    #[test]
    fn a_value_typed_goes_to_the_colour_it_was_typed_for() {
        let mut b = Bench::new(many(20), AppState::default());
        b.click("Hex of the chosen colour");
        b.frame(vec![egui::Event::Text("#fa0".to_owned())]);
        b.click("Colour 3, ");
        assert_eq!(b.maker.set[0].rgb, [0xff, 0xaa, 0x00]);
        assert_eq!(b.maker.chosen, 2);
        assert_eq!(b.maker.set[2].rgb, [32, 0, 90]);
    }

    /// #1085: New or Open with the window open gathers the colours again.
    #[test]
    fn another_drawing_is_gathered_again() {
        let mut m = Maker::new(RED);
        m.start_from(Source::Drawing);
        let mut b = Bench::new(m, squares(3, 40));
        let p = b.maker.set[0];
        b.maker.put(0, p);
        assert!(!b.maker.follows);
        b.app.load(locus_doc::Document::new());
        b.app.rebuild();
        b.settle();
        assert!(
            b.maker.follows && b.maker.set.is_empty(),
            "{:?}",
            b.maker.set
        );
        // A colour of one's own is not the drawing's: it stays.
        let mut b = Bench::new(Maker::new(RED), squares(1, 40));
        b.app.load(locus_doc::Document::new());
        b.settle();
        assert_eq!(b.maker.set.len(), 3);
    }

    #[test]
    fn a_short_window_makes_the_wheel_smaller_before_it_scrolls() {
        let mut b = Bench::new(Maker::new(RED), AppState::default());
        let side = |b: &mut Bench| b.rect("Colour wheel").width();
        b.size = egui::vec2(440.0, 540.0);
        b.settle();
        let opened = side(&mut b);
        assert!(opened >= 220.0, "{opened}");
        assert!(b.rect("Save scheme").max.y <= 540.0);
        b.size.y = 440.0;
        b.settle();
        assert!(side(&mut b) < opened);
        assert!(b.rect("Save scheme").max.y <= 440.0);
        b.size.y = 800.0;
        b.settle();
        assert!(side(&mut b) > opened);
    }

    /// #1081's rule in the window: a value left in a box stays when another
    /// window is used.
    #[test]
    fn a_typed_value_stays_when_another_window_is_clicked() {
        let mut b = Bench::new(Maker::new(RED), AppState::default());
        b.ctx.set_embed_viewports(false);
        b.click("Hex of colour 1");
        b.frame(vec![egui::Event::Text("#fa0".to_owned())]);
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, b.size)),
            focused: false,
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .focused = Some(false);
        let _ = b
            .ctx
            .run_ui(input, |ui| {
                b.maker.ui(ui, &b.app, true);
            })
            .cleared();
        assert_eq!(b.maker.set[0].rgb, [0xff, 0xaa, 0x00]);
    }

    /// Not a test: a frame of the panel with a full scheme. Run in release
    /// with `--ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    #[allow(clippy::print_stdout)]
    fn time_a_full_panel() {
        for n in [3, 256] {
            let mut b = Bench::new(many(n), AppState::default());
            let mut ms: Vec<f64> = (0..101)
                .map(|_| {
                    let t = std::time::Instant::now();
                    let out = b.frame(Vec::new());
                    std::hint::black_box(b.ctx.tessellate(out.shapes, 1.0));
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            println!(
                "panel of {n}: median {:.2} ms, worst {:.2} ms",
                ms[50], ms[100]
            );
        }
    }
}
