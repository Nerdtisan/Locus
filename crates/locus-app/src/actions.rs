// SPDX-License-Identifier: AGPL-3.0-or-later
//! The action registry (#294, M5 design §7.1): every command the UI offers,
//! with its id, label, group, symbol, keywords, default keys and enabled
//! predicate, in one table. The menus, the tool strip, the constraint bar,
//! the hotkeys and the touch menu all read from it, so they can't disagree;
//! the ribbon, marking menu, tool search and shortcuts pane (M5 Phase C)
//! read from it too.
//!
//! The registry is UI. Every action that changes the document ends in
//! `Sketcher::apply` through the canvas, so it is one undoable command
//! (SPEC §11); the registry adds no new way to mutate the document.
//!
//! Constraints have no default keys (owner decision, design §2, §5).

use crate::constrain::Kind;
use crate::modify_tool::{Modify, TransformMode};
use crate::settings::Settings;
use crate::state::AppState;
use crate::tools::Tool;
use egui::{Key, KeyboardShortcut, Modifiers};
use std::borrow::Cow;

/// A stable action id: `sketch.line`, `modify.trim`, `constrain.tangent`,
/// `plugin.<id>.<command>`. Ids are what user settings (pinned toolbar
/// actions, key overrides) refer to, so they never change once shipped.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActionId(pub Cow<'static, str>);

impl ActionId {
    pub const fn new(id: &'static str) -> Self {
        Self(Cow::Borrowed(id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The ribbon group an action belongs to, in Fusion's naming (design §2).
/// SKETCH has Create … Select; OUTPUT has Preview and Export; UTILITIES has
/// Plugins and Automation (#325). File, Edit and View live only in the
/// menus and tool search.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Create,
    Modify,
    Constrain,
    Inspect,
    Insert,
    Select,
    Preview,
    Export,
    Plugins,
    Automation,
    File,
    Edit,
    View,
}

/// Whether an action can run now; the reason shows in menus and tool search
/// instead of the action being hidden.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Enabled {
    Yes,
    No(Cow<'static, str>),
}

impl Enabled {
    pub fn yes(&self) -> bool {
        matches!(self, Enabled::Yes)
    }

    fn when(ok: bool, why: impl Into<Cow<'static, str>>) -> Self {
        if ok {
            Enabled::Yes
        } else {
            Enabled::No(why.into())
        }
    }
}

/// Where an action's key is live. Plain-letter keys only act while the
/// pointer is over the canvas and nothing else wants the keyboard (a text
/// field, the dimension editor, a typed value), as before the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyScope {
    /// Anywhere, unless a text field has focus (undo, redo, select all).
    Global,
    /// Pointer over the canvas.
    Canvas,
    /// Pointer over the canvas, with Select active and no modify tool.
    CanvasSelect,
}

/// A view setting an action toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    AutoConstrain,
    MachinePreview,
    StrokeWidth,
    /// Drawing tools make construction geometry (design §6.10, #289).
    ConstructionLinetype,
    /// The navigation bar's Pan: a left drag pans (design §2.4, #328).
    PanMode,
    /// A grid, snap or display setting (design §2.4, #328).
    Display(DisplayFlag),
}

/// The settings behind Grid and snaps ▾ and Display ▾ ([`crate::settings::Display`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayFlag {
    Grid,
    SnapGrid,
    SnapGeometry,
    SnapCurves,
    Rulers,
    Construction,
    Dimensions,
    Constraints,
    Points,
    Profiles,
    Fills,
    HiddenOutlines,
    HatchNotes,
}

impl DisplayFlag {
    fn get(self, mut d: crate::settings::Display) -> bool {
        *self.of(&mut d)
    }

    fn of(self, d: &mut crate::settings::Display) -> &mut bool {
        match self {
            DisplayFlag::Grid => &mut d.grid,
            DisplayFlag::SnapGrid => &mut d.snap_grid,
            DisplayFlag::SnapGeometry => &mut d.snap_geometry,
            DisplayFlag::SnapCurves => &mut d.snap_curves,
            DisplayFlag::Rulers => &mut d.rulers,
            DisplayFlag::Construction => &mut d.construction,
            DisplayFlag::Dimensions => &mut d.dimensions,
            DisplayFlag::Constraints => &mut d.constraints,
            DisplayFlag::Points => &mut d.points,
            DisplayFlag::Profiles => &mut d.profiles,
            DisplayFlag::Fills => &mut d.fills,
            DisplayFlag::HiddenOutlines => &mut d.hidden_outlines,
            DisplayFlag::HatchNotes => &mut d.hatch_notes,
        }
    }
}

/// The navigation bar's zoom commands (design §2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    In,
    Out,
    Selection,
}

/// The two plugin kinds that become actions (design §6.13). Exporters
/// register formats with the export dialog instead; importers are picked by
/// file type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginKind {
    Generator,
    Modifier,
}

/// What an action does.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Make a drawing tool (or Select) active.
    Draw(Tool),
    /// Make a modify tool active.
    Modify(Modify),
    /// The centre polygon tool, circumscribed or inscribed (#389).
    Polygon {
        circumscribed: bool,
    },
    Constrain(Kind),
    Dimension,
    Undo,
    Redo,
    SelectAll,
    Deselect,
    /// Delete the selection and what depends on it (#223).
    Delete,
    /// Toggle the selection between normal and construction (#289).
    ToggleConstruction,
    /// Run the last tool or command again (marking menu N slot, design §4).
    Repeat,
    /// Grow the selection to the chains of its curves (#220).
    SelectChain,
    /// Select everything on the active layer (#386).
    SelectLayer,
    /// Select every region that can be clicked, and nothing else (#817);
    /// with `layer`, only those of the active layer.
    SelectRegions {
        layer: bool,
    },
    /// Explode the recipes that made the selection (#386).
    ExplodeRecipe,
    /// Expand the selection's strokes to geometry (#428): their outlines,
    /// or with `centrelines` their pen paths (each dash a curve, #427).
    ExpandStyle {
        centrelines: bool,
    },
    Fit,
    Zoom(Zoom),
    /// Something only the shell can do, because it owns the dock, its
    /// windows and dialogs; this only asks it to (see [`Shell`]).
    Shell(Shell),
    Toggle(Flag),
    /// A plugin command (SPEC §15), run by the [`PluginHost`].
    Plugin {
        plugin: String,
        kind: PluginKind,
    },
}

/// A request the registry passes to the shell, which drains them from
/// `ViewState::shell` each frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    /// Show or hide the shortcuts pane (design §5.1, #299).
    ToggleShortcuts,
    /// The report window, by hand (#927).
    ReportProblem,
    /// The unsaved work window again (#946).
    UnsavedWork,
    /// Show or hide the Brushes pane (#435).
    ToggleBrushes,
    /// Show or hide the Colours pane (#623).
    ToggleColours,
    /// Add a `.locusbrush` file to the library, or write the brushes in
    /// `ViewState::brush_export` to one (#435).
    ImportBrushes,
    ExportBrushes,
    /// Put every pane back where the default layout has it (#327, design §2.4).
    ResetLayout,
    /// Show a pane if it is hidden (the Browser's "Edit parameters", #326).
    ShowPane(crate::layout::Tab),
    /// The export dialog, which validates first (SPEC §8, #325).
    Export,
    /// The export dialog for a PNG image (#332).
    ExportPng,
    /// The machine profile manager (#286).
    Profiles,
    /// INSERT ▸ Insert SVG… / Insert DXF… (#386): the file goes in as a
    /// locked reference layer, as File ▸ Import reference… (SPEC §13 M4).
    InsertReference(crate::file_io::Insert),
    /// Insert ▸ Locus drawing… (#942).
    InsertDrawing,
    InstallPlugin,
    PluginManager,
    /// INSERT ▸ Auto trace… (#461): the dialog on the picked reference image.
    AutoTrace,
    /// The MCP server window (desktop only, SPEC §16).
    Mcp,
    /// The Preferences window (#565).
    Preferences,
    /// File ▸ New, Open…, Save and Save As… (the app bar's Save, #324; the
    /// command search's, #946).
    New,
    Open,
    Save,
    SaveAs,
    /// Open tool search at the pointer (S, design §6.1, #324).
    ToolSearch,
    /// Open the marking menu from the keyboard (#722).
    MarkingMenu,
    /// Show the Browser, open Objects and give its list the keys (#842).
    GoToObjects,
    /// Move the keyboard focus to the next or previous pane (#642).
    NextPane,
    PrevPane,
}

/// The three kinds of action in the design (§7.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// Makes a tool active; shown highlighted while it is.
    Tool,
    /// Runs once.
    Command,
    /// Flips a setting; shown as a checkbox.
    Toggle,
}

impl Action {
    /// Is this worth repeating (design §4 N slot)? Tools and commands that
    /// make or change something; not history, selection, view or Select.
    fn repeatable(&self) -> bool {
        match &self.op {
            Op::Draw(t) => *t != Tool::Select,
            Op::Polygon { .. }
            | Op::Modify(_)
            | Op::Constrain(_)
            | Op::Dimension
            | Op::Delete
            | Op::ToggleConstruction
            | Op::ExplodeRecipe
            | Op::ExpandStyle { .. }
            | Op::Plugin { .. } => true,
            Op::Undo
            | Op::Redo
            | Op::Repeat
            | Op::SelectAll
            | Op::SelectChain
            | Op::SelectLayer
            | Op::SelectRegions { .. }
            | Op::Deselect
            | Op::Fit
            | Op::Zoom(_)
            | Op::Shell(_)
            | Op::Toggle(_) => false,
        }
    }
}

impl Op {
    pub fn kind(&self) -> ActionKind {
        match self {
            Op::Draw(_) | Op::Polygon { .. } | Op::Modify(_) => ActionKind::Tool,
            Op::Toggle(_) => ActionKind::Toggle,
            _ => ActionKind::Command,
        }
    }
}

