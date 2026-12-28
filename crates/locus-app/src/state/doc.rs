// SPDX-License-Identifier: AGPL-3.0-or-later
//! Document state (design §7.3): the `Sketcher`, its derived scene, the
//! active layer and the last refusal. Every change goes through
//! `Sketcher::apply` (SPEC §11).

use crate::scene::Scene;
use locus_doc::{Command, ConstraintId, Document, EntityId, LayerId, Sketcher, Style};

/// A constraint the solver refused (SPEC §5 Solver UX): shown with the set it
/// clashes with highlighted, and — for a dimension — the offer to add it as a
/// driven (reference) dimension instead.
#[derive(Debug, Clone)]
pub struct Refusal {
    pub constraints: Vec<ConstraintId>,
    pub entities: Vec<EntityId>,
    pub redundant: bool,
    /// The same dimension, driven, if the refused command was one.
    pub as_driven: Option<Command>,
    /// Banner text for a refusal that isn't a new constraint (a transform).
    pub message: Option<String>,
    /// A refused move of the selection: the offer to do it without the
    /// constraints (#591).
    pub(crate) without: Option<crate::views::canvas::MoveWithout>,
}

/// A notice with a longer form for the hover text and a screen reader (#889).
#[derive(Debug, Clone)]
pub(crate) struct Brief {
    /// The notice it belongs to; any other has none.
    pub(crate) shown: String,
    /// The part of it that must not be cut off.
    pub(crate) lead: String,
    /// The layer name in that part, shortened when there's no room.
    pub(crate) name: Option<String>,
    pub(crate) full: String,
}

pub struct DocState {
    /// Every document change goes through `Sketcher::apply` (SPEC §11): the
    /// command and the re-solve are one undo step.
    pub(crate) sketcher: Sketcher,
    /// Re-runs modifier plugins (#184); kept across document loads.
    pub(crate) plugin_runner: Option<std::sync::Arc<dyn locus_doc::generated::PluginRunner>>,
    /// Render scene derived from the document after every change.
    pub(crate) scene: Scene,
    /// The layer new geometry is drawn on (#118).
    pub(crate) active_layer: LayerId,
    /// The style new geometry gets (design §6.2, §9 #5; #287), shown in the
    /// Inspector while nothing is selected. App state, not document state.
    pub(crate) current_style: Style,
    /// The palette's Linetype: drawing tools make construction geometry
    /// (design §6.10, #289). App state, not document state.
    pub(crate) construction_linetype: bool,
    /// Last refusal or error, shown in the status bar until the next action.
    pub(crate) notice: Option<String>,
    /// Counts the messages said with [`AppState::say`]: the status bar's
    /// accessible label changes with it, so a message repeated word for
    /// word (Save, Save) is a change a screen reader announces again.
    pub(crate) said: u32,
    /// The last undo or redo message, with the history's depth when it was
    /// said, to drop it at the next change (#790).
    pub(crate) history_said: Option<(String, usize, usize)>,
    /// The last constraint the solver refused, until dismissed (#72).
    pub(crate) refusal: Option<Refusal>,
    /// Bumped whenever a different document is loaded, so views drop
    /// transient state (an expanded row, a half-typed name) that referred
    /// to the old one.
    pub(crate) generation: u64,
    /// Bumped on every scene rebuild, so caches derived from the scene know
    /// when to rebuild.
    pub(crate) scene_stamp: u64,
    /// A stroke was added without working the regions out (#795): the
    /// rest of the rebuild waits for them.
    pub(crate) regions_followup: bool,
    /// The region mismatches already logged (#811).
    pub(crate) mismatches_told: u64,
    /// Regions were corrected, and no save or export has been said since.
    pub(crate) correction_untold: bool,
    /// The long form of the notice, while it is the one shown.
    pub(crate) brief: Option<Brief>,
    /// When the pointer last moved or was down since that stroke, for the
    /// pause the regions wait for.
    pub(crate) defer_since: Option<f64>,
    /// Painting may use the regions as they were before the latest strokes.
    pub(crate) paint_accepts_stale_regions: std::cell::Cell<bool>,
    /// The Stroke width view's triangles (#428), built on demand per scene.
    pub(crate) stroke_mesh: std::cell::RefCell<crate::views::canvas::StrokeMesh>,
}

impl Default for DocState {
    fn default() -> Self {
        Self {
            sketcher: Sketcher::new(Document::new()),
            plugin_runner: None,
            scene: Scene::default(),
            active_layer: Document::default_layer(),
            current_style: Style::default(),
            construction_linetype: false,
            notice: None,
            said: 0,
            history_said: None,
            refusal: None,
            generation: 0,
            scene_stamp: 0,
            regions_followup: false,
            mismatches_told: 0,
            correction_untold: false,
            brief: None,
            defer_since: None,
            paint_accepts_stale_regions: std::cell::Cell::new(false),
            stroke_mesh: Default::default(),
        }
    }
}
