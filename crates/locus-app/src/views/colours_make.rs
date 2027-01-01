// SPDX-License-Identifier: AGPL-3.0-or-later
//! Making a colour scheme (#623): harmonies of one colour, or the colours
//! seen in the selection or the whole drawing. The colours show before
//! anything is saved; saving makes an ordinary scheme of the library, so
//! nothing here touches the document.

use crate::state::AppState;
use crate::theme;
use egui::Ui;
use locus_doc::style::Stroke;
use locus_doc::{EntityId, Operation};
use locus_export::library::{LibColour, MAX_SCHEME_COLOURS};
use locus_region::RegionKey;
use std::collections::{BTreeMap, BTreeSet};

/// Channels of two colours no further apart than this make them one, as
/// Auto trace's picked colours do (it holds only 16, so isn't used here).
const SAME: u8 = 4;

/// Channels closer together than this have no hue to speak of.
const GREY: u8 = 8;

/// The names on screen, in order.
pub(super) const HARMONIES: [(&str, Harmony); 5] = [
    ("Opposite", Harmony::Opposite),
    ("Neighbours", Harmony::Neighbours),
    ("Three spaced", Harmony::Three),
    ("Four spaced", Harmony::Four),
    ("Light to dark", Harmony::LightToDark),
];

const NO_HUE: &str = "Greys, black and white have no hue, so only Light to dark can be made.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Harmony {
    Opposite,
    Neighbours,
    Three,
    Four,
    LightToDark,
}

/// Hue in degrees, saturation and lightness in `0..=1`.
fn to_hsl(rgb: [u8; 3]) -> (f64, f64, f64) {
    let [r, g, b] = rgb.map(|c| f64::from(c) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (l, d) = ((max + min) / 2.0, max - min);
    if d == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn from_hsl(h: f64, s: f64, l: f64) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u8 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r, g, b].map(|v| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8)
}

fn is_grey(rgb: [u8; 3]) -> bool {
    let [r, g, b] = rgb;
    r.max(g).max(b) - r.min(g).min(b) < GREY
}

/// The colours of `harmony` from `base`, `base` itself among them; `None`
/// where a grey has no hue to turn.
pub(super) fn harmony(base: [u8; 3], harmony: Harmony) -> Option<Vec<[u8; 3]>> {
    let (h, s, l) = to_hsl(base);
    let turns: &[f64] = match harmony {
        Harmony::Opposite => &[0.0, 180.0],
        Harmony::Neighbours => &[-30.0, 0.0, 30.0],
        Harmony::Three => &[0.0, 120.0, 240.0],
        Harmony::Four => &[0.0, 90.0, 180.0, 270.0],
        Harmony::LightToDark => {
            let mut steps = [0.85, 0.68, 0.5, 0.32, 0.16];
            // The base takes the step nearest it, so it is in the set.
            let near = (0..steps.len())
                .min_by(|&a, &b| (steps[a] - l).abs().total_cmp(&(steps[b] - l).abs()))
                .unwrap_or(2);
            steps[near] = l;
            let shade = |(i, &step): (usize, &f64)| match i == near {
                true => base,
                false => from_hsl(h, s, step),
            };
            return Some(steps.iter().enumerate().map(shade).collect());
        }
    };
    if is_grey(base) {
        return None;
    }
    let turned = |&turn: &f64| match turn == 0.0 {
        true => base,
        false => from_hsl(h + turn, s, l),
    };
    Some(turns.iter().map(turned).collect())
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

/// The "Make a scheme" part of the Colours pane, while it is open.
#[derive(Debug)]
pub(super) struct Maker {
    from: Source,
    base: [u8; 3],
    /// What was gathered, and for which drawing and selection.
    seen: Option<(Seen, Gathered)>,
}

type Seen = (u64, bool, Vec<EntityId>, BTreeSet<RegionKey>);

impl Default for Maker {
    fn default() -> Self {
        Self {
            from: Source::Colour,
            base: [31, 111, 209],
            seen: None,
        }
    }
}

/// A scheme to be saved: the name it is offered and its colours.
pub(super) struct Made {
    pub name: &'static str,
    pub colours: Vec<LibColour>,
}

impl Made {
    fn new(name: &'static str, colours: &[[u8; 3]]) -> Self {
        let colour = |&rgb: &[u8; 3]| LibColour {
            name: String::new(),
            rgb,
        };
        Self {
            name,
            colours: colours.iter().map(colour).collect(),
        }
    }
}

/// The colours as squares that only show, each named for a screen reader.
fn preview(ui: &mut Ui, colours: &[[u8; 3]]) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        for (i, &c) in colours.iter().enumerate() {
            let (rect, resp) =
                ui.allocate_exact_size(egui::Vec2::splat(20.0), egui::Sense::hover());
            let [r, g, b] = c;
            let fill = egui::Color32::from_rgb(r, g, b);
            // Edged as the pane's other squares, so white and black show.
            let edge = egui::Stroke::new(1.0, theme::tokens(ui).line);
            ui.painter().rect_filled(rect.shrink(1.0), 3, fill);
            ui.painter()
                .rect_stroke(rect, 4, edge, egui::StrokeKind::Inside);
            let resp = resp.on_hover_text(theme::hex(c));
            theme::named(resp, &format!("Colour {}, {}", i + 1, theme::hex(c)));
        }
    });
}