/// Built-in or contributed by a plugin (menus tag the latter PLUGIN).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Builtin,
    Plugin(String),
}

#[derive(Clone, Debug)]
pub struct Action {
    pub id: ActionId,
    pub label: Cow<'static, str>,
    pub group: Group,
    /// Extra words tool search matches (#299).
    #[allow(dead_code)] // first reader: tool search
    pub keywords: &'static [&'static str],
    /// Hover text: what it does or what it needs.
    pub hint: Cow<'static, str>,
    /// Default keys; the first is the one menus show.
    pub keys: &'static [KeyboardShortcut],
    pub scope: KeyScope,
    pub op: Op,
    pub source: Source,
}

/// What actions read and act on. The registry acts on [`AppState`] (design §7.3).
pub struct Cx<'a> {
    pub state: &'a mut AppState,
    pub settings: &'a mut Settings,
    /// Runs plugin actions; `None` where no plugins are loaded (tests).
    pub plugins: Option<&'a mut dyn PluginHost>,
}

/// The plugin side of plugin actions: desktop (wasmtime) and web (Worker)
/// hosts both implement it.
pub trait PluginHost {
    fn run_action(&mut self, plugin: &str, kind: PluginKind, canvas: &AppState);
}

/// One Zoom in / Zoom out step (the mockup's 1.25).
const ZOOM_STEP: f64 = 1.25;

const fn key(k: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::NONE, k)
}

const fn cmd(k: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND, k)
}

const fn shift(k: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::SHIFT, k)
}

const fn ctrl(k: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::CTRL, k)
}

const fn ctrl_shift(k: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::CTRL.plus(Modifiers::SHIFT), k)
}

const fn cmd_shift(k: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), k)
}

#[allow(clippy::too_many_arguments)]
const fn a(
    id: &'static str,
    label: &'static str,
    group: Group,
    keywords: &'static [&'static str],
    hint: &'static str,
    keys: &'static [KeyboardShortcut],
    scope: KeyScope,
    op: Op,
) -> Action {
    Action {
        id: ActionId::new(id),
        label: Cow::Borrowed(label),
        group,
        keywords,
        hint: Cow::Borrowed(hint),
        keys,
        scope,
        op,
        source: Source::Builtin,
    }
}

const fn draw(
    id: &'static str,
    group: Group,
    keywords: &'static [&'static str],
    keys: &'static [KeyboardShortcut],
    tool: Tool,
) -> Action {
    a(
        id,
        tool.label(),
        group,
        keywords,
        "",
        keys,
        KeyScope::Canvas,
        Op::Draw(tool),
    )
}

const fn modify(
    id: &'static str,
    group: Group,
    keys: &'static [KeyboardShortcut],
    m: Modify,
) -> Action {
    a(
        id,
        m.label(),
        group,
        &[],
        "",
        keys,
        KeyScope::Canvas,
        Op::Modify(m),
    )
}

/// Constraints: symbol buttons with no keys (owner decision, design §5).
/// A grid, snap or display toggle (design §2.4, #328).
const fn display(
    id: &'static str,
    label: &'static str,
    keywords: &'static [&'static str],
    f: DisplayFlag,
) -> Action {
    a(
        id,
        label,
        Group::View,
        keywords,
        "",
        &[],
        KeyScope::Global,
        Op::Toggle(Flag::Display(f)),
    )
}

const fn constraint(id: &'static str, k: Kind) -> Action {
    a(
        id,
        k.label(),
        Group::Constrain,
        &["constraint"],
        k.needs(),
        &[],
        KeyScope::CanvasSelect,
        Op::Constrain(k),
    )
}

