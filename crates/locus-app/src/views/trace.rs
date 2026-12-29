// SPDX-License-Identifier: AGPL-3.0-or-later
//! Auto trace (#461, M6 design §10, ADR 0019 decision 8): a raster
//! reference into ordinary, editable geometry with Locus's own tracer
//! (`locus-trace`).
//!
//! Insert ▸ Auto trace… (or the reference's Inspector) opens a dialog with
//! the mode, threshold, colours, filters, speckles, corners, simplify and
//! tolerance, and an outline or solid preview (#858). Every
//! change starts a new trace in the background (a worker thread on the
//! desktop, cancelling the one still running; inline on the web, where
//! there are no threads), and the result is drawn over the reference as a
//! preview with its piece count. **Trace** commits it as one undo step:
//! lines and Béziers in mm at the reference's placement (its calibrated
//! scale, turn and pixel size), on the chosen layer, or one new layer per
//! colour in Colours mode. Tracing never changes the reference.

use crate::dialog::{Answer, Confirm, footer_beside};
use crate::render::Frame;
use crate::state::AppState;
use egui::{Align, Color32, Layout, RichText, Stroke, Ui, vec2};
use locus_doc::reference::{ImportShape, ShapeGroup, ShapeTarget, shapes_command};
use locus_doc::{LayerId, Operation, RefImage};
use locus_geom::Vec2;
use locus_trace::{
    Budget, CurveParams, Filters, Limits, MAX_COLOURS, MAX_RADIUS, Mode, Outer, Palette, Params,
    Picked, Picking, Picture, Rest, Sampler, Seg, TraceError, Traced,
};
use std::sync::Arc;

/// The window's settings are this wide (#906): 440 points with the margins.
const WIDTH: f32 = 392.0;
/// The margin inside the dialog's own, which makes 24.
const MARGIN: i8 = 16;
/// The colour grid (#920): three across fits the hex codes; four rows show.
const GRID_COLUMNS: usize = 3;
const GRID_ROWS: usize = 4;
/// Between the grid's rows.
const LIST_GAP: f32 = 4.0;
const GRID_GAP: f32 = 8.0;
/// What the window needs besides its settings: title bar, status, buttons,
/// margins and the taskbar (#979).
const AROUND: f32 = 230.0;
/// The column of labels, and the one of number boxes at the right.
const LABEL: f32 = 128.0;
const NUMBER: f32 = 64.0;

/// The mode picker's choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Threshold,
    Edges,
    Colours,
    Centreline,
}

/// The dialog's settings, kept between openings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Settings {
    pub kind: Kind,
    /// `None`: Otsu's level.
    pub level: Option<u8>,
    pub colours: u8,
    pub speckle: u32,
    /// Corners, as Potrace's `alpha_max` (0 = all corners).
    pub corners: f64,
    /// Centreline simplification, px.
    pub tolerance: f64,
    /// Joining smooth curves, as Potrace's `opttolerance`, px (#505).
    pub simplify: f64,
    /// Colours taken from the picture or typed in (#921). `colours`
    /// counts them.
    pub picked: Picked,
    /// Where on the picture each pick was taken, in its pixels; `None` for
    /// a typed colour, which stays as typed (#980).
    pub picked_at: [Option<[u32; 2]>; MAX_COLOURS],
    /// The filters the colours of the picks with a place were read under.
    pub picked_under: Filters,
    /// The listed colours that weren't picked, kept as they are once a
    /// colour has been picked. `None`: still to be found.
    pub held: Option<Picked>,
    /// The picks, by bit, that were in the list already.
    pub merged: u16,
    /// How many picks were there when the number was last changed by hand.
    pub since: u8,
    /// The number was changed by hand, and takes in the picks.
    pub fill: bool,
    /// Find colours was pressed: the picture's colours are listed, to tick
    /// and untick (#858), and picks are added to them (#1034).
    pub choose: bool,
    /// Colours left out; `None`: the background found (#858).
    pub off: Option<u16>,
    /// Outer edge only, and for Colours round what (#858).
    pub outer: bool,
    pub outer_kind: Outer,
    /// Blur and even out the light first, each with a radius in pixels.
    pub low: bool,
    pub low_radius: u8,
    pub high: bool,
    pub high_radius: u8,
    /// Preview the areas filled, not just their outlines.
    pub solid: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            kind: Kind::Threshold,
            level: None,
            colours: 4,
            speckle: 4,
            corners: 1.0,
            tolerance: 0.5,
            simplify: 0.2,
            picked: Picked::default(),
            picked_at: [None; MAX_COLOURS],
            picked_under: Filters::default(),
            held: None,
            merged: 0,
            since: 0,
            fill: false,
            choose: false,
            off: None,
            outer: false,
            outer_kind: Outer::Around,
            low: false,
            low_radius: 2,
            high: false,
            high_radius: 20,
            solid: false,
        }
    }
}

impl Settings {
    /// Is there a list of colours, found or picked?
    fn listed(&self) -> bool {
        self.choose || !self.picked.as_slice().is_empty()
    }

    /// Picked colours and no found ones: those alone are traced (#1034).
    fn only(&self) -> bool {
        !self.choose && !self.picked.as_slice().is_empty()
    }

    /// Back to how the window opens, the colours only (#1034).
    fn clear_colours(&mut self) {
        self.forget_picks();
        self.choose = false;
        self.off = None;
        self.colours = Self::default().colours;
    }

    /// Are the colours found first and chosen from? Outer edge finds them
    /// too: with the page traced as a colour, its edge would be the
    /// picture's frame.
    fn chooses(&self) -> bool {
        self.kind == Kind::Colours && (self.outer || self.listed())
    }

    /// One new layer for each colour, not one layer for the lot.
    pub(crate) fn layer_per_colour(&self) -> bool {
        self.kind == Kind::Colours && !(self.outer && self.outer_kind == Outer::Around)
    }

    /// The fewest and most colours that can be asked for: never fewer than
    /// have been picked.
    fn counts(&self) -> std::ops::RangeInclusive<u8> {
        let least = match self.picked.as_slice().len() {
            0 => 2,
            n => n as u8,
        };
        least..=MAX_COLOURS as u8
    }

    /// What goes with the picked colours.
    fn picking(&self) -> Picking<'_> {
        Picking {
            colours: self.picked.as_slice(),
            rest: match &self.held {
                Some(held) => Rest::Held(held.as_slice()),
                None if self.fill => Rest::Fill,
                None => Rest::Add,
            },
            only: self.only(),
        }
    }

    /// The number of colours listed, once they are held.
    fn total(&mut self) {
        if let Some(held) = &self.held {
            let listed = held.as_slice().len() + self.picked.as_slice().len();
            self.colours = listed.clamp(1, MAX_COLOURS) as u8;
        }
    }

    /// The number was changed by hand: it takes in the picks.
    fn set_colours(&mut self, value: u8) {
        self.colours = value;
        self.held = None;
        self.fill = !self.picked.as_slice().is_empty();
        self.since = self.picked.as_slice().len() as u8;
        self.merged = 0;
    }

    /// Take the `i`th picked colour away. The number goes down with it only
    /// if picking it raised it, and it hasn't been changed since.
    fn unpick(&mut self, i: usize) {
        let Some(&colour) = self.picked.as_slice().get(i) else {
            return;
        };
        let listed = self.merged & (1 << i) != 0;
        let low = (1u16 << i) - 1;
        self.merged = (self.merged & low) | ((self.merged >> 1) & !low);
        let older = i < usize::from(self.since);
        self.since -= u8::from(older);
        self.picked.remove(i);
        self.picked_at.copy_within(i + 1.., i);
        self.picked_at[MAX_COLOURS - 1] = None;
        let none = self.picked.as_slice().is_empty();
        if older {
            // Found afresh round the others, as many as before.
            self.held = None;
            self.fill = !none;
        } else if let Some(held) = &self.held {
            if listed {
                let mut all = held.as_slice().to_vec();
                all.push(colour);
                self.held = Some(Picked::from_slice(&all));
            }
            self.total();
        }
        if none {
            self.fill = false;
        }
    }

    /// Picked colours are one picture's.
    fn forget_picks(&mut self) {
        self.picked = Picked::default();
        self.picked_at = [None; MAX_COLOURS];
        self.held = None;
        self.merged = 0;
        self.since = 0;
        self.fill = false;
    }

    /// Were colours picked from the picture as other filters left it?
    fn stale_picks(&self) -> bool {
        let picks = self.picked.as_slice().len();
        self.kind == Kind::Colours
            && self.picked_under != self.filters()
            && self.picked_at[..picks].iter().any(Option::is_some)
    }

    /// Read every pick that has a place again from `picture`. Two that
    /// come out the same both stay.
    fn resample(&mut self, picture: &Sampler) {
        let again: Vec<[u8; 3]> = self
            .picked
            .as_slice()
            .iter()
            .zip(self.picked_at)
            .map(|(&was, at)| {
                at.and_then(|[x, y]| picture.at(f64::from(x) + 0.5, f64::from(y) + 0.5))
                    .unwrap_or(was)
            })
            .collect();
        self.picked = Picked::from_slice(&again);
        self.picked_under = self.filters();
    }

    fn filters(&self) -> Filters {
        let radius = |r: u8| r.clamp(1, MAX_RADIUS);
        Filters {
            low: self.low.then(|| radius(self.low_radius)),
            high: self.high.then(|| radius(self.high_radius)),
        }
    }

    pub(crate) fn params(&self) -> Params {
        Params {
            mode: match self.kind {
                Kind::Threshold => Mode::Threshold { level: self.level },
                Kind::Edges => Mode::Edges { level: self.level },
                Kind::Colours => Mode::Colours {
                    // Never fewer than the picks, where the number takes
                    // them in.
                    count: self.colours.clamp(
                        if self.fill { *self.counts().start() } else { 2 },
                        MAX_COLOURS as u8,
                    ),
                },
                Kind::Centreline => Mode::Centreline { level: self.level },
            },
            speckle: self.speckle,
            curve: CurveParams {
                alpha_max: self.corners.clamp(0.0, 4.0 / 3.0),
                simplify: self.simplify.clamp(0.0, 5.0),
            },
            tolerance: self.tolerance.clamp(0.1, 10.0),
            off: self.off,
            outer: (self.outer && self.kind != Kind::Centreline).then_some(match self.kind {
                Kind::Colours => self.outer_kind,
                _ => Outer::Each,
            }),
            filters: self.filters(),
            // The image's own pixel size is set where the trace starts.
            ..Params::default()
        }
    }
}

/// Where Trace puts the result (Colours mode always makes new layers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    NewLayer,
    Layer(LayerId),
}

/// The trace for one source and settings: running, done or failed.
enum Job {
    #[cfg(not(target_arch = "wasm32"))]
    Running {
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        rx: std::sync::mpsc::Receiver<Ran>,
    },
    Done(Traced),
    Failed(String),
}

/// A finished job: the trace, the colours it found and the solid preview.
type Ran = (
    Result<Traced, String>,
    Option<Arc<Palette>>,
    Option<Picture>,
);

/// What a search for colours depends on: the reference, its picture, how
/// many were asked for, the filters run first, the colours picked and what
/// goes with them.
type Searched = (
    LayerId,
    usize,
    u8,
    Filters,
    Picked,
    Option<Picked>,
    bool,
    bool,
);

fn searched(source: LayerId, picture: usize, s: &Settings) -> Searched {
    (
        source,
        picture,
        s.colours,
        s.filters(),
        s.picked,
        s.held,
        s.fill,
        s.only(),
    )
}

/// What the picture to pick from depends on: the reference, its picture and
/// the filters.
type Sampled = (LayerId, usize, Filters);

/// The picture the eyedropper takes colours from (#921).
enum Sampling {
    #[cfg(not(target_arch = "wasm32"))]
    Building(std::sync::mpsc::Receiver<Option<Sampler>>),
    Ready(Sampler),
    Failed,
}

/// How far the picture fades behind outlines (#980).
const VEIL: f32 = 0.7;
/// How strong the preview stays at the bottom of its opacity slider (#990).
const FAINT: f32 = 0.15;
/// The width of an outline's edge, in points.
const CASED: f32 = 3.6;

/// The picture as `filters` leave it, the one the trace uses.
fn sampler(bytes: &[u8], filters: Filters) -> Option<Sampler> {
    let img = locus_import::raster::decode(bytes).ok()?;
    Sampler::new(
        img.width,
        img.height,
        &img.pixels,
        filters,
        &Limits::default(),
        &mut Budget::new(locus_trace::DEFAULT_STEPS),
    )
    .ok()
}

/// The open dialog's state (never part of the document, SPEC §11).
#[derive(Default)]
pub struct TraceUi {
    /// The reference being traced; `None` while the dialog is closed.
    pub(crate) source: Option<LayerId>,
    /// Just asked for: bring its window to the front (#712).
    front: bool,
    pub(crate) settings: Settings,
    pub(crate) output: Option<Output>,
    /// What the current job was started for.
    started: Option<(LayerId, Settings, Vec2)>,
    job: Option<Job>,
    /// The colours last found, so ticking one never searches again (#858).
    palette: Option<(Searched, Arc<Palette>)>,
    /// What the job now running or last run would have searched for.
    searching: Option<Searched>,
    /// Why the ticks were thrown away, to say so.
    reset: Option<&'static str>,
    /// The solid preview, until it is made into a texture.
    picture: Option<Picture>,
    /// The solid preview, and how much of the source it covers.
    texture: Option<(egui::TextureHandle, Vec2)>,
    /// The eyedropper is on (#921).
    dropper: bool,
    sampling: Option<(Sampled, Sampling)>,
    /// Where the pointer is on the canvas, and the colour under it.
    swatch: Option<(egui::Pos2, [u8; 3])>,
    /// The pointer is over the picture, with the eyedropper on (#980).
    over_picture: bool,
    /// Why the last pick added nothing, or what made room for it.
    refused: Option<String>,
    /// What is typed in "Add colour".
    hex: String,
    /// The window is being kept above the main one, to pick from it.
    on_top: bool,
    /// The preview's opacity, per cent; `None` is all of it (#990). Not in
    /// [`Settings`]: a change there traces again.
    opacity: Option<u8>,
}

