// SPDX-License-Identifier: AGPL-3.0-or-later
//! View state (design §7.3): zoom and pan, auto-fit, the canvas rectangle,
//! preview toggles and their caches, label rectangles from the last frame,
//! and touch input. Never part of the document.

use crate::view::View;
use crate::views::canvas::MachinePath;
use egui::Pos2;
use locus_doc::{ConstraintId, RecipeId};

pub struct ViewState {
    /// Copies of unsaved work that could be offered (#946), kept by the file
    /// side for the command search.
    pub(crate) unsaved_work: usize,
    /// The pane Ctrl+F6 moved to: it takes the keyboard focus when drawn (#642).
    pub(crate) focus_pane: Option<crate::layout::Tab>,
    /// The points Ctrl+] / Ctrl+[ walk through, from the object they started
    /// on (#642).
    pub(crate) point_walk: Vec<locus_doc::EntityId>,
    /// The drawing area's widget, so Ctrl+F6 can tell it has the focus, and
    /// the canvas pane's turn takes the focus onto it: its keys (arrows,
    /// nudge, zoom, #642) only reach a focused canvas.
    pub(crate) canvas_id: Option<egui::Id>,
    /// The last pass in which Delete belonged to the Objects list: it had
    /// the focus, or one of its rows was the last thing clicked (#842).
    pub(crate) list_delete: Option<u64>,
    /// The pass in which the Browser last held the keyboard. Nothing there
    /// takes letters, so they go on to the drawing's shortcuts (#854).
    pub(crate) browser_focus: Option<u64>,
    /// The canvas's spoken summary of the drawing, with the scene stamp and
    /// units it was made for (#642 stage 5): rebuilt only when they change.
    pub(crate) summary: (u64, Option<crate::settings::Units>, String),
    pub(crate) focus_canvas: bool,
    /// "Go to Objects list" was asked for (#842): the Browser opens the
    /// section and the list takes the focus when drawn.
    pub(crate) go_to_objects: bool,
    /// A brush dropped on a path this frame (#613): the canvas selected the
    /// path, and the Brushes pane draws it as if the brush were clicked.
    pub(crate) dropped_brush: Option<crate::views::brushes::Pick>,
    /// A brush dragged out of the Brushes pane's own window (#613), taken by
    /// the canvas each frame.
    pub(crate) far_brush: Option<crate::views::brushes::FarBrush>,
    /// World ↔ screen transform.
    pub(crate) camera: View,
    /// Fit the view to the content at the next frame, and again when the
    /// canvas resizes while nothing has been done yet (the web canvas is not
    /// at its final size on the first frame; #914).
    pub(crate) auto_fit: bool,
    /// The pending auto-fit centres the origin (#366): at start and on
    /// File ▸ New. Fit (F6) and opening a file fit the content instead.
    pub(crate) fit_origin: bool,
    pub(crate) fit_size: egui::Vec2,
    /// A button or key has been pressed since the app opened (#914).
    pub(crate) used: bool,
    /// A box the next frame brings into view if it isn't all on show (#838).
    pub(crate) reveal: Option<locus_geom::Aabb>,
    /// The arc or circle last pointed at while a tool takes points (#1023):
    /// an arc's centre stays awake until another, or the tool ends.
    pub(crate) woken_arc: Option<locus_doc::EntityId>,
    /// Items drawn last frame (status bar).
    pub(crate) drawn: usize,
    /// Pick radius in points for this frame: coarse only for finger input.
    pub(crate) tol_pt: f64,
    /// Close a chain on its first point within this many screen points,
    /// when the user turned that on (Preferences ▸ Drawing, #662).
    pub(crate) close_pt: Option<f64>,
    /// The canvas rectangle and whether the pointer was over it, last frame.
    pub(crate) rect: egui::Rect,
    pub(crate) pointer_over: bool,
    /// Whether Esc reaches the drawing this frame (#854).
    pub(crate) esc_here: bool,
    /// **Leave out covered lines** (#877): unticked at start, not saved.
    pub(crate) leave_out_covered: bool,
    /// Machine preview on, and its polylines (#176).
    pub(crate) machine_on: bool,
    /// The preview waits for the Export window's next result (#877).
    pub(crate) machine_stale: bool,
    /// The app prepares the preview on the export worker (#932). Off for a
    /// bare [`crate::state::AppState`], which then prepares it at once.
    pub(crate) preview_on_worker: bool,
    /// The preview has been out of date long enough to say so.
    pub(crate) machine_updating: bool,
    /// The preview says so, on the canvas, in the pane and to a screen
    /// reader: not under a held button while nothing is running.
    pub(crate) machine_says: bool,
    pub(crate) machine: std::sync::Arc<Vec<MachinePath>>,
    /// Why the preview looks as it does, shown in its legend (#423).
    pub(crate) machine_notes: Vec<String>,
    /// Lines with a covered part in the drawing the preview shows (#958).
    pub(crate) machine_covered: usize,
    /// The file has fills the preview's bed picture doesn't show (#1078).
    pub(crate) machine_fills_unseen: bool,
    /// The document's profile as the preview last used it (#423).
    pub(crate) machine_profile: Option<locus_export::MachineProfile>,
    /// The job placement the preview's paths were made with (#443): the
    /// canvas draws them back at the sketch, the pane on the bed.
    pub(crate) machine_offset: locus_geom::Vec2,
    /// After a profile change: the offer to update layers the machine
    /// can't run (#419). Never applied without the user's yes.
    pub(crate) profile_offer: Option<crate::views::machine_profile::LayerOffer>,
    /// Draw pen width / kerf at true scale under the sketch (#240).
    pub(crate) stroke_on: bool,
    /// What a layer's links do, marked on the canvas (#597).
    pub(crate) links: crate::views::canvas::link_view::LinkView,
    /// The layer blending preview (#459, #565).
    pub(crate) blend: crate::views::canvas::BlendRaster,
    /// What **Cover layers below** hides of the sketch (#875).
    pub(crate) cover: crate::views::canvas::cover::Cover,
    /// Screen rectangles of the dimension labels drawn last frame.
    pub(crate) dim_rects: Vec<(ConstraintId, egui::Rect)>,
    /// Screen rectangles of the constraint symbols drawn last frame (#329).
    pub(crate) glyph_rects: Vec<(ConstraintId, crate::scene::Symbol, egui::Rect)>,
    /// A constraint symbol's right-click menu: which constraint, and where.
    pub(crate) glyph_menu: Option<(ConstraintId, Pos2)>,
    /// Screen rectangles of the offset / pattern labels drawn last frame (#164).
    pub(crate) offset_rects: Vec<(RecipeId, egui::Rect)>,
    /// Where in the drawing (mm) a rubber-band box started, so that it stays
    /// there through a pan or zoom (#1044).
    pub(crate) rubber: Option<locus_geom::Vec2>,
    /// Live touch/pen contacts (#250).
    pub(crate) touches: crate::touch::Touches,
    /// On-screen Shift (add) and Ctrl (toggle) for touch selection (#251).
    pub(crate) touch_add: bool,
    pub(crate) touch_toggle: bool,
    /// The open marking menu (design §4, #290).
    pub(crate) marking: Option<Marking>,
    /// The user's grid, snap and display settings, copied from `Settings`
    /// each frame by the canvas (M5 design §2.4, #328).
    pub(crate) display: crate::settings::Display,
    /// The navigation bar's Pan is on: a left drag pans (Esc ends it).
    pub(crate) pan_mode: bool,
    /// Requests for the shell (show the shortcuts pane, reset the layout):
    /// it owns the dock, so it takes these each frame.
    pub(crate) shell: Vec<crate::actions::Shell>,
    /// The brushes `Shell::ExportBrushes` writes (#435).
    pub(crate) brush_export: Vec<locus_doc::Brush>,
    /// The layer last picked in the Browser (#326), the Inspector's subject
    /// while nothing on the canvas is selected (design §2.1). Cleared when
    /// the canvas selection changes.
    pub browser_layer: Option<locus_doc::LayerId>,
    /// Reference images decoded for drawing, by layer (#390).
    pub(crate) images: crate::views::canvas::images::ImageCache,
    /// SVG pictures re-drawn sharp at the zoom on screen (#682).
    pub(crate) sharp: crate::views::canvas::sharp::SharpCache,
    /// The Inspector's **This curve**: a cap, join, alignment or dash edit
    /// stays on the selected curves instead of their whole path (#619).
    pub(crate) path_alone: bool,
    /// What the Inspector knows of the selection's paths, kept while the
    /// drawing and the selection stay as they were (#633).
    pub(crate) path_facts: Option<crate::views::style::PathFacts>,
}