/// Every built-in action. Keys follow the design's shortcut map (§5) for
/// the actions that exist today.
pub static BUILTIN: &[Action] = &[
    // Ribbon groups in the mockup's order (design §2, #386): each group's
    // ▾ menu lists its actions in this order.
    // ── Create ──
    draw(
        "sketch.line",
        Group::Create,
        &["polyline"],
        &[key(Key::L)],
        Tool::Line,
    ),
    draw(
        "sketch.rect_2pt",
        Group::Create,
        &["rectangle", "box"],
        &[key(Key::R)],
        Tool::RectCorner,
    ),
    draw(
        "sketch.rect_centre",
        Group::Create,
        &["rectangle", "center"],
        &[],
        Tool::RectCentre,
    ),
    draw(
        "sketch.rect_3pt",
        Group::Create,
        &["rectangle", "rotated"],
        &[],
        Tool::RectThree,
    ),
    draw(
        "sketch.circle_centre",
        Group::Create,
        &["center", "diameter"],
        &[key(Key::C)],
        Tool::Circle,
    ),
    draw(
        "sketch.circle_2pt",
        Group::Create,
        &["diameter"],
        &[],
        Tool::Circle2,
    ),
    draw("sketch.circle_3pt", Group::Create, &[], &[], Tool::Circle3),
    draw(
        "sketch.arc_3pt",
        Group::Create,
        &[],
        &[key(Key::A)],
        Tool::ArcThreePoint,
    ),
    draw(
        "sketch.arc_centre",
        Group::Create,
        &["center"],
        &[],
        Tool::ArcCentre,
    ),
    draw(
        "sketch.arc_tangent",
        Group::Create,
        &[],
        &[],
        Tool::ArcTangent,
    ),
    // Fusion's three polygon tools (#389): the radius reaches a side's
    // middle (circumscribed) or a vertex (inscribed), or one side is drawn.
    a(
        "sketch.polygon_circumscribed",
        "Circumscribed Polygon",
        Group::Create,
        &["polygon", "hexagon", "apothem", "outside", "circumscribed"],
        "Click the centre, then the middle of a side",
        &[],
        KeyScope::Canvas,
        Op::Polygon {
            circumscribed: true,
        },
    ),
    a(
        "sketch.polygon",
        "Inscribed Polygon",
        Group::Create,
        &["polygon", "hexagon", "inside", "inscribed"],
        "Click the centre, then a vertex",
        &[key(Key::G)],
        KeyScope::Canvas,
        Op::Polygon {
            circumscribed: false,
        },
    ),
    draw(
        "sketch.polygon_edge",
        Group::Create,
        &["hexagon", "side", "edge polygon"],
        &[],
        Tool::PolygonEdge,
    ),
    draw(
        "sketch.star",
        Group::Create,
        &["burst", "badge", "points"],
        &[],
        Tool::Star,
    ),
    draw(
        "sketch.ellipse",
        Group::Create,
        &["oval"],
        &[],
        Tool::Ellipse,
    ),
    draw(
        "sketch.ellipse_2pt",
        Group::Create,
        &["oval", "box"],
        &[],
        Tool::EllipseBox,
    ),
    draw(
        "sketch.ellipse_3pt",
        Group::Create,
        &["oval"],
        &[],
        Tool::EllipseEnds,
    ),
    draw("sketch.ovoid", Group::Create, &["egg"], &[], Tool::Ovoid),
    draw(
        "sketch.ovoid_2pt",
        Group::Create,
        &["egg", "box"],
        &[],
        Tool::OvoidBox,
    ),
    draw(
        "sketch.ovoid_3pt",
        Group::Create,
        &["egg"],
        &[],
        Tool::OvoidEnds,
    ),
    draw(
        "sketch.slot",
        Group::Create,
        &[],
        &[key(Key::U)],
        Tool::Slot,
    ),
    draw(
        "sketch.pen",
        Group::Create,
        &["bezier", "spline", "curve"],
        &[key(Key::N)],
        Tool::Bezier,
    ),
    // Shift+B: B alone is the Brushes pane; chords are matched first.
    draw(
        "sketch.paint",
        Group::Create,
        &[
            "brush", "freehand", "paint", "draw", "pressure", "contour", "pencil",
        ],
        &[shift(Key::B)],
        Tool::Paint,
    ),
    draw(
        "sketch.point",
        Group::Create,
        &[],
        &[key(Key::P)],
        Tool::Point,
    ),
    draw(
        "sketch.text",
        Group::Create,
        &["font", "lettering"],
        &[],
        Tool::Text,
    ),
    // Mirror creates geometry too (design §2, §6.9, #215).
    // Put an existing text on a path (#392), beside Text.
    a(
        "sketch.text_path",
        "Text on path",
        Group::Create,
        &["text", "curve", "path", "arc", "circle", "bend", "follow"],
        "Click a text, then a line, arc, circle, shape or Bézier for it to follow",
        &[],
        KeyScope::Canvas,
        Op::Modify(Modify::TextOnPath),
    ),
    modify("sketch.mirror", Group::Create, &[], Modify::Mirror),
    modify(
        "sketch.pattern_circ",
        Group::Create,
        &[],
        Modify::Pattern(true),
    ),
    modify(
        "sketch.pattern_path",
        Group::Create,
        &[],
        Modify::PatternOnPath,
    ),
    // Patterns create geometry, so they sit in Create as in Fusion (design
    // §2, §6.8, #221).
    modify(
        "sketch.pattern_rect",
        Group::Create,
        &[],
        Modify::Pattern(false),
    ),
    // Offset creates geometry, so it sits in Create as in Fusion (design §2).
    modify(
        "modify.offset",
        Group::Create,
        &[key(Key::O)],
        Modify::Offset,
    ),
    // ── Modify ──
    modify("modify.fillet", Group::Modify, &[], Modify::Fillet),
    modify("modify.chamfer", Group::Modify, &[], Modify::Chamfer),
    modify("modify.trim", Group::Modify, &[key(Key::T)], Modify::Trim),
    modify("modify.extend", Group::Modify, &[], Modify::Extend),
    modify("modify.break", Group::Modify, &[], Modify::Break),
    // Three tools sharing one dialog and manipulator (design §6.7, #219).
    modify(
        "modify.move",
        Group::Modify,
        &[key(Key::M)],
        Modify::Transform(TransformMode::Move),
    ),
    modify(
        "modify.rotate",
        Group::Modify,
        &[],
        Modify::Transform(TransformMode::Rotate),
    ),
    modify(
        "modify.scale",
        Group::Modify,
        &[],
        Modify::Transform(TransformMode::Scale),
    ),
    // Shape the selected stroke's width along its path (#426, design §4).
    a(
        "modify.width",
        "Width tool",
        Group::Modify,
        &[
            "width",
            "profile",
            "taper",
            "pressure",
            "stroke",
            "variable width",
            "edit width profile",
        ],
        "Select a stroked curve, then drag the handles on its edges to shape its width",
        &[shift(Key::W)],
        KeyScope::Canvas,
        Op::Modify(Modify::Width),
    ),
    a(
        "modify.construction",
        "Normal/Construction",
        Group::Modify,
        &["construction", "reference", "dashed", "linetype"],
        "Select curves to toggle between normal and construction",
        &[key(Key::X)],
        KeyScope::Canvas,
        Op::ToggleConstruction,
    ),
    a(
        "modify.explode",
        "Explode recipe",
        Group::Modify,
        &["recipe", "pattern", "mirror", "offset", "detach", "ungroup"],
        "Select geometry a pattern, mirror, offset or plugin made, to turn it into ordinary, independent geometry",
        &[],
        KeyScope::Canvas,
        Op::ExplodeRecipe,
    ),
    a(
        "modify.expand_style",
        "Expand to geometry",
        Group::Modify,
        &[
            "expand",
            "outline",
            "stroke",
            "caps",
            "joins",
            "outline stroke",
        ],
        "Select styled curves to turn each stroke into the plain curves of its outline",
        &[cmd_shift(Key::E)],
        KeyScope::Canvas,
        Op::ExpandStyle { centrelines: false },
    ),
    a(
        "modify.expand_centrelines",
        "Expand to centrelines",
        Group::Modify,
        &[
            "expand",
            "dashes",
            "centreline",
            "pen paths",
            "split dashes",
        ],
        "Select dashed curves to turn each dash into a curve of its own",
        &[],
        KeyScope::Canvas,
        Op::ExpandStyle { centrelines: true },
    ),
    // The style lives in the Inspector (design §6.2); this brings it up.
    a(
        "modify.style",
        "Style…",
        Group::Modify,
        &[
            "colour",
            "color",
            "stroke",
            "fill",
            "pen",
            "width",
            "eyedropper",
        ],
        "Edit the selection's style, or the current style, in the Inspector",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::ShowPane(crate::layout::Tab::Inspector)),
    ),
    a(
        "edit.delete",
        "Delete",
        Group::Modify,
        &["remove", "erase"],
        "Delete the selection, with the constraints and recipes that depend on it",
        &[key(Key::Delete), key(Key::Backspace)],
        KeyScope::Canvas,
        Op::Delete,
    ),
    // ── Constrain ──
    a(
        "constrain.dimension",
        "Sketch Dimension",
        Group::Constrain,
        &["sketch dimension", "measure", "length", "radius", "angle"],
        "Select a line, two points, a circle or arc…",
        &[key(Key::D)],
        KeyScope::CanvasSelect,
        Op::Dimension,
    ),
    constraint("constrain.coincident", Kind::Coincident),
    constraint("constrain.collinear", Kind::Collinear),
    constraint("constrain.concentric", Kind::Concentric),
    constraint("constrain.midpoint", Kind::Midpoint),
    constraint("constrain.fix", Kind::Fix),
    constraint("constrain.parallel", Kind::Parallel),
    constraint("constrain.perpendicular", Kind::Perpendicular),
    constraint("constrain.horizontal", Kind::Horizontal),
    constraint("constrain.vertical", Kind::Vertical),
    constraint("constrain.tangent", Kind::Tangent),
    constraint("constrain.equal", Kind::Equal),
    constraint("constrain.symmetric", Kind::Symmetric),
    a(
        "constrain.auto",
        "Auto-constrain while drawing (hold Alt to suppress)",
        Group::Constrain,
        &["infer", "snap"],
        "Infer coincident, horizontal and vertical constraints while drawing",
        &[],
        KeyScope::Global,
        Op::Toggle(Flag::AutoConstrain),
    ),
    // ── Inspect ──
    // Fusion's Inspect ▸ Measure (#386): two snapped clicks, the distance
    // in the status bar. It never changes the document.
    draw(
        "inspect.measure",
        Group::Inspect,
        &["distance", "ruler", "tape", "length"],
        &[key(Key::I)],
        Tool::Measure,
    ),
    // ── Insert ── as locked reference geometry (SPEC §13 M4, #243).
    a(
        "insert.drawing",
        "Insert Locus drawing…",
        Group::Insert,
        &["import", "combine", "merge", "lcs", "locus"],
        "Add another drawing to this one, with its layers. Its shapes stay editable; its file is not changed.",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::InsertDrawing),
    ),
    a(
        "insert.svg",
        "Insert SVG…",
        Group::Insert,
        &["import", "reference", "trace"],
        "Add an SVG as lines you can snap and constrain to, on a locked reference layer. It is never exported.",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::InsertReference(crate::file_io::Insert::Svg)),
    ),
    a(
        "insert.dxf",
        "Insert DXF…",
        Group::Insert,
        &["import", "reference", "trace", "cad"],
        "Add a DXF as lines you can snap and constrain to, on a locked reference layer. It is never exported.",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::InsertReference(crate::file_io::Insert::Dxf)),
    ),
    a(
        "insert.image",
        "Insert image…",
        Group::Insert,
        &[
            "import",
            "reference",
            "trace",
            "png",
            "jpeg",
            "bmp",
            "tiff",
            "webp",
            "gif",
            "svg",
            "picture",
            "photo",
            "canvas",
        ],
        "Add a PNG, JPEG, BMP, TIFF, WebP or GIF, or an SVG as a picture, to trace over, at its own opacity. It is never exported.",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::InsertReference(crate::file_io::Insert::Image)),
    ),
    // Calibrate a reference image or imported reference (#391), beside the
    // import, as Fusion's canvas Calibrate.
    a(
        "sketch.calibrate",
        "Calibrate",
        Group::Insert,
        &["scale", "reference", "image", "canvas", "known distance"],
        "Click two points on a reference and type the real distance between them",
        &[],
        KeyScope::Canvas,
        Op::Modify(Modify::Calibrate),
    ),
    // Auto trace (#461, M6 design §10): a reference image into geometry.
    a(
        "insert.auto_trace",
        "Auto trace…",
        Group::Insert,
        &[
            "trace",
            "bitmap",
            "vectorise",
            "vectorize",
            "image",
            "centreline",
            "potrace",
        ],
        "Turn a reference image into lines and curves you can edit",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::AutoTrace),
    ),
    // ── Select ──
    draw(
        "select.select",
        Group::Select,
        &["pointer"],
        &[],
        Tool::Select,
    ),
    a(
        "select.chain",
        "Select chain",
        Group::Select,
        &["connected", "loop", "contour", "profile"],
        "Select curves, then add every curve joined end to end with them (or double-click a curve)",
        &[],
        KeyScope::Global,
        Op::SelectChain,
    ),
    a(
        "select.layer",
        "Select layer",
        Group::Select,
        &["layer", "all on layer"],
        "Select everything on the active layer",
        &[],
        KeyScope::Global,
        Op::SelectLayer,
    ),
    a(
        "edit.select_all",
        "Select all",
        Group::Select,
        &[],
        "Select all paths and points (Select all regions picks the areas)",
        &[cmd(Key::A)],
        KeyScope::Global,
        Op::SelectAll,
    ),
    a(
        "select.regions",
        "Select all regions",
        Group::Select,
        &["areas", "fills", "every region"],
        "Select every area that can be clicked, not paths or points. Hidden and locked layers are skipped",
        &[cmd_shift(Key::A)],
        KeyScope::Global,
        Op::SelectRegions { layer: false },
    ),
    a(
        "select.layer_regions",
        "Select layer's regions",
        Group::Select,
        &["areas", "fills", "layer"],
        "Select the areas of the active layer, not paths or points. Skipped if the layer is locked",
        &[],
        KeyScope::Global,
        Op::SelectRegions { layer: true },
    ),
    a(
        "edit.deselect",
        "Deselect",
        Group::Select,
        &["clear selection"],
        "",
        &[],
        KeyScope::Global,
        Op::Deselect,
    ),
    // ── View: the palette's Linetype switch ──
    a(
        "sketch.linetype_construction",
        "Construction linetype",
        Group::View,
        &["construction", "linetype", "dashed"],
        "New geometry is construction: drawn dashed, constrainable, never exported",
        &[],
        KeyScope::Global,
        Op::Toggle(Flag::ConstructionLinetype),
    ),
    // ── Edit ──
    a(
        "edit.repeat",
        "Repeat",
        Group::Edit,
        &["again", "last command"],
        "Run the last tool or command again",
        &[],
        KeyScope::Global,
        Op::Repeat,
    ),
    a(
        "edit.undo",
        "Undo",
        Group::Edit,
        &[],
        "",
        &[cmd(Key::Z)],
        KeyScope::Global,
        Op::Undo,
    ),
    a(
        "edit.redo",
        "Redo",
        Group::Edit,
        &[],
        "",
        &[cmd_shift(Key::Z), cmd(Key::Y)],
        KeyScope::Global,
        Op::Redo,
    ),
    // ── View ──
    a(
        "view.fit",
        "Fit to content",
        Group::View,
        &["zoom"],
        "",
        &[key(Key::F6)],
        KeyScope::Global,
        Op::Fit,
    ),
    a(
        "view.pan",
        "Pan",
        Group::View,
        &["move view", "scroll"],
        "Left-drag pans while on; middle-drag or Space+drag pan any time",
        &[],
        KeyScope::Global,
        Op::Toggle(Flag::PanMode),
    ),
    a(
        "view.zoom_in",
        "Zoom in",
        Group::View,
        &["magnify"],
        "",
        &[cmd(Key::Equals), cmd(Key::Plus)],
        KeyScope::Global,
        Op::Zoom(Zoom::In),
    ),
    a(
        "view.zoom_out",
        "Zoom out",
        Group::View,
        &["shrink"],
        "",
        &[cmd(Key::Minus)],
        KeyScope::Global,
        Op::Zoom(Zoom::Out),
    ),
    a(
        "view.zoom_selection",
        "Zoom to selection",
        Group::View,
        &["frame selection", "zoom"],
        "Select something to zoom to",
        &[],
        KeyScope::Global,
        Op::Zoom(Zoom::Selection),
    ),
    display(
        "view.grid",
        "Show grid",
        &["sketch grid"],
        DisplayFlag::Grid,
    ),
    display(
        "view.snap_grid",
        "Snap to grid",
        &["snap"],
        DisplayFlag::SnapGrid,
    ),
    display(
        "view.snap_geometry",
        "Snap to geometry",
        &["snap", "points"],
        DisplayFlag::SnapGeometry,
    ),
    display(
        "view.snap_curves",
        "Snap to curves",
        &["snap", "lines", "curves", "on line"],
        DisplayFlag::SnapCurves,
    ),
    display("view.rulers", "Rulers", &["ruler"], DisplayFlag::Rulers),
    display(
        "view.construction",
        "Construction geometry",
        &["show construction"],
        DisplayFlag::Construction,
    ),
    display(
        "view.dimensions",
        "Dimensions",
        &["show dimensions"],
        DisplayFlag::Dimensions,
    ),
    display(
        "view.constraints",
        "Constraint symbols",
        &["show constraints", "glyphs"],
        DisplayFlag::Constraints,
    ),
    display(
        "view.points",
        "Points",
        &["show points"],
        DisplayFlag::Points,
    ),
    display(
        "view.fills",
        "Fills",
        &["show fills", "fill colour"],
        DisplayFlag::Fills,
    ),
    display(
        "view.hidden_outlines",
        "Hidden outlines",
        &["show hidden outlines", "no stroke", "fill only"],
        DisplayFlag::HiddenOutlines,
    ),
    display(
        "view.profiles",
        "Profiles",
        &["show profiles", "regions"],
        DisplayFlag::Profiles,
    ),
    display(
        "view.hatch_notes",
        "Hatch notes",
        &["hatch note", "only in dxf", "not drawn"],
        DisplayFlag::HatchNotes,
    ),
    a(
        "view.machine_preview",
        "Machine preview",
        Group::Inspect,
        &["kerf", "hatch"],
        "Show kerf- and blade-compensated paths and hatch fills, as they will be exported",
        &[],
        KeyScope::Global,
        Op::Toggle(Flag::MachinePreview),
    ),
    a(
        "view.stroke_width",
        "Stroke width",
        Group::Inspect,
        &["pen width", "kerf"],
        "Draw the pen width of Draw layers and the kerf of Cut layers at true scale in each object's own colour and opacity, so the edges a dimension can measure to are visible",
        &[],
        KeyScope::Global,
        Op::Toggle(Flag::StrokeWidth),
    ),
    a(
        "view.shortcuts",
        "Keyboard shortcuts",
        Group::Automation,
        &["keys", "help", "shortcut map"],
        "Show or hide the shortcut map pane",
        &[key(Key::Questionmark)],
        KeyScope::Global,
        Op::Shell(Shell::ToggleShortcuts),
    ),
    a(
        "view.brushes",
        "Brushes",
        Group::Automation,
        &["brush", "nib", "calligraphic", "library", "pen"],
        "Show or hide the Brushes pane",
        &[key(Key::B)],
        KeyScope::Canvas,
        Op::Shell(Shell::ToggleBrushes),
    ),
    a(
        "view.colours",
        "Colours",
        Group::Automation,
        &["colour", "color", "scheme", "palette", "swatch"],
        "Show or hide the Colours pane",
        &[],
        KeyScope::Canvas,
        Op::Shell(Shell::ToggleColours),
    ),
    // ── App bar (#324, design §2, §6.1) ──
    a(
        "file.new",
        "New",
        Group::File,
        &["blank", "clear"],
        "Start a new sketch",
        // The file keys are handled in `file_io`.
        &[],
        KeyScope::Global,
        Op::Shell(Shell::New),
    ),
    a(
        "file.open",
        "Open…",
        Group::File,
        &["load", "file"],
        "Open a saved sketch (Ctrl+O)",
        // The file keys are handled in `file_io`.
        &[],
        KeyScope::Global,
        Op::Shell(Shell::Open),
    ),
    a(
        "file.save_as",
        "Save As…",
        Group::File,
        &["copy", "rename"],
        "Save under another name (Ctrl+Shift+S)",
        // The file keys are handled in `file_io`.
        &[],
        KeyScope::Global,
        Op::Shell(Shell::SaveAs),
    ),
    a(
        "file.import_reference",
        "Import reference…",
        Group::File,
        &["trace", "picture", "image", "svg", "dxf"],
        "Add a picture or drawing to trace over; it is never exported",
        // The file keys are handled in `file_io`.
        &[],
        KeyScope::Global,
        Op::Shell(Shell::InsertReference(crate::file_io::Insert::Any)),
    ),
    a(
        "file.save",
        "Save",
        Group::File,
        &["write", "store"],
        "Save the sketch (Ctrl+S)",
        // Ctrl+S is handled with the other file keys (`file_io`).
        &[],
        KeyScope::Global,
        Op::Shell(Shell::Save),
    ),
    #[cfg(not(target_arch = "wasm32"))]
    a(
        "file.unsaved",
        "Unsaved work…",
        Group::File,
        &["recover", "recovery", "restore", "copy", "crash"],
        "Bring back the copies of work that wasn't saved",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::UnsavedWork),
    ),
    a(
        "view.tool_search",
        "Tool search",
        Group::View,
        &["find", "command", "shortcut box"],
        "Find any tool or command by name",
        &[key(Key::S)],
        KeyScope::Canvas,
        Op::Shell(Shell::ToolSearch),
    ),
    // #642: from pane to pane without the mouse. F6 stays Zoom to fit.
    a(
        "view.next_pane",
        "Next pane",
        Group::View,
        &["focus", "keyboard", "switch pane"],
        "Move the keyboard focus to the next pane",
        &[ctrl(Key::F6)],
        KeyScope::Global,
        Op::Shell(Shell::NextPane),
    ),
    a(
        "view.prev_pane",
        "Previous pane",
        Group::View,
        &["focus", "keyboard", "switch pane"],
        "Move the keyboard focus to the previous pane",
        &[ctrl_shift(Key::F6)],
        KeyScope::Global,
        Op::Shell(Shell::PrevPane),
    ),
    // #842: straight to the list, however the panes are arranged.
    a(
        "view.go_to_objects",
        "Go to Objects list",
        Group::View,
        &["objects", "browser", "focus", "keyboard", "select"],
        "Show the Objects list and move the keyboard to it (Esc goes back to the drawing)",
        &[cmd_shift(Key::L)],
        KeyScope::Global,
        Op::Shell(Shell::GoToObjects),
    ),
    // #722: what a right-click opens, for the keyboard.
    a(
        "view.marking_menu",
        "Marking menu",
        Group::View,
        &["context menu", "right click", "keyboard"],
        "Open the marking menu, then pick with the arrows and Enter",
        &[shift(Key::F10), key(Key::Menu)],
        KeyScope::Global,
        Op::Shell(Shell::MarkingMenu),
    ),
    // ── OUTPUT (#325, design §2) ──
    a(
        "output.validate",
        "Validate for export…",
        Group::Preview,
        &["check", "open paths", "duplicates", "self-intersections"],
        "Check the sketch as an export would (open paths, duplicates, self-intersections) and fix what can be fixed",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::Export),
    ),
    a(
        "output.export",
        "Export…",
        Group::Export,
        &["svg", "pdf", "dxf", "save as", "laser", "cutter", "plotter"],
        "Export for a machine: pick its profile, check, then write the file",
        &[cmd(Key::E)],
        KeyScope::Global,
        Op::Shell(Shell::Export),
    ),
    a(
        "output.export_png",
        "Export PNG…",
        Group::Export,
        &["image", "raster", "bitmap", "picture", "png"],
        "A PNG image of the sketch or the selection, at a chosen resolution",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::ExportPng),
    ),
    a(
        "output.profiles",
        "Machine profiles…",
        Group::Export,
        &["lightburn", "cricut", "silhouette", "machine"],
        "Add, edit, duplicate and delete machine profiles",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::Profiles),
    ),
    a(
        "output.exporter_plugins",
        "Exporter plugins…",
        Group::Export,
        &["plugin", "format"],
        "Installed exporter plugins add formats to the export dialog",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::PluginManager),
    ),
    // ── UTILITIES (#325): add-ins live here, as in Fusion ──
    a(
        "util.install_plugin",
        "Install plugin…",
        Group::Plugins,
        &["plugin", "add-in", "locusplugin"],
        "Install a .locusplugin file",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::InstallPlugin),
    ),
    a(
        "util.plugin_manager",
        "Manage plugins…",
        Group::Plugins,
        &["plugin", "add-in", "uninstall", "enable"],
        "Enable, disable, update and uninstall plugins",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::PluginManager),
    ),
    a(
        "util.mcp",
        "MCP server…",
        Group::Automation,
        &["ai", "assistant", "claude", "automation"],
        "Let AI clients on this computer read and edit the sketch, with your approval",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::Mcp),
    ),
    a(
        "util.preferences",
        "Preferences…",
        Group::View,
        &["settings", "options", "units", "theme", "blending"],
        "The app's own settings, in one window",
        &[cmd(Key::Comma)],
        KeyScope::Global,
        Op::Shell(Shell::Preferences),
    ),
    a(
        "view.reset_layout",
        "Reset layout",
        Group::View,
        &["panes", "dock", "default", "windows"],
        "Put every pane back where it starts: Browser left, Sketch palette over Inspector right",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::ResetLayout),
    ),
    #[cfg(not(target_arch = "wasm32"))]
    a(
        "view.report",
        "Report a problem…",
        Group::Automation,
        &["bug", "crash", "help", "github", "issue"],
        "See a report of the last crash, to copy or to file on GitHub; Locus sends nothing itself",
        &[],
        KeyScope::Global,
        Op::Shell(Shell::ReportProblem),
    ),
];