impl std::fmt::Debug for TraceUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TraceUi")
            .field("source", &self.source)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl TraceUi {
    /// How far the preview is turned up, from 0 to 1.
    fn shown(&self) -> f32 {
        f32::from(self.opacity.unwrap_or(100)) / 100.0
    }

    fn cancel(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(Job::Running { cancel, .. }) = &self.job {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.job = None;
        self.started = None;
        self.picture = None;
        self.texture = None;
    }

    /// Is the eyedropper taking the pointer on the canvas?
    pub(crate) fn dropping(&self) -> bool {
        self.dropper && self.source.is_some() && self.settings.kind == Kind::Colours
    }

    pub(crate) fn swatch_off(&mut self) {
        self.swatch = None;
        self.over_picture = false;
    }

    pub(crate) fn stop_dropping(&mut self) {
        self.dropper = false;
        self.swatch_off();
        self.refused = None;
    }

    /// Add a picked or typed colour. Returns why it wasn't, if it wasn't.
    fn pick(&mut self, colour: [u8; 3], at: Option<[u32; 2]>) -> Option<&'static str> {
        let s = &mut self.settings;
        let next = s.picked.as_slice().len();
        let said = if s.picked.position(colour).is_some() {
            Some("That colour is already picked")
        } else if !s.picked.add(colour) {
            Some("16 colours at most: remove one first")
        } else {
            s.picked_at[next] = at;
            if at.is_some() {
                s.picked_under = s.filters();
            }
            self.picked_changed();
            None
        };
        self.refused = said.map(str::to_owned);
        said
    }

    /// The colours are numbered afresh, so the ticks go.
    fn picked_changed(&mut self) {
        if self.settings.off.take().is_some() {
            self.reset = Some("Ticks reset: the picked colours changed");
        }
    }

    /// Picking by hand with nothing listed: nothing is traced until there
    /// is a pick (#1034).
    fn waiting(&self) -> bool {
        self.settings.kind == Kind::Colours && self.dropper && !self.settings.listed()
    }

    /// The colours found for what the dialog now asks.
    fn found(&self) -> Option<&Palette> {
        let (key, palette) = self.palette.as_ref()?;
        (self.settings.chooses() && Some(*key) == self.searching).then(|| &**palette)
    }

    /// Are there colours to tick, and none ticked?
    fn none_ticked(&self) -> bool {
        let listed = self.found().filter(|_| self.settings.listed());
        listed.is_some_and(|p| {
            let off = self.settings.off.unwrap_or_else(|| p.background());
            !p.found().is_empty() && p.found().iter().all(|f| off & (1 << f.number) != 0)
        })
    }

    /// Hold what the search listed beside the picks, so that the next pick
    /// changes none of it.
    fn settle(&mut self, palette: &Palette) {
        let s = &mut self.settings;
        // Picks alone hold nothing: what was searched isn't listed.
        if s.picked.as_slice().is_empty() || !s.choose {
            return;
        }
        s.held = Some(Picked::from_slice(palette.rest()));
        s.merged |= palette.merged();
        s.fill = false;
        s.total();
        if let Some([r, g, b]) = palette.dropped() {
            self.refused = Some(format!(
                "16 colours at most: #{r:02x}{g:02x}{b:02x} made room"
            ));
        }
        // What was just searched is what is now asked.
        if let Some((_, started, _)) = &mut self.started {
            *started = *s;
        }
        if let Some(key) = &mut self.searching {
            *key = searched(key.0, key.1, s);
        }
    }

    fn take(&mut self, (result, palette, picture): Ran) {
        self.picture = picture;
        self.texture = None;
        if let Some(palette) = palette {
            self.settle(&palette);
            if let Some(key) = self.searching {
                self.palette = Some((key, palette));
            }
        }
        self.job = Some(match result {
            Ok(t) => Job::Done(t),
            Err(e) => Job::Failed(e),
        });
    }

    /// The finished trace, if it matches the dialog.
    fn done(&self) -> Option<&Traced> {
        match &self.job {
            Some(Job::Done(t)) => Some(t),
            _ => None,
        }
    }
}

/// Trace `bytes` (a PNG or JPEG) with `params`, within the S5 budget.
fn run(bytes: &[u8], params: &Params, cancel: &mut dyn FnMut() -> bool) -> Result<Traced, String> {
    let img = locus_import::raster::decode(bytes).map_err(|e| e.to_string())?;
    let mut budget = Budget::new(locus_trace::DEFAULT_STEPS).with_cancel(cancel);
    locus_trace::trace(
        img.width,
        img.height,
        &img.pixels,
        params,
        &Limits::default(),
        &mut budget,
    )
    .map_err(|e| match e {
        TraceError::Cancelled => "Cancelled".to_owned(),
        e => e.to_string(),
    })
}

/// As [`run`], with the colours chosen from: `cached` when the search has
/// been done, else searched now and given back.
fn run_chosen(
    bytes: &[u8],
    params: &Params,
    cached: Option<Arc<Palette>>,
    picking: &Picking<'_>,
    cancel: &mut dyn FnMut() -> bool,
) -> Ran {
    let limits = Limits::default();
    let mut budget = Budget::new(locus_trace::DEFAULT_STEPS).with_cancel(cancel);
    let said = |e: TraceError| match e {
        TraceError::Cancelled => "Cancelled".to_owned(),
        e => e.to_string(),
    };
    let palette = match cached {
        Some(p) => p,
        None => {
            let Mode::Colours { count } = params.mode else {
                return (
                    Err("Colours are chosen in Colours mode".to_owned()),
                    None,
                    None,
                );
            };
            let img = match locus_import::raster::decode(bytes) {
                Ok(img) => img,
                Err(e) => return (Err(e.to_string()), None, None),
            };
            match locus_trace::find_colours(
                img.width,
                img.height,
                &img.pixels,
                count,
                picking,
                params.filters,
                &limits,
                &mut budget,
            ) {
                Ok(p) => Arc::new(p),
                Err(e) => return (Err(said(e)), None, None),
            }
        }
    };
    let traced = locus_trace::trace_palette(&palette, params, &limits, &mut budget).map_err(said);
    (traced, Some(palette), None)
}

/// The solid preview of `traced`: its areas filled, or for Centreline the
/// dark area its lines come from. `None` if it can't be made, which leaves
/// the outlines.
fn picture_of(
    img: &RefImage,
    settings: Settings,
    traced: &Traced,
    cancel: &mut dyn FnMut() -> bool,
) -> Option<Picture> {
    // Its own allowance: a good trace is never lost to its preview.
    let mut budget = Budget::new(locus_trace::DEFAULT_STEPS).with_cancel(cancel);
    if settings.kind == Kind::Centreline {
        let px = locus_import::raster::decode(&img.data).ok()?;
        return locus_trace::dark_picture(
            px.width,
            px.height,
            &px.pixels,
            settings.level,
            settings.filters(),
            &Limits::default(),
            &mut budget,
        )
        .ok();
    }
    // One white picture, tinted as it is drawn, unless each colour is its own.
    let tint = (!settings.layer_per_colour()).then_some([255; 3]);
    locus_trace::fill_picture(traced, img.width_px, img.height_px, tint, &mut budget).ok()
}

/// One job: the trace, then the solid preview if asked for.
fn work(
    img: &RefImage,
    settings: Settings,
    params: &Params,
    cached: Option<Arc<Palette>>,
    cancel: &mut dyn FnMut() -> bool,
) -> Ran {
    let (result, palette, _) = if settings.chooses() {
        run_chosen(&img.data, params, cached, &settings.picking(), cancel)
    } else {
        (run(&img.data, params, cancel), None, None)
    };
    let picture = match &result {
        Ok(traced) if settings.solid => picture_of(img, settings, traced, cancel),
        _ => None,
    };
    (result, palette, picture)
}

/// A traced piece on the page, mm.
fn to_shape(img: &RefImage, s: &Seg) -> ImportShape {
    let w = |p: Vec2| img.pixel_to_world(p);
    match *s {
        Seg::Line(a, b) => ImportShape::Line { a: w(a), b: w(b) },
        Seg::Cubic(a, b, c, d) => ImportShape::Cubic {
            a: w(a),
            c1: w(b),
            c2: w(c),
            b: w(d),
        },
    }
}

/// The groups Trace commits: one new layer per colour, or else what was
/// traced on `output`.
pub(crate) fn groups(
    img: &RefImage,
    traced: &Traced,
    layer_per_colour: bool,
    output: Output,
) -> Vec<ShapeGroup> {
    traced
        .groups
        .iter()
        .map(|g| {
            let shapes: Vec<ImportShape> = g
                .paths
                .iter()
                .flat_map(|p| &p.segments)
                .map(|s| to_shape(img, s))
                .collect();
            let target = match (layer_per_colour, output) {
                (true, _) => ShapeTarget::NewLayer {
                    name: format!(
                        "Trace #{:02x}{:02x}{:02x}",
                        g.colour[0], g.colour[1], g.colour[2]
                    ),
                    colour: g.colour,
                    operation: Operation::Draw,
                },
                (false, Output::Layer(l)) => ShapeTarget::Layer(l),
                (false, Output::NewLayer) => ShapeTarget::NewLayer {
                    name: "Trace".to_owned(),
                    colour: [0, 0, 0],
                    operation: Operation::Draw,
                },
            };
            ShapeGroup { target, shapes }
        })
        .collect()
}

impl AppState {
    /// Open the dialog on `layer`'s image, or the first visible image.
    pub(crate) fn open_trace(&mut self, layer: Option<LayerId>) {
        // A picture just inserted stays where it is (#984).
        if self.tools.placing.is_some() {
            self.set_tool(crate::tools::Tool::Select);
        }
        let doc = self.doc.sketcher.document();
        let source = layer
            .filter(|l| doc.image(*l).is_some())
            .or_else(|| self.view.browser_layer.filter(|l| doc.image(*l).is_some()))
            .or_else(|| doc.images().keys().next().copied());
        match source {
            Some(l) => {
                self.tools.trace.source = Some(l);
                self.tools.trace.front = true;
                self.tools.trace.cancel();
                // The ticks were for the picture they were made on.
                self.tools.trace.settings.choose = false;
                self.tools.trace.settings.off = None;
                self.tools.trace.settings.forget_picks();
                self.tools.trace.palette = None;
                self.tools.trace.reset = None;
                self.tools.trace.stop_dropping();
                self.tools.trace.sampling = None;
                self.tools.trace.hex.clear();
                self.tools.trace.on_top = false;
            }
            None => {
                self.doc.notice = Some("Insert an image reference first, then trace it".to_owned());
            }
        }
    }

