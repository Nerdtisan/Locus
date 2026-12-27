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
    Budget, CurveParams, Filters, Limits, MAX_RADIUS, Mode, Outer, Palette, Params, Picture, Seg,
    TraceError, Traced,
};
use std::sync::Arc;

/// The window's settings are this wide (#906): 440 points with the margins.
const WIDTH: f32 = 392.0;
/// The margin inside the dialog's own, which makes 24.
const MARGIN: i8 = 16;
/// The colour grid (#920): three across fits the hex codes; four rows show.
const GRID_COLUMNS: usize = 3;
const GRID_ROWS: usize = 4;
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
    /// Find colours was pressed: list them, to tick and untick (#858).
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
    /// Are the colours found first and chosen from? Outer edge finds them
    /// too: with the page traced as a colour, its edge would be the
    /// picture's frame.
    fn chooses(&self) -> bool {
        self.kind == Kind::Colours && (self.choose || self.outer)
    }

    /// One new layer for each colour, not one layer for the lot.
    pub(crate) fn layer_per_colour(&self) -> bool {
        self.kind == Kind::Colours && !(self.outer && self.outer_kind == Outer::Around)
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
                    count: self.colours.clamp(2, locus_trace::MAX_COLOURS as u8),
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
/// many were asked for and the filters run first.
type Searched = (LayerId, usize, u8, Filters);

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

    /// The colours found for what the dialog now asks.
    fn found(&self) -> Option<&Palette> {
        let (key, palette) = self.palette.as_ref()?;
        (self.settings.chooses() && Some(*key) == self.searching).then(|| &**palette)
    }

    /// Are there colours to tick, and none ticked?
    fn none_ticked(&self) -> bool {
        self.found().is_some_and(|p| {
            let off = self.settings.off.unwrap_or_else(|| p.background());
            !p.found().is_empty() && p.found().iter().all(|f| off & (1 << f.number) != 0)
        })
    }

    fn take(&mut self, (result, palette, picture): Ran) {
        self.picture = picture;
        self.texture = None;
        if let (Some(palette), Some(key)) = (palette, self.searching) {
            self.palette = Some((key, palette));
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
        run_chosen(&img.data, params, cached, cancel)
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
                self.tools.trace.palette = None;
                self.tools.trace.reset = None;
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
            let key = (
                source,
                img.data.as_ptr() as usize,
                settings.colours,
                settings.filters(),
            );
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
        let t = &mut self.tools.trace;
        let mut open = true;
        let mut answer = None;
        crate::dialog::Dialog::new("Auto trace")
            .front(std::mem::take(&mut t.front))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_size([440.0, 560.0])
            .show(ctx, |ui| {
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
                                picture_group(ui, t, &images, pixel);
                                clean_up_group(ui, &mut t.settings);
                                shapes_group(ui, &mut t.settings);
                                result_group(ui, t, &drawing);
                                // Other filters find other colours.
                                if t.settings.filters() != filtered
                                    && t.settings.off.take().is_some()
                                {
                                    t.reset = Some("Ticks reset: the filters changed");
                                }
                            });
                        });
                    let mut status = match &t.job {
                        _ if t.none_ticked() => "Tick at least one colour".to_owned(),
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

    /// The finished trace drawn over its reference (the dialog's preview).
    pub(crate) fn draw_trace_preview(&self, frame: &Frame<'_>) {
        let t = &self.tools.trace;
        let (Some(source), Some(traced)) = (t.source, t.done()) else {
            return;
        };
        let Some(img) = self.doc.sketcher.document().image(source) else {
            return;
        };
        let s = |p: Vec2| frame.view.to_screen(img.pixel_to_world(p), frame.rect);
        if let Some((texture, covers)) = &t.texture {
            let centreline = t.settings.kind == Kind::Centreline;
            // The other pictures are white or already in their colours.
            let tint = if centreline || t.settings.layer_per_colour() {
                Color32::WHITE
            } else {
                frame.pal.selected
            };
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
            // Centreline makes lines, not areas: they go on top.
            if !centreline {
                return;
            }
        }
        for g in &traced.groups {
            let c = if t.settings.layer_per_colour() {
                Color32::from_rgb(g.colour[0], g.colour[1], g.colour[2])
            } else {
                frame.pal.selected
            };
            let stroke = Stroke::new(1.2, c);
            for seg in g.paths.iter().flat_map(|p| &p.segments) {
                let pts: Vec<egui::Pos2> = match *seg {
                    Seg::Line(a, b) => vec![s(a), s(b)],
                    Seg::Cubic(..) => (0..=12).map(|k| s(seg.at(f64::from(k) / 12.0))).collect(),
                };
                frame.painter.add(egui::Shape::line(pts, stroke));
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
        if let Some(solid) =
            crate::theme::segmented(ui, t.settings.solid, &[(false, "Outline"), (true, "Solid")])
        {
            t.settings.solid = solid;
        }
    });
}

/// The number of colours, and once found, the colours to tick (#858).
fn colour_rows(ui: &mut Ui, t: &mut TraceUi) {
    let s = &mut t.settings;
    let before = s.colours;
    let hover = if s.layer_per_colour() {
        "Each colour goes on its own new layer"
    } else {
        "How many colours to tell apart"
    };
    let range = 2..=locus_trace::MAX_COLOURS as u8;
    let mut value = s.colours;
    ui.horizontal(|ui| {
        let left = Layout::left_to_right(Align::Center);
        label_cell(ui, "Colours");
        let wide = WIDTH - LABEL - NUMBER - 2.0 * ui.spacing().item_spacing.x;
        cell(ui, wide, left, |ui| {
            slider(ui, &mut value, range.clone(), "Number of colours").on_hover_text(hover);
        });
        cell(ui, NUMBER, Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().interact_size.x = NUMBER;
            let r = ui.add(egui::DragValue::new(&mut value).range(range.clone()));
            named(r, "Number of colours").on_hover_text(hover);
        });
    });
    s.colours = value;
    if s.colours != before && s.off.take().is_some() {
        t.reset = Some("Ticks reset: new number of colours");
    }
    if !s.chooses() {
        row(ui, "", |ui| {
            if ui
                .button("Find colours")
                .on_hover_text("List the picture's colours, to leave some out")
                .clicked()
            {
                s.choose = true;
            }
        });
        return;
    }
    let Some(palette) = t
        .palette
        .as_ref()
        .filter(|(key, _)| {
            Some(*key) == t.searching
                && key.2 == t.settings.colours
                && key.3 == t.settings.filters()
        })
        .map(|(_, p)| p.clone())
    else {
        row(ui, "", weak("Finding colours…"));
        return;
    };
    colour_grid(ui, t, &palette);
}

/// The colours to tick, across and then down (#920). Past [`GRID_ROWS`] rows
/// the grid scrolls inside itself. Each cell leaves room at its right for a
/// remove button (#921).
fn colour_grid(ui: &mut Ui, t: &mut TraceUi, palette: &locus_trace::Palette) {
    let mut off = t.settings.off.unwrap_or_else(|| palette.background());
    let cells: Vec<_> = palette.found().iter().enumerate().collect();
    let height = ui.spacing().interact_size.y;
    let gap = 4.0;
    let rows = cells.len().div_ceil(GRID_COLUMNS).min(GRID_ROWS);
    let tall = rows as f32 * height + rows.saturating_sub(1) as f32 * gap;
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
            .auto_shrink([false, true])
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
                                    let bit = 1 << f.number;
                                    let mut on = off & bit == 0;
                                    let name = format!("{} #{r:02x}{g:02x}{b:02x}", i + 1);
                                    if crate::theme::checkbox(ui, &mut on, name).changed() {
                                        off ^= bit;
                                        t.settings.off = Some(off);
                                        // The list stays if Outer edge only,
                                        // which showed it, goes.
                                        t.settings.choose = true;
                                        t.reset = None;
                                    }
                                });
                            }
                        });
                    }
                });
            });
    });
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
                let done = matches!(t.job, Some(Job::Done(_) | Job::Failed(_)));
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
}