/// One entry in a menu or strip laid out from the registry.
#[derive(Clone, Copy, Debug)]
pub enum Item {
    Action(&'static str),
    Separator,
}

use Item::{Action as A, Separator as Sep};

const CONSTRAINTS: [Item; 12] = [
    A("constrain.coincident"),
    A("constrain.horizontal"),
    A("constrain.vertical"),
    A("constrain.parallel"),
    A("constrain.perpendicular"),
    A("constrain.tangent"),
    A("constrain.collinear"),
    A("constrain.concentric"),
    A("constrain.equal"),
    A("constrain.symmetric"),
    A("constrain.midpoint"),
    A("constrain.fix"),
];

/// The marking menu's ring (design §4, #290), clockwise from the top:
/// N, NE, E, SE, S, SW, W, NW. It never changes with context, so a flick
/// toward a slot becomes muscle memory; actions that can't run are dimmed.
pub const MARKING_RING: [&str; 8] = [
    "edit.repeat",
    "edit.undo",
    "modify.move",
    "modify.offset",
    "edit.delete",
    "modify.construction",
    "modify.trim",
    "constrain.dimension",
];

/// The marking menu's list under the ring (design §4): it depends on
/// whether anything is selected. Constraints that fit the selection follow
/// it under "Constrain" (see [`constraints_for`]).
#[must_use]
pub fn marking_list(selected: bool) -> &'static [Item] {
    if selected {
        &[
            A("select.chain"),
            A("modify.construction"),
            A("modify.width"),
            A("edit.delete"),
            Sep,
            A("edit.deselect"),
            A("edit.select_all"),
        ]
    } else {
        &[
            A("edit.select_all"),
            A("select.regions"),
            A("view.fit"),
            Sep,
            A("edit.redo"),
        ]
    }
}