    /// Start a trace when the source or settings changed; collect a
    /// finished one.
    fn trace_tick(&mut self, ctx: &egui::Context) {
        let Some(source) = self.tools.trace.source else {
            return;
        };
        // The pixel size decides which lines would double up in the drawing
        // (#810), so recalibrating the image traces it again.
        let pixel = self
            .doc
            .sketcher
            .document()
            .image(source)
            .map_or(Vec2::new(1.0, 1.0), |img| img.placement.pixel());
        if !self.reread_picks(ctx, source) {
            return;
        }
        if self.tools.trace.waiting() {
            self.tools.trace.cancel();
            return;
        }
        let want = (source, self.tools.trace.settings, pixel);
        if self.tools.trace.started != Some(want) {
            self.tools.trace.cancel();
            let Some(img) = self.doc.sketcher.document().image(source).cloned() else {
                self.tools.trace.source = None;
                return;
            };
            let mut params = want.1.params();
            params.pixel_mm = want.2;
            self.tools.trace.started = Some(want);
            let settings = want.1;
            let key = searched(source, img.data.as_ptr() as usize, &settings);
            self.tools.trace.searching = Some(key);
            let cached = self
                .tools
                .trace
                .palette
                .as_ref()
                .filter(|(k, _)| *k == key)
                .map(|(_, p)| p.clone());
            #[cfg(not(target_arch = "wasm32"))]
            {
                use std::sync::atomic::{AtomicBool, Ordering};
                let cancel = std::sync::Arc::new(AtomicBool::new(false));
                let (tx, rx) = std::sync::mpsc::channel();
                let flag = cancel.clone();
                let ctx = ctx.clone();
                let spawned = std::thread::Builder::new()
                    .name("locus-trace".to_owned())
                    .spawn(move || {
                        let mut stop = || flag.load(Ordering::Relaxed);
                        let result = work(&img, settings, &params, cached, &mut stop);
                        let _ = tx.send(result);
                        ctx.request_repaint();
                    });
                self.tools.trace.job = Some(match spawned {
                    Ok(_) => Job::Running { cancel, rx },
                    Err(e) => Job::Failed(format!("couldn't start the trace ({})", e.kind())),
                });
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = ctx;
                let mut never = || false;
                let ran = work(&img, settings, &params, cached, &mut never);
                self.tools.trace.take(ran);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(Job::Running { rx, .. }) = &self.tools.trace.job
            && let Ok(result) = rx.try_recv()
        {
            self.tools.trace.take(result);
        }
        if let Some(p) = self.tools.trace.picture.take() {
            let image =
                egui::ColorImage::from_rgba_unmultiplied([p.width, p.height], p.rgba.as_slice());
            let texture = ctx.load_texture("locus-trace", image, egui::TextureOptions::LINEAR);
            self.tools.trace.texture = Some((texture, p.covers));
            ctx.request_repaint();
        }
    }

    /// The Auto trace dialog (M6 design §10).
    pub(crate) fn trace_dialog(&mut self, ctx: &egui::Context) {
        if self.tools.trace.source.is_none() {
            return;
        }
        self.trace_tick(ctx);
        let doc = self.doc.sketcher.document();
        let images: Vec<(LayerId, String)> = doc
            .images()
            .keys()
            .filter_map(|l| doc.layer(*l).map(|layer| (*l, layer.name.clone())))
            .collect();
        let drawing: Vec<(LayerId, String)> = doc
            .layer_order()
            .into_iter()
            .filter_map(|l| doc.layer(l).map(|layer| (l, layer)))
            .filter(|(_, layer)| !layer.locked && !matches!(layer.operation, Operation::Reference))
            .map(|(l, layer)| (l, layer.name.clone()))
            .collect();
        let pixel = self
            .tools
            .trace
            .source
            .and_then(|l| doc.image(l))
            .map(|img| img.placement.pixel());
        // In a window of the app's own, the main one is all the room there is.
        let inside = ctx.content_rect().height();
        // The window opens clear of the picture.
        let view = self.view.rect;
        let avoid = self
            .tools
            .trace
            .source
            .and_then(|l| doc.image(l))
            .and_then(|img| {
                let (w, h) = (f64::from(img.width_px), f64::from(img.height_px));
                let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| {
                    self.view
                        .camera
                        .to_screen(img.pixel_to_world(Vec2::new(x, y)), view)
                });
                let all = egui::Rect::from_points(&corners).intersect(view);
                all.is_positive().then_some(all)
            })
            .unwrap_or(egui::Rect::NOTHING);
        let t = &mut self.tools.trace;
        let mut open = true;
        let mut answer = None;
        crate::dialog::Dialog::new("Auto trace")
            .beside(avoid)
            .front(std::mem::take(&mut t.front))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_size([440.0, 560.0])
            .show(ctx, |ui| {
                // Esc puts the eyedropper away first, and only that.
                if t.dropper
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
                {
                    t.stop_dropping();
                }
                egui::Frame::new().inner_margin(MARGIN).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    // The scroll bar has a gutter to itself (#979).
                    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                    ui.set_width(WIDTH + ui.spacing().scroll.allocated_width());
                    // The window grows with its settings while the screen has
                    // room, and only then do they scroll; the status and the
                    // buttons stay below them.
                    let screen = (!ui.ctx().embed_viewports())
                        .then(|| {
                            ui.input(|i| {
                                let v = i.viewport();
                                let top = v.outer_rect.map_or(0.0, |r| r.min.y);
                                v.monitor_size.map(|m| (m.y, top))
                            })
                        })
                        .flatten();
                    let (screen, top) = screen.unwrap_or((inside, 0.0));
                    let tallest = tallest(screen, top);
                    egui::ScrollArea::vertical()
                        .max_height(tallest)
                        .min_scrolled_height(tallest)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.set_width(WIDTH);
                            crate::theme::follow_focus_in(ui, |ui| {
                                let filtered = t.settings.filters();
                                let source = t.source;
                                picture_group(ui, t, &images, pixel);
                                clean_up_group(ui, &mut t.settings);
                                shapes_group(ui, &mut t.settings);
                                result_group(ui, t, &drawing);
                                // Other filters find other colours.
                                if t.settings.filters() != filtered {
                                    if t.settings.held.is_some() {
                                        t.settings.held = None;
                                        t.settings.fill = true;
                                    }
                                    if t.settings.off.take().is_some() {
                                        t.reset = Some("Ticks reset: the filters changed");
                                    }
                                }
                                // Picked colours are one picture's.
                                if t.source != source {
                                    t.settings.forget_picks();
                                    t.stop_dropping();
                                }
                                if t.settings.kind != Kind::Colours {
                                    t.stop_dropping();
                                }
                            });
                        });
                    let mut status = match &t.job {
                        _ if t.none_ticked() => "Tick at least one colour".to_owned(),
                        _ if t.waiting() => "Click the picture to pick a colour".to_owned(),
                        None => "Starting…".to_owned(),
                        #[cfg(not(target_arch = "wasm32"))]
                        Some(Job::Running { .. }) => "Tracing…".to_owned(),
                        Some(Job::Failed(e)) => e.clone(),
                        Some(Job::Done(tr)) => {
                            let layers = tr.groups.len();
                            format!(
                                "{} curves · {} layer{}",
                                group_digits(tr.segments()),
                                layers,
                                if layers == 1 { "" } else { "s" }
                            )
                        }
                    };
                    // Said here, where it takes no room of its own (#920).
                    if let Some(said) = t.reset
                        && !t.none_ticked()
                        && t.settings.kind == Kind::Colours
                    {
                        status += "\n";
                        status += said;
                    }
                    if let Some(said) = &t.refused {
                        status += "\n";
                        status += said;
                    } else if t.waiting() {
                        status += "\nEsc to stop.";
                    } else if t.dropper {
                        status += "\nClick the picture to pick a colour. Esc to stop.";
                    }
                    // Only an image scaled to almost nothing (#810). Said here,
                    // where a second line moves nothing (#906).
                    if let Some(Job::Done(tr)) = &t.job
                        && tr.doubled > 0
                        && !t.none_ticked()
                    {
                        status += &format!(
                            "\n{} path(s) draw a line twice at this size",
                            group_digits(tr.doubled)
                        );
                    }
                    let ready = match &t.job {
                        _ if t.none_ticked() => Err("Tick at least one colour"),
                        _ if t.waiting() => Err("Click the picture to pick a colour"),
                        Some(Job::Done(tr)) if tr.segments() > 0 => Ok(()),
                        Some(Job::Done(_)) => Err("Nothing to add: change the settings"),
                        Some(Job::Failed(_)) => Err("The trace failed: change the settings"),
                        _ => Err("Still tracing"),
                    };
                    ui.scope(|ui| {
                        ui.set_width(WIDTH);
                        answer =
                            footer_beside(ui, &status, "Trace", "Cancel", Confirm::Primary, ready);
                    });
                    // In a window of its own it would go behind the main
                    // one as the picture is clicked.
                    if t.on_top != t.dropper {
                        t.on_top = t.dropper;
                        let level = if t.dropper {
                            egui::WindowLevel::AlwaysOnTop
                        } else {
                            egui::WindowLevel::Normal
                        };
                        if !ui.ctx().embed_viewports() {
                            ui.ctx()
                                .send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
                        }
                    }
                });
            });
        if answer == Some(Answer::Confirm) {
            self.trace_commit();
        } else if answer == Some(Answer::Cancel) || !open {
            self.tools.trace.cancel();
            self.tools.trace.source = None;
        }
    }

    /// Trace: the preview as geometry, one undo step.
    fn trace_commit(&mut self) {
        let t = &self.tools.trace;
        let (Some(source), Some(traced)) = (t.source, t.done()) else {
            return;
        };
        let doc = self.doc.sketcher.document();
        let Some(img) = doc.image(source) else {
            return;
        };
        let out = t.output.unwrap_or(Output::NewLayer);
        let gs = groups(img, traced, t.settings.layer_per_colour(), out);
        let skipped: usize = gs
            .iter()
            .map(|g| locus_doc::reference::refused(&g.shapes))
            .sum();
        match shapes_command(doc, "Auto trace", &gs) {
            Ok(cmd) => {
                if self.apply_reporting(&cmd) {
                    if skipped > 0 {
                        self.doc.notice = Some(format!(
                            "Traced, but skipped {skipped} piece(s) that can't be drawn"
                        ));
                    }
                    self.tools.trace.cancel();
                    self.tools.trace.source = None;
                }
            }
            Err(e) => self.doc.notice = Some(e.to_string()),
        }
    }

    /// The eyedropper on the canvas (#921): the colour under the pointer,
    /// and a click that takes it. Nothing is selected or drawn.
    pub(crate) fn dropper_input(&mut self, ui: &egui::Ui, resp: &egui::Response, rect: egui::Rect) {
        self.tools.trace.swatch_off();
        let Some(source) = self.tools.trace.source else {
            return;
        };
        self.read_picture(ui.ctx(), source);
        let Some(img) = self.doc.sketcher.document().image(source) else {
            return;
        };
        let Some(pointer) = resp.hover_pos() else {
            return;
        };
        let at = img.world_to_pixel(self.view.camera.to_world(pointer, rect));
        let inside = at.x >= 0.0
            && at.y >= 0.0
            && at.x < f64::from(img.width_px)
            && at.y < f64::from(img.height_px);
        let ready = match self.tools.trace.sampling.as_ref().map(|s| &s.1) {
            Some(Sampling::Ready(s)) => Some(s),
            _ => None,
        };
        let colour = ready.filter(|_| inside).and_then(|s| s.at(at.x, at.y));
        self.tools.trace.over_picture = inside;
        let see_through = inside && ready.is_some() && colour.is_none();
        ui.ctx().set_cursor_icon(match (inside, ready.is_some()) {
            (true, true) => egui::CursorIcon::Crosshair,
            (true, false) => egui::CursorIcon::Progress,
            (false, _) => egui::CursorIcon::NotAllowed,
        });
        self.tools.trace.swatch = colour.map(|c| (pointer, c));
        if !resp.clicked_by(egui::PointerButton::Primary) {
            return;
        }
        let said = match colour {
            Some(c) => {
                // On the picture, so neither is negative.
                let place = [at.x as u32, at.y as u32];
                self.tools.trace.pick(c, Some(place))
            }
            None if see_through => {
                let said = "That spot is see-through: no colour there";
                self.tools.trace.refused = Some(said.to_owned());
                Some(said)
            }
            None => return,
        };
        self.doc.notice = said.map(str::to_owned);
        // The window shows the list.
        ui.ctx().request_repaint();
    }

    /// Have the picture `source` ready as the filters leave it, to take
    /// colours from: built off the UI thread where there is one.
    fn read_picture(&mut self, ctx: &egui::Context, source: LayerId) {
        let Some(img) = self.doc.sketcher.document().image(source) else {
            return;
        };
        let filters = self.tools.trace.settings.filters();
        let key = (source, img.data.as_ptr() as usize, filters);
        if self
            .tools
            .trace
            .sampling
            .as_ref()
            .is_none_or(|s| s.0 != key)
        {
            #[cfg(not(target_arch = "wasm32"))]
            let job = {
                let (tx, rx) = std::sync::mpsc::channel();
                let (data, ctx) = (img.data.clone(), ctx.clone());
                let spawned = std::thread::Builder::new()
                    .name("locus-sample".to_owned())
                    .spawn(move || {
                        let _ = tx.send(sampler(&data, filters));
                        ctx.request_repaint();
                    });
                match spawned {
                    Ok(_) => Sampling::Building(rx),
                    Err(_) => Sampling::Failed,
                }
            };
            #[cfg(target_arch = "wasm32")]
            let job = sampler(&img.data, filters).map_or(Sampling::Failed, Sampling::Ready);
            self.tools.trace.sampling = Some((key, job));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((_, job)) = &mut self.tools.trace.sampling
            && let Sampling::Building(rx) = job
        {
            use std::sync::mpsc::TryRecvError;
            match rx.try_recv() {
                Ok(Some(s)) => *job = Sampling::Ready(s),
                Ok(None) | Err(TryRecvError::Disconnected) => *job = Sampling::Failed,
                Err(TryRecvError::Empty) => {}
            }
        }
    }

    /// Read the picks again after a filter changed (#980). `false` while
    /// the picture is still being read: nothing is traced until then.
    fn reread_picks(&mut self, ctx: &egui::Context, source: LayerId) -> bool {
        if !self.tools.trace.settings.stale_picks() {
            return true;
        }
        self.read_picture(ctx, source);
        let t = &mut self.tools.trace;
        match t.sampling.as_ref().map(|s| &s.1) {
            Some(Sampling::Ready(picture)) => t.settings.resample(picture),
            // Nothing to read them from: they stay as they were.
            Some(Sampling::Failed) | None => {
                t.settings.picked_under = t.settings.filters();
            }
            #[cfg(not(target_arch = "wasm32"))]
            Some(Sampling::Building(_)) => {
                t.cancel();
                return false;
            }
        }
        true
    }

    /// The colour the eyedropper would take, beside the pointer.
    pub(crate) fn draw_swatch(&self, painter: &egui::Painter, rect: egui::Rect) {
        let t = &self.tools.trace;
        let Some((at, [r, g, b])) = t.swatch.filter(|_| t.dropping()) else {
            return;
        };
        let text = painter.layout_no_wrap(
            format!("#{r:02x}{g:02x}{b:02x}"),
            egui::FontId::monospace(12.0),
            painter.ctx().global_style().visuals.strong_text_color(),
        );
        let size = vec2(34.0 + text.size().x + 6.0, 34.0);
        // Below and right of the pointer, or on its other side at an edge.
        let mut min = at + vec2(14.0, 14.0);
        if min.x + size.x > rect.right() {
            min.x = at.x - 14.0 - size.x;
        }
        if min.y + size.y > rect.bottom() {
            min.y = at.y - 14.0 - size.y;
        }
        let back = egui::Rect::from_min_size(min, size);
        let visuals = painter.ctx().global_style().visuals.clone();
        painter.rect_filled(back, 4.0, visuals.window_fill);
        painter.rect_stroke(back, 4.0, visuals.window_stroke, egui::StrokeKind::Inside);
        let swatch = egui::Rect::from_min_size(min + vec2(4.0, 4.0), vec2(26.0, 26.0));
        painter.rect_filled(swatch, 2.0, Color32::from_rgb(r, g, b));
        painter.rect_stroke(
            swatch,
            2.0,
            visuals.widgets.noninteractive.bg_stroke,
            egui::StrokeKind::Inside,
        );
        painter.galley(
            egui::pos2(swatch.right() + 6.0, back.center().y - text.size().y / 2.0),
            text,
            visuals.strong_text_color(),
        );
    }

    /// The finished trace and its picture, while the preview is shown.
    fn previewed(&self) -> Option<(&Traced, LayerId, &RefImage)> {
        let t = &self.tools.trace;
        // The picture itself has to show while picking from it (#980).
        if t.dropping() && t.over_picture {
            return None;
        }
        let source = t.source?;
        let img = self.doc.sketcher.document().image(source)?;
        Some((t.done()?, source, img))
    }

    /// What stands between the picture and its preview (#980): the picture
    /// fades back behind outlines, and is covered behind solid areas. Under
    /// the sketch, and only on screen: the picture's own opacity stays.
    pub(crate) fn draw_trace_backdrop(
        &self,
        painter: &egui::Painter,
        rect: egui::Rect,
        pal: &crate::render::Palette,
    ) {
        let Some((_, source, img)) = self.previewed() else {
            return;
        };
        let doc = self.doc.sketcher.document();
        if !doc.layer(source).is_some_and(|l| l.visible) {
            return;
        }
        let (w, h) = (f64::from(img.width_px), f64::from(img.height_px));
        let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| {
            self.view
                .camera
                .to_screen(img.pixel_to_world(Vec2::new(x, y)), rect)
        });
        let solid = self.tools.trace.texture.is_some();
        // The picture comes back as the preview fades (#990).
        let veil = if solid { 1.0 } else { VEIL } * self.tools.trace.shown();
        painter.add(egui::Shape::convex_polygon(
            corners.to_vec(),
            pal.background.gamma_multiply(veil),
            Stroke::NONE,
        ));
    }

    /// The finished trace drawn over its reference (the dialog's preview).
    pub(crate) fn draw_trace_preview(&self, frame: &Frame<'_>) {
        let t = &self.tools.trace;
        let Some((traced, _, img)) = self.previewed() else {
            return;
        };
        let s = |p: Vec2| frame.view.to_screen(img.pixel_to_world(p), frame.rect);
        let strength = FAINT + (1.0 - FAINT) * t.shown();
        if let Some((texture, covers)) = &t.texture {
            let centreline = t.settings.kind == Kind::Centreline;
            // The other pictures are white or already in their colours.
            let tint = if centreline || t.settings.layer_per_colour() {
                Color32::WHITE
            } else {
                frame.pal.selected
            };
            let tint = tint.gamma_multiply(strength);
            let mut mesh = egui::Mesh::with_texture(texture.id());
            for (u, v) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: s(Vec2::new(covers.x * u, covers.y * v)),
                    uv: egui::pos2(u as f32, v as f32),
                    color: tint,
                });
            }
            mesh.indices.extend([0, 1, 2, 0, 2, 3]);
            frame.painter.add(egui::Shape::mesh(mesh));
        }
        let lines: Vec<Vec<egui::Pos2>> = traced
            .groups
            .iter()
            .flat_map(|g| &g.paths)
            .flat_map(|p| &p.segments)
            .map(|seg| match *seg {
                Seg::Line(a, b) => vec![s(a), s(b)],
                Seg::Cubic(..) => (0..=12).map(|k| s(seg.at(f64::from(k) / 12.0))).collect(),
            })
            .collect();
        let ink = frame.pal.constrained.gamma_multiply(strength);
        // Areas get a thin edge, so that one the colour of the canvas still
        // shows. Centreline makes lines, not areas.
        if t.texture.is_some() && t.settings.kind != Kind::Centreline {
            let edge = Stroke::new(1.0, ink.gamma_multiply(0.6));
            for pts in lines {
                frame.painter.add(egui::Shape::line(pts, edge));
            }
            return;
        }
        // A line with an edge of the opposite shade shows on any picture.
        // Every edge first, so none cuts a neighbouring line.
        for stroke in [
            Stroke::new(CASED, frame.pal.background.gamma_multiply(strength)),
            Stroke::new(1.4, ink),
        ] {
            for pts in &lines {
                frame.painter.add(egui::Shape::line(pts.clone(), stroke));
            }
        }
    }
}