/// A marking menu opened by right-click or a long press (design §4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Marking {
    /// Centre of the ring, in screen points.
    pub at: Pos2,
    /// The right button is still down: releasing away from the centre runs
    /// the slot in that direction (a flick).
    pub held: bool,
    /// When it opened (egui time, s): a flick doesn't draw the menu.
    pub since: f64,
    /// Opened from the keyboard (#722): the menu holds the focus and takes
    /// the keys until it closes.
    pub keys: bool,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            unsaved_work: 0,
            focus_pane: None,
            point_walk: Vec::new(),
            canvas_id: None,
            list_delete: None,
            browser_focus: None,
            summary: (0, None, String::new()),
            focus_canvas: false,
            go_to_objects: false,
            dropped_brush: None,
            far_brush: None,
            camera: View::default(),
            auto_fit: true,
            fit_origin: true,
            fit_size: egui::Vec2::ZERO,
            used: false,
            reveal: None,
            woken_arc: None,
            drawn: 0,
            tol_pt: super::HIT_TOL_PT,
            close_pt: None,
            rect: egui::Rect::NOTHING,
            pointer_over: false,
            esc_here: false,
            leave_out_covered: false,
            machine_on: false,
            machine_stale: false,
            preview_on_worker: false,
            machine_updating: false,
            machine_says: false,
            machine: std::sync::Arc::default(),
            machine_notes: Vec::new(),
            machine_covered: 0,
            machine_fills_unseen: false,
            machine_profile: None,
            machine_offset: locus_geom::Vec2::ZERO,
            profile_offer: None,
            stroke_on: false,
            blend: Default::default(),
            cover: Default::default(),
            dim_rects: Vec::new(),
            glyph_rects: Vec::new(),
            glyph_menu: None,
            offset_rects: Vec::new(),
            rubber: None,
            touches: crate::touch::Touches::default(),
            touch_add: false,
            touch_toggle: false,
            marking: None,
            display: crate::settings::Display::default(),
            pan_mode: false,
            shell: Vec::new(),
            brush_export: Vec::new(),
            links: Default::default(),
            browser_layer: None,
            images: Default::default(),
            sharp: Default::default(),
            path_alone: false,
            path_facts: None,
        }
    }
}