/// "Save", named for what it saves. `room`: the library takes another.
fn save(ui: &mut Ui, room: bool, what: &str) -> bool {
    let b = ui
        .add_enabled(room, egui::Button::new("Save").small())
        .on_disabled_hover_text("There is no room for another scheme");
    theme::named(b, &format!("Save {what} as a scheme")).clicked()
}

impl Maker {
    /// The scheme to save, once one is asked for.
    pub fn ui(&mut self, ui: &mut Ui, app: &AppState, room: bool) -> Option<Made> {
        ui.horizontal_wrapped(|ui| {
            for (from, text) in [
                (Source::Colour, "From a colour"),
                (Source::Selection, "From the selection"),
                (Source::Drawing, "From the drawing"),
            ] {
                ui.selectable_value(&mut self.from, from, text);
            }
        });
        match self.from {
            Source::Colour => self.colour_ui(ui, room),
            Source::Selection => self.seen_ui(ui, app, room, true),
            Source::Drawing => self.seen_ui(ui, app, room, false),
        }
    }

    fn colour_ui(&mut self, ui: &mut Ui, room: bool) -> Option<Made> {
        ui.horizontal(|ui| {
            ui.label("Colour");
            let swatch = theme::swatch(ui, &mut self.base);
            theme::named(swatch, "Colour to make a scheme from");
            super::colours::hex_box(ui, &mut self.base);
        });
        let mut made = None;
        for (name, kind) in HARMONIES {
            let Some(colours) = harmony(self.base, kind) else {
                continue;
            };
            ui.horizontal(|ui| {
                ui.label(name);
                if save(ui, room, name) {
                    made = Some(Made::new(name, &colours));
                }
            });
            preview(ui, &colours);
        }
        if is_grey(self.base) {
            ui.weak(NO_HUE);
        }
        made
    }

    fn seen_ui(
        &mut self,
        ui: &mut Ui,
        app: &AppState,
        room: bool,
        selection: bool,
    ) -> Option<Made> {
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
        if stale {
            self.seen = Some((now, gather(&colours_seen(app, selection))));
        }
        let (_, got) = self.seen.as_ref()?;
        if got.colours.is_empty() {
            ui.weak(match selection {
                true => "Nothing selected shows a colour.",
                false => "The drawing shows no colour.",
            });
            return None;
        }
        preview(ui, &got.colours);
        if got.joined > 0 {
            ui.weak(format!("Near-identical colours joined: {}.", got.joined));
        }
        if got.cut > 0 {
            ui.weak(format!(
                "A scheme holds {MAX_SCHEME_COLOURS}: the {} least used are left out.",
                got.cut
            ));
        }
        let name = if selection { "Selection" } else { "Drawing" };
        save(ui, room, "these colours").then(|| Made::new(name, &got.colours))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};
    use locus_doc::Command;
    use locus_geom::Vec2;

    const RED: [u8; 3] = [255, 0, 0];

    #[test]
    fn harmonies_turn_the_hue_and_keep_the_base() {
        assert_eq!(
            harmony(RED, Harmony::Opposite).unwrap(),
            [RED, [0, 255, 255]]
        );
        assert_eq!(
            harmony(RED, Harmony::Three).unwrap(),
            [RED, [0, 255, 0], [0, 0, 255]]
        );
        assert_eq!(
            harmony(RED, Harmony::Neighbours).unwrap(),
            [[255, 0, 128], RED, [255, 128, 0]]
        );
        assert_eq!(harmony(RED, Harmony::Four).unwrap().len(), 4);
        let shades = harmony(RED, Harmony::LightToDark).unwrap();
        assert_eq!(shades.len(), 5);
        assert_eq!(shades[2], RED);
        assert!(shades.windows(2).all(|w| to_hsl(w[0]).2 > to_hsl(w[1]).2));
    }

    #[test]
    fn a_grey_has_only_light_to_dark() {
        for base in [[0, 0, 0], [255, 255, 255], [128, 130, 127]] {
            for (_, kind) in HARMONIES {
                let got = harmony(base, kind);
                assert_eq!(got.is_some(), kind == Harmony::LightToDark, "{base:?}");
            }
            let shades = harmony(base, Harmony::LightToDark).unwrap();
            assert!(shades.contains(&base), "{base:?}");
        }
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

    #[test]
    fn the_maker_draws_each_source() {
        let app = AppState::default();
        let mut m = Maker::default();
        let ctx = egui::Context::default();
        for (from, base) in [
            (Source::Colour, RED),
            (Source::Colour, [0, 0, 0]),
            (Source::Selection, RED),
            (Source::Drawing, RED),
        ] {
            (m.from, m.base) = (from, base);
            let _ = ctx
                .run_ui(egui::RawInput::default(), |ui| {
                    assert!(m.ui(ui, &app, true).is_none());
                })
                .cleared();
        }
    }
}