/// A group's bold heading, with a line between it and the one before.
/// How tall the settings may be before they scroll, on a screen `screen`
/// tall with the window's top at `top`. A top from a second monitor says
/// little, so it never takes more than a quarter of the room.
fn tallest(screen: f32, top: f32) -> f32 {
    (screen - top.clamp(0.0, screen / 4.0) - AROUND).max(120.0)
}

fn heading(ui: &mut Ui, title: &str) {
    let r = ui.label(RichText::new(title).strong());
    ui.ctx().accesskit_node_builder(r.id, |n| {
        n.set_role(egui::accesskit::Role::Heading);
        n.set_label(title);
        n.set_level(2);
    });
}

fn between_groups(ui: &mut Ui) {
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(6.0);
}

/// One part of a row, `width` wide.
fn cell(ui: &mut Ui, width: f32, layout: Layout, add: impl FnOnce(&mut Ui)) {
    let size = vec2(width, ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(size, layout, |ui| {
        ui.set_min_width(width);
        add(ui);
    });
}

fn label_cell(ui: &mut Ui, label: &str) {
    cell(ui, LABEL, Layout::left_to_right(Align::Center), |ui| {
        ui.weak(label);
    });
}

/// A label, then `add` to the right-hand edge.
fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        label_cell(ui, label);
        add(ui);
    });
}

/// A row with a number box in the column at the right: `first` in the label
/// column, then `middle`, then `number`. Drawn in that order, as Tab goes.
fn number_row(
    ui: &mut Ui,
    first: impl FnOnce(&mut Ui),
    middle: impl FnOnce(&mut Ui),
    number: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        let left = Layout::left_to_right(Align::Center);
        cell(ui, LABEL, left, first);
        let wide = WIDTH - LABEL - NUMBER - 2.0 * ui.spacing().item_spacing.x;
        cell(ui, wide, left, middle);
        cell(ui, NUMBER, Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().interact_size.x = NUMBER;
            number(ui);
        });
    });
}

fn weak(text: &str) -> impl FnOnce(&mut Ui) {
    move |ui| {
        ui.weak(text);
    }
}

/// Names a control whose label is only beside it, for a screen reader.
fn named(r: egui::Response, name: &str) -> egui::Response {
    r.ctx.accesskit_node_builder(r.id, |n| n.set_label(name));
    r
}

/// A slider across the room it has, its number box being elsewhere.
fn slider<N: egui::emath::Numeric>(
    ui: &mut Ui,
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
    name: &str,
) -> egui::Response {
    ui.spacing_mut().slider_width = ui.available_width();
    named(
        crate::theme::slider(ui, egui::Slider::new(value, range).show_value(false)),
        name,
    )
}

/// The picture: which, how it is read, and that mode's own settings.
fn picture_group(ui: &mut Ui, t: &mut TraceUi, images: &[(LayerId, String)], pixel: Option<Vec2>) {
    heading(ui, "Picture");
    let calibrated = pixel.map(|px| format!("Calibrated: {:.3} × {:.3} mm/px", px.x, px.y));
    ui.horizontal(|ui| {
        cell(ui, LABEL, Layout::left_to_right(Align::Center), |ui| {
            let r = ui.weak("Source");
            if let Some(said) = &calibrated {
                r.on_hover_text(said);
            }
        });
        let name = images
            .iter()
            .find(|(l, _)| Some(*l) == t.source)
            .map_or("—", |(_, n)| n.as_str());
        let r = crate::theme::pick_one(
            crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt("trace-source"), ui)
                .width(ui.available_width())
                .selected_text(name),
            ui,
            |ui| {
                for (l, n) in images {
                    ui.selectable_value(&mut t.source, Some(*l), n);
                }
            },
        )
        .response;
        if let Some(said) = calibrated {
            r.ctx
                .accesskit_node_builder(r.id, |n| n.set_description(said.as_str()));
            // Its hint isn't its name.
            named(r.on_hover_text(said), "Source");
        }
    });
    row(ui, "Mode", |ui| {
        if let Some(k) = crate::theme::segmented(
            ui,
            t.settings.kind,
            &[
                (Kind::Threshold, "Threshold"),
                (Kind::Edges, "Edges"),
                (Kind::Colours, "Colours"),
                (Kind::Centreline, "Centreline"),
            ],
        ) {
            t.settings.kind = k;
        }
    });
    if t.settings.kind == Kind::Colours {
        colour_rows(ui, t);
        return;
    }
    let s = &mut t.settings;
    let mut auto = s.level.is_none();
    let mut level = s.level.unwrap_or(128);
    let off = "Untick Auto to set it";
    ui.horizontal(|ui| {
        let left = Layout::left_to_right(Align::Center);
        label_cell(ui, "Threshold");
        let wide = WIDTH - LABEL - NUMBER - 2.0 * ui.spacing().item_spacing.x;
        cell(ui, wide, left, |ui| {
            crate::theme::checkbox(ui, &mut auto, "Auto")
                .on_hover_text("Choose the level for this picture (Otsu's method)");
            ui.add_enabled_ui(!auto, |ui| {
                slider(ui, &mut level, 0..=255, "Threshold level")
            })
            .response
            .on_disabled_hover_text(off);
        });
        cell(ui, NUMBER, Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().interact_size.x = NUMBER;
            let r = ui.add_enabled(!auto, egui::DragValue::new(&mut level).range(0..=255));
            named(r, "Threshold level").on_disabled_hover_text(off);
        });
    });
    s.level = if auto { None } else { Some(level) };
}

fn clean_up_group(ui: &mut Ui, s: &mut Settings) {
    between_groups(ui);
    heading(ui, "Clean up");
    filter_row(
        ui,
        "Blur first",
        "Blurs the picture first, so noise and grain drop out",
        (&mut s.low, &mut s.low_radius),
    );
    filter_row(
        ui,
        "Even out light",
        "Takes away shadows and uneven light. A solid area much wider than the radius goes hollow. It does little in Edges mode",
        (&mut s.high, &mut s.high_radius),
    );
    number_row(
        ui,
        weak("Ignore smaller than"),
        |_| {},
        |ui| {
            let r = ui.add(
                egui::DragValue::new(&mut s.speckle)
                    .range(0..=10_000)
                    .suffix(" px"),
            );
            named(r, "Ignore smaller than").on_hover_text("Shapes this small are dropped");
        },
    );
}

fn shapes_group(ui: &mut Ui, s: &mut Settings) {
    between_groups(ui);
    heading(ui, "Shapes");
    if s.kind == Kind::Centreline {
        number_row(
            ui,
            weak("Tolerance"),
            |_| {},
            |ui| {
                let r = ui.add(
                    egui::DragValue::new(&mut s.tolerance)
                        .range(0.1..=10.0)
                        .speed(0.05)
                        .suffix(" px"),
                );
                named(r, "Tolerance").on_hover_text("How far a line may stray from the centre");
            },
        );
        return;
    }
    let corners = "Lower makes more corners; 0 gives straight lines only";
    let mut value = s.corners;
    ui.horizontal(|ui| {
        let left = Layout::left_to_right(Align::Center);
        label_cell(ui, "Corners");
        let wide = WIDTH - LABEL - NUMBER - 2.0 * ui.spacing().item_spacing.x;
        cell(ui, wide, left, |ui| {
            slider(ui, &mut value, 0.0..=1.33, "Corners").on_hover_text(corners);
        });
        cell(ui, NUMBER, Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().interact_size.x = NUMBER;
            let r = ui.add(
                egui::DragValue::new(&mut value)
                    .range(0.0..=1.33)
                    .speed(0.01)
                    .fixed_decimals(2),
            );
            named(r, "Corners").on_hover_text(corners);
        });
    });
    s.corners = value;
    number_row(
        ui,
        weak("Simplify"),
        |_| {},
        |ui| {
            let r = ui.add(
                egui::DragValue::new(&mut s.simplify)
                    .range(0.0..=5.0)
                    .speed(0.05)
                    .suffix(" px"),
            );
            named(r, "Simplify").on_hover_text(
            "Joins smooth curves that stay within this distance: higher gives fewer, smoother curves; 0 keeps every curve",
        );
        },
    );
    ui.horizontal(|ui| {
        crate::theme::checkbox(ui, &mut s.outer, "Outer edge only")
            .on_hover_text("Trace each shape's outside and fill its holes");
    });
    if s.outer && s.kind == Kind::Colours {
        row(ui, "Edge around", |ui| {
            if let Some(o) = crate::theme::segmented(
                ui,
                s.outer_kind,
                &[(Outer::Each, "Each colour"), (Outer::Around, "Everything")],
            ) {
                s.outer_kind = o;
            }
        });
    }
}

fn result_group(ui: &mut Ui, t: &mut TraceUi, drawing: &[(LayerId, String)]) {
    between_groups(ui);
    heading(ui, "Result");
    if !t.settings.layer_per_colour() {
        row(ui, "Output layer", |ui| {
            let current = t.output.unwrap_or(Output::NewLayer);
            let name = match current {
                Output::NewLayer => "New layer \"Trace\"".to_owned(),
                Output::Layer(l) => drawing
                    .iter()
                    .find(|(id, _)| *id == l)
                    .map_or_else(|| "New layer \"Trace\"".to_owned(), |(_, n)| n.clone()),
            };
            crate::theme::pick_one(
                crate::theme::FitsWindow::fits(egui::ComboBox::from_id_salt("trace-output"), ui)
                    .width(ui.available_width())
                    .selected_text(name),
                ui,
                |ui| {
                    ui.selectable_value(
                        &mut t.output,
                        Some(Output::NewLayer),
                        "New layer \"Trace\"",
                    );
                    for (l, n) in drawing {
                        ui.selectable_value(&mut t.output, Some(Output::Layer(*l)), n);
                    }
                },
            );
        });
    }
    row(ui, "Preview", |ui| {
        if let Some(solid) = crate::theme::segmented_clicked(
            ui,
            t.settings.solid,
            &[(false, "Outline"), (true, "Solid")],
        ) {
            t.settings.solid = solid;
            // Asked to see the preview (#980).
            t.stop_dropping();
        }
    });
    let before = t.opacity.unwrap_or(100);
    let now = std::cell::Cell::new(before);
    number_row(
        ui,
        weak("Opacity"),
        |ui| {
            let mut v = now.get();
            slider(ui, &mut v, 0..=100, "Preview opacity")
                .on_hover_text("Turn the preview down to see the picture under it");
            now.set(v);
        },
        |ui| {
            let mut v = now.get();
            let r = ui.add(egui::DragValue::new(&mut v).range(0..=100).suffix(" %"));
            named(r, "Preview opacity").on_hover_text("Per cent");
            now.set(v);
        },
    );
    if now.get() != before {
        t.opacity = Some(now.get());
        // Asked to see the preview (#980).
        t.stop_dropping();
    }
}

/// `#rrggbb`, with or without the `#`, or the short `#rgb`.
fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let t = text.trim();
    let t = t.strip_prefix('#').unwrap_or(t);
    if !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let pair = |i: usize| u8::from_str_radix(t.get(i..i + 2)?, 16).ok();
    let one = |i: usize| {
        u8::from_str_radix(t.get(i..i + 1)?, 16)
            .ok()
            .map(|v| v * 17)
    };
    match t.len() {
        6 => Some([pair(0)?, pair(2)?, pair(4)?]),
        3 => Some([one(0)?, one(1)?, one(2)?]),
        _ => None,
    }
}