/// The constraint actions the selection supports now.
#[must_use]
pub fn constraints_for<'a>(reg: &'a Registry, state: &AppState) -> Vec<&'a Action> {
    CONSTRAINTS
        .iter()
        .filter_map(|i| match i {
            Item::Action(id) => reg.get(id),
            Item::Separator => None,
        })
        .filter(|a| reg.enabled(a, state).yes())
        .collect()
}

pub const EDIT_MENU: &[Item] = &[
    A("edit.undo"),
    A("edit.redo"),
    Sep,
    A("edit.select_all"),
    A("select.regions"),
    A("edit.deselect"),
    Sep,
    A("modify.construction"),
    // Last, after a separator, as Windows and Linux apps place it (#640).
    Sep,
    A("util.preferences"),
];

/// The View menu's action part; panes, theme and units follow it. An action
/// that only shows a pane is left to the list of panes (#1053).
pub const VIEW_MENU: &[Item] = &[
    A("view.fit"),
    A("view.zoom_in"),
    A("view.zoom_out"),
    A("view.zoom_selection"),
    Sep,
    A("view.grid"),
    A("view.snap_grid"),
    A("view.snap_geometry"),
    A("view.snap_curves"),
    A("view.rulers"),
    Sep,
    A("view.stroke_width"),
    A("view.construction"),
    A("view.dimensions"),
    A("view.constraints"),
    A("view.points"),
    A("view.profiles"),
    A("view.fills"),
    A("view.hidden_outlines"),
    A("view.hatch_notes"),
];

/// The navigation bar's Grid and snaps ▾ (design §2.4).
pub const GRID_MENU: &[Item] = &[
    A("view.grid"),
    A("view.snap_grid"),
    A("view.snap_geometry"),
    A("view.snap_curves"),
    A("view.rulers"),
];

/// The navigation bar's Display ▾ (design §2.4).
pub const DISPLAY_MENU: &[Item] = &[
    A("view.construction"),
    A("view.dimensions"),
    A("view.constraints"),
    A("view.points"),
    A("view.profiles"),
    A("view.fills"),
    A("view.hidden_outlines"),
    A("view.hatch_notes"),
    Sep,
    A("view.stroke_width"),
    A("view.machine_preview"),
];

/// The View menu's layout part, after the panes.
pub const LAYOUT_MENU: &[Item] = &[A("view.brushes"), A("view.colours"), A("view.reset_layout")];

/// Help menu: the shortcut map (design §5.1) and the report (#927).
pub const HELP_MENU: &[Item] = &[
    A("view.shortcuts"),
    #[cfg(not(target_arch = "wasm32"))]
    A("view.report"),
];

/// Every action, built-in and plugin, plus the key map.
pub struct Registry {
    actions: Vec<Action>,
    /// `(shortcut, action index)`, most modifiers first, so Ctrl+Shift+Z is
    /// tried before Ctrl+Z (which would also match it).
    keys: Vec<(KeyboardShortcut, usize)>,
    /// The plugin commands the actions were last built from.
    plugin_specs: Vec<PluginAction>,
}

/// One plugin command, as the plugin host lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginAction {
    pub plugin: String,
    pub name: String,
    pub kind: PluginKind,
}

/// The plugin commands a set of installed plugins contributes: one per
/// generator and one per modifier, in install order (design §6.13).
pub fn plugin_actions<'m>(
    manifests: impl Iterator<Item = &'m locus_plugin_host::manifest::Manifest>,
) -> Vec<PluginAction> {
    use locus_plugin_host::types::Kind as K;
    let manifests: Vec<_> = manifests.collect();
    let of = |want: K, kind: PluginKind| {
        manifests
            .iter()
            .filter(move |m| m.kinds.contains(&want))
            .map(move |m| PluginAction {
                plugin: m.id.clone(),
                name: m.name.clone(),
                kind,
            })
    };
    of(K::Generator, PluginKind::Generator)
        .chain(of(K::Modifier, PluginKind::Modifier))
        .collect()
}

impl Default for Registry {
    fn default() -> Self {
        let mut r = Self {
            actions: BUILTIN.to_vec(),
            keys: Vec::new(),
            plugin_specs: Vec::new(),
        };
        r.index_keys();
        r
    }
}

impl Registry {
    fn index_keys(&mut self) {
        self.keys = self
            .actions
            .iter()
            .enumerate()
            .flat_map(|(i, a)| a.keys.iter().map(move |k| (*k, i)))
            .collect();
        let weight = |m: Modifiers| {
            usize::from(m.alt) + usize::from(m.shift) + usize::from(m.command || m.ctrl)
        };
        self.keys
            .sort_by_key(|(k, _)| std::cmp::Reverse(weight(k.modifiers)));
    }

    pub fn actions(&self) -> &[Action] {
        &self.actions
    }

    pub fn get(&self, id: &str) -> Option<&Action> {
        self.actions.iter().find(|a| a.id.as_str() == id)
    }

    /// Replace the plugin actions with these (when plugins are installed,
    /// enabled, disabled or removed). Cheap when nothing changed, so the
    /// app can call it every frame.
    pub fn sync_plugins(&mut self, specs: Vec<PluginAction>) {
        if specs == self.plugin_specs {
            return;
        }
        self.actions.retain(|a| a.source == Source::Builtin);
        for s in &specs {
            let (verb, label, group, hint) = match s.kind {
                PluginKind::Generator => (
                    "insert",
                    format!("Insert {}…", s.name),
                    Group::Insert,
                    String::new(),
                ),
                PluginKind::Modifier => (
                    "apply",
                    format!("Apply {} to selection…", s.name),
                    Group::Modify,
                    "Select a chain of lines and arcs, or a circle.".to_owned(),
                ),
            };
            self.actions.push(Action {
                id: ActionId(Cow::Owned(format!("plugin.{}.{verb}", s.plugin))),
                label: Cow::Owned(label),
                group,
                keywords: &["plugin"],
                hint: Cow::Owned(hint),
                keys: &[],
                scope: KeyScope::Global,
                op: Op::Plugin {
                    plugin: s.plugin.clone(),
                    kind: s.kind,
                },
                source: Source::Plugin(s.plugin.clone()),
            });
        }
        self.plugin_specs = specs;
        self.index_keys();
    }

    /// Plugin actions of one kind, in install order.
    pub fn plugin_actions(&self, kind: PluginKind) -> impl Iterator<Item = &Action> {
        self.actions
            .iter()
            .filter(move |a| matches!(&a.op, Op::Plugin { kind: k, .. } if *k == kind))
    }

    /// The action Repeat would run: the last tool or command that ran.
    pub fn repeatable(&self, canvas: &AppState) -> Option<&Action> {
        canvas
            .tools
            .last_action
            .as_deref()
            .and_then(|id| self.get(id))
    }

    /// The first key bound to an action, as menus show it.
    pub fn shortcut(&self, a: &Action) -> Option<KeyboardShortcut> {
        a.keys.first().copied()
    }

    /// Can `a` run now, and if not, why.
    pub fn enabled(&self, a: &Action, canvas: &AppState) -> Enabled {
        match &a.op {
            Op::Constrain(k) => {
                Enabled::when(canvas.can_constrain(*k), format!("Select {}", k.needs()))
            }
            Op::Dimension => Enabled::when(canvas.can_dimension(), a.hint.clone()),
            Op::Undo => Enabled::when(canvas.undo_label().is_some(), "Nothing to undo"),
            Op::Redo => Enabled::when(canvas.redo_label().is_some(), "Nothing to redo"),
            Op::Delete => Enabled::when(!canvas.is_drawing(), "Finish the shape being drawn"),
            Op::Repeat => match self.repeatable(canvas) {
                Some(last) => self.enabled(last, canvas),
                None => Enabled::No("Nothing to repeat yet".into()),
            },
            Op::SelectChain => Enabled::when(!canvas.selection.items.is_empty(), a.hint.clone()),
            Op::ExplodeRecipe => {
                Enabled::when(!canvas.selected_recipes().is_empty(), a.hint.clone())
            }
            Op::ExpandStyle { .. } => match canvas.can_expand() {
                Ok(()) => Enabled::Yes,
                Err(why) => Enabled::No(why.into()),
            },
            Op::ToggleConstruction => {
                Enabled::when(canvas.construction_toggle().is_some(), a.hint.clone())
            }
            Op::Plugin {
                kind: PluginKind::Modifier,
                ..
            } => Enabled::when(!canvas.selected_curves().is_empty(), a.hint.clone()),
            Op::Shell(Shell::UnsavedWork) => Enabled::when(
                canvas.view.unsaved_work > 0,
                "No unsaved work to bring back",
            ),
            Op::Shell(Shell::Mcp) => Enabled::when(
                !cfg!(target_arch = "wasm32"),
                "The MCP server runs in the desktop app (SPEC §16)",
            ),
            _ => Enabled::Yes,
        }
    }

    /// For a tool: is it the active one. For a toggle: is it on.
    pub fn is_on(&self, a: &Action, canvas: &AppState, settings: &Settings) -> bool {
        match &a.op {
            Op::Draw(t) => canvas.tool() == *t,
            Op::Polygon { circumscribed } => {
                canvas.tool() == Tool::Polygon
                    && canvas.tools.host.tool().polygon().map(|p| p.1) == Some(*circumscribed)
            }
            Op::Modify(m) => canvas.modify() == Some(*m),
            Op::Toggle(Flag::AutoConstrain) => settings.auto_constrain,
            Op::Toggle(Flag::MachinePreview) => canvas.machine_preview(),
            Op::Toggle(Flag::StrokeWidth) => canvas.stroke_preview(),
            Op::Toggle(Flag::ConstructionLinetype) => canvas.doc.construction_linetype,
            Op::Toggle(Flag::PanMode) => canvas.view.pan_mode,
            Op::Toggle(Flag::Display(f)) => f.get(settings.display),
            _ => false,
        }
    }

    /// The label to show now: undo and redo name the step ("Undo Add line").
    pub fn label<'a>(&self, a: &'a Action, canvas: &AppState) -> Cow<'a, str> {
        let step = match a.op {
            Op::Undo => canvas.undo_label(),
            Op::Redo => canvas.redo_label(),
            Op::Repeat => self.repeatable(canvas).map(|l| l.label.as_ref()),
            _ => None,
        };
        match step {
            Some(s) => Cow::Owned(format!("{} {s}", a.label)),
            None => Cow::Borrowed(&a.label),
        }
    }

    /// Run `a`. A disabled command explains itself in the status bar
    /// rather than doing nothing silently.
    pub fn run(&self, a: &Action, cx: &mut Cx<'_>) {
        let canvas = &mut *cx.state;
        if a.repeatable() {
            canvas.tools.last_action = Some(a.id.as_str().to_owned());
        }
        match &a.op {
            Op::Repeat => {
                if let Some(last) = self.repeatable(canvas) {
                    self.run(last, cx);
                }
            }
            Op::Draw(t) => canvas.set_tool(*t),
            Op::Polygon { circumscribed } => canvas.set_polygon_tool(*circumscribed),
            Op::Modify(m) => canvas.set_modify(*m),
            Op::Constrain(k) => canvas.constrain(*k),
            Op::Dimension => canvas.start_dimension(cx.settings.units),
            Op::Undo => {
                canvas.undo();
            }
            Op::Redo => {
                canvas.redo();
            }
            Op::SelectAll => canvas.select_all(),
            Op::SelectChain => canvas.select_chains(),
            Op::SelectLayer => canvas.select_layer(),
            Op::SelectRegions { layer } => {
                canvas.select_regions(*layer);
            }
            Op::ExplodeRecipe => canvas.explode_selected_recipes(),
            Op::ExpandStyle { centrelines } => {
                canvas.expand_selection(cx.settings.expand_tol, *centrelines);
            }
            Op::Deselect => canvas.clear_selection(),
            // In the Width tool Delete removes the focused width point and
            // never the curves under it (#426).
            Op::Delete if canvas.modify() == Some(Modify::Width) => {
                canvas.width_delete_focus();
            }
            Op::Delete => {
                if self.enabled(a, canvas).yes() {
                    canvas.delete_selection();
                }
            }
            Op::ToggleConstruction => match canvas.construction_toggle() {
                Some(cmd) => {
                    canvas.apply_reporting(&cmd);
                }
                None => canvas.doc.notice = Some(a.hint.to_string()),
            },
            Op::Fit => canvas.request_fit(),
            Op::Zoom(Zoom::In) => canvas.zoom_by(ZOOM_STEP),
            Op::Zoom(Zoom::Out) => canvas.zoom_by(1.0 / ZOOM_STEP),
            Op::Zoom(Zoom::Selection) => {
                canvas.zoom_to_selection();
            }
            Op::Shell(req) => canvas.view.shell.push(*req),
            Op::Toggle(f) => {
                let on = !self.is_on(a, canvas, cx.settings);
                match f {
                    Flag::AutoConstrain => cx.settings.auto_constrain = on,
                    Flag::MachinePreview => canvas.set_machine_preview(on),
                    Flag::StrokeWidth => canvas.set_stroke_preview(on),
                    Flag::ConstructionLinetype => canvas.doc.construction_linetype = on,
                    Flag::PanMode => canvas.view.pan_mode = on,
                    // The canvas picks the change up next frame.
                    Flag::Display(f) => *f.of(&mut cx.settings.display) = on,
                }
            }
            Op::Plugin { plugin, kind } => {
                if let Some(p) = cx.plugins.as_deref_mut() {
                    p.run_action(plugin, *kind, canvas);
                }
            }
        }
    }

    /// Run the action whose key was pressed this frame, if any. One loop
    /// over the key map (design §7.1). A focused text field gets keys first;
    /// canvas-scoped keys also wait for the pointer to be over the canvas
    /// and for the canvas to have no typed value or dimension editor open.
    pub fn dispatch_keys(&self, ctx: &egui::Context, cx: &mut Cx<'_>, over_canvas: bool) {
        // A marking menu opened from the keyboard has the keys (#722).
        if cx.state.marking().is_some_and(|(m, _)| m.keys) {
            return;
        }
        // A text box keeps the keys, except the way to the Objects list
        // (#842), which no text box uses: a number box that Tab landed on
        // is one too.
        let typing = ctx.text_edit_focused();
        // A button, tab or pane that has the focus leaves the chords and the
        // function keys to us (Ctrl+F6 moves on from it, #642), but keeps the
        // plain keys: Space and Enter press it, the arrows move in it.
        let on_a_control = on_a_control(ctx, cx.state.view.canvas_id);
        // With the canvas focused (Ctrl+F6 or a click) its keys work wherever
        // the pointer is: a keyboard-only user has no pointer on it.
        let canvas_free = (over_canvas || canvas_focused(ctx, cx.state.view.canvas_id))
            && cx.state.accepts_keys();
        // With the keyboard on nothing and no list or message open, the
        // person is at the drawing too (#847): at the start, or after Esc.
        // For the letters only; Delete still wants the drawing (#842). The
        // Browser takes no letters either, so from there they pass (#854).
        let pass = crate::dialog::pass_nr(ctx);
        let browser =
            cx.state.view.browser_focus.is_some_and(|p| p + 1 >= pass) && !ctx.text_edit_focused();
        let nowhere = (ctx.memory(|m| m.focused()).is_none() || browser)
            && !egui::Popup::is_any_open(ctx)
            && !crate::dialog::modal_open(ctx)
            && cx.state.accepts_keys();
        let select_mode = cx.state.tool() == Tool::Select && cx.state.modify().is_none();
        // Delete also belongs to the Objects list while it is the thing in
        // use (#842): it deletes the selection, as on the canvas.
        let from_list =
            cx.state.view.list_delete.is_some_and(|p| p + 1 >= pass) && cx.state.accepts_keys();
        for &(sc, i) in &self.keys {
            let a = &self.actions[i];
            let name = sc.logical_key.name();
            let letter = name.len() == 1 && name.bytes().all(|b| b.is_ascii_alphabetic());
            let free = canvas_free || (letter && nowhere);
            let live = match a.scope {
                KeyScope::Global => true,
                KeyScope::Canvas => free,
                KeyScope::CanvasSelect => free && select_mode,
            };
            let reaches = !on_a_control
                || (letter && nowhere && browser)
                || sc.modifiers.command
                || sc.modifiers.ctrl
                || matches!(
                    sc.logical_key,
                    Key::F1
                        | Key::F2
                        | Key::F3
                        | Key::F4
                        | Key::F5
                        | Key::F6
                        | Key::F7
                        | Key::F8
                        | Key::F9
                        | Key::F10
                        | Key::F11
                        | Key::F12
                );
            let listed = from_list && matches!(a.op, Op::Delete);
            let wanted = !typing || matches!(a.op, Op::Shell(Shell::GoToObjects));
            if wanted && (live && reaches || listed) && pressed(ctx, sc) {
                // The window it opens takes the keyboard, so the ring says
                // where, whatever was used last (#854).
                if matches!(a.op, Op::Shell(Shell::Export)) {
                    crate::theme::key_used(ctx);
                }
                self.run(a, cx);
                return;
            }
        }
    }
}