/// "Pick colour" and "Add colour" (#921).
fn pick_rows(ui: &mut Ui, t: &mut TraceUi) {
    row(ui, "", |ui| {
        // Always there; off once the picture's colours are listed (#1034).
        if ui
            .add_enabled(!t.settings.choose, egui::Button::new("Find colours"))
            .on_hover_text("List the picture's colours, to leave some out")
            .on_disabled_hover_text(
                "The picture's colours are listed. Change Colours for more or fewer.",
            )
            .clicked()
        {
            t.settings.choose = true;
            if !t.settings.picked.as_slice().is_empty() && t.settings.off.take().is_some() {
                t.reset = Some("Ticks reset: the colours traced changed");
            }
        }
        let r = ui
            .add(egui::Button::new("Pick colour").selected(t.dropper))
            .on_hover_text("Click the picture to add the colour there; Esc stops");
        if r.clicked() {
            if t.dropper {
                t.stop_dropping();
            } else {
                t.dropper = true;
                t.refused = None;
            }
        }
        if ui
            .add_enabled(t.settings.listed(), egui::Button::new("Clear"))
            .on_hover_text("Empty the list of colours")
            .on_disabled_hover_text("No colours listed")
            .clicked()
        {
            t.settings.clear_colours();
            t.stop_dropping();
            t.hex.clear();
            t.reset = None;
        }
    });
    row(ui, "Add colour", |ui| {
        let field = ui.add(
            egui::TextEdit::singleline(&mut t.hex)
                .hint_text("#rrggbb")
                .char_limit(7)
                .desired_width(88.0),
        );
        let field = named(field, "Add colour, hex code");
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let typed = parse_hex(&t.hex);
        let add = ui
            .add_enabled(typed.is_some(), egui::Button::new("Add"))
            .on_disabled_hover_text("Type six hex digits, like #1a2b3c");
        if (add.clicked() || enter)
            && let Some(colour) = typed
            && t.pick(colour, None).is_none()
        {
            t.hex.clear();
        }
    });
}

/// The number of colours, and once found, the colours to tick (#858).
fn colour_rows(ui: &mut Ui, t: &mut TraceUi) {
    let s = &mut t.settings;
    let hover = if s.layer_per_colour() {
        "Each colour goes on its own new layer"
    } else {
        "How many colours to tell apart"
    };
    let range = s.counts();
    // Picks alone: the number says how many, and can't be set (#1034).
    let only = s.only();
    let mut value = if only {
        s.picked.as_slice().len() as u8
    } else {
        s.colours
    };
    let before = value;
    let off = "Only your picked colours are traced. Find colours adds the picture's colours.";
    ui.add_enabled_ui(!only, |ui| {
        ui.horizontal(|ui| {
            let left = Layout::left_to_right(Align::Center);
            label_cell(ui, "Colours");
            let wide = WIDTH - LABEL - NUMBER - 2.0 * ui.spacing().item_spacing.x;
            cell(ui, wide, left, |ui| {
                slider(ui, &mut value, range.clone(), "Number of colours")
                    .on_hover_text(hover)
                    .on_disabled_hover_text(off);
            });
            cell(ui, NUMBER, Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().interact_size.x = NUMBER;
                let r = ui.add(egui::DragValue::new(&mut value).range(range.clone()));
                named(r, "Number of colours")
                    .on_hover_text(hover)
                    .on_disabled_hover_text(off);
            });
        })
    });
    if value != before {
        s.set_colours(value);
        if s.off.take().is_some() {
            t.reset = Some("Ticks reset: new number of colours");
        }
    }
    pick_rows(ui, t);
    if !t.settings.listed() {
        list_space(ui, 0, "No colours listed");
        return;
    }
    let Some(palette) = t
        .palette
        .as_ref()
        .filter(|(key, _)| Some(*key) == t.searching && *key == searched(key.0, key.1, &t.settings))
        .map(|(_, p)| p.clone())
    else {
        let s = &t.settings;
        let due = if s.choose {
            usize::from(s.colours)
        } else {
            s.picked.as_slice().len()
        };
        list_space(ui, due, "Finding colours…");
        return;
    };
    colour_grid(ui, t, &palette);
}

/// The height of the list for `colours`: two rows even when empty, so that
/// the window doesn't jump (#1034), and [`GRID_ROWS`] at most.
fn list_height(ui: &Ui, colours: usize) -> f32 {
    let rows = colours.div_ceil(GRID_COLUMNS).clamp(2, GRID_ROWS) as f32;
    rows * ui.spacing().interact_size.y + (rows - 1.0) * LIST_GAP
}

/// The list's room with no colours in it to show.
fn list_space(ui: &mut Ui, colours: usize, said: &str) {
    let size = vec2(WIDTH, list_height(ui, colours));
    ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
        ui.set_min_size(size);
        ui.weak(said);
    });
}

/// The colours to tick, across and then down (#920). Past [`GRID_ROWS`] rows
/// the grid scrolls inside itself. Each cell leaves room at its right for a
/// remove button (#921).
fn colour_grid(ui: &mut Ui, t: &mut TraceUi, palette: &locus_trace::Palette) {
    let mut off = t.settings.off.unwrap_or_else(|| palette.background());
    let cells: Vec<_> = palette.found().iter().enumerate().collect();
    let mut remove = None;
    let height = ui.spacing().interact_size.y;
    let gap = LIST_GAP;
    let tall = list_height(ui, cells.len());
    // More rows than show: the list's own bar takes room from its columns.
    // It keeps the app's usual bar, not the window's solid one, which would
    // leave the hex codes too little.
    let scroll = ui.ctx().global_style().spacing.scroll;
    let bar = if cells.len().div_ceil(GRID_COLUMNS) > GRID_ROWS {
        scroll.allocated_width()
    } else {
        0.0
    };
    let width = (WIDTH - bar - (GRID_COLUMNS - 1) as f32 * GRID_GAP) / GRID_COLUMNS as f32;
    ui.scope(|ui| {
        ui.spacing_mut().scroll = scroll;
        ui.spacing_mut().item_spacing = vec2(GRID_GAP, gap);
        egui::ScrollArea::vertical()
            .id_salt("trace-colours")
            .max_height(tall)
            .min_scrolled_height(tall)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                crate::theme::follow_focus_in(ui, |ui| {
                    for across in cells.chunks(GRID_COLUMNS) {
                        ui.horizontal(|ui| {
                            for &(i, f) in across {
                                cell(ui, width, Layout::left_to_right(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let [r, g, b] = f.colour;
                                    let side = height * 0.8;
                                    let (swatch, _) = ui.allocate_exact_size(
                                        vec2(side, side),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        swatch,
                                        2.0,
                                        Color32::from_rgb(r, g, b),
                                    );
                                    ui.painter().rect_stroke(
                                        swatch,
                                        2.0,
                                        ui.visuals().widgets.noninteractive.bg_stroke,
                                        egui::StrokeKind::Inside,
                                    );
                                    if f.picked {
                                        // A small eyedropper on the swatch, to
                                        // show on it light or dark.
                                        let light = 299 * u32::from(r)
                                            + 587 * u32::from(g)
                                            + 114 * u32::from(b)
                                            > 128_000;
                                        let ink = if light {
                                            Color32::BLACK
                                        } else {
                                            Color32::WHITE
                                        };
                                        crate::views::icons::paint(
                                            ui.painter(),
                                            swatch.shrink(1.0),
                                            "ui.eyedropper",
                                            "",
                                            ink,
                                        );
                                    }
                                    let bit = 1 << f.number;
                                    let mut on = off & bit == 0;
                                    let name = format!("{} #{r:02x}{g:02x}{b:02x}", i + 1);
                                    let ticked = crate::theme::checkbox(ui, &mut on, name.as_str());
                                    if f.picked {
                                        ticked.ctx.accesskit_node_builder(ticked.id, |n| {
                                            n.set_description("Picked colour");
                                        });
                                        let x = ui
                                            .add(egui::Button::new("×").small().frame(false))
                                            .on_hover_text("Remove this picked colour");
                                        let said = format!("Remove #{r:02x}{g:02x}{b:02x}");
                                        if named(x, &said).clicked() {
                                            remove = t.settings.picked.position(f.colour);
                                        }
                                    }
                                    if ticked.changed() {
                                        off ^= bit;
                                        t.settings.off = Some(off);
                                        t.reset = None;
                                    }
                                });
                            }
                        });
                    }
                });
            });
    });
    if let Some(i) = remove {
        t.settings.unpick(i);
        t.refused = None;
        t.picked_changed();
    }
}

/// One filter: its tick box, and its radius.
fn filter_row(ui: &mut Ui, tick: &str, hover: &str, (on, radius): (&mut bool, &mut u8)) {
    let mut ticked = *on;
    number_row(
        ui,
        |ui| {
            crate::theme::checkbox(ui, &mut ticked, tick).on_hover_text(hover);
        },
        |_| {},
        |ui| {
            let r = ui.add_enabled(
                *on,
                egui::DragValue::new(radius)
                    .range(1..=MAX_RADIUS)
                    .suffix(" px"),
            );
            named(r, &format!("{tick} radius")).on_disabled_hover_text("Tick the box to set it");
        },
    );
    *on = ticked;
}