/// Is the keyboard on a button, tab, pane or text box? The drawing area
/// does not count: it has the focus after every click (since #780), and the
/// plain-key shortcuts (Delete, tool letters) must still reach it. It keeps
/// only the keys it owns, which no action binds (see the test below).
pub fn on_a_control(ctx: &egui::Context, canvas: Option<egui::Id>) -> bool {
    ctx.egui_wants_keyboard_input() && !canvas_focused(ctx, canvas)
}

fn canvas_focused(ctx: &egui::Context, canvas: Option<egui::Id>) -> bool {
    canvas.is_some_and(|id| ctx.memory(|m| m.has_focus(id)))
}

/// Plain keys match with Shift but not Command or Alt held, as the
/// single-letter keys always have; chords are consumed so egui widgets
/// don't see them too. What was held is what came with the key press, not
/// what is held now: a quick Ctrl+O has let Ctrl go by the time it is read
/// (#934).
fn pressed(ctx: &egui::Context, sc: KeyboardShortcut) -> bool {
    ctx.input_mut(|i| {
        if sc.modifiers == Modifiers::NONE {
            i.events.iter().any(|e| {
                matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. }
                    if *key == sc.logical_key
                        && !(modifiers.command || modifiers.ctrl || modifiers.alt))
            })
        } else {
            i.consume_shortcut(&sc)
        }
    })
}

/// A shortcut as menus and the shortcuts pane show it. Punctuation reads
/// as itself ("?", not egui's "Questionmark"); egui's arrow symbols are not
/// in the bundled fonts, so other keys keep their names.
pub fn key_text(ctx: &egui::Context, sc: &KeyboardShortcut) -> String {
    let full = ctx.format_shortcut(sc);
    let sym = sc.logical_key.symbol_or_name();
    if sym.chars().all(|c| c.is_ascii_punctuation())
        && let Some(mods) = full.strip_suffix(sc.logical_key.name())
    {
        return format!("{mods}{sym}");
    }
    full
}

/// How a laid-out list is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// A drop-down menu: tools as selectable rows, commands as buttons with
    /// their key, toggles as checkboxes. Closes the menu on use.
    Menu,
    /// The same rows in a pane (the sketch palette): nothing to close.
    Pane,
}

/// Draw `items` from the registry. Returns true when an action ran.
pub fn show(
    ui: &mut egui::Ui,
    reg: &Registry,
    cx: &mut Cx<'_>,
    items: &[Item],
    style: Style,
) -> bool {
    show_into(ui, reg, cx, items, style, &mut Vec::new())
}

/// [`show`], also handing back the drawn actions' responses in order, for a
/// menu that moves the focus itself (#722).
pub fn show_into(
    ui: &mut egui::Ui,
    reg: &Registry,
    cx: &mut Cx<'_>,
    items: &[Item],
    style: Style,
    out: &mut Vec<egui::Response>,
) -> bool {
    let mut ran = false;
    for item in items {
        match item {
            Item::Separator => {
                ui.separator();
            }
            Item::Action(id) => {
                if let Some(a) = reg.get(id) {
                    let (clicked, r) = show_one(ui, reg, cx, a, style);
                    ran |= clicked;
                    out.push(r);
                }
            }
        }
    }
    ran
}