/// `1284` as "1 284".
fn group_digits(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A 40 × 40 PNG with a black square in the middle.
    /// The trace of a document's first reference with and without
    /// Simplify (#505): `LOCUS_PROFILE_FILE`, `--ignored --nocapture`.
    #[test]
    #[ignore = "profiling; needs LOCUS_PROFILE_FILE"]
    fn simplify_on_a_real_reference() {
        let Some(p) = std::env::var_os("LOCUS_PROFILE_FILE") else {
            return;
        };
        let doc = locus_doc::file::load(&std::fs::read_to_string(p).unwrap()).unwrap();
        let img = doc.images().values().next().unwrap().clone();
        for simplify in [0.0, 0.2, 0.5, 1.0] {
            let s = Settings {
                simplify,
                ..Settings::default()
            };
            let t = std::time::Instant::now();
            let traced = run(&img.data, &s.params(), &mut || false).unwrap();
            let (mut lines, mut curves) = (0, 0);
            for p in traced.groups.iter().flat_map(|g| &g.paths) {
                for seg in &p.segments {
                    match seg {
                        Seg::Line(..) => lines += 1,
                        Seg::Cubic(..) => curves += 1,
                    }
                }
            }
            println!(
                "simplify {simplify} px: {lines} lines, {curves} curves, {:.0} ms",
                t.elapsed().as_secs_f64() * 1000.0
            );
        }
    }

    fn square_png() -> Vec<u8> {
        let mut img = image::RgbaImage::new(40, 40);
        for (x, y, p) in img.enumerate_pixels_mut() {
            let ink = (10..30).contains(&x) && (10..30).contains(&y);
            *p = if ink {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([255, 255, 255, 255])
            };
        }
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn a_traced_square_lands_at_the_references_placement_in_one_step() {
        let mut c = AppState::default();
        c.load(locus_doc::Document::new());
        let (cmd, _) = locus_import::reference_command_at(
            c.document(),
            "photo.png",
            &square_png(),
            Vec2::new(100.0, 50.0),
        )
        .unwrap();
        c.apply(&cmd).unwrap();
        let layer = *c.document().images().keys().next().unwrap();
        let img = c.document().image(layer).cloned().unwrap();
        let mut never = || false;
        let traced = run(&img.data, &Settings::default().params(), &mut never).unwrap();
        assert_eq!(traced.segments(), 4);
        let gs = groups(&img, &traced, false, Output::NewLayer);
        let cmd = shapes_command(c.document(), "Auto trace", &gs).unwrap();
        let before = c.document().entities().len();
        c.apply(&cmd).unwrap();
        assert_eq!(c.undo_label(), Some("Auto trace"));
        let doc = c.document();
        let new: Vec<Vec2> = doc
            .entities()
            .iter()
            .filter_map(|(id, _)| doc.point_pos(id))
            .collect();
        // The square's corners: pixels 10 and 30 of a 40 px image at
        // 96 dpi, centred on (100, 50).
        let px = locus_doc::image::DEFAULT_MM_PER_PX;
        let corner = img.pixel_to_world(Vec2::new(10.0, 10.0));
        assert!(new.iter().any(|p| p.distance(corner) < 1e-9));
        assert!((img.pixel_to_world(Vec2::new(30.0, 10.0)).x - corner.x - 20.0 * px).abs() < 1e-9);
        assert_eq!(doc.entities().len(), before + 8, "4 points + 4 lines");
        c.undo();
        assert_eq!(c.document().entities().len(), before);
    }

    /// #715: every Corners value on the slider adds its trace, as one undo
    /// step. Above 1, a square's corner curves have both handles on the
    /// vertex, which lost the whole trace.
    #[test]
    fn every_corners_value_traces_a_square_and_a_disc() {
        let png_of = |ink: &dyn Fn(u32, u32) -> bool| {
            let img = image::RgbaImage::from_fn(64, 64, |x, y| {
                let v = if ink(x, y) { 0 } else { 255 };
                image::Rgba([v, v, v, 255])
            });
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let square = png_of(&|x, y| (12..52).contains(&x) && (12..52).contains(&y));
        let disc = png_of(&|x, y| (f64::from(x) - 32.0).hypot(f64::from(y) - 32.0) < 22.0);
        for (name, png) in [("square", square), ("disc", disc)] {
            let mut c = AppState::default();
            c.load(locus_doc::Document::new());
            let (cmd, _) =
                locus_import::reference_command_at(c.document(), "p.png", &png, Vec2::ZERO)
                    .unwrap();
            c.apply(&cmd).unwrap();
            let img = c.document().images().values().next().unwrap().clone();
            let before = c.document().entities().len();
            for step in 0..=134 {
                let corners = f64::from(step.min(133)) / 100.0;
                let settings = Settings {
                    corners,
                    ..Settings::default()
                };
                // The last step is the clamp's own value, just past 1.33.
                let mut params = settings.params();
                if step == 134 {
                    params.curve.alpha_max = 4.0 / 3.0;
                }
                let traced = run(&img.data, &params, &mut || false).unwrap();
                let gs = groups(&img, &traced, false, Output::NewLayer);
                assert_eq!(locus_doc::reference::refused(&gs[0].shapes), 0);
                let cmd = shapes_command(c.document(), "Auto trace", &gs).unwrap();
                c.apply(&cmd)
                    .unwrap_or_else(|e| panic!("{name}, corners {corners}: {e}"));
                assert!(c.document().entities().len() > before, "{name} {corners}");
                c.undo();
                assert_eq!(c.document().entities().len(), before);
            }
        }
    }

    #[test]
    fn colours_make_one_new_layer_each() {
        let traced = Traced {
            groups: vec![
                locus_trace::Group {
                    colour: [200, 0, 0],
                    paths: vec![locus_trace::TracedPath {
                        segments: vec![Seg::Line(Vec2::ZERO, Vec2::new(1.0, 0.0))],
                        closed: false,
                    }],
                },
                locus_trace::Group {
                    colour: [0, 0, 200],
                    paths: vec![],
                },
            ],
            factor: 1,
            doubled: 0,
        };
        let img = RefImage {
            format: locus_doc::ImageFormat::Png,
            width_px: 4,
            height_px: 2,
            data: std::sync::Arc::from(Vec::new()),
            placement: locus_doc::ImagePlacement {
                origin: Vec2::ZERO,
                mm_per_px: 1.0,
                opacity: 1.0,
                rotation: 0.0,
                mm_per_px_y: None,
            },
            svg: None,
        };
        let gs = groups(&img, &traced, true, Output::NewLayer);
        assert_eq!(gs.len(), 2);
        assert!(
            matches!(&gs[0].target, ShapeTarget::NewLayer { name, .. } if name == "Trace #c80000")
        );
        assert_eq!(group_digits(1284), "1 284");
    }

    /// The window in an egui context of its own, driven by the keyboard and
    /// read as a screen reader reads it (#858).
    struct Window {
        app: AppState,
        ctx: egui::Context,
        /// Name, whether it has the keyboard, whether it is disabled.
        nodes: Vec<(String, bool, bool)>,
        /// The same nodes whole, for where they are.
        tree: Vec<egui::accesskit::Node>,
        time: f64,
        height: f32,
        /// The lowest edge of the Trace button.
        trace_bottom: f64,
    }

    impl Window {
        fn new(png: &[u8]) -> Self {
            let mut app = AppState::default();
            app.load(locus_doc::Document::new());
            let (cmd, _) =
                locus_import::reference_command_at(app.document(), "p.png", png, Vec2::ZERO)
                    .unwrap();
            app.apply(&cmd).unwrap();
            app.open_trace(None);
            app.tools.trace.settings.kind = Kind::Colours;
            app.tools.trace.settings.colours = 3;
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut w = Self {
                app,
                ctx,
                nodes: Vec::new(),
                tree: Vec::new(),
                time: 0.0,
                height: 700.0,
                trace_bottom: 0.0,
            };
            w.settle();
            w
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 0.02;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, self.height),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let app = &mut self.app;
            let out = self.ctx.run_ui(input, |ui| app.trace_dialog(ui.ctx()));
            let out = crate::testutil::Cleared::cleared(out);
            if let Some(u) = out.platform_output.accesskit_update {
                if let Some(b) = u
                    .nodes
                    .iter()
                    .find(|(_, n)| n.label() == Some("Trace"))
                    .and_then(|(_, n)| n.bounds())
                {
                    self.trace_bottom = b.y1;
                }
                self.tree = u.nodes.iter().map(|(_, n)| n.clone()).collect();
                self.nodes = u
                    .nodes
                    .iter()
                    .filter_map(|(id, n)| {
                        let name = n.label().or(n.value())?.to_owned();
                        Some((name, *id == u.focus, n.is_disabled()))
                    })
                    .collect();
            }
        }

        /// Frames until the trace under way is in.
        fn settle(&mut self) {
            for _ in 0..1000 {
                self.frame(Vec::new());
                self.frame(Vec::new());
                let t = &self.app.tools.trace;
                // Closed, or the job in.
                let done = matches!(t.job, Some(Job::Done(_) | Job::Failed(_))) || t.waiting();
                if done || t.source.is_none() {
                    self.frame(Vec::new());
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the trace never finished");
        }

        fn key(&mut self, key: egui::Key) {
            for pressed in [true, false] {
                self.frame(vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            self.settle();
        }

        /// Tab to the control named `name` and press Space on it.
        fn press(&mut self, name: &str) {
            for _ in 0..60 {
                if self.nodes.iter().any(|n| n.1 && n.0 == name) {
                    self.key(egui::Key::Space);
                    return;
                }
                self.key(egui::Key::Tab);
            }
            panic!("never reached {name}: {:?}", self.nodes);
        }

        fn ticks(&self) -> Vec<String> {
            self.nodes
                .iter()
                .filter(|n| n.0.contains(" #"))
                .map(|n| n.0.clone())
                .collect()
        }

        fn layers(&self) -> usize {
            self.app.tools.trace.done().unwrap().groups.len()
        }
    }

    impl Window {
        /// Where the node named `name` is.
        fn bounds(&self, name: &str) -> egui::accesskit::Rect {
            self.tree
                .iter()
                .find(|n| n.label().or(n.value()) == Some(name))
                .and_then(egui::accesskit::Node::bounds)
                .unwrap_or_else(|| panic!("no {name}: {:?}", self.nodes))
        }
    }

    /// #979: with room on the screen nothing scrolls away, few colours or
    /// many, and the scroll bar's gutter is beside the controls.
    #[test]
    fn the_window_grows_to_show_the_result_group() {
        for colours in [5, 16] {
            let mut w = Window::new(&blocks_png());
            w.height = 1100.0;
            w.app.tools.trace.settings.colours = colours;
            w.app.tools.trace.settings.choose = true;
            for _ in 0..4 {
                w.settle();
            }
            let trace = w.bounds("Trace");
            assert!(w.bounds("Preview").y1 < trace.y0, "{colours}");
            let settings = w.tree.iter().filter(|n| {
                matches!(
                    n.role(),
                    egui::accesskit::Role::CheckBox | egui::accesskit::Role::SpinButton
                )
            });
            for r in settings.filter_map(egui::accesskit::Node::bounds) {
                assert!(r.x1 <= trace.x1 + 1.0, "{colours}: {r:?} {trace:?}");
            }
        }
    }

    /// #979: the settings may be as tall as the screen leaves, not as the
    /// main window does.
    #[test]
    fn the_settings_scroll_only_when_the_screen_is_full() {
        assert_eq!(tallest(1440.0, 200.0), 1010.0);
        assert_eq!(tallest(1080.0, -900.0), 850.0);
        assert_eq!(tallest(1080.0, 2000.0), 580.0);
        assert_eq!(tallest(200.0, 0.0), 120.0);
    }

    /// #906: the settings are in four headed groups, in every mode; their
    /// number boxes are one column; and the count is on the buttons' row.
    #[test]
    fn the_settings_are_grouped_with_one_column_of_number_boxes() {
        let mut w = Window::new(&blocks_png());
        w.height = 900.0;
        for kind in [
            Kind::Threshold,
            Kind::Edges,
            Kind::Colours,
            Kind::Centreline,
        ] {
            w.app.tools.trace.settings.kind = kind;
            w.settle();
            w.settle();
            // The tree lists nodes in no order: top to bottom.
            let mut headings: Vec<_> = w
                .tree
                .iter()
                .filter(|n| n.role() == egui::accesskit::Role::Heading)
                .filter_map(|n| Some((n.bounds()?.y0, n.label()?)))
                .collect();
            headings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let headings: Vec<_> = headings.into_iter().map(|h| h.1).collect();
            assert_eq!(headings, ["Picture", "Clean up", "Shapes", "Result"]);
            let boxes: Vec<_> = w
                .tree
                .iter()
                .filter(|n| n.role() == egui::accesskit::Role::SpinButton)
                .filter_map(egui::accesskit::Node::bounds)
                .collect();
            assert!(boxes.len() >= 4, "{kind:?}: {boxes:?}");
            assert!(
                boxes
                    .iter()
                    .all(|b| (b.x1 - boxes[0].x1).abs() < 1.0 && (b.x0 - boxes[0].x0).abs() < 1.0),
                "{kind:?}: {boxes:?}"
            );
            let count = w
                .nodes
                .iter()
                .find(|n| n.0.contains("curve"))
                .unwrap()
                .0
                .clone();
            let (count, trace) = (w.bounds(&count), w.bounds("Trace"));
            assert!(
                count.y0 < trace.y1 && count.y1 > trace.y0 && count.x1 < trace.x0,
                "{kind:?}: {count:?} {trace:?}"
            );
        }
        assert!(
            w.tree.iter().any(|n| n
                .description()
                .is_some_and(|d| d.starts_with("Calibrated: "))),
            "the source says its calibration"
        );
    }

    /// #906: saying that nothing is ticked moves nothing below it.
    #[test]
    fn a_message_about_the_ticks_moves_no_button() {
        let mut w = Window::new(&blocks_png());
        w.height = 900.0;
        w.press("Find colours");
        let before = w.trace_bottom;
        for tick in w.ticks() {
            let off = w.app.tools.trace.palette.as_ref().is_some_and(|(_, p)| {
                p.found()
                    .iter()
                    .any(|f| f.background && tick.ends_with("#ffffff"))
            });
            if !off {
                w.press(&tick);
            }
        }
        assert!(w.nodes.iter().any(|n| n.0 == "Tick at least one colour"));
        assert!(
            (w.trace_bottom - before).abs() < 1.0,
            "{before} → {}",
            w.trace_bottom
        );
    }

    /// Red and blue blocks side by side on white.
    /// #906: no message widens the window or moves a button, in any mode.
    #[test]
    fn no_message_widens_the_window_or_moves_a_button() {
        use locus_trace::TraceError;
        let mut w = Window::new(&blocks_png());
        w.height = 900.0;
        let failed = [
            TraceError::BadImage.to_string(),
            TraceError::Budget.to_string(),
            TraceError::TooMany {
                count: 1_234_567,
                limit: 100_000,
            }
            .to_string(),
            "couldn't start the trace (operation would block)".to_owned(),
            "a very long reason that nobody has written yet ".repeat(8),
        ];
        for kind in [
            Kind::Threshold,
            Kind::Edges,
            Kind::Colours,
            Kind::Centreline,
        ] {
            w.app.tools.trace.settings.kind = kind;
            w.settle();
            if kind == Kind::Colours {
                w.press("Find colours");
            }
            w.settle();
            let places = |w: &Window| (w.bounds("Cancel"), w.bounds("Trace"), w.bounds("Picture"));
            let before = places(&w);
            let same = |w: &mut Window, said: &str| {
                w.frame(Vec::new());
                w.frame(Vec::new());
                assert_eq!(places(w), before, "{kind:?}: {said}");
            };
            let done = w.app.tools.trace.job.take().unwrap();
            same(&mut w, "Starting…");
            for said in &failed {
                w.app.tools.trace.job = Some(Job::Failed(said.clone()));
                same(&mut w, said);
                assert!(w.nodes.iter().any(|n| &n.0 == said), "{said} isn't shown");
            }
            w.app.tools.trace.job = Some(done);
            if let Some(Job::Done(tr)) = &mut w.app.tools.trace.job {
                tr.doubled = 1_234;
            }
            same(&mut w, "drawn twice");
            assert!(w.nodes.iter().any(|n| n.0.contains("draw a line twice")));
            if kind != Kind::Colours {
                continue;
            }
            for said in [
                "Ticks reset: the filters changed",
                "Ticks reset: new number of colours",
            ] {
                w.app.tools.trace.reset = Some(said);
                same(&mut w, said);
                assert!(
                    w.nodes.iter().any(|n| n.0.contains(said)),
                    "{said} isn't shown"
                );
            }
            w.app.tools.trace.settings.off = Some(u16::MAX);
            w.settle();
            same(&mut w, "Tick at least one colour");
            assert!(w.nodes.iter().any(|n| n.0 == "Tick at least one colour"));
            w.app.tools.trace.settings.off = None;
            w.app.tools.trace.settings.choose = false;
        }
    }

    /// #906: the word "Source" says the calibration too.
    #[test]
    fn pointing_at_the_word_source_says_the_calibration() {
        let mut w = Window::new(&blocks_png());
        w.height = 900.0;
        w.settle();
        // The tooltip is a label of its own.
        let said = |w: &Window| {
            w.tree.iter().any(|n| {
                n.role() == egui::accesskit::Role::Label
                    && n.value().is_some_and(|v| v.starts_with("Calibrated: "))
            })
        };
        assert!(!said(&w));
        let at = w.bounds("Source");
        let at = egui::pos2(
            ((at.x0 + at.x1) / 2.0) as f32,
            ((at.y0 + at.y1) / 2.0) as f32,
        );
        w.frame(vec![egui::Event::PointerMoved(at)]);
        for _ in 0..100 {
            w.frame(Vec::new());
        }
        assert!(said(&w), "{:?}", w.nodes);
    }

    fn blocks_png() -> Vec<u8> {
        let img = image::RgbaImage::from_fn(60, 60, |x, y| {
            let inside = (10..50).contains(&x) && (10..50).contains(&y);
            image::Rgba(match (inside, x < 30) {
                (true, true) => [220, 20, 20, 255],
                (true, false) => [20, 20, 220, 255],
                _ => [255, 255, 255, 255],
            })
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn colours_are_chosen_and_the_outer_edge_taken_from_the_keyboard() {
        let mut w = Window::new(&blocks_png());
        assert_eq!(w.layers(), 3, "as before, until the colours are found");
        assert!(w.ticks().is_empty());
        w.press("Find colours");
        let ticks = w.ticks();
        assert_eq!(ticks.len(), 3, "{ticks:?}");
        assert_eq!(w.layers(), 2, "the white page is left out");
        let searched = w.app.tools.trace.palette.clone().unwrap().1;
        let red = ticks
            .iter()
            .find(|n| n.ends_with("#dc1414"))
            .unwrap()
            .clone();
        let blue = ticks
            .iter()
            .find(|n| n.ends_with("#1414dc"))
            .unwrap()
            .clone();
        w.press(&red);
        assert_eq!(w.layers(), 1);
        w.press(&blue);
        assert_eq!(w.layers(), 0);
        assert!(w.nodes.iter().any(|n| n.0 == "Tick at least one colour"));
        assert!(w.nodes.iter().any(|n| n.0 == "Trace" && n.2), "disabled");
        assert!(
            Arc::ptr_eq(&searched, &w.app.tools.trace.palette.as_ref().unwrap().1),
            "ticking never searches again"
        );
        w.press(&red);
        w.press(&blue);
        // Starts on one edge round everything.
        w.press("Outer edge only");
        assert_eq!(w.layers(), 1);
        w.press("Each colour");
        assert_eq!(w.layers(), 2);
        w.press("Everything");
        assert_eq!(w.layers(), 1);
        // Another number of colours: the ticks go back, and it says so.
        w.press(&red);
        // The slider comes after the last mode; it has no name of its own.
        for _ in 0..60 {
            if w.nodes.iter().any(|n| n.1 && n.0 == "Centreline") {
                break;
            }
            w.key(egui::Key::Tab);
        }
        w.key(egui::Key::Tab);
        w.key(egui::Key::ArrowRight);
        assert_eq!(w.app.tools.trace.settings.colours, 4, "{:?}", w.nodes);
        assert_eq!(w.app.tools.trace.settings.off, None);
        assert!(w.nodes.iter().any(|n| n.0.contains("Ticks reset:")));
        w.press("Trace");
        let doc = w.app.document();
        let names: Vec<_> = doc
            .layer_order()
            .into_iter()
            .filter_map(|l| doc.layer(l).map(|l| l.name.clone()))
            .collect();
        assert!(names.iter().any(|n| n == "Trace"), "{names:?}");
        assert_eq!(w.app.undo_label(), Some("Auto trace"));
    }
    /// #858: the filters and the solid preview, from the keyboard.
    #[test]
    fn filters_and_the_solid_preview_work_from_the_keyboard() {
        let mut w = Window::new(&blocks_png());
        assert!(w.app.tools.trace.texture.is_none());
        w.press("Solid");
        let (texture, covers) = w.app.tools.trace.texture.clone().unwrap();
        assert_eq!(texture.resolution(), [480, 480]);
        assert_eq!(covers, Vec2::new(60.0, 60.0));
        w.press("Find colours");
        let red = w
            .ticks()
            .into_iter()
            .find(|n| n.ends_with("#dc1414"))
            .unwrap();
        w.press(&red);
        let searched = w.app.tools.trace.palette.clone().unwrap().1;
        w.press("Blur first");
        assert_eq!(w.app.tools.trace.settings.params().filters.low, Some(2));
        assert_eq!(w.app.tools.trace.settings.off, None);
        assert!(
            w.nodes
                .iter()
                .any(|n| n.0.contains("Ticks reset: the filters changed")),
            "{:?}",
            w.nodes
        );
        assert!(
            !Arc::ptr_eq(&searched, &w.app.tools.trace.palette.as_ref().unwrap().1),
            "a filter finds the colours again"
        );
        w.press("Even out light");
        assert_eq!(w.app.tools.trace.settings.params().filters.high, Some(20));
        w.press("Outline");
        assert!(w.app.tools.trace.texture.is_none());
    }

    #[test]
    fn a_long_list_of_colours_scrolls_and_trace_stays_in_view() {
        let png = {
            let img = image::RgbaImage::from_fn(160, 160, |x, y| {
                let i = (x / 40 + 4 * (y / 40)) as u8;
                image::Rgba([(i % 4) * 80, (i / 4) * 80, 40, 255])
            });
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let mut w = Window::new(&png);
        w.height = 420.0;
        w.app.tools.trace.settings.colours = 16;
        w.app.tools.trace.settings.choose = true;
        w.settle();
        w.settle();
        assert!(w.ticks().len() > 8, "{:?}", w.ticks());
        assert!(
            w.trace_bottom > 0.0 && w.trace_bottom <= 420.0,
            "Trace ends at {}",
            w.trace_bottom
        );
    }

    /// `count` flat squares, each a colour of its own.
    fn squares_png(count: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(40 * count, 40, |x, _| {
            let i = x / 40;
            image::Rgba([(i % 4 * 70) as u8, (i / 4 % 4 * 70) as u8, 30, 255])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// #920: the colours go across, then down, three to a row, with nothing
    /// overlapping or cut off, room left in each cell, and a steady height
    /// past four rows, in every theme.
    #[test]
    fn the_colours_are_a_grid_in_every_theme() {
        use egui::{Theme, ThemePreference};
        for (theme, high) in [
            (Theme::Light, false),
            (Theme::Dark, false),
            (Theme::Light, true),
            (Theme::Dark, true),
        ] {
            let mut grid_height = Vec::new();
            for count in [2_u32, 4, 8, 12, 16] {
                let mut w = Window::new(&squares_png(count));
                crate::fonts::install(&w.ctx);
                crate::theme::install(&w.ctx);
                w.ctx.set_theme(ThemePreference::from(theme));
                crate::theme::set_high_contrast(&w.ctx, high);
                w.height = 900.0;
                w.app.tools.trace.settings.colours = count as u8;
                w.app.tools.trace.settings.choose = true;
                w.settle();
                w.settle();
                let what = format!("{theme:?} high={high} {count}");
                // By number: the tree lists nodes in no order.
                let mut ticks = w.ticks();
                assert_eq!(ticks.len(), count as usize, "{what}");
                ticks.sort_by_key(|t| t.split(' ').next().unwrap().parse::<u32>().unwrap());
                let at: Vec<_> = ticks.iter().map(|t| w.bounds(t)).collect();
                for (i, b) in at.iter().enumerate() {
                    if i % 3 == 0 {
                        if i > 0 {
                            assert!(b.y0 >= at[i - 3].y1, "{what}: row below {i}");
                            assert!((b.x0 - at[0].x0).abs() < 1.0, "{what}: column {i}");
                        }
                    } else {
                        assert!((b.y0 - at[i - 1].y0).abs() < 1.0, "{what}: across {i}");
                        // The next swatch starts 18 before its tick box.
                        let room = b.x0 - at[i - 1].x1 - 24.0;
                        assert!(room >= 18.0, "{what}: {room} beside {i}");
                    }
                }
                let trace = w.bounds("Trace");
                assert!(at.iter().all(|b| b.x1 <= trace.x1 + 1.0), "{what}: cut off");
                grid_height.push(w.trace_bottom);
            }
            assert!(
                (grid_height[3] - grid_height[4]).abs() < 1.0,
                "{theme:?} {high}: past four rows the height holds: {grid_height:?}"
            );
        }
    }

    /// #920: Tab reaches every colour in reading order, and the grid scrolls
    /// to the one that has the keyboard.
    #[test]
    fn tab_goes_through_the_grid_in_order() {
        let mut w = Window::new(&squares_png(16));
        w.height = 900.0;
        w.app.tools.trace.settings.colours = 16;
        w.app.tools.trace.settings.choose = true;
        w.settle();
        w.settle();
        let mut seen = Vec::new();
        for _ in 0..80 {
            w.key(egui::Key::Tab);
            if let Some(n) = w.nodes.iter().find(|n| n.1 && n.0.contains(" #")) {
                let number: u32 = n.0.split(' ').next().unwrap().parse().unwrap();
                seen.push(number);
                if number == 16 {
                    break;
                }
            }
        }
        assert_eq!(seen, (1..=16).collect::<Vec<u32>>());
        let last = w
            .ticks()
            .into_iter()
            .find(|t| t.starts_with("16 "))
            .unwrap();
        assert!(w.bounds(&last).y1 < w.bounds("Trace").y0, "in view");
    }

    const RED: [u8; 3] = [210, 30, 30];
    const GREEN: [u8; 3] = [30, 150, 60];
    const BLUE: [u8; 3] = [30, 60, 200];

    /// Red top left, green top right, blue bottom left and a see-through
    /// bottom right, each 20 × 20.
    fn quarters_png() -> Vec<u8> {
        let mut img = image::RgbaImage::new(40, 40);
        for (x, y, p) in img.enumerate_pixels_mut() {
            let ([r, g, b], a) = match (x < 20, y < 20) {
                (true, true) => (RED, 255),
                (false, true) => (GREEN, 255),
                (true, false) => (BLUE, 255),
                (false, false) => ([0; 3], 0),
            };
            *p = image::Rgba([r, g, b, a]);
        }
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// The canvas, with the eyedropper on.
    struct Canvas {
        app: AppState,
        ctx: egui::Context,
        /// What the last frame drew.
        shapes: Vec<egui::epaint::ClippedShape>,
    }

    impl Canvas {
        fn new() -> Self {
            let mut app = AppState::default();
            app.load(locus_doc::Document::new());
            let (cmd, _) = locus_import::reference_command_at(
                app.document(),
                "p.png",
                &quarters_png(),
                Vec2::ZERO,
            )
            .unwrap();
            app.apply(&cmd).unwrap();
            app.open_trace(None);
            app.tools.trace.settings.kind = Kind::Colours;
            app.tools.trace.dropper = true;
            let mut c = Self {
                app,
                ctx: egui::Context::default(),
                shapes: Vec::new(),
            };
            c.frame(Vec::new());
            c.app.view.auto_fit = false;
            c.app.view.camera.center = Vec2::ZERO;
            c.app.view.camera.pt_per_mm = 20.0;
            c.frame(Vec::new());
            c
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 900.0),
                )),
                events,
                ..Default::default()
            };
            let settings = crate::settings::Settings::default();
            let mut status = crate::app::Status::default();
            let app = &mut self.app;
            let out = self
                .ctx
                .run_ui(input, |ui| app.canvas_ui(ui, &settings, &mut status));
            self.shapes = crate::testutil::Cleared::cleared(out).shapes;
        }

        fn layer(&self) -> LayerId {
            *self.app.document().images().keys().next().unwrap()
        }

        /// Where the picture's pixel `p` is on screen.
        fn screen(&self, p: Vec2) -> egui::Pos2 {
            let img = self.app.document().image(self.layer()).unwrap();
            let w = img.pixel_to_world(p);
            self.app.view.camera.to_screen(w, self.app.view.rect)
        }

        fn point_at(&mut self, at: egui::Pos2) {
            self.frame(vec![egui::Event::PointerMoved(at)]);
            for _ in 0..1000 {
                self.frame(Vec::new());
                let building = !matches!(
                    self.app.tools.trace.sampling,
                    Some((_, Sampling::Ready(_) | Sampling::Failed))
                );
                if !building {
                    self.frame(Vec::new());
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the picture was never read");
        }

        fn click(&mut self, pixel: Vec2) {
            let at = self.screen(pixel);
            self.point_at(at);
            for pressed in [true, false] {
                self.frame(vec![egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
        }

        fn picked(&self) -> &[[u8; 3]] {
            self.app.tools.trace.settings.picked.as_slice()
        }
    }

    #[test]
    fn a_click_takes_the_colour_under_the_pointer_however_the_picture_lies() {
        use locus_doc::transform::Transform;
        let turn = |angle| Transform::Rotate {
            center: Vec2::ZERO,
            angle,
        };
        let steps = [
            Transform::Move(Vec2::new(7.0, -4.0)),
            turn(2.0),
            Transform::Scale {
                center: Vec2::ZERO,
                factor: 1.5,
            },
            Transform::Stretch {
                center: Vec2::ZERO,
                sx: 0.5,
                sy: 1.25,
                angle: 2.0,
            },
        ];
        let mut c = Canvas::new();
        for (step, transform) in steps.into_iter().enumerate() {
            let layer = c.layer();
            c.app
                .apply(&locus_doc::Command::TransformReference { layer, transform })
                .unwrap();
            c.app.tools.trace.settings.picked = Picked::default();
            let held = c.app.document().entities().len();
            for p in [(10.0, 10.0), (30.0, 10.0), (10.0, 30.0)] {
                c.click(Vec2::new(p.0, p.1));
            }
            assert_eq!(c.picked(), [RED, GREEN, BLUE], "step {step}");
            assert!(c.app.tools.trace.dropper, "it stays on for the next");
            assert!(c.app.selection.items.is_empty());
            assert_eq!(c.app.document().entities().len(), held);
        }
    }

    #[test]
    fn a_repeat_or_a_see_through_spot_adds_nothing_and_says_so() {
        let mut c = Canvas::new();
        c.click(Vec2::new(10.0, 10.0));
        c.click(Vec2::new(12.0, 8.0));
        assert_eq!(c.picked(), [RED]);
        assert_eq!(
            c.app.doc.notice.as_deref(),
            Some("That colour is already picked")
        );
        c.click(Vec2::new(30.0, 30.0));
        assert_eq!(c.picked(), [RED]);
        assert!(c.app.doc.notice.as_deref().unwrap().contains("see-through"));
    }

    #[test]
    fn esc_on_the_canvas_only_puts_the_eyedropper_away() {
        let mut c = Canvas::new();
        c.click(Vec2::new(10.0, 10.0));
        let settings = c.app.tools.trace.settings;
        for pressed in [true, false] {
            c.frame(vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert!(!c.app.tools.trace.dropper);
        assert!(c.app.tools.trace.source.is_some());
        assert_eq!(c.app.tools.trace.settings, settings);
    }

    #[test]
    fn esc_in_the_window_puts_the_eyedropper_away_before_it_closes_anything() {
        let mut w = Window::new(&quarters_png());
        w.press("Pick colour");
        assert!(w.app.tools.trace.dropper);
        // Off any button, where Esc would cancel the window.
        w.ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
        w.key(egui::Key::Escape);
        assert!(!w.app.tools.trace.dropper);
        assert!(w.app.tools.trace.source.is_some());
    }

    /// The colours listed, by number; not their remove buttons.
    fn grid(w: &Window) -> Vec<String> {
        let mut names = w.ticks();
        names.retain(|n| !n.starts_with("Remove"));
        names.sort();
        names
    }

    #[test]
    fn picked_colours_are_listed_first_kept_and_removed() {
        let mut w = Window::new(&quarters_png());
        let typed = [1, 2, 3];
        w.press("Find colours");
        assert_eq!(w.app.tools.trace.pick(typed, None), None);
        w.settle();
        assert_eq!(grid(&w)[0], "1 #010203");
        assert_eq!(grid(&w).len(), 4, "{:?}", grid(&w));
        // The filters leave them.
        w.app.tools.trace.settings.low = true;
        w.settle();
        assert_eq!(w.app.tools.trace.settings.picked.as_slice(), [typed]);
        assert_eq!(grid(&w)[0], "1 #010203");
        // Each pick that isn't listed adds one, and the found ones stay.
        for c in [RED, GREEN] {
            w.app.tools.trace.pick(c, None);
        }
        w.settle();
        assert_eq!(w.app.tools.trace.settings.counts(), 3..=16);
        assert_eq!(grid(&w).len(), 4, "{:?}", grid(&w));
        assert_eq!(w.app.tools.trace.settings.colours, 4);
        w.press("Remove #010203");
        assert_eq!(w.app.tools.trace.settings.picked.as_slice(), [RED, GREEN]);
        assert_eq!(w.app.tools.trace.settings.colours, 3);
        assert_eq!(grid(&w).len(), 3, "the number goes back down");
    }

    fn disabled(w: &Window, name: &str) -> bool {
        w.nodes.iter().any(|n| n.0 == name && n.2)
    }

    /// #1034: picks alone are traced alone; Find adds the picture's
    /// colours to them; Clear goes back to how the window opens.
    #[test]
    fn picking_is_by_hand_and_finding_adds_the_pictures_colours() {
        let mut w = Window::new(&quarters_png());
        assert!(w.ticks().is_empty());
        assert!(disabled(&w, "Clear") && !disabled(&w, "Find colours"));
        w.app.tools.trace.pick(RED, None);
        w.settle();
        assert_eq!(grid(&w), ["1 #d21e1e"]);
        assert!(disabled(&w, "Number of colours"));
        assert!(!disabled(&w, "Clear") && !disabled(&w, "Find colours"));
        assert_eq!(w.app.tools.trace.settings.colours, 3, "kept for Find");
        assert_eq!(w.layers(), 1);
        w.app.tools.trace.pick(GREEN, None);
        w.settle();
        assert_eq!(grid(&w).len(), 2);
        assert_eq!(w.layers(), 2);
        w.app.tools.trace.settings.unpick(1);
        w.settle();
        w.press("Find colours");
        assert_eq!(grid(&w).len(), 3, "{:?}", grid(&w));
        assert!(disabled(&w, "Find colours"));
        assert!(!disabled(&w, "Number of colours"));
        w.press("Clear");
        let s = w.app.tools.trace.settings;
        assert!(w.ticks().is_empty() && !s.listed());
        assert_eq!((s.colours, s.off), (Settings::default().colours, None));
        assert!(disabled(&w, "Clear"));
    }

    /// #1034: the last pick removed from picks alone leaves nothing; from
    /// found and picked it leaves the found ones.
    #[test]
    fn removing_the_last_pick_goes_back_to_where_it_was() {
        let mut w = Window::new(&quarters_png());
        w.app.tools.trace.pick([1, 2, 3], None);
        w.settle();
        w.press("Remove #010203");
        assert!(w.ticks().is_empty() && !w.app.tools.trace.settings.listed());
        w.press("Find colours");
        let found = grid(&w);
        w.app.tools.trace.pick([1, 2, 3], None);
        w.settle();
        w.press("Remove #010203");
        assert_eq!(grid(&w), found);
    }

    /// #1034: Pick colour with nothing listed finds nothing by itself.
    #[test]
    fn pick_colour_with_nothing_listed_traces_nothing() {
        let mut w = Window::new(&quarters_png());
        w.press("Pick colour");
        w.frame(Vec::new());
        assert!(w.app.tools.trace.job.is_none() && w.ticks().is_empty());
        assert!(
            w.nodes
                .iter()
                .any(|n| n.0.starts_with("Click the picture to pick a colour"))
        );
        assert!(disabled(&w, "Trace"));
        w.press("Pick colour");
        assert_eq!(w.layers(), 3, "as when the window opened");
    }

    /// #1034: Outer edge only finds for its own use and lists nothing; with
    /// picks alone its edge goes round those alone.
    #[test]
    fn outer_edge_only_lists_nothing_and_goes_round_the_picks_alone() {
        let mut w = Window::new(&quarters_png());
        w.press("Outer edge only");
        assert!(w.ticks().is_empty() && !disabled(&w, "Find colours"));
        w.press("Outer edge only");
        w.app.tools.trace.pick(RED, None);
        w.settle();
        let paths = w.app.tools.trace.done().unwrap().groups[0].paths.clone();
        w.press("Outer edge only");
        assert_eq!(grid(&w), ["1 #d21e1e"]);
        assert_eq!(w.layers(), 1);
        assert_eq!(w.app.tools.trace.done().unwrap().groups[0].paths, paths);
    }

    /// #1034: the list keeps two rows from empty, so nothing below it moves.
    #[test]
    fn the_window_keeps_its_size_as_colours_come_and_go() {
        let mut w = Window::new(&quarters_png());
        let at = |w: &Window| (w.bounds("Clear"), w.trace_bottom);
        let empty = at(&w);
        w.app.tools.trace.pick(RED, None);
        w.settle();
        assert_eq!(at(&w), empty, "picked");
        w.press("Find colours");
        assert_eq!(at(&w), empty, "found and picked");
        w.press("Clear");
        assert_eq!(at(&w), empty, "cleared");
    }

    #[test]
    fn a_hex_code_typed_from_the_keyboard_is_added() {
        let mut w = Window::new(&quarters_png());
        for _ in 0..60 {
            if w.nodes.iter().any(|n| n.1 && n.0 == "Add colour, hex code") {
                break;
            }
            w.key(egui::Key::Tab);
        }
        w.frame(vec![egui::Event::Text("#1A2b3C".to_owned())]);
        w.key(egui::Key::Enter);
        assert_eq!(
            w.app.tools.trace.settings.picked.as_slice(),
            [[0x1a, 0x2b, 0x3c]]
        );
        assert!(w.app.tools.trace.hex.is_empty());
        assert!(w.app.tools.trace.source.is_some(), "Enter traced nothing");
    }

    #[test]
    fn hex_codes_are_read_with_or_without_the_hash() {
        assert_eq!(parse_hex(" #ff8000 "), Some([255, 128, 0]));
        assert_eq!(parse_hex("ABC"), Some([170, 187, 204]));
        for bad in ["", "#12345", "#gggggg", "+12345", "ff80001", "é1234"] {
            assert_eq!(parse_hex(bad), None, "{bad}");
        }
    }

    /// #921: removing a pick lowers the number only if picking it raised
    /// it and the number wasn't changed since.
    #[test]
    fn removing_a_pick_lowers_the_number_only_if_it_raised_it() {
        let held = |n: u8| Picked::from_slice(&(0..n).map(|i| [i * 40, 0, 0]).collect::<Vec<_>>());
        let mut s = Settings {
            picked: Picked::from_slice(&[[0, 255, 0], [0, 0, 255]]),
            held: Some(held(3)),
            // The second was listed already.
            merged: 0b10,
            ..Settings::default()
        };
        s.total();
        assert_eq!(s.colours, 5);
        s.unpick(1);
        assert_eq!(s.colours, 5, "it goes back to being a found colour");
        assert_eq!(s.held.map(|h| h.as_slice().len()), Some(4));
        s.unpick(0);
        assert_eq!(s.colours, 4);

        s.picked = Picked::from_slice(&[[0, 255, 0]]);
        s.set_colours(7);
        assert_eq!((s.held, s.fill), (None, true));
        s.held = Some(held(6));
        s.fill = false;
        s.unpick(0);
        assert_eq!(s.colours, 7, "changed since");
        assert_eq!((s.held, s.fill), (None, false));
    }

    /// Trace and draw until the preview is ready.
    fn traced(c: &mut Canvas) {
        for _ in 0..1000 {
            c.app.trace_tick(&c.ctx);
            if c.app.tools.trace.done().is_some() {
                c.frame(Vec::new());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("no trace");
    }

    /// How many outline edges the last frame drew.
    fn edges(c: &Canvas) -> usize {
        c.shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Path(p) if p.stroke.width == CASED))
            .count()
    }

    #[test]
    fn the_preview_hides_only_while_the_pointer_is_on_the_picture_picking() {
        let mut c = Canvas::new();
        // Nothing is traced while picking with nothing listed (#1034).
        c.app.tools.trace.pick(RED, None);
        traced(&mut c);
        assert!(edges(&c) > 0, "nothing pointed at");
        c.point_at(c.screen(Vec2::new(10.0, 10.0)));
        assert_eq!(edges(&c), 0, "on the picture");
        c.point_at(c.screen(Vec2::new(-20.0, 10.0)));
        assert!(edges(&c) > 0, "beside the picture");
        c.point_at(c.screen(Vec2::new(10.0, 10.0)));
        c.frame(vec![egui::Event::PointerGone]);
        assert!(edges(&c) > 0, "off the canvas");
        c.app.tools.trace.stop_dropping();
        c.point_at(c.screen(Vec2::new(10.0, 10.0)));
        assert!(edges(&c) > 0, "not picking");
    }

    #[test]
    fn the_picture_fades_behind_outlines_and_is_covered_behind_solids() {
        let mut c = Canvas::new();
        c.app.tools.trace.dropper = false;
        let alpha = |c: &Canvas| {
            c.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Path(p) if p.closed && p.points.len() == 4 => Some(p.fill.a()),
                _ => None,
            })
        };
        let opacity = |c: &Canvas| c.app.document().image(c.layer()).unwrap().placement.opacity;
        let was = opacity(&c);
        traced(&mut c);
        assert!(
            alpha(&c).is_some_and(|a| a > 0 && a < 255),
            "{:?}",
            alpha(&c)
        );
        c.app.tools.trace.settings.solid = true;
        c.app.tools.trace.cancel();
        traced(&mut c);
        c.frame(Vec::new());
        assert_eq!(alpha(&c), Some(255));
        assert_eq!(opacity(&c), was);
        c.app.tools.trace.source = None;
        c.frame(Vec::new());
        assert_eq!((alpha(&c), edges(&c)), (None, 0), "closed");
    }

    /// #990: the preview fades and the picture comes back, without another
    /// trace and without touching the picture's own opacity.
    #[test]
    fn the_preview_opacity_fades_the_trace_and_lifts_the_veil() {
        for solid in [false, true] {
            let mut c = Canvas::new();
            c.app.tools.trace.dropper = false;
            c.app.tools.trace.settings.solid = solid;
            traced(&mut c);
            c.frame(Vec::new());
            // The veil, the strongest preview line and the solid picture.
            let drawn = |c: &Canvas| {
                let (mut veil, mut line, mut tint) = (0, 0, 0);
                for s in &c.shapes {
                    match &s.shape {
                        egui::Shape::Path(p) if p.closed && p.points.len() == 4 => {
                            veil = p.fill.a();
                        }
                        egui::Shape::Path(p)
                            if p.stroke.width == CASED || p.stroke.width == 1.0 =>
                        {
                            if let egui::epaint::ColorMode::Solid(ink) = p.stroke.color {
                                line = line.max(ink.a());
                            }
                        }
                        egui::Shape::Mesh(m) if m.texture_id != egui::TextureId::default() => {
                            tint = m.vertices.first().map_or(0, |v| v.color.a());
                        }
                        _ => {}
                    }
                }
                (veil, line, tint)
            };
            let full = drawn(&c);
            let opacity = c.app.document().image(c.layer()).unwrap().placement.opacity;
            c.app.tools.trace.opacity = Some(100);
            c.frame(Vec::new());
            assert_eq!(drawn(&c), full, "100 % is as before");
            let started = c.app.tools.trace.started;
            c.app.tools.trace.opacity = Some(40);
            c.app.trace_tick(&c.ctx);
            c.frame(Vec::new());
            let part = drawn(&c);
            assert!(part.0 < full.0 && part.1 < full.1, "{full:?} {part:?}");
            assert!(!solid || part.2 < full.2, "{full:?} {part:?}");
            c.app.tools.trace.opacity = Some(0);
            c.frame(Vec::new());
            let least = drawn(&c);
            assert_eq!(least.0, 0, "the picture at its own strength");
            assert!(least.1 > 0 && (!solid || least.2 > 0), "{least:?}");
            assert_eq!(c.app.tools.trace.started, started, "no new trace");
            assert_eq!(
                c.app.document().image(c.layer()).unwrap().placement.opacity,
                opacity
            );
        }
    }

    #[test]
    fn choosing_outline_or_solid_puts_the_eyedropper_away() {
        let mut w = Window::new(&quarters_png());
        for (choice, solid) in [("Solid", true), ("Solid", true), ("Outline", false)] {
            w.app.tools.trace.dropper = true;
            w.settle();
            w.press(choice);
            assert!(!w.app.tools.trace.dropper, "{choice}");
            assert_eq!(w.app.tools.trace.settings.solid, solid);
        }
    }

    /// White with a small black square at (20, 20).
    fn dot_png() -> Vec<u8> {
        let img = image::RgbaImage::from_fn(60, 60, |x, y| {
            let dot = (20..25).contains(&x) && (20..25).contains(&y);
            let v = if dot { 0 } else { 255 };
            image::Rgba([v, v, v, 255])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn picks_from_the_picture_are_read_again_when_a_filter_changes() {
        let mut w = Window::new(&dot_png());
        let wait = |w: &mut Window| {
            for _ in 0..1000 {
                w.settle();
                if !w.app.tools.trace.settings.stale_picks() && w.app.tools.trace.done().is_some() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("never re-read");
        };
        w.app.tools.trace.settings.kind = Kind::Colours;
        let white = [255; 3];
        let (black, typed) = ([0; 3], [200, 30, 30]);
        w.app.tools.trace.pick(white, Some([5, 5]));
        w.app.tools.trace.pick(black, Some([22, 22]));
        w.app.tools.trace.pick(typed, None);
        wait(&mut w);
        w.app.tools.trace.settings.low = true;
        w.app.tools.trace.settings.low_radius = MAX_RADIUS;
        wait(&mut w);
        let picked = w.app.tools.trace.settings.picked;
        let picked = picked.as_slice();
        assert_eq!(picked.len(), 3, "both stay, alike or not");
        assert!(picked[1][0] > 150, "the dot blurred away: {picked:?}");
        assert!(picked[0][0] >= 250 && picked[2] == typed, "{picked:?}");
        // Two that come out the same still trace, and both stay.
        w.app.tools.trace.settings.picked_at[1] = Some([40, 40]);
        w.app.tools.trace.settings.low_radius = 1;
        wait(&mut w);
        let picked = w.app.tools.trace.settings.picked;
        assert_eq!(picked.as_slice(), [white, white, typed]);
        w.app.tools.trace.settings.picked_at[1] = Some([22, 22]);
        w.app.tools.trace.settings.low = false;
        wait(&mut w);
        let picked = w.app.tools.trace.settings.picked;
        assert_eq!(picked.as_slice(), [white, black, typed]);
        // Removing a pick takes its place with it.
        w.app.tools.trace.settings.unpick(0);
        let at = w.app.tools.trace.settings.picked_at;
        assert_eq!(at[..3], [Some([22, 22]), None, None]);
    }

    #[test]
    fn a_click_remembers_where_it_picked() {
        let mut c = Canvas::new();
        c.click(Vec2::new(10.5, 10.5));
        assert_eq!(c.app.tools.trace.settings.picked_at[0], Some([10, 10]));
    }
}