/// Draw one action; runs it on click. Returns whether it ran, and its
/// response.
pub fn show_one(
    ui: &mut egui::Ui,
    reg: &Registry,
    cx: &mut Cx<'_>,
    a: &Action,
    style: Style,
) -> (bool, egui::Response) {
    let key = reg.shortcut(a).map(|k| key_text(ui.ctx(), &k));
    let label = reg.label(a, cx.state);
    let (clicked, response) = match (a.op.kind(), style) {
        (ActionKind::Toggle, _) => {
            let mut on = reg.is_on(a, cx.state, cx.settings);
            let r = crate::theme::checkbox(ui, &mut on, label.as_ref());
            let r = if a.hint.is_empty() {
                r
            } else {
                r.on_hover_text(a.hint.as_ref())
            };
            (r.changed(), r)
        }
        (ActionKind::Tool, _) => {
            let text = match &key {
                Some(k) => format!("{label}  ({k})"),
                None => label.into_owned(),
            };
            let r = ui.selectable_label(reg.is_on(a, cx.state, cx.settings), text);
            (r.clicked(), r)
        }
        (ActionKind::Command, _) => {
            let enabled = reg.enabled(a, cx.state);
            let mut b = egui::Button::new(label.as_ref());
            if let Some(k) = &key {
                b = b.shortcut_text(k.as_str());
            }
            let r = ui.add_enabled(enabled.yes(), b);
            let r = match &enabled {
                Enabled::No(why) => r.on_disabled_hover_text(why.as_ref()),
                Enabled::Yes => r,
            };
            (r.clicked(), r)
        }
    };
    if clicked {
        reg.run(a, cx);
        if style == Style::Menu {
            ui.close();
        }
    }
    (clicked, response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Cleared as _;
    use std::collections::BTreeSet;

    /// #642: the focused canvas owns the arrows, + = -, [ ], Enter and Esc
    /// as plain keys; no action may also bind one (the a12 run suspected a
    /// clash with "=": there is none, and this keeps it so). Chords with
    /// Ctrl/Cmd (zoom, Ctrl+], Ctrl+F6) are not plain keys.
    #[test]
    fn no_action_binds_a_plain_key_the_canvas_owns() {
        let r = Registry::default();
        let owned = [
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::ArrowUp,
            Key::ArrowDown,
            Key::Plus,
            Key::Equals,
            Key::Minus,
            Key::OpenBracket,
            Key::CloseBracket,
            Key::Enter,
            Key::Escape,
        ];
        for &(sc, i) in &r.keys {
            let plain = !sc.modifiers.command && !sc.modifiers.ctrl && !sc.modifiers.alt;
            assert!(
                !(plain && owned.contains(&sc.logical_key)),
                "{:?} binds a canvas key",
                r.actions[i].id
            );
        }
    }

    /// #934: Ctrl+O let go within one frame is not a plain O, which would
    /// start Offset.
    #[test]
    fn a_plain_key_goes_by_the_modifiers_it_was_pressed_with() {
        let plain = key(Key::O);
        for (with, is_plain) in [
            (Modifiers::NONE, true),
            (Modifiers::SHIFT, true),
            (Modifiers::COMMAND, false),
            (Modifiers::CTRL, false),
            (Modifiers::ALT, false),
        ] {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                // Nothing is held any more when the frame is read.
                events: vec![egui::Event::Key {
                    key: Key::O,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: with,
                }],
                ..Default::default()
            };
            let mut hit = false;
            let _ = ctx
                .run_ui(input, |ui| hit = pressed(ui.ctx(), plain))
                .cleared();
            assert_eq!(hit, is_plain, "{with:?}");
        }
    }

    #[test]
    fn ids_are_unique_and_namespaced() {
        let r = Registry::default();
        let mut seen = BTreeSet::new();
        for a in r.actions() {
            assert!(seen.insert(a.id.as_str()), "duplicate id {}", a.id.as_str());
            let ns = a.id.as_str().split('.').next().unwrap_or_default();
            assert!(
                [
                    "select",
                    "sketch",
                    "modify",
                    "constrain",
                    "edit",
                    "view",
                    "output",
                    "util",
                    "file",
                    "inspect",
                    "insert"
                ]
                .contains(&ns),
                "{}",
                a.id.as_str()
            );
        }
    }

    #[test]
    fn no_two_actions_share_a_key() {
        let r = Registry::default();
        let mut seen = BTreeSet::new();
        for (k, _) in &r.keys {
            assert!(seen.insert(format!("{k:?}")), "key bound twice: {k:?}");
        }
    }

    /// #389: CREATE lists Fusion's three polygon tools; each sets the
    /// polygon's kind, shows as the active one, and keeps the side count.
    #[test]
    fn the_polygon_kinds_are_their_own_tools() {
        let r = Registry::default();
        let mut state = AppState::default();
        let mut settings = Settings::default();
        let mut run = |id: &str, state: &mut AppState| {
            let Some(a) = r.get(id) else {
                panic!("no {id}");
            };
            r.run(
                a,
                &mut Cx {
                    state,
                    settings: &mut settings,
                    plugins: None,
                },
            );
        };
        run("sketch.polygon_circumscribed", &mut state);
        assert_eq!(state.tool(), Tool::Polygon);
        assert_eq!(state.tools.host.tool().polygon().map(|p| p.1), Some(true));
        assert_eq!(
            state.tools.host.tool().id().as_str(),
            "sketch.polygon_circumscribed"
        );
        state.tools.host.tool_mut().set_polygon_options(8, true);
        run("sketch.polygon", &mut state);
        assert_eq!(state.tools.host.tool().polygon(), Some((8, false)));
        let settings = Settings::default();
        let on = |id: &str| r.get(id).is_some_and(|a| r.is_on(a, &state, &settings));
        assert!(on("sketch.polygon") && !on("sketch.polygon_circumscribed"));
        assert_eq!(
            r.get("sketch.polygon").map(|a| a.label.as_ref()),
            Some("Inscribed Polygon")
        );
    }

    #[test]
    fn constraints_have_no_keys() {
        // Owner decision (design §2, §5): symbols only.
        for a in BUILTIN {
            if let Op::Constrain(_) = a.op {
                assert!(a.keys.is_empty(), "{} has a key", a.id.as_str());
                assert!(
                    crate::views::icons::has_icon(a.id.as_str()),
                    "{} has no symbol",
                    a.id.as_str()
                );
            }
        }
    }

    #[test]
    fn the_design_shortcut_map_holds_for_existing_actions() {
        let r = Registry::default();
        let bound = |id: &str| r.get(id).and_then(|a| r.shortcut(a)).map(|k| k.logical_key);
        for (id, k) in [
            ("sketch.line", Key::L),
            ("sketch.rect_2pt", Key::R),
            ("sketch.circle_centre", Key::C),
            ("sketch.arc_3pt", Key::A),
            ("constrain.dimension", Key::D),
            ("modify.trim", Key::T),
            ("modify.offset", Key::O),
            ("modify.move", Key::M),
            ("sketch.point", Key::P),
            ("sketch.polygon", Key::G),
            ("sketch.slot", Key::U),
            ("sketch.pen", Key::N),
            ("edit.delete", Key::Delete),
            ("modify.construction", Key::X),
            ("output.export", Key::E),
            ("view.tool_search", Key::S),
        ] {
            assert_eq!(bound(id), Some(k), "{id}");
        }
        // S is tool search (#299), Select is Esc.
        assert_eq!(bound("select.select"), None);
    }

    #[test]
    fn preferences_is_last_in_the_edit_menu() {
        // #640: Edit > Preferences… after a separator, keeping Ctrl+,.
        assert!(matches!(
            EDIT_MENU,
            [.., Item::Separator, Item::Action("util.preferences")]
        ));
        let r = Registry::default();
        assert!(matches!(
            r.get("util.preferences"),
            Some(a) if matches!(a.op, Op::Shell(Shell::Preferences)) && a.keys == [cmd(Key::Comma)]
        ));
    }

    #[test]
    fn every_layout_names_a_registered_action() {
        let r = Registry::default();
        for list in [
            marking_list(true),
            marking_list(false),
            &MARKING_RING.map(Item::Action),
            EDIT_MENU,
            VIEW_MENU,
            LAYOUT_MENU,
        ] {
            for item in list {
                if let Item::Action(id) = item {
                    assert!(r.get(id).is_some(), "{id} is not registered");
                }
            }
        }
        // Every drawing tool and every constraint is reachable.
        for t in Tool::DRAWING {
            let reached = |a: &Action| match a.op {
                Op::Draw(d) => d == t,
                // The centre polygon is reached by its two kinds (#389).
                Op::Polygon { .. } => t == Tool::Polygon,
                _ => false,
            };
            assert!(r.actions().iter().any(reached), "{t:?}");
        }
        for k in Kind::ALL {
            assert!(
                r.actions().iter().any(|a| a.op == Op::Constrain(k)),
                "{k:?}"
            );
        }
        for m in Modify::ALL {
            assert!(r.actions().iter().any(|a| a.op == Op::Modify(m)), "{m:?}");
        }
    }

    #[test]
    fn enabled_predicates_follow_the_selection_and_history() {
        let r = Registry::default();
        let c = AppState::default();
        let get = |id| r.get(id).map(|a| r.enabled(a, &c));
        // Nothing selected: constraints say what they need.
        assert_eq!(
            get("constrain.parallel"),
            Some(Enabled::No("Select two lines".into()))
        );
        assert!(matches!(get("constrain.dimension"), Some(Enabled::No(_))));
        // A fresh document has no history.
        assert!(matches!(get("edit.undo"), Some(Enabled::No(_))));
        assert_eq!(get("sketch.line"), Some(Enabled::Yes));
        assert_eq!(get("edit.delete"), Some(Enabled::Yes));
    }

    #[test]
    fn plugin_actions_come_and_go_with_their_plugins() {
        let mut r = Registry::default();
        let n = r.actions().len();
        let gear = PluginAction {
            plugin: "gear".into(),
            name: "Spur gear".into(),
            kind: PluginKind::Generator,
        };
        let dog = PluginAction {
            plugin: "dogbone".into(),
            name: "Dogbone".into(),
            kind: PluginKind::Modifier,
        };
        r.sync_plugins(vec![gear.clone(), dog]);
        assert_eq!(r.actions().len(), n + 2);
        let g = r.get("plugin.gear.insert");
        assert!(g.is_some_and(|a| a.group == Group::Insert && a.label == "Insert Spur gear…"));
        let d = r.get("plugin.dogbone.apply");
        assert!(d.is_some_and(|a| a.group == Group::Modify));
        // A modifier needs a selection.
        let c = AppState::default();
        assert!(d.is_some_and(|a| !r.enabled(a, &c).yes()));
        // Removing one drops its action.
        r.sync_plugins(vec![gear]);
        assert!(r.get("plugin.dogbone.apply").is_none());
        assert_eq!(r.plugin_actions(PluginKind::Generator).count(), 1);
        r.sync_plugins(Vec::new());
        assert_eq!(r.actions().len(), n);
    }

    #[test]
    fn toggles_flip_their_setting() {
        let r = Registry::default();
        let mut canvas = AppState::default();
        let mut settings = Settings::default();
        let before = settings.auto_constrain;
        let mut cx = Cx {
            state: &mut canvas,
            settings: &mut settings,
            plugins: None,
        };
        if let Some(a) = r.get("constrain.auto") {
            r.run(a, &mut cx);
        }
        if let Some(a) = r.get("view.stroke_width") {
            r.run(a, &mut cx);
        }
        assert!(canvas.stroke_preview());
        assert_eq!(settings.auto_constrain, !before);
    }

    /// Shell actions only queue a request; the shell owns the dock (#327).
    #[test]
    fn shell_actions_queue_a_request() {
        let r = Registry::default();
        let mut canvas = AppState::default();
        let mut settings = Settings::default();
        let mut cx = Cx {
            state: &mut canvas,
            settings: &mut settings,
            plugins: None,
        };
        for id in ["view.reset_layout", "view.shortcuts"] {
            if let Some(a) = r.get(id) {
                r.run(a, &mut cx);
            }
        }
        assert_eq!(
            canvas.view.shell,
            vec![Shell::ResetLayout, Shell::ToggleShortcuts]
        );
    }

    /// Repeat (marking menu N slot) runs the last tool or command; undo,
    /// selection and view actions don't count as one.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn repeat_runs_the_last_tool_again() {
        let r = Registry::default();
        let mut canvas = AppState::default();
        let mut settings = Settings::default();
        let repeat = r.get("edit.repeat").unwrap();
        assert!(!r.enabled(repeat, &canvas).yes(), "nothing to repeat yet");
        let mut cx = Cx {
            state: &mut canvas,
            settings: &mut settings,
            plugins: None,
        };
        r.run(r.get("modify.trim").unwrap(), &mut cx);
        r.run(r.get("select.select").unwrap(), &mut cx);
        r.run(r.get("view.fit").unwrap(), &mut cx);
        assert_eq!(cx.state.modify(), None);
        assert_eq!(r.label(repeat, cx.state), "Repeat Trim");
        r.run(repeat, &mut cx);
        assert_eq!(cx.state.modify(), Some(Modify::Trim));
    }

    #[test]
    fn chords_are_tried_before_their_unshifted_form() {
        let r = Registry::default();
        let pos = |id: &str| {
            r.keys
                .iter()
                .position(|(_, i)| r.actions[*i].id.as_str() == id)
                .unwrap_or(usize::MAX)
        };
        assert!(pos("edit.redo") < pos("edit.undo"));
    }

    /// #528: Expand to geometry (Ctrl+Shift+E) takes a Bézier with a width
    /// profile: the action is enabled, the outline replaces the curve, and
    /// one undo brings it back.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn expand_to_geometry_takes_a_bezier() {
        use locus_doc::{Command, Document, Editor, Geom, Style, StylePatch};
        use locus_geom::Vec2;
        let mut ed = Editor::new(Document::new());
        let layer = Document::default_layer();
        let pt = |ed: &mut Editor, x: f64, y: f64| {
            ed.apply(&Command::AddEntity {
                layer,
                construction: false,
                geom: Geom::Point {
                    pos: Vec2::new(x, y),
                },
                style: Style::default(),
            })
            .unwrap();
            ed.document()
                .entities()
                .iter()
                .map(|(i, _)| i)
                .max()
                .unwrap()
        };
        let (a, b, c, d) = (
            pt(&mut ed, 0.0, 0.0),
            pt(&mut ed, 10.0, 20.0),
            pt(&mut ed, 30.0, -20.0),
            pt(&mut ed, 40.0, 0.0),
        );
        ed.apply(&Command::AddEntity {
            layer,
            construction: false,
            geom: Geom::Bezier {
                start: a,
                start_ctrl: b,
                end_ctrl: c,
                end: d,
            },
            style: Style {
                width: 2.0,
                ..Style::default()
            },
        })
        .unwrap();
        let bez = ed
            .document()
            .entities()
            .iter()
            .map(|(i, _)| i)
            .max()
            .unwrap();
        ed.apply(&Command::SetStyle {
            entities: vec![bez],
            patch: StylePatch {
                profile: Some(Some(locus_stroke::ProfilePreset::TaperBoth.profile(0))),
                ..StylePatch::default()
            },
        })
        .unwrap();
        let mut app = crate::state::AppState::default();
        app.load(ed.into_document());
        app.select_entities(&[bez]);
        let r = Registry::default();
        let act = r.get("modify.expand_style").unwrap();
        let key = r.shortcut(act).unwrap();
        assert_eq!(key.logical_key, Key::E);
        assert!(key.modifiers.ctrl || key.modifiers.command);
        assert!(key.modifiers.shift);
        assert!(r.enabled(act, &app).yes(), "enabled on a Bézier");
        let before = app.document().entities().len();
        assert_eq!(app.can_expand(), Ok(()));
        app.clear_selection();
        assert!(app.can_expand().is_err(), "a reason with nothing selected");
        assert!(!r.enabled(act, &app).yes());
        app.select_entities(&[bez]);
        app.expand_selection(locus_doc::expand::DEFAULT_EXPAND_TOL, false);
        assert!(app.document().entity(bez).is_none(), "expanded");
        let outline = app
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| !matches!(e.geom, Geom::Point { .. }))
            .count();
        assert!(outline >= 2, "the outline replaces it: {outline} curves");
        app.undo();
        assert!(app.document().entity(bez).is_some(), "one undo step");
        assert_eq!(app.document().entities().len(), before);
    }
}
