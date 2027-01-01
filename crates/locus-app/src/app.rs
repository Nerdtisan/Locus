// SPDX-License-Identifier: AGPL-3.0-or-later
//! App shell (#65, SPEC §12.1): egui_dock layout with the canvas in the
//! centre, properties and constraints panels, a menu bar and a status bar.
//!
//! The shell never mutates a document directly; once `locus-doc` lands every
//! edit goes through its command API (SPEC §11).

use crate::actions::{self, Cx, Registry, Shell, Style};
use crate::file_io::FileIo;
use crate::layout::{self, Tab, default_layout};
use crate::settings::{Settings, Theme, Units};
use crate::state::AppState;
use crate::toolbar::{self, Toolbar};
use crate::views::browser::BrowserView;
use crate::views::parameters::ParametersView;
use crate::views::shortcuts::ShortcutsView;
use crate::views::tool_search::ToolSearch;
use egui_dock::{DockArea, DockState, TabViewer};
use locus_geom::Vec2;

/// What the status bar shows, refreshed by the canvas each frame.
#[derive(Debug, Default)]
pub struct Status {
    pub cursor: Option<Vec2>,
    pub extent_mm: f64,
    /// Minor grid step, already formatted ("10 mm").
    pub grid: String,
    /// Smoothed CPU time per frame in ms (the 5 000-entity smoothness check, #66).
    pub frame_ms: f32,
}

/// The registry's view of the app, borrowing the fields actions act on
/// (disjoint from `registry`, so both can be used at once).
macro_rules! cx {
    ($app:expr) => {
        Cx {
            state: &mut $app.state,
            settings: &mut $app.settings,
            plugins: Some(&mut $app.plugins),
        }
    };
}

/// Per-pane widget state, kept across frames; never part of the document.
#[derive(Default)]
struct Panes {
    browser: BrowserView,
    parameters: ParametersView,
    shortcuts: ShortcutsView,
    machine: crate::views::machine_panel::MachinePanel,
    history: crate::views::history::HistoryView,
    brushes: crate::views::brushes::BrushesView,
    colours: crate::views::colours::ColoursView,
}

/// A pane in its own OS window (#285, design §2.2). The builder keeps the
/// geometry it opened with: feeding the live geometry back each frame would
/// make egui move the window every frame.
struct PaneWindow {
    saved: layout::Window,
    open_pos: [f32; 2],
    open_size: [f32; 2],
}

/// The OS window an undocked pane is in.
fn pane_window(tab: Tab) -> egui::ViewportId {
    egui::ViewportId::from_hash_of(("locus-pane", tab))
}

impl PaneWindow {
    fn new(saved: layout::Window) -> Self {
        Self {
            open_pos: saved.pos,
            open_size: saved.size,
            saved,
        }
    }
}

pub struct App {
    dock: DockState<Tab>,
    /// Panes undocked into their own windows (#285).
    windows: Vec<PaneWindow>,
    /// A dock tab being dragged, and where the pointer last was (#285).
    tab_drag: Option<(Tab, Option<egui::Pos2>)>,
    /// Where each pane last was docked (#854).
    places: Vec<crate::pane_places::Place>,
    /// Panes just put back or dragged, to be sized once laid out.
    resize: Vec<crate::pane_places::Resize>,
    /// Where the last tab drag ended, for placing its window.
    last_drop: Option<egui::Pos2>,
    /// Every command the UI offers (#294, design §7.1).
    registry: Registry,
    /// The ribbon's pinned actions (#299, design §2.3).
    toolbar: Toolbar,
    /// Keeps `toolbar` and the library in step (#571).
    pins: toolbar::PinSync,
    /// Tool search, S (#324, design §6.1).
    search: ToolSearch,
    settings: Settings,
    /// The user library's file (#571): read at start and on focus, written
    /// when the library changes.
    library: crate::library_store::LibraryState,
    /// The folder the user chose for it, if any (#571).
    #[cfg(not(target_arch = "wasm32"))]
    library_folder: crate::library_folder::LibraryFolder,
    /// A window of Locus had focus last frame (re-read the library on regaining it).
    focused: bool,
    /// Locus got the focus back: look at the library again next frame.
    recheck: bool,
    /// The drawing had the keyboard at the end of last frame (#977).
    drawing_had_keys: bool,
    /// Keys pressed after a click in the same frame, held for the next one,
    /// when the click has been acted on (#977).
    held_keys: Vec<egui::Event>,
    /// The one mutable state (design §7.3).
    state: AppState,
    /// The panes' transient widget state (design §7.3).
    panes: Panes,
    /// Machine preview as last seen, to tell the toggle from the pane (#443).
    machine_seen: bool,
    /// The main window was maximized when Locus last closed: maximize it
    /// once it is on screen (#458, see [`main_window`]).
    #[cfg(not(target_arch = "wasm32"))]
    restore_maximized: bool,
    /// Is the main window maximized now (kept for `save`).
    #[cfg(not(target_arch = "wasm32"))]
    maximized: bool,
    status: Status,
    files: FileIo,
    #[cfg(not(target_arch = "wasm32"))]
    plugins: crate::plugins::Plugins,
    #[cfg(target_arch = "wasm32")]
    plugins: crate::web_plugins::WebPlugins,
    #[cfg(not(target_arch = "wasm32"))]
    mcp: crate::mcp::Mcp,
    preferences: crate::views::preferences::Preferences,
    /// Export library…, Import library… and Undo import (#571).
    library_io: crate::views::library_io::LibraryIo,
}

/// The top bar's picker adds this to its text: padding and the arrow (#913).
const PICKER_EXTRA: f32 = 30.0;
/// The least a name in the top bar is cut down to.
const SHORTEST: f32 = 36.0;

fn text_width(ui: &egui::Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    ui.painter()
        .layout_no_wrap(text.to_owned(), font, ui.visuals().text_color())
        .size()
        .x
}

const GITHUB: &str = "https://github.com/Nerdtisan/Locus";

/// Help's link to the project. egui can't open links in the desktop build,
/// so it is opened here.
#[cfg(not(target_arch = "wasm32"))]
fn github_link(ui: &mut egui::Ui, open: impl FnOnce(&str)) {
    if ui.link("Locus on GitHub").clicked() {
        open(GITHUB);
    }
}

impl App {
    /// Whether plain keys are held back from the shortcuts right now (tests).
    #[cfg(test)]
    fn plain_keys_blocked(&self, ctx: &egui::Context) -> bool {
        crate::actions::on_a_control(ctx, self.state.view.canvas_id)
    }

    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::fonts::install(&cc.egui_ctx);
        crate::theme::install(&cc.egui_ctx);
        cc.egui_ctx.add_plugin(crate::dialog::HeldInput);
        cc.egui_ctx.add_plugin(crate::dialog::LeaveBox::default());
        let mut settings = Settings::load(cc.storage);
        let registry = Registry::default();
        // Gradients, brushes, machine profiles and toolbar pins live in the
        // library file (#571); the first start moves them there, keeping the
        // settings as they were.
        settings.stored_pins = Toolbar::load(
            cc.storage
                .and_then(|s| s.get_string(toolbar::TOOLBAR_KEY))
                .as_deref(),
            |id| registry.get(id).is_some(),
        )
        .to_library();
        let library = crate::library_store::LibraryState::start(
            crate::library_store::platform_store(),
            &mut settings,
            cc.storage
                .and_then(|s| s.get_string(crate::settings::SETTINGS_KEY))
                .as_deref(),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let library_folder = crate::library_folder::LibraryFolder::start(
            &settings,
            &library,
            Some(cc.egui_ctx.clone()),
        );
        cc.egui_ctx.set_theme(settings.theme.preference());
        crate::theme::set_high_contrast(
            &cc.egui_ctx,
            settings
                .contrast
                .offered()
                .high(crate::theme::system_wants_contrast()),
        );
        crate::theme::set_reduced_motion(
            &cc.egui_ctx,
            settings
                .reduce_motion
                .offered()
                .reduced(crate::theme::system_reduces_motion()),
        );
        let layout = cc.storage.map_or_else(
            || layout::load(None, None, None, None),
            |s| {
                layout::load(
                    s.get_string(layout::LAYOUT_V4_KEY).as_deref(),
                    s.get_string(layout::LAYOUT_V3_KEY).as_deref(),
                    s.get_string(layout::LAYOUT_V2_KEY).as_deref(),
                    s.get_string(layout::LAYOUT_V1_KEY).as_deref(),
                )
            },
        );
        #[allow(unused_mut)] // mutated only on desktop
        let mut app = Self {
            dock: layout.dock,
            windows: layout.windows.into_iter().map(PaneWindow::new).collect(),
            tab_drag: None,
            places: layout.places,
            resize: Vec::new(),
            last_drop: None,
            registry,
            toolbar: Toolbar::default(),
            pins: toolbar::PinSync::default(),
            search: ToolSearch::default(),
            panes: Panes::default(),
            machine_seen: false,
            #[cfg(not(target_arch = "wasm32"))]
            restore_maximized: cc
                .storage
                .and_then(|s| s.get_string(main_window::MAXIMIZED_KEY))
                .is_some_and(|v| v == "true"),
            #[cfg(not(target_arch = "wasm32"))]
            maximized: false,
            settings,
            library,
            #[cfg(not(target_arch = "wasm32"))]
            library_folder,
            focused: true,
            recheck: false,
            drawing_had_keys: false,
            held_keys: Vec::new(),
            state: {
                let mut c = AppState::untitled();
                c.install_fonts(&cc.egui_ctx);
                // Prepared off the UI thread (#932).
                c.view.preview_on_worker = true;
                c
            },
            status: Status::default(),
            files: FileIo::new(&cc.egui_ctx, cc.storage),
            #[cfg(not(target_arch = "wasm32"))]
            plugins: crate::plugins::Plugins::default(),
            #[cfg(target_arch = "wasm32")]
            plugins: crate::web_plugins::WebPlugins::new(&cc.egui_ctx),
            preferences: Default::default(),
            library_io: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            mcp: crate::mcp::Mcp::load(&cc.egui_ctx, cc.storage),
        };
        #[cfg(not(target_arch = "wasm32"))]
        app.plugins.attach(&mut app.state, &mut app.files);
        app.sync_pins();
        app.state.doc.notice = app.library.take_notice();
        // GPU blending (#565) on eframe's own device, where it can be used:
        // egui's pass is multisampled on the desktop only (#617).
        if let Some(rs) = cc.wgpu_render_state.as_ref() {
            // #925: why the graphics device fails, in the crash log.
            #[cfg(not(target_arch = "wasm32"))]
            crate::crash_log::watch_gpu(rs, crate::data_dir::dir);
            #[cfg(not(target_arch = "wasm32"))]
            let msaa = u32::from(crate::render::MSAA_SAMPLES);
            #[cfg(target_arch = "wasm32")]
            let msaa = 1;
            app.state.view.blend.gpu = crate::views::canvas::GpuBlend::probe(rs, msaa);
        }
        app.settings.gpu_unavailable = app.state.view.blend.gpu.unavailable();
        app
    }

    /// The recovery copy of unsaved work (#928), in the data folder.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_recovery(&mut self, ctx: &egui::Context) {
        if let Some(data) = crate::data_dir::dir() {
            let asked = recovery_asked(std::env::args());
            self.files
                .start_recovery(ctx, &mut self.state, &data, asked);
        }
    }

    /// Opens the first command-line argument that names a drawing file, as
    /// the OS passes one on a file-association double-click (packaging #245).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_startup_file(&mut self, args: impl Iterator<Item = String>) {
        if let Some(path) = startup_file(args) {
            self.files.open_startup_path(&mut self.state, path);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_stress(&mut self) {
        self.state.load(crate::demo::stress(5000));
    }

    /// Is `tab` showing, docked or in its own window?
    /// Machine preview is the Machine preview pane (#443): the toggle opens
    /// or closes it, and closing the pane turns the preview off.
    /// The library's export and import windows (#571), and a file picked
    /// for import.
    fn library_windows(&mut self, ctx: &egui::Context) {
        if let Some((name, text)) = self.files.take_library_file()
            && let Some(why) = self.library_io.start_import(&name, &text, &self.settings)
        {
            self.state.doc.notice = Some(why);
        }
        let (out, notice) = self.library_io.show(ctx, &mut self.settings);
        if let Some(crate::views::library_io::Out::Write { name, text }) = out {
            self.files.export_library(&name, &text);
        }
        if let Some(n) = notice {
            self.state.doc.notice = Some(n);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.library_folder
            .show(ctx, &self.settings, &mut self.library);
    }

    /// Preferences ▸ Library's folder buttons (#571).
    #[cfg(not(target_arch = "wasm32"))]
    fn library_place(&mut self, ask: crate::views::preferences::Ask) {
        use crate::views::preferences::Ask;
        match ask {
            Ask::ShowLibrary => {
                if let Some(file) = self.library_folder.file()
                    && let Err(why) = crate::library_folder::reveal(&file)
                {
                    self.state.doc.notice = Some(why);
                }
            }
            Ask::ChangeLibraryFolder => {
                if let Some(dir) = crate::owner::file_dialog()
                    .set_title("A folder for the library")
                    .pick_folder()
                {
                    self.library_folder
                        .choose(dir, &mut self.settings, &mut self.library);
                }
            }
            Ask::OwnLibraryFolder => self
                .library_folder
                .own(&mut self.settings, &mut self.library),
            Ask::RetryLibrary => self.library_folder.refresh(&self.settings, &self.library),
            _ => {}
        }
    }

    /// One entry of the View menu's list of panes. A pane that has an action
    /// of its own is listed here only, with that action's key and tooltip
    /// (#1053).
    fn pane_tick(&mut self, ui: &mut egui::Ui, tab: Tab) {
        let action = pane_action(tab).and_then(|id| self.registry.get(id));
        let label = match action.and_then(|a| self.registry.shortcut(a)) {
            Some(k) => format!("{}  ({})", tab.title(), actions::key_text(ui.ctx(), &k)),
            None => tab.title().to_owned(),
        };
        let mut shown = self.is_shown(tab);
        let mut entry = crate::theme::checkbox(ui, &mut shown, label);
        if let Some(a) = action {
            entry = entry.on_hover_text(a.hint.as_ref());
        }
        if entry.changed() {
            self.toggle_tab(tab);
        }
    }

    fn sync_machine_pane(&mut self) {
        let shown = self.is_shown(Tab::MachinePreview);
        let on = self.state.machine_preview();
        if on != self.machine_seen {
            // The action changed the flag: follow it with the pane.
            if on != shown {
                self.toggle_tab(Tab::MachinePreview);
            }
        } else if shown != on {
            // The pane was opened or closed from the dock or View ▸ Panes.
            self.state.set_machine_preview(shown);
        }
        self.machine_seen = self.state.machine_preview();
    }

    /// Is the tab (the Sketch palette, the Inspector) on show? A floating one is; a docked one
    /// only when its tab is the open one in its pane and the pane isn't
    /// collapsed. Otherwise the options bar carries the tool options, so
    /// they show somewhere whatever the layout is. (A short palette
    /// scrolls: its body is a scroll area, and the options come right
    /// after the Linetype row.)
    fn tab_on_show(&self, tab: Tab) -> bool {
        if self.windows.iter().any(|w| w.saved.tab == tab) {
            return true;
        }
        let Some(path) = self.dock.find_tab(&tab) else {
            return false;
        };
        let Ok(leaf) = self.dock.leaf(path.node_path()) else {
            return false;
        };
        leaf.active == path.tab && !leaf.collapsed
    }

    fn is_shown(&self, tab: Tab) -> bool {
        self.dock.find_tab(&tab).is_some() || self.windows.iter().any(|w| w.saved.tab == tab)
    }

    /// Show or hide a pane. A hidden pane comes back docked at its home
    /// (design §5.1: Shortcuts under the Inspector).
    fn toggle_tab(&mut self, tab: Tab) {
        if let Some(loc) = self.dock.find_tab(&tab) {
            self.dock.remove_tab(loc);
        } else if let Some(i) = self.windows.iter().position(|w| w.saved.tab == tab) {
            self.windows.remove(i);
        } else {
            self.redock(tab);
        }
    }

    /// Put a pane back in the dock, where it was if it can be (#854).
    fn redock(&mut self, tab: Tab) {
        self.resize
            .extend(layout::redock(&mut self.dock, tab, &self.places));
    }

    /// Move a docked pane into its own window at `pos` (desktop points).
    fn undock(&mut self, tab: Tab, pos: egui::Pos2, size: egui::Vec2) {
        if tab == Tab::Canvas || self.windows.iter().any(|w| w.saved.tab == tab) {
            return;
        }
        if let Some(loc) = self.dock.find_tab(&tab) {
            self.dock.remove_tab(loc);
        }
        self.windows.push(PaneWindow::new(layout::Window {
            tab,
            pos: [pos.x, pos.y],
            size: [size.x.max(240.0), size.y.max(200.0)],
            monitor: None,
        }));
    }

    /// Draw each pane window (#285): an OS window on the desktop; on the
    /// web, which has one window, an in-page window. Closing it, or Dock,
    /// puts the pane back in the dock.
    fn pane_windows(&mut self, ctx: &egui::Context) {
        let mut windows = std::mem::take(&mut self.windows);
        let mut back = Vec::new();
        // eframe embeds viewports where it can't open windows (the web).
        // Its embedded windows ignore the position, so draw our own there.
        let embedded = ctx.embed_viewports();
        let main = crate::views::brushes::OnDesktop::of(ctx);
        for (i, w) in windows.iter_mut().enumerate() {
            let mut tab = w.saved.tab;
            let mut viewer = Viewer {
                registry: &self.registry,
                state: &mut self.state,
                panes: &mut self.panes,
                settings: &mut self.settings,
                status: &mut self.status,
                doc_name: self.files.doc_name(),
                plugins: &mut self.plugins,
                undock: Vec::new(),
                dragged: None,
            };
            let pos = egui::pos2(w.open_pos[0], w.open_pos[1]);
            let size = egui::vec2(w.open_size[0], w.open_size[1]);
            let dock_it = if embedded {
                let mut open = true;
                let mut dock_it = false;
                let shown = egui::Window::new(tab.title())
                    .id(egui::Id::unique(("locus-pane", tab)))
                    .open(&mut open)
                    .default_pos(pos)
                    .default_size(size)
                    .constrain(true)
                    .show(ctx, |ui| {
                        if ui
                            .button("Dock")
                            .on_hover_text("Put this pane back in the dock")
                            .clicked()
                        {
                            dock_it = true;
                        }
                        ui.separator();
                        egui::ScrollArea::both().show(ui, |ui| viewer.ui(ui, &mut tab));
                    });
                if let Some(r) = shown.map(|s| s.response.rect) {
                    w.saved.pos = [r.min.x, r.min.y];
                    w.saved.size = [r.width(), r.height()];
                }
                dock_it || !open
            } else {
                let id = pane_window(tab);
                // Hidden on its first frame so it appears once, in place
                // (#458).
                let hidden = crate::dialog::opening(ctx, id);
                let builder = egui::ViewportBuilder::default()
                    .with_visible(!hidden)
                    .with_title(format!("{} - Locus", tab.title()))
                    .with_position(pos)
                    .with_inner_size(size)
                    .with_min_inner_size(egui::vec2(200.0, 160.0));
                ctx.show_viewport_immediate(id, builder, |ui, _class| {
                    crate::dialog::note_focus(ui.ctx());
                    crate::dialog::come_to_front(ui.ctx(), id, hidden);
                    crate::dialog::leave_inspector_box(ui.ctx());
                    let mut dock_it = false;
                    egui::Panel::top("pane-window-bar").show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.strong(tab.title());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    dock_it = ui
                                        .button("Dock")
                                        .on_hover_text("Put this pane back in the main window")
                                        .clicked();
                                },
                            );
                        });
                    });
                    egui::CentralPanel::default_margins().show(ui, |ui| {
                        // A short dialog open in the main window blocks this one too.
                        crate::dialog::block_behind_modal(ui);
                        egui::ScrollArea::both().show(ui, |ui| viewer.ui(ui, &mut tab));
                    });
                    // The canvas has drawn already: it takes this next frame.
                    if let Some(far) =
                        main.and_then(|m| crate::views::brushes::far_brush(ui.ctx(), m))
                    {
                        viewer.state.view.far_brush = Some(far);
                        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                    }
                    ui.input(|i| {
                        let vp = i.viewport();
                        if let Some(r) = vp.outer_rect {
                            w.saved.pos = [r.min.x, r.min.y];
                        }
                        if let Some(r) = vp.inner_rect {
                            w.saved.size = [r.width(), r.height()];
                        }
                        if let Some(m) = vp.monitor_size {
                            w.saved.monitor = Some(format!("{:.0}x{:.0}", m.x, m.y));
                        }
                        dock_it || vp.close_requested()
                    })
                })
            };
            if dock_it {
                back.push(i);
            }
        }
        for i in back.into_iter().rev() {
            let w = windows.remove(i);
            self.redock(w.saved.tab);
        }
        self.windows = windows;
    }

    /// Carry out what registry actions asked of the shell this frame.
    fn shell_requests(&mut self, ctx: &egui::Context) {
        for req in std::mem::take(&mut self.state.view.shell) {
            // These open a window next pass: its keys are its own from now.
            if matches!(
                req,
                Shell::Export
                    | Shell::ExportPng
                    | Shell::Profiles
                    | Shell::PluginManager
                    | Shell::AutoTrace
                    | Shell::Mcp
                    | Shell::Preferences
                    | Shell::UnsavedWork
            ) {
                crate::dialog::window_coming(ctx);
            }
            // A file is saved, exported or inserted as it is shown (#942).
            self.state.accept_place();
            // With the edit still in its box (#1070).
            if matches!(
                req,
                Shell::New
                    | Shell::Open
                    | Shell::Save
                    | Shell::SaveAs
                    | Shell::Export
                    | Shell::ExportPng
            ) && !self.files.is_opening()
            {
                self.state.flush_held_edits();
            }
            match req {
                Shell::ToggleShortcuts => self.toggle_tab(Tab::Shortcuts),
                #[cfg(not(target_arch = "wasm32"))]
                Shell::ReportProblem => self.files.report_a_problem(crate::data_dir::dir()),
                #[cfg(target_arch = "wasm32")]
                Shell::ReportProblem => {}
                #[cfg(not(target_arch = "wasm32"))]
                Shell::UnsavedWork => self.files.show_unsaved(&mut self.state),
                #[cfg(target_arch = "wasm32")]
                Shell::UnsavedWork => {}
                Shell::ResetLayout => {
                    self.dock = default_layout();
                    self.windows.clear();
                    self.places.clear();
                    self.resize.clear();
                }
                Shell::ShowPane(tab) => {
                    if !self.is_shown(tab) {
                        self.toggle_tab(tab);
                    } else if self.windows.iter().any(|w| w.saved.tab == tab) {
                        // In its own window, maybe behind this one (#712).
                        crate::dialog::ask_front(ctx, pane_window(tab));
                    }
                }
                Shell::Export => self.files.open_export(&self.state, &self.settings),
                Shell::ExportPng => self.files.open_export_png(&self.state, &self.settings),
                Shell::Profiles => self.files.open_profiles(),
                Shell::ToggleBrushes => self.toggle_tab(Tab::Brushes),
                Shell::ToggleColours => self.toggle_tab(Tab::Colours),
                Shell::ImportBrushes => {
                    self.files
                        .begin_import_brushes(&mut self.state, &mut self.settings);
                }
                Shell::ExportBrushes => {
                    let brushes = std::mem::take(&mut self.state.view.brush_export);
                    self.files.export_brushes(&brushes);
                }
                Shell::AutoTrace => self.state.open_trace(None),
                Shell::InsertReference(kind) => {
                    self.files.begin_import_reference(&mut self.state, kind);
                }
                Shell::InsertDrawing => self.files.begin_insert_drawing(&mut self.state),
                Shell::InstallPlugin => self.plugins.open_install(),
                Shell::PluginManager => self.plugins.open_manager(),
                #[cfg(not(target_arch = "wasm32"))]
                Shell::Mcp => self.mcp.open(),
                // The registry disables it on the web (SPEC §16).
                #[cfg(target_arch = "wasm32")]
                Shell::Mcp => {}
                Shell::Preferences => self.preferences.open(),
                Shell::New => self.files.new_document(ctx, &mut self.state),
                Shell::Open => self.files.open_dialog(ctx, &mut self.state),
                Shell::Save => self.files.save_now(&self.state),
                Shell::SaveAs => self.files.save_as(&self.state),
                // At the pointer, as Fusion's shortcut box (design §6.1).
                Shell::MarkingMenu => {
                    let now = ctx.input(|i| i.time);
                    self.state
                        .open_marking_by_keys(ctx.pointer_latest_pos(), now);
                }
                Shell::GoToObjects => self.go_to_objects(ctx),
                Shell::NextPane => self.cycle_pane(ctx, true),
                Shell::PrevPane => self.cycle_pane(ctx, false),
                Shell::ToolSearch => {
                    let at = ctx
                        .pointer_latest_pos()
                        .unwrap_or_else(|| ctx.content_rect().center());
                    self.search.open(at);
                }
            }
        }
    }

    /// "Go to Objects list" (#842): the Browser comes to view wherever it
    /// is (closed, behind another tab, or in its own window). Nothing about
    /// the drawing or the tool changes.
    fn go_to_objects(&mut self, ctx: &egui::Context) {
        if !self.is_shown(Tab::Browser) {
            self.toggle_tab(Tab::Browser);
        }
        if self.windows.iter().any(|w| w.saved.tab == Tab::Browser) {
            crate::dialog::ask_front(ctx, pane_window(Tab::Browser));
        } else if let Some(path) = self.dock.find_tab(&Tab::Browser)
            && self.dock.set_active_tab(path).is_ok()
        {
            self.dock.set_focused_node_and_surface(path.node_path());
        }
        self.state.view.go_to_objects = true;
    }

    /// Ctrl+F6: the keyboard focus goes to the next (or previous) docked
    /// pane, which comes to the front if it is behind another tab (#642).
    fn cycle_pane(&mut self, ctx: &egui::Context, forward: bool) {
        let panes: Vec<_> = self.dock.iter_all_tabs().map(|(p, t)| (p, *t)).collect();
        let n = panes.len();
        if n == 0 {
            return;
        }
        let here = self
            .dock
            .focused_leaf()
            .and_then(|at| self.dock.leaf(at).ok().map(|leaf| (at, leaf.active)));
        // From the pane that has the keyboard focus; failing that, the one
        // the dock last had focused.
        let at = panes
            .iter()
            .position(|(_, t)| {
                ctx.memory(|m| {
                    m.has_focus(pane_stop_id(*t))
                        || (*t == Tab::Canvas
                            && self.state.view.canvas_id.is_some_and(|c| m.has_focus(c)))
                })
            })
            .or_else(|| {
                here.and_then(|(node, tab)| {
                    panes
                        .iter()
                        .position(|(p, _)| p.node_path() == node && p.tab == tab)
                })
            });
        // With nothing focused the person is at the drawing (#847).
        let drawing = ctx
            .memory(|m| m.focused())
            .is_none()
            .then(|| panes.iter().position(|(_, t)| *t == Tab::Canvas))
            .flatten();
        let next = match (drawing.or(at), forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        let (path, tab) = panes[next];
        if self.dock.set_active_tab(path).is_ok() {
            self.dock.set_focused_node_and_surface(path.node_path());
            self.state.view.focus_pane = Some(tab);
        }
    }

    /// Every pane window back into the dock.
    fn dock_all(&mut self) {
        for w in std::mem::take(&mut self.windows) {
            self.redock(w.saved.tab);
        }
    }

    /// After the dock has been drawn: note where each pane is, and give one
    /// just dragged into a column of its own the width it had (#854).
    /// `shape` is the arrangement it was drawn with.
    fn note_places(&mut self, ctx: &egui::Context, shape: &[(u8, Vec<Tab>)]) {
        if crate::pane_places::shape(&self.dock) != shape {
            // Moved while it was drawn: the sizes are of what was there.
            let released = ctx.input(|i| i.pointer.any_released());
            if let Some((tab, _)) = self.tab_drag.filter(|_| released) {
                let was = self.places.iter().find(|p| p.tab == tab);
                self.resize
                    .extend(was.map(crate::pane_places::Resize::dragged));
            }
            ctx.request_repaint();
        } else if !self.resize.is_empty() {
            for resize in std::mem::take(&mut self.resize) {
                resize.apply(&mut self.dock);
            }
            ctx.request_repaint();
        } else {
            crate::pane_places::note(&self.dock, &mut self.places);
        }
    }

    /// A dock tab released outside the dock, above all outside the main
    /// window (#285). egui_dock only completes a drop while the pointer is
    /// over one of its surfaces; anywhere else it silently cancels the drag
    /// and the tab snaps back, which is why dragging a pane out of the main
    /// window did nothing. Such a drop opens the pane in its own window
    /// under the pointer.
    fn tab_dropped_outside(
        &mut self,
        ctx: &egui::Context,
        dragged: Option<Tab>,
        dock: egui::Rect,
        origin: egui::Vec2,
    ) {
        let (pointer, released) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.any_released()));
        if let Some(tab) = dragged {
            let last = pointer.or(self.tab_drag.and_then(|(_, p)| p));
            self.tab_drag = Some((tab, last));
        }
        if !released {
            return;
        }
        let Some((tab, last)) = self.tab_drag.take() else {
            return;
        };
        self.last_drop = pointer.or(last);
        if let Some(at) = drop_outside(dock, pointer, last)
            && tab != Tab::Canvas
            && self.dock.find_tab(&tab).is_some()
        {
            self.undock(tab, at - GRAB + origin, egui::vec2(360.0, 480.0));
        }
    }

    /// egui_dock floats a tab dragged out of the dock in a window inside the
    /// main one. Once the drag ends, that becomes a real OS window at the
    /// same place (design §2.2); on the web, an in-page window.
    fn promote_floating(&mut self, ctx: &egui::Context) {
        let origin = ctx
            .input(|i| i.viewport().inner_rect)
            .map_or(egui::Vec2::ZERO, |r| r.min.to_vec2());
        let floating: Vec<_> = self
            .dock
            .iter_surfaces_indexed()
            .filter(|(_, s)| matches!(s, egui_dock::Surface::Window(..)))
            .map(|(i, _)| i)
            .collect();
        for si in floating {
            let Some(ws) = self.dock.get_window_state(si) else {
                continue;
            };
            if ws.dragged() {
                continue;
            }
            let rect = ws.rect();
            let Some(surface) = self.dock.remove_surface(si) else {
                continue;
            };
            let tabs: Vec<Tab> = surface.iter_all_tabs().map(|(_, t)| *t).collect();
            for (n, tab) in tabs.into_iter().enumerate() {
                let step = egui::vec2(24.0, 24.0) * n as f32;
                let size = if rect.is_finite() && rect.width() > 1.0 {
                    rect.size()
                } else {
                    egui::vec2(360.0, 480.0)
                };
                // A window egui_dock never drew has no rect yet: put it
                // where the tab was dropped.
                let pos = if rect.is_finite() {
                    rect.min + origin + step
                } else {
                    self.last_drop.unwrap_or(egui::pos2(120.0, 120.0)) - GRAB + origin + step
                };
                if tab == Tab::Canvas {
                    self.redock(tab);
                } else {
                    self.undock(tab, pos, size);
                }
            }
        }
    }

    /// The app bar (#324, design §2): LOCUS, the menus, Save · Undo · Redo,
    /// the document with its machine profile and units, then tool search
    /// and the shortcut map at the right, as the mockup lays it out.
    fn app_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.label(egui::RichText::new("LOCUS").strong());
            ui.add_space(4.0);
            self.menus(ui);
            ui.separator();
            for id in ["file.save", "edit.undo", "edit.redo"] {
                self.bar_icon(ui, id);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.bar_text(ui, "view.shortcuts", "?");
                // Short of room, Search goes down to its icon first (#913).
                let compact =
                    self.search_width(ui) + self.document_width(ui) + 8.0 > ui.available_width();
                self.search_button(ui, compact);
                ui.with_layout(
                    egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                    |ui| self.document_label(ui),
                );
            });
        });
    }

    /// An app-bar icon button running a registry action (Save, Undo, Redo).
    fn bar_icon(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(a) = self.registry.get(id) else {
            return;
        };
        let mut cx = cx!(self);
        let enabled = self.registry.enabled(a, cx.state);
        let r = ui.add_enabled(
            enabled.yes(),
            egui::Button::new("").min_size(egui::vec2(24.0, 22.0)),
        );
        let color = if enabled.yes() {
            ui.style().interact(&r).fg_stroke.color
        } else {
            ui.visuals().weak_text_color()
        };
        crate::views::icons::paint(ui.painter(), r.rect.shrink(4.0), id, &a.label, color);
        let mut tip = self.registry.label(a, cx.state).into_owned();
        if let Some(k) = self.registry.shortcut(a) {
            tip += &format!(" ({})", actions::key_text(ui.ctx(), &k));
        } else if !a.hint.is_empty() {
            tip = a.hint.to_string();
        }
        let r = match &enabled {
            actions::Enabled::No(why) => r.on_disabled_hover_text(why.as_ref()),
            actions::Enabled::Yes => r.on_hover_text(tip),
        };
        let r = crate::theme::named(r, &a.label);
        if r.clicked() {
            self.registry.run(a, &mut cx);
        }
    }

    /// An app-bar text button running a registry action (the ?).
    fn bar_text(&mut self, ui: &mut egui::Ui, id: &str, text: &str) {
        let Some(a) = self.registry.get(id) else {
            return;
        };
        let mut cx = cx!(self);
        let mut tip = a.label.to_string();
        if let Some(k) = self.registry.shortcut(a) {
            tip += &format!(" ({})", actions::key_text(ui.ctx(), &k));
        }
        // Named for what it does, not the glyph on it ("?") (#642).
        let r = crate::theme::named(ui.button(text).on_hover_text(tip), a.label.as_ref());
        if r.clicked() {
            self.registry.run(a, &mut cx);
        }
    }

    /// The Search button's text, with room at the left for its icon.
    fn search_text(&self, ctx: &egui::Context) -> String {
        let key = self
            .registry
            .get("view.tool_search")
            .and_then(|a| self.registry.shortcut(a))
            .map(|k| actions::key_text(ctx, &k))
            .unwrap_or_default();
        format!("      Search   {key}")
    }

    fn search_width(&self, ui: &egui::Ui) -> f32 {
        text_width(ui, &self.search_text(ui.ctx())) + 2.0 * ui.spacing().button_padding.x
    }

    /// "Search  S": opens tool search under the button (design §6.1).
    fn search_button(&mut self, ui: &mut egui::Ui, compact: bool) {
        let text = if compact {
            "      ".to_owned()
        } else {
            self.search_text(ui.ctx())
        };
        let Some(a) = self.registry.get("view.tool_search") else {
            return;
        };
        let r = ui
            .add(egui::Button::new(text))
            .on_hover_text(a.hint.as_ref());
        // Without the padding spaces and the key letter that draw its layout
        // ("      Search   S"), which a screen reader spoke (#642).
        let r = crate::theme::named(r, a.label.as_ref());
        let icon = egui::Rect::from_center_size(
            egui::pos2(r.rect.left() + 13.0, r.rect.center().y),
            egui::vec2(13.0, 13.0),
        );
        let c = ui.style().interact(&r).fg_stroke.color;
        crate::views::icons::paint(ui.painter(), icon, a.id.as_str(), "", c);
        if r.clicked() {
            self.search
                .open(r.rect.left_bottom() + egui::vec2(0.0, 4.0));
        }
    }

    /// "coaster-tray.locus · LightBurn (SVG) ▾ · mm", centred (mockup). The
    /// profile is the document's machine picker (#324, #419).
    fn document_label(&mut self, ui: &mut egui::Ui) {
        let width = self.document_width(ui);
        let profile = crate::views::machine_profile::current(self.state.document(), &self.settings);
        let weak = ui.visuals().weak_text_color();
        // Centre the three pieces as one row: measure, then pad.
        let name = egui::RichText::new(self.files.doc_name())
            .strong()
            .color(ui.visuals().strong_text_color());
        let picker_text = profile
            .as_ref()
            .map_or("No machine profile", |p| p.name.as_str())
            .to_owned();
        let units = format!("·  {}", self.settings.units.label());
        // Short of room, the profile's name is cut before the document's
        // (#913). Each says the whole of itself on hover and to a screen
        // reader.
        let (name_w, picker_w) = (
            text_width(ui, self.files.doc_name()),
            text_width(ui, &picker_text),
        );
        let fixed = width - name_w - picker_w;
        let room = (ui.available_width() - fixed).max(0.0);
        let picker_max = picker_w.min((room - name_w).max(SHORTEST.min(room / 2.0)));
        let name_max = name_w.min((room - picker_max).max(SHORTEST));
        let total = fixed + name_max + picker_max;
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.scope(|ui| {
                ui.set_max_width(name_max);
                ui.add(egui::Label::new(name).truncate());
            });
            ui.label(egui::RichText::new("·").color(weak));
            let tip = profile.as_ref().map_or_else(
                || "Choose the machine this document is for: it sets new layers' operation, the bed and Machine preview, and export uses it".to_owned(),
                |p| format!("{}
Click to choose another machine", crate::views::machine_profile::summary(p)),
            );
            let tip = if picker_max < picker_w {
                format!("{picker_text}\n{tip}")
            } else {
                tip
            };
            let manage = ui
                .scope(|ui| {
                    // The button's padding and its arrow come on top.
                    ui.set_max_width(picker_max + PICKER_EXTRA);
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    crate::views::machine_profile::picker_button(
                        ui,
                        "Machine profile",
                        &mut self.state,
                        &self.settings,
                        egui::RichText::new(picker_text).color(weak),
                        &tip,
                    )
                })
                .inner;
            if manage {
                self.files.open_profiles();
            }
            ui.label(egui::RichText::new(units).color(weak))
                .on_hover_text("Display units (View ▸ Units)");
        });
    }

    /// The width of the document's name, profile and units in full.
    fn document_width(&self, ui: &egui::Ui) -> f32 {
        let profile = crate::views::machine_profile::current(self.state.document(), &self.settings);
        let name = profile
            .as_ref()
            .map_or("No machine profile", |p| p.name.as_str());
        text_width(ui, self.files.doc_name())
            + text_width(ui, "·")
            + text_width(ui, name)
            + PICKER_EXTRA
            + text_width(ui, &format!("·  {}", self.settings.units.label()))
            + 3.0 * 6.0
    }

    /// File, Edit, View, Plugins and Help (design §2): the full command set.
    fn menus(&mut self, ui: &mut egui::Ui) {
        crate::theme::menu_button(ui, "File", |ui| {
            self.files.file_menu(ui, &mut self.state, &self.settings);
            ui.separator();
            crate::theme::menu_button(ui, "Samples", |ui| {
                if ui.button("Demo sketch").clicked() {
                    let ctx = ui.ctx().clone();
                    self.files
                        .open_sample(&ctx, &mut self.state, crate::demo::sketch());
                    ui.close();
                }
                if ui.button("Stress scene (5 000 curves)").clicked() {
                    let ctx = ui.ctx().clone();
                    self.files
                        .open_sample(&ctx, &mut self.state, crate::demo::stress(5000));
                    ui.close();
                }
            });
            #[cfg(not(target_arch = "wasm32"))]
            {
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        });
        crate::theme::menu_button(ui, "Edit", |ui| {
            let mut cx = cx!(self);
            actions::show(ui, &self.registry, &mut cx, actions::EDIT_MENU, Style::Menu);
        });
        crate::theme::menu_button(ui, "View", |ui| {
            {
                let mut cx = cx!(self);
                actions::show(ui, &self.registry, &mut cx, actions::VIEW_MENU, Style::Menu);
            }
            ui.separator();
            for tab in Tab::PANES {
                self.pane_tick(ui, tab);
            }
            if ui
                .add_enabled(
                    !self.windows.is_empty(),
                    egui::Button::new("Dock all windows"),
                )
                .on_hover_text("Put every pane window back in the main window")
                .clicked()
            {
                self.dock_all();
                ui.close();
            }
            {
                let mut cx = cx!(self);
                actions::show(
                    ui,
                    &self.registry,
                    &mut cx,
                    actions::LAYOUT_MENU,
                    Style::Menu,
                );
            }
            ui.separator();
            crate::theme::menu_button(ui, "Theme", |ui| {
                for t in Theme::ALL {
                    if ui
                        .selectable_value(&mut self.settings.theme, t, t.label())
                        .clicked()
                    {
                        ui.ctx().set_theme(t.preference());
                    }
                }
            });
            #[cfg(not(target_arch = "wasm32"))]
            self.mcp.menu(ui);
            crate::theme::menu_button(ui, "Units", |ui| {
                for u in Units::ALL {
                    ui.selectable_value(&mut self.settings.units, u, u.label());
                }
            });
        });
        crate::theme::menu_button(ui, "Plugins", |ui| {
            self.plugins.menu(ui, &mut self.registry, &self.state);
        });
        crate::theme::menu_button(ui, "Help", |ui| {
            {
                let mut cx = cx!(self);
                actions::show(ui, &self.registry, &mut cx, actions::HELP_MENU, Style::Menu);
            }
            ui.separator();
            #[cfg(not(target_arch = "wasm32"))]
            github_link(ui, |page| self.files.open_page(page));
            #[cfg(target_arch = "wasm32")]
            ui.hyperlink_to("Locus on GitHub", GITHUB);
            ui.label(format!("Locus v{}", env!("CARGO_PKG_VERSION")));
        });
    }

    /// The toolbar's pins are part of the library (#571).
    fn sync_pins(&mut self) {
        let registry = &self.registry;
        self.pins.sync(
            &mut self.toolbar,
            &mut self.settings.library.toolbar,
            |id| registry.get(id).is_some(),
        );
    }

    /// The ribbon's tabs with the user's pinned tools (#299, #325, design §2.3).
    fn ribbon(&mut self, ui: &mut egui::Ui) {
        let mut cx = cx!(self);
        crate::views::ribbon::show(ui, &self.registry, &mut cx, &mut self.toolbar);
    }

    /// The Paint brush's settings, when the Inspector isn't showing them.
    /// No other tool has options of its own here, so nothing else opens the
    /// bar (#1016).
    fn options_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| self.state.tool_options_ui(ui, true));
    }

    /// The drawing is only drawn after the keys are read, so a key pressed
    /// in the same frame a click on it is let go (one slow frame is enough)
    /// waits for the next frame, to act on what the click selected (#977).
    fn hold_keys_after_a_click(&mut self, ctx: &egui::Context, over_canvas: bool) {
        let mut held = std::mem::take(&mut self.held_keys);
        ctx.input_mut(|i| {
            if !held.is_empty() {
                held.append(&mut i.events);
                i.events = held;
                return;
            }
            let released = i.events.iter().position(|e| {
                matches!(
                    e,
                    egui::Event::PointerButton {
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        ..
                    }
                )
            });
            let Some(at) = released.filter(|_| over_canvas) else {
                return;
            };
            let after = i.events.split_off(at + 1);
            for e in after {
                // All of the keyboard's, so a letter and its text stay
                // together and no key is let go before it is pressed.
                if matches!(
                    e,
                    egui::Event::Key { .. }
                        | egui::Event::Text(_)
                        | egui::Event::Copy
                        | egui::Event::Cut
                        | egui::Event::Paste(_)
                ) {
                    self.held_keys.push(e);
                } else {
                    i.events.push(e);
                }
            }
        });
        if !self.held_keys.is_empty() {
            ctx.request_repaint();
        }
    }

    /// A mouse click that takes the keyboard from the drawing and gives it
    /// to nothing (a tick box, a heading) hands it back, so Delete still
    /// works without going back over the drawing first (#977). A click on a
    /// box that types keeps it, as does anything reached by keyboard.
    fn keep_keys_on_drawing(&mut self, ctx: &egui::Context) {
        let Some(canvas) = self.state.view.canvas_id else {
            return;
        };
        if self.drawing_had_keys
            && ctx.memory(|m| m.focused()).is_none()
            && ctx.input(|i| i.pointer.any_click())
            && !egui::Popup::is_any_open(ctx)
            && !crate::dialog::modal_open(ctx)
        {
            ctx.memory_mut(|m| m.request_focus(canvas));
        }
        self.drawing_had_keys = ctx.memory(|m| m.has_focus(canvas));
    }

    /// Every shortcut, from the registry's key map (design §7.1). Plain
    /// keys act while the pointer was over the canvas last frame.
    fn shortcuts(&mut self, ctx: &egui::Context) {
        let over = self.state.pointer_over();
        self.hold_keys_after_a_click(ctx, over);
        let mut cx = cx!(self);
        self.registry.dispatch_keys(ctx, &mut cx, over);
    }

    /// The status bar (M5 design §2, #331), as the mockup: the next
    /// click's prompt on the left; sketch DOF, selection, cursor, snap,
    /// auto-constrain and units on the right. View extent, grid step and
    /// frame time sit in the cursor's hover text.
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            // The right-hand items first, so a long prompt is cut short
            // instead of running under them.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                // Always visible while the MCP server runs (SPEC §16.4).
                #[cfg(not(target_arch = "wasm32"))]
                self.mcp.status(ui);
                // #667: a data folder other than the OS's (a test run's), so it's never mistaken
                // for the real one.
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(dir) = crate::data_dir::chosen() {
                    ui.label("Custom data folder").on_hover_text(format!(
                        "Settings, fonts and plugins are kept in {}",
                        dir.display()
                    ));
                }
                let u = self.settings.units;
                ui.monospace(u.label());
                let onoff = |on: bool| if on { "on" } else { "off" };
                // Right to left: the tick is drawn before its label.
                status_tick(ui, self.settings.auto_constrain);
                ui.label("Auto-constrain");
                let d = self.settings.display;
                status_tick(ui, d.snap_grid || d.snap_geometry);
                ui.label("Snap").on_hover_text(format!(
                    "Snap to grid {} · snap to geometry {} · snap to curves {}",
                    onoff(d.snap_grid),
                    onoff(d.snap_geometry),
                    onoff(d.snap_curves)
                ));
                let cursor = match self.status.cursor {
                    Some(p) => {
                        // Enough decimals to tell screen points apart at any
                        // zoom (#333): about a thousandth of the view.
                        let fine = |extent: f64| {
                            (-(extent / 1000.0).log10()).ceil().clamp(2.0, 10.0) as usize
                        };
                        let (x, y) = match u {
                            Units::Mm => {
                                let d = fine(self.status.extent_mm);
                                (format!("{:.d$}", p.x), format!("{:.d$}", p.y))
                            }
                            Units::Inch => {
                                let d = fine(self.status.extent_mm / 25.4).max(3);
                                (format!("{:.d$}", p.x / 25.4), format!("{:.d$}", p.y / 25.4))
                            }
                        };
                        format!("x {x}  y {y} {}", u.label())
                    }
                    None => format!("x –  y – {}", u.label()),
                };
                ui.monospace(cursor).on_hover_text(format!(
                    "View {} · grid {} · {} · CPU {:.1} ms/frame",
                    u.format_len(self.status.extent_mm),
                    self.status.grid,
                    self.state.summary(),
                    self.status.frame_ms
                ));
                let n = self.state.selection.items.len();
                let regions = self.state.selection.regions.selected.len();
                let shown = ui.label(if n == 0 && regions > 0 {
                    crate::views::objects::regions_selected_text(regions)
                } else if n == 0 {
                    "Nothing selected".to_owned()
                } else {
                    format!("{n} selected")
                });
                // Said in words ("2 selected: Line 6, Circle 7") by a polite
                // live region when the selection changes (#642).
                let said = crate::views::objects::selection_text(&self.state);
                // Polite, except when the Objects list made the change: its row
                // says "selected" itself, and saying it twice is noise. The
                // setting only flips when the words do, so it never says an
                // old selection again (#642).
                let key = egui::Id::unique("status-selection-live");
                let polite = match ui.ctx().data(|d| d.get_temp::<(String, bool)>(key)) {
                    Some((old, live)) if old == said => live,
                    _ => !crate::views::objects::picked_here(ui.ctx()),
                };
                ui.ctx()
                    .data_mut(|d| d.insert_temp(key, (said.clone(), polite)));
                let live = if polite {
                    egui::accesskit::Live::Polite
                } else {
                    egui::accesskit::Live::Off
                };
                crate::theme::say_live(ui.ctx(), shown.id, said, live);
                crate::views::properties::solve_pill(ui, &self.state);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    self.state.touch_modifiers_ui(ui);
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    let hint = self.state.fitted_hint(ui.available_width(), |s| {
                        ui.painter()
                            .layout_no_wrap(s.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
                            .size()
                            .x
                    });
                    let full = self.state.full_hint();
                    let label = ui.add(
                        egui::Label::new(egui::RichText::new(hint).strong())
                            .truncate()
                            .show_tooltip_when_elided(false),
                    );
                    // A polite live region: a screen reader says what changed
                    // ("Point 3 of 8: ...") without moving the focus (#642).
                    // A message said again word for word gets a trailing
                    // space in its accessible name only, so the name
                    // changes and is announced again (#642).
                    let name = if self.state.doc.said % 2 == 1 {
                        format!("{full} ")
                    } else {
                        full.clone()
                    };
                    crate::theme::say_live(ui.ctx(), label.id, name, egui::accesskit::Live::Polite);
                    label.on_hover_text(full);
                });
            });
        });
    }
}

/// A painted tick or cross after a status-bar label (mockup "Snap ✓"):
/// the bundled fonts have no glyph for either.
fn status_tick(ui: &mut egui::Ui, on: bool) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    let ink = if on {
        ui.visuals().text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    let s = egui::Stroke::new(1.5, ink);
    let p = ui.painter();
    if on {
        p.line_segment([r.left_center(), r.center_bottom()], s);
        p.line_segment([r.center_bottom(), r.right_top()], s);
    } else {
        let k = r.shrink(1.5);
        p.line_segment([k.left_top(), k.right_bottom()], s);
        p.line_segment([k.right_top(), k.left_bottom()], s);
    }
}

struct Viewer<'a> {
    registry: &'a Registry,
    state: &'a mut AppState,
    panes: &'a mut Panes,
    settings: &'a mut Settings,
    status: &'a mut Status,
    /// The open file's name, for the Browser's root.
    doc_name: &'a str,
    /// Tabs whose context menu asked for their own window (#285).
    undock: Vec<Tab>,
    /// The tab being dragged this frame, if any (#285).
    dragged: Option<Tab>,
    #[cfg(not(target_arch = "wasm32"))]
    plugins: &'a mut crate::plugins::Plugins,
    #[cfg(target_arch = "wasm32")]
    plugins: &'a mut crate::web_plugins::WebPlugins,
}

fn pane_stop_id(tab: Tab) -> egui::Id {
    egui::Id::unique(("locus-pane-stop", tab))
}

impl Viewer<'_> {
    fn pane_body(&mut self, ui: &mut egui::Ui, tab: Tab) {
        match tab {
            Tab::Canvas => {
                self.state.canvas_ui(ui, self.settings, self.status);
                // The navigation bar floats over the canvas (design §2.4).
                let rect = self.state.view.rect;
                let mut cx = Cx {
                    state: self.state,
                    settings: self.settings,
                    plugins: Some(self.plugins),
                };
                crate::views::nav_bar::show(ui.ctx(), self.registry, &mut cx, rect);
            }
            Tab::Browser => {
                // One tree (design §2, #326).
                self.panes
                    .browser
                    .ui(ui, self.state, self.settings, self.doc_name);
            }
            Tab::Inspector => {
                crate::dialog::inspecting(ui);
                self.plugins.properties_ui(ui, self.state);
                self.state.properties_ui(ui, self.settings);
                crate::dialog::inspected(ui.ctx());
            }
            Tab::Palette => {
                let mut cx = Cx {
                    state: self.state,
                    settings: self.settings,
                    plugins: Some(self.plugins),
                };
                crate::views::palette::ui(ui, self.registry, &mut cx);
            }
            Tab::Constraints => self.state.constraints_ui(ui, self.settings),
            Tab::Parameters => self.panes.parameters.ui(ui, self.state),
            Tab::Shortcuts => self.panes.shortcuts.ui(ui, self.registry),
            Tab::History => self.panes.history.ui(ui, self.state),
            Tab::Brushes => self.panes.brushes.ui(ui, self.state, self.settings),
            Tab::Colours => self.panes.colours.ui(ui, self.state, self.settings),
            Tab::MachinePreview => {
                let manage = self.panes.machine.ui(ui, self.state, self.settings);
                if manage {
                    self.state.view.shell.push(crate::actions::Shell::Profiles);
                }
            }
        }
    }

    /// The first Tab stop of a pane, named for it (#642): Ctrl+F6 lands
    /// here, a screen reader says which pane it is in, and the pane shows
    /// an outline while it has the keyboard focus. Tab then enters the pane.
    /// The outline is returned, to draw over the pane's content.
    fn pane_stop(&mut self, ui: &mut egui::Ui, tab: Tab) -> Option<egui::Stroke> {
        let id = pane_stop_id(tab);
        let area = ui.max_rect();
        let r = ui.interact(
            egui::Rect::from_min_size(area.min, egui::vec2(1.0, 1.0)),
            id,
            egui::Sense::focusable_noninteractive(),
        );
        r.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Group, true, format!("{} pane", tab.title()))
        });
        if self.state.view.focus_pane == Some(tab) {
            self.state.view.focus_pane = None;
            if tab == Tab::Canvas {
                // The drawing area takes the focus itself: only a focused
                // canvas gets the arrow, nudge and zoom keys.
                self.state.view.focus_canvas = true;
            } else {
                r.request_focus();
            }
        }
        let canvas_has = tab == Tab::Canvas
            && self
                .state
                .view
                .canvas_id
                .is_some_and(|c| ui.memory(|m| m.has_focus(c)));
        // The outline stays, thinner, while the focus is on something in
        // the pane (#847).
        let keys = crate::theme::by_keyboard(ui.ctx());
        let inside = ui
            .memory(|m| m.focused())
            .filter(|_| keys)
            .is_some_and(|f| {
                f != id
                    && ui.ctx().read_response(f).is_some_and(|w| {
                        w.layer_id == ui.layer_id() && ui.clip_rect().contains(w.rect.center())
                    })
            });
        let own = r.has_focus() || canvas_has;
        ((own || inside) && crate::theme::window_in_use(ui.ctx())).then(|| {
            let mut stroke = ui.visuals().selection.stroke;
            stroke.width = if own { crate::theme::FOCUS_RING } else { 1.0 };
            stroke
        })
    }
}

impl TabViewer for Viewer<'_> {
    type Tab = Tab;

    /// One stable id per pane, from which egui_dock keeps each tab's state
    /// (mandatory since egui_dock 0.21).
    fn id(&mut self, tab: &mut Tab) -> egui::Id {
        egui::Id::unique(("locus-tab", *tab))
    }

    /// The mockup's pane headers (#360): small, spaced, muted capitals.
    fn title(&mut self, tab: &mut Tab) -> egui::WidgetText {
        egui::RichText::new(tab.title().to_uppercase())
            .size(10.5)
            .strong()
            .into()
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Tab) {
        // The dock's `Ui` for a pane doesn't take on the window's (#844).
        if crate::dialog::question_is_new(ui.ctx()) {
            ui.disable();
        }
        let outline = self.pane_stop(ui, *tab);
        crate::theme::follow_focus_in(ui, |ui| self.pane_body(ui, *tab));
        if let Some(stroke) = outline {
            // Over the pane's content, in the pane's own layer: a layer of
            // its own is painted over every window of its order (#884).
            let shown = ui.clip_rect();
            ui.painter()
                .rect_stroke(shown.shrink(1.0), 0.0, stroke, egui::StrokeKind::Inside);
        }
        if *tab == Tab::Browser {
            let pane = (ui.layer_id(), ui.max_rect());
            let held = ui.memory(|m| m.focused());
            if held
                .and_then(|f| ui.ctx().read_response(f))
                .is_some_and(|r| r.layer_id == pane.0 && pane.1.contains(r.rect.center()))
            {
                self.state.view.browser_focus = Some(crate::dialog::pass_nr(ui.ctx()));
            }
        }
    }

    fn is_closeable(&self, tab: &Tab) -> bool {
        *tab != Tab::Canvas
    }

    fn allowed_in_windows(&self, tab: &mut Tab) -> bool {
        *tab != Tab::Canvas
    }

    /// egui_dock draws a dragged tab as a copy with its own id, so the drag
    /// is told from where the press started: on this tab's button.
    fn on_tab_button(&mut self, tab: &mut Tab, response: &egui::Response) {
        let dragging = response.ctx.input(|i| {
            i.pointer.is_decidedly_dragging()
                && i.pointer
                    .press_origin()
                    .is_some_and(|o| response.rect.contains(o))
        });
        if dragging {
            self.dragged = Some(*tab);
        }
    }

    fn context_menu(&mut self, ui: &mut egui::Ui, tab: &mut Tab, _path: egui_dock::NodePath) {
        if *tab != Tab::Canvas && ui.button("Open in its own window").clicked() {
            self.undock.push(*tab);
            ui.close();
        }
    }

    fn scroll_bars(&self, tab: &Tab) -> [bool; 2] {
        // The canvas owns the wheel for zoom.
        if *tab == Tab::Canvas {
            [false; 2]
        } else {
            [true; 2]
        }
    }
}

impl eframe::App for App {
    /// Runs before `ui`, and also while the window is minimised or hidden,
    /// when `ui` doesn't run (#819).
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if ctx.input(|i| i.raw.viewport().close_requested()) {
                self.state.accept_place();
                // The question must see an edit still held (#1070).
                if !self.files.is_opening() {
                    self.state.flush_held_edits();
                }
            }
            self.files.close_requested(ctx, &self.state);
            self.files.recovery_tick(ctx, &mut self.state);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = ctx;
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        #[cfg(not(target_arch = "wasm32"))]
        crate::owner::remember(frame);
        // Before anything reads the keys: they are a new window's until it
        // has the keyboard (#854).
        crate::dialog::hold_for_new_window(ui.ctx());
        // An open list takes Esc (#854).
        crate::theme::esc_shuts_popups(ui.ctx());
        // An Inspector box that a press leaves is drawn once before the press
        // arrives, and gives what was typed in it (#1070).
        crate::dialog::leave_inspector_box(ui.ctx());
        // A value still held goes on before what is done now (#1070).
        if !self.files.is_opening()
            && !self.state.tools.held.is_empty()
            && crate::dialog::acts_outside_a_box(ui.ctx())
        {
            self.state.flush_held_edits();
        }
        // Regions a painted stroke left to be worked out, after the pause (#795).
        self.state.drive_regions(ui.ctx());
        // An Inspector edit whose selection has moved on (#1070).
        if !self.files.is_opening() {
            self.state.flush_left_edits(ui.ctx());
        }
        crate::theme::set_units(ui.ctx(), self.settings.units);
        crate::theme::set_picker_scheme(ui.ctx(), crate::views::colours::chosen(&self.settings));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let ctx = ui.ctx().clone();
            // eframe shows the window after the first pass; maximize it
            // then, already on screen, so it never flashes (#458).
            if self.restore_maximized && ctx.cumulative_pass_nr() >= 1 {
                self.restore_maximized = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
            self.maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        }
        if let Some(cpu) = frame.info().cpu_usage {
            let ms = cpu * 1000.0;
            self.status.frame_ms = if self.status.frame_ms == 0.0 {
                ms
            } else {
                self.status.frame_ms * 0.9 + ms * 0.1
            };
        }
        // Another Locus may have changed the library meanwhile (#571).
        if std::mem::take(&mut self.recheck) {
            self.library.refresh(&mut self.settings);
            #[cfg(not(target_arch = "wasm32"))]
            self.library_folder.refresh(&self.settings, &self.library);
        }
        self.registry.sync_plugins(self.plugins.plugin_actions());
        // A short dialog is modal: the app behind it takes no keys (#642).
        crate::dialog::hold_keys(ui.ctx());
        if !crate::dialog::modal_open(ui.ctx())
            && self.state.view.profile_offer.is_none()
            && !self.files.is_opening()
        {
            self.shortcuts(ui.ctx());
        }
        self.files
            .update(ui.ctx(), &mut self.state, &mut self.settings);
        // Neither writes to a drawing that is being replaced (#1041).
        #[cfg(not(target_arch = "wasm32"))]
        if !self.files.is_opening() {
            self.plugins
                .windows(ui.ctx(), &mut self.state, &mut self.files);
        }
        #[cfg(target_arch = "wasm32")]
        if !self.files.is_opening() {
            self.plugins.windows(ui.ctx(), &mut self.state);
            self.plugins
                .exchange(&mut self.files, &self.state, &self.settings);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !self.files.is_opening() {
            self.mcp.update(ui.ctx(), &mut self.state);
        }
        // A question that opens on this pass: nothing behind it acts (#844).
        // (An opening drawing holds its own input back, greying nothing.)
        let waiting = self.state.view.profile_offer.is_some();
        crate::dialog::block_a_new_question(ui, waiting);
        let tk = crate::theme::tokens(ui);
        egui::Panel::top("menu")
            .frame(crate::theme::bar(ui, tk.panel_2))
            .show(ui, |ui| self.app_bar(ui));
        egui::Panel::top("ribbon").show(ui, |ui| self.ribbon(ui));
        if self.state.tool() == crate::tools::Tool::Paint && !self.tab_on_show(Tab::Inspector) {
            egui::Panel::top("options").show(ui, |ui| self.options_bar(ui));
        }
        self.shell_requests(ui.ctx());
        self.state.trace_dialog(ui.ctx());
        self.panes
            .colours
            .maker_window(ui.ctx(), &self.state, &mut self.settings);
        let info = crate::views::preferences::LibraryInfo {
            can_undo: self.library_io.can_undo(&self.settings),
            #[cfg(not(target_arch = "wasm32"))]
            place: self.library_folder.place(),
        };
        match self.preferences.show(ui.ctx(), &mut self.settings, &info) {
            Some(crate::views::preferences::Ask::Mcp) => self.state.view.shell.push(Shell::Mcp),
            Some(crate::views::preferences::Ask::Profiles) => self.files.open_profiles(),
            Some(crate::views::preferences::Ask::ExportLibrary) => self.library_io.open_export(),
            Some(crate::views::preferences::Ask::ImportLibrary) => {
                self.files.begin_import_library();
            }
            Some(crate::views::preferences::Ask::UndoImport) => {
                if let Some(n) = self.library_io.undo(&mut self.settings) {
                    self.state.doc.notice = Some(n);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Some(ask) => self.library_place(ask),
            None => {}
        }
        self.library_windows(ui.ctx());
        self.sync_machine_pane();
        egui::Panel::bottom("status")
            .frame(crate::theme::bar(ui, tk.panel_2))
            .show(ui, |ui| self.status_bar(ui));
        let mut viewer = Viewer {
            registry: &self.registry,
            state: &mut self.state,
            panes: &mut self.panes,
            settings: &mut self.settings,
            status: &mut self.status,
            doc_name: self.files.doc_name(),
            plugins: &mut self.plugins,
            undock: Vec::new(),
            dragged: None,
        };
        let dock_rect = ui.available_rect_before_wrap();
        // Opened from the keyboard, the marking menu goes before the canvas
        // and takes this frame's keys, so no tool acts on them (#722).
        let marking_keys = viewer.state.marking().is_some_and(|(m, _)| m.keys);
        if marking_keys {
            let ctx = ui.ctx().clone();
            let mut cx = Cx {
                state: &mut *viewer.state,
                settings: &mut *viewer.settings,
                plugins: Some(&mut *viewer.plugins),
            };
            crate::views::marking_menu::show(&ctx, viewer.registry, &mut cx);
            ctx.input_mut(|i| {
                i.events
                    .retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)));
            });
        }
        let shape = crate::pane_places::shape(&self.dock);
        DockArea::new(&mut self.dock)
            .style(dock_style(ui.style(), &tk))
            .show_leaf_collapse_buttons(false)
            .show_inside(ui, &mut viewer);
        let undock = std::mem::take(&mut viewer.undock);
        let dragged = viewer.dragged;
        let ctx = ui.ctx().clone();
        self.note_places(&ctx, &shape);
        let origin = ctx
            .input(|i| i.viewport().inner_rect)
            .map_or(egui::Vec2::ZERO, |r| r.min.to_vec2());
        for tab in undock {
            let at = egui::pos2(160.0, 140.0) + origin;
            self.undock(tab, at, egui::vec2(360.0, 480.0));
        }
        self.tab_dropped_outside(&ctx, dragged, dock_rect, origin);
        self.promote_floating(&ctx);
        self.pane_windows(&ctx);
        self.files.drive_preview(&mut self.state, &self.settings);
        // Its dialog is drawn here, in the main window, wherever the Browser
        // is (docked or floated), so a screen reader can read it (#642).
        self.panes
            .browser
            .layers
            .layer_dialog(&mut self.state, &ctx, &self.settings);
        crate::views::machine_profile::profile_offer_window(&ctx, &mut self.state);
        let mut cx = cx!(self);
        if !marking_keys {
            crate::views::marking_menu::show(&ctx, &self.registry, &mut cx);
        }
        self.search
            .show(&ctx, &self.registry, &mut cx, &self.toolbar);
        self.sync_pins();
        self.library.save(&mut self.settings);
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.library_folder
                .update(&mut self.settings, &mut self.library);
            // Which folder holds the library must outlast a crash, so it
            // doesn't wait for eframe's autosave.
            if self.library_folder.take_store_now()
                && let Some(storage) = frame.storage_mut()
            {
                self.settings.save(storage);
                storage.flush();
            }
        }
        if let Some(n) = self.library.take_notice() {
            self.state.doc.notice = Some(n);
        }
        // A save or export finished: said in the status bar's live region.
        if let Some(n) = self.files.take_done() {
            match self.files.take_left_out() {
                Some(left) => self.state.say_left_out(&n, left),
                None => self.state.say_finished(n),
            }
        }
        // Back from another program, in whichever window: Preferences shows
        // how the library's folder is, so it counts too (#571).
        let focused = crate::dialog::app_focused(&ctx);
        #[cfg(not(target_arch = "wasm32"))]
        crate::dialog::return_from_system_dialog(&ctx, crate::owner::opened());
        // Closed with the keyboard on nothing: it is the drawing's again,
        // so its keys work with no click (#854).
        // A message's own button still has it for this frame, though gone.
        // While an insert is being placed it is the drawing's whatever had
        // it before, or Enter and Esc would go to that button (#999).
        if crate::dialog::return_focus(&ctx, self.focused)
            && (self.state.tools.placing.is_some()
                || ctx
                    .memory(|m| m.focused())
                    .is_none_or(|f| !ctx.viewport(|v| v.this_pass.widgets.contains(f))))
        {
            self.state.view.focus_canvas = true;
            ctx.request_repaint();
        }
        if focused && !self.focused {
            self.recheck = true;
            ctx.request_repaint();
        }
        self.focused = focused;
        // A pane or the marking menu asked the shell for something after
        // it drained the requests: act on it next frame, not next input.
        if !self.state.view.shell.is_empty() {
            ctx.request_repaint();
        }
        self.keep_keys_on_drawing(ui.ctx());
        crate::theme::note_focus(ui.ctx());
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn on_exit(&mut self) {
        self.files.finish_recovery(&self.state);
        self.library.save(&mut self.settings);
        self.library_folder
            .finish(&mut self.settings, &mut self.library);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        #[cfg(not(target_arch = "wasm32"))]
        main_window::save(storage, self.maximized);
        self.settings.save(storage);
        self.files.save_state(storage);
        // Frozen once the pins are in the library, for an older Locus.
        if self.library.in_settings()
            && let Some(json) = self.toolbar.save()
        {
            storage.set_string(toolbar::TOOLBAR_KEY, json);
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.mcp.save(storage);
        // v1 to v3 are left in place for older builds (design §7.4).
        let windows: Vec<_> = self.windows.iter().map(|w| w.saved.clone()).collect();
        if let Some(json) = layout::save(&self.dock, &windows, &self.places) {
            storage.set_string(layout::LAYOUT_V4_KEY, json);
        }
    }
}

/// The dock in the mockup's colours (#360): pane headers on panel-2, the
/// open tab on the panel, hairline separators.
fn dock_style(style: &egui::Style, t: &crate::theme::Tokens) -> egui_dock::Style {
    let mut s = egui_dock::Style::from_egui(style);
    s.tab_bar.bg_fill = t.panel_2;
    s.tab_bar.height = 26.0;
    s.tab_bar.hline_color = t.line;
    s.separator.color_idle = t.line;
    s.separator.width = 1.0;
    s.tab.tab_body.bg_fill = t.panel;
    s.tab.tab_body.stroke = egui::Stroke::new(1.0, t.line);
    s.tab.active.bg_fill = t.panel;
    s.tab.active.text_color = t.ink;
    s.tab.focused.bg_fill = t.panel;
    s.tab.focused.text_color = t.accent;
    s.tab.inactive.bg_fill = t.panel_2;
    s.tab.inactive.text_color = t.muted;
    s.tab.hovered.bg_fill = t.accent_soft;
    s.tab.hovered.text_color = t.ink;
    s
}

/// Where the pointer is on a new pane window: near its top-left, as if the
/// window were held by its title bar.
const GRAB: egui::Vec2 = egui::vec2(60.0, 12.0);

/// How close to the dock's edge a lost pointer counts as leaving it.
const EDGE: f32 = 24.0;

/// Where a tab released at `pointer` (or, if the pointer left the window,
/// last seen at `last`) should open in its own window: `None` when it was
/// released over the dock, where egui_dock handles it. A pointer that
/// vanished well inside the dock is a touch release, not a drag out.
fn drop_outside(
    dock: egui::Rect,
    pointer: Option<egui::Pos2>,
    last: Option<egui::Pos2>,
) -> Option<egui::Pos2> {
    match pointer {
        Some(p) => (!dock.contains(p)).then_some(p),
        None => last.filter(|p| !dock.shrink(EDGE).contains(*p)),
    }
}

/// The action that shows the same thing as a pane's tick in the View menu.
fn pane_action(tab: Tab) -> Option<&'static str> {
    match tab {
        Tab::MachinePreview => Some("view.machine_preview"),
        Tab::Brushes => Some("view.brushes"),
        Tab::Colours => Some("view.colours"),
        _ => None,
    }
}

#[cfg(test)]
mod drop_tests {
    use super::drop_outside;
    use egui::{Rect, pos2};

    #[test]
    fn a_tab_released_outside_the_dock_gets_a_window_there() {
        let dock = Rect::from_min_max(pos2(0.0, 60.0), pos2(1000.0, 700.0));
        // Over the dock: egui_dock's drop.
        assert_eq!(drop_outside(dock, Some(pos2(500.0, 400.0)), None), None);
        // Outside the main window (pointer captured, coordinates beyond it).
        assert_eq!(
            drop_outside(dock, Some(pos2(1300.0, 200.0)), None),
            Some(pos2(1300.0, 200.0))
        );
        assert_eq!(
            drop_outside(dock, Some(pos2(-40.0, 300.0)), None),
            Some(pos2(-40.0, 300.0))
        );
        // Pointer gone after leaving through the right edge: last position.
        assert_eq!(
            drop_outside(dock, None, Some(pos2(995.0, 300.0))),
            Some(pos2(995.0, 300.0))
        );
        // Pointer gone mid-dock (a touch release): not a drag out.
        assert_eq!(drop_outside(dock, None, Some(pos2(500.0, 400.0))), None);
        assert_eq!(drop_outside(dock, None, None), None);
    }
}

/// A frame-time harness (#505, #512): the whole app, headless, on a
/// document given by `LOCUS_PROFILE_FILE`, at 2560 × 1440 and 2 pixels per
/// point (a high-DPI monitor). Each scenario prints the median and worst
/// UI and tessellation times per frame, and the edit costs. Run with
/// `--ignored --nocapture` in a release build.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used)]
mod frame_profile {
    use super::App;
    use crate::testutil::Cleared as _;
    use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
    use std::time::{Duration, Instant};

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1000.0
    }

    struct Rig {
        app: App,
        ctx: egui::Context,
        frame: eframe::Frame,
        clock: f64,
    }

    impl Rig {
        /// One frame: UI time, tessellation time, vertices.
        fn frame(&mut self, events: Vec<Event>) -> (Duration, Duration, usize) {
            self.clock += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                time: Some(self.clock),
                events,
                ..Default::default()
            };
            let (app, frame) = (&mut self.app, &mut self.frame);
            let t0 = Instant::now();
            let out = self
                .ctx
                .run_ui(input, |ui| eframe::App::ui(app, ui, frame))
                .cleared();
            let t1 = Instant::now();
            let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
            let verts = prims
                .iter()
                .map(|p| match &p.primitive {
                    egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                    egui::epaint::Primitive::Callback(_) | egui::epaint::Primitive::Clear(_) => 0,
                })
                .sum();
            (t1 - t0, t1.elapsed(), verts)
        }

        fn scenario(
            &mut self,
            name: &str,
            frames: usize,
            mut events: impl FnMut(usize) -> Vec<Event>,
        ) {
            let (mut ui, mut tess, mut verts) = (Vec::new(), Vec::new(), 0);
            for k in 0..frames {
                let (u, t, v) = self.frame(events(k));
                ui.push(u);
                tess.push(t);
                verts = v;
            }
            ui.sort();
            tess.sort();
            let total: Vec<Duration> = ui.iter().zip(&tess).map(|(a, b)| *a + *b).collect();
            let worst = total.iter().max().copied().unwrap_or_default();
            println!(
                "{name:<28} ui {:6.2} ms  tess {:6.2} ms  (median)  worst frame {:6.2} ms  {verts} vertices",
                ms(ui[ui.len() / 2]),
                ms(tess[tess.len() / 2]),
                ms(worst)
            );
        }
    }

    /// Not a test: the frames around a released stroke, timed (#795). Run
    /// with `--ignored --nocapture`; `LOCUS_PERF_FILE` names a drawing,
    /// `LOCUS_PERF_CURVES` makes a synthetic one of about that many curves.
    #[test]
    #[ignore = "a measurement"]
    #[allow(clippy::unwrap_used, clippy::print_stdout)]
    fn release_frame_795() {
        let msi = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let ctx = egui::Context::default();
        let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
        let mut rig = Rig {
            app,
            ctx,
            frame: eframe::Frame::_new_kittest(),
            clock: 0.0,
        };
        rig.app.settings.display.profiles = std::env::var("LOCUS_PERF_PROFILES").is_ok();
        let mut seed = 12345u64;
        let mut rnd = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) as f64) / f64::from(1u32 << 31)
        };
        let walk = |rnd: &mut dyn FnMut() -> f64, n: usize, cx: f64, cy: f64, r: f64| {
            let mut a = rnd() * std::f64::consts::TAU;
            let (mut x, mut y) = (cx + (rnd() - 0.5) * r, cy + (rnd() - 0.5) * r);
            let mut s = crate::views::canvas::paint::PaintStroke::default();
            s.mm_per_px = 0.1;
            for i in 0..n {
                a += (rnd() - 0.5) * 0.6;
                x = (x + a.cos() * 2.0).clamp(cx - r, cx + r);
                y = (y + a.sin() * 2.0).clamp(cy - r, cy + r);
                s.samples.push(locus_stroke::Sample {
                    pos: locus_geom::Vec2::new(x, y),
                    time: i as f64 * 0.01,
                    pressure: None,
                });
            }
            s
        };
        if let Ok(f) = std::env::var("LOCUS_PERF_FILE") {
            let doc = locus_doc::file::load(&std::fs::read_to_string(f).unwrap()).unwrap();
            rig.app.state.load(doc);
        } else if let Some(target) = std::env::var("LOCUS_PERF_TRACE")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            // Line art, thresholded and traced as the Trace dialog does:
            // thick wandering strokes on white, merged where they meet.
            let side = 2400usize;
            let picture = |strokes: usize, rnd: &mut dyn FnMut() -> f64| {
                let mut lum = vec![255u8; side * side];
                for _ in 0..strokes {
                    let (mut x, mut y) = (rnd() * side as f64, rnd() * side as f64);
                    let mut a = rnd() * std::f64::consts::TAU;
                    for _ in 0..40 {
                        a += (rnd() - 0.5) * 0.9;
                        let (nx, ny) = (x + a.cos() * 14.0, y + a.sin() * 14.0);
                        let (x0, x1) = (
                            (x.min(nx) - 3.0).max(0.0) as usize,
                            (x.max(nx) + 3.0).min(side as f64 - 1.0) as usize,
                        );
                        let (y0, y1) = (
                            (y.min(ny) - 3.0).max(0.0) as usize,
                            (y.max(ny) + 3.0).min(side as f64 - 1.0) as usize,
                        );
                        let (dx, dy) = (nx - x, ny - y);
                        let l2 = dx * dx + dy * dy;
                        for py in y0..=y1 {
                            for px in x0..=x1 {
                                let (qx, qy) = (px as f64 - x, py as f64 - y);
                                let t = ((qx * dx + qy * dy) / l2).clamp(0.0, 1.0);
                                let (ex, ey) = (qx - t * dx, qy - t * dy);
                                if ex * ex + ey * ey <= 6.25 {
                                    lum[py * side + px] = 0;
                                }
                            }
                        }
                        (x, y) = (nx, ny);
                    }
                }
                lum
            };
            let trace_it = |lum: &[u8]| {
                let rgba: Vec<u8> = lum.iter().flat_map(|&v| [v, v, v, 255]).collect();
                let mut budget = locus_trace::Budget::new(locus_trace::DEFAULT_STEPS);
                locus_trace::trace(
                    side as u32,
                    side as u32,
                    &rgba,
                    &locus_trace::Params::default(),
                    &locus_trace::Limits::default(),
                    &mut budget,
                )
                .unwrap()
            };
            let mut strokes = 400usize;
            let mut traced;
            loop {
                let lum = picture(strokes, &mut rnd);
                let t = Instant::now();
                traced = trace_it(&lum);
                println!(
                    "traced {strokes} strokes: {} pieces in {:.0} ms",
                    traced.segments(),
                    msi(t)
                );
                let got = traced.segments();
                if got + got / 20 >= target && got <= target + target / 10 {
                    break;
                }
                strokes = (strokes as f64 * target as f64 / got.max(1) as f64).max(10.0) as usize;
            }
            let paths = traced.groups.iter().map(|g| g.paths.len()).sum::<usize>();
            let w = |p: locus_geom::Vec2| locus_geom::Vec2::new(p.x * 0.25, -p.y * 0.25);
            let shapes: Vec<locus_doc::reference::ImportShape> = traced
                .groups
                .iter()
                .flat_map(|g| &g.paths)
                .flat_map(|p| &p.segments)
                .map(|s| match *s {
                    locus_trace::Seg::Line(a, b) => {
                        locus_doc::reference::ImportShape::Line { a: w(a), b: w(b) }
                    }
                    locus_trace::Seg::Cubic(a, b, c, d) => {
                        locus_doc::reference::ImportShape::Cubic {
                            a: w(a),
                            c1: w(b),
                            c2: w(c),
                            b: w(d),
                        }
                    }
                })
                .collect();
            rig.app.state.load(locus_doc::Document::new());
            let cmd = locus_doc::reference::shapes_command(
                rig.app.state.document(),
                "Trace",
                &[locus_doc::reference::ShapeGroup {
                    target: locus_doc::reference::ShapeTarget::NewLayer {
                        name: "Trace".to_owned(),
                        colour: [0, 0, 0],
                        operation: locus_doc::Operation::Draw,
                    },
                    shapes,
                }],
            )
            .unwrap();
            let t = Instant::now();
            rig.app.state.apply(&cmd).unwrap();
            println!("applied the trace (with detection) in {:.0} ms", msi(t));
            println!("traced paths {paths}");
            if std::env::var("LOCUS_PERF_SAMELAYER").is_ok() {
                let first = rig
                    .app
                    .state
                    .document()
                    .entities()
                    .iter()
                    .next()
                    .map(|(_, e)| e.layer);
                if let Some(l) = first {
                    rig.app.state.doc.active_layer = l;
                    println!("strokes go on the trace's own layer");
                }
            }
        } else if let Some(curves) = std::env::var("LOCUS_PERF_CURVES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            rig.app.state.load(locus_doc::Document::new());
            rig.app.state.set_tool(crate::tools::Tool::Paint);
            let t = Instant::now();
            while rig
                .app
                .state
                .document()
                .entities()
                .iter()
                .filter(|(_, e)| matches!(e.geom, locus_doc::Geom::Bezier { .. }))
                .count()
                < curves
            {
                let st = walk(&mut rnd, 1500, 0.0, 0.0, 200.0);
                rig.app.state.paint_commit(&st, 0.01);
            }
            rig.app.state.doc.sketcher.settle_regions();
            println!("built {curves} curves in {:.0} ms", msi(t));
        }
        let st = &rig.app.state;
        println!(
            "drawing: {} entities, {} regions",
            st.document().entities().len(),
            st.regions().len()
        );
        {
            // Select all regions on the whole drawing (#817).
            let t = Instant::now();
            let n = rig.app.state.select_regions(false);
            println!("select all regions: {n} in {:.1} ms", msi(t));
            for k in 0..3 {
                let t = Instant::now();
                rig.frame(vec![Event::PointerMoved(pos2(700.0 + k as f32, 400.0))]);
                println!("  frame with every region selected: {:.1} ms", msi(t));
            }
            // Panning and zooming with everything selected (#832): the kept
            // shade follows the view, and is made again once it rests.
            for k in 0..6 {
                let cam = &mut rig.app.state.view.camera;
                if k < 3 {
                    cam.center.x += 5.0;
                } else {
                    cam.pt_per_mm *= 1.08;
                }
                let t = Instant::now();
                rig.frame(vec![Event::PointerMoved(pos2(700.0, 400.0 + k as f32))]);
                println!("  frame while the view moves: {:.1} ms", msi(t));
            }
            for k in 0..2 {
                let t = Instant::now();
                rig.frame(vec![Event::PointerMoved(pos2(700.0, 410.0 + k as f32))]);
                println!("  frame once it rests: {:.1} ms", msi(t));
            }
            rig.app.state.clear_selection();
            for k in 0..3 {
                let t = Instant::now();
                rig.frame(vec![Event::PointerMoved(pos2(700.0 + k as f32, 401.0))]);
                println!("  frame with nothing selected: {:.1} ms", msi(t));
            }
        }
        {
            // A move of a small piece of the drawing: it re-detects at once.
            let ids: Vec<_> = rig
                .app
                .state
                .document()
                .entities()
                .iter()
                .map(|(id, _)| id)
                .take(40)
                .collect();
            for k in 0..3 {
                let t_plan = Instant::now();
                let plan = locus_doc::transform::transform(
                    rig.app.state.document(),
                    &ids,
                    locus_doc::transform::Transform::Move(locus_geom::Vec2::new(
                        2.0 + f64::from(k),
                        1.0,
                    )),
                    false,
                );
                let Ok(plan) = plan else { break };
                let planned = msi(t_plan);
                let t = Instant::now();
                rig.app.state.apply(&plan.command).unwrap();
                let a = msi(t);
                let t0 = Instant::now();
                rig.frame(vec![Event::PointerMoved(pos2(700.0, 400.0))]);
                let frame = msi(t0);
                let t_undo = Instant::now();
                rig.app.state.undo();
                println!(
                    "move #{k}: plan {planned:.1} ms, apply (detects) {a:.1} ms, next frame {frame:.1} ms, undo {:.1} ms",
                    msi(t_undo)
                );
            }
        }
        rig.app.state.request_fit();
        for _ in 0..30 {
            rig.frame(Vec::new());
        }
        let (lo, hi) = rig.app.state.bounds();
        let mid = (lo + hi) * 0.5;
        let span = (hi - lo) * 0.3;
        rig.app.state.set_tool(crate::tools::Tool::Paint);
        let canvas = pos2(700.0, 400.0);
        for mode in if std::env::var("LOCUS_PERF_NOONCE").is_ok() {
            vec!["deferred"]
        } else {
            vec!["deferred", "at once"]
        } {
            let trials: usize = std::env::var("LOCUS_PERF_TRIALS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5);
            for trial in 0..trials {
                let mut s = crate::views::canvas::paint::PaintStroke::default();
                s.mm_per_px = 0.1;
                for i in 0..80 {
                    let t = f64::from(i) / 79.0;
                    s.samples.push(locus_stroke::Sample {
                        pos: locus_geom::Vec2::new(
                            mid.x - span.x + 2.0 * span.x * t,
                            mid.y + span.y * (6.0 * t + trial as f64).sin(),
                        ),
                        time: f64::from(i) * 0.01,
                        pressure: None,
                    });
                }
                let d0 = rig.app.state.doc.sketcher.region_detections();
                let t = Instant::now();
                rig.app.state.paint_commit(&s, 0.01);
                let commit = msi(t);
                let settle = if mode == "at once" {
                    let t = Instant::now();
                    rig.app.state.doc.sketcher.settle_regions();
                    msi(t)
                } else {
                    0.0
                };
                let mut frames = Vec::new();
                for _ in 0..40 {
                    let t = Instant::now();
                    rig.frame(vec![Event::PointerMoved(canvas)]);
                    frames.push(msi(t));
                }
                let d1 = rig.app.state.doc.sketcher.region_detections();
                let (i_max, f_max) = frames
                    .iter()
                    .enumerate()
                    .fold((0, 0.0), |a, (i, v)| if *v > a.1 { (i, *v) } else { a });
                let med = {
                    let mut v = frames.clone();
                    v.sort_by(f64::total_cmp);
                    v[v.len() / 2]
                };
                println!(
                    "{mode:9} #{trial}: commit {commit:6.1} settle {settle:6.1} | frame1 {:6.1} frame2 {:6.1} | slowest {f_max:6.1} (frame {}) median {med:5.1} | detections {}",
                    frames[0],
                    frames[1],
                    i_max + 1,
                    d1 - d0
                );
                if trial == 0 && mode == "deferred" {
                    let t = Instant::now();
                    let _ = crate::views::objects::drawing_summary(
                        &rig.app.state,
                        crate::settings::Units::Mm,
                    );
                    let sum = msi(t);
                    let t = Instant::now();
                    let _ = crate::views::objects::objects(&rig.app.state).len();
                    let obj = msi(t);
                    let t = Instant::now();
                    rig.app.state.rebuild();
                    let rb = msi(t);
                    let t = Instant::now();
                    rig.app.state.refresh_machine();
                    let rm = msi(t);
                    println!(
                        "   alone: drawing_summary {sum:.2} objects() {obj:.2} rebuild() {rb:.2} refresh_machine {rm:.2}"
                    );
                }
                rig.app.state.undo();
                for _ in 0..3 {
                    rig.frame(Vec::new());
                }
            }
        }
    }

    #[test]
    #[ignore = "profiling harness; needs LOCUS_PROFILE_FILE"]
    fn frame_time_on_a_large_document() {
        let Some(path) = std::env::var_os("LOCUS_PROFILE_FILE") else {
            return;
        };
        let text = std::fs::read_to_string(path).unwrap();
        let t = Instant::now();
        let doc = locus_doc::file::load(&text).unwrap();
        println!("parse: {:.1} ms", ms(t.elapsed()));
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(2.0);
        let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
        let mut rig = Rig {
            app,
            ctx,
            frame: eframe::Frame::_new_kittest(),
            clock: 0.0,
        };
        let t = Instant::now();
        rig.app.state.load(doc);
        println!("open (state.load): {:.1} ms", ms(t.elapsed()));
        for _ in 0..5 {
            rig.frame(Vec::new());
        }
        let mid = pos2(640.0, 380.0);
        rig.scenario("idle", 20, |_| Vec::new());
        rig.scenario("hover (pointer moving)", 40, |k| {
            vec![Event::PointerMoved(pos2(300.0 + 15.0 * k as f32, 380.0))]
        });
        rig.scenario("pan (middle drag)", 40, |k| {
            let p = pos2(500.0 + 8.0 * k as f32, 380.0);
            let mut v = vec![Event::PointerMoved(p)];
            if k == 0 {
                v.push(Event::PointerButton {
                    pos: p,
                    button: PointerButton::Middle,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                });
            }
            if k == 39 {
                v.push(Event::PointerButton {
                    pos: p,
                    button: PointerButton::Middle,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                });
            }
            v
        });
        rig.scenario("zoom (wheel)", 40, |k| {
            vec![
                Event::PointerMoved(mid),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: vec2(0.0, if k < 20 { 1.0 } else { -1.0 }),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::NONE,
                    source: egui::MouseWheelSource::Wheel,
                },
            ]
        });
        // Box select from the canvas's empty margin (the fit pads content).
        let r = rig.app.state.view.rect;
        let from = r.min + vec2(6.0, 6.0);
        let to = r.center();
        rig.scenario("box select (drag)", 30, |k| {
            let p = from + (to - from) * (k as f32 / 29.0);
            let mut v = vec![Event::PointerMoved(p)];
            if k == 0 {
                v.push(Event::PointerButton {
                    pos: p,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                });
            }
            if k == 29 {
                v.push(Event::PointerButton {
                    pos: p,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                });
            }
            v
        });
        println!(
            "  box selected {} items",
            rig.app.state.selection.items.len()
        );
        rig.app.state.selection.items.clear();
        rig.app.state.rebuild();
        rig.app.state.select_all();
        rig.app.state.rebuild();
        rig.scenario("all selected, hover", 20, |k| {
            vec![Event::PointerMoved(pos2(300.0 + 15.0 * k as f32, 380.0))]
        });
        rig.app.state.selection.items.clear();
        rig.app.state.rebuild();

        // Edits and a point drag, on the document's own solver.
        let doc = rig.app.state.doc.sketcher.document().clone();
        let mut sk = locus_doc::Sketcher::new(doc.clone());
        let curve = doc
            .entities()
            .iter()
            .find(|(_, e)| !matches!(e.geom, locus_doc::Geom::Point { .. }))
            .map(|(i, _)| i)
            .unwrap();
        let mut times = Vec::new();
        for w in [0.5, 0.6, 0.7] {
            let t = Instant::now();
            sk.apply(&locus_doc::Command::SetStyle {
                entities: vec![curve],
                patch: locus_doc::style::StylePatch {
                    width: Some(w),
                    ..Default::default()
                },
            })
            .unwrap();
            times.push(t.elapsed());
        }
        times.sort();
        println!(
            "edit (restyle one curve): {:.1} ms (median of 3)",
            ms(times[1])
        );
        let t = Instant::now();
        sk.undo().unwrap();
        println!("undo: {:.1} ms", ms(t.elapsed()));
        let point = doc
            .entities()
            .iter()
            .find(|(_, e)| matches!(e.geom, locus_doc::Geom::Point { .. }))
            .map(|(i, _)| i)
            .unwrap();
        let at = doc.point_pos(point).unwrap();
        let t = Instant::now();
        sk.begin_drag(point).unwrap();
        let begin = t.elapsed();
        let mut frames = Vec::new();
        for k in 0..20 {
            let t = Instant::now();
            sk.drag_to(at + locus_geom::Vec2::new(0.1 * k as f64, 0.0))
                .unwrap();
            frames.push(t.elapsed());
        }
        frames.sort();
        let t = Instant::now();
        sk.end_drag().unwrap();
        println!(
            "drag a point: begin {:.1} ms, per frame {:.2} ms (median), release {:.1} ms",
            ms(begin),
            ms(frames[10]),
            ms(t.elapsed())
        );
        // The app's own rebuild after an edit (scene, selection, machine).
        let t = Instant::now();
        rig.app.state.rebuild();
        println!("app rebuild after an edit: {:.1} ms", ms(t.elapsed()));
    }
}

/// The copy after `--recover`, which another Locus starts this one with.
#[cfg(not(target_arch = "wasm32"))]
fn recovery_asked(args: impl Iterator<Item = String>) -> Option<std::path::PathBuf> {
    args.skip_while(|a| a != crate::file_io::RECOVER_FLAG)
        .nth(1)
        .map(std::path::PathBuf::from)
}

/// The first argument (after the program name) naming a drawing file (§10).
#[cfg(not(target_arch = "wasm32"))]
fn startup_file(args: impl Iterator<Item = String>) -> Option<std::path::PathBuf> {
    let mut args = args.skip(1);
    while let Some(a) = args.next() {
        // The data folder's path is never the file to open (#667), nor is a
        // recovery copy's (#928).
        if a == crate::data_dir::FLAG || a == crate::file_io::RECOVER_FLAG {
            args.next();
            continue;
        }
        let p = std::path::PathBuf::from(a);
        if locus_doc::file::is_drawing(&p) {
            return Some(p);
        }
    }
    None
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used)]
mod startup_tests {
    use super::startup_file;

    fn args(a: &[&str]) -> impl Iterator<Item = String> {
        a.iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn picks_the_drawing_and_skips_flags_and_program() {
        let got = startup_file(args(&["locus", "--stress", "dir/Plate.LOCUS", "b.locus"]));
        assert_eq!(got.unwrap().file_name().unwrap(), "Plate.LOCUS");
        assert!(startup_file(args(&["plate.locus"])).is_none()); // argv[0]
        assert!(startup_file(args(&["locus", "x.svg", "y.locusbrush"])).is_none());
        for name in ["a.lcs", "A.LCS", "a.locus"] {
            let got = startup_file(args(&["locus", name]));
            assert_eq!(got.unwrap().to_str(), Some(name));
        }
    }

    /// #667: `--data-dir` takes the next argument, even one named `.locus`.
    #[test]
    fn the_data_folder_is_not_the_file_to_open() {
        let got = startup_file(args(&["locus", "--data-dir", "t.locus", "b.locus"]));
        assert_eq!(got.unwrap().file_name().unwrap(), "b.locus");
        assert!(startup_file(args(&["locus", "--data-dir", "t.locus"])).is_none());
    }
}

/// The main window's maximized state, kept out of eframe's hands (#458).
///
/// eframe restores a maximized window by creating it maximized but hidden
/// (it stays hidden until the first frame is painted). On Windows, winit
/// maximizes with `ShowWindow(SW_MAXIMIZE)`, which shows the window, then
/// hides it again (`SW_HIDE`) because it should be invisible; eframe shows
/// it once more after the first frame. That show, hide, show is the flash
/// at startup. So eframe is told the window was not maximized (it then
/// restores it, hidden, at the size and place it had, which is the
/// maximized one), and Locus maximizes it once it is on screen, which
/// changes nothing visible.
#[cfg(not(target_arch = "wasm32"))]
mod main_window {
    /// Locus's own record: was the main window maximized?
    pub const MAXIMIZED_KEY: &str = "locus.window.maximized";
    /// eframe's key for its window settings (`epi_integration`).
    const EFRAME_WINDOW_KEY: &str = "window";

    /// Runs after eframe has stored its window settings (eframe saves those
    /// first, then calls `App::save`).
    pub fn save(storage: &mut dyn eframe::Storage, maximized: bool) {
        storage.set_string(MAXIMIZED_KEY, maximized.to_string());
        if let Some(w) = storage.get_string(EFRAME_WINDOW_KEY) {
            let restored = unmaximized(&w);
            if restored != w {
                storage.set_string(EFRAME_WINDOW_KEY, restored);
            }
        }
    }

    /// eframe's RON window settings with `maximized` cleared.
    pub fn unmaximized(ron: &str) -> String {
        ron.replace("maximized:true", "maximized:false")
            .replace("maximized: true", "maximized: false")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// egui 0.37 (#397) keeps the window's normal size apart from the
        /// maximized flag and saves only the main window's settings; the
        /// flag is still plain `maximized:true`, so it is still cleared.
        #[test]
        fn the_0_37_window_settings_are_still_unmaximized() {
            let saved = "(normal_geometry:(inner_position_pixels:Some((x:0.0,y:23.0)),outer_position_pixels:None,inner_size_points:Some((x:1280.0,y:777.0))),fullscreen:false,maximized:true)";
            let out = unmaximized(saved);
            assert!(
                out.contains("maximized:false") && !out.contains("maximized:true"),
                "{out}"
            );
            assert!(out.contains("normal_geometry"), "the size is kept: {out}");
        }

        #[test]
        fn the_saved_window_is_never_maximized_for_eframe() {
            let saved = "(inner_position_pixels:Some((x:0.0,y:23.0)),outer_position_pixels:Some((x:-8.0,y:-8.0)),fullscreen:false,maximized:true,inner_size_points:Some((x:1280.0,y:777.0)))";
            let out = unmaximized(saved);
            assert!(out.contains("maximized:false"), "{out}");
            assert_eq!(out.replace("maximized:false", "maximized:true"), saved);
            assert_eq!(unmaximized("(maximized: true)"), "(maximized: false)");
            assert_eq!(unmaximized("(maximized:false)"), "(maximized:false)");
        }
    }
}

/// The whole app, headless, clicked like a user (#621): each Inspector
/// control a test note names answers a real click. Debug builds only: the
/// tests find widgets by label, and egui records labels only with debug
/// assertions on (#743).
#[cfg(all(test, debug_assertions, not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used)]
mod clicks {
    use super::App;
    use crate::settings::Units;
    use crate::testutil::Cleared as _;
    use crate::tool::ToolEvent;
    use crate::tools::{Pick, Tool};
    use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
    use locus_geom::Vec2;

    const BLACK: [u8; 3] = [0, 0, 0];
    const TYPED: [u8; 3] = [0xd0, 0x30, 0x30];

    /// The middle of the control a screen reader calls `name` (#1070).
    fn control(rig: &mut Rig, name: &str) -> Pos2 {
        rig.ctx.enable_accesskit();
        let _ = rig.frame(Vec::new());
        let out = rig.frame(Vec::new());
        let tree = out.platform_output.accesskit_update.unwrap();
        let b = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(name))
            .and_then(|(_, n)| n.bounds())
            .unwrap_or_else(|| panic!("no {name}"));
        #[allow(clippy::cast_possible_truncation)]
        pos2(b.x0.midpoint(b.x1) as f32, b.y0.midpoint(b.y1) as f32)
    }

    fn on_canvas(rig: &Rig, x: f64, y: f64) -> Pos2 {
        let view = &rig.app.state.view;
        let p = view.camera.to_screen(Vec2::new(x, y), view.rect);
        assert!(view.rect.contains(p), "({x}, {y}) is off the canvas: {p:?}");
        p
    }

    /// A part of the canvas with nothing drawn on it.
    fn empty_canvas(rig: &Rig) -> Pos2 {
        rig.app.state.view.rect.left_bottom() + vec2(30.0, -30.0)
    }

    /// Two black-filled squares, side by side, and their regions' keys.
    fn two_squares() -> (Rig, [locus_region::RegionKey; 2]) {
        use locus_doc::region_fill::RegionFill;
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (20.0, 20.0), (30.0, 0.0), (50.0, 20.0)] {
            rig.app.state.tool_event(
                ToolEvent::Click(Pick::free(Vec2::new(p.0, p.1))),
                None,
                Units::Mm,
            );
        }
        rig.app.state.set_tool(Tool::Select);
        let keys = [(10.0, 10.0), (40.0, 10.0)]
            .map(|(x, y)| rig.app.state.region_at(Vec2::new(x, y)).unwrap());
        for k in &keys {
            rig.app
                .state
                .apply_reporting(&locus_doc::Command::SetRegionFill {
                    regions: vec![k.clone()],
                    fill: Some(RegionFill {
                        fill: locus_doc::Fill::Colour(BLACK),
                        opacity: 1.0,
                        gradient: None,
                        halftone: None,
                    }),
                });
        }
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        (rig, keys)
    }

    fn fill_of(rig: &Rig, key: &locus_region::RegionKey) -> Option<[u8; 3]> {
        let doc = rig.app.state.document();
        doc.region_fill(key)
            .and_then(locus_doc::region_fill::RegionFill::painted)
    }

    fn steps(rig: &Rig) -> usize {
        rig.app.state.doc.sketcher.editor().undo_len()
    }

    /// Opens the colour well `well` and types #d03030 in its Hex box,
    /// without Enter.
    fn type_colour(rig: &mut Rig, well: &str) {
        let at = control(rig, well);
        rig.click(at);
        let hex = control(rig, "Hex colour code");
        rig.click(hex);
        rig.frame(vec![Event::Text("d03030".to_owned())]);
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
    }

    /// Region A selected, its Fill colour typed and not yet applied.
    fn held_fill() -> (Rig, [locus_region::RegionKey; 2], usize) {
        let (mut rig, keys) = two_squares();
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(keys[0].clone());
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let before = steps(&rig);
        type_colour(&mut rig, "Fill colour");
        assert!(!rig.app.state.tools.held.is_empty(), "held in the box");
        assert_eq!(fill_of(&rig, &keys[0]), Some(BLACK), "not applied yet");
        (rig, keys, before)
    }

    /// #1070: a colour typed and left by a click on the empty canvas goes to
    /// the region it was typed for, as one undo step.
    #[test]
    fn a_typed_fill_colour_survives_a_click_on_the_empty_canvas() {
        let (mut rig, keys, before) = held_fill();
        let at = empty_canvas(&rig);
        rig.click(at);
        assert!(rig.app.state.selection.regions.selected.is_empty());
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
        assert_eq!(fill_of(&rig, &keys[1]), Some(BLACK));
        assert_eq!(steps(&rig), before + 1, "one undo step");
        assert!(rig.app.state.tools.held.is_empty());
    }

    /// #1070: a click on another region gives the first the colour and leaves
    /// the second alone.
    #[test]
    fn a_typed_fill_colour_does_not_follow_the_click_to_another_region() {
        let (mut rig, keys, before) = held_fill();
        // A spot in the second region the colour pop-up doesn't cover.
        let drawing = rig.app.state.view.canvas_id.unwrap();
        let drawn_on = rig
            .ctx
            .viewport(|v| v.prev_pass.widgets.get(drawing).unwrap().layer_id);
        let at = (31..50)
            .flat_map(|x| (1..20).map(move |y| (f64::from(x), f64::from(y))))
            .map(|(x, y)| on_canvas(&rig, x, y))
            .find(|&p| rig.ctx.layer_id_at(p) == Some(drawn_on))
            .unwrap();
        rig.click(at);
        assert!(rig.app.state.selection.regions.selected.contains(&keys[1]));
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
        assert_eq!(fill_of(&rig, &keys[1]), Some(BLACK));
        assert_eq!(steps(&rig), before + 1);
    }

    /// #1070: the same for an object's stroke.
    #[test]
    fn a_typed_stroke_colour_survives_a_click_on_the_empty_canvas() {
        let (mut rig, _) = two_squares();
        let edge = rig.app.state.regions()[0].outer.edges[0].source;
        let id = locus_doc::EntityId::new(edge);
        rig.app.state.select_entities(&[id]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let stroke = |rig: &Rig| rig.app.state.document().entity(id).map(|e| e.style.stroke);
        let was = stroke(&rig);
        let before = steps(&rig);
        type_colour(&mut rig, "Stroke colour");
        assert_eq!(stroke(&rig), was, "not applied yet");
        let at = empty_canvas(&rig);
        rig.click(at);
        assert_eq!(stroke(&rig), Some(locus_doc::Stroke::Colour(TYPED)));
        assert_eq!(steps(&rig), before + 1);
    }

    /// #1070: the same for a gradient stop.
    #[test]
    fn a_typed_stop_colour_survives_a_click_on_the_empty_canvas() {
        use locus_doc::region_fill::RegionFill;
        let (mut rig, keys) = two_squares();
        rig.app
            .state
            .apply_reporting(&locus_doc::Command::SetRegionFill {
                regions: vec![keys[0].clone()],
                fill: Some(RegionFill {
                    fill: locus_doc::Fill::Colour(BLACK),
                    opacity: 1.0,
                    gradient: Some(Box::new(locus_doc::gradient::Gradient::linear_from(BLACK))),
                    halftone: None,
                }),
            });
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(keys[0].clone());
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let before = steps(&rig);
        type_colour(&mut rig, "Stop 1 colour");
        let at = empty_canvas(&rig);
        rig.click(at);
        let stop = rig
            .app
            .state
            .document()
            .region_fill(&keys[0])
            .and_then(|f| f.gradient.as_ref())
            .map(|g| g.stops[0].colour);
        assert_eq!(stop, Some(TYPED));
        assert_eq!(steps(&rig), before + 1);
    }

    /// #1070 leaves Esc as it was: it shuts the colour pop-up before the box
    /// sees it, and the typed colour stays (#1073).
    #[test]
    fn esc_shuts_the_colour_pop_up_and_the_typed_colour_stays() {
        let (mut rig, keys, before) = held_fill();
        rig.key(egui::Key::Escape, Modifiers::NONE);
        let at = empty_canvas(&rig);
        rig.click(at);
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
        assert_eq!(steps(&rig), before + 1);
        assert!(rig.app.state.tools.held.is_empty());
    }

    /// Region A selected, the Inspector in its own window with #d03030 to be
    /// typed in its Fill Hex box; and the queue of that window's input.
    fn floating_hex_box() -> (
        Rig,
        [locus_region::RegionKey; 2],
        std::rc::Rc<std::cell::RefCell<Vec<Event>>>,
    ) {
        use std::{cell::RefCell, rc::Rc};
        let (mut rig, keys) = two_squares();
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(keys[0].clone());
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        rig.ctx.set_embed_viewports(false);
        rig.ctx.enable_accesskit();
        let sent: Rc<RefCell<Vec<Event>>> = Rc::default();
        let tree: Rc<RefCell<Vec<(String, Pos2)>>> = Rc::default();
        let (queue, seen) = (sent.clone(), tree.clone());
        egui::Context::set_immediate_viewport_renderer(move |ctx, window| {
            let id = window.ids.this;
            let mut show = window.viewport_ui_cb;
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 700.0))),
                focused: true,
                events: queue.borrow_mut().drain(..).collect(),
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| show(ui)).cleared();
            if let Some(update) = out.platform_output.accesskit_update {
                #[allow(clippy::cast_possible_truncation)]
                let found = update.nodes.iter().filter_map(|(_, n)| {
                    let b = n.bounds()?;
                    let at = pos2(b.x0.midpoint(b.x1) as f32, b.y0.midpoint(b.y1) as f32);
                    Some((n.label()?.to_owned(), at))
                });
                *seen.borrow_mut() = found.collect();
            }
        });
        rig.app.undock(
            crate::layout::Tab::Inspector,
            Pos2::ZERO,
            vec2(640.0, 700.0),
        );
        rig.focused = false;
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        for name in ["Fill colour", "Hex colour code"] {
            let at = tree
                .borrow()
                .iter()
                .find(|(l, _)| l == name)
                .map(|(_, at)| *at)
                .unwrap_or_else(|| panic!("no {name}"));
            let button = |pressed| Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            for event in [Event::PointerMoved(at), button(true), button(false)] {
                sent.borrow_mut().push(event);
                rig.frame(Vec::new());
            }
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
        }
        (rig, keys, sent)
    }

    /// #1070: typed in the Inspector's own window, then a click on the empty
    /// canvas of the main one.
    #[test]
    fn a_colour_typed_in_the_floating_inspector_survives_a_main_window_click() {
        let (mut rig, keys, sent) = floating_hex_box();
        sent.borrow_mut().push(Event::Text("d03030".to_owned()));
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        assert!(!rig.app.state.tools.held.is_empty(), "held in the box");
        rig.focused = true;
        let at = empty_canvas(&rig);
        rig.click(at);
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
    }

    /// The same with no frame between: the text still waits for its window
    /// when the main window gets the press.
    #[test]
    fn a_colour_typed_in_the_floating_inspector_is_not_overtaken_by_a_main_click() {
        let (mut rig, keys, sent) = floating_hex_box();
        let at = empty_canvas(&rig);
        rig.focused = true;
        rig.frame(vec![Event::PointerMoved(at)]);
        sent.borrow_mut().push(Event::Text("d03030".to_owned()));
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        rig.frame(vec![button(true), button(false)]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
    }

    /// The main window still counts where the docked Inspector was as the
    /// Inspector: a Colours tile there must still go on top of a typed colour.
    #[test]
    fn a_scheme_colour_wins_over_one_typed_in_the_floating_inspector() {
        const PICKED: [u8; 3] = [0x2e, 0x9e, 0x44];
        let (mut rig, keys, sent) = floating_hex_box();
        rig.app.settings.library.schemes = vec![locus_export::library::LibScheme {
            uid: 1,
            name: "Greens".to_owned(),
            colours: vec![locus_export::library::LibColour {
                name: String::new(),
                rgb: PICKED,
            }],
        }];
        rig.app.toggle_tab(crate::layout::Tab::Colours);
        sent.borrow_mut().push(Event::Text("d03030".to_owned()));
        rig.focused = true;
        for _ in 0..8 {
            rig.frame(Vec::new());
        }
        assert!(!rig.app.state.tools.held.is_empty(), "held in the box");
        let tile = control(&mut rig, "Colour 1, #2e9e44");
        rig.click(tile);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert_eq!(fill_of(&rig, &keys[0]), Some(PICKED));
        // And stays on top when the box, still open in its window, is left.
        sent.borrow_mut().push(Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        rig.focused = false;
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert_eq!(fill_of(&rig, &keys[0]), Some(PICKED));
    }

    /// #1070: Ctrl+S from inside the box saves what was typed.
    #[test]
    fn saving_from_the_hex_box_writes_the_typed_colour() {
        let (mut rig, keys, _) = held_fill();
        let path = std::env::temp_dir().join(format!("locus-1070-{}.lcs", std::process::id()));
        rig.app.files.set_path(path.clone());
        rig.key(egui::Key::S, Modifiers::COMMAND);
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let saved = locus_doc::file::load(&text).unwrap();
        assert_eq!(
            saved
                .region_fill(&keys[0])
                .and_then(locus_doc::region_fill::RegionFill::painted),
            Some(TYPED)
        );
    }

    /// #1070: a held edit counts as a change, so New asks first; the new
    /// drawing starts with none.
    #[test]
    fn new_asks_about_a_held_edit_and_starts_with_none() {
        let (mut rig, keys, _) = held_fill();
        rig.app.state.view.shell.push(crate::actions::Shell::New);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED), "applied, then asked");
        let leave = control(&mut rig, "Don't save");
        rig.click(leave);
        assert!(rig.app.state.document().entities().is_empty());
        assert!(rig.app.state.tools.held.is_empty());
    }

    /// #1070: a drawing loaded over a held edit doesn't get it.
    #[test]
    fn loading_a_drawing_drops_a_held_edit() {
        let (mut rig, _, _) = held_fill();
        rig.app.state.load(locus_doc::Document::new());
        assert!(rig.app.state.tools.held.is_empty());
    }

    /// #1070: Undo with an edit held applies it and takes it back; Redo
    /// brings it.
    #[test]
    fn undo_with_an_edit_held_takes_that_edit_back() {
        let (mut rig, keys, before) = held_fill();
        rig.app.state.undo();
        assert_eq!(fill_of(&rig, &keys[0]), Some(BLACK));
        assert_eq!(steps(&rig), before);
        rig.app.state.redo();
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
    }

    /// #1070: the recovery copy and the autosave get a held edit, once it
    /// has waited a moment.
    #[test]
    fn a_held_edit_left_waiting_is_applied_for_the_recovery_copy() {
        let (mut rig, keys, before) = held_fill();
        let ctx = rig.ctx.clone();
        let wait = |rig: &mut Rig, seconds: f64| {
            rig.clock += seconds;
            rig.frame(Vec::new());
            rig.app.state.flush_waiting_edits(&ctx);
        };
        wait(&mut rig, 0.0);
        assert_eq!(fill_of(&rig, &keys[0]), Some(BLACK), "not straight away");
        // Typing again starts the wait again.
        wait(&mut rig, 4.0);
        rig.key(egui::Key::A, Modifiers::COMMAND);
        rig.frame(vec![Event::Text("30d030".to_owned())]);
        wait(&mut rig, 0.0);
        wait(&mut rig, 4.0);
        assert_eq!(fill_of(&rig, &keys[0]), Some(BLACK), "still typing");
        wait(&mut rig, 2.0);
        assert_eq!(fill_of(&rig, &keys[0]), Some([0x30, 0xd0, 0x30]));
        assert_eq!(steps(&rig), before + 1, "one undo step");
    }

    /// #1070: a number typed in a box and left by a click on the canvas.
    #[test]
    fn a_typed_width_survives_a_click_on_the_empty_canvas() {
        let (mut rig, _) = two_squares();
        let id = locus_doc::EntityId::new(rig.app.state.regions()[0].outer.edges[0].source);
        rig.app.state.select_entities(&[id]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let before = steps(&rig);
        let at = control(&mut rig, "Width");
        rig.click(at);
        rig.frame(vec![Event::Text("2".to_owned())]);
        let at = empty_canvas(&rig);
        rig.click(at);
        let width = rig.app.state.document().entity(id).map(|e| e.style.width);
        assert_eq!(width, Some(2.0));
        assert_eq!(steps(&rig), before + 1);
    }

    /// #1070: the same for a fill's opacity.
    #[test]
    fn a_typed_opacity_survives_a_click_on_the_empty_canvas() {
        let (mut rig, keys) = two_squares();
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(keys[0].clone());
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let before = steps(&rig);
        let at = control(&mut rig, "Fill opacity");
        rig.click(at);
        rig.frame(vec![Event::Text("40".to_owned())]);
        let at = empty_canvas(&rig);
        rig.click(at);
        let opacity = rig
            .app
            .state
            .document()
            .region_fill(&keys[0])
            .map(|f| f.opacity);
        assert_eq!(opacity, Some(0.4));
        assert_eq!(steps(&rig), before + 1);
    }

    /// #1070: hiding the layer with the edit still in its box.
    #[test]
    fn a_typed_fill_colour_survives_hiding_its_layer() {
        let (mut rig, keys, before) = held_fill();
        let layer = locus_doc::Document::default_layer();
        let name = rig
            .app
            .state
            .document()
            .layer(layer)
            .map(|l| format!("{}: visible", l.name))
            .unwrap();
        let eye = control(&mut rig, &name);
        rig.click(eye);
        assert!(!rig.app.state.document().layer(layer).unwrap().visible);
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
        assert_eq!(steps(&rig), before + 2, "the eye, and the colour");
    }

    /// Two overlapping squares joined into one shape.
    fn joined() -> Rig {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (20.0, 20.0), (10.0, 10.0), (30.0, 30.0)] {
            rig.app.state.tool_event(
                ToolEvent::Click(Pick::free(Vec2::new(p.0, p.1))),
                None,
                Units::Mm,
            );
        }
        rig.app.state.set_tool(Tool::Select);
        let a = rig.app.state.region_at(Vec2::new(5.0, 5.0)).unwrap();
        let b = rig.app.state.region_at(Vec2::new(25.0, 25.0)).unwrap();
        rig.app.state.selection.regions.selected.insert(a);
        rig.app.state.start_combine(locus_region::BoolOp::Union);
        rig.app.state.combine_click(Some(b));
        rig.app.state.finish_combine();
        rig.app.state.selection.regions.selected.clear();
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        rig
    }

    fn outline_of(rig: &Rig) -> Option<locus_doc::Stroke> {
        let doc = rig.app.state.document();
        doc.booleans()
            .values()
            .next()
            .and_then(|b| b.result.as_ref())
            .map(|r| r.style.stroke)
    }

    fn type_outline_colour_and_leave(rig: &mut Rig) {
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let before = steps(rig);
        let was = outline_of(rig);
        type_colour(rig, "Stroke colour");
        assert_eq!(outline_of(rig), was, "not applied yet");
        let at = empty_canvas(rig);
        rig.click(at);
        assert_eq!(outline_of(rig), Some(locus_doc::Stroke::Colour(TYPED)));
        assert_eq!(steps(rig), before + 1);
    }

    /// #1070: a joined shape's outline, by its region.
    #[test]
    fn a_typed_outline_colour_survives_with_the_region_selected() {
        let mut rig = joined();
        let key = rig.app.state.region_at(Vec2::new(5.0, 5.0)).unwrap();
        rig.app.state.selection.regions.selected.insert(key);
        type_outline_colour_and_leave(&mut rig);
    }

    /// #1070: the same outline, by the lines that form it.
    #[test]
    fn a_typed_outline_colour_survives_with_its_lines_selected() {
        let mut rig = joined();
        let key = rig.app.state.region_at(Vec2::new(5.0, 5.0)).unwrap();
        let lines: Vec<locus_doc::EntityId> = rig
            .app
            .state
            .regions()
            .iter()
            .find(|r| r.key == key)
            .unwrap()
            .outer
            .edges
            .iter()
            .map(|e| locus_doc::EntityId::new(e.source))
            .collect();
        rig.app.state.select_entities(&lines);
        type_outline_colour_and_leave(&mut rig);
    }

    /// #1070: a colour typed with the Export window open is in the file that
    /// window's button writes.
    #[test]
    fn a_typed_fill_colour_is_in_what_the_export_window_writes() {
        let (mut rig, keys) = two_squares();
        rig.app
            .state
            .apply_reporting(&locus_doc::Command::SetLayerProps {
                id: locus_doc::Document::default_layer(),
                props: locus_doc::LayerProps {
                    operation: Some(locus_doc::Operation::Draw),
                    ..locus_doc::LayerProps::default()
                },
            });
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(keys[0].clone());
        rig.app.state.view.shell.push(crate::actions::Shell::Export);
        for _ in 0..8 {
            rig.frame(Vec::new());
        }
        type_colour(&mut rig, "Fill colour");
        assert_eq!(fill_of(&rig, &keys[0]), Some(BLACK), "not applied yet");
        let _ = crate::file_io::FileIo::test_exported();
        // The pop-up lies over the button, so press it as a screen reader
        // does, with the box still holding the keyboard.
        rig.ctx.enable_accesskit();
        let out = rig.frame(Vec::new());
        let tree = out.platform_output.accesskit_update.unwrap();
        let button = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Export…"))
            .unwrap()
            .0;
        rig.frame(vec![Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: button,
                data: None,
            },
        )]);
        for _ in 0..8 {
            rig.frame(Vec::new());
        }
        let written = crate::file_io::FileIo::test_exported();
        let svg = String::from_utf8_lossy(&written.first().unwrap().1).to_lowercase();
        assert!(svg.contains("#d03030"), "{svg}");
    }

    /// #1070: a jump forward in the History with an edit held ends the redo
    /// list, and goes nowhere else.
    #[test]
    fn a_history_jump_with_an_edit_held_keeps_the_edit() {
        let (mut rig, keys) = two_squares();
        let latest = steps(&rig);
        rig.app.state.undo();
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(keys[0].clone());
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        type_colour(&mut rig, "Fill colour");
        rig.app.state.history_go(latest);
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
        assert_eq!(fill_of(&rig, &keys[1]), None, "the undone fill stays gone");
        assert_eq!(steps(&rig), latest);
    }

    /// #1070: a tap, its press and release in one frame (touch, pen), with a
    /// number typed and not yet taken.
    #[test]
    fn a_typed_width_survives_a_tap_on_the_empty_canvas() {
        let (mut rig, _) = two_squares();
        let id = locus_doc::EntityId::new(rig.app.state.regions()[0].outer.edges[0].source);
        rig.app.state.select_entities(&[id]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let at = control(&mut rig, "Width");
        rig.click(at);
        rig.frame(vec![Event::Text("2".to_owned())]);
        let at = empty_canvas(&rig);
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        rig.frame(vec![Event::PointerMoved(at)]);
        rig.frame(vec![button(true), button(false)]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let width = rig.app.state.document().entity(id).map(|e| e.style.width);
        assert_eq!(width, Some(2.0));
    }

    /// #1070: within the Inspector a typed box is left as before, on the
    /// click: the number and what was clicked both take.
    #[test]
    fn a_typed_width_and_a_tick_in_the_inspector_both_take() {
        let (mut rig, _) = two_squares();
        let id = locus_doc::EntityId::new(rig.app.state.regions()[0].outer.edges[0].source);
        rig.app.state.select_entities(&[id]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let before = steps(&rig);
        let at = control(&mut rig, "Width");
        rig.click(at);
        rig.frame(vec![Event::Text("2".to_owned())]);
        let tick = control(&mut rig, "Show outline");
        rig.click(tick);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let style = rig
            .app
            .state
            .document()
            .entity(id)
            .map(|e| (e.style.width, e.style.stroke_off));
        assert_eq!(style, Some((2.0, true)));
        assert!((1..=2).contains(&(steps(&rig) - before)));
    }

    /// #1070: the dimension box is not the Inspector's, and a drag on the
    /// drawing does to it what it did before: the drawing takes the
    /// keyboard, and the box closes.
    #[test]
    fn a_drag_on_the_drawing_treats_the_dimension_box_as_before() {
        for button in [PointerButton::Middle, PointerButton::Primary] {
            let (mut rig, _) = two_squares();
            let id = locus_doc::EntityId::new(rig.app.state.regions()[0].outer.edges[0].source);
            rig.app.state.select_entities(&[id]);
            rig.app.state.start_dimension(crate::settings::Units::Mm);
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            assert!(rig.app.state.tools.dim_edit.is_some());
            let from = empty_canvas(&rig);
            let to = from + vec2(60.0, -40.0);
            let press = |pos, pressed| Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            };
            rig.frame(vec![Event::PointerMoved(from)]);
            rig.frame(vec![press(from, true)]);
            rig.frame(vec![Event::PointerMoved(to)]);
            rig.frame(vec![press(to, false)]);
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            assert!(rig.app.state.tools.dim_edit.is_none(), "{button:?}");
        }
    }

    /// #1070, #623: a scheme colour clicked while a Hex value is typed goes
    /// on top of it: the typed colour first, each once, to the selected shape.
    #[test]
    fn a_scheme_colour_clicked_with_a_typed_one_held_wins() {
        const PICKED: [u8; 3] = [0x2e, 0x9e, 0x44];
        let (mut rig, keys) = two_squares();
        rig.app.settings.library.schemes = vec![locus_export::library::LibScheme {
            uid: 1,
            name: "Greens".to_owned(),
            colours: vec![locus_export::library::LibColour {
                name: String::new(),
                rgb: PICKED,
            }],
        }];
        rig.app.toggle_tab(crate::layout::Tab::Colours);
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(keys[0].clone());
        for _ in 0..8 {
            rig.frame(Vec::new());
        }
        let before = steps(&rig);
        type_colour(&mut rig, "Fill colour");
        assert_eq!(fill_of(&rig, &keys[0]), Some(BLACK), "not applied yet");
        let tile = control(&mut rig, "Colour 1, #2e9e44");
        assert!(
            !matches!(rig.ctx.layer_id_at(tile), Some(l) if l.order == egui::Order::Foreground),
            "the colour pop-up covers the tile"
        );
        rig.click(tile);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert_eq!(fill_of(&rig, &keys[0]), Some(PICKED));
        assert_eq!(fill_of(&rig, &keys[1]), Some(BLACK));
        assert_eq!(steps(&rig), before + 2);
        rig.app.state.undo();
        assert_eq!(fill_of(&rig, &keys[0]), Some(TYPED));
    }

    /// #1070: a typed stop colour goes on before a gradient handle is dragged,
    /// so the drag keeps it and is its own step.
    #[test]
    fn a_typed_stop_colour_goes_on_before_a_handle_is_dragged() {
        use locus_doc::region_fill::RegionFill;
        let (mut rig, keys) = two_squares();
        rig.app
            .state
            .apply_reporting(&locus_doc::Command::SetRegionFill {
                regions: vec![keys[0].clone()],
                fill: Some(RegionFill {
                    fill: locus_doc::Fill::Colour(BLACK),
                    opacity: 1.0,
                    gradient: Some(Box::new(locus_doc::gradient::Gradient::linear_from(BLACK))),
                    halftone: None,
                }),
            });
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(keys[0].clone());
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let gradient = |rig: &Rig| {
            let fill = rig.app.state.document().region_fill(&keys[0]);
            fill.and_then(|f| f.gradient.clone()).unwrap()
        };
        let was = gradient(&rig);
        let before = steps(&rig);
        type_colour(&mut rig, "Stop 1 colour");
        // The linear gradient's far end, on the square's right side.
        let (from, to) = (on_canvas(&rig, 20.0, 10.0), on_canvas(&rig, 20.0, 18.0));
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        rig.frame(vec![Event::PointerMoved(from)]);
        rig.frame(vec![button(from, true)]);
        rig.frame(vec![Event::PointerMoved(to)]);
        rig.frame(vec![button(to, false)]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert_eq!(gradient(&rig).stops[0].colour, TYPED);
        assert_ne!(gradient(&rig).to, was.to, "the handle moved");
        assert_eq!(steps(&rig), before + 2);
        rig.app.state.undo();
        assert_eq!(gradient(&rig).stops[0].colour, TYPED);
        assert_eq!(gradient(&rig).to, was.to);
    }

    /// #1070: Delete with a typed colour still in its box: the colour first,
    /// so Undo brings the line back with it.
    #[test]
    fn a_typed_stroke_colour_goes_on_before_delete() {
        let (mut rig, _) = two_squares();
        let edge = rig.app.state.regions()[0].outer.edges[0].source;
        let id = locus_doc::EntityId::new(edge);
        rig.app.state.select_entities(&[id]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        type_colour(&mut rig, "Stroke colour");
        // The ribbon's MODIFY list, which the pop-up doesn't cover.
        let menu = control(&mut rig, "Modify group");
        rig.click(menu);
        // Its name ends with the shortcut.
        let out = rig.frame(Vec::new());
        let tree = out.platform_output.accesskit_update.unwrap();
        let (_, node) = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label().is_some_and(|l| l.starts_with("Delete")))
            .unwrap();
        let b = node.bounds().unwrap();
        #[allow(clippy::cast_possible_truncation)]
        let item = pos2(b.x0.midpoint(b.x1) as f32, b.y0.midpoint(b.y1) as f32);
        rig.click(item);
        assert!(rig.app.state.document().entity(id).is_none(), "deleted");
        rig.app.state.undo();
        let line = rig.app.state.document().entity(id).unwrap();
        assert_eq!(line.style.stroke, locus_doc::Stroke::Colour(TYPED));
    }

    /// #1070: a key pressed with the keyboard off the box (Tab has moved it
    /// on) applies what is still held before the key does anything.
    #[test]
    fn a_key_with_no_box_typing_applies_the_held_colour() {
        let (mut rig, _) = two_squares();
        let edge = rig.app.state.regions()[0].outer.edges[0].source;
        let id = locus_doc::EntityId::new(edge);
        rig.app.state.select_entities(&[id]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        type_colour(&mut rig, "Stroke colour");
        rig.key(egui::Key::Tab, Modifiers::NONE);
        assert!(!rig.app.state.tools.held.is_empty(), "still held");
        rig.key(egui::Key::Delete, Modifiers::NONE);
        assert!(rig.app.state.tools.held.is_empty());
        let line = rig.app.state.document().entity(id).unwrap();
        assert_eq!(line.style.stroke, locus_doc::Stroke::Colour(TYPED));
    }

    /// #891: at half width the Select tool's line is a whole sentence.
    #[test]
    fn the_select_hint_is_whole_at_half_width() {
        fn walk(s: &egui::Shape, out: &mut Vec<(bool, String)>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                egui::Shape::Text(t) if t.galley.job.text.starts_with("Click to select") => {
                    out.push((t.galley.elided, t.galley.job.text.clone()));
                }
                _ => {}
            }
        }
        let mut rig = Rig::new();
        // Narrower than half of 2560 by what a "Custom data folder" or the
        // MCP indicator takes from the line, which a test run has neither of.
        rig.size = vec2(1100.0, 800.0);
        rig.app.state.set_tool(Tool::Line);
        for p in [(0.0, 0.0), (20.0, 7.0)] {
            let at = Pick::free(Vec2::new(p.0, p.1));
            let click = ToolEvent::Click(at);
            rig.app.state.tool_event(click, None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.clear();
            for c in rig
                .frame(vec![Event::PointerMoved(pos2(500.0, 400.0))])
                .shapes
            {
                walk(&c.shape, &mut seen);
            }
        }
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(!seen[0].0, "cut short: {}", seen[0].1);
        assert!(rig.app.state.full_hint().contains("Alt-drag"));
    }

    /// #889: the line for colour left out of an export is whole at the
    /// default width, with a long layer name and with many layers.
    #[test]
    fn colour_left_out_fits_the_status_bar() {
        fn walk(s: &egui::Shape, out: &mut Vec<(bool, String)>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                egui::Shape::Text(t) if t.galley.job.text.starts_with("Exported") => {
                    out.push((t.galley.elided, t.galley.job.text.clone()));
                }
                _ => {}
            }
        }
        let long = "An uncommonly long layer name "
            .repeat(3)
            .trim_end()
            .to_owned();
        let wide = "W".repeat(60);
        let named = |name: &str| crate::file_io::LeftOut {
            short: format!("Colour left out: {name} is Engrave, not Draw."),
            name: Some(name.to_owned()),
            full: format!("All about {name}."),
        };
        let counted = |n: usize| crate::file_io::LeftOut {
            short: format!("Colour left out on {n} layers that aren't Draw."),
            name: None,
            full: "All about them.".to_owned(),
        };
        for (left, ends) in [
            (named("Layer 1"), "Layer 1 is Engrave, not Draw."),
            (named(&long), "… is Engrave, not Draw."),
            (named(&wide), "… is Engrave, not Draw."),
            (counted(12), "12 layers that aren't Draw."),
        ] {
            let mut rig = Rig::new();
            rig.size = vec2(1280.0, 800.0);
            for _ in 0..3 {
                rig.frame(vec![Event::PointerMoved(pos2(500.0, 400.0))]);
            }
            let full = left.full.clone();
            rig.app.state.say_left_out("Exported SVG", left);
            let mut seen = Vec::new();
            for _ in 0..3 {
                seen.clear();
                for c in rig.frame(Vec::new()).shapes {
                    walk(&c.shape, &mut seen);
                }
            }
            assert_eq!(seen.len(), 1, "{seen:?}");
            let (elided, text) = &seen[0];
            assert!(!elided && text.ends_with(ends), "{elided} {text}");
            assert_eq!(rig.app.state.full_hint(), format!("Exported SVG. {full}"));
        }
    }

    /// #913: in a window half a screen wide nothing in the top bar overlaps,
    /// and what is cut short still says the whole of itself.
    #[test]
    fn nothing_in_the_top_bar_overlaps_in_a_half_width_window() {
        for width in [1456.0, 760.0, 700.0, 640.0] {
            let mut rig = Rig::new();
            rig.size = vec2(width, 700.0);
            rig.ctx.enable_accesskit();
            let mut out = rig.frame(Vec::new());
            for _ in 0..8 {
                out = rig.frame(Vec::new());
            }
            let Some(tree) = out.platform_output.accesskit_update else {
                panic!("no AccessKit tree");
            };
            let mut bar: Vec<_> = tree
                .nodes
                .iter()
                .filter(|(_, n)| {
                    matches!(
                        n.role(),
                        egui::accesskit::Role::Button | egui::accesskit::Role::Label
                    )
                })
                .filter_map(|(_, n)| {
                    let b = n.bounds()?;
                    let name = n.label().or(n.value()).unwrap_or_default().to_owned();
                    (b.y1 <= 30.0).then_some((b.x0, b.x1, name))
                })
                .collect();
            bar.sort_by(|a, b| a.0.total_cmp(&b.0));
            for pair in bar.windows(2) {
                assert!(
                    pair[0].1 <= pair[1].0 + 0.5,
                    "{width}: {:?} {:?}",
                    pair[0],
                    pair[1]
                );
            }
            assert!(
                bar.iter().all(|n| n.1 <= f64::from(width)),
                "{width}: {bar:?}"
            );
            for said in ["LOCUS", "Untitled", "Machine profile", "mm"] {
                assert!(
                    bar.iter().any(|n| n.2.contains(said)),
                    "{width}: no {said} in {bar:?}"
                );
            }
        }
    }

    /// With the Sketch Palette out of sight the options bar opens only when
    /// it has something to carry: the Paint brush's settings, while the
    /// Inspector isn't showing them (#1016).
    #[test]
    #[allow(clippy::expect_used)]
    fn the_options_bar_is_never_empty() {
        use crate::layout::Tab;
        use egui::epaint::Shape;
        use egui_dock::{TabDestination, TabInsert};
        fn texts(rig: &mut Rig) -> Vec<(String, f32)> {
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
            rig.frame(Vec::new())
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    Shape::Text(t) => Some((t.galley.text().to_string(), t.pos.y)),
                    _ => None,
                })
                .collect()
        }
        // How far down the drawing starts: the bar pushes it.
        let top = |t: &[(String, f32)]| {
            // The last one: the ribbon has a SKETCH tab above the bar.
            t.iter().rfind(|(s, _)| s == "SKETCH").map(|(_, y)| *y)
        };
        let tools = [Tool::Select, Tool::Measure, Tool::Paint]
            .into_iter()
            .chain(Tool::DRAWING);
        for tool in tools {
            for layout in ["covered", "palette closed", "both closed"] {
                let mut rig = Rig::new();
                rig.app.state = crate::state::AppState::default();
                let without = top(&texts(&mut rig)).expect("the drawing's tab");
                match layout {
                    "covered" => {
                        let pal = rig.app.dock.find_tab(&Tab::Palette).expect("palette");
                        let insp = rig.app.dock.find_tab(&Tab::Inspector).expect("inspector");
                        rig.app.dock.move_tab(
                            insp,
                            TabDestination::Node(pal.node_path(), TabInsert::Append),
                        );
                        let insp = rig.app.dock.find_tab(&Tab::Inspector).expect("inspector");
                        rig.app.dock.set_active_tab(insp).expect("on show");
                    }
                    "palette closed" => rig.app.toggle_tab(Tab::Palette),
                    _ => {
                        rig.app.toggle_tab(Tab::Palette);
                        rig.app.toggle_tab(Tab::Inspector);
                    }
                }
                rig.app.state.set_tool(tool);
                let t = texts(&mut rig);
                let bar = top(&t).expect("the drawing's tab") > without;
                let wanted = tool == Tool::Paint && layout == "both closed";
                assert_eq!(bar, wanted, "{tool:?}, {layout}: {t:?}");
                if tool == Tool::Paint {
                    let shown = t.iter().filter(|(s, _)| s == "Speed affects width").count();
                    assert_eq!(shown, 1, "{layout}: {t:?}");
                }
                // A tool that grows options of its own must open the bar too.
                if tool != Tool::Paint {
                    let mut size = egui::Vec2::ZERO;
                    let _ = egui::Context::default()
                        .run_ui(egui::RawInput::default(), |ui| {
                            let own = ui.scope(|ui| rig.app.state.tool_options_ui(ui, false));
                            size = own.response.rect.size();
                        })
                        .cleared();
                    assert_eq!(size, egui::Vec2::ZERO, "{tool:?} has options");
                }
            }
        }
    }

    struct Rig {
        app: App,
        ctx: egui::Context,
        frame: eframe::Frame,
        clock: f64,
        /// Does the main window have the focus?
        focused: bool,
        size: egui::Vec2,
    }

    impl Rig {
        fn new() -> Self {
            let ctx = egui::Context::default();
            let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
            // Records each widget's kind and label, to find it by them.
            ctx.all_styles_mut(|s| s.debug.show_interactive_widgets = true);
            Self {
                app,
                ctx,
                frame: eframe::Frame::_new_kittest(),
                clock: 0.0,
                focused: true,
                size: vec2(1456.0, 819.0),
            }
        }

        fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
            self.raw_frame(events).cleared()
        }

        /// A frame with its texture changes still in it.
        fn raw_frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
            self.clock += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                time: Some(self.clock),
                events,
                focused: self.focused,
                ..Default::default()
            };
            let (app, frame) = (&mut self.app, &mut self.frame);
            self.ctx.run_ui(input, |ui| eframe::App::ui(app, ui, frame))
        }

        /// A press and a release at `p`, a frame apart, then a few frames.
        fn click(&mut self, p: Pos2) {
            let button = |pressed| Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(p)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            for _ in 0..3 {
                self.frame(vec![Event::PointerMoved(p + vec2(40.0, 40.0))]);
            }
        }

        /// Interactive widgets whose label is `label`, by kind.
        fn find(&self, kind: egui::Role, label: &str) -> Vec<Rect> {
            self.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(_, w)| w.iter())
                    .filter(|w| {
                        v.prev_pass.widgets.info(w.id).is_some_and(|i| {
                            i.role == kind && i.label.as_deref().unwrap_or("") == label
                        })
                    })
                    .map(|w| w.interact_rect)
                    .collect()
            })
        }

        /// Interactive widgets of any kind whose label starts with `label`.
        fn find_like(&self, label: &str) -> Vec<(String, Rect)> {
            self.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(_, w)| w.iter())
                    .filter_map(|w| {
                        let l = v.prev_pass.widgets.info(w.id)?.label.clone()?;
                        l.starts_with(label).then_some((l, w.interact_rect))
                    })
                    .collect()
            })
        }

        /// Open the Browser's Objects list, closed by default: a click on its
        /// heading, which is named with its count ("Objects, 2").
        fn open_objects(&mut self) {
            for _ in 0..3 {
                self.frame(Vec::new());
            }
            let heading = self.find_like("Objects, ");
            let Some((_, r)) = heading.first() else {
                panic!("no Objects heading");
            };
            self.click(r.center());
            for _ in 0..4 {
                self.frame(Vec::new());
            }
        }

        /// Every interactive widget under `p`.
        fn under(&self, p: Pos2) -> Vec<String> {
            self.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(l, w)| w.iter().map(move |w| (l, w)))
                    .filter(|(_, w)| w.interact_rect.contains(p) && w.sense != egui::Sense::hover())
                    .map(|(l, w)| {
                        let info = v.prev_pass.widgets.info(w.id);
                        format!(
                            "{:?} {:?} {:?} {:?}",
                            l.order, w.sense, w.interact_rect, info
                        )
                    })
                    .collect()
            })
        }
    }

    /// #844: a click that was waiting while Locus was busy reaches nothing
    /// once a question is asked, however soon after.
    #[test]
    fn a_click_that_arrives_as_a_question_opens_selects_nothing() {
        // `asked`: no question; asked as the click arrives; a frame before.
        for asked in [None, Some(0), Some(1)] {
            let mut rig = Rig::new();
            rig.app
                .state
                .apply_reporting(&locus_doc::Command::AddEntity {
                    layer: locus_doc::Document::default_layer(),
                    construction: false,
                    style: Default::default(),
                    geom: locus_doc::Geom::Point {
                        pos: Vec2::new(0.0, 0.0),
                    },
                });
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            let view = &rig.app.state.view;
            let p = view.camera.to_screen(Vec2::new(0.0, 0.0), view.rect);
            for _ in 0..3 {
                rig.frame(vec![Event::PointerMoved(p)]);
            }
            if let Some(before) = asked {
                let settings = &mut rig.app.settings;
                assert!(
                    rig.app
                        .state
                        .choose_profile(Some("lightburn".into()), settings)
                );
                for _ in 0..before {
                    rig.frame(Vec::new());
                }
            }
            let button = |pressed| Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            rig.frame(vec![button(true), button(false)]);
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
            let selected = rig.app.state.selected().len();
            assert_eq!(selected, usize::from(asked.is_none()), "{asked:?}");
        }
    }

    /// The shapes of a frame, one string each.
    fn painted(out: &egui::FullOutput) -> Vec<String> {
        out.shapes
            .iter()
            .filter(|s| !matches!(s.shape, egui::Shape::Noop))
            .map(|s| format!("{s:?}"))
            .collect()
    }

    fn button_at(p: Pos2, button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton {
            pos: p,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    /// #1041: a drawing on its way in changes nothing to look at until its
    /// box comes, which comes with its own dimming, and takes no input
    /// meanwhile.
    #[test]
    fn an_opening_drawing_paints_nothing_new_until_its_box() {
        use crate::file_io::work::test_hooks::{HOLD, THREADED};
        let dir = std::env::temp_dir().join(format!("locus-app-flash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("new.lcs");
        let empty = locus_doc::file::save(&locus_doc::Document::new()).unwrap();
        std::fs::write(&path, empty).unwrap();

        let mut rig = Rig::new();
        for _ in 0..30 {
            rig.frame(Vec::new());
        }
        let control = rig.find_like("Linetype")[0].1.center();
        // The rig's widget outlines would be drawn for a box still invisible.
        rig.ctx
            .all_styles_mut(|s| s.debug.show_interactive_widgets = false);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let before = painted(&rig.frame(Vec::new()));
        assert_eq!(before, painted(&rig.frame(Vec::new())));

        THREADED.set(true);
        let (go, wait) = std::sync::mpsc::channel();
        HOLD.set(Some(wait));
        rig.app.files.open_for_test(&mut rig.app.state, path);
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let inputs = [
            vec![Event::PointerMoved(control)],
            vec![button_at(control, PointerButton::Primary, true)],
            vec![button_at(control, PointerButton::Primary, false)],
            vec![key(egui::Key::L)],
            vec![key(egui::Key::Tab)],
            Vec::new(),
        ];
        for (k, events) in inputs.into_iter().enumerate() {
            let now = painted(&rig.frame(events));
            assert_eq!(now, before, "frame {k}");
            assert_eq!(rig.app.state.tool(), Tool::Select, "frame {k}");
        }
        // Until the box: the first frame that differs has it, and its
        // backdrop, over everything as it was.
        let boxed = (0..60)
            .map(|_| painted(&rig.frame(Vec::new())))
            .find(|now| *now != before)
            .unwrap();
        assert!(
            boxed.iter().any(|s| s.contains("Opening")),
            "no sign in {}",
            boxed.len()
        );
        let mut rest = boxed.iter();
        for shape in &before {
            assert!(rest.any(|s| s == shape), "changed under the box: {shape}");
        }

        go.send(()).unwrap();
        for _ in 0..200 {
            rig.frame(Vec::new());
            if !rig.app.files.is_opening() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!rig.app.files.is_opening());
        // egui forgets the box's layer a pass after it goes.
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        // Keys and the pointer both work again.
        rig.frame(vec![key(egui::Key::L)]);
        rig.frame(Vec::new());
        assert_eq!(rig.app.state.tool(), Tool::Line);
        let middle = rig.app.state.view.rect.center();
        rig.click(middle - vec2(60.0, 0.0));
        rig.click(middle + vec2(60.0, 0.0));
        assert!(!rig.app.state.document().entities().is_empty());
        THREADED.set(false);
    }

    /// A rig with a line from (0, 0) to (10, 0), and a place above and left
    /// of it on the screen and one below and right.
    fn boxing() -> (Rig, Pos2, Pos2) {
        let mut rig = Rig::new();
        rig.app.state.set_tool(Tool::Line);
        for p in [(0.0, 0.0), (10.0, 0.0)] {
            let at = Pick::free(Vec2::new(p.0, p.1));
            let click = ToolEvent::Click(at);
            rig.app.state.tool_event(click, None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let view = &rig.app.state.view;
        let from = view.camera.to_screen(Vec2::new(0.0, 0.0), view.rect) - vec2(40.0, 40.0);
        let to = view.camera.to_screen(Vec2::new(10.0, 0.0), view.rect) + vec2(40.0, 40.0);
        (rig, from, to)
    }

    fn start_box(rig: &mut Rig, from: Pos2, to: Pos2) {
        rig.frame(vec![Event::PointerMoved(from)]);
        rig.frame(vec![button_at(from, PointerButton::Primary, true)]);
        for k in 1..=3 {
            rig.frame(vec![Event::PointerMoved(from.lerp(to, k as f32 / 3.0))]);
        }
    }

    /// A middle button pan of `by` in the middle of a left drag at `at`;
    /// where the pointer is left.
    fn middle_pan(rig: &mut Rig, at: Pos2, by: egui::Vec2) -> Pos2 {
        rig.frame(vec![button_at(at, PointerButton::Middle, true)]);
        for k in 1..=3 {
            rig.frame(vec![Event::PointerMoved(at + by * (k as f32 / 3.0))]);
        }
        rig.frame(vec![button_at(at + by, PointerButton::Middle, false)]);
        rig.frame(Vec::new());
        at + by
    }

    fn release(rig: &mut Rig, at: Pos2) {
        rig.frame(vec![button_at(at, PointerButton::Primary, false)]);
        rig.frame(Vec::new());
    }

    /// #1044: the box outlasts a pan, keeps its start in the drawing
    /// through it and through a zoom, and selects when the left button goes.
    #[test]
    fn a_selection_box_outlasts_a_middle_button_pan_and_a_zoom() {
        for wheel in [false, true] {
            let (mut rig, from, to) = boxing();
            start_box(&mut rig, from, to);
            let start = rig.app.state.view.rubber.unwrap();
            let camera = rig.app.state.view.camera;
            let at = if wheel {
                rig.frame(vec![Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: vec2(0.0, 1.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::NONE,
                    source: egui::MouseWheelSource::Wheel,
                }]);
                for _ in 0..30 {
                    rig.frame(Vec::new());
                }
                to
            } else {
                // Twice: the second press finds no egui drag to join.
                let at = middle_pan(&mut rig, to, vec2(-30.0, -20.0));
                middle_pan(&mut rig, at, vec2(60.0, 40.0))
            };
            let view = &rig.app.state.view;
            assert_ne!(
                (view.camera.center, view.camera.pt_per_mm),
                (camera.center, camera.pt_per_mm),
                "{wheel}"
            );
            assert_eq!(view.rubber, Some(start), "{wheel}");
            assert!(rig.app.state.selected().is_empty());
            // Well past the line, wherever the zoom has put it.
            let end = view.camera.to_screen(Vec2::new(10.0, 0.0), view.rect) + vec2(40.0, 40.0);
            rig.frame(vec![Event::PointerMoved(end.max(at))]);
            release(&mut rig, end.max(at));
            assert!(rig.app.state.view.rubber.is_none(), "{wheel}");
            assert!(!rig.app.state.selected().is_empty(), "{wheel}");
        }
    }

    /// #1044: Esc and a lost focus drop the box, selecting nothing; a release
    /// off the canvas ends it and selects.
    #[test]
    fn a_selection_box_never_stays_behind() {
        for way in ["esc", "focus", "outside"] {
            let (mut rig, from, to) = boxing();
            start_box(&mut rig, from, to);
            assert!(rig.app.state.view.rubber.is_some());
            let mut end = to;
            match way {
                "esc" => {
                    rig.frame(vec![Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    }]);
                }
                "focus" => {
                    rig.focused = false;
                    rig.frame(Vec::new());
                }
                _ => {
                    end = pos2(rig.size.x + 50.0, rig.size.y + 50.0);
                    rig.frame(vec![Event::PointerMoved(end)]);
                    assert!(rig.app.state.view.rubber.is_some());
                }
            }
            release(&mut rig, end);
            assert!(rig.app.state.view.rubber.is_none(), "{way}");
            let selected = !rig.app.state.selected().is_empty();
            assert_eq!(selected, way == "outside", "{way}");
        }
    }

    /// #1044: a point, a shape, a brush stroke and a drawn shape carry on
    /// through a middle button pan, and end with the left button as one undo
    /// step.
    #[test]
    fn other_left_drags_outlast_a_middle_button_pan() {
        for what in ["point", "line", "stroke", "shape"] {
            let (mut rig, ..) = boxing();
            match what {
                "stroke" => rig.app.state.set_tool(Tool::Paint),
                "shape" => rig.app.state.set_tool(Tool::Bezier),
                _ => {}
            }
            rig.frame(Vec::new());
            let view = &rig.app.state.view;
            let world = match what {
                "point" => Vec2::new(10.0, 0.0),
                "line" => Vec2::new(5.0, 0.0),
                _ => Vec2::new(0.0, -8.0),
            };
            let from = view.camera.to_screen(world, view.rect);
            // The pen's first anchor, which the drag draws a curve from.
            if what == "shape" {
                rig.click(from - vec2(0.0, 150.0));
            }
            let steps = rig.app.state.doc.sketcher.editor().undo_len();
            let count = rig.app.state.document().entities().len();
            start_box(&mut rig, from, from + vec2(40.0, 30.0));
            assert!(rig.app.state.view.rubber.is_none(), "{what}");
            let at = middle_pan(&mut rig, from + vec2(40.0, 30.0), vec2(-30.0, 20.0));
            // Still going.
            let state = &rig.app.state;
            assert_eq!(state.doc.sketcher.editor().undo_len(), steps, "{what}");
            let going = match what {
                "stroke" => state.tools.paint_stroke.is_some(),
                "shape" => state.tools.pen.is_some(),
                "point" => state.tools.dragging,
                _ => state.tools.group.is_some() || state.tools.dragging,
            };
            assert!(going, "{what}");
            let end = at + vec2(20.0, 20.0);
            rig.frame(vec![Event::PointerMoved(end)]);
            release(&mut rig, end);
            let state = &rig.app.state;
            assert_eq!(state.doc.sketcher.editor().undo_len(), steps + 1, "{what}");
            assert!(state.tools.paint_stroke.is_none(), "{what}");
            assert!(state.tools.pen.is_none(), "{what}");
            assert!(
                state.tools.group.is_none() && !state.tools.dragging,
                "{what}"
            );
            let grew = state.document().entities().len() > count;
            assert_eq!(grew, matches!(what, "stroke" | "shape"), "{what}");
        }
    }

    /// #844: nor does a key that was waiting.
    #[test]
    fn a_key_that_arrives_as_a_question_opens_deletes_nothing() {
        for asked in [false, true] {
            let mut rig = Rig::new();
            rig.app
                .state
                .apply_reporting(&locus_doc::Command::AddEntity {
                    layer: locus_doc::Document::default_layer(),
                    construction: false,
                    style: Default::default(),
                    geom: locus_doc::Geom::Point {
                        pos: Vec2::new(0.0, 0.0),
                    },
                });
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            let view = &rig.app.state.view;
            let p = view.camera.to_screen(Vec2::new(0.0, 0.0), view.rect);
            rig.click(p);
            assert_eq!(rig.app.state.selected().len(), 1);
            if asked {
                let settings = &mut rig.app.settings;
                assert!(
                    rig.app
                        .state
                        .choose_profile(Some("lightburn".into()), settings)
                );
            }
            rig.frame(vec![Event::Key {
                key: egui::Key::Delete,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
            let left = rig.app.state.document().entities().len();
            assert_eq!(left, usize::from(asked), "asked: {asked}");
        }
    }

    /// #844: a question opened while the user was in a window of its own
    /// brings that window back however it is answered, and takes nothing
    /// from another program.
    #[test]
    fn a_window_covered_by_a_question_comes_back() {
        use std::{cell::Cell, rc::Rc};
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Then {
            Update,
            Keep,
            Escape,
            Enter,
            /// The greyed window was clicked while the question was open.
            Greyed,
            /// The answer opens a window of its own.
            Opens,
            /// A second question follows the first.
            Chain,
            /// Answered after the user left for another program.
            Away,
            /// The window was closed while the question was open.
            Closed,
            /// The user was in the main window, not the Export one.
            FromMain,
        }
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Window {
            Export,
            Preferences,
            Pane,
        }
        let all = [
            Then::Update,
            Then::Keep,
            Then::Escape,
            Then::Enter,
            Then::Greyed,
            Then::Opens,
            Then::Chain,
            Then::Away,
            Then::Closed,
            Then::FromMain,
        ];
        let windows = [Window::Export, Window::Preferences, Window::Pane];
        for (window, then) in windows.into_iter().flat_map(|w| all.map(|t| (w, t))) {
            let mut rig = Rig::new();
            rig.ctx.set_embed_viewports(false);
            let start = match window {
                Window::Export => "Export ",
                Window::Preferences => "Preferences",
                Window::Pane => "Inspector",
            };
            // The window under test, when drawn: its id, and has it focus?
            let export: Rc<Cell<Option<egui::ViewportId>>> = Rc::default();
            let in_export = Rc::new(Cell::new(false));
            let (seen, has_focus) = (export.clone(), in_export.clone());
            egui::Context::set_immediate_viewport_renderer(move |ctx, window| {
                let id = window.ids.this;
                let title = window.builder.title.clone().unwrap_or_default();
                let is_export = title.starts_with(start);
                if is_export {
                    seen.set(Some(id));
                }
                let mut show = window.viewport_ui_cb;
                let input = egui::RawInput {
                    viewport_id: id,
                    viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 700.0))),
                    focused: is_export && has_focus.get(),
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| show(ui)).cleared();
            });
            match window {
                Window::Export => rig.app.state.view.shell.push(crate::app::Shell::Export),
                Window::Preferences => rig.app.preferences.open(),
                Window::Pane => rig.app.undock(
                    crate::layout::Tab::Inspector,
                    Pos2::ZERO,
                    vec2(300.0, 300.0),
                ),
            }
            for _ in 0..4 {
                rig.frame(vec![]);
            }
            let id = export.get().unwrap_or_else(|| panic!("{window:?}"));
            // The user works in it, then a machine is picked there.
            rig.focused = then == Then::FromMain;
            in_export.set(then != Then::FromMain);
            for _ in 0..2 {
                rig.frame(vec![]);
            }
            let settings = &mut rig.app.settings;
            assert!(
                rig.app
                    .state
                    .choose_profile(Some("lightburn".into()), settings)
            );
            rig.frame(vec![]);
            assert!(rig.app.state.view.profile_offer.is_some());
            // The question brings the main window to the front.
            rig.focused = true;
            in_export.set(false);
            for _ in 0..3 {
                rig.frame(vec![]);
            }

            let mut second = rig.app.state.view.profile_offer.clone();
            let mut asked = 0;
            let mut count = |out: egui::FullOutput| {
                if let Some(w) = out.viewport_output.get(&id) {
                    asked += w
                        .commands
                        .iter()
                        .filter(|c| **c == egui::ViewportCommand::Focus)
                        .count();
                }
            };
            let button = |rig: &Rig, label: &str| {
                rig.find_like(label)
                    .first()
                    .unwrap_or_else(|| panic!("no {label} button"))
                    .1
                    .center()
            };
            let press = |p, pressed| Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            if then == Then::Greyed {
                in_export.set(true);
                rig.focused = false;
                count(rig.frame(vec![]));
                in_export.set(false);
                rig.focused = true;
                for _ in 0..3 {
                    count(rig.frame(vec![]));
                }
            }
            let key = |key| Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            match then {
                Then::Update
                | Then::Keep
                | Then::FromMain
                | Then::Greyed
                | Then::Opens
                | Then::Chain => {
                    let label = if then == Then::Update {
                        "Update 1"
                    } else {
                        "Keep as they are"
                    };
                    let p = button(&rig, label);
                    count(rig.frame(vec![Event::PointerMoved(p)]));
                    count(rig.frame(vec![press(p, true)]));
                    count(rig.frame(vec![press(p, false)]));
                    if then == Then::Opens {
                        rig.app.state.view.shell.push(crate::app::Shell::Profiles);
                    }
                    if then == Then::Chain {
                        // The second question opens as the first closes.
                        assert!(rig.app.state.view.profile_offer.is_none());
                        rig.app.state.view.profile_offer = second.take();
                        for _ in 0..3 {
                            count(rig.frame(vec![]));
                        }
                        assert_eq!(asked, 0, "{window:?}: not between the two");
                        let p = button(&rig, "Keep as they are");
                        let mut after = |out: egui::FullOutput| {
                            if let Some(w) = out.viewport_output.get(&id) {
                                asked += w
                                    .commands
                                    .iter()
                                    .filter(|c| **c == egui::ViewportCommand::Focus)
                                    .count();
                            }
                        };
                        after(rig.frame(vec![Event::PointerMoved(p)]));
                        after(rig.frame(vec![press(p, true)]));
                        after(rig.frame(vec![press(p, false)]));
                    }
                }
                Then::Escape => count(rig.frame(vec![key(egui::Key::Escape)])),
                Then::Enter => count(rig.frame(vec![key(egui::Key::Enter)])),
                Then::Away => {
                    rig.focused = false;
                    count(rig.frame(vec![]));
                    rig.app.state.view.profile_offer = None;
                }
                Then::Closed => {
                    match window {
                        Window::Export => rig.app.files.close_export(),
                        Window::Preferences => rig.app.preferences.close_window(),
                        Window::Pane => rig.app.windows.clear(),
                    }
                    rig.app.state.view.profile_offer = None;
                }
            }
            for _ in 0..4 {
                if let Some(w) = rig.frame(vec![]).viewport_output.get(&id) {
                    asked += w
                        .commands
                        .iter()
                        .filter(|c| **c == egui::ViewportCommand::Focus)
                        .count();
                }
            }
            assert!(
                rig.app.state.view.profile_offer.is_none(),
                "{window:?} {then:?}: answered"
            );
            let back = !matches!(
                then,
                Then::Opens | Then::Away | Then::Closed | Then::FromMain
            );
            assert_eq!(asked, usize::from(back), "{window:?} {then:?}");
        }
    }

    /// The ribbon's EXPORT button, with the Export window in OS windows of
    /// its own: it opens one, raises the one already open, and still works
    /// after an export has been written and the focus has come back.
    #[test]
    #[allow(clippy::expect_used)]
    fn the_export_button_opens_and_raises_the_window() {
        use std::{cell::Cell, rc::Rc};
        let mut rig = Rig::new();
        rig.ctx.set_embed_viewports(false);
        let shown: Rc<Cell<Option<egui::ViewportId>>> = Rc::default();
        let seen = shown.clone();
        egui::Context::set_immediate_viewport_renderer(move |ctx, window| {
            let id = window.ids.this;
            seen.set(Some(id));
            let mut show = window.viewport_ui_cb;
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 700.0))),
                focused: false,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| show(ui)).cleared();
        });
        for _ in 0..4 {
            rig.frame(vec![]);
        }
        let button = rig
            .find(egui::Role::Button, "EXPORT")
            .first()
            .copied()
            .expect("the button")
            .center();
        rig.click(button);
        let id = shown.get().expect("opened");

        // Open, and behind the main window.
        let press = |pressed| Event::PointerButton {
            pos: button,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let mut raised = 0;
        for events in [
            vec![Event::PointerMoved(button)],
            vec![press(true)],
            vec![press(false)],
            vec![],
            vec![],
        ] {
            if let Some(w) = rig.frame(events).viewport_output.get(&id) {
                raised += w
                    .commands
                    .iter()
                    .filter(|c| **c == egui::ViewportCommand::Focus)
                    .count();
            }
        }
        assert_eq!(raised, 1, "brought to the front");

        // Closed, a PNG written, then a click that arrives whole, in the
        // frame the focus comes back.
        rig.app.files.close_export();
        rig.app.state.view.shell.push(crate::app::Shell::ExportPng);
        for _ in 0..4 {
            rig.frame(vec![]);
        }
        rig.app.files.close_export();
        rig.focused = false;
        rig.frame(vec![Event::PointerGone]);
        rig.focused = true;
        shown.set(None);
        rig.frame(vec![Event::PointerMoved(button), press(true), press(false)]);
        for _ in 0..4 {
            rig.frame(vec![]);
        }
        assert!(shown.get().is_some(), "opened again");
    }

    /// #767: dropdowns on a small screen.
    mod small_windows {
        use super::*;
        use crate::layout::Tab;

        /// The labels of everything in the open View menu.
        fn view_entries(rig: &mut Rig) -> Vec<(String, Rect)> {
            let (layer, _) = open(rig, "View");
            rig.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .get_layer(layer)
                    .filter_map(|w| {
                        let label = v.prev_pass.widgets.info(w.id)?.label.clone()?;
                        (!label.is_empty()).then_some((label, w.rect))
                    })
                    .collect()
            })
        }

        /// #1053. A pane's title starts one entry only, whether or not a key
        /// follows it, and the Brushes entry carries its key.
        #[test]
        fn the_view_menu_names_nothing_twice() {
            let mut rig = sized(vec2(1456.0, 1400.0));
            let mut names: Vec<String> = view_entries(&mut rig)
                .into_iter()
                .map(|(label, _)| label)
                .collect();
            for tab in Tab::PANES {
                let listed = names.iter().filter(|l| l.starts_with(tab.title())).count();
                assert_eq!(listed, 1, "{}: {names:?}", tab.title());
            }
            assert!(names.iter().any(|l| l == "Brushes  (B)"), "{names:?}");
            assert!(
                names.iter().any(|l| l.starts_with("Fit to content")),
                "{names:?}"
            );
            let all = names.len();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), all, "{names:?}");
        }

        /// #1053: the one entry opens and closes the pane and the preview
        /// over the drawing together, also with the pane behind another tab.
        #[test]
        fn the_view_menu_tick_runs_the_machine_preview() {
            fn tick(rig: &mut Rig) {
                let entries = view_entries(rig);
                let Some((_, r)) = entries.iter().find(|(l, _)| l == "Machine preview") else {
                    panic!("{entries:?}");
                };
                rig.click(r.center());
                close(rig);
            }
            fn state(rig: &Rig) -> (bool, bool) {
                (
                    rig.app.state.machine_preview(),
                    rig.app.tab_on_show(Tab::MachinePreview),
                )
            }
            let mut rig = sized(vec2(1456.0, 1400.0));
            assert_eq!(state(&rig), (false, false));
            tick(&mut rig);
            assert_eq!(state(&rig), (true, true));
            tick(&mut rig);
            assert_eq!(state(&rig), (false, false));
            assert!(!rig.app.is_shown(Tab::MachinePreview));

            // Stacked behind the Inspector's tab.
            tick(&mut rig);
            let Some(at) = rig.app.dock.find_tab(&Tab::MachinePreview) else {
                panic!("no Machine preview");
            };
            rig.app.dock.remove_tab(at);
            let Some(other) = rig.app.dock.find_tab(&Tab::Inspector) else {
                panic!("no Inspector");
            };
            let Ok(leaf) = rig.app.dock.leaf_mut(other.node_path()) else {
                panic!("no leaf");
            };
            leaf.append_tab(Tab::MachinePreview);
            let Some(front) = rig.app.dock.find_tab(&Tab::Inspector) else {
                panic!("no Inspector");
            };
            assert!(rig.app.dock.set_active_tab(front).is_ok());
            settle(&mut rig);
            assert_eq!(state(&rig), (true, false));
            tick(&mut rig);
            assert_eq!(state(&rig), (false, false));
            assert!(!rig.app.is_shown(Tab::MachinePreview));
            tick(&mut rig);
            assert_eq!(state(&rig), (true, true));
        }

        /// The open menus and popups, outermost first.
        fn popups(rig: &Rig) -> Vec<(egui::LayerId, Rect)> {
            rig.ctx.memory(|m| {
                m.areas()
                    .visible_layer_ids()
                    .into_iter()
                    .filter(|l| l.order == egui::Order::Foreground)
                    .filter_map(|l| Some((l, m.area_rect(l.id)?)))
                    .collect()
            })
        }

        fn settle(rig: &mut Rig) {
            for _ in 0..8 {
                rig.frame(Vec::new());
            }
        }

        /// The lowest thing to click in `layer`, in sight or not: its id,
        /// and how much of it shows.
        fn last_entry(rig: &Rig, layer: egui::LayerId) -> (egui::Id, Rect) {
            let last = rig.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .get_layer(layer)
                    .filter(|w| w.sense.senses_click() && w.enabled && w.id != layer.id)
                    // An entry has a label; the menu's own background has none.
                    .filter(|w| {
                        let info = v.prev_pass.widgets.info(w.id);
                        info.is_some_and(|i| i.label.as_deref().is_some_and(|l| !l.is_empty()))
                    })
                    .max_by(|a, b| a.rect.bottom().total_cmp(&b.rect.bottom()))
                    .map(|w| (w.id, w.interact_rect))
            });
            let Some(last) = last else {
                panic!("nothing to click in the menu");
            };
            last
        }

        fn close(rig: &mut Rig) {
            egui::Popup::close_all(&rig.ctx);
            rig.ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            rig.app.state.close_marking();
            settle(rig);
        }

        fn open(rig: &mut Rig, label: &str) -> (egui::LayerId, Rect) {
            let found = rig.find_like(label);
            let Some((_, r)) = found.iter().find(|(_, r)| r.is_positive()) else {
                panic!("no {label} at {:?}", rig.size);
            };
            rig.click(r.center());
            settle(rig);
            let Some(p) = popups(rig).first().copied() else {
                panic!("{label} did not open at {:?}", rig.size);
            };
            p
        }

        fn sized(size: egui::Vec2) -> Rig {
            let mut rig = Rig::new();
            rig.size = size;
            rig.app.state.load(locus_doc::Document::new());
            settle(&mut rig);
            rig
        }

        const MENUS: [&str; 8] = [
            "File",
            "Edit",
            "View",
            "Help",
            "CREATE",
            "MODIFY",
            "CONSTRAIN",
            "INSPECT",
        ];

        #[test]
        fn menus_open_inside_the_window() {
            let mut wrong = Vec::new();
            for size in [
                vec2(1280.0, 720.0),
                vec2(1100.0, 450.0),
                vec2(1100.0, 320.0),
            ] {
                let mut rig = sized(size);
                let screen = Rect::from_min_size(Pos2::ZERO, size).expand(1.0);
                for label in MENUS {
                    let (_, r) = open(&mut rig, label);
                    if !screen.contains_rect(r) {
                        wrong.push(format!("{label} at {size:?}: {r:?}"));
                    }
                    close(&mut rig);
                }
            }
            assert!(wrong.is_empty(), "{wrong:#?}");
        }

        #[test]
        fn the_wheel_reaches_the_last_entry() {
            for label in ["View", "CREATE", "CONSTRAIN"] {
                let mut rig = sized(vec2(1100.0, 320.0));
                let (layer, r) = open(&mut rig, label);
                for _ in 0..12 {
                    rig.frame(vec![
                        Event::PointerMoved(r.center()),
                        Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Point,
                            delta: vec2(0.0, -300.0),
                            phase: egui::TouchPhase::Move,
                            modifiers: Modifiers::NONE,
                            source: egui::MouseWheelSource::Wheel,
                        },
                    ]);
                }
                settle(&mut rig);
                let (_, shown) = last_entry(&rig, layer);
                assert!(
                    shown.height() > 8.0 && shown.bottom() <= 321.0,
                    "{label}: {shown:?}"
                );
            }
        }

        /// #854: the entry with the ring is never left outside its list,
        /// however the keyboard got there, in every drop-down.
        #[test]
        fn the_ringed_entry_of_a_drop_down_is_in_view() {
            let keys = [
                ("Tab", egui::Key::Tab, Modifiers::NONE),
                ("Shift+Tab", egui::Key::Tab, Modifiers::SHIFT),
                ("Down", egui::Key::ArrowDown, Modifiers::NONE),
                ("Up", egui::Key::ArrowUp, Modifiers::NONE),
            ];
            let mut faults = Vec::new();
            let mut walked = 0;
            for size in [vec2(1456.0, 819.0), vec2(1100.0, 320.0)] {
                for export in [false, true] {
                    for nth in 0.. {
                        let mut rig = sized(size);
                        if export {
                            rig.app.state.view.shell.push(crate::app::Shell::Export);
                            for _ in 0..30 {
                                rig.frame(Vec::new());
                            }
                        }
                        let combos: Vec<Rect> = rig.ctx.viewport(|v| {
                            v.prev_pass
                                .widgets
                                .layer_ids()
                                .flat_map(|l| v.prev_pass.widgets.get_layer(l))
                                .filter(|w| {
                                    v.prev_pass
                                        .widgets
                                        .info(w.id)
                                        .is_some_and(|i| i.role == egui::Role::ComboBox)
                                })
                                .filter(|w| w.interact_rect.height() > 8.0)
                                .map(|w| w.interact_rect)
                                .collect()
                        });
                        let Some(at) = combos.get(nth) else {
                            break;
                        };
                        rig.click(at.center());
                        if popups(&rig).is_empty() {
                            continue;
                        }
                        walked += 1;
                        for (name, key, modifiers) in keys {
                            for press in 0..24 {
                                rig.key(key, modifiers);
                                for _ in 0..30 {
                                    rig.frame(Vec::new());
                                }
                                let r = rig
                                    .ctx
                                    .memory(|m| m.focused())
                                    .and_then(|f| rig.ctx.read_response(f));
                                if let Some(r) = r
                                    && r.layer_id.order == egui::Order::Foreground
                                    && r.interact_rect.height() < r.rect.height() - 0.5
                                {
                                    faults.push(format!(
                                        "{size:?} export {export} list {nth} {name} \
                                         {press}: {} of {}",
                                        r.interact_rect.height(),
                                        r.rect.height()
                                    ));
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            assert!(walked > 3, "only {walked} lists opened");
            assert!(faults.is_empty(), "{}", faults.join("\n"));
        }

        #[test]
        fn the_keyboard_reaches_the_last_entry() {
            let mut rig = sized(vec2(1100.0, 320.0));
            let (layer, _) = open(&mut rig, "CREATE");
            let (last, _) = last_entry(&rig, layer);
            for _ in 0..400 {
                if rig.ctx.memory(|m| m.has_focus(last)) {
                    break;
                }
                rig.key(egui::Key::Tab, Modifiers::NONE);
            }
            assert!(rig.ctx.memory(|m| m.has_focus(last)), "Tab never got there");
            settle(&mut rig);
            let (_, shown) = last_entry(&rig, layer);
            assert!(shown.height() > 8.0 && shown.bottom() <= 321.0, "{shown:?}");
        }

        /// The list under the marking ring is a dropdown too.
        #[test]
        fn the_marking_list_fits_a_short_window() {
            let mut rig = sized(vec2(1100.0, 340.0));
            let p = rig.app.state.view.rect.center();
            let button = |pressed| Event::PointerButton {
                pos: p,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            rig.frame(vec![Event::PointerMoved(p)]);
            rig.frame(vec![button(true)]);
            rig.frame(vec![button(false)]);
            settle(&mut rig);
            let id = egui::Id::unique("locus-marking-list");
            let Some(r) = rig.ctx.memory(|m| m.area_rect(id)) else {
                panic!("no list");
            };
            let canvas = rig.app.state.view.rect.expand(1.0);
            assert!(canvas.contains_rect(r), "{r:?} on {canvas:?}");
        }
    }

    /// #571: coming back to Locus by clicking Preferences looks at the
    /// library again, as clicking the main window does.
    #[test]
    fn focus_on_any_window_rechecks_the_library() {
        use std::{cell::Cell, rc::Rc};
        let mut rig = Rig::new();
        // Preferences in a window of its own, as on the desktop.
        rig.ctx.set_embed_viewports(false);
        let preferences = Rc::new(Cell::new(false));
        let has_focus = preferences.clone();
        egui::Context::set_immediate_viewport_renderer(move |ctx, window| {
            let id = window.ids.this;
            let mut show = window.viewport_ui_cb;
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(480.0, 560.0))),
                focused: has_focus.get(),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| show(ui)).cleared();
        });
        rig.app.preferences.open();
        rig.frame(vec![]);
        assert!(!rig.app.recheck, "nothing changed yet");

        // From the main window to another program, then to Preferences.
        rig.focused = false;
        rig.frame(vec![]);
        assert!(!rig.app.recheck, "in another program");
        preferences.set(true);
        rig.frame(vec![]);
        assert!(rig.app.recheck, "back in Preferences");
        rig.frame(vec![]);
        assert!(!rig.app.recheck, "once, not every frame");

        // To another program again, then to the main window.
        preferences.set(false);
        rig.frame(vec![]);
        rig.focused = true;
        rig.frame(vec![]);
        assert!(rig.app.recheck, "back in the main window");
    }

    /// #712: asking for a window that is already open, maybe behind the main
    /// one, brings it to the front: once, and only when asked.
    #[test]
    fn asking_for_an_open_window_brings_it_to_the_front() {
        use crate::{app::Shell, layout::Tab};
        let mut rig = Rig::new();
        // Windows of their own, as on the desktop.
        rig.ctx.set_embed_viewports(false);
        egui::Context::set_immediate_viewport_renderer(|ctx, window| {
            let id = window.ids.this;
            let mut show = window.viewport_ui_cb;
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 560.0))),
                focused: false,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| show(ui)).cleared();
        });
        // The titles that ask for the focus over a few frames.
        let run = |rig: &mut Rig| {
            let mut asked = Vec::new();
            for _ in 0..4 {
                for w in rig.frame(vec![]).viewport_output.into_values() {
                    if w.commands.contains(&egui::ViewportCommand::Focus) {
                        let title = w.builder.title.unwrap_or_default();
                        // It can't take the focus while it is hidden.
                        assert_eq!(w.builder.visible, Some(true), "{title}");
                        asked.push(title);
                    }
                }
            }
            asked
        };
        run(&mut rig);
        for (shell, title) in [
            (Shell::Preferences, "Preferences"),
            (Shell::Profiles, "Machine profiles"),
            (Shell::Export, "Export "),
            #[cfg(not(target_arch = "wasm32"))]
            (Shell::Mcp, "MCP server"),
        ] {
            for when in ["opening", "already open"] {
                rig.app.state.view.shell.push(shell);
                let got = run(&mut rig);
                assert_eq!(got.len(), 1, "{title}, {when}: {got:?}");
                assert!(got[0].starts_with(title), "{title}, {when}: {got:?}");
            }
            assert!(run(&mut rig).is_empty(), "{title}: not unasked");
        }

        // A pane in its own window, when something asks for it.
        rig.app
            .undock(Tab::Inspector, Pos2::ZERO, vec2(300.0, 300.0));
        assert!(run(&mut rig).is_empty(), "the pane is only undocked");
        rig.app
            .state
            .view
            .shell
            .push(Shell::ShowPane(Tab::Inspector));
        assert_eq!(run(&mut rig), ["Inspector - Locus"]);
    }

    /// egui 0.37 (#397), the #458 path: an OS dialog opens hidden on its
    /// first pass and shows on the next, and its contents are drawn on both,
    /// so it is never stuck invisible.
    #[test]
    fn a_dialog_opens_hidden_then_shows_and_is_drawn_on_both_passes() {
        use std::{cell::RefCell, rc::Rc};
        let mut rig = Rig::new();
        rig.ctx.set_embed_viewports(false);
        // For each pass of the dialog: visible?, and was its content drawn?
        type Pass = (Option<bool>, bool);
        let log: Rc<RefCell<Vec<Pass>>> = Rc::default();
        let seen = log.clone();
        egui::Context::set_immediate_viewport_renderer(move |ctx, window| {
            let id = window.ids.this;
            let mut show = window.viewport_ui_cb;
            let drawn = Rc::new(std::cell::Cell::new(false));
            let flag = drawn.clone();
            let input = egui::RawInput {
                viewport_id: id,
                viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(480.0, 560.0))),
                ..Default::default()
            };
            let _ = ctx
                .run_ui(input, |ui| {
                    flag.set(true);
                    show(ui);
                })
                .cleared();
            if window.builder.title.as_deref() == Some("Preferences") {
                seen.borrow_mut()
                    .push((window.builder.visible, drawn.get()));
            }
        });
        rig.app.preferences.open();
        for _ in 0..4 {
            rig.frame(vec![]);
        }
        let log = log.borrow();
        assert_eq!(log.first(), Some(&(Some(false), true)), "{log:?}");
        assert!(
            log[1..].iter().all(|e| *e == (Some(true), true)),
            "shown from the second pass: {log:?}"
        );
        assert!(log.len() >= 3, "{log:?}");
    }

    /// egui 0.36 (#397): a press that leaves the widget it started on counts
    /// as a drag. A press on a curve that is let go over another part of the
    /// window must end the canvas drag cleanly, not leave it running.
    #[test]
    fn a_press_on_a_curve_let_go_elsewhere_ends_the_drag() {
        use crate::settings::Units;
        use crate::tool::ToolEvent;
        use crate::tools::{Pick, Tool};
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (40.0, 30.0)] {
            let p = Vec2::new(p.0, p.1);
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        for _ in 0..3 {
            rig.frame(vec![]);
        }
        let r = rig.app.state.view.rect;
        let (lo, hi) = rig.app.state.bounds();
        rig.app.state.view.camera.fit(lo, hi, r);
        rig.frame(vec![]);
        let cam = rig.app.state.view.camera;
        let on_edge = cam.to_screen(Vec2::new((lo.x + hi.x) / 2.0, lo.y), r);
        let away = pos2(300.0, 60.0);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        rig.frame(vec![Event::PointerMoved(on_edge)]);
        rig.frame(vec![button(on_edge, true)]);
        for k in 1..=6 {
            let p = on_edge + (away - on_edge) * (k as f32 / 6.0);
            rig.frame(vec![Event::PointerMoved(p)]);
        }
        rig.frame(vec![button(away, false)]);
        for _ in 0..3 {
            rig.frame(vec![]);
        }
        assert!(!rig.app.state.tools.dragging, "the drag ended");
        // And the canvas still answers: a click on empty canvas clears.
        let empty = r.min + vec2(20.0, 20.0);
        rig.click(empty);
        assert!(rig.app.state.selection.items.is_empty());
    }

    /// #602 in the whole app: a boolean from an older file shows "Make it a
    /// shape"; clicking it makes the result a shape, and the "Keep sources"
    /// tick box then turns Keep sources on.
    #[test]
    fn make_it_a_shape_and_keep_sources_click() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (40.0, 30.0), (20.0, 10.0), (60.0, 50.0)] {
            let p = Vec2::new(p.0, p.1);
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        let keys: Vec<_> = rig
            .app
            .state
            .regions()
            .iter()
            .map(|r| r.key.clone())
            .collect();
        rig.app
            .state
            .apply_reporting(&locus_doc::Command::AddBoolean {
                boolean: locus_doc::Boolean {
                    op: locus_region::BoolOp::Union,
                    targets: keys,
                    tools: Vec::new(),
                    result: None,
                    follow: None,
                    picked: None,
                    old_search: false,
                },
            });
        rig.app.state.rebuild();
        let id = *rig.app.state.document().booleans().keys().next().unwrap();
        for _ in 0..4 {
            rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        }
        // Open the browser's Regions section (closed at first), as the
        // owner would.
        let section = rig.find(egui::Role::Label, "Regions");
        assert!(!section.is_empty(), "no Regions section");
        // Its arrow, left of the title, opens it.
        let r = section[0];
        rig.click(pos2(r.min.x - 10.0, r.center().y));
        // The browser is short at this size: scroll it down to the rows,
        // as the owner would.
        for _ in 0..3 {
            rig.frame(vec![
                Event::PointerMoved(r.center()),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -200.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::NONE,

                    source: egui::MouseWheelSource::Wheel,
                },
            ]);
        }
        for _ in 0..3 {
            rig.frame(vec![Event::PointerMoved(r.center())]);
        }
        let make = rig.find(egui::Role::Button, "Make it a shape");
        assert!(make.len() == 1 && make[0].height() > 0.0, "{make:?}");
        rig.click(make[0].center());
        let result = |rig: &Rig| rig.app.state.document().boolean(id).unwrap().result.clone();
        assert!(result(&rig).is_some_and(|r| !r.keep_sources));
        let keep = rig.find(egui::Role::CheckBox, "Keep sources");
        assert_eq!(keep.len(), 1, "no Keep sources tick box");
        rig.click(keep[0].center());
        assert!(result(&rig).is_some_and(|r| r.keep_sources));
    }

    /// #678: with nothing selected the Inspector shows the style drawing
    /// uses: an undone New brush reads "None", not "Missing brush", and
    /// showing it doesn't lose the brush, so Redo brings it back.
    #[test]
    fn the_inspector_shows_the_drawing_style() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app
            .state
            .brush_ask(&[], crate::views::brush_ui::Ask::New);
        rig.app.state.undo();
        for _ in 0..4 {
            rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        }
        // Every combo box's shown text; the Inspector's brush row is one.
        let combos: Vec<String> = rig.ctx.viewport(|v| {
            v.prev_pass
                .widgets
                .layers()
                .flat_map(|(_, w)| w.iter())
                .filter_map(|w| v.prev_pass.widgets.info(w.id))
                .filter(|i| i.role == egui::Role::ComboBox)
                .filter_map(|i| i.current_text_value.clone())
                .collect()
        });
        assert!(combos.iter().all(|t| t != "Missing brush"), "{combos:?}");
        assert!(combos.iter().any(|t| t == "None"), "{combos:?}");
        rig.app.state.redo();
        assert!(rig.app.state.drawing_style().line.brush.is_some());
    }

    /// #854: a Browser closed and opened again is as wide as it was at the
    /// start, so the layers' names still show.
    #[test]
    fn a_reopened_browser_is_as_wide_as_it_started() {
        for size in [vec2(1280.0, 800.0), vec2(1920.0, 1080.0)] {
            let mut rig = Rig::new();
            rig.size = size;
            let width = |rig: &mut Rig| {
                for _ in 0..4 {
                    rig.frame(Vec::new());
                }
                let dock = &rig.app.dock;
                let at = dock.find_tab(&crate::layout::Tab::Browser);
                at.and_then(|at| dock[at.surface][at.node].rect())
                    .map_or(0.0, |r| r.width())
            };
            let first = width(&mut rig);
            for round in 0..3 {
                rig.app.toggle_tab(crate::layout::Tab::Browser);
                assert_eq!(width(&mut rig), 0.0, "closed");
                rig.app.toggle_tab(crate::layout::Tab::Browser);
                let again = width(&mut rig);
                assert!(
                    (again - first).abs() < 2.0,
                    "{size:?} round {round}: {again} after {first}"
                );
            }
        }
    }

    impl Rig {
        fn key(&mut self, key: egui::Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                self.frame(vec![Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                }]);
            }
            for _ in 0..3 {
                self.frame(Vec::new());
            }
        }

        /// The focused widget's label, "" when nothing is focused; the
        /// drawing area, whose name is AccessKit-only, reads "Drawing".
        fn focused(&self) -> String {
            let id = self.ctx.memory(|m| m.focused());
            if id.is_some() && id == self.app.state.view.canvas_id {
                return "Drawing".to_owned();
            }
            self.ctx.viewport(|v| {
                id.and_then(|id| v.prev_pass.widgets.info(id))
                    .and_then(|i| i.label.clone())
                    .unwrap_or_default()
            })
        }

        fn with_a_selected_line() -> Self {
            let mut rig = Self::new();
            rig.app.state.load(locus_doc::Document::new());
            rig.app.state.set_tool(Tool::Line);
            for p in [Vec2::new(0.0, 0.0), Vec2::new(100.0, 0.0)] {
                rig.app
                    .state
                    .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            rig.app.state.set_tool(Tool::Select);
            rig.app.state.select_all();
            rig.app.state.rebuild();
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
            rig
        }
    }

    /// #874: a command window counts curves as curves, not their end points
    /// too; points alone are called points.
    #[test]
    fn a_command_window_does_not_count_points_as_curves() {
        use crate::modify_tool::{Modify, TransformMode};
        let mut rig = Rig::with_a_selected_line();
        let says = |rig: &mut Rig, tool: Modify| {
            rig.app.state.set_modify(tool);
            let mut out = rig.frame(Vec::new());
            for _ in 0..3 {
                out = rig.frame(Vec::new());
            }
            out.shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::epaint::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .filter(|t| {
                    let mut words = t.split(' ');
                    words.next().is_some_and(|n| n.parse::<usize>().is_ok())
                        && matches!(words.next(), Some("curve" | "curves" | "point" | "points"))
                })
                .collect::<Vec<_>>()
        };
        for tool in [Modify::Transform(TransformMode::Move), Modify::Mirror] {
            assert_eq!(says(&mut rig, tool), ["1 curve"], "{tool:?}");
        }
        let doc = rig.app.state.document();
        let points: Vec<_> = doc
            .entities()
            .iter()
            .map(|(id, _)| id)
            .filter(|id| doc.point_pos(*id).is_some())
            .collect();
        rig.app.state.selection.items.set_all(points);
        let tool = Modify::Transform(TransformMode::Move);
        // The Inspector says it too.
        let said = says(&mut rig, tool);
        assert!(!said.is_empty());
        assert!(said.iter().all(|t| t == "2 points"), "{said:?}");
    }

    /// #854: where the panes are, for the tests below.
    mod pane_places {
        use super::*;
        use crate::layout::Tab;
        use egui_dock::{DockState, NodeIndex};

        fn settle(rig: &mut Rig) {
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
        }

        /// A rig with a made-up arrangement of panes.
        fn arranged(dock: DockState<Tab>) -> Rig {
            let mut rig = Rig::new();
            settle(&mut rig);
            rig.app.dock = dock;
            settle(&mut rig);
            rig
        }

        /// A wide Browser alone on the left, and a right column of the
        /// palette, the Inspector with Parameters behind it, and Colours.
        fn parameters_on_the_right() -> DockState<Tab> {
            let mut dock = DockState::new(vec![Tab::Canvas]);
            let tree = dock.main_surface_mut();
            let [canvas, _] = tree.split_left(NodeIndex::root(), 0.42, vec![Tab::Browser]);
            let [_, right] = tree.split_right(canvas, 0.7, vec![Tab::Palette]);
            let [_, mid] = tree.split_below(right, 0.3, vec![Tab::Inspector, Tab::Parameters]);
            tree.split_below(mid, 0.6, vec![Tab::Colours]);
            dock
        }

        fn rect(rig: &Rig, tab: Tab) -> Rect {
            let Some(at) = rig.app.dock.find_tab(&tab) else {
                panic!("{tab:?} is not docked");
            };
            let Ok(leaf) = rig.app.dock.leaf(at.node_path()) else {
                panic!("{tab:?} is in no leaf");
            };
            leaf.rect
        }

        fn reopen(rig: &mut Rig, tab: Tab) {
            rig.app.toggle_tab(tab);
            settle(rig);
            assert!(!rig.app.is_shown(tab), "{tab:?} did not close");
            rig.app.toggle_tab(tab);
            settle(rig);
        }

        fn same(a: Rect, b: Rect) -> bool {
            (a.min - b.min).length() < 4.0 && (a.max - b.max).length() < 4.0
        }

        #[test]
        fn a_pane_alone_in_its_column_reopens_where_it_was() {
            let mut rig = arranged(parameters_on_the_right());
            let was = rect(&rig, Tab::Browser);
            reopen(&mut rig, Tab::Browser);
            let now = rect(&rig, Tab::Browser);
            assert!(same(was, now), "{was:?} then {now:?}");
        }

        #[test]
        fn a_pane_reopens_at_its_height_among_its_neighbours() {
            let mut dock = parameters_on_the_right();
            let tree = dock.main_surface_mut();
            let Some((palette, _)) = tree.find_tab(&Tab::Palette) else {
                panic!("no palette");
            };
            assert_eq!(palette.0 % 2, 1, "the upper half of its column");
            let mut rig = arranged(dock);
            for tab in [Tab::Palette, Tab::Colours, Tab::Inspector] {
                let was = rect(&rig, tab);
                reopen(&mut rig, tab);
                let now = rect(&rig, tab);
                assert!(same(was, now), "{tab:?}: {was:?} then {now:?}");
            }
        }

        #[test]
        fn a_pane_tabbed_with_others_reopens_among_them() {
            let mut rig = arranged(parameters_on_the_right());
            reopen(&mut rig, Tab::Parameters);
            let (a, b) = (rect(&rig, Tab::Parameters), rect(&rig, Tab::Inspector));
            assert!(same(a, b), "{a:?} and {b:?}");
        }

        #[test]
        fn a_pane_whose_place_has_gone_takes_its_own_side() {
            let mut rig = arranged(parameters_on_the_right());
            rig.app.toggle_tab(Tab::Palette);
            settle(&mut rig);
            rig.app.toggle_tab(Tab::Inspector);
            rig.app.toggle_tab(Tab::Parameters);
            rig.app.toggle_tab(Tab::Colours);
            settle(&mut rig);
            rig.app.toggle_tab(Tab::Palette);
            settle(&mut rig);
            let (pane, sketch) = (rect(&rig, Tab::Palette), rect(&rig, Tab::Canvas));
            assert!(pane.min.x > sketch.center().x, "{pane:?}, {sketch:?}");
            let share =
                pane.width() / (sketch.width() + pane.width() + rect(&rig, Tab::Browser).width());
            assert!((0.18..0.26).contains(&share), "{share}");
        }

        #[test]
        fn a_closed_pane_returns_to_its_place_after_a_restart() {
            let mut rig = arranged(parameters_on_the_right());
            let was = rect(&rig, Tab::Browser);
            rig.app.toggle_tab(Tab::Browser);
            settle(&mut rig);
            let Some(saved) = crate::layout::save(&rig.app.dock, &[], &rig.app.places) else {
                panic!("the layout can't be saved");
            };
            let loaded = crate::layout::load(Some(&saved), None, None, None);
            let mut next = arranged(loaded.dock);
            next.app.places = loaded.places;
            next.app.toggle_tab(Tab::Browser);
            settle(&mut next);
            let now = rect(&next, Tab::Browser);
            assert!(same(was, now), "{was:?} then {now:?}");
        }

        #[test]
        fn a_place_that_cannot_be_read_costs_only_itself() {
            let mut rig = arranged(parameters_on_the_right());
            let Some(saved) = crate::layout::save(&rig.app.dock, &[], &rig.app.places) else {
                panic!("the layout can't be saved");
            };
            let count = rig.app.places.len();
            settle(&mut rig);
            let broken = saved.replacen("\"index\":", "\"index\":-", 1);
            assert_ne!(broken, saved);
            let loaded = crate::layout::load(Some(&broken), None, None, None);
            assert_eq!(loaded.places.len(), count - 1);
            assert!(loaded.dock.find_tab(&Tab::Colours).is_some());
        }

        #[test]
        fn a_pane_dragged_to_the_other_side_keeps_its_width() {
            let mut dock = DockState::new(vec![Tab::Canvas]);
            let tree = dock.main_surface_mut();
            tree.split_left(NodeIndex::root(), 0.19, vec![Tab::Browser]);
            let mut rig = arranged(dock);
            let was = rect(&rig, Tab::Browser).width();
            let tabs = rig.find_like("BROWSER");
            let Some(from) = tabs.first().map(|t| t.1.center()) else {
                panic!("no tab button");
            };
            let sketch = rect(&rig, Tab::Canvas);
            // egui_dock's "drop to the right" button, beside the middle one.
            let to = sketch.center() + vec2(110.0, 0.0);
            let button = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            rig.frame(vec![Event::PointerMoved(from)]);
            rig.frame(vec![button(from, true)]);
            for step in 1..=10 {
                let at = from + (to - from) * (step as f32 / 10.0);
                rig.frame(vec![Event::PointerMoved(at)]);
            }
            for _ in 0..20 {
                rig.frame(vec![Event::PointerMoved(to)]);
            }
            rig.frame(vec![button(to, false)]);
            settle(&mut rig);
            let now = rect(&rig, Tab::Browser);
            assert!(
                now.min.x > rect(&rig, Tab::Canvas).min.x,
                "the drag did not move it: {now:?}"
            );
            assert!(
                (now.width() - was).abs() < 4.0,
                "{was} then {}",
                now.width()
            );
        }
    }

    /// #642: Ctrl+F6 and Ctrl+Shift+F6 walk the keyboard focus through the
    /// panes, each named, and round again; plain F6 still fits the view.
    #[test]
    fn ctrl_f6_walks_the_panes() {
        let mut rig = Rig::with_a_selected_line();
        let count = rig.app.dock.iter_all_tabs().count();
        assert!(count >= 3, "{count} panes");
        let mut seen = Vec::new();
        for _ in 0..count {
            rig.key(egui::Key::F6, Modifiers::CTRL);
            let name = rig.focused();
            assert!(name.ends_with(" pane") || name == "Drawing", "{name:?}");
            seen.push(name);
        }
        let mut each = seen.clone();
        each.sort();
        each.dedup();
        assert_eq!(each.len(), count, "every pane once: {seen:?}");
        rig.key(egui::Key::F6, Modifiers::CTRL);
        assert_eq!(rig.focused(), seen[0], "and round again");
        rig.key(egui::Key::F6, Modifiers::CTRL.plus(Modifiers::SHIFT));
        assert_eq!(rig.focused(), seen[count - 1], "Shift goes back");
        // The stop is first: Tab enters the pane.
        if rig.focused().ends_with(" pane") {
            rig.key(egui::Key::Tab, Modifiers::NONE);
            assert!(!rig.focused().ends_with(" pane"), "{:?}", rig.focused());
        }
    }

    /// The a12 run: with the canvas focused through Ctrl+F6 (not by the
    /// test asking for it), the arrows reach it, and a click on
    /// the canvas focuses it too.
    #[test]
    fn the_canvas_keys_work_after_ctrl_f6_and_after_a_click() {
        let mut rig = Rig::with_a_selected_line();
        // Nothing selected: the arrows pan (with a selection they nudge).
        rig.app.state.selection.items.set_all([]);
        rig.frame(Vec::new());
        for _ in 0..8 {
            if rig.focused() == "Drawing" {
                break;
            }
            rig.key(egui::Key::F6, Modifiers::CTRL);
        }
        assert_eq!(rig.focused(), "Drawing");
        let home = rig.app.state.view.camera;
        rig.key(egui::Key::ArrowRight, Modifiers::NONE);
        assert!(
            rig.app.state.view.camera.center != home.center,
            "the view pans"
        );
        // Another pane, then a click on the canvas.
        rig.key(egui::Key::F6, Modifiers::CTRL);
        assert_ne!(rig.focused(), "Drawing");
        rig.click(pos2(700.0, 400.0));
        assert_eq!(rig.focused(), "Drawing", "a click focuses it");
    }

    /// The line `with_a_selected_line` draws, as a screen point.
    fn line_point(rig: &Rig) -> Pos2 {
        let (cam, rect) = (rig.app.state.view.camera, rig.app.state.view.rect);
        cam.to_screen(Vec2::new(50.0, 0.0), rect)
    }

    /// #847: every window and short message, opened and closed by each way
    /// there is, three times over. One thing remembered from the last
    /// opening is enough to leave the keyboard nowhere.
    mod every_window {
        use super::*;
        use crate::actions::Shell;
        use egui::{Key, ViewportId};
        use std::{cell::RefCell, rc::Rc};

        /// What the window system does: keys go to the window with the
        /// focus, a new window takes it, and `Focus` moves it. A window
        /// that closes leaves it with nobody.
        #[derive(Default)]
        struct Host {
            focus: Option<ViewportId>,
            /// This frame's own windows: id, title, the focused control.
            drawn: Vec<(ViewportId, String, Option<String>)>,
            before: Vec<ViewportId>,
            keys: Vec<Event>,
            close: Option<ViewportId>,
            /// The main window's focused control.
            root: String,
            /// Windows is slow to give a new window the focus: nothing moves
            /// it while this is set.
            slow: bool,
            /// As winit on Windows: bringing the main window over another
            /// sends it an Alt press (`force_window_active`).
            alt: bool,
        }

        struct Desk {
            rig: Rig,
            host: Rc<RefCell<Host>>,
        }

        #[derive(Clone, Copy, Debug)]
        enum By {
            Esc,
            Cancel,
            CloseButton,
        }

        /// A window of its own, by the start of its title, or a message over
        /// the main window.
        #[derive(Clone, Copy)]
        enum Kind {
            Window(&'static str),
            Message,
        }

        struct Case {
            name: &'static str,
            kind: Kind,
            /// The button that leaves without doing anything.
            cancel: Option<&'static str>,
            open: fn(&mut Desk),
        }

        impl Desk {
            fn new() -> Self {
                let mut rig = Rig::new();
                rig.ctx.enable_accesskit();
                rig.ctx.set_embed_viewports(false);
                let _ = rig.app.state.apply(&locus_doc::Command::AddLayer {
                    name: "Layer 2".to_owned(),
                    colour: [200, 60, 40],
                    operation: locus_doc::Operation::Draw,
                });
                let host = Rc::new(RefCell::new(Host {
                    focus: Some(ViewportId::ROOT),
                    ..Host::default()
                }));
                let shared = host.clone();
                egui::Context::set_immediate_viewport_renderer(move |ctx, child| {
                    let id = child.ids.this;
                    let title = child.builder.title.clone().unwrap_or_default();
                    let mut show = child.viewport_ui_cb;
                    let mut info = egui::ViewportInfo::default();
                    let (focused, events) = {
                        let mut h = shared.borrow_mut();
                        if !h.slow && !h.before.contains(&id) {
                            h.focus = Some(id);
                        }
                        let focused = h.focus == Some(id);
                        if h.close == Some(id) {
                            h.close = None;
                            info.events.push(egui::ViewportEvent::Close);
                        }
                        let events = if focused {
                            std::mem::take(&mut h.keys)
                        } else {
                            Vec::new()
                        };
                        (focused, events)
                    };
                    let input = egui::RawInput {
                        viewport_id: id,
                        viewports: std::iter::once((id, info)).collect(),
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 700.0))),
                        focused,
                        events,
                        ..Default::default()
                    };
                    let mut has = None;
                    let out = ctx
                        .run_ui(input, |ui| {
                            show(ui);
                            has = ui.memory(|m| m.focused());
                        })
                        .cleared();
                    let label = out.platform_output.accesskit_update.as_ref().and_then(|u| {
                        let node = u.nodes.iter().find(|(i, _)| *i == u.focus)?;
                        node.1.label().or(node.1.value()).map(str::to_owned)
                    });
                    let has = has.map(|_| label.unwrap_or_default());
                    shared.borrow_mut().drawn.push((id, title, has));
                });
                let mut desk = Self { rig, host };
                desk.frames(8);
                desk
            }

            fn step(&mut self) {
                let events = {
                    let mut h = self.host.borrow_mut();
                    self.rig.focused = h.focus == Some(ViewportId::ROOT);
                    h.drawn.clear();
                    if self.rig.focused {
                        std::mem::take(&mut h.keys)
                    } else {
                        Vec::new()
                    }
                };
                let out = self.rig.frame(events);
                let mut h = self.host.borrow_mut();
                if let Some(u) = &out.platform_output.accesskit_update {
                    let node = u.nodes.iter().find(|(i, _)| *i == u.focus);
                    let name = node.and_then(|(_, n)| n.label().or(n.value()));
                    name.unwrap_or_default().clone_into(&mut h.root);
                }
                for (id, w) in &out.viewport_output {
                    if !h.slow && w.commands.contains(&egui::ViewportCommand::Focus) {
                        if h.alt && *id == ViewportId::ROOT && h.focus != Some(*id) {
                            h.keys.extend([true, false].map(|pressed| Event::Key {
                                key: Key::AltRight,
                                physical_key: None,
                                pressed,
                                repeat: false,
                                modifiers: Modifiers::NONE,
                            }));
                        }
                        h.focus = Some(*id);
                    }
                }
                let now: Vec<ViewportId> = h.drawn.iter().map(|d| d.0).collect();
                if let Some(f) = h.focus
                    && f != ViewportId::ROOT
                    && !now.contains(&f)
                {
                    h.focus = None;
                }
                h.before = now;
            }

            fn frames(&mut self, n: usize) {
                for _ in 0..n {
                    self.step();
                }
            }

            fn key(&mut self, key: Key, modifiers: Modifiers) {
                self.host
                    .borrow_mut()
                    .keys
                    .extend([true, false].map(|pressed| Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers,
                    }));
                self.frames(3);
            }

            /// As a menu chosen with the keyboard does.
            fn ask(&mut self, what: Shell) {
                self.key(Key::F9, Modifiers::NONE);
                self.rig.app.state.view.shell.push(what);
            }

            fn window(&self, title: &str) -> Option<(ViewportId, Option<String>)> {
                let h = self.host.borrow();
                let found = h.drawn.iter().find(|d| d.1.starts_with(title));
                found.map(|d| (d.0, d.2.clone()))
            }

            fn is_open(&self, kind: Kind) -> bool {
                match kind {
                    Kind::Window(title) => self.window(title).is_some(),
                    Kind::Message => crate::dialog::modal_open(&self.rig.ctx),
                }
            }

            /// The control the keyboard is on in the window under test.
            fn holds(&self, kind: Kind) -> Result<String, &'static str> {
                match kind {
                    Kind::Window(title) => {
                        let (id, has) = self.window(title).ok_or("not open")?;
                        if self.host.borrow().focus != Some(id) {
                            return Err("the window has not got the focus");
                        }
                        has.ok_or("nothing in it has the keyboard")
                    }
                    Kind::Message => {
                        if !self.is_open(kind) {
                            return Err("not open");
                        }
                        if self.host.borrow().focus != Some(ViewportId::ROOT) {
                            return Err("the main window has not got the focus");
                        }
                        let id = self.rig.ctx.memory(|m| m.focused());
                        let r = id.and_then(|id| self.rig.ctx.read_response(id));
                        match r {
                            Some(r) if r.layer_id.order == egui::Order::Foreground => {
                                Ok(format!("{:?}", r.id))
                            }
                            _ => Err("nothing in it has the keyboard"),
                        }
                    }
                }
            }

            fn open(&mut self, case: &Case) {
                (case.open)(self);
                // Long enough for a first export to be prepared and shown.
                self.frames(20);
            }

            fn close(&mut self, case: &Case, by: By) -> Result<(), &'static str> {
                match by {
                    By::Esc => self.key(Key::Escape, Modifiers::NONE),
                    By::Cancel => {
                        let want = case.cancel.unwrap_or_default();
                        let mut found = false;
                        for _ in 0..80 {
                            let on = match case.kind {
                                Kind::Window(t) => self.window(t).and_then(|w| w.1),
                                Kind::Message => {
                                    let id = self.rig.ctx.memory(|m| m.focused());
                                    id.and_then(|id| {
                                        self.rig.ctx.viewport(|v| {
                                            v.prev_pass.widgets.info(id)?.label.clone()
                                        })
                                    })
                                }
                            };
                            if on.as_deref() == Some(want) {
                                found = true;
                                break;
                            }
                            self.key(Key::Tab, Modifiers::NONE);
                        }
                        if !found {
                            return Err("Tab never reaches its cancel button");
                        }
                        self.key(Key::Enter, Modifiers::NONE);
                    }
                    By::CloseButton => {
                        let Kind::Window(title) = case.kind else {
                            return Ok(());
                        };
                        self.host.borrow_mut().close = self.window(title).map(|w| w.0);
                        self.frames(1);
                    }
                }
                self.frames(8);
                if self.is_open(case.kind) {
                    return Err("still open");
                }
                Ok(())
            }

            /// The main window has the focus, and Tab moves in it.
            fn back(&mut self) -> Result<(), &'static str> {
                if self.host.borrow().focus != Some(ViewportId::ROOT) {
                    return Err("the main window did not get the focus back");
                }
                self.key(Key::Tab, Modifiers::NONE);
                let id = self.rig.ctx.memory(|m| m.focused());
                if id.and_then(|id| self.rig.ctx.read_response(id)).is_none() {
                    return Err("Tab does nothing in the main window");
                }
                Ok(())
            }
        }

        fn png(width: u32, height: u32) -> Vec<u8> {
            let mut out = std::io::Cursor::new(Vec::new());
            let image = image::GrayImage::new(width, height);
            if let Err(e) = image.write_to(&mut out, image::ImageFormat::Png) {
                panic!("{e}");
            }
            out.into_inner()
        }

        fn cases() -> Vec<Case> {
            use Kind::{Message, Window};
            let case = |name, kind, cancel, open| Case {
                name,
                kind,
                cancel,
                open,
            };
            vec![
                case("Export", Window("Export "), Some("Cancel"), |d| {
                    d.key(Key::E, Modifiers::COMMAND)
                }),
                case("Export PNG", Window("Export "), Some("Cancel"), |d| {
                    d.ask(Shell::ExportPng)
                }),
                case("Preferences", Window("Preferences"), None, |d| {
                    d.key(Key::Comma, Modifiers::COMMAND)
                }),
                case("Machine profiles", Window("Machine profiles"), None, |d| {
                    d.ask(Shell::Profiles)
                }),
                case("MCP server", Window("MCP server"), None, |d| {
                    d.ask(Shell::Mcp)
                }),
                case("Plugin manager", Window("Plugin manager"), None, |d| {
                    d.ask(Shell::PluginManager)
                }),
                case(
                    "Plugin README",
                    Window("Example: README"),
                    Some("Close"),
                    |d| {
                        d.key(Key::F9, Modifiers::NONE);
                        d.rig.app.plugins.readme_for_test();
                    },
                ),
                case("Auto trace", Window("Auto trace"), Some("Cancel"), |d| {
                    if d.rig.app.state.document().images().is_empty() {
                        let app = &mut d.rig.app;
                        app.files.image_for_test(&mut app.state, png(8, 8));
                        d.frames(6);
                        d.key(Key::Enter, Modifiers::NONE);
                    }
                    d.ask(Shell::AutoTrace);
                }),
                case(
                    "Export library",
                    Window("Export library"),
                    Some("Close"),
                    |d| {
                        d.key(Key::F9, Modifiers::NONE);
                        d.rig.app.library_io.open_export();
                    },
                ),
                case(
                    "Import library",
                    Window("Import library"),
                    Some("Close"),
                    |d| {
                        d.key(Key::F9, Modifiers::NONE);
                        let text = locus_export::library::write(
                            &locus_export::library::Library::default(),
                        );
                        let app = &mut d.rig.app;
                        let why = app
                            .library_io
                            .start_import("x.locuslib", &text, &app.settings);
                        assert_eq!(why, None);
                    },
                ),
                case(
                    "A library is there already",
                    Window("A library is there already"),
                    Some("Cancel"),
                    |d| {
                        d.key(Key::F9, Modifiers::NONE);
                        d.rig.app.library_folder.ask_for_test();
                    },
                ),
                case("Error", Message, Some("OK"), |d| {
                    d.rig.app.files.set_error_for_test("It went wrong.");
                }),
                case("Restored", Message, Some("OK"), |d| {
                    d.rig.app.files.set_notice_for_test(true);
                }),
                case("Reference imported", Message, Some("OK"), |d| {
                    d.rig.app.files.set_notice_for_test(false);
                }),
                case("Large image", Message, Some("Cancel"), |d| {
                    let app = &mut d.rig.app;
                    app.files.image_for_test(&mut app.state, png(20_000, 4));
                }),
                case("Unsaved changes", Message, Some("Cancel"), |d| {
                    d.rig.app.files.ask_unsaved_for_test();
                }),
                case("Delete layer", Message, Some("Cancel"), |d| {
                    let layer = d.rig.app.state.active_layer();
                    let Ok(plan) = d.rig.app.state.document().layer_deletion(layer) else {
                        panic!("no plan")
                    };
                    d.rig.app.panes.browser.layers.dialog_for_test(layer, plan);
                }),
                case(
                    "Update layers for the machine",
                    Message,
                    Some("Keep as they are"),
                    |d| {
                        let app = &mut d.rig.app;
                        app.state.choose_profile(None, &app.settings);
                        d.frames(3);
                        let app = &mut d.rig.app;
                        app.state
                            .choose_profile(Some("lightburn".into()), &app.settings);
                    },
                ),
                case("Turn on the MCP server", Message, Some("Cancel"), |d| {
                    d.rig.app.mcp.ask_enable_for_test();
                }),
                case("Plugins message", Message, Some("OK"), |d| {
                    d.rig.app.plugins.say_for_test();
                }),
            ]
        }

        /// A button had the keyboard when an SVG was inserted (#999): after OK on
        /// the message, Enter and Esc are the Move panel's all the same,
        /// wherever the pointer is.
        #[test]
        fn keys_reach_what_is_being_placed_after_the_import_message() {
            let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40mm" height="40mm" viewBox="0 0 40 40"><path d="M2 2 L30 2 L30 30 Z" fill="none" stroke="black"/></svg>"#;
            for (key, kept) in [(Key::Escape, false), (Key::Enter, true)] {
                let mut desk = Desk::new();
                for _ in 0..3 {
                    desk.key(Key::Tab, Modifiers::NONE);
                }
                let app = &mut desk.rig.app;
                app.files.svg_for_test(&mut app.state, svg.to_vec());
                desk.frames(20);
                let ok = desk.rig.ctx.memory(|m| m.focused()).unwrap();
                let at = desk.rig.ctx.read_response(ok).unwrap().rect.center();
                let button = |pressed| Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                for event in [Event::PointerMoved(at), button(true), button(false)] {
                    desk.host.borrow_mut().keys.push(event);
                    desk.step();
                }
                // Off the drawing, over the title bar's end.
                desk.host
                    .borrow_mut()
                    .keys
                    .push(Event::PointerMoved(pos2(400.0, 20.0)));
                desk.frames(40);
                assert!(desk.rig.app.state.tools.placing.is_some());
                let drawn = desk.rig.app.state.document().entities().iter().count();
                desk.key(key, Modifiers::NONE);
                desk.frames(5);
                assert!(desk.rig.app.state.tools.placing.is_none(), "{key:?}");
                let left = desk.rig.app.state.document().entities().iter().count();
                assert_eq!(left, if kept { drawn } else { 0 }, "{key:?}");
            }
        }

        /// #847: the order of the note the fault was found with, with no
        /// window left open: Tab, the Objects list and Esc, then Export
        /// opened and closed twice, then a PNG from the search box.
        #[test]
        fn the_test_notes_order_takes_the_keyboard() {
            use crate::file_io::work::test_hooks;
            test_hooks::THREADED.set(true);
            fn run(desk: &mut Desk, n: usize) {
                for _ in 0..n {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    desk.step();
                }
            }
            fn add(desk: &mut Desk, geom: locus_doc::Geom) {
                let _ = desk.rig.app.state.apply(&locus_doc::Command::AddEntity {
                    layer: locus_doc::Document::default_layer(),
                    construction: false,
                    style: Default::default(),
                    geom,
                });
                run(desk, 3);
            }
            let point = |x| locus_doc::Geom::Point {
                pos: locus_geom::Vec2::new(x, x),
            };
            let mut bad = Vec::new();
            // Done before the first pass, during it, and much later.
            for release in [None, Some(0), Some(1), Some(40)] {
                // Passes left before each Esc, and whether something is drawn
                // between the last Esc and the PNG.
                for (pause, drawn) in [(40, false), (40, true), (1, false), (1, true)] {
                    let mut desk = Desk::new();
                    desk.key(Key::Tab, Modifiers::NONE);
                    add(&mut desk, point(0.0));
                    add(
                        &mut desk,
                        locus_doc::Geom::Circle {
                            center: locus_doc::EntityId::new(3),
                            radius: 222.0,
                        },
                    );
                    desk.key(Key::L, Modifiers::COMMAND | Modifiers::SHIFT);
                    desk.key(Key::Escape, Modifiers::NONE);
                    test_hooks::QUICK_DONE.set(true);
                    for turn in 0..2 {
                        desk.key(Key::E, Modifiers::COMMAND);
                        run(&mut desk, pause);
                        assert!(desk.window("Export ").is_some(), "Ctrl+E {turn}");
                        desk.key(Key::Escape, Modifiers::NONE);
                        run(&mut desk, 8);
                        assert!(desk.window("Export ").is_none(), "Esc {turn}");
                    }
                    if drawn {
                        add(&mut desk, point(-300.0));
                        run(&mut desk, 40);
                    }
                    desk.host
                        .borrow_mut()
                        .keys
                        .push(Event::PointerMoved(pos2(700.0, 400.0)));
                    run(&mut desk, 2);
                    desk.key(Key::S, Modifiers::NONE);
                    desk.host
                        .borrow_mut()
                        .keys
                        .push(Event::Text("export png".to_owned()));
                    run(&mut desk, 2);
                    test_hooks::QUICK_DONE.set(release.is_none());
                    let go = release.map(|_| {
                        let (go, wait) = std::sync::mpsc::channel();
                        test_hooks::HOLD.set(Some(wait));
                        go
                    });
                    desk.key(Key::Enter, Modifiers::NONE);
                    if let (Some(go), Some(n)) = (go, release) {
                        desk.frames(n);
                        drop(go);
                    }
                    run(&mut desk, 60);
                    // The PNG was made afresh, not reused.
                    assert!(test_hooks::HOLD.take().is_none(), "{release:?}");
                    let has = desk.holds(Kind::Window("Export "));
                    if has.as_deref() != Ok("Export\u{2026}") {
                        bad.push(format!("{release:?} {pause} {drawn}: {has:?}"));
                    }
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        }

        /// Tab until `on` says the keyboard is where it is wanted.
        #[track_caller]
        fn tab_until(desk: &mut Desk, what: &str, on: impl Fn(&Desk) -> bool) {
            for _ in 0..200 {
                if on(desk) {
                    return;
                }
                desk.key(Key::Tab, Modifiers::NONE);
            }
            panic!("Tab never reaches {what}");
        }

        /// #854: a machine picked in Export, then the question about the
        /// layers answered: Export is in front again, on the Machine box.
        /// The DXF one changes the window's title, so it is a new window.
        #[test]
        fn export_comes_back_to_the_machine_box_after_the_layers_question() {
            let export = Kind::Window("Export ");
            let mut bad = Vec::new();
            for machine in ["LightBurn (SVG)", "LightBurn (DXF)"] {
                for answer in ["Esc", "keep", "update"] {
                    let mut desk = Desk::new();
                    desk.key(Key::E, Modifiers::COMMAND);
                    desk.frames(12);
                    let on =
                        |want: &'static str| move |d: &Desk| d.holds(export).as_deref() == Ok(want);
                    tab_until(&mut desk, "Machine", on("Generic SVG"));
                    desk.key(Key::Enter, Modifiers::NONE);
                    tab_until(&mut desk, machine, on(machine));
                    desk.key(Key::Enter, Modifiers::NONE);
                    desk.frames(8);
                    assert!(desk.is_open(Kind::Message), "{machine}: asked");
                    match answer {
                        "Esc" => desk.key(Key::Escape, Modifiers::NONE),
                        // "Keep as they are" has the keyboard as it opens.
                        "update" => {
                            desk.key(Key::Tab, Modifiers::NONE);
                            desk.key(Key::Enter, Modifiers::NONE);
                        }
                        _ => desk.key(Key::Enter, Modifiers::NONE),
                    }
                    desk.frames(12);
                    assert!(!desk.is_open(Kind::Message), "{machine} {answer}");
                    let layers = desk.rig.app.state.document().layers();
                    let cut = layers
                        .iter()
                        .all(|(_, l)| l.operation.kind() == locus_doc::OperationKind::Cut);
                    assert_eq!(cut, answer == "update", "{machine} {answer}");
                    let has = desk.holds(export);
                    if has.as_deref() != Ok(machine) {
                        bad.push(format!("{machine}, {answer}: {has:?}"));
                    }
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        }

        /// #854: the layers question opens on "Keep as they are", with the
        /// ring, and no early key changes a layer: Enter and Esc keep, and
        /// Tab with the keyboard nowhere lands on Keep, not Update.
        #[test]
        fn the_layers_question_never_updates_by_an_early_key() {
            const KEEP: &str = "Keep as they are";
            let export = Kind::Window("Export ");
            for case in ["Enter", "Esc", "lost, Tab, Enter"] {
                let mut desk = Desk::new();
                desk.key(Key::E, Modifiers::COMMAND);
                desk.frames(12);
                let on =
                    |want: &'static str| move |d: &Desk| d.holds(export).as_deref() == Ok(want);
                tab_until(&mut desk, "Machine", on("Generic SVG"));
                desk.key(Key::Enter, Modifiers::NONE);
                tab_until(&mut desk, "LightBurn", on("LightBurn (SVG)"));
                desk.key(Key::Enter, Modifiers::NONE);
                desk.frames(8);
                assert_eq!(desk.host.borrow().root, KEEP, "{case}");
                assert!(crate::theme::by_keyboard(&desk.rig.ctx), "{case}");
                match case {
                    "Esc" => desk.key(Key::Escape, Modifiers::NONE),
                    "Enter" => desk.key(Key::Enter, Modifiers::NONE),
                    _ => {
                        desk.rig.ctx.memory_mut(|m| {
                            if let Some(id) = m.focused() {
                                m.surrender_focus(id);
                            }
                        });
                        // In the same frame: a frame later the question has
                        // taken the keyboard back.
                        desk.key(Key::Tab, Modifiers::NONE);
                        assert_eq!(desk.host.borrow().root, KEEP, "{case}");
                        desk.key(Key::Enter, Modifiers::NONE);
                    }
                }
                desk.frames(8);
                assert!(!desk.is_open(Kind::Message), "{case}");
                let layers = desk.rig.app.state.document().layers();
                assert!(
                    layers.values().all(|l| l.operation.kind().name() == "Draw"),
                    "{case}"
                );
            }
        }

        /// #854: the first time a question opens over another window, the
        /// Alt press Windows' focus change sends it isn't the person acting:
        /// "Keep as they are" still takes the keyboard.
        #[test]
        fn a_first_question_from_another_window_takes_the_keyboard() {
            const KEEP: &str = "Keep as they are";
            let export = Kind::Window("Export ");
            let mut desk = Desk::new();
            desk.host.borrow_mut().alt = true;
            desk.key(Key::E, Modifiers::COMMAND);
            desk.frames(12);
            let on = |want: &'static str| move |d: &Desk| d.holds(export).as_deref() == Ok(want);
            tab_until(&mut desk, "Machine", on("Generic SVG"));
            desk.key(Key::Enter, Modifiers::NONE);
            tab_until(&mut desk, "LightBurn", on("LightBurn (SVG)"));
            desk.key(Key::Enter, Modifiers::NONE);
            desk.frames(8);
            let held = desk.holds(Kind::Message);
            assert!(held.is_ok(), "{held:?}");
            assert_eq!(desk.host.borrow().root, KEEP);
        }

        /// #854: a half-drawn line is dropped by Esc when the drawing has the
        /// keyboard, wherever the pointer is.
        #[test]
        fn esc_drops_a_half_line_with_the_pointer_off_the_drawing() {
            for away in [
                Event::PointerMoved(egui::pos2(60.0, 400.0)),
                Event::PointerGone,
            ] {
                let mut desk = Desk::new();
                something_to_lose(&mut desk, Held::HalfLine);
                desk.host.borrow_mut().keys.push(away.clone());
                desk.frames(4);
                assert!(desk.rig.app.state.is_drawing(), "{away:?}");
                assert_eq!(desk.rig.focused(), "Drawing", "{away:?}");
                desk.key(Key::Escape, Modifiers::NONE);
                assert!(!desk.rig.app.state.is_drawing(), "{away:?}");
                assert_eq!(desk.rig.app.state.tool(), crate::tools::Tool::Line);
            }
        }

        /// #855: a window closes over a still pointer, the position is said
        /// again (reenter.rs), and Esc leaves no line open, whether the line
        /// was begun before the window or by the click after it.
        #[test]
        fn esc_after_the_position_is_said_again_leaves_no_line_open() {
            let at = egui::pos2(500.0, 400.0);
            let button = egui::pos2(60.0, 60.0);
            let send = |desk: &mut Desk, events: Vec<Event>| {
                desk.host.borrow_mut().keys.extend(events);
                desk.frames(3);
            };
            let press = |p: egui::Pos2, pressed: bool| Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let windows = [(Key::E, "Export "), (Key::Comma, "Preferences")];
            let mut bad = Vec::new();
            for (key, title) in windows {
                // A line begun before the window, or by the click after it;
                // Esc alone, or with the pointer off to a button that frame.
                for (before, moved_off) in
                    [(true, false), (true, true), (false, false), (false, true)]
                {
                    let case = format!("{title} before {before}, moved off {moved_off}");
                    let mut desk = Desk::new();
                    desk.rig.app.state.set_tool(crate::tools::Tool::Line);
                    send(&mut desk, vec![Event::PointerMoved(at)]);
                    if before {
                        send(&mut desk, vec![press(at, true)]);
                        send(&mut desk, vec![press(at, false)]);
                        assert!(desk.rig.app.state.is_drawing(), "{case}: begun");
                    }
                    desk.key(key, Modifiers::COMMAND);
                    send(&mut desk, vec![Event::PointerGone]);
                    desk.frames(8);
                    assert!(desk.window(title).is_some(), "{case}: opened");
                    desk.key(Key::Escape, Modifiers::NONE);
                    desk.frames(8);
                    assert!(desk.window(title).is_none(), "{case}: shut");
                    // What reenter.rs sends.
                    send(&mut desk, vec![Event::PointerMoved(at)]);
                    if !before {
                        send(&mut desk, vec![press(at, true)]);
                        send(&mut desk, vec![press(at, false)]);
                        assert!(desk.rig.app.state.is_drawing(), "{case}: clicked");
                    }
                    let mut events = pressed(&[(Key::Escape, Modifiers::NONE)]);
                    if moved_off {
                        events.push(Event::PointerMoved(button));
                        events.push(press(button, true));
                        events.push(press(button, false));
                    }
                    send(&mut desk, events);
                    if desk.rig.app.state.is_drawing() {
                        bad.push(format!("{case}: focus {:?}", desk.rig.focused()));
                    }
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        }

        /// What Ctrl+E then Esc at once must leave alone.
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Held {
            Selection,
            HalfLine,
        }

        fn draw_click(desk: &mut Desk, x: f64, y: f64) {
            use crate::{tool::ToolEvent, tools::Pick};
            let p = locus_geom::Vec2::new(x, y);
            desk.rig.app.state.tool_event(
                ToolEvent::Click(Pick::free(p)),
                None,
                crate::settings::Units::Mm,
            );
        }

        /// The pointer over the drawing, and something there to lose.
        fn something_to_lose(desk: &mut Desk, held: Held) {
            use crate::tools::Tool;
            desk.rig.app.state.set_tool(Tool::Line);
            draw_click(desk, 0.0, 0.0);
            if held == Held::Selection {
                draw_click(desk, 50.0, 0.0);
                desk.rig.app.state.set_tool(Tool::Select);
                desk.rig.app.state.select_all();
            }
            desk.host
                .borrow_mut()
                .keys
                .push(Event::PointerMoved(egui::pos2(500.0, 400.0)));
            desk.frames(4);
        }

        /// The selection is still picked, or the line can still be ended.
        fn still_there(desk: &mut Desk, held: Held) -> bool {
            use crate::tools::Tool;
            if held == Held::Selection {
                return !desk.rig.app.state.selection.items.is_empty();
            }
            let before = desk.rig.app.state.document().entities().len();
            draw_click(desk, 70.0, 30.0);
            desk.rig.app.state.tool() == Tool::Line
                && desk.rig.app.state.document().entities().len() > before
        }

        fn pressed(keys: &[(Key, Modifiers)]) -> Vec<Event> {
            keys.iter()
                .flat_map(|&(key, modifiers)| {
                    [true, false].map(|pressed| Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers,
                    })
                })
                .collect()
        }

        /// #854: Esc pressed before Export has the focus still belongs to
        /// Export. It shuts it, and the selection or the half-drawn line
        /// stays.
        #[test]
        fn esc_before_export_has_the_focus_shuts_export_only() {
            let export = Kind::Window("Export ");
            let mut bad = Vec::new();
            for held in [Held::Selection, Held::HalfLine] {
                // The same frame as Ctrl+E, the next one, and a few later.
                for after in [0, 1, 4] {
                    let mut desk = Desk::new();
                    something_to_lose(&mut desk, held);
                    desk.host.borrow_mut().slow = true;
                    let mut first = pressed(&[(Key::E, Modifiers::COMMAND)]);
                    if after == 0 {
                        first.extend(pressed(&[(Key::Escape, Modifiers::NONE)]));
                    }
                    desk.host.borrow_mut().keys.extend(first);
                    desk.step();
                    if after > 0 {
                        desk.frames(after - 1);
                        desk.host
                            .borrow_mut()
                            .keys
                            .extend(pressed(&[(Key::Escape, Modifiers::NONE)]));
                    }
                    desk.frames(8);
                    let open = desk.is_open(export);
                    let kept = still_there(&mut desk, held);
                    if open || !kept {
                        bad.push(format!("{held:?} {after}: open {open}, kept {kept}"));
                    }
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        }

        /// #854: the same gap, for the other windows asked for by name.
        #[test]
        fn esc_before_any_asked_for_window_has_the_focus_is_that_windows() {
            let mut bad = Vec::new();
            let asked = [
                ("Export ", Shell::ExportPng),
                ("Preferences", Shell::Preferences),
                ("Machine profiles", Shell::Profiles),
            ];
            for (title, shell) in asked {
                let mut desk = Desk::new();
                something_to_lose(&mut desk, Held::Selection);
                desk.host.borrow_mut().slow = true;
                desk.ask(shell);
                desk.frames(2);
                assert!(desk.is_open(Kind::Window(title)), "{title}: opened");
                desk.key(Key::Escape, Modifiers::NONE);
                desk.frames(8);
                let open = desk.is_open(Kind::Window(title));
                let kept = still_there(&mut desk, Held::Selection);
                if open || !kept {
                    bad.push(format!("{title}: open {open}, kept {kept}"));
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        }

        /// #854: a window that never opens holds nothing back.
        #[test]
        fn a_window_that_does_not_open_leaves_the_keys_alone() {
            let mut desk = Desk::new();
            something_to_lose(&mut desk, Held::Selection);
            let lines = desk.rig.app.state.document().entities().len();
            // No reference image to trace.
            desk.ask(Shell::AutoTrace);
            desk.frames(3);
            assert!(!desk.is_open(Kind::Window("Auto trace")));
            desk.key(Key::Delete, Modifiers::NONE);
            assert!(desk.rig.app.state.document().entities().len() < lines);
        }

        /// #854: nothing typed in that gap reaches the drawing, Delete least
        /// of all; and the wait ends by itself if the window never takes the
        /// focus.
        #[test]
        fn keys_are_held_only_until_the_new_window_has_the_focus() {
            let mut desk = Desk::new();
            something_to_lose(&mut desk, Held::Selection);
            let lines = desk.rig.app.state.document().entities().len();
            desk.host.borrow_mut().slow = true;
            desk.key(Key::E, Modifiers::COMMAND);
            desk.key(Key::Delete, Modifiers::NONE);
            assert_eq!(desk.rig.app.state.document().entities().len(), lines);
            // Over three seconds: Windows was never going to give the focus.
            desk.frames(200);
            desk.key(Key::Delete, Modifiers::NONE);
            assert!(desk.rig.app.state.document().entities().len() < lines);
        }

        /// #854: Ctrl+E is a key press, so Export opened with it shows the
        /// ring even if the mouse was used last.
        #[test]
        fn ctrl_e_after_the_mouse_shows_the_ring() {
            let mut desk = Desk::new();
            desk.host
                .borrow_mut()
                .keys
                .extend([true, false].map(|pressed| Event::PointerButton {
                    pos: egui::pos2(400.0, 300.0),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }));
            desk.frames(4);
            assert!(!crate::theme::by_keyboard(&desk.rig.ctx), "the mouse");
            desk.key(Key::E, Modifiers::COMMAND);
            desk.frames(12);
            assert!(desk.is_open(Kind::Window("Export ")));
            assert!(crate::theme::by_keyboard(&desk.rig.ctx));
        }

        /// #854: an "Update" answered by mistake is undone by one Ctrl+Z,
        /// which the owner's test note says.
        #[test]
        fn one_undo_puts_the_layers_back_after_update() {
            let export = Kind::Window("Export ");
            let mut desk = Desk::new();
            let kinds = |desk: &Desk| -> Vec<&'static str> {
                let layers = desk.rig.app.state.document().layers();
                layers.values().map(|l| l.operation.kind().name()).collect()
            };
            let before = kinds(&desk);
            desk.key(Key::E, Modifiers::COMMAND);
            desk.frames(12);
            let on = |want: &'static str| move |d: &Desk| d.holds(export).as_deref() == Ok(want);
            tab_until(&mut desk, "Machine", on("Generic SVG"));
            desk.key(Key::Enter, Modifiers::NONE);
            tab_until(&mut desk, "LightBurn", on("LightBurn (SVG)"));
            desk.key(Key::Enter, Modifiers::NONE);
            desk.frames(8);
            desk.key(Key::Tab, Modifiers::NONE);
            desk.key(Key::Enter, Modifiers::NONE);
            desk.frames(12);
            assert!(kinds(&desk).iter().all(|k| *k == "Cut"));
            assert_ne!(kinds(&desk), before);
            desk.key(Key::Escape, Modifiers::NONE);
            desk.frames(8);
            assert!(!desk.is_open(export), "Export shut");
            desk.key(Key::Z, Modifiers::COMMAND);
            desk.frames(8);
            assert_eq!(kinds(&desk), before);
        }

        /// #854: a pick from a layer's operation chip with the keyboard
        /// leaves the keyboard on the chip.
        #[test]
        fn a_layer_operation_picked_with_the_keyboard_stays_on_the_chip() {
            const CHIP: &str = "Layer 1: operation";
            let mut bad = Vec::new();
            for (key, row) in [
                (Key::Enter, "Cut"),
                (Key::Space, "Score"),
                (Key::Enter, "Settings\u{2026}"),
            ] {
                let mut desk = Desk::new();
                tab_until(&mut desk, "the chip", |d| {
                    d.host.borrow().root.starts_with(CHIP)
                });
                desk.key(Key::Enter, Modifiers::NONE);
                tab_until(&mut desk, row, |d| d.host.borrow().root == row);
                desk.key(key, Modifiers::NONE);
                desk.frames(6);
                let on = desk.host.borrow().root.clone();
                let layers = desk.rig.app.state.document().layers();
                let chosen = layers.iter().next().map(|(_, l)| l.operation.kind());
                if row.starts_with("Settings") {
                    assert_eq!(chosen.map(|k| k.name()), Some("Draw"));
                } else {
                    assert_eq!(chosen.map(|k| k.name()), Some(row));
                }
                if !on.starts_with(CHIP) {
                    bad.push(format!("{row}: {on:?}"));
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        }

        /// An Export window left open behind the main one does not hear the
        /// main window's Esc: it stays open, with the keyboard where it was
        /// when brought back.
        #[test]
        fn esc_in_the_main_window_leaves_export_open() {
            let mut desk = Desk::new();
            desk.key(Key::E, Modifiers::COMMAND);
            desk.frames(8);
            desk.host.borrow_mut().focus = Some(ViewportId::ROOT);
            desk.key(Key::Escape, Modifiers::NONE);
            desk.frames(8);
            let id = desk.window("Export ").map(|w| w.0);
            assert!(id.is_some(), "still open");
            desk.host.borrow_mut().focus = id;
            desk.frames(3);
            assert_eq!(
                desk.holds(Kind::Window("Export ")).as_deref(),
                Ok("Export\u{2026}")
            );
        }

        /// #847: each format's Export window, however it is asked for, has
        /// the keyboard on Export… whether it was made afresh or reused,
        /// however long preparing took, and whether the window was closed or
        /// still open behind the main one. The drawing is the size the fault
        /// was found on, a circle 444 mm across, and the work runs on a real
        /// thread.
        #[test]
        fn every_export_takes_the_keyboard() {
            use crate::file_io::work::test_hooks;
            test_hooks::THREADED.set(true);
            #[derive(Clone, Copy, Debug)]
            enum Route {
                CtrlE,
                Search,
                Menu,
            }
            fn add(desk: &mut Desk, geom: locus_doc::Geom) {
                let _ = desk.rig.app.state.apply(&locus_doc::Command::AddEntity {
                    layer: locus_doc::Document::default_layer(),
                    construction: false,
                    style: Default::default(),
                    geom,
                });
                desk.frames(3);
            }
            fn point(x: f64) -> locus_doc::Geom {
                locus_doc::Geom::Point {
                    pos: locus_geom::Vec2::new(x, x),
                }
            }
            fn ask(desk: &mut Desk, route: Route, png: bool, turn: u8) {
                // As after clicking back on the drawing.
                desk.host.borrow_mut().focus = Some(ViewportId::ROOT);
                match route {
                    Route::CtrlE => desk.key(Key::E, Modifiers::COMMAND),
                    Route::Menu => desk.ask(if png { Shell::ExportPng } else { Shell::Export }),
                    Route::Search => {
                        let at = pos2(700.0 + f32::from(turn), 400.0);
                        desk.host.borrow_mut().keys.push(Event::PointerMoved(at));
                        desk.frames(2);
                        desk.key(Key::S, Modifiers::NONE);
                        let words = if png { "export png" } else { "export\u{2026}" };
                        desk.host
                            .borrow_mut()
                            .keys
                            .push(Event::Text(words.to_owned()));
                        desk.frames(2);
                        desk.key(Key::Enter, Modifiers::NONE);
                    }
                }
            }
            // Ctrl+E has no PNG of its own.
            let windows = [
                (Route::CtrlE, "generic-svg"),
                (Route::CtrlE, "generic-dxf"),
                (Route::Search, "generic-svg"),
                (Route::Search, "generic-dxf"),
                (Route::Search, "png"),
                (Route::Menu, "generic-svg"),
                (Route::Menu, "generic-dxf"),
                (Route::Menu, "png"),
            ];
            let mut bad = Vec::new();
            for (route, format) in windows {
                let png = format == "png";
                // Done before the first pass, during it, and much later.
                for release in [None, Some(0), Some(40)] {
                    for left_open in [false, true] {
                        let mut desk = Desk::new();
                        add(&mut desk, point(0.0));
                        add(
                            &mut desk,
                            locus_doc::Geom::Circle {
                                center: locus_doc::EntityId::new(3),
                                radius: 222.0,
                            },
                        );
                        if !png {
                            let app = &mut desk.rig.app;
                            assert!(
                                app.state
                                    .choose_profile(Some(format.to_owned()), &app.settings)
                            );
                        }
                        let turns = ["first", "changed", "reused", "changed again"];
                        for (turn, what) in (0..).zip(turns) {
                            if what.starts_with("changed") {
                                desk.host.borrow_mut().focus = Some(ViewportId::ROOT);
                                add(&mut desk, point(-300.0 - f64::from(turn)));
                                // Drawing takes a moment: a window still
                                // open prepares again behind the main one.
                                for _ in 0..40 {
                                    std::thread::sleep(std::time::Duration::from_millis(2));
                                    desk.step();
                                }
                            }
                            test_hooks::QUICK_DONE.set(release.is_none());
                            let go = release.map(|_| {
                                let (go, wait) = std::sync::mpsc::channel();
                                test_hooks::HOLD.set(Some(wait));
                                go
                            });
                            ask(&mut desk, route, png, turn);
                            if let (Some(go), Some(n)) = (go, release) {
                                desk.frames(n);
                                drop(go);
                            }
                            for _ in 0..40 {
                                std::thread::sleep(std::time::Duration::from_millis(2));
                                desk.step();
                            }
                            test_hooks::HOLD.take();
                            let kind = Kind::Window("Export ");
                            let has = desk.holds(kind);
                            if has.as_deref() != Ok("Export\u{2026}") {
                                bad.push(format!(
                                    "{route:?} {format} {release:?} open {left_open} {what}: \
                                     {has:?}"
                                ));
                            }
                            if !left_open {
                                desk.host.borrow_mut().focus = desk.window("Export ").map(|w| w.0);
                                desk.key(Key::Escape, Modifiers::NONE);
                                desk.frames(8);
                            }
                        }
                    }
                }
            }
            assert!(bad.is_empty(), "{} failed: {:#?}", bad.len(), bad);
        }

        /// #854: a window closed, however it was closed, leaves the drawing
        /// with the keyboard: a tool's letter works with no click, and with
        /// no pointer on the drawing (the window that covered it took it).
        #[test]
        fn a_letter_works_as_soon_as_a_window_has_closed() {
            let mut faults = Vec::new();
            for case in cases() {
                let mut ways = vec![By::Esc];
                if case.cancel.is_some() {
                    ways.push(By::Cancel);
                }
                if matches!(case.kind, Kind::Window(_)) {
                    ways.push(By::CloseButton);
                }
                for by in ways {
                    let mut desk = Desk::new();
                    desk.open(&case);
                    if let Err(e) = desk.close(&case, by) {
                        faults.push(format!("{} {by:?}: {e}", case.name));
                        continue;
                    }
                    let has = desk.rig.ctx.memory(|m| m.focused());
                    if has.is_none() || has != desk.rig.app.state.view.canvas_id {
                        faults.push(format!(
                            "{} {by:?}: the drawing has not got the keyboard",
                            case.name
                        ));
                    }
                    desk.key(Key::L, Modifiers::NONE);
                    if desk.rig.app.state.tool() != crate::tools::Tool::Line {
                        faults.push(format!("{} {by:?}: L did nothing", case.name));
                    }
                }
            }
            assert!(faults.is_empty(), "{}", faults.join("\n"));
        }

        /// #854: the same at the start, with the pointer off the drawing
        /// (on the title bar, say) and nothing clicked yet. An open menu
        /// keeps its keys.
        #[test]
        fn a_letter_works_with_the_keyboard_on_nothing() {
            let mut desk = Desk::new();
            desk.host
                .borrow_mut()
                .keys
                .push(Event::PointerMoved(pos2(700.0, 2.0)));
            desk.frames(2);
            desk.key(Key::L, Modifiers::NONE);
            assert_eq!(desk.rig.app.state.tool(), crate::tools::Tool::Line);
            desk.key(Key::Escape, Modifiers::NONE);
            assert_eq!(desk.rig.app.state.tool(), crate::tools::Tool::Select);
            let view = desk.rig.find(egui::accesskit::Role::Button, "View");
            desk.rig.click(view[0].center());
            desk.key(Key::L, Modifiers::NONE);
            assert_eq!(desk.rig.app.state.tool(), crate::tools::Tool::Select);
        }

        #[test]
        fn takes_the_keyboard_every_time_and_gives_it_back() {
            let mut faults = Vec::new();
            for case in cases() {
                let mut desk = Desk::new();
                let mut ways = vec![By::Esc];
                if case.cancel.is_some() {
                    ways.push(By::Cancel);
                }
                if matches!(case.kind, Kind::Window(_)) {
                    ways.push(By::CloseButton);
                }
                let mut fault = |what: String| {
                    let line = format!("{}: {what}", case.name);
                    if !faults.contains(&line) {
                        faults.push(line);
                    }
                };
                for round in 0..3 {
                    for by in &ways {
                        desk.open(&case);
                        if let Err(e) = desk.holds(case.kind) {
                            fault(format!("opening before {by:?}: {e} (round {round})"));
                        }
                        if let Err(e) = desk.close(&case, *by) {
                            fault(format!("{by:?}: {e} (round {round})"));
                            desk = Desk::new();
                            continue;
                        }
                        if let Err(e) = desk.back() {
                            fault(format!("after {by:?}: {e} (round {round})"));
                        }
                    }
                }
                // Straight after it closed, with no frame between.
                desk = Desk::new();
                desk.open(&case);
                desk.key(Key::Escape, Modifiers::NONE);
                desk.open(&case);
                if let Err(e) = desk.holds(case.kind) {
                    fault(format!("straight after: {e}"));
                }
                let _ = desk.close(&case, By::Esc);
                // A system dialog in between.
                let _ = crate::owner::file_dialog();
                desk.host.borrow_mut().focus = None;
                desk.frames(4);
                desk.host.borrow_mut().focus = Some(ViewportId::ROOT);
                desk.frames(4);
                desk.open(&case);
                if let Err(e) = desk.holds(case.kind) {
                    fault(format!("after a system dialog: {e}"));
                }
            }
            // One kind of window straight after another, in one run.
            let mut desk = Desk::new();
            for case in cases() {
                desk.open(&case);
                if let Err(e) = desk.holds(case.kind) {
                    faults.push(format!("{}: after the others: {e}", case.name));
                }
                if let Err(e) = desk.close(&case, By::Esc) {
                    faults.push(format!("{}: after the others: {e}", case.name));
                    desk = Desk::new();
                } else if let Err(e) = desk.back() {
                    faults.push(format!("{}: after the others: {e}", case.name));
                }
            }
            assert!(faults.is_empty(), "{}", faults.join("\n"));
        }
    }

    /// #847: every Tab stop, in every pane, shows where the keyboard is.
    mod focus_is_seen {
        use super::*;
        use crate::layout::Tab;
        use egui::Key;

        /// The shapes the last frame drew in the focus colour, with the part
        /// of the window each was allowed to paint.
        fn rings(out: &egui::FullOutput, colour: egui::Color32) -> Vec<(Rect, Rect)> {
            fn walk(
                s: &egui::Shape,
                clip: Rect,
                colour: egui::Color32,
                to: &mut Vec<(Rect, Rect)>,
            ) {
                match s {
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, clip, colour, to)),
                    egui::Shape::Rect(r) if r.stroke.color == colour && r.stroke.width >= 2.0 => {
                        to.push((r.rect, clip));
                    }
                    _ => {}
                }
            }
            let mut to = Vec::new();
            for c in &out.shapes {
                walk(&c.shape, c.clip_rect, colour, &mut to);
            }
            to
        }

        /// A frame without the boxes the rig paints over widgets to record
        /// their names, for reading colours. The names come back after.
        fn clean_frame(rig: &mut Rig) -> egui::FullOutput {
            let boxes = |ctx: &egui::Context, on: bool| {
                ctx.all_styles_mut(|s| {
                    s.debug.show_interactive_widgets = on;
                    s.debug.warn_if_rect_changes_id = on && cfg!(debug_assertions);
                });
            };
            boxes(&rig.ctx, false);
            // The second: a warning is about the frame before.
            rig.frame(Vec::new());
            let out = rig.frame(Vec::new());
            boxes(&rig.ctx, true);
            rig.frame(Vec::new());
            out
        }

        /// The colour the rectangles of a frame leave at `p`. Words and
        /// icons are not looked at: a ring is compared with fills and edges.
        /// Nor is a pane's own outline, in the ring's colour round the whole
        /// of the ring: it is a focus mark itself.
        fn colour_at(
            out: &egui::FullOutput,
            base: egui::Color32,
            p: Pos2,
            (colour, ring): (egui::Color32, Rect),
        ) -> egui::Color32 {
            fn over(top: egui::Color32, under: egui::Color32) -> egui::Color32 {
                let keep = f32::from(255 - top.a()) / 255.0;
                let mix = |t: u8, u: u8| (f32::from(t) + f32::from(u) * keep).round() as u8;
                egui::Color32::from_rgb(
                    mix(top.r(), under.r()),
                    mix(top.g(), under.g()),
                    mix(top.b(), under.b()),
                )
            }
            fn walk(s: &egui::Shape, p: Pos2, pane: (egui::Color32, Rect), at: &mut egui::Color32) {
                match s {
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, p, pane, at)),
                    egui::Shape::Rect(r)
                        if r.stroke.color == pane.0
                            && r.rect.width() > pane.1.width() + 4.0
                            && r.rect.expand(1.0).contains_rect(pane.1) => {}
                    egui::Shape::Rect(r) => {
                        if r.rect.contains(p) {
                            *at = over(r.fill, *at);
                        }
                        let w = r.stroke.width;
                        let (out, within) = match r.stroke_kind {
                            egui::StrokeKind::Inside => (r.rect, r.rect.shrink(w)),
                            egui::StrokeKind::Outside => (r.rect.expand(w), r.rect),
                            egui::StrokeKind::Middle => {
                                (r.rect.expand(w / 2.0), r.rect.shrink(w / 2.0))
                            }
                        };
                        if w > 0.0 && out.contains(p) && !within.contains(p) {
                            *at = over(r.stroke.color, *at);
                        }
                    }
                    _ => {}
                }
            }
            let mut at = base;
            for c in &out.shapes {
                if c.clip_rect.contains(p) {
                    walk(&c.shape, p, (colour, ring), &mut at);
                }
            }
            at
        }

        /// WCAG 2 contrast of two opaque colours.
        fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
            let light = |c: egui::Color32| {
                let lin = |v: u8| {
                    let v = f32::from(v) / 255.0;
                    if v <= 0.040_45 {
                        v / 12.92
                    } else {
                        ((v + 0.055) / 1.055).powf(2.4)
                    }
                };
                0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
            };
            let (a, b) = (light(a), light(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }

        /// Does the ring stand out from what is just inside and just outside
        /// it, on every side (3:1, WCAG 1.4.11)? `ring` is the edge its
        /// stroke starts from; `inner` and `outer` are how far outward of it to look.
        fn hidden(
            rig: &Rig,
            out: &egui::FullOutput,
            ring: Rect,
            (inner, outer): (f32, f32),
        ) -> Option<String> {
            let visuals = rig.ctx.global_style().visuals.clone();
            let (colour, base) = (visuals.selection.stroke.color, visuals.panel_fill);
            let c = ring.center();
            for (side, at, away) in [
                ("left", pos2(ring.left(), c.y), vec2(-1.0, 0.0)),
                ("right", pos2(ring.right(), c.y), vec2(1.0, 0.0)),
                ("top", pos2(c.x, ring.top()), vec2(0.0, -1.0)),
                ("bottom", pos2(c.x, ring.bottom()), vec2(0.0, 1.0)),
            ] {
                for (where_, step) in [("inside", inner), ("outside", outer)] {
                    let p = at + away * step;
                    if !rig.ctx.content_rect().contains(p) {
                        continue;
                    }
                    let ratio = contrast(colour, colour_at(out, base, p, (colour, ring)));
                    if ratio < 3.0 {
                        return Some(format!("ring {ratio:.2}:1 {where_} its {side} edge"));
                    }
                }
            }
            None
        }

        fn name(rig: &Rig, id: egui::Id) -> String {
            rig.ctx.viewport(|v| {
                let at = v.prev_pass.widgets.get(id).map(|w| w.rect);
                let what = v
                    .prev_pass
                    .widgets
                    .info(id)
                    .map(|i| format!("{:?} {:?}", i.role, i.label.clone().unwrap_or_default()));
                format!("{} at {at:?}", what.unwrap_or_else(|| "unnamed".to_owned()))
            })
        }

        /// What is wrong with the stop the keyboard is on, if anything.
        fn fault(rig: &mut Rig, id: egui::Id) -> Option<String> {
            let out = rig.frame(Vec::new());
            let colour = rig.ctx.global_style().visuals.selection.stroke.color;
            let rings = rings(&out, colour);
            if Some(id) == rig.app.state.view.canvas_id {
                let pane = rig.app.state.view.rect;
                let outlined = rings.iter().any(|(r, _)| r.expand(4.0).contains_rect(pane));
                return (!outlined).then(|| "the drawing has no outline".to_owned());
            }
            let Some(w) = rig.ctx.read_response(id) else {
                return Some("no widget".to_owned());
            };
            if name(rig, id).contains("\"Objects list\"") {
                // Its own outline, and no second one.
                let round = rings
                    .iter()
                    .filter(|(r, _)| r.expand(6.0).contains_rect(w.rect))
                    .filter(|(r, _)| w.rect.expand(6.0).contains_rect(*r))
                    .count();
                return (round != 1).then(|| format!("{round} outlines round the list"));
            }
            if !w.interact_rect.is_positive() {
                return Some("out of view".to_owned());
            }
            if w.rect.width() <= 2.0 {
                // A pane's own stop: the outline round the pane.
                let outlined = rings
                    .iter()
                    .any(|(r, _)| r.expand(4.0).contains(w.rect.min) && r.width() > 50.0);
                return (!outlined).then(|| "the pane has no outline".to_owned());
            }
            let round = w.rect.expand(crate::theme::FOCUS_GAP);
            let ringed = rings.iter().find(|(r, clip)| {
                (r.min - round.min).length() < 1.0
                    && (r.max - round.max).length() < 1.0
                    && clip.intersect(*r).is_positive()
            });
            let Some((ring, _)) = ringed else {
                return Some("nothing drawn".to_owned());
            };
            let ring = *ring;
            // A widget under a form window: the window hides its ring.
            if rig.ctx.layer_id_at(w.rect.center()) != Some(w.layer_id) {
                return None;
            }
            let clean = clean_frame(rig);
            hidden(rig, &clean, ring, (-0.5, crate::theme::FOCUS_RING + 0.5))
        }

        /// Tab round the whole window; every stop that shows nothing.
        fn walk(rig: &mut Rig) -> (std::collections::HashSet<egui::Id>, Vec<String>) {
            let mut seen = std::collections::HashSet::new();
            let mut faults = Vec::new();
            for _ in 0..800 {
                rig.key(Key::Tab, Modifiers::NONE);
                for _ in 0..20 {
                    rig.frame(Vec::new());
                }
                let Some(id) = rig.ctx.memory(|m| m.focused()) else {
                    continue;
                };
                if !seen.insert(id) {
                    break;
                }
                if let Some(f) = fault(rig, id) {
                    faults.push(format!("{}: {f}", name(rig, id)));
                }
            }
            (seen, faults)
        }

        fn settle(rig: &mut Rig) {
            for _ in 0..10 {
                rig.frame(Vec::new());
            }
        }

        fn drawn(layers: usize) -> Rig {
            let mut rig = Rig::new();
            rig.app.state.load(locus_doc::Document::new());
            for i in 1..layers {
                let _ = rig.app.state.apply(&locus_doc::Command::AddLayer {
                    name: format!("Layer {}", i + 1),
                    colour: [200, 60, 40],
                    operation: locus_doc::Operation::Draw,
                });
            }
            rig.app.state.set_tool(Tool::Line);
            for p in [Vec2::new(0.0, 0.0), Vec2::new(100.0, 0.0)] {
                rig.app
                    .state
                    .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            rig.app.state.set_tool(Tool::Select);
            rig.app.state.rebuild();
            settle(&mut rig);
            rig
        }

        fn check(rig: &mut Rig, what: &str, at_least: usize) {
            let (seen, faults) = walk(rig);
            let stops = seen.len();
            assert!(stops >= at_least, "{what}: only {stops} stops");
            assert!(
                faults.is_empty(),
                "{what}: {} of {stops} stops show nothing:\n{}",
                faults.len(),
                faults.join("\n")
            );
        }

        #[test]
        fn every_stop_of_the_standard_window_in_both_themes() {
            for theme in [egui::Theme::Dark, egui::Theme::Light] {
                for high in [false, true] {
                    let mut rig = drawn(2);
                    rig.ctx.set_theme(theme);
                    crate::theme::set_high_contrast(&rig.ctx, high);
                    settle(&mut rig);
                    check(&mut rig, &format!("{theme:?} high {high}"), 80);
                }
            }
        }

        #[test]
        fn every_stop_with_many_layers_is_scrolled_into_view() {
            check(&mut drawn(24), "24 layers", 200);
        }

        #[test]
        fn every_stop_of_every_pane() {
            for tab in [
                Tab::Constraints,
                Tab::Parameters,
                Tab::Shortcuts,
                Tab::History,
                Tab::Brushes,
                Tab::Colours,
                Tab::MachinePreview,
            ] {
                let mut rig = drawn(2);
                rig.app.toggle_tab(tab);
                settle(&mut rig);
                check(&mut rig, tab.title(), 40);
            }
        }

        #[test]
        fn every_stop_with_the_panes_moved() {
            let mut rig = drawn(2);
            let Some(at) = rig.app.dock.find_tab(&Tab::Browser) else {
                panic!("no Browser")
            };
            rig.app.dock.remove_tab(at);
            let Some(other) = rig.app.dock.find_tab(&Tab::Inspector) else {
                panic!("no Inspector")
            };
            let Ok(leaf) = rig.app.dock.leaf_mut(other.node_path()) else {
                panic!("no leaf")
            };
            leaf.append_tab(Tab::Browser);
            settle(&mut rig);
            check(&mut rig, "Browser over the Inspector", 60);
        }

        #[test]
        fn every_stop_with_drawing_tools_and_a_selection() {
            for tool in [Tool::Line, Tool::Paint] {
                let mut rig = drawn(2);
                rig.app.state.set_tool(tool);
                settle(&mut rig);
                check(&mut rig, &format!("{tool:?}"), 40);
            }
            let mut rig = Rig::with_a_selected_line();
            settle(&mut rig);
            check(&mut rig, "a selected line", 60);
        }

        #[test]
        fn every_stop_of_the_form_windows() {
            for theme in [egui::Theme::Dark, egui::Theme::Light] {
                for high in [false, true] {
                    form_windows(theme, high);
                }
            }
        }

        fn form_windows(theme: egui::Theme, high: bool) {
            use crate::actions::Shell;
            let themed = || {
                let mut rig = drawn(2);
                rig.ctx.set_theme(theme);
                crate::theme::set_high_contrast(&rig.ctx, high);
                settle(&mut rig);
                rig
            };
            let (without, _) = walk(&mut themed());
            for what in [
                Shell::Preferences,
                Shell::Export,
                Shell::Profiles,
                Shell::PluginManager,
                Shell::Mcp,
            ] {
                let mut rig = themed();
                rig.app.state.view.shell.push(what);
                settle(&mut rig);
                let (seen, faults) = walk(&mut rig);
                let own = seen.difference(&without).count();
                assert!(own > 0, "{what:?}: Tab never got into the window");
                assert!(
                    faults.is_empty(),
                    "{what:?} {theme:?} high {high}:\n{}",
                    faults.join("\n")
                );
            }
        }

        #[test]
        fn a_dialog_and_after_it() {
            let mut rig = drawn(2);
            let layer = rig.app.state.active_layer();
            let Ok(plan) = rig.app.state.document().layer_deletion(layer) else {
                panic!("no plan")
            };
            rig.app.panes.browser.layers.dialog_for_test(layer, plan);
            settle(&mut rig);
            assert!(crate::dialog::modal_open(&rig.ctx));
            check(&mut rig, "Delete layer", 1);
            rig.key(Key::Escape, Modifiers::NONE);
            settle(&mut rig);
            assert!(!crate::dialog::modal_open(&rig.ctx));
            check(&mut rig, "after the dialog", 80);
        }

        #[test]
        fn every_stop_with_the_objects_list_open() {
            let mut rig = drawn(2);
            rig.open_objects();
            check(&mut rig, "Objects open", 80);
        }

        /// The cursor's row in the Objects list, selected and so filled.
        #[test]
        fn the_objects_row_mark_stands_out_from_its_fill() {
            for theme in [egui::Theme::Dark, egui::Theme::Light] {
                for high in [false, true] {
                    let mut rig = drawn(2);
                    rig.ctx.set_theme(theme);
                    crate::theme::set_high_contrast(&rig.ctx, high);
                    rig.open_objects();
                    rig.key(Key::L, Modifiers::COMMAND | Modifiers::SHIFT);
                    settle(&mut rig);
                    rig.key(Key::Enter, Modifiers::NONE);
                    settle(&mut rig);
                    let out = clean_frame(&mut rig);
                    let colour = rig.ctx.global_style().visuals.selection.stroke.color;
                    // Within the list, which has the keyboard.
                    let list = rig
                        .ctx
                        .memory(|m| m.focused())
                        .and_then(|id| rig.ctx.read_response(id));
                    let Some(list) = list else {
                        panic!("the list has no keyboard")
                    };
                    let marks: Vec<Rect> = rings(&out, colour)
                        .into_iter()
                        .map(|(r, _)| r)
                        .filter(|r| list.rect.contains_rect(*r) && r.height() < 30.0)
                        .collect();
                    let [mark] = marks[..] else {
                        panic!("{theme:?} {high}: {} row marks", marks.len())
                    };
                    let ring = crate::theme::FOCUS_RING;
                    assert_eq!(
                        hidden(&rig, &out, mark, (-(ring + 0.5), 0.5)),
                        None,
                        "{theme:?} high {high}"
                    );
                }
            }
        }

        /// Tab until the stop that `want` takes.
        fn tab_until(rig: &mut Rig, want: impl Fn(&str, Rect) -> bool) -> egui::Id {
            for _ in 0..300 {
                rig.key(Key::Tab, Modifiers::NONE);
                settle(rig);
                let Some(id) = rig.ctx.memory(|m| m.focused()) else {
                    continue;
                };
                if let Some(r) = rig.ctx.read_response(id)
                    && want(&name(rig, id), r.rect)
                {
                    return id;
                }
            }
            panic!("never reached");
        }

        /// The button Export opens on is filled with the ring's own colour:
        /// without a gap the two read as one, slightly bigger, button.
        #[test]
        fn the_export_buttons_ring_stands_out_from_its_fill() {
            for theme in [egui::Theme::Dark, egui::Theme::Light] {
                for high in [false, true] {
                    let mut rig = drawn(2);
                    rig.ctx.set_theme(theme);
                    crate::theme::set_high_contrast(&rig.ctx, high);
                    rig.app.state.view.shell.push(crate::actions::Shell::Export);
                    settle(&mut rig);
                    let export = tab_until(&mut rig, |s, _| s.contains("Export…"));
                    assert_eq!(fault(&mut rig, export), None, "{theme:?} high {high}");
                }
            }
        }

        /// The rings in the next frame.
        fn count(rig: &mut Rig) -> usize {
            let out = rig.frame(Vec::new());
            let colour = rig.ctx.global_style().visuals.selection.stroke.color;
            rings(&out, colour).len()
        }

        #[test]
        fn a_click_draws_no_ring_and_the_next_tab_does() {
            let mut rig = drawn(2);
            let before = count(&mut rig);
            for like in ["Sketch grid", "Merge overlaps"] {
                let Some((_, r)) = rig.find_like(like).first().cloned() else {
                    panic!("no {like}")
                };
                rig.click(r.center());
                settle(&mut rig);
                assert_eq!(count(&mut rig), before, "after clicking {like}");
            }
            // A number box keeps the focus after a click.
            let boxes = rig.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(_, w)| w.iter())
                    .filter(|w| {
                        v.prev_pass
                            .widgets
                            .info(w.id)
                            .is_some_and(|i| i.role == egui::accesskit::Role::SpinButton)
                    })
                    .map(|w| w.rect.center())
                    .collect::<Vec<_>>()
            });
            let Some(at) = boxes.first() else {
                panic!("no number box")
            };
            rig.click(*at);
            settle(&mut rig);
            assert!(rig.ctx.memory(|m| m.focused()).is_some());
            assert_eq!(count(&mut rig), before, "after clicking a number box");
            rig.key(Key::Tab, Modifiers::NONE);
            settle(&mut rig);
            assert!(count(&mut rig) > before, "no ring after Tab");
        }

        /// Tab about while something is open over the window: every stop on
        /// a layer above the panels has its ring.
        fn over_the_window(rig: &mut Rig, what: &str) {
            let mut above = 0;
            let mut faults = Vec::new();
            for _ in 0..200 {
                rig.key(Key::Tab, Modifiers::NONE);
                settle(rig);
                let Some(id) = rig.ctx.memory(|m| m.focused()) else {
                    continue;
                };
                let Some(w) = rig.ctx.read_response(id) else {
                    continue;
                };
                if w.layer_id.order == egui::Order::Foreground {
                    above += 1;
                    if let Some(f) = fault(rig, id) {
                        faults.push(format!("{}: {f}", name(rig, id)));
                    }
                }
            }
            assert!(above > 0, "{what}: Tab never got into it");
            assert!(faults.is_empty(), "{what}:\n{}", faults.join("\n"));
        }

        #[test]
        fn every_stop_in_a_menu_and_a_drop_down() {
            for like in ["View", "None"] {
                let mut rig = drawn(2);
                let Some((_, r)) = rig.find_like(like).first().cloned() else {
                    panic!("no {like}")
                };
                rig.click(r.center());
                settle(&mut rig);
                over_the_window(&mut rig, like);
            }
        }

        #[test]
        fn the_wheel_scrolls_away_from_the_focus_and_stays() {
            let mut rig = drawn(24);
            let mut low = None;
            for _ in 0..500 {
                rig.key(Key::Tab, Modifiers::NONE);
                settle(&mut rig);
                let id = rig.ctx.memory(|m| m.focused());
                if let Some(id) = id
                    && name(&rig, id).contains("Layer 24")
                {
                    low = Some(id);
                    break;
                }
            }
            let Some(id) = low else {
                panic!("never reached Layer 24")
            };
            let top = |rig: &Rig| rig.ctx.read_response(id).map(|w| w.rect.top());
            let was = top(&rig);
            let Some(r) = rig.ctx.read_response(id).map(|w| w.rect) else {
                panic!("gone")
            };
            rig.frame(vec![Event::PointerMoved(r.center())]);
            rig.frame(vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, 300.0),
                modifiers: Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            }]);
            for _ in 0..40 {
                rig.frame(Vec::new());
            }
            let moved = top(&rig);
            assert!(moved > was, "the wheel did not scroll: {was:?} {moved:?}");
            settle(&mut rig);
            assert_eq!(top(&rig), moved, "it scrolled back");
        }

        /// A system dialog is the main window's: the window it was opened
        /// from takes the focus back when it closes (#844).
        #[test]
        fn a_window_takes_the_focus_back_after_its_file_dialog() {
            use std::{cell::Cell, rc::Rc};
            let mut rig = drawn(1);
            rig.ctx.set_embed_viewports(false);
            let pick = Rc::new(Cell::new(false));
            let now = pick.clone();
            egui::Context::set_immediate_viewport_renderer(move |ctx, window| {
                let id = window.ids.this;
                let mut show = window.viewport_ui_cb;
                let input = egui::RawInput {
                    viewport_id: id,
                    viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 700.0))),
                    // The window the person is in.
                    focused: true,
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| show(ui)).cleared();
                // As a button in this window would.
                if now.take() {
                    crate::owner::count();
                }
            });
            rig.key(Key::Comma, Modifiers::COMMAND);
            rig.focused = false;
            let asked = |out: &egui::FullOutput| {
                out.viewport_output.iter().any(|(id, v)| {
                    *id != egui::ViewportId::ROOT
                        && v.commands.contains(&egui::ViewportCommand::Focus)
                })
            };
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            assert!(!asked(&rig.frame(Vec::new())), "nothing asks while idle");
            pick.set(true);
            assert!(asked(&rig.frame(Vec::new())), "its window is brought back");
            assert!(!asked(&rig.frame(Vec::new())), "once");
        }

        /// Each window keeps its own focused widget: only the one in use
        /// shows a ring, and it is back after a question (#844).
        #[test]
        fn a_ring_in_the_window_in_use_only_and_back_after_a_message() {
            use std::{cell::Cell, rc::Rc};
            let mut rig = drawn(1);
            rig.ctx.set_embed_viewports(false);
            let colour = rig.ctx.global_style().visuals.selection.stroke.color;
            let has_focus = Rc::new(Cell::new(false));
            let in_window = Rc::new(Cell::new(0_usize));
            let keys: Rc<std::cell::RefCell<Vec<Event>>> = Rc::default();
            let (focus, count, sent) = (has_focus.clone(), in_window.clone(), keys.clone());
            egui::Context::set_immediate_viewport_renderer(move |ctx, window| {
                let id = window.ids.this;
                let mut show = window.viewport_ui_cb;
                let input = egui::RawInput {
                    viewport_id: id,
                    viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 700.0))),
                    focused: focus.get(),
                    events: sent.borrow_mut().drain(..).collect(),
                    ..Default::default()
                };
                let out = ctx.run_ui(input, |ui| show(ui)).cleared();
                count.set(rings(&out, colour).len());
            });
            let key = |key, pressed| Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            // Something in the main window has the focus, then Preferences.
            for _ in 0..3 {
                rig.key(Key::Tab, Modifiers::NONE);
            }
            settle(&mut rig);
            let main_rings = |rig: &mut Rig| rings(&rig.frame(Vec::new()), colour).len();
            assert_eq!(main_rings(&mut rig), 1, "the main window's ring");
            rig.app.preferences.open();
            rig.focused = false;
            has_focus.set(true);
            settle(&mut rig);
            for _ in 0..3 {
                keys.borrow_mut()
                    .extend([key(Key::Tab, true), key(Key::Tab, false)]);
                settle(&mut rig);
            }
            assert_eq!(in_window.get(), 1, "Preferences has the ring");
            assert_eq!(main_rings(&mut rig), 0, "and the main window none");

            let settings = &mut rig.app.settings;
            assert!(
                rig.app
                    .state
                    .choose_profile(Some("lightburn".into()), settings)
            );
            // The question brings the main window forward; a click that was
            // waiting is dropped and doesn't turn the ring off.
            rig.focused = true;
            has_focus.set(false);
            rig.frame(vec![Event::PointerButton {
                pos: Pos2::new(5.0, 500.0),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }]);
            settle(&mut rig);
            assert_eq!(in_window.get(), 0, "no ring behind the question");
            assert_eq!(main_rings(&mut rig), 1, "one ring, on the question");
            rig.key(Key::Enter, Modifiers::NONE);
            settle(&mut rig);
            assert!(rig.app.state.view.profile_offer.is_none(), "answered");
            rig.focused = false;
            has_focus.set(true);
            settle(&mut rig);
            assert_eq!(in_window.get(), 1, "the ring is back in Preferences");
            assert_eq!(main_rings(&mut rig), 0);
        }

        #[test]
        fn the_pane_cycle_starts_at_the_drawing_when_nothing_has_the_focus() {
            let mut rig = drawn(2);
            rig.ctx.memory_mut(|m| {
                if let Some(f) = m.focused() {
                    m.surrender_focus(f);
                }
            });
            settle(&mut rig);
            rig.key(Key::F6, Modifiers::CTRL | Modifiers::SHIFT);
            settle(&mut rig);
            let Some(id) = rig.ctx.memory(|m| m.focused()) else {
                panic!("nothing focused")
            };
            assert!(
                name(&rig, id).contains("Browser pane"),
                "{}",
                name(&rig, id)
            );
        }
    }

    fn lines(rig: &Rig) -> usize {
        rig.app
            .state
            .document()
            .entities()
            .iter()
            .filter(|(_, e)| e.geom.kind() == locus_doc::EntityKind::Line)
            .count()
    }

    /// Delete / Backspace after a click on the canvas, as the owner did in
    /// the a15 run: the canvas has the focus (since 780) and that must not
    /// count as being on a control, or every plain key goes dead (#642).
    #[test]
    fn delete_works_after_a_click_on_the_canvas() {
        for key in [egui::Key::Delete, egui::Key::Backspace] {
            let mut rig = Rig::with_a_selected_line();
            rig.app.state.selection.items.set_all([]);
            rig.frame(Vec::new());
            let at = line_point(&rig);
            rig.click(at);
            assert_eq!(rig.focused(), "Drawing", "a click focuses the canvas");
            assert_eq!(rig.app.state.selected().len(), 1, "the line is picked");
            rig.key(key, Modifiers::NONE);
            assert_eq!(lines(&rig), 0, "{key:?} deleted it");
            rig.app.state.undo();
            assert_eq!(lines(&rig), 1, "one undo brings it back");
        }
    }

    /// The same after Ctrl+F6 (no click), and after drawing a shape.
    #[test]
    fn delete_works_after_ctrl_f6_and_after_drawing() {
        let mut rig = Rig::with_a_selected_line();
        for _ in 0..8 {
            if rig.focused() == "Drawing" {
                break;
            }
            rig.key(egui::Key::F6, Modifiers::CTRL);
        }
        assert_eq!(rig.focused(), "Drawing");
        rig.key(egui::Key::Delete, Modifiers::NONE);
        assert_eq!(lines(&rig), 0, "after Ctrl+F6");

        // Draw a line with real clicks, then Delete and a tool key.
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::Line);
        rig.frame(Vec::new());
        let (cam, rect) = (rig.app.state.view.camera, rig.app.state.view.rect);
        let (a, b) = (
            cam.to_screen(Vec2::new(10.0, 10.0), rect),
            cam.to_screen(Vec2::new(90.0, 10.0), rect),
        );
        rig.click(a);
        rig.click(b);
        rig.key(egui::Key::Escape, Modifiers::NONE);
        assert_eq!(lines(&rig), 1, "drawn");
        rig.key(egui::Key::R, Modifiers::NONE);
        assert_eq!(
            rig.app.state.tool(),
            Tool::RectCorner,
            "R picks the next tool"
        );
    }

    /// Every plain-key action stays reachable with the canvas focused after
    /// a click; buttons, tabs and text boxes still keep their plain keys.
    #[test]
    fn every_plain_key_works_with_the_canvas_focused() {
        let mut rig = Rig::with_a_selected_line();
        rig.click(pos2(700.0, 300.0));
        assert_eq!(rig.focused(), "Drawing");
        assert!(
            !rig.app.plain_keys_blocked(&rig.ctx),
            "canvas focus blocks keys"
        );
        // Tool keys really switch tools.
        let tools: Vec<(String, egui::Key, Tool)> = rig
            .app
            .registry
            .actions()
            .iter()
            .filter_map(|a| match (&a.op, a.keys.first()) {
                (crate::actions::Op::Draw(t), Some(k))
                    if k.modifiers == Modifiers::NONE && *t != Tool::Select =>
                {
                    Some((a.id.as_str().to_owned(), k.logical_key, *t))
                }
                _ => None,
            })
            .collect();
        assert!(tools.len() >= 4, "{} tool keys", tools.len());
        for (id, key, tool) in tools {
            rig.app.state.set_tool(Tool::Select);
            rig.click(pos2(700.0, 300.0));
            rig.app.state.set_tool(Tool::Select);
            rig.key(key, Modifiers::NONE);
            assert_eq!(rig.app.state.tool(), tool, "{id} ({key:?}) after a click");
        }
    }

    /// With a point picked by Ctrl+], Delete reaches the object from the
    /// canvas, but in the Inspector's Y box Delete and Backspace edit the
    /// text and delete no geometry.
    #[test]
    fn delete_in_a_text_box_edits_text_and_a_picked_point_deletes() {
        let count = |rig: &Rig| rig.app.state.document().entities().iter().count();
        let focus_canvas = |rig: &mut Rig| {
            for _ in 0..8 {
                if rig.focused() == "Drawing" {
                    break;
                }
                rig.key(egui::Key::F6, Modifiers::CTRL);
            }
            assert_eq!(rig.focused(), "Drawing");
        };
        // The Y box has the focus.
        let mut rig = Rig::with_a_selected_line();
        focus_canvas(&mut rig);
        let Some(line) = rig.app.state.selection.items.iter().find(|id| {
            rig.app.state.document().entity(*id).map(|e| e.geom.kind())
                == Some(locus_doc::EntityKind::Line)
        }) else {
            panic!("no line")
        };
        rig.app.state.selection.items.set_all([line]);
        rig.key(egui::Key::CloseBracket, Modifiers::COMMAND);
        assert!(rig.app.state.hint().starts_with("Point 1 of 2"));
        let before = count(&rig);
        let found = rig.find_like("Y");
        let Some((_, label)) = found.iter().find(|(l, _)| l == "Y") else {
            panic!("no Y row")
        };
        let canvas = rig.ctx.memory(|m| m.focused());
        let mut hit = false;
        for dx in (10..300).step_by(10) {
            rig.click(pos2(label.right() + dx as f32, label.center().y));
            let now = rig.ctx.memory(|m| m.focused());
            if now.is_some() && now != canvas && rig.focused().is_empty() {
                hit = true;
                break;
            }
        }
        assert!(hit, "no box on the Y row");
        rig.key(egui::Key::Delete, Modifiers::NONE);
        rig.key(egui::Key::Backspace, Modifiers::NONE);
        assert_eq!(count(&rig), before, "a text box deleted geometry");
        // From the canvas with a point picked, Delete deletes.
        let mut rig = Rig::with_a_selected_line();
        focus_canvas(&mut rig);
        rig.key(egui::Key::CloseBracket, Modifiers::COMMAND);
        let before = count(&rig);
        rig.key(egui::Key::Delete, Modifiers::NONE);
        assert!(count(&rig) < before, "Delete with a point picked");
    }

    /// A line and a circle, drawn the way the tools do.
    /// #795: a painted stroke's regions wait for the pause in the whole
    /// app's frames, not only in the parts the unit tests drive: the Browser
    /// heading, the canvas description and the rest must show the old count
    /// until they are worked out, once.
    fn a_painted_stroke_defers_regions_through_whole_frames(
        profiles: bool,
        regions_open: bool,
        objects_open: bool,
    ) {
        let mut rig = Rig::new();
        rig.app.settings.display.profiles = profiles;
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        if regions_open {
            let r = rig.find(egui::Role::Label, "Regions");
            assert!(!r.is_empty(), "no Regions section");
            rig.click(pos2(r[0].min.x - 10.0, r[0].center().y));
        }
        if objects_open {
            rig.open_objects();
        }
        let canvas = pos2(700.0, 400.0);
        for _ in 0..4 {
            rig.frame(vec![Event::PointerMoved(canvas)]);
        }
        let ds = |rig: &Rig| rig.app.state.doc.sketcher.region_detections();
        assert!(!rig.app.state.doc.sketcher.regions_pending());
        let mut stroke = crate::views::canvas::paint::PaintStroke::default();
        stroke.mm_per_px = 0.1;
        stroke.samples = (0..60)
            .map(|i| locus_stroke::Sample {
                pos: Vec2::new(i as f64 * 0.5, 4.0 * (i as f64 / 8.0).sin()),
                time: i as f64 * 0.01,
                pressure: None,
            })
            .collect();
        rig.app.state.set_tool(Tool::Paint);
        rig.app.state.paint_commit(&stroke, 0.01);
        let before = ds(&rig);
        assert!(rig.app.state.doc.sketcher.regions_pending());
        // Frames inside the pause (a quarter of a second is 15 frames).
        for i in 0..8 {
            rig.frame(Vec::new());
            assert!(
                rig.app.state.doc.sketcher.regions_pending(),
                "frame {i}: the regions were worked out inside the pause"
            );
            assert_eq!(
                ds(&rig),
                before,
                "frame {i}: detection ran inside the pause"
            );
        }
        // After it: once.
        for _ in 0..40 {
            rig.frame(Vec::new());
        }
        assert!(!rig.app.state.doc.sketcher.regions_pending());
        assert_eq!(ds(&rig), before + 1, "worked out exactly once after");
    }

    #[test]
    fn deferred_regions_hold_in_default_frames() {
        a_painted_stroke_defers_regions_through_whole_frames(false, false, false);
    }

    #[test]
    fn deferred_regions_hold_with_profiles_and_the_lists_open() {
        a_painted_stroke_defers_regions_through_whole_frames(true, true, true);
    }

    #[test]
    fn deferred_regions_hold_with_profiles_on() {
        a_painted_stroke_defers_regions_through_whole_frames(true, false, false);
    }

    #[test]
    fn deferred_regions_hold_with_the_regions_list_open() {
        a_painted_stroke_defers_regions_through_whole_frames(false, true, false);
    }

    #[test]
    fn deferred_regions_hold_with_stroke_width_machine_and_hover_on() {
        let mut rig = Rig::new();
        rig.app.state.view.stroke_on = true;
        rig.app.state.view.machine_on = true;
        rig.app.state.refresh_machine();
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let mut stroke = crate::views::canvas::paint::PaintStroke::default();
        stroke.mm_per_px = 0.1;
        stroke.samples = (0..60)
            .map(|i| locus_stroke::Sample {
                pos: Vec2::new(i as f64 * 0.5, 4.0 * (i as f64 / 8.0).sin()),
                time: i as f64 * 0.01,
                pressure: None,
            })
            .collect();
        rig.app.state.set_tool(Tool::Paint);
        rig.app.state.paint_commit(&stroke, 0.01);
        let before = rig.app.state.doc.sketcher.region_detections();
        // Back to Select with the pointer moving over the drawing.
        rig.app.state.set_tool(Tool::Select);
        for i in 0..8 {
            rig.frame(vec![Event::PointerMoved(pos2(
                600.0 + 5.0 * i as f32,
                400.0,
            ))]);
            assert_eq!(
                rig.app.state.doc.sketcher.region_detections(),
                before,
                "frame {i}"
            );
        }
    }

    #[test]
    fn deferred_regions_hold_with_the_objects_list_open() {
        a_painted_stroke_defers_regions_through_whole_frames(false, false, true);
    }

    fn rig_with_a_line_and_a_circle() -> Rig {
        let mut rig = Rig::with_a_selected_line();
        rig.app.state.set_tool(Tool::Circle);
        for p in [Vec2::new(30.0, 40.0), Vec2::new(40.0, 40.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        rig.app.state.selection.items.set_all([]);
        rig.app.state.rebuild();
        for _ in 0..6 {
            rig.frame(Vec::new());
        }
        rig.open_objects();
        rig
    }

    /// #842: the Objects list from the keyboard, where only the rows in view
    /// exist.
    mod objects_list_keys {
        use super::*;
        use crate::layout::Tab;
        use egui::{Key, accesskit};
        use locus_doc::EntityId;

        const LIST: &str = "Objects list";

        /// `n` points, the Objects list open and nothing selected.
        fn rig_with_points(n: i32) -> Rig {
            let mut rig = Rig::new();
            rig.app.state.load(locus_doc::Document::new());
            let layer = rig.app.state.active_layer();
            let commands = (0..n)
                .map(|i| locus_doc::Command::AddEntity {
                    layer,
                    construction: false,
                    style: Default::default(),
                    geom: locus_doc::Geom::Point {
                        pos: Vec2::new(f64::from(i % 100), f64::from(i / 100)),
                    },
                })
                .collect();
            let cmd = locus_doc::Command::Compound {
                label: "Many points".to_owned(),
                commands,
            };
            assert!(rig.app.state.apply(&cmd).is_ok());
            rig.app.state.rebuild();
            rig.open_objects();
            rig.ctx.enable_accesskit();
            rig
        }

        /// Two lines, the Objects list closed, as a file just opened.
        fn drawn() -> Rig {
            let mut rig = Rig::new();
            rig.app.state.load(locus_doc::Document::new());
            rig.app.state.set_tool(Tool::Line);
            for p in [Vec2::new(0.0, 0.0), Vec2::new(100.0, 0.0)] {
                rig.app
                    .state
                    .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            rig.app.state.set_tool(Tool::Select);
            rig.app.state.rebuild();
            for _ in 0..8 {
                rig.frame(Vec::new());
            }
            rig
        }

        fn click_empty_canvas(rig: &mut Rig) {
            let r = rig.app.state.view.rect;
            rig.click(pos2(r.center().x, r.bottom() - 80.0));
        }

        fn go(rig: &mut Rig) {
            rig.key(Key::L, Modifiers::COMMAND | Modifiers::SHIFT);
            for _ in 0..30 {
                rig.frame(Vec::new());
            }
        }

        fn on_list(rig: &Rig) -> bool {
            let focused = rig.ctx.memory(|m| m.focused());
            focused.is_some_and(|f| {
                rig.ctx
                    .viewport(|v| v.prev_pass.widgets.info(f).and_then(|i| i.label.clone()))
                    .as_deref()
                    == Some("Objects list")
            })
        }

        /// A click on the drawing gives it the keyboard back after Tab, so
        /// its letter keys work (#847).
        #[test]
        fn a_click_on_the_drawing_takes_the_keyboard_back() {
            for tabs in 1..60 {
                let mut rig = drawn();
                click_empty_canvas(&mut rig);
                for _ in 0..tabs {
                    rig.key(Key::Tab, Modifiers::NONE);
                }
                let was = rig.focused();
                click_empty_canvas(&mut rig);
                assert_eq!(rig.focused(), "Drawing", "after {tabs} Tabs, on {was:?}");
                rig.key(Key::L, Modifiers::NONE);
                assert_eq!(
                    rig.app.state.tool(),
                    Tool::Line,
                    "after {tabs} Tabs, on {was:?}"
                );
            }
        }

        #[test]
        fn go_to_objects_works_from_the_drawing_and_from_a_control() {
            let mut rig = drawn();
            click_empty_canvas(&mut rig);
            go(&mut rig);
            assert!(on_list(&rig));
            rig.key(Key::Tab, Modifiers::NONE);
            assert!(!on_list(&rig));
            go(&mut rig);
            assert!(on_list(&rig));
        }

        #[test]
        fn go_to_objects_shows_a_browser_that_is_closed_or_behind() {
            for behind in [false, true] {
                let mut rig = drawn();
                let Some(at) = rig.app.dock.find_tab(&Tab::Browser) else {
                    panic!("no a Browser")
                };
                rig.app.dock.remove_tab(at);
                if behind {
                    let Some(other) = rig.app.dock.find_tab(&Tab::Inspector) else {
                        panic!("no an Inspector")
                    };
                    let Ok(leaf) = rig.app.dock.leaf_mut(other.node_path()) else {
                        panic!("no a leaf")
                    };
                    leaf.append_tab(Tab::Browser);
                    leaf.active = egui_dock::TabIndex(0);
                }
                for _ in 0..6 {
                    rig.frame(Vec::new());
                }
                go(&mut rig);
                assert!(on_list(&rig), "behind: {behind}");
            }
        }

        #[test]
        fn go_to_objects_reaches_a_floated_browser() {
            let mut rig = drawn();
            rig.app
                .undock(Tab::Browser, pos2(100.0, 100.0), vec2(300.0, 500.0));
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
            go(&mut rig);
            assert!(on_list(&rig));
        }

        #[test]
        fn go_to_objects_opens_the_sections_and_scrolls_to_the_list() {
            let mut rig = drawn();
            for i in 0..24 {
                let _ = rig.app.state.apply(&locus_doc::Command::AddLayer {
                    name: format!("More {i}"),
                    colour: [0, 0, 0],
                    operation: locus_doc::Operation::Draw,
                });
            }
            rig.app.state.rebuild();
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
            go(&mut rig);
            assert!(on_list(&rig));
            let Some(id) = rig.ctx.memory(|m| m.focused()) else {
                panic!("no focus")
            };
            let seen = rig
                .ctx
                .viewport(|v| v.prev_pass.widgets.get(id).map(|w| w.interact_rect));
            assert!(seen.is_some_and(|r| r.height() > 40.0), "{seen:?}");
        }

        #[test]
        fn a_short_lists_outline_stays_on_the_list() {
            let mut rig = drawn();
            go(&mut rig);
            assert!(on_list(&rig));
            let out = rig.frame(Vec::new());
            let colour = rig.ctx.global_style().visuals.selection.stroke.color;
            let id = rig.ctx.memory(|m| m.focused());
            let Some(list) = id.and_then(|id| rig.ctx.read_response(id)).map(|r| r.rect) else {
                panic!("no list")
            };
            // Outlines that start where the list does; the pane has its own.
            let tallest = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Rect(r)
                        if r.stroke.color == colour && (r.rect.top() - list.top()).abs() < 6.0 =>
                    {
                        Some(r.rect.height())
                    }
                    _ => None,
                })
                .fold(0.0_f32, f32::max);
            assert!(tallest > 0.0, "no outline");
            assert!(
                tallest <= list.height() + 6.0,
                "outline {tallest}, list {list:?}"
            );
        }

        #[test]
        fn esc_in_the_list_goes_back_to_the_drawing_and_keeps_the_shape() {
            let mut rig = drawn();
            rig.app.state.set_tool(Tool::Line);
            rig.app.state.tool_event(
                ToolEvent::Click(Pick::free(Vec2::new(5.0, 5.0))),
                None,
                Units::Mm,
            );
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            assert!(rig.app.state.is_drawing());
            go(&mut rig);
            assert!(on_list(&rig) && rig.app.state.is_drawing());
            rig.key(Key::Escape, Modifiers::NONE);
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            assert_eq!(
                rig.ctx.memory(|m| m.focused()),
                rig.app.state.view.canvas_id
            );
            assert!(rig.app.state.is_drawing(), "the shape is still being drawn");
        }

        #[test]
        fn go_to_objects_waits_while_a_message_is_open() {
            let mut rig = drawn();
            let layer = rig.app.state.active_layer();
            let Ok(plan) = rig.app.state.document().layer_deletion(layer) else {
                panic!("no plan")
            };
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
            rig.app.panes.browser.layers.dialog_for_test(layer, plan);
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
            assert!(crate::dialog::modal_open(&rig.ctx));
            go(&mut rig);
            assert!(!on_list(&rig));
        }

        fn ids(rig: &Rig) -> Vec<EntityId> {
            crate::views::objects::objects(&rig.app.state)
        }

        fn selected(rig: &Rig) -> Vec<EntityId> {
            rig.app.state.selection.items.iter().collect()
        }

        /// What a screen reader is told about the list: its size, and the
        /// place, selection and name of the row it is pointed at.
        type Cursor = (usize, Option<(usize, bool, String)>);

        fn cursor(rig: &mut Rig) -> Cursor {
            let out = rig.frame(Vec::new());
            let Some(update) = out.platform_output.accesskit_update else {
                panic!("no tree")
            };
            let nodes: std::collections::HashMap<_, _> = update.nodes.into_iter().collect();
            let Some(list) = nodes.values().find(|n| n.label() == Some(LIST)) else {
                panic!("no list node")
            };
            assert_eq!(list.role(), accesskit::Role::ListBox);
            let row = list.active_descendant().map(|id| {
                let row = &nodes[&id];
                assert_eq!(row.role(), accesskit::Role::ListBoxOption);
                let mut inside = list.children().to_vec();
                let mut i = 0;
                while let Some(child) = inside.get(i) {
                    let more = nodes.get(child).map(|n| n.children().to_vec());
                    inside.extend(more.unwrap_or_default());
                    i += 1;
                }
                assert!(inside.contains(&id), "the row is in the list");
                (
                    row.position_in_set().unwrap_or(usize::MAX),
                    row.is_selected() == Some(true),
                    row.label().unwrap_or_default().to_owned(),
                )
            });
            (list.size_of_set().unwrap_or(0), row)
        }

        fn at(rig: &mut Rig) -> Option<usize> {
            cursor(rig).1.map(|r| r.0)
        }

        fn press(rig: &mut Rig, key: Key) {
            rig.key(key, Modifiers::NONE);
        }

        /// Tab from wherever the focus is until it is on the list.
        fn tab_to_list(rig: &mut Rig) {
            for _ in 0..200 {
                press(rig, Key::Tab);
                if rig.focused() == LIST {
                    return;
                }
            }
            panic!("Tab never reached the list");
        }

        #[test]
        fn the_arrows_walk_all_two_thousand_rows() {
            let mut rig = rig_with_points(2000);
            tab_to_list(&mut rig);
            let (size, row) = cursor(&mut rig);
            assert_eq!(size, 2000);
            let Some((0, false, name)) = row else {
                panic!("not on the first row: {row:?}")
            };
            assert!(name.starts_with("Point "), "{name}");
            press(&mut rig, Key::ArrowDown);
            assert_eq!(at(&mut rig), Some(1));
            press(&mut rig, Key::PageDown);
            let page = at(&mut rig).unwrap_or(0) - 1;
            assert!((5..20).contains(&page), "a page of {page}");
            press(&mut rig, Key::PageUp);
            assert_eq!(at(&mut rig), Some(1));
            press(&mut rig, Key::End);
            assert_eq!(at(&mut rig), Some(1999));
            let last = format!("Point {},", ids(&rig)[1999]);
            assert_eq!(rig.find_like(&last).len(), 1, "scrolled to the last row");
            let built = rig.find_like("Point ").len();
            assert!(built < 40, "{built} rows built");
            press(&mut rig, Key::ArrowDown);
            assert_eq!(at(&mut rig), Some(1999), "stops at the end");
            press(&mut rig, Key::Home);
            assert_eq!(at(&mut rig), Some(0));
            press(&mut rig, Key::ArrowUp);
            assert_eq!(at(&mut rig), Some(0), "stops at the start");
            for i in 1..60 {
                press(&mut rig, Key::ArrowDown);
                assert_eq!(at(&mut rig), Some(i), "row by row past the view");
            }
            assert!(selected(&rig).is_empty(), "moving selects nothing");
        }

        #[test]
        fn enter_and_space_select_as_the_mouse_does() {
            let mut rig = rig_with_points(30);
            let ids = ids(&rig);
            tab_to_list(&mut rig);
            press(&mut rig, Key::ArrowDown);
            press(&mut rig, Key::Enter);
            assert_eq!(selected(&rig), [ids[1]]);
            assert!(cursor(&mut rig).1.is_some_and(|r| r.1), "said selected");
            press(&mut rig, Key::ArrowDown);
            press(&mut rig, Key::Space);
            assert_eq!(selected(&rig), [ids[2]], "plain picks the one");
            press(&mut rig, Key::ArrowDown);
            rig.key(Key::Enter, Modifiers::SHIFT);
            assert_eq!(selected(&rig).len(), 2, "Shift adds");
            press(&mut rig, Key::ArrowDown);
            rig.key(Key::Space, Modifiers::COMMAND);
            assert_eq!(selected(&rig).len(), 3, "Ctrl adds");
            rig.key(Key::Space, Modifiers::COMMAND);
            assert_eq!(selected(&rig).len(), 2, "and takes away");
            assert_eq!(rig.focused(), LIST);
            assert_eq!(at(&mut rig), Some(4));
        }

        #[test]
        fn tab_treats_the_list_as_one_stop_and_does_not_trap() {
            let mut rig = rig_with_points(2000);
            tab_to_list(&mut rig);
            press(&mut rig, Key::End);
            press(&mut rig, Key::Tab);
            let after = rig.focused();
            assert_ne!(after, LIST, "Tab leaves");
            assert!(!after.starts_with("Point "), "past the rows: {after}");
            rig.key(Key::Tab, Modifiers::SHIFT);
            assert_eq!(rig.focused(), LIST, "Shift+Tab comes back");
            assert_eq!(at(&mut rig), Some(1999), "to the row left");
            rig.key(Key::Tab, Modifiers::SHIFT);
            let before = rig.focused();
            assert_ne!(before, LIST, "Shift+Tab leaves the other way");
            assert_ne!(before, after);
            assert!(!before.starts_with("Point "), "{before}");
            press(&mut rig, Key::Tab);
            assert_eq!(rig.focused(), LIST);
            assert_eq!(at(&mut rig), Some(1999));
        }

        fn click_row(rig: &mut Rig, id: EntityId) {
            let rect = rig.find_like(&format!("Point {id},"))[0].1;
            rig.click(rect.center());
        }

        /// #854: a list of the Browser uses no letters, so a tool's letter
        /// works with the keyboard on it, after a click on a row too. The
        /// list's own keys stay with it.
        #[test]
        fn a_tool_letter_works_from_the_browser() {
            let mut rig = rig_with_points(30);
            let all = ids(&rig);
            // A click on a row takes no focus, and the letter works.
            click_row(&mut rig, all[2]);
            press(&mut rig, Key::L);
            assert_eq!(rig.app.state.tool(), Tool::Line);

            // With the keyboard on the list it works too.
            rig.app.state.set_tool(Tool::Select);
            tab_to_list(&mut rig);
            let list = rig.ctx.memory(|m| m.focused());
            press(&mut rig, Key::L);
            assert_eq!(rig.app.state.tool(), Tool::Line);
            let now = |rig: &Rig| rig.ctx.memory(|m| m.focused());
            assert_eq!(now(&rig), list, "the list keeps the keyboard");
            press(&mut rig, Key::ArrowDown);
            assert_eq!(now(&rig), list, "and its arrows");

            // Every other stop of the Browser that isn't a text box.
            let mut tried = 0;
            let mut rig = rig_with_points(3);
            for _ in 0..80 {
                press(&mut rig, Key::Tab);
                let in_browser = rig
                    .ctx
                    .memory(|m| m.focused())
                    .and_then(|f| rig.ctx.read_response(f))
                    .is_some_and(|r| {
                        let at = rig.app.dock.find_tab(&crate::layout::Tab::Browser);
                        at.and_then(|at| rig.app.dock[at.surface][at.node].rect())
                            .is_some_and(|pane| pane.contains(r.rect.center()))
                    });
                // The dock's own tab and close buttons sit above the pane.
                if !in_browser
                    || rig.ctx.text_edit_focused()
                    || rig.focused().contains("tab")
                    || rig.focused() == "BROWSER"
                {
                    continue;
                }
                rig.app.state.set_tool(Tool::Select);
                let on = rig.focused();
                press(&mut rig, Key::L);
                assert_eq!(rig.app.state.tool(), Tool::Line, "on {on:?}");
                tried += 1;
            }
            assert!(tried > 5, "only {tried} stops tried");
        }

        /// A name being typed keeps its letters.
        #[test]
        fn a_letter_typed_in_a_layers_name_stays_in_it() {
            let mut rig = rig_with_points(3);
            let layer = rig.app.state.active_layer();
            rig.app.panes.browser.layers.rename_for_test(layer);
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            assert!(rig.ctx.text_edit_focused(), "not editing");
            press(&mut rig, Key::L);
            assert_eq!(rig.app.state.tool(), Tool::Select);
        }

        /// Delete acts on the selection from the list as on the canvas,
        /// after Enter or a mouse click on a row, as one undo step.
        #[test]
        fn delete_from_the_list_deletes_the_selection() {
            for key in [Key::Delete, Key::Backspace] {
                let mut rig = rig_with_points(30);
                let all = ids(&rig);
                tab_to_list(&mut rig);
                press(&mut rig, Key::ArrowDown);
                press(&mut rig, key);
                assert_eq!(ids(&rig), all, "a row that is only current stays");
                press(&mut rig, Key::Enter);
                press(&mut rig, key);
                assert_eq!(ids(&rig).len(), 29, "{key:?} after Enter");
                assert!(!ids(&rig).contains(&all[1]));
                assert_eq!(rig.focused(), LIST);
                rig.app.state.undo();
                rig.app.state.rebuild();
                assert_eq!(ids(&rig), all, "one undo step");
            }
        }

        #[test]
        fn delete_after_a_click_on_a_row_deletes_it() {
            let mut rig = rig_with_points(30);
            let all = ids(&rig);
            click_row(&mut rig, all[2]);
            assert_eq!(selected(&rig), [all[2]]);
            press(&mut rig, Key::Delete);
            assert_eq!(ids(&rig).len(), 29);
            assert!(!ids(&rig).contains(&all[2]));
        }

        /// Where point `(x, 0)` of [`rig_with_points`] is on the screen.
        fn point_at(rig: &Rig, x: f64) -> Pos2 {
            let view = &rig.app.state.view;
            view.camera.to_screen(Vec2::new(x, 0.0), view.rect)
        }

        /// #977: a mouse click on a tick box leaves the keyboard with the
        /// drawing it took it from.
        #[test]
        fn delete_after_a_click_on_a_tick_box() {
            for key in [Key::Delete, Key::Backspace] {
                let mut rig = rig_with_points(5);
                let all = ids(&rig);
                let on = point_at(&rig, 2.0);
                rig.click(on);
                assert_eq!(selected(&rig), [all[2]]);
                let grid = rig.find_like("Sketch grid")[0].1;
                rig.click(grid.center());
                press(&mut rig, key);
                assert_eq!(ids(&rig).len(), 4, "{key:?}");
            }
        }

        /// #977: a key pressed in the same frame as the selecting click is
        /// let go acts on what that click selected.
        #[test]
        fn delete_in_the_frame_of_the_selecting_click() {
            let mut rig = rig_with_points(5);
            let all = ids(&rig);
            let pos = point_at(&rig, 2.0);
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            rig.frame(vec![Event::PointerMoved(pos)]);
            rig.frame(vec![button(true)]);
            let delete = Event::Key {
                key: Key::Delete,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            rig.frame(vec![button(false), delete]);
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
            assert_eq!(ids(&rig).len(), 4);
            assert!(!ids(&rig).contains(&all[2]));
        }

        /// A click somewhere else ends the list's claim on Delete.
        #[test]
        fn delete_after_leaving_the_list_is_as_before() {
            let mut rig = rig_with_points(30);
            let all = ids(&rig);
            click_row(&mut rig, all[2]);
            let heading = rig.find_like("Objects, ")[0].1;
            rig.click(pos2(heading.center().x, 5.0));
            press(&mut rig, Key::Delete);
            assert_eq!(ids(&rig), all);
        }

        #[test]
        fn delete_from_the_list_leaves_a_locked_layer_alone() {
            let mut rig = rig_with_points(5);
            let all = ids(&rig);
            let layer = rig.app.state.active_layer();
            let lock = locus_doc::Command::SetLayerLocked {
                id: layer,
                locked: true,
            };
            assert!(rig.app.state.apply(&lock).is_ok());
            rig.app.state.rebuild();
            tab_to_list(&mut rig);
            press(&mut rig, Key::Enter);
            press(&mut rig, Key::Delete);
            assert_eq!(ids(&rig), all);
        }

        #[test]
        fn tabbing_in_starts_at_the_first_selected_row() {
            let mut rig = rig_with_points(2000);
            let id = ids(&rig)[1200];
            rig.app.state.selection.items.set_all([id]);
            rig.app.state.rebuild();
            tab_to_list(&mut rig);
            assert_eq!(at(&mut rig), Some(1200));
        }

        /// The arrows are the list's while it has the focus: they neither
        /// move the selection nor pan the drawing.
        #[test]
        fn the_list_keys_do_not_move_the_drawing() {
            let mut rig = rig_with_points(30);
            let id = ids(&rig)[0];
            rig.app.state.selection.items.set_all([id]);
            rig.app.state.rebuild();
            tab_to_list(&mut rig);
            let view = format!("{:?}", rig.app.state.view.camera);
            let undo = rig.app.state.undo_label().map(str::to_owned);
            for key in [
                Key::ArrowDown,
                Key::ArrowUp,
                Key::ArrowLeft,
                Key::ArrowRight,
                Key::Home,
                Key::End,
                Key::PageUp,
                Key::PageDown,
            ] {
                press(&mut rig, key);
                assert_eq!(rig.focused(), LIST, "{key:?} kept the focus");
            }
            assert_eq!(format!("{:?}", rig.app.state.view.camera), view);
            assert_eq!(rig.app.state.undo_label().map(str::to_owned), undo);
            assert_eq!(selected(&rig), [id]);
        }

        #[test]
        fn a_deleted_row_leaves_the_cursor_on_nothing() {
            let mut rig = rig_with_points(30);
            let before = ids(&rig);
            tab_to_list(&mut rig);
            press(&mut rig, Key::ArrowDown);
            press(&mut rig, Key::ArrowDown);
            press(&mut rig, Key::Enter);
            rig.app.state.delete_selection();
            rig.app.state.rebuild();
            press(&mut rig, Key::F24);
            assert_eq!(rig.focused(), LIST);
            assert_eq!(cursor(&mut rig), (29, None), "not on another object");
            press(&mut rig, Key::Enter);
            assert!(selected(&rig).is_empty(), "Enter picks nothing");
            press(&mut rig, Key::ArrowDown);
            let name = cursor(&mut rig).1.map(|r| r.2).unwrap_or_default();
            assert!(
                name.starts_with(&format!("Point {},", before[3])),
                "carries on from the same place: {name}"
            );
            // Undo brings the object back without moving the cursor to it.
            rig.app.state.undo();
            rig.app.state.rebuild();
            press(&mut rig, Key::F24);
            let name = cursor(&mut rig).1.map(|r| r.2).unwrap_or_default();
            assert!(name.starts_with(&format!("Point {},", before[3])), "{name}");
        }

        #[test]
        fn a_row_scrolled_away_by_the_wheel_keeps_the_focus_in_the_list() {
            let mut rig = rig_with_points(2000);
            tab_to_list(&mut rig);
            let first = format!("Point {},", ids(&rig)[0]);
            let over = rig.find_like(&first)[0].1.center();
            rig.frame(vec![
                Event::PointerMoved(over),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -3000.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::NONE,
                    source: egui::MouseWheelSource::Wheel,
                },
            ]);
            for _ in 0..60 {
                rig.frame(Vec::new());
            }
            assert!(rig.find_like(&first).is_empty(), "scrolled away");
            assert_eq!(rig.focused(), LIST);
            assert_eq!(cursor(&mut rig), (2000, None), "no other row instead");
            press(&mut rig, Key::ArrowDown);
            assert_eq!(at(&mut rig), Some(1), "and the arrows bring it back");
        }

        #[test]
        fn a_screen_reader_focus_on_a_row_moves_the_cursor_there() {
            let mut rig = rig_with_points(30);
            let name = format!("Point {},", ids(&rig)[4]);
            let out = rig.frame(Vec::new());
            let Some(update) = out.platform_output.accesskit_update else {
                panic!("no tree")
            };
            let Some((row, _)) = update
                .nodes
                .iter()
                .find(|(_, n)| n.label().is_some_and(|l| l.starts_with(&name)))
            else {
                panic!("no row")
            };
            rig.frame(vec![Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::Focus,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node: *row,
                    data: None,
                },
            )]);
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
            assert_eq!(rig.focused(), LIST);
            assert_eq!(at(&mut rig), Some(4));
        }
    }

    /// #642 stage 5: the Browser's Objects list names every object once
    /// (not the end points that belong to them), grouped under the layer.
    #[test]
    fn the_objects_list_names_each_object() {
        let rig = rig_with_a_line_and_a_circle();
        let rows = rig.find(egui::Role::ListBoxOption, "");
        assert!(rows.is_empty(), "unlabelled rows: {rows:?}");
        let lines = rig.find_like("Line ");
        let circles = rig.find_like("Circle ");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(circles.len(), 1, "{circles:?}");
        assert!(lines[0].0.contains("100.000 mm"), "{}", lines[0].0);
        assert!(lines[0].0.ends_with("Layer 1"), "{}", lines[0].0);
        assert!(
            circles[0].0.contains("diameter 20.000 mm"),
            "{}",
            circles[0].0
        );
        assert!(rig.find_like("Point ").is_empty(), "owned points listed");
    }

    /// The AccessKit nodes of the next few frames, latest version of each,
    /// with the id that has the focus: what a screen reader is given.
    fn tree_after(rig: &mut Rig, frames: usize) -> (Vec<egui::accesskit::Node>, Option<egui::Id>) {
        rig.ctx.enable_accesskit();
        let mut nodes = std::collections::HashMap::new();
        let mut focus = None;
        for _ in 0..frames {
            let out = rig.frame(Vec::new());
            if let Some(update) = out.platform_output.accesskit_update {
                focus = Some(update.focus);
                for (id, n) in update.nodes {
                    nodes.insert(id, n);
                }
            }
        }
        let focus = focus.and_then(|f| nodes.get(&f).map(|_| f)).and_then(|f| {
            rig.ctx
                .memory(|m| m.focused())
                .filter(|id| id.accesskit_id() == f)
        });
        (nodes.into_values().collect(), focus)
    }

    /// #642: a text label's spoken name is its value (that is how AccessKit
    /// names a `Role::Label`), so the status text and the selection words go
    /// in the value, in a polite live region. NVDA heard only the visible
    /// "1 selected" while they were set as the label.
    #[test]
    fn the_status_line_speaks_through_the_value_of_a_live_label() {
        let mut rig = rig_with_a_line_and_a_circle();
        rig.app.state.select_all();
        rig.app.state.rebuild();
        rig.app.state.say("Saved".to_owned());
        let (nodes, _) = tree_after(&mut rig, 4);
        let live: Vec<_> = nodes
            .iter()
            .filter(|n| n.live() == Some(egui::accesskit::Live::Polite))
            .collect();
        assert!(!live.is_empty(), "no polite live region");
        for n in &live {
            assert_eq!(n.role(), egui::accesskit::Role::Label);
            assert!(n.value().is_some(), "a live label speaks its value");
            assert!(n.label().is_none(), "a label on a Label is never spoken");
        }
        let values: Vec<_> = live.iter().filter_map(|n| n.value()).collect();
        assert!(values.iter().any(|v| v.starts_with("Saved")), "{values:?}");
        assert!(
            values.iter().any(|v| v.contains("selected:")),
            "the selection is said with names: {values:?}"
        );
    }

    /// #642: the Objects list's rows are list items that are selected or
    /// not, never checkboxes ("checked") and never toggles.
    #[test]
    fn objects_rows_are_selected_list_items_not_checkboxes() {
        let mut rig = rig_with_a_line_and_a_circle();
        rig.app.state.select_all();
        rig.app.state.rebuild();
        let (nodes, _) = tree_after(&mut rig, 4);
        let rows: Vec<_> = nodes
            .iter()
            .filter(|n| n.role() == egui::accesskit::Role::ListBoxOption)
            .collect();
        assert_eq!(rows.len(), 2, "{rows:?}");
        for r in &rows {
            assert!(r.toggled().is_none(), "a row is not a checkbox: {r:?}");
            assert!(r.is_selected().is_some(), "selected or not: {r:?}");
        }
        assert!(rows.iter().all(|r| r.is_selected() == Some(true)));
        rig.app.state.selection.items.set_all([]);
        rig.app.state.rebuild();
        let (nodes, _) = tree_after(&mut rig, 4);
        assert!(
            nodes
                .iter()
                .filter(|n| n.role() == egui::accesskit::Role::ListBoxOption)
                .all(|r| r.is_selected() == Some(false))
        );
    }

    /// #642 P6: icon-only controls have names a screen reader can speak: the
    /// layer row's lock, eye, export and operation, the group menus, the
    /// search and shortcut buttons (no padding spaces, no bare "?").
    #[test]
    fn icon_controls_are_named() {
        let mut rig = Rig::new();
        let (nodes, _) = tree_after(&mut rig, 6);
        let names: Vec<String> = nodes
            .iter()
            .filter(|n| n.role() == egui::accesskit::Role::Button)
            .filter_map(|n| n.label().map(str::to_owned))
            .collect();
        for want in ["Layer 1: locked", "Layer 1: visible", "Layer 1: exported"] {
            assert!(names.iter().any(|n| n == want), "{want} in {names:?}");
        }
        assert!(
            nodes.iter().any(|n| n
                .label()
                .is_some_and(|l| l.starts_with("Layer 1: operation "))),
            "the operation chip is named"
        );
        assert!(names.iter().any(|n| n == "Create group"), "{names:?}");
        let toggles = nodes
            .iter()
            .filter(|n| {
                n.label()
                    .is_some_and(|l| l.starts_with("Layer 1: ") && !l.contains("operation"))
            })
            .all(|n| n.toggled().is_some());
        assert!(toggles, "lock, eye and export report on/off");
        for n in &names {
            assert_eq!(n.trim(), n, "padding in a name: {n:?}");
            assert_ne!(n, "?");
        }
    }

    /// #642: a button's description never starts by saying its name again
    /// ("Parallel Parallel ..."), and never carries the drag-to-reorder line.
    #[test]
    fn descriptions_do_not_repeat_names() {
        let mut rig = Rig::new();
        let (nodes, _) = tree_after(&mut rig, 6);
        let find = |name: &str| nodes.iter().find(|n| n.label() == Some(name));
        let Some(line) = find("Line") else {
            panic!("no Line button");
        };
        assert_eq!(line.description(), Some("Shortcut L"));
        let Some(parallel) = find("Parallel") else {
            panic!("no Parallel button");
        };
        let d = parallel.description().unwrap_or_default();
        assert!(
            d.starts_with("Select two lines") || d.contains("Select two lines"),
            "{d:?}"
        );
        for n in &nodes {
            let d = n.description().unwrap_or("");
            assert!(
                !d.contains("right-click to unpin"),
                "{:?} / {d:?}",
                n.label()
            );
        }
    }

    /// #642: picking a row says "selected" through the row; the status line
    /// stays quiet for that change, and speaks for a pick in the drawing.
    #[test]
    fn a_row_pick_is_said_once() {
        let mut rig = rig_with_a_line_and_a_circle();
        let selection_live = |nodes: &[egui::accesskit::Node]| {
            nodes
                .iter()
                .filter(|n| n.value().is_some_and(|v| v.ends_with(" selected")))
                .map(|n| n.live())
                .collect::<Vec<_>>()
        };
        let rows = rig.find_like("Circle ");
        let at = rows[0].1.center();
        rig.click(at);
        let (nodes, _) = tree_after(&mut rig, 5);
        assert_eq!(rig.app.state.selection.items.len(), 1);
        let live = selection_live(&nodes);
        assert!(live.contains(&Some(egui::accesskit::Live::Off)), "{live:?}");
        assert!(
            !live.contains(&Some(egui::accesskit::Live::Polite)),
            "{live:?}"
        );
    }

    /// #642: an error dialog tells a screen-reader user what went wrong: the
    /// message is an assertive live region, it is the OK button's
    /// description, and OK has the keyboard when the dialog opens.
    #[test]
    fn the_error_dialog_is_read_and_opens_on_ok() {
        let mut rig = Rig::new();
        rig.app
            .files
            .set_error_for_test("Could not open the file: not a Locus file.");
        let (nodes, focus) = tree_after(&mut rig, 6);
        // The message may also show elsewhere (as plain text); one node of it
        // is the assertive live region.
        let said = nodes.iter().any(|n| {
            n.live() == Some(egui::accesskit::Live::Assertive)
                && n.value()
                    .is_some_and(|v| v.starts_with("Could not open the file"))
        });
        assert!(said, "the message is not an assertive live region");
        let Some(ok) = nodes
            .iter()
            .find(|n| n.label() == Some("OK") && n.role() == egui::accesskit::Role::Button)
        else {
            panic!("no OK button");
        };
        assert!(
            ok.description()
                .is_some_and(|d| d.starts_with("Could not open")),
            "{:?}",
            ok.description()
        );
        assert!(focus.is_some(), "no focus in the dialog");
        let Some(focused) = rig.ctx.memory(|m| m.focused()) else {
            panic!("nothing has the focus");
        };
        let info = rig.ctx.viewport(|v| {
            v.prev_pass
                .widgets
                .info(focused)
                .and_then(|i| i.label.clone())
        });
        assert_eq!(info.as_deref(), Some("OK"));
    }

    /// #642 (owner, 2026-12-22): Delete layer from a Browser floated into its
    /// own window is still drawn in the main window, where a screen reader
    /// can read it, and the floated window behind it takes nothing.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_dialog_from_a_floated_browser_is_drawn_in_the_main_window() {
        let mut rig = Rig::new();
        rig.ctx.set_embed_viewports(false);
        rig.app.undock(
            crate::layout::Tab::Browser,
            egui::pos2(160.0, 140.0),
            egui::vec2(360.0, 480.0),
        );
        rig.app
            .state
            .apply_reporting(&locus_doc::Command::AddLayer {
                name: "Second".to_owned(),
                colour: [1, 2, 3],
                operation: locus_doc::OperationKind::Draw.default_operation(),
            });
        let l2 = *rig
            .app
            .state
            .document()
            .layers()
            .keys()
            .next_back()
            .unwrap();
        let plan = rig.app.state.document().layer_deletion(l2).unwrap();
        // The Layers view syncs itself to the document on its first frames.
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        rig.app.panes.browser.layers.dialog_for_test(l2, plan);
        let (nodes, _) = tree_after(&mut rig, 6);
        assert!(
            nodes
                .iter()
                .any(|n| n.role() == egui::accesskit::Role::Dialog
                    && n.label() == Some("Delete layer")),
            "the dialog is not in the main window's tree"
        );
        assert!(crate::dialog::modal_open(&rig.ctx));
    }

    /// A heading of the Browser opens and shuts on a click on its words, not
    /// only on the arrow beside them.
    #[test]
    fn a_click_on_a_heading_of_the_browser_opens_and_shuts_it() {
        let mut rig = Rig::with_a_selected_line();
        rig.ctx.enable_accesskit();
        let folds = |rig: &mut Rig| {
            let mut out = rig.frame(Vec::new());
            for _ in 0..8 {
                out = rig.frame(Vec::new());
            }
            let Some(tree) = out.platform_output.accesskit_update else {
                panic!("no AccessKit tree");
            };
            tree.nodes
                .into_iter()
                .filter_map(|(_, n)| Some((n.label()?.to_owned(), n.is_expanded()?)))
                .collect::<Vec<_>>()
        };
        let open = |folds: &[(String, bool)], title: &str| {
            let found = folds.iter().find(|f| f.0.split(',').next() == Some(title));
            let Some(found) = found else {
                panic!("no fold {title} in {folds:?}");
            };
            found.1
        };
        // The one that holds the rest goes last.
        for title in [
            "Constraints",
            "Regions",
            "Objects",
            "Layers",
            "Parameters",
            "Recipes",
            "Untitled",
        ] {
            let before = open(&folds(&mut rig), title);
            for want in [!before, before] {
                // The words in the Browser, the leftmost of that name.
                let words = rig.find(egui::Role::Label, title);
                let Some(words) = words.iter().min_by(|a, b| a.min.x.total_cmp(&b.min.x)) else {
                    panic!("no words {title}");
                };
                rig.click(words.center());
                assert_eq!(open(&folds(&mut rig), title), want, "{title}");
            }
        }
    }

    /// #642: the list is closed by default (it gets long quickly). Picking in
    /// the drawing does not open it; opened, it shows the selected row, and
    /// its heading carries the count and the open or closed state for a
    /// screen reader.
    #[test]
    fn the_objects_list_is_closed_until_opened_and_then_shows_the_selection() {
        let mut rig = Rig::with_a_selected_line();
        rig.app.state.selection.items.set_all([]);
        rig.app.state.rebuild();
        rig.ctx.enable_accesskit();
        let expanded = |out: egui::FullOutput| {
            let Some(tree) = out.platform_output.accesskit_update else {
                panic!("no AccessKit tree");
            };
            tree.nodes
                .into_iter()
                .find(|(_, n)| n.label() == Some("Objects, 1"))
                .map(|(_, n)| n.is_expanded())
        };
        let mut out = rig.frame(Vec::new());
        for _ in 0..4 {
            out = rig.frame(Vec::new());
        }
        assert_eq!(
            expanded(out),
            Some(Some(false)),
            "named, with its count, closed"
        );
        assert!(rig.find_like("Line ").is_empty(), "no rows while closed");
        // Picking in the drawing leaves it closed.
        rig.click(line_point(&rig));
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert_eq!(rig.app.state.selection.items.len(), 1);
        assert!(rig.find_like("Line ").is_empty(), "a pick must not open it");
        // Opened, the selected object's row is there.
        rig.open_objects();
        let rows = rig.find_like("Line ");
        assert_eq!(rows.len(), 1, "{rows:?}");
        let out = rig.frame(Vec::new());
        assert_eq!(expanded(out), Some(Some(true)), "open");
    }

    /// Clicking a row selects that object, and the list shows what the
    /// canvas selects.
    #[test]
    fn a_row_selects_its_object_and_follows_the_canvas() {
        let mut rig = rig_with_a_line_and_a_circle();
        let circle = rig.find_like("Circle ")[0].1.center();
        rig.click(circle);
        assert_eq!(rig.app.state.selection.items.len(), 1);
        let name = rig.app.state.selection.items.iter().next();
        let Some(id) = name else {
            panic!("no selection")
        };
        let doc = rig.app.state.document();
        assert_eq!(
            doc.entity(id).map(|e| e.geom.kind()),
            Some(locus_doc::EntityKind::Circle)
        );
        // The canvas picks the line; the list's row says selected.
        rig.click(line_point(&rig));
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        assert_eq!(rig.app.state.selection.items.len(), 1);
        let said = crate::views::objects::selection_text(&rig.app.state);
        assert!(said.starts_with("Line "), "{said}");
        assert!(said.ends_with("selected"), "{said}");
    }

    /// A Ctrl or Shift click on a row adds to the selection even when the
    /// key goes down and up inside the one frame that holds the click, as
    /// a fast synthetic click does: the frame's own modifiers are clear by
    /// its end, the pointer events still carry them.
    #[test]
    fn a_quick_ctrl_or_shift_click_on_a_row_adds_to_the_selection() {
        for held in [Modifiers::COMMAND, Modifiers::SHIFT] {
            let mut rig = rig_with_a_line_and_a_circle();
            let line = rig.find_like("Line ")[0].1.center();
            rig.click(line);
            assert_eq!(rig.app.state.selection.items.len(), 1);
            let at = rig.find_like("Circle ")[0].1.center();
            let button = |pressed| Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: held,
            };
            rig.frame(vec![Event::PointerMoved(at)]);
            rig.frame(vec![button(true), button(false)]);
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
            let said = crate::views::objects::selection_text(&rig.app.state);
            assert!(said.starts_with("2 selected"), "{held:?}: {said}");
        }
    }

    /// A selection made on the canvas scrolls the list to its row, once;
    /// a click on a row does not scroll, and the next frames leave it be.
    #[test]
    fn the_list_scrolls_to_an_object_picked_on_the_canvas() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        let layer = rig.app.state.active_layer();
        let commands = (0..2_000)
            .map(|i| locus_doc::Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom: locus_doc::Geom::Point {
                    pos: Vec2::new(f64::from(i % 50), f64::from(i / 50)),
                },
            })
            .collect();
        let cmd = locus_doc::Command::Compound {
            label: "Many points".to_owned(),
            commands,
        };
        assert!(rig.app.state.apply(&cmd).is_ok());
        rig.app.state.rebuild();
        rig.open_objects();
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        let last = crate::views::objects::objects(&rig.app.state)
            .last()
            .copied();
        let Some(last) = last else {
            panic!("no objects")
        };
        let name = format!("Point {last},");
        assert!(
            rig.find_like(&name).is_empty(),
            "row in view before scrolling"
        );
        rig.app.state.selection.items.set_all([last]);
        rig.app.state.rebuild();
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let rows = rig.find_like(&name);
        assert_eq!(rows.len(), 1, "scrolled to the selected row: {rows:?}");
        // Scrolled away by hand, it stays away: no scroll without a change.
        let at = rows[0].1.center();
        rig.frame(vec![
            Event::PointerMoved(at),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, 2000.0),
                modifiers: Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            },
        ]);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert!(rig.find_like(&name).is_empty(), "scrolled back on its own");
    }

    /// #642: a message said twice in a row, word for word, changes the
    /// status line's accessible name (so a live region announces it again)
    /// but never the text on screen.
    #[test]
    fn a_repeated_message_changes_the_accessible_name_only() {
        let mut rig = Rig::new();
        rig.ctx.enable_accesskit();
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let mut names = Vec::new();
        for _ in 0..2 {
            rig.app.state.say("Saved".to_owned());
            // The name in the frame's AccessKit update that carries it.
            let mut name = None;
            for _ in 0..3 {
                let out = rig.frame(Vec::new());
                if let Some(tree) = out.platform_output.accesskit_update {
                    for (_, node) in &tree.nodes {
                        let live = node.live() == Some(egui::accesskit::Live::Polite);
                        if let Some(l) = node.value().filter(|l| live && l.starts_with("Saved")) {
                            name = Some(l.to_owned());
                        }
                    }
                }
            }
            names.push(name);
        }
        let [Some(first), Some(second)] = &names[..] else {
            panic!("the message wasn't in the tree each time: {names:?}");
        };
        assert_ne!(first, second);
        assert_eq!(first.trim(), second.trim());
        assert_eq!(rig.app.state.hint(), "Saved", "the visible text is plain");
    }

    /// #642: Ctrl+Z says what it undid in the status bar's live region.
    #[test]
    fn ctrl_z_is_said_in_the_status_bar() {
        let mut rig = rig_with_a_line_and_a_circle();
        rig.key(egui::Key::Z, Modifiers::COMMAND);
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        let said = rig.find_like("Undid ");
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].0.contains("more to undo"), "{}", said[0].0);
    }

    #[test]
    fn the_drawing_and_the_selection_are_said_in_words() {
        let mut rig = rig_with_a_line_and_a_circle();
        let s = crate::views::objects::drawing_summary(&rig.app.state, Units::Mm);
        assert!(s.starts_with("2 objects"), "{s}");
        assert!(
            s.contains("constrained") || s.contains("degrees of freedom"),
            "{s}"
        );
        assert!(s.contains(" by "), "{s}");
        assert_eq!(
            crate::views::objects::selection_text(&rig.app.state),
            "Nothing selected"
        );
        rig.app.state.select_all();
        let said = crate::views::objects::selection_text(&rig.app.state);
        // Shapes are named before the end points that Select all also takes.
        assert!(
            said.starts_with("5 selected: Line ")
                && said.contains(", Circle ")
                && said.ends_with(" and 3 more"),
            "{said}"
        );
    }

    /// The list stays fast with ten thousand objects: only the rows in view
    /// are built, and the row list is rebuilt only when the scene is.
    #[test]
    fn ten_thousand_objects_keep_the_list_fast() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        let layer = rig.app.state.active_layer();
        let commands = (0..10_000)
            .map(|i| locus_doc::Command::AddEntity {
                layer,
                construction: false,
                style: Default::default(),
                geom: locus_doc::Geom::Point {
                    pos: Vec2::new(f64::from(i % 100), f64::from(i / 100)),
                },
            })
            .collect();
        let cmd = locus_doc::Command::Compound {
            label: "Many points".to_owned(),
            commands,
        };
        assert!(rig.app.state.apply(&cmd).is_ok());
        rig.app.state.rebuild();
        rig.open_objects();
        rig.frame(Vec::new());
        let t = std::time::Instant::now();
        for _ in 0..5 {
            rig.frame(Vec::new());
        }
        let per_frame = t.elapsed().as_secs_f64() / 5.0;
        let built = rig.find_like("Point ").len();
        assert!(
            built > 0 && built < 100,
            "{built} rows built for 10 000 objects"
        );
        println!("OBJECTS per frame {per_frame:.4} s, {built} rows");
        assert!(per_frame < 1.0, "{per_frame:.3} s a frame");
        let n = crate::views::objects::objects(&rig.app.state).len();
        assert_eq!(n, 10_000);
        // A pick on the canvas scrolls to its row without a slow frame.
        let ids = crate::views::objects::objects(&rig.app.state);
        let Some(&last) = ids.last() else {
            panic!("none")
        };
        rig.app.state.selection.items.set_all([last]);
        rig.app.state.rebuild();
        let t = std::time::Instant::now();
        for _ in 0..5 {
            rig.frame(Vec::new());
        }
        let scrolled = t.elapsed().as_secs_f64() / 5.0;
        println!("OBJECTS after the scroll {scrolled:.4} s a frame");
        assert_eq!(rig.find_like(&format!("Point {last},")).len(), 1);
        assert!(scrolled < 1.0, "{scrolled:.3} s a frame");
    }

    /// #623: every colour swatch in the window opens its picker, the
    /// Inspector's as well as the Browser's.
    #[test]
    fn every_colour_swatch_opens_its_picker() {
        for selected in [false, true] {
            let mut rig = Rig::with_a_selected_line();
            // With a scheme, and the Colours pane showing its swatches too.
            let colour = locus_export::library::LibColour {
                name: String::new(),
                rgb: [183, 65, 14],
            };
            rig.app.settings.library.schemes = vec![locus_export::library::LibScheme {
                uid: 1,
                name: "Autumn".to_owned(),
                colours: vec![colour.clone(), colour],
            }];
            rig.app.toggle_tab(crate::layout::Tab::Palette);
            rig.app.toggle_tab(crate::layout::Tab::Colours);
            if !selected {
                rig.app.state.selection.items.clear();
            }
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
            let mut wells = rig.find(egui::Role::ColorWell, "Color");
            // Not the ones scrolled out of their pane.
            wells.retain(|r| r.width() > 8.0 && r.height() > 8.0);
            assert!(wells.len() >= 2, "{wells:?}");
            for r in wells {
                rig.click(r.center());
                assert!(
                    egui::Popup::is_any_open(&rig.ctx),
                    "the swatch at {r:?} opened nothing, selected {selected}"
                );
                rig.key(egui::Key::Escape, Modifiers::NONE);
                for _ in 0..4 {
                    rig.frame(Vec::new());
                }
                assert!(!egui::Popup::is_any_open(&rig.ctx), "Esc shuts it");
                // One Esc does one thing (#854).
                assert_eq!(
                    rig.app.state.selection.items.iter().next().is_some(),
                    selected,
                    "Esc went on past the pop-up"
                );
            }
        }
    }

    /// #854: Esc with a menu open shuts the menu and goes no further: the
    /// drawing keeps its selection and the keyboard is back on the menu.
    #[test]
    fn esc_with_a_menu_open_shuts_only_the_menu() {
        let mut rig = Rig::with_a_selected_line();
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        for _ in 0..40 {
            if rig.focused() == "View" {
                break;
            }
            rig.key(egui::Key::Tab, Modifiers::NONE);
        }
        assert_eq!(rig.focused(), "View");
        rig.key(egui::Key::Enter, Modifiers::NONE);
        assert!(egui::Popup::is_any_open(&rig.ctx), "Enter opens the menu");
        rig.key(egui::Key::Tab, Modifiers::NONE);
        rig.key(egui::Key::Escape, Modifiers::NONE);
        rig.frame(Vec::new());
        assert!(!egui::Popup::is_any_open(&rig.ctx), "the menu is shut");
        assert!(rig.app.state.selection.items.iter().next().is_some());
        assert_eq!(rig.focused(), "View");
    }

    fn openers(rig: &Rig) -> Vec<(egui::Role, Rect)> {
        let mut found: Vec<(egui::Role, Rect)> = rig
            .find(egui::Role::Button, "View")
            .into_iter()
            .map(|r| (egui::Role::Button, r))
            .collect();
        rig.ctx.viewport(|v| {
            let widgets = &v.prev_pass.widgets;
            found.extend(
                widgets
                    .layers()
                    .flat_map(|(_, w)| w.iter())
                    .filter(|w| w.enabled && w.interact_rect.height() > 8.0)
                    .filter_map(|w| Some((widgets.info(w.id)?.role, w.interact_rect)))
                    .filter(|(role, _)| {
                        matches!(role, egui::Role::ComboBox | egui::Role::ColorWell)
                    }),
            );
        });
        found
    }
    fn in_pop_up(rig: &Rig) -> bool {
        rig.ctx
            .memory(|m| m.focused())
            .and_then(|id| rig.ctx.read_response(id))
            .is_some_and(|r| r.layer_id.order == egui::Order::Foreground)
    }
    fn ready_with_a_line() -> Rig {
        let mut rig = Rig::with_a_selected_line();
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        rig
    }

    /// #854: Tab with a menu, list or colour pop-up open goes into it, however
    /// it was opened. With nothing in it focused, egui started at the menu bar.
    #[test]
    fn tab_goes_into_an_open_pop_up() {
        let found = openers(&ready_with_a_line());
        for role in [
            egui::Role::Button,
            egui::Role::ComboBox,
            egui::Role::ColorWell,
        ] {
            assert!(found.iter().any(|(r, _)| *r == role), "{role:?}: {found:?}");
        }
        let mut bad = Vec::new();
        for (role, rect) in found {
            for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
                let mut rig = ready_with_a_line();
                rig.click(rect.center());
                assert!(egui::Popup::is_any_open(&rig.ctx), "{role:?} {rect:?}");
                rig.key(egui::Key::Tab, modifiers);
                if !egui::Popup::is_any_open(&rig.ctx) || !in_pop_up(&rig) {
                    bad.push((role, rect.min, modifiers.shift, rig.focused()));
                }
            }
        }
        // A menu opened from its button with the keyboard.
        let mut rig = ready_with_a_line();
        for _ in 0..40 {
            if rig.focused() == "View" {
                break;
            }
            rig.key(egui::Key::Tab, Modifiers::NONE);
        }
        rig.key(egui::Key::Enter, Modifiers::NONE);
        rig.key(egui::Key::Tab, Modifiers::NONE);
        if !in_pop_up(&rig) {
            bad.push((egui::Role::Button, Pos2::ZERO, false, rig.focused()));
        }
        assert!(bad.is_empty(), "Tab left the pop-up: {bad:#?}");
    }

    /// #854: once in a pop-up, Tab and Shift+Tab go round it, Esc shuts it
    /// and the keyboard is where it was, and the drawing keeps its selection.
    #[test]
    fn tab_stays_round_an_open_pop_up_until_esc() {
        for role in [
            egui::Role::Button,
            egui::Role::ComboBox,
            egui::Role::ColorWell,
        ] {
            for modifiers in [Modifiers::NONE, Modifiers::SHIFT] {
                let mut rig = ready_with_a_line();
                let rect = openers(&rig)
                    .into_iter()
                    .find(|(r, _)| *r == role)
                    .map(|(_, rect)| rect)
                    .unwrap_or_else(|| panic!("no {role:?}"));
                rig.click(rect.center());
                let was = rig.ctx.memory(|m| m.focused());
                let mut seen = Vec::new();
                for n in 0..45 {
                    rig.key(egui::Key::Tab, modifiers);
                    assert!(egui::Popup::is_any_open(&rig.ctx), "{role:?} {n}");
                    assert!(in_pop_up(&rig), "{role:?} {modifiers:?}: left at {n}");
                    seen.push(rig.ctx.memory(|m| m.focused()));
                }
                // Round, not stuck on the end.
                let round = seen.iter().skip(1).filter(|id| **id == seen[0]).count();
                assert!(round >= 1, "{role:?} {modifiers:?}: never came round");
                assert!(seen.windows(2).any(|w| w[0] != w[1]), "{role:?}: stuck");
                rig.key(egui::Key::Escape, Modifiers::NONE);
                rig.frame(Vec::new());
                assert!(
                    !egui::Popup::is_any_open(&rig.ctx),
                    "{role:?}: Esc shuts it"
                );
                assert_eq!(rig.ctx.memory(|m| m.focused()), was, "{role:?}");
                assert!(rig.app.state.selection.items.iter().next().is_some());
            }
        }
    }

    /// #854: a text box in a pop-up still takes typing once Tab reaches it.
    #[test]
    #[allow(clippy::expect_used)]
    fn a_text_box_in_a_pop_up_takes_typing() {
        let mut rig = ready_with_a_line();
        let rect = openers(&rig)
            .into_iter()
            .find(|(r, _)| *r == egui::Role::ColorWell)
            .map(|(_, rect)| rect)
            .expect("a swatch");
        rig.click(rect.center());
        let hex = |rig: &Rig| {
            rig.ctx.memory(|m| m.focused()).is_some_and(|id| {
                rig.ctx.viewport(|v| {
                    v.prev_pass
                        .widgets
                        .info(id)
                        .is_some_and(|i| i.role == egui::Role::TextInput)
                })
            })
        };
        for _ in 0..12 {
            if hex(&rig) {
                break;
            }
            rig.key(egui::Key::Tab, Modifiers::NONE);
        }
        assert!(hex(&rig), "Tab reaches the hex box");
        rig.key(egui::Key::A, Modifiers::COMMAND);
        rig.frame(vec![Event::Text("12ab34".to_owned())]);
        rig.key(egui::Key::Enter, Modifiers::NONE);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        // The swatch's own value, as a screen reader hears it.
        let shown = rig.ctx.viewport(|v| {
            let widgets = &v.prev_pass.widgets;
            widgets
                .layers()
                .flat_map(|(_, w)| w.iter())
                .filter(|w| w.interact_rect.center().distance(rect.center()) < 2.0)
                .find_map(|w| widgets.info(w.id)?.current_text_value.clone())
        });
        assert_eq!(shown.as_deref(), Some("#12ab34"));
    }

    /// #642: the arrow that opens a pattern's or mirror's settings has a name.
    #[test]
    #[allow(clippy::expect_used)]
    fn a_recipe_row_names_its_arrow() {
        let mut rig = Rig::with_a_selected_line();
        let line = rig.app.state.selection.items.iter().next().expect("a line");
        rig.app.state.set_tool(Tool::Line);
        for p in [Vec2::new(0.0, 20.0), Vec2::new(100.0, 50.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        rig.app.state.select_all();
        let axis = rig
            .app
            .state
            .selection
            .items
            .iter()
            .find(|id| *id != line && rig.app.state.document().line(*id).is_some())
            .expect("a second line");
        rig.app
            .state
            .apply_reporting(&locus_doc::Command::AddRecipe {
                kind: locus_doc::RecipeKind::Mirror { axis },
                sources: vec![line],
            });
        for _ in 0..6 {
            rig.frame(Vec::new());
        }
        assert_eq!(rig.find(egui::Role::Button, "Mirror 1 settings").len(), 1);
    }

    /// #854: Esc does the same with the pointer off the drawing as over
    /// it, whatever the tool.
    #[test]
    fn esc_does_the_same_with_the_pointer_off_the_drawing() {
        use crate::modify_tool::Modify;
        #[derive(Clone, Copy, Debug)]
        enum Armed {
            Draw(Tool),
            Change(Modify),
            Pan,
        }
        let all = Tool::DRAWING
            .into_iter()
            .chain([Tool::Select, Tool::Measure, Tool::Paint])
            .map(Armed::Draw)
            .chain(Modify::ALL.into_iter().map(Armed::Change))
            .chain([Armed::Pan]);
        // After Esc: the tool, whether it pans, and what stays selected.
        let run = |armed: Armed, clicked: bool, away: Option<Event>| {
            let mut rig = Rig::with_a_selected_line();
            let over = rig.app.state.view.rect.center() + egui::vec2(60.0, 80.0);
            if clicked {
                rig.click(over);
                rig.app.state.select_all();
            }
            match armed {
                Armed::Draw(tool) => rig.app.state.set_tool(tool),
                Armed::Change(m) => rig.app.state.set_modify(m),
                Armed::Pan => rig.app.state.view.pan_mode = true,
            }
            rig.frame(vec![Event::PointerMoved(over)]);
            rig.frame(Vec::new());
            rig.frame(vec![away.unwrap_or(Event::PointerMoved(over))]);
            rig.frame(Vec::new());
            rig.key(egui::Key::Escape, Modifiers::NONE);
            rig.frame(Vec::new());
            let s = &rig.app.state;
            (
                s.tool(),
                s.modify(),
                s.view.pan_mode,
                s.selection.items.iter().count(),
            )
        };
        let mut wrong = Vec::new();
        for armed in all {
            for clicked in [true, false] {
                let want = run(armed, clicked, None);
                // Over the drawing Esc leaves the tool.
                assert_eq!(
                    (want.0, want.1, want.2),
                    (Tool::Select, None, false),
                    "{armed:?}"
                );
                for away in [
                    Event::PointerMoved(egui::pos2(60.0, 400.0)),
                    Event::PointerGone,
                ] {
                    let got = run(armed, clicked, Some(away.clone()));
                    if got != want {
                        wrong.push(format!(
                            "{armed:?} clicked={clicked} {away:?}: {got:?}, over the drawing {want:?}"
                        ));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// #854: Esc in a field is the field's, not the tool's.
    #[test]
    #[allow(clippy::expect_used)]
    fn esc_in_a_field_leaves_the_tool_alone() {
        let mut rig = Rig::with_a_selected_line();
        let drawing = rig.app.state.view.rect;
        rig.app
            .state
            .set_modify(crate::modify_tool::Modify::Transform(
                crate::modify_tool::TransformMode::Move,
            ));
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let field = rig
            .ctx
            .viewport(|v| {
                let widgets = &v.prev_pass.widgets;
                widgets
                    .layers()
                    .flat_map(|(_, w)| w.iter())
                    .find(|w| {
                        !drawing.contains(w.interact_rect.center())
                            && widgets.info(w.id).is_some_and(|i| {
                                matches!(i.role, egui::Role::TextInput | egui::Role::SpinButton)
                            })
                    })
                    .map(|w| w.interact_rect.center())
            })
            .expect("a field outside the drawing");
        rig.click(field);
        assert_ne!(rig.focused(), "Drawing");
        rig.frame(vec![Event::PointerGone]);
        rig.key(egui::Key::Escape, Modifiers::NONE);
        assert_eq!(
            rig.app.state.modify(),
            Some(crate::modify_tool::Modify::Transform(
                crate::modify_tool::TransformMode::Move
            ))
        );
    }

    /// Draws one window's frame as eframe's renderer does: take the new
    /// textures, draw, then drop the freed ones. Returns how many shapes
    /// asked for a texture the renderer doesn't have.
    fn render(
        mut out: egui::FullOutput,
        textures: &std::cell::RefCell<std::collections::HashSet<egui::TextureId>>,
    ) -> usize {
        fn used(shape: &egui::Shape, into: &mut Vec<egui::TextureId>) {
            match shape {
                egui::Shape::Vec(all) => all.iter().for_each(|s| used(s, into)),
                egui::Shape::Rect(r) => into.push(r.fill_texture_id()),
                egui::Shape::Mesh(m) => into.push(m.texture_id),
                _ => {}
            }
        }
        let mut live = textures.borrow_mut();
        live.extend(out.textures_delta.set.keys().copied());
        let mut ids = Vec::new();
        for s in &out.shapes {
            used(&s.shape, &mut ids);
        }
        let missing = ids
            .iter()
            .filter(|id| **id != egui::TextureId::default() && !live.contains(id))
            .count();
        for id in &out.textures_delta.free {
            live.remove(id);
        }
        out.textures_delta.clear();
        missing
    }

    /// #623: the picker has all its controls on screen, however many panes
    /// are in windows of their own. egui's picker draws its gradients from a
    /// cache that each window's frame empties.
    #[test]
    fn a_colour_picker_draws_in_full_beside_pane_windows() {
        use crate::layout::Tab;
        use std::{cell::RefCell, rc::Rc};
        for windows in [vec![], vec![Tab::History], vec![Tab::History, Tab::Colours]] {
            let mut rig = Rig::with_a_selected_line();
            rig.ctx.set_embed_viewports(false);
            let textures: Rc<RefCell<std::collections::HashSet<egui::TextureId>>> = Rc::default();
            let shared = textures.clone();
            egui::Context::set_immediate_viewport_renderer(move |ctx, window| {
                let id = window.ids.this;
                let mut show = window.viewport_ui_cb;
                let input = egui::RawInput {
                    viewport_id: id,
                    viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 320.0))),
                    focused: false,
                    ..Default::default()
                };
                render(ctx.run_ui(input, |ui| show(ui)), &shared);
            });
            for tab in &windows {
                rig.app.undock(*tab, Pos2::ZERO, vec2(300.0, 300.0));
            }
            for _ in 0..6 {
                let out = rig.raw_frame(Vec::new());
                render(out, &textures);
            }
            let mut wells = rig.find(egui::Role::ColorWell, "Color");
            wells.retain(|r| r.width() > 8.0 && r.height() > 8.0);
            assert!(wells.len() >= 2, "{wells:?}");
            // Each of them: the Inspector's Stroke and the Browser's.
            for well in wells {
                let p = well.center();
                let button = |pressed| Event::PointerButton {
                    pos: p,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                let mut events = vec![
                    vec![Event::PointerMoved(p)],
                    vec![button(true)],
                    vec![button(false)],
                ];
                events.resize(10, vec![]);
                let mut missing = Vec::new();
                for e in events {
                    let out = rig.raw_frame(e);
                    missing.push(render(out, &textures));
                }
                assert!(
                    egui::Popup::is_any_open(&rig.ctx),
                    "opened with {windows:?}"
                );
                assert!(
                    missing.iter().all(|n| *n == 0),
                    "shapes without their texture, per frame, with {windows:?}: {missing:?}"
                );
                for label in ["Saturation and brightness", "Hue"] {
                    let found = rig.find(egui::Role::Slider, label);
                    assert_eq!(found.len(), 1, "{label}, from {well:?}");
                }
                egui::Popup::close_all(&rig.ctx);
                for _ in 0..3 {
                    let out = rig.raw_frame(Vec::new());
                    render(out, &textures);
                }
            }
        }
    }

    /// #623: Shift+click on a scheme colour outlines a rectangle that was
    /// selected by clicking inside it, which selects its region and none of
    /// its curves.
    #[test]
    fn shift_click_on_a_scheme_colour_outlines_the_selected_region() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [Vec2::new(0.0, 0.0), Vec2::new(60.0, 40.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        rig.app.state.rebuild();
        let region = rig.app.state.regions()[0].clone();
        rig.app.state.selection.items.clear();
        rig.app
            .state
            .selection
            .regions
            .selected
            .insert(region.key.clone());
        rig.app.settings.library.schemes = vec![locus_export::library::LibScheme {
            uid: 1,
            name: "Autumn".to_owned(),
            colours: vec![locus_export::library::LibColour {
                name: String::new(),
                rgb: [183, 65, 14],
            }],
        }];
        rig.app.toggle_tab(crate::layout::Tab::Colours);
        for _ in 0..6 {
            rig.frame(Vec::new());
        }
        let tiles = rig.find(egui::Role::Button, "#b7410e");
        let Some(tile) = tiles.first() else {
            panic!("the scheme's colour isn't in the pane");
        };
        let at = tile.center();
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::SHIFT,
        };
        rig.frame(vec![
            Event::ModifiersChanged(Modifiers::SHIFT),
            Event::PointerMoved(at),
        ]);
        rig.frame(vec![button(true)]);
        rig.frame(vec![button(false)]);
        rig.frame(Vec::new());
        for e in &region.outer.edges {
            let id = locus_doc::EntityId::new(e.source);
            let stroke = rig.app.state.document().entity(id).map(|e| e.style.stroke);
            assert_eq!(stroke, Some(locus_doc::Stroke::Colour([183, 65, 14])));
        }
    }

    /// A rig with the Colours pane on show and no schemes.
    fn colours_rig() -> Rig {
        let mut rig = Rig::new();
        rig.app.settings.library.schemes = Vec::new();
        rig.app.toggle_tab(crate::layout::Tab::Colours);
        for _ in 0..6 {
            rig.frame(Vec::new());
        }
        rig
    }

    fn open_scheme_window(rig: &mut Rig) {
        let open = control(rig, "Make a scheme…");
        rig.click(open);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        assert!(!rig.find_like("Colour wheel").is_empty(), "no window");
    }

    /// #1085: the maker is a window of its own over an unchanged pane. Only
    /// Save writes the library; the drawing never changes.
    #[test]
    fn the_scheme_wheel_saves_to_the_library_alone() {
        for end in ["Save scheme", "Cancel", "Esc"] {
            let mut rig = colours_rig();
            let scene = rig.app.state.doc.scene_stamp;
            open_scheme_window(&mut rig);
            // The pane is as it was, and the button keeps the one window.
            let open = control(&mut rig, "Make a scheme…");
            rig.click(open);
            assert_eq!(rig.find_like("Colour wheel").len(), 1);
            if end == "Esc" {
                rig.key(egui::Key::Escape, Modifiers::NONE);
            } else {
                let at = control(&mut rig, end);
                rig.click(at);
            }
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            assert!(rig.find_like("Colour wheel").is_empty(), "{end}");
            let made = &rig.app.settings.library.schemes;
            assert_eq!(made.len(), usize::from(end == "Save scheme"), "{end}");
            if let Some(scheme) = made.first() {
                assert_eq!(scheme.name, "Three spaced");
                assert_eq!(scheme.colours.len(), 3);
                assert_eq!(rig.app.settings.scheme, Some(scheme.uid), "chosen");
            }
            assert_eq!(rig.app.state.doc.scene_stamp, scene);
        }
    }

    /// #1085: the arrows on the wheel turn a colour, and nudge nothing.
    #[test]
    fn arrows_on_the_scheme_wheel_leave_the_selection_where_it_is() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [Vec2::new(0.0, 0.0), Vec2::new(60.0, 40.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        rig.app.state.rebuild();
        let first = rig.app.state.document().entities().iter().next().unwrap().0;
        rig.app.state.selection.items.set_all([first]);
        rig.app.toggle_tab(crate::layout::Tab::Colours);
        for _ in 0..6 {
            rig.frame(Vec::new());
        }
        open_scheme_window(&mut rig);
        let scene = rig.app.state.doc.scene_stamp;
        // The middle of the disc: no point there.
        let wheel = rig.find_like("Colour wheel")[0].1;
        rig.click(wheel.center());
        for key in [egui::Key::ArrowLeft, egui::Key::ArrowUp, egui::Key::ArrowUp] {
            rig.key(key, Modifiers::NONE);
        }
        assert_eq!(rig.app.state.doc.scene_stamp, scene);
        assert!(
            rig.focused().starts_with("Colour wheel"),
            "{}",
            rig.focused()
        );
    }

    /// #642: a quick Shift+click on a scheme colour (the key down and up in
    /// the one frame that holds the click) still outlines, and a quick plain
    /// click still fills: the click's own modifiers decide, not the frame's.
    #[test]
    fn a_quick_click_on_a_scheme_colour_fills_and_a_quick_shift_click_outlines() {
        for held in [Modifiers::NONE, Modifiers::SHIFT] {
            let mut rig = Rig::new();
            rig.app.state.load(locus_doc::Document::new());
            rig.app.state.set_tool(Tool::RectCorner);
            for p in [Vec2::new(0.0, 0.0), Vec2::new(60.0, 40.0)] {
                rig.app
                    .state
                    .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            rig.app.state.set_tool(Tool::Select);
            rig.app.state.rebuild();
            let region = rig.app.state.regions()[0].clone();
            rig.app.state.selection.items.clear();
            rig.app
                .state
                .selection
                .regions
                .selected
                .insert(region.key.clone());
            rig.app.settings.library.schemes = vec![locus_export::library::LibScheme {
                uid: 1,
                name: "Autumn".to_owned(),
                colours: vec![locus_export::library::LibColour {
                    name: String::new(),
                    rgb: [183, 65, 14],
                }],
            }];
            rig.app.toggle_tab(crate::layout::Tab::Colours);
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
            let tiles = rig.find(egui::Role::Button, "#b7410e");
            let Some(tile) = tiles.first() else {
                panic!("the scheme's colour isn't in the pane");
            };
            let at = tile.center();
            let button = |pressed| Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: held,
            };
            rig.frame(vec![Event::PointerMoved(at)]);
            rig.frame(vec![button(true), button(false)]);
            rig.frame(Vec::new());
            let outlined = region.outer.edges.iter().all(|e| {
                let id = locus_doc::EntityId::new(e.source);
                rig.app
                    .state
                    .document()
                    .entity(id)
                    .is_some_and(|e| e.style.stroke == locus_doc::Stroke::Colour([183, 65, 14]))
            });
            let filled = rig
                .app
                .state
                .resolved_fill(&region.key)
                .is_some_and(|f| f.fill.colour() == Some([183, 65, 14]));
            assert_eq!(outlined, held == Modifiers::SHIFT, "outline, {held:?}");
            assert_eq!(filled, held == Modifiers::NONE, "fill, {held:?}");
        }
    }

    /// The widths of the lines and circles painted in one frame.
    fn stroke_widths(out: &egui::FullOutput) -> std::collections::BTreeSet<u32> {
        use egui::epaint::Shape;
        fn walk(s: &Shape, into: &mut std::collections::BTreeSet<u32>) {
            let mut add = |w: f32| {
                into.insert((w * 10.0).round() as u32);
            };
            match s {
                Shape::Path(p) => add(p.stroke.width),
                Shape::LineSegment { stroke, .. } => add(stroke.width),
                Shape::Circle(c) => add(c.stroke.width),
                Shape::Vec(v) => v.iter().for_each(|s| walk(s, into)),
                _ => {}
            }
        }
        let mut widths = std::collections::BTreeSet::new();
        for clipped in &out.shapes {
            walk(&clipped.shape, &mut widths);
        }
        widths
    }

    /// #642 (WCAG 1.4.1): normal, hovered and selected geometry differ in
    /// how it is drawn, not only in its colour: a hover is a little
    /// thicker, a selection thicker still, with a casing and a halo.
    #[test]
    fn selected_hovered_and_plain_curves_differ_in_width_not_only_colour() {
        let mut rig = Rig::with_a_selected_line();
        let Some(line) = rig
            .app
            .state
            .doc
            .scene
            .items
            .iter()
            .find(|i| matches!(i.shape, crate::scene::Shape::Line(_)))
            .map(|i| i.id)
        else {
            panic!("no line")
        };
        let selected = stroke_widths(&rig.frame(Vec::new()));
        rig.app.state.selection.items.clear();
        rig.app.state.rebuild();
        let plain = stroke_widths(&rig.frame(Vec::new()));
        // Highlighted as a hover is: by the list, the drop path.
        rig.app.state.selection.highlight = std::iter::once(line).collect();
        let hovered = stroke_widths(&rig.frame(Vec::new()));
        assert!(plain.contains(&16), "ordinary curves are 1.6 pt: {plain:?}");
        assert!(hovered.contains(&24), "hover is 2.4 pt: {hovered:?}");
        assert!(!plain.contains(&24));
        // Selected: the 3.2 pt line, its 5.6 pt casing, its 9.2 pt halo.
        for w in [32, 56, 92] {
            assert!(selected.contains(&w), "{w} missing from {selected:?}");
            assert!(!plain.contains(&w) && !hovered.contains(&w));
        }
    }

    /// #642: Select all on 3 000 curves draws each three times (halo, casing,
    /// line) and must stay cheap. Bounds are loose (this also runs in a
    /// debug build); the figure is printed for release runs.
    #[test]
    fn select_all_on_three_thousand_curves_stays_fast() {
        use locus_doc::{Command, Geom};
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        let layer = rig.app.state.active_layer();
        let mut commands = Vec::new();
        let mut next = 2_u64; // ids follow the layer's, one per entity
        let add = |geom| Command::AddEntity {
            layer,
            construction: false,
            style: Default::default(),
            geom,
        };
        for i in 0..1_500 {
            let (x, y) = (f64::from(i % 50) * 5.0, f64::from(i / 50) * 5.0);
            commands.push(add(Geom::Point {
                pos: Vec2::new(x, y),
            }));
            commands.push(add(Geom::Circle {
                center: locus_doc::EntityId::new(next),
                radius: 1.5,
            }));
            next += 2;
            let (a, b) = (next, next + 1);
            commands.push(add(Geom::Point {
                pos: Vec2::new(x, y + 200.0),
            }));
            commands.push(add(Geom::Point {
                pos: Vec2::new(x + 3.0, y + 202.0),
            }));
            commands.push(add(Geom::Line {
                start: locus_doc::EntityId::new(a),
                end: locus_doc::EntityId::new(b),
            }));
            next += 3;
        }
        let cmd = Command::Compound {
            label: "Many curves".to_owned(),
            commands,
        };
        assert!(rig.app.state.apply(&cmd).is_ok());
        rig.app.state.rebuild();
        let time = |rig: &mut Rig| {
            for _ in 0..3 {
                rig.frame(Vec::new());
            }
            let t = std::time::Instant::now();
            for _ in 0..10 {
                // The shapes are turned into triangles too, as a real frame's are.
                let out = rig.frame(Vec::new());
                let ppp = out.pixels_per_point;
                std::hint::black_box(rig.ctx.tessellate(out.shapes, ppp));
            }
            t.elapsed().as_secs_f64() * 100.0 // ms a frame
        };
        let plain = time(&mut rig);
        rig.app.state.select_all();
        rig.app.state.rebuild();
        let selected = time(&mut rig);
        println!("SELECT-ALL plain {plain:.2} ms, selected {selected:.2} ms a frame");
        let curves = rig
            .app
            .state
            .doc
            .scene
            .items
            .iter()
            .filter(|i| !matches!(i.shape, crate::scene::Shape::Point(_)))
            .count();
        assert_eq!(curves, 3_000);
        assert!(selected < 2_000.0, "{selected:.1} ms a frame");
        // A mass selection is still thicker than the rest, without the
        // halo and casing that cost the time.
        let widths = stroke_widths(&rig.frame(Vec::new()));
        assert!(widths.contains(&32), "{widths:?}");
        assert!(!widths.contains(&92) && !widths.contains(&56), "{widths:?}");
    }

    /// #744: in a draw tool Tab moves between the on-canvas fields only.
    /// It used to move the keyboard focus too, so Enter after two Tabs
    /// placed the shape and pressed whatever had the focus (a menu).
    #[test]
    fn tab_in_a_draw_tool_leaves_the_focus_alone() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::Polygon);
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        let at = pos2(700.0, 400.0);
        rig.click(at);
        let over = at + vec2(60.0, 0.0);
        rig.frame(vec![Event::PointerMoved(over)]);
        let tab = |pressed| Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for _ in 0..2 {
            rig.frame(vec![tab(true)]);
            rig.frame(vec![tab(false)]);
            rig.frame(vec![Event::PointerMoved(over)]);
        }
        assert_eq!(
            rig.focused().replace("Drawing", ""),
            "",
            "Tab moved the focus onto a widget"
        );
        rig.key(egui::Key::Enter, Modifiers::NONE);
        assert!(!egui::Popup::is_any_open(&rig.ctx), "Enter opened a menu");
    }

    /// The Paint brush's options (Smoothing, Contour, Speed affects width)
    /// live in the Inspector under a "Paint brush" heading, only while Paint
    /// is the tool, and nowhere in the palette; with the Inspector closed or
    /// behind another tab the options bar carries them, so they're never
    /// nowhere (m6-design §5).
    #[test]
    fn paint_options_live_in_the_inspector() {
        use crate::layout::Tab;
        use egui::epaint::Shape;
        use egui_dock::{TabDestination, TabInsert};
        // Texts drawn, by the pane they fall in (x of the text's origin).
        fn texts(out: &egui::FullOutput) -> Vec<(String, f32)> {
            out.shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    Shape::Text(t) => Some((t.galley.text().to_string(), t.pos.x)),
                    _ => None,
                })
                .collect()
        }
        fn settle(rig: &mut Rig) -> Vec<(String, f32)> {
            let mut out = rig.frame(Vec::new());
            for _ in 0..3 {
                out = rig.frame(Vec::new());
            }
            texts(&out)
        }
        fn count(t: &[(String, f32)], what: &str) -> usize {
            t.iter().filter(|(s, _)| s == what).count()
        }
        let all = ["Paint brush", "Smoothing", "Contour", "Speed affects width"];
        // A line is selected throughout.
        let mut rig = Rig::with_a_selected_line();
        let t = settle(&mut rig);
        for w in all {
            assert_eq!(count(&t, w), 0, "{w} shown with Select");
        }
        // Paint: all four once, none in the palette's pane.
        rig.app.state.set_tool(Tool::Paint);
        let t = settle(&mut rig);
        for w in all {
            assert_eq!(count(&t, w), 1, "{w} should show once: {t:?}");
        }
        let pal = rig.app.dock.find_tab(&Tab::Palette).unwrap();
        let pal_x = rig.app.dock.leaf(pal.node_path()).unwrap().rect.min.x;
        let insp = rig.app.dock.find_tab(&Tab::Inspector).unwrap();
        let insp_rect = rig.app.dock.leaf(insp.node_path()).unwrap().rect;
        for w in all {
            let x = t.iter().find(|(s, _)| s == w).unwrap().1;
            assert!(
                x >= insp_rect.min.x - 1.0 && x <= insp_rect.max.x,
                "{w} not in Inspector"
            );
            let _ = pal_x;
        }
        // Setting one edits no document and adds no undo step, even with
        // something selected.
        let before = rig.app.state.doc.sketcher.document().clone();
        let label = rig.app.state.undo_label().map(str::to_string);
        rig.app.state.tools.paint.speed_width = !rig.app.state.tools.paint.speed_width;
        settle(&mut rig);
        assert!(rig.app.state.doc.sketcher.document() == &before);
        assert_eq!(rig.app.state.undo_label().map(str::to_string), label);
        // The Inspector behind another tab: the options bar has them.
        let pal = rig.app.dock.find_tab(&Tab::Palette).unwrap();
        let insp = rig.app.dock.find_tab(&Tab::Inspector).unwrap();
        rig.app.dock.move_tab(
            insp,
            TabDestination::Node(pal.node_path(), TabInsert::Append),
        );
        let pal = rig.app.dock.find_tab(&Tab::Palette).unwrap();
        rig.app.dock.set_active_tab(pal).unwrap();
        assert!(!rig.app.tab_on_show(Tab::Inspector));
        let t = settle(&mut rig);
        for w in all {
            assert_eq!(count(&t, w), 1, "{w} in the options bar once: {t:?}");
        }
        // And the Inspector in front again: back there, once.
        let insp = rig.app.dock.find_tab(&Tab::Inspector).unwrap();
        rig.app.dock.set_active_tab(insp).unwrap();
        assert!(rig.app.tab_on_show(Tab::Inspector));
        assert!(!rig.app.tab_on_show(Tab::Palette));
        let t = settle(&mut rig);
        for w in all {
            assert_eq!(count(&t, w), 1, "{w} once: {t:?}");
        }
        // A collapsed pane hides its tab too.
        let insp = rig.app.dock.find_tab(&Tab::Inspector).unwrap();
        rig.app.dock.leaf_mut(insp.node_path()).unwrap().collapsed = true;
        assert!(!rig.app.tab_on_show(Tab::Inspector), "collapsed pane");
    }

    /// #884: a pane's focus outline stays under an in-page window over the
    /// pane, as the web build draws Export.
    #[test]
    fn a_pane_outline_stays_under_an_in_page_window() {
        use egui::epaint::Shape;
        fn flat<'a>(shape: &'a Shape, into: &mut Vec<&'a Shape>) {
            match shape {
                Shape::Vec(v) => v.iter().for_each(|s| flat(s, into)),
                s => into.push(s),
            }
        }
        let mut rig = Rig::new();
        for _ in 0..4 {
            rig.frame(Vec::new());
        }
        rig.app.state.view.focus_pane = Some(crate::layout::Tab::Canvas);
        let mut out = None;
        for _ in 0..6 {
            rig.clock += 1.0 / 60.0;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, rig.size)),
                time: Some(rig.clock),
                focused: true,
                ..Default::default()
            };
            let (app, frame) = (&mut rig.app, &mut rig.frame);
            let full = rig.ctx.run_ui(input, |ui| {
                eframe::App::ui(app, ui, frame);
                egui::Window::new("Over the drawing")
                    .fixed_pos([400.0, 250.0])
                    .show(ui.ctx(), |ui| ui.label("in the window"));
            });
            out = Some(full.cleared());
        }
        let out = out.map(|o| o.shapes).unwrap_or_default();
        let mut shapes = Vec::new();
        for c in &out {
            flat(&c.shape, &mut shapes);
        }
        let pane = rig.app.state.view.rect;
        let ring = shapes.iter().position(|s| {
            matches!(s, Shape::Rect(r)
                if r.stroke.width == crate::theme::FOCUS_RING
                    && r.rect.expand(8.0).contains_rect(pane)
                    && r.rect.width() < pane.width() + 16.0)
        });
        let window = shapes
            .iter()
            .position(|s| matches!(s, Shape::Text(t) if t.galley.text() == "in the window"));
        assert!(ring.is_some(), "the drawing has its outline");
        assert!(window.is_some(), "the window is drawn");
        assert!(ring < window, "outline {ring:?} over the window {window:?}");
    }

    /// #918: with Paint active its settings are on screen whatever is
    /// picked, above what the Inspector shows of the pick; with the
    /// Inspector closed or behind another tab the options bar has them.
    #[test]
    #[allow(clippy::expect_used)]
    fn paint_options_show_whatever_is_picked() {
        use crate::layout::Tab;
        use egui::epaint::Shape;
        use egui_dock::{TabDestination, TabInsert};
        fn settle(rig: &mut Rig) -> Vec<(String, f32)> {
            let mut out = rig.frame(Vec::new());
            for _ in 0..3 {
                out = rig.frame(Vec::new());
            }
            out.shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    Shape::Text(t) => Some((t.galley.text().to_string(), t.pos.y)),
                    _ => None,
                })
                .collect()
        }
        let all = ["Paint brush", "Smoothing", "Contour", "Speed affects width"];
        for picked in ["layer", "regions", "layer and regions", "line and region"] {
            for inspector in [true, false] {
                let mut rig = Rig::new();
                rig.app.state = crate::state::AppState::default();
                settle(&mut rig);
                rig.app.state.set_tool(Tool::Paint);
                let layer = rig.app.state.document().layers().keys().next();
                let layer = *layer.expect("a layer");
                if picked.starts_with("layer") {
                    rig.app.state.view.browser_layer = Some(layer);
                }
                if picked.contains("region") {
                    let key = rig.app.state.regions().first().expect("a region");
                    let key = key.key.clone();
                    rig.app.state.selection.regions.selected.insert(key);
                }
                if picked.starts_with("line") {
                    let id = rig.app.state.document().entities().iter().next();
                    let id = id.expect("an object").0;
                    rig.app.state.select_entities(&[id]);
                }
                if !inspector {
                    let pal = rig.app.dock.find_tab(&Tab::Palette).expect("palette");
                    let insp = rig.app.dock.find_tab(&Tab::Inspector).expect("inspector");
                    rig.app.dock.move_tab(
                        insp,
                        TabDestination::Node(pal.node_path(), TabInsert::Append),
                    );
                    let pal = rig.app.dock.find_tab(&Tab::Palette).expect("palette");
                    rig.app.dock.set_active_tab(pal).expect("on show");
                }
                let t = settle(&mut rig);
                assert_eq!(rig.app.state.tool(), Tool::Paint, "{picked}");
                for w in all {
                    let n = t.iter().filter(|(s, _)| s == w).count();
                    assert_eq!(n, 1, "{picked}, inspector {inspector}: {w} {t:?}");
                }
                if inspector {
                    let y = |w: &str| t.iter().find(|(s, _)| s == w).map(|(_, y)| *y);
                    let below = match picked {
                        "layer" => y("Operation"),
                        "line and region" => y("Geometry").or_else(|| y("GEOMETRY")),
                        _ => y("Fill").or_else(|| y("FILL")),
                    };
                    let below = below.unwrap_or_else(|| panic!("{picked}: {t:?}"));
                    assert!(y("Paint brush") < Some(below), "{picked}");
                }
            }
        }
    }

    /// The Paint brush's Smoothing number stays whole in the Inspector, at its
    /// default width and as narrow as the dock lets it get, at the top and in
    /// Style (#1015).
    #[test]
    #[allow(clippy::expect_used)]
    fn the_smoothing_number_fits_in_the_inspector() {
        use crate::layout::Tab;
        use egui::epaint::Shape;
        for narrow in [false, true] {
            for picked in ["nothing", "layer"] {
                let mut rig = Rig::new();
                rig.size = vec2(1280.0, 832.0);
                rig.app.state = crate::state::AppState::default();
                rig.frame(Vec::new());
                rig.app.state.set_tool(Tool::Paint);
                rig.app.state.tools.paint.smoothing = 37.0_f64;
                if picked == "layer" {
                    let layer = rig.app.state.document().layers().keys().next();
                    rig.app.state.view.browser_layer = Some(*layer.expect("a layer"));
                }
                if narrow {
                    let at = rig.app.dock.find_tab(&Tab::Inspector).expect("inspector");
                    let column = at.node_path().node.parent().expect("the column");
                    let row = column.parent().expect("the row");
                    match &mut rig.app.dock.main_surface_mut()[row] {
                        egui_dock::Node::Horizontal(split) => split.fraction = 0.99,
                        _ => panic!("the column is beside the drawing"),
                    }
                }
                let mut out = rig.frame(Vec::new());
                for _ in 0..4 {
                    out = rig.frame(Vec::new());
                }
                let number = out.shapes.iter().find_map(|c| match &c.shape {
                    Shape::Text(t) if t.galley.text() == "37" => {
                        Some((t.visual_bounding_rect().center().x, c.clip_rect))
                    }
                    _ => None,
                });
                let (middle, pane) = number.expect("the number is drawn");
                let edge = pane.right();
                if narrow {
                    assert!(pane.width() < 200.0, "not narrow: {pane:?}");
                }
                let half = rig.ctx.global_style().spacing.interact_size.x / 2.0;
                assert!(
                    middle + half <= edge,
                    "{picked}, narrow {narrow}: the box ends at {} past {edge}",
                    middle + half
                );
            }
        }
    }

    /// A right button held on the canvas, with frames at chosen times (#754).
    struct Held {
        rig: Rig,
        at: Pos2,
        lines: usize,
    }

    impl Held {
        fn press(place: impl Fn(Rect) -> Pos2) -> Self {
            let mut rig = Rig::with_a_selected_line();
            let at = place(rig.app.state.view.rect);
            rig.frame(vec![Event::PointerMoved(at)]);
            rig.frame(Vec::new());
            let lines = rig.app.state.document().entities().iter().count();
            let mut held = Self { rig, at, lines };
            held.button(at, true);
            held
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            self.rig.frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }

        fn wait(&mut self, seconds: f64) {
            let until = self.rig.clock + seconds;
            while self.rig.clock < until {
                self.rig.frame(Vec::new());
            }
        }

        fn move_to(&mut self, p: Pos2) {
            self.rig.frame(vec![Event::PointerMoved(p)]);
            self.rig.frame(Vec::new());
        }

        fn release(&mut self, p: Pos2) {
            self.button(p, false);
            self.rig.frame(Vec::new());
        }

        fn open(&self) -> bool {
            self.rig.app.state.marking().is_some()
        }

        /// How many ring buttons were drawn in the last frame.
        fn ring(&self) -> usize {
            let ctx = &self.rig.ctx;
            (0..8)
                .filter(|k| {
                    let layer = egui::LayerId::new(
                        egui::Order::Foreground,
                        egui::Id::unique(("locus-marking", k)),
                    );
                    ctx.memory(|m| m.areas().visible_last_frame(&layer))
                })
                .count()
        }

        /// Is the list under the ring painted?
        fn list(&mut self) -> bool {
            fn says(shape: &egui::Shape) -> bool {
                match shape {
                    egui::Shape::Text(t) => t.galley.text().starts_with("Constrain"),
                    egui::Shape::Vec(all) => all.iter().any(says),
                    _ => false,
                }
            }
            let area = self
                .rig
                .ctx
                .memory(|m| m.area_rect(egui::Id::unique("locus-marking-list")));
            let out = self.rig.frame(Vec::new());
            area.is_some_and(|a| {
                out.shapes
                    .iter()
                    .any(|s| says(&s.shape) && a.contains(s.shape.visual_bounding_rect().center()))
            })
        }

        fn deleted(&self) -> bool {
            self.rig.app.state.document().entities().iter().count() < self.lines
        }
    }

    fn mid(r: Rect) -> Pos2 {
        r.center() + vec2(150.0, 20.0)
    }

    #[test]
    fn a_quick_right_click_leaves_the_whole_menu_open() {
        let mut h = Held::press(mid);
        h.wait(0.08);
        assert_eq!(h.ring(), 0);
        h.release(h.at);
        h.wait(0.3);
        assert!(h.open());
        assert_eq!(h.ring(), 8);
    }

    #[test]
    fn a_quick_flick_runs_without_showing_the_ring() {
        let mut h = Held::press(mid);
        let to = h.at + vec2(0.0, 80.0);
        h.move_to(to);
        assert_eq!(h.ring(), 0);
        h.release(to);
        assert!(!h.open());
        assert!(h.deleted(), "S is Delete");
    }

    #[test]
    fn the_ring_shows_while_held_and_stays_while_moving() {
        let mut h = Held::press(mid);
        h.wait(0.25);
        assert_eq!(h.ring(), 8);
        for d in [10.0, 30.0, 60.0, 120.0] {
            h.move_to(h.at + vec2(0.0, d));
            assert_eq!(h.ring(), 8, "moved {d}");
        }
        h.release(h.at + vec2(0.0, 120.0));
        assert!(!h.open());
        assert!(h.deleted());
    }

    #[test]
    fn moving_before_the_ring_shows_does_not_stop_it() {
        let mut h = Held::press(mid);
        h.move_to(h.at + vec2(0.0, 70.0));
        h.wait(0.25);
        assert_eq!(h.ring(), 8);
    }

    #[test]
    fn the_list_waits_for_the_release() {
        let mut h = Held::press(mid);
        h.wait(0.3);
        assert!(!h.list(), "no list while held");
        h.release(h.at);
        h.wait(0.2);
        assert!(h.open());
        assert!(h.list());
    }

    #[test]
    fn coming_back_to_the_centre_runs_nothing() {
        let mut h = Held::press(mid);
        h.wait(0.25);
        h.move_to(h.at + vec2(0.0, 90.0));
        h.move_to(h.at + vec2(0.0, 8.0));
        h.release(h.at + vec2(0.0, 8.0));
        assert!(h.open());
        assert!(!h.deleted());
    }

    #[test]
    fn releasing_on_a_slot_that_cannot_run_runs_nothing() {
        let mut h = Held::press(mid);
        h.rig.app.state.selection.items.clear();
        h.wait(0.25);
        let to = h.at + vec2(0.0, 90.0);
        h.move_to(to);
        h.release(to);
        assert!(!h.open());
        assert!(!h.deleted());
    }

    #[test]
    fn escape_cancels_a_held_menu() {
        for held_for in [0.05, 0.3] {
            let mut h = Held::press(mid);
            h.wait(held_for);
            h.rig.key(egui::Key::Escape, Modifiers::NONE);
            assert!(!h.open(), "held {held_for}");
            let to = h.at + vec2(0.0, 90.0);
            h.release(to);
            assert!(!h.deleted());
        }
    }

    /// At the bottom edge the ring moves up: the button under the pointer
    /// wins over the direction from the press point.
    #[test]
    fn releasing_on_a_ring_button_that_moved_in_runs_it() {
        let mut h = Held::press(|r| pos2(r.center().x + 150.0, r.bottom() - 62.0));
        h.wait(0.5);
        let delete = h
            .rig
            .ctx
            .memory(|m| m.area_rect(egui::Id::unique(("locus-marking", 4))))
            .unwrap();
        let to = delete.center();
        assert!(to.y < h.at.y - 24.0, "S is above the press: {to:?}");
        h.move_to(to);
        h.release(to);
        assert!(!h.open());
        assert!(h.deleted());
    }

    #[test]
    fn a_flick_by_direction_still_works_when_the_ring_moved_in() {
        let mut h = Held::press(|r| pos2(r.center().x + 150.0, r.top() + 12.0));
        h.wait(0.5);
        let to = h.at + vec2(0.0, 30.0);
        let under = h.rig.under(to).join(" ");
        assert!(!under.contains("Delete"), "{under}");
        h.move_to(to);
        h.release(to);
        assert!(!h.open());
        assert!(h.deleted(), "down from the press is S, Delete");
    }

    /// A name that says nothing about which control it is: a number field
    /// called by its unit, or a dropdown called by what is picked in it.
    fn says_nothing(node: &egui::accesskit::Node, name: &str) -> bool {
        use egui::accesskit::Role as R;
        match node.role() {
            R::SpinButton | R::Slider => name
                .split(|c: char| !c.is_alphabetic())
                .all(|w| matches!(w, "" | "mm" | "in" | "px" | "pt" | "deg" | "s" | "ms")),
            R::ComboBox => node.value() == Some(name),
            // A dropdown egui draws as a menu button.
            R::Button => name.trim_end_matches(|c: char| !c.is_alphanumeric()) == "None",
            _ => false,
        }
    }

    /// Every control in the window, as a screen reader gets it: its name,
    /// or `None` if it has none that says which it is. Splitters are left out: egui and egui_dock draw them and
    /// give no way to name them.
    fn control_names(rig: &mut Rig) -> Vec<(String, Option<String>)> {
        use egui::accesskit::{Action, Role as R};
        rig.ctx.enable_accesskit();
        let mut out = rig.frame(Vec::new());
        for _ in 0..6 {
            out = rig.frame(Vec::new());
        }
        let Some(tree) = out.platform_output.accesskit_update else {
            panic!("no AccessKit tree");
        };
        tree.nodes
            .iter()
            .filter(|(_, n)| match n.role() {
                R::Button
                | R::CheckBox
                | R::RadioButton
                | R::TextInput
                | R::MultilineTextInput
                | R::SpinButton
                | R::Slider
                | R::ComboBox
                | R::ColorWell => true,
                R::Unknown => n.supports_action(Action::Click),
                _ => false,
            })
            .map(|(_, n)| {
                let name = n
                    .label()
                    .filter(|l| !l.trim().is_empty() && !says_nothing(n, l));
                (
                    format!("{:?} {:?} at {:?}", n.role(), n.label(), n.bounds()),
                    name.map(str::to_owned),
                )
            })
            .collect()
    }

    fn assert_named(what: &str, controls: &[(String, Option<String>)], allowed: usize) {
        let bare: Vec<_> = controls
            .iter()
            .filter(|(_, name)| name.is_none())
            .map(|(at, _)| at)
            .collect();
        assert!(
            bare.len() <= allowed,
            "{what}: give these a name (theme::named): {bare:#?}"
        );
    }

    fn assert_distinct(what: &str, controls: &[(String, Option<String>)]) {
        // Allowed to repeat. The close buttons are egui_dock's, one string
        // for every pane; the other two are one setting shown in two places.
        const SHARED: [&str; 4] = [
            "Close tab",
            "Close all tabs",
            "Machine preview",
            "Stroke width",
        ];
        let mut seen = std::collections::BTreeSet::new();
        let mut twice = std::collections::BTreeSet::new();
        for name in controls.iter().filter_map(|(_, n)| n.as_deref()) {
            if !SHARED.contains(&name) && !seen.insert(name) {
                twice.insert(name);
            }
        }
        assert!(twice.is_empty(), "{what}: the same name twice: {twice:#?}");
    }

    /// #642: nothing to click is nameless, and no two controls sound alike.
    #[test]
    fn every_control_in_the_main_window_has_its_own_name() {
        let mut rig = Rig::with_a_selected_line();
        let c = control_names(&mut rig);
        assert_named("a line selected", &c, 0);
        assert_distinct("a line selected", &c);
        for name in [
            "Undo",
            "Redo",
            "Save",
            "Line",
            "Drawing",
            "Stroke colour",
            "Opacity",
        ] {
            assert!(
                c.iter().any(|(_, n)| n.as_deref() == Some(name)),
                "no control named {name}"
            );
        }
    }

    /// With nothing selected the Inspector shows the document's own rows.
    #[test]
    fn the_documents_machine_dropdown_is_named_for_what_it_sets() {
        let mut rig = Rig::with_a_selected_line();
        rig.app.state.selection.items.clear();
        let c = control_names(&mut rig);
        assert_named("nothing selected", &c, 0);
        assert_distinct("nothing selected", &c);
        assert!(c.iter().any(|(_, n)| n.as_deref() == Some("Machine")));
    }

    #[test]
    fn every_control_in_each_pane_has_its_own_name() {
        for tab in crate::layout::Tab::PANES {
            let mut rig = Rig::with_a_selected_line();
            rig.app.toggle_tab(tab);
            let what = format!("{tab:?} toggled");
            let c = control_names(&mut rig);
            assert_named(&what, &c, 0);
            assert_distinct(&what, &c);
        }
    }

    #[test]
    fn every_control_in_the_text_dialog_has_its_own_name() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::Text);
        rig.frame(Vec::new());
        rig.app
            .state
            .tool_event(ToolEvent::Click(Pick::free(Vec2::ZERO)), None, Units::Mm);
        for _ in 0..6 {
            rig.frame(Vec::new());
        }
        assert!(rig.app.state.tools.text_dialog.is_some());
        let c = control_names(&mut rig);
        assert_named("Text dialog", &c, 0);
        assert!(c.iter().any(|(_, n)| n.as_deref() == Some("Text content")));
    }

    /// Preferences repeats settings the main window behind it also shows,
    /// so only nameless controls are checked.
    #[test]
    fn every_control_in_preferences_has_a_name() {
        let mut rig = Rig::new();
        rig.app.preferences.open();
        let c = control_names(&mut rig);
        // One allowed: the click area of egui's own window title bar.
        assert_named("Preferences", &c, 1);
    }

    impl Rig {
        fn type_text(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.to_owned())]);
            for _ in 0..2 {
                self.frame(Vec::new());
            }
        }

        /// What Undo would undo: changes when a command is applied.
        fn last_edit(&self) -> Option<String> {
            self.app.state.undo_label().map(str::to_owned)
        }
    }

    /// #737, through the whole window: Esc in the Inspector's Width box keeps
    /// the old width, Enter applies the typed one.
    #[test]
    fn esc_in_the_inspector_width_box_keeps_the_old_width() {
        for (end, applied) in [(egui::Key::Escape, false), (egui::Key::Enter, true)] {
            let mut rig = Rig::with_a_selected_line();
            let before = rig.last_edit();
            let found = rig.find_like("Width");
            let Some((_, row)) = found.iter().find(|(l, _)| l == "Width") else {
                panic!("no Width row: {found:?}");
            };
            rig.click(pos2(row.right() + 60.0, row.center().y));
            rig.type_text("5");
            rig.key(end, Modifiers::NONE);
            let after = rig.last_edit();
            assert_eq!(after != before, applied, "{end:?}: {before:?} -> {after:?}");
        }
    }

    /// #642 slice 2: with the drawing area focused, the arrows pan, + and -
    /// zoom and ] and [ pick the next and previous object. Tab reaches it
    /// from its pane's stop.
    #[test]
    fn the_focused_canvas_takes_the_arrows_plus_minus_and_brackets() {
        let mut rig = Rig::with_a_selected_line();
        // A second line, so there is something to step through.
        rig.app.state.set_tool(Tool::Line);
        for p in [Vec2::new(0.0, 20.0), Vec2::new(100.0, 20.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        rig.app.state.rebuild();
        rig.app.state.selection.items.set_all([]);
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
        // Not focused yet: the arrows do nothing.
        let home = rig.app.state.view.camera;
        rig.key(egui::Key::ArrowLeft, Modifiers::NONE);
        assert_eq!(rig.app.state.view.camera, home, "unfocused");
        // Walk the panes to the canvas, then Tab into it.
        for _ in 0..8 {
            if rig.focused() == "Drawing" {
                break;
            }
            rig.key(egui::Key::F6, Modifiers::CTRL);
        }
        // The canvas pane's turn puts the focus on the canvas itself, as
        // the a12 run showed: its keys only reach a focused canvas.
        assert_eq!(rig.focused(), "Drawing");
        let mut cam = rig.app.state.view.camera;
        rig.key(egui::Key::ArrowLeft, Modifiers::NONE);
        assert!(rig.app.state.view.camera.center != cam.center, "pans");
        cam = rig.app.state.view.camera;
        rig.key(egui::Key::Plus, Modifiers::NONE);
        assert!(
            rig.app.state.view.camera.pt_per_mm > cam.pt_per_mm,
            "zooms in"
        );
        cam = rig.app.state.view.camera;
        rig.key(egui::Key::Minus, Modifiers::NONE);
        assert!(
            rig.app.state.view.camera.pt_per_mm < cam.pt_per_mm,
            "zooms out"
        );
        // ] walks forward and round; [ walks back.
        let picked = |rig: &Rig| rig.app.state.selection.items.iter().collect::<Vec<_>>();
        let n = rig.app.state.doc.scene.items.len();
        assert!(n >= 2, "{n} objects");
        let mut order = Vec::new();
        for _ in 0..n {
            rig.key(egui::Key::CloseBracket, Modifiers::NONE);
            let now = picked(&rig);
            assert_eq!(now.len(), 1, "one object");
            order.push(now[0]);
        }
        let mut each = order.clone();
        each.sort();
        each.dedup();
        assert_eq!(each.len(), n, "each once: {order:?}");
        rig.key(egui::Key::CloseBracket, Modifiers::NONE);
        assert_eq!(picked(&rig), vec![order[0]], "and round again");
        rig.key(egui::Key::OpenBracket, Modifiers::NONE);
        assert_eq!(picked(&rig), vec![order[n - 1]], "[ goes back");
    }

    /// #642 slice 3: with the canvas focused and something selected, the
    /// arrows nudge it (1 mm, Shift 10 mm), one undo step a press; Alt +
    /// arrows pan instead; Esc clears the selection, so the arrows pan
    /// again; Enter opens the Move values.
    #[test]
    fn arrows_nudge_the_selection_and_alt_arrows_pan() {
        let mut rig = Rig::with_a_selected_line();
        for _ in 0..8 {
            if rig.focused() == "Drawing" {
                break;
            }
            rig.key(egui::Key::F6, Modifiers::CTRL);
        }
        assert_eq!(rig.focused(), "Drawing");
        let centre = |rig: &Rig| rig.app.state.selection_center().map(|c| (c.x, c.y));
        let (x0, y0) = centre(&rig).unwrap_or_default();
        let cam = rig.app.state.view.camera;
        // Right nudges 1 mm; the view stays.
        rig.key(egui::Key::ArrowRight, Modifiers::NONE);
        let (x1, y1) = centre(&rig).unwrap_or_default();
        assert!(
            (x1 - x0 - 1.0).abs() < 1e-6 && (y1 - y0).abs() < 1e-6,
            "{x0} -> {x1}"
        );
        assert_eq!(rig.app.state.view.camera, cam, "the view did not pan");
        assert_eq!(rig.last_edit().as_deref(), Some("Move"));
        // Shift: 10 mm, up is +y.
        rig.key(egui::Key::ArrowUp, Modifiers::SHIFT);
        let (x2, y2) = centre(&rig).unwrap_or_default();
        assert!(
            (y2 - y1 - 10.0).abs() < 1e-6 && (x2 - x1).abs() < 1e-6,
            "{y1} -> {y2}"
        );
        // Alt pans and leaves the drawing alone.
        let before = rig.last_edit();
        rig.key(egui::Key::ArrowLeft, Modifiers::ALT);
        assert!(rig.app.state.view.camera.center != cam.center, "Alt pans");
        assert_eq!(centre(&rig), Some((x2, y2)));
        assert_eq!(rig.last_edit(), before);
        // Esc clears the selection; then the arrows pan.
        rig.key(egui::Key::Escape, Modifiers::NONE);
        assert!(rig.app.state.selection.items.iter().next().is_none());
        let cam = rig.app.state.view.camera;
        rig.key(egui::Key::ArrowDown, Modifiers::NONE);
        assert!(rig.app.state.view.camera.center != cam.center, "pans again");
        assert_eq!(rig.last_edit(), before, "nothing moved");
        // Enter, with something selected, opens the Move values.
        rig.app.state.select_all();
        rig.key(egui::Key::Enter, Modifiers::NONE);
        assert_eq!(
            rig.app.state.modify(),
            Some(crate::modify_tool::Modify::Transform(
                crate::modify_tool::TransformMode::Move
            ))
        );
    }

    /// #642 slice 4: Ctrl+] / Ctrl+[ walk the points of the selected object
    /// and say which ("Point 1 of 2: x, y"); the Inspector's X and Y move
    /// the selected point, as one undo step.
    #[test]
    fn ctrl_brackets_walk_the_points_and_the_inspector_moves_one() {
        let mut rig = Rig::with_a_selected_line();
        for _ in 0..8 {
            if rig.focused() == "Drawing" {
                break;
            }
            rig.key(egui::Key::F6, Modifiers::CTRL);
        }
        assert_eq!(rig.focused(), "Drawing");
        let selected = |rig: &Rig| rig.app.state.selection.items.iter().collect::<Vec<_>>();
        // Select all took the points too: keep just the line.
        let Some(line) = selected(&rig).into_iter().find(|id| {
            rig.app
                .state
                .doc
                .sketcher
                .document()
                .entity(*id)
                .map(|e| e.geom.kind())
                == Some(locus_doc::EntityKind::Line)
        }) else {
            panic!("no line")
        };
        rig.app.state.selection.items.set_all([line]);
        let line = vec![line];
        rig.key(egui::Key::CloseBracket, Modifiers::COMMAND);
        let first = selected(&rig);
        assert_eq!(first.len(), 1);
        assert!(first != line, "a point, not the line");
        assert!(
            rig.app.state.hint().starts_with("Point 1 of 2: "),
            "{}",
            rig.app.state.hint()
        );
        rig.key(egui::Key::CloseBracket, Modifiers::COMMAND);
        let second = selected(&rig);
        assert!(second != first && rig.app.state.hint().starts_with("Point 2 of 2"));
        rig.key(egui::Key::CloseBracket, Modifiers::COMMAND);
        assert_eq!(selected(&rig), first, "wraps");
        rig.key(egui::Key::OpenBracket, Modifiers::COMMAND);
        assert_eq!(selected(&rig), second, "and goes back");
        // The Inspector's Y box moves it.
        let id = second[0];
        let point_y = |rig: &Rig| {
            let doc = rig.app.state.doc.sketcher.document();
            doc.point_pos(id).map_or(0.0, |p| p.y)
        };
        let y0 = point_y(&rig);
        // The Y row's label has the box to its right.
        let found = rig.find_like("Y");
        let Some((_, label)) = found.iter().find(|(l, _)| l == "Y") else {
            panic!("no Y row: {found:?}");
        };
        // The box is somewhere on the label's row: click along it until
        // an unnamed field (not the label, not the canvas) has the focus.
        let canvas = rig.ctx.memory(|m| m.focused());
        let mut hit = false;
        for dx in (10..300).step_by(10) {
            rig.click(pos2(label.right() + dx as f32, label.center().y));
            let now = rig.ctx.memory(|m| m.focused());
            if now.is_some() && now != canvas && rig.focused().is_empty() {
                hit = true;
                break;
            }
        }
        assert!(hit, "no box on the Y row");
        rig.type_text("5");
        rig.key(egui::Key::Enter, Modifiers::NONE);
        let y1 = point_y(&rig);
        assert!(
            (y1 - 5.0).abs() < 1e-6 && y1 != y0,
            "{y0} -> {y1}: {}",
            rig.app.state.hint()
        );
    }

    fn keys_open(rig: &Rig) -> bool {
        rig.app.state.marking().is_some_and(|(m, _)| m.keys)
    }

    /// #722: Shift+F10 and the Menu key open the marking menu with the focus
    /// on it, the selection kept, and Esc closes it.
    #[test]
    fn the_marking_menu_opens_from_the_keyboard() {
        for (key, modifiers) in [
            (egui::Key::F10, Modifiers::SHIFT),
            (egui::Key::Menu, Modifiers::NONE),
        ] {
            let mut rig = Rig::with_a_selected_line();
            let before = rig.app.state.selection.items.clone();
            rig.key(key, modifiers);
            assert!(keys_open(&rig), "{key:?}");
            assert!(!rig.focused().is_empty(), "a ring button has the focus");
            assert_eq!(rig.app.state.selection.items, before);
            rig.key(egui::Key::Escape, Modifiers::NONE);
            assert!(rig.app.state.marking().is_none());
            assert!(rig.ctx.memory(|m| m.focused()).is_none());
        }
    }

    /// Left and Right go round the ring's enabled buttons; Down goes into
    /// the list and Up from its first row comes back.
    #[test]
    fn arrows_move_round_the_ring_and_into_the_list() {
        let mut rig = Rig::with_a_selected_line();
        rig.key(egui::Key::F10, Modifiers::SHIFT);
        let first = rig.focused();
        let mut seen = vec![first.clone()];
        for _ in 0..8 {
            rig.key(egui::Key::ArrowRight, Modifiers::NONE);
            let now = rig.focused();
            if now == first {
                break;
            }
            assert!(!seen.contains(&now), "{now} twice in {seen:?}");
            seen.push(now);
        }
        assert_eq!(rig.focused(), first, "it comes round");
        assert!(seen.len() >= 3, "{seen:?}");
        assert!(seen.iter().any(|l| l == "Delete"), "{seen:?}");
        rig.key(egui::Key::ArrowLeft, Modifiers::NONE);
        assert_eq!(Some(&rig.focused()), seen.last());
        rig.key(egui::Key::ArrowDown, Modifiers::NONE);
        assert!(rig.focused().starts_with("Constrain"), "{}", rig.focused());
        rig.key(egui::Key::ArrowDown, Modifiers::NONE);
        assert!(!rig.focused().starts_with("Constrain"));
        rig.key(egui::Key::ArrowUp, Modifiers::NONE);
        rig.key(egui::Key::ArrowUp, Modifiers::NONE);
        assert_eq!(rig.focused(), first);
    }

    /// Disabled actions never take the focus, and Tab stays in the menu.
    #[test]
    fn tab_stays_in_the_marking_menu_and_skips_disabled() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        for _ in 0..6 {
            rig.frame(Vec::new());
        }
        let reg = crate::actions::Registry::default();
        let disabled: Vec<String> = crate::actions::MARKING_RING
            .iter()
            .filter_map(|id| reg.get(id))
            .filter(|a| !reg.enabled(a, &rig.app.state).yes())
            .map(|a| reg.label(a, &rig.app.state).into_owned())
            .collect();
        assert!(!disabled.is_empty());
        rig.key(egui::Key::F10, Modifiers::SHIFT);
        for _ in 0..30 {
            let label = rig.focused();
            assert!(!label.is_empty());
            assert!(!disabled.contains(&label), "{label} is disabled");
            let id = rig.ctx.memory(|m| m.focused()).unwrap();
            assert!(rig.ctx.viewport(|v| {
                v.prev_pass
                    .widgets
                    .get(id)
                    .is_some_and(|w| w.enabled && w.layer_id.order == egui::Order::Foreground)
            }));
            rig.key(egui::Key::Tab, Modifiers::NONE);
        }
        assert!(keys_open(&rig));
    }

    /// Enter runs the focused action and closes the menu.
    #[test]
    fn enter_runs_the_focused_marking_action() {
        let mut rig = Rig::with_a_selected_line();
        rig.key(egui::Key::F10, Modifiers::SHIFT);
        for _ in 0..8 {
            if rig.focused() == "Delete" {
                break;
            }
            rig.key(egui::Key::ArrowRight, Modifiers::NONE);
        }
        assert_eq!(rig.focused(), "Delete");
        let before = rig.app.state.doc.scene.items.len();
        rig.key(egui::Key::Enter, Modifiers::NONE);
        assert!(rig.app.state.marking().is_none());
        assert!(rig.app.state.doc.scene.items.len() < before);
    }

    /// Constrain opens with Right, Left and Esc come back out of it.
    #[test]
    fn the_constrain_submenu_opens_and_closes_from_the_keyboard() {
        let mut rig = Rig::with_a_selected_line();
        rig.key(egui::Key::F10, Modifiers::SHIFT);
        rig.key(egui::Key::ArrowDown, Modifiers::NONE);
        for leave in [egui::Key::ArrowLeft, egui::Key::Escape] {
            assert!(rig.focused().starts_with("Constrain"), "{}", rig.focused());
            rig.key(egui::Key::ArrowRight, Modifiers::NONE);
            assert!(!rig.focused().starts_with("Constrain"), "into the submenu");
            assert!(!rig.focused().is_empty());
            rig.key(leave, Modifiers::NONE);
            assert!(keys_open(&rig), "{leave:?} leaves only the submenu");
            assert!(!egui::Popup::is_any_open(&rig.ctx));
        }
        assert!(rig.focused().starts_with("Constrain"));
        rig.key(egui::Key::Enter, Modifiers::NONE);
        assert!(
            !rig.focused().starts_with("Constrain"),
            "Enter opens it too"
        );
    }

    /// A right-click still opens it for the mouse: nothing is focused.
    #[test]
    fn a_right_click_opens_the_marking_menu_without_the_focus() {
        let mut rig = Rig::with_a_selected_line();
        let p = rig.app.state.view.rect.center() + vec2(200.0, 150.0);
        let button = |pressed| Event::PointerButton {
            pos: p,
            button: PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        rig.frame(vec![Event::PointerMoved(p)]);
        rig.frame(Vec::new());
        rig.frame(vec![button(true)]);
        rig.frame(vec![button(false)]);
        for _ in 0..30 {
            rig.frame(Vec::new());
        }
        let (m, _) = rig.app.state.marking().unwrap();
        assert!(!m.keys);
        assert!(rig.ctx.memory(|m| m.focused()).is_none());
    }

    /// Opens the marking menu at `p` and checks that no ring button or list
    /// covers another, and that all of it is on the canvas (#741).
    fn assert_marking_clear(rig: &mut Rig, p: Pos2, by_keys: bool) {
        rig.frame(vec![Event::PointerMoved(p)]);
        rig.frame(Vec::new());
        if by_keys {
            rig.key(egui::Key::F10, Modifiers::SHIFT);
        } else {
            let button = |pressed| Event::PointerButton {
                pos: p,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            rig.frame(vec![button(true)]);
            rig.frame(vec![button(false)]);
        }
        for _ in 0..6 {
            rig.frame(Vec::new());
        }
        let area = |id: egui::Id| rig.ctx.memory(|m| m.area_rect(id)).unwrap();
        let mut parts: Vec<(String, Rect)> = (0..8)
            .map(|k| {
                let r = area(egui::Id::unique(("locus-marking", k)));
                (format!("slot {k}"), r)
            })
            .collect();
        parts.push((
            "list".to_owned(),
            area(egui::Id::unique("locus-marking-list")),
        ));
        let canvas = rig.app.state.view.rect.expand(1.0);
        let mut wrong = Vec::new();
        for (i, (a, ra)) in parts.iter().enumerate() {
            if !canvas.contains_rect(*ra) {
                wrong.push(format!("{a} is off the canvas: {ra:?}"));
            }
            // A wrapped label makes a button taller than its slot (#754).
            if a != "list" && ra.height() > 31.0 {
                wrong.push(format!("{a} is on more than one line: {ra:?}"));
            }
            for (b, rb) in &parts[i + 1..] {
                let both = ra.intersect(*rb);
                if both.width() > 0.5 && both.height() > 0.5 {
                    wrong.push(format!("{a} and {b} overlap by {:?}", both.size()));
                }
            }
        }
        assert!(wrong.is_empty(), "at {p:?}, keys {by_keys}: {wrong:#?}");
        rig.app.state.close_marking();
        for _ in 0..3 {
            rig.frame(Vec::new());
        }
    }

    #[test]
    fn the_marking_ring_does_not_overlap() {
        for by_keys in [false, true] {
            let mut rig = Rig::with_a_selected_line();
            let p = rig.app.state.view.rect.center() + vec2(150.0, 90.0);
            assert_marking_clear(&mut rig, p, by_keys);
            let mut empty = Rig::new();
            empty.app.state.load(locus_doc::Document::new());
            for _ in 0..4 {
                empty.frame(Vec::new());
            }
            let p = empty.app.state.view.rect.center();
            assert_marking_clear(&mut empty, p, by_keys);
        }
    }

    #[test]
    fn the_marking_menu_stays_whole_at_edges_and_corners() {
        for by_keys in [false, true] {
            let mut rig = Rig::with_a_selected_line();
            let r = rig.app.state.view.rect.shrink(12.0);
            let c = r.center();
            for p in [
                pos2(c.x, r.top()),
                pos2(c.x, r.bottom() - 50.0),
                pos2(r.left(), c.y - 60.0),
                pos2(r.right(), c.y - 60.0),
                r.left_top(),
                r.right_top(),
                r.left_bottom() - vec2(0.0, 50.0),
                r.right_bottom() - vec2(0.0, 50.0),
            ] {
                assert_marking_clear(&mut rig, p, by_keys);
            }
        }
    }

    /// #754: the owner's ring had "Repeat 2-Point Rectangle" over "Undo Add
    /// rectangle" and "Normal/Construction" over "Delete": labels that wrap
    /// to two lines make their buttons taller than their slots.
    #[test]
    fn the_longest_labels_do_not_overlap() {
        for by_keys in [false, true] {
            let mut rig = Rig::new();
            rig.app.state.load(locus_doc::Document::new());
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
            // Opened once with short labels ("Repeat", "Undo") first: the
            // areas remember that size when the labels grow.
            let middle = rig.app.state.view.rect.center();
            assert_marking_clear(&mut rig, middle, by_keys);
            rig.app.state.set_tool(Tool::RectCorner);
            for p in [Vec2::new(0.0, 0.0), Vec2::new(40.0, 30.0)] {
                rig.app
                    .state
                    .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            rig.app.state.set_tool(Tool::Select);
            rig.app.state.select_all();
            rig.app.state.rebuild();
            let reg = &rig.app.registry;
            let Some(rect_tool) = reg
                .actions()
                .iter()
                .find(|a| a.label == "2-Point Rectangle")
                .map(|a| a.id.as_str().to_owned())
            else {
                panic!("no 2-Point Rectangle action");
            };
            rig.app.state.tools.last_action = Some(rect_tool);
            let reg = &rig.app.registry;
            let label = |id: &str| {
                reg.get(id)
                    .map(|a| reg.label(a, &rig.app.state).into_owned())
            };
            assert_eq!(
                label("edit.repeat").as_deref(),
                Some("Repeat 2-Point Rectangle")
            );
            assert_eq!(label("edit.undo").as_deref(), Some("Undo Add rectangle"));
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
            let r = rig.app.state.view.rect.shrink(12.0);
            let c = r.center();
            // Edges first: an area keeps the size it had when last shown, so
            // the middle is checked after the menu has been squeezed.
            for p in [
                pos2(r.right(), c.y - 60.0),
                c,
                pos2(r.left(), c.y - 60.0),
                c,
                pos2(c.x, r.top()),
                pos2(c.x, r.bottom() - 50.0),
                r.left_top(),
                r.right_top(),
                r.left_bottom() - vec2(0.0, 50.0),
                r.right_bottom() - vec2(0.0, 50.0),
                c,
            ] {
                assert_marking_clear(&mut rig, p, by_keys);
            }
        }
    }

    /// The menu moves in from an edge; a flick is still measured from where
    /// the button went down.
    #[test]
    fn a_flick_next_to_an_edge_runs_its_slot() {
        let mut rig = Rig::with_a_selected_line();
        let r = rig.app.state.view.rect;
        let p = pos2(r.center().x, r.top() + 12.0);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let before = rig.app.state.document().entities().iter().count();
        rig.frame(vec![Event::PointerMoved(p)]);
        rig.frame(Vec::new());
        rig.frame(vec![button(p, true)]);
        let to = p + vec2(0.0, 80.0);
        rig.frame(vec![Event::PointerMoved(to)]);
        rig.frame(vec![button(to, false)]);
        rig.frame(Vec::new());
        assert!(rig.app.state.marking().is_none());
        assert!(
            rig.app.state.document().entities().iter().count() < before,
            "S is Delete"
        );
    }

    /// #745: undo and redo change the text under the open Text dialog, which
    /// has to show the result and edit on from it.
    #[test]
    fn the_text_dialog_follows_undo_and_redo() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::Text);
        rig.app.state.tool_event(
            ToolEvent::Click(Pick::free(Vec2::new(0.0, 0.0))),
            None,
            Units::Mm,
        );
        let id = rig.app.state.tools.text_dialog.unwrap();
        rig.app.state.set_tool(Tool::Select);
        let settle = |rig: &mut Rig| {
            for _ in 0..6 {
                rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
            }
        };
        let stored = |rig: &Rig| {
            let e = rig.app.state.document().entity(id).unwrap();
            let locus_doc::Geom::Text { text, .. } = &e.geom else {
                panic!("not text");
            };
            crate::views::text_ui::TextSettings::from_data(text)
        };
        let shown = |rig: &Rig| rig.app.state.tools.text_edit.clone().unwrap().shown;
        settle(&mut rig);
        rig.ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
        let before = stored(&rig);

        // A font pick.
        let row = rig.find_like("Libre Baskerville")[0].1.center();
        rig.click(row);
        settle(&mut rig);
        let picked = stored(&rig);
        assert_ne!(picked.font, before.font);
        rig.app.state.undo();
        settle(&mut rig);
        assert_eq!(stored(&rig), before);
        assert_eq!(shown(&rig), before, "undo of a font pick");
        rig.app.state.redo();
        settle(&mut rig);
        assert_eq!(shown(&rig), picked, "redo of a font pick");
        rig.app.state.undo();
        settle(&mut rig);

        // The next change starts from what is stored.
        let box_ = rig.find_like("Create regions")[0].1.center();
        rig.click(box_);
        settle(&mut rig);
        let styled = stored(&rig);
        assert_ne!(styled, before, "Create regions was ticked");
        assert_eq!(styled.font, before.font, "the undone font stays undone");

        // A style change.
        rig.app.state.undo();
        settle(&mut rig);
        assert_eq!(shown(&rig), before, "undo of a style change");
        rig.app.state.redo();
        settle(&mut rig);
        assert_eq!(shown(&rig), styled, "redo of a style change");
    }

    /// While it is open, a tool's key does nothing.
    #[test]
    fn tool_keys_wait_for_the_marking_menu() {
        let mut rig = Rig::with_a_selected_line();
        let p = rig.app.state.view.rect.center() + vec2(200.0, 150.0);
        rig.frame(vec![Event::PointerMoved(p)]);
        rig.frame(Vec::new());
        rig.key(egui::Key::F10, Modifiers::SHIFT);
        let tool = rig.app.state.tools.host.kind();
        rig.ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
        rig.key(egui::Key::L, Modifiers::NONE);
        assert_eq!(rig.app.state.tools.host.kind(), tool);
        assert!(keys_open(&rig));
    }

    /// The A5 note (#622): with a brushed line selected and the Brushes
    /// pane open, the Inspector's brush rows still answer a scroll and a
    /// click (Size: Random).
    #[test]
    fn the_brush_rows_answer_with_brushes_open() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::Line);
        for p in [Vec2::new(0.0, 0.0), Vec2::new(100.0, 0.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        rig.app.state.select_all();
        rig.app.state.rebuild();
        let dots = locus_export::brushes::starters()
            .into_iter()
            .find(|b| b.name == "Dots")
            .unwrap();
        rig.app
            .state
            .apply_library_brush(&dots, &rig.app.state.brush_targets());
        rig.app.toggle_tab(crate::layout::Tab::Brushes);
        for _ in 0..6 {
            rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        }
        for _ in 0..3 {
            rig.frame(vec![
                Event::PointerMoved(pos2(1300.0, 400.0)),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -150.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::NONE,

                    source: egui::MouseWheelSource::Wheel,
                },
            ]);
        }
        for _ in 0..3 {
            rig.frame(vec![Event::PointerMoved(pos2(1300.0, 400.0))]);
        }
        let before = format!("{:?}", rig.app.state.document());
        let random = rig.find(egui::Role::Button, "Random");
        let at = random
            .iter()
            .filter(|r| r.is_positive())
            .min_by(|a, b| a.min.y.total_cmp(&b.min.y))
            .unwrap()
            .center();
        rig.click(at);
        assert_ne!(
            before,
            format!("{:?}", rig.app.state.document()),
            "Size Random"
        );
    }

    /// #613, the owner's layout: Brushes in its own window, on a screen of
    /// another scale. A drag from it sends its pointer to that window only,
    /// and still lights up and draws the path under it in the main window.
    /// On the web the pane's window is inside the page.
    #[test]
    fn a_brush_drags_out_of_its_own_window_onto_a_path() {
        use egui::{RawInput, ViewportInfo};
        use std::{cell::RefCell, rc::Rc};
        const MAIN: Rect = Rect::from_min_max(pos2(100.0, 60.0), pos2(1556.0, 879.0));
        const SCALE: f32 = 1.5;
        // A row the floating pane shows whole: a press on a clipped one misses.
        let uid = locus_export::brushes::starters()
            .iter()
            .find(|b| b.name == "Quill")
            .unwrap()
            .uid;
        let row = crate::views::brushes::row_id(crate::views::brushes::Pick::Lib(uid));
        // The pane's window in pixels: right of the main one.
        let pane = Rect::from_min_size(pos2(1700.0, 30.0), vec2(600.0, 2400.0));
        for own_window in [true, false] {
            let mut rig = Rig::new();
            rig.app.state.load(locus_doc::Document::new());
            let events: Rc<RefCell<Vec<Event>>> = Rc::default();
            let found: Rc<RefCell<Option<Rect>>> = Rc::default();
            if own_window {
                rig.ctx.set_embed_viewports(false);
                let (events, found) = (events.clone(), found.clone());
                egui::Context::set_immediate_viewport_renderer(move |ctx, mut vp| {
                    let info = ViewportInfo {
                        parent: Some(vp.ids.parent),
                        native_pixels_per_point: Some(SCALE),
                        inner_rect: Some(pane / SCALE),
                        ..ViewportInfo::default()
                    };
                    let input = RawInput {
                        viewport_id: vp.ids.this,
                        viewports: std::iter::once((vp.ids.this, info)).collect(),
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, pane.size() / SCALE)),
                        events: events.take(),
                        ..RawInput::default()
                    };
                    let _ = ctx
                        .run_ui(input, |ui| {
                            (vp.viewport_ui_cb)(ui);
                            *found.borrow_mut() = ctx.read_response(row).map(|r| r.interact_rect);
                        })
                        .cleared();
                });
            }
            let frame = |rig: &mut Rig, events: Vec<Event>| {
                rig.clock += 1.0 / 60.0;
                let info = ViewportInfo {
                    native_pixels_per_point: Some(1.0),
                    inner_rect: Some(MAIN),
                    ..ViewportInfo::default()
                };
                let input = RawInput {
                    viewports: std::iter::once((egui::ViewportId::ROOT, info)).collect(),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, MAIN.size())),
                    time: Some(rig.clock),
                    events,
                    ..RawInput::default()
                };
                let (app, f) = (&mut rig.app, &mut rig.frame);
                let _ = rig
                    .ctx
                    .run_ui(input, |ui| eframe::App::ui(app, ui, f))
                    .cleared();
            };
            rig.app.undock(
                crate::layout::Tab::Brushes,
                pos2(900.0, 100.0),
                vec2(400.0, 600.0),
            );
            rig.app.state.set_tool(Tool::Line);
            for p in [Vec2::new(-30.0, 0.0), Vec2::new(0.0, 0.0)] {
                rig.app
                    .state
                    .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
            }
            rig.app.state.set_tool(Tool::Select);
            for _ in 0..4 {
                frame(&mut rig, Vec::new());
            }
            let line = rig
                .app
                .state
                .document()
                .entities()
                .iter()
                .find(|(_, e)| matches!(e.geom, locus_doc::Geom::Line { .. }))
                .map(|(id, _)| id)
                .unwrap();
            if !own_window {
                *found.borrow_mut() = rig.ctx.read_response(row).map(|r| r.interact_rect);
            }
            let shown = found.borrow().filter(|r| r.is_positive()).unwrap();
            let from = shown.center();
            let on_canvas = rig
                .app
                .state
                .view
                .camera
                .to_screen(Vec2::new(-15.0, 0.0), rig.app.state.view.rect);
            // The line's middle, from the window that gets the pointer.
            let to = if own_window {
                ((on_canvas + MAIN.min.to_vec2() - pane.min) / SCALE).to_pos2()
            } else {
                on_canvas
            };
            let mut send = |rig: &mut Rig, e: Vec<Event>| {
                if own_window {
                    *events.borrow_mut() = e;
                    frame(rig, Vec::new());
                } else {
                    frame(rig, e);
                }
            };
            let button = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            // Let go outside the window, Windows says at once that the
            // pointer left it too.
            let let_go = || {
                let mut e = vec![button(to, false)];
                if own_window {
                    e.push(Event::PointerGone);
                }
                e
            };
            let drag = |rig: &mut Rig, send: &mut dyn FnMut(&mut Rig, Vec<Event>)| {
                send(rig, vec![Event::PointerMoved(from)]);
                send(rig, vec![button(from, true)]);
                for k in 1..=6 {
                    let p = from.lerp(to, k as f32 / 6.0);
                    // Leaving the window tells it the pointer is gone, but
                    // the drag's moves keep coming.
                    send(rig, vec![Event::PointerGone, Event::PointerMoved(p)]);
                }
                send(rig, Vec::new());
            };
            let brushed = |rig: &Rig| {
                let e = rig.app.state.document().entity(line).unwrap();
                e.style.line.brush.is_some()
            };
            let lit = |rig: &Rig| rig.app.state.selection.drop_path.contains(&line);
            // Esc drops the brush.
            drag(&mut rig, &mut send);
            assert!(lit(&rig), "lights up, own window {own_window}");
            let esc = Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            send(&mut rig, vec![esc]);
            send(&mut rig, let_go());
            send(&mut rig, Vec::new());
            assert!(!lit(&rig) && !brushed(&rig), "Esc");
            let steps = rig.app.state.undo_label().map(str::to_owned);
            drag(&mut rig, &mut send);
            assert!(lit(&rig));
            send(&mut rig, let_go());
            send(&mut rig, Vec::new());
            send(&mut rig, Vec::new());
            assert!(brushed(&rig), "drawn, own window {own_window}");
            assert!(!lit(&rig));
            assert_eq!(rig.app.state.selected(), [line]);
            rig.app.state.undo();
            assert!(!brushed(&rig));
            assert_eq!(rig.app.state.undo_label().map(str::to_owned), steps);
        }
    }

    /// The 599 note's first step: a rectangle's region, selected, then Fill.
    #[test]
    fn ticking_fill_fills_the_region() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [Vec2::new(0.0, 0.0), Vec2::new(60.0, 40.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        let key = rig.app.state.regions()[0].key.clone();
        rig.app.state.selection.regions.selected.insert(key.clone());
        for _ in 0..4 {
            rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        }
        let boxes = rig.find(egui::Role::CheckBox, "");
        assert!(!boxes.is_empty(), "no unlabelled checkbox");
        let at = boxes[0].center();
        println!("Fill box at {at:?}; under it: {:#?}", rig.under(at));
        rig.click(at);
        assert!(
            rig.app
                .state
                .doc
                .sketcher
                .document()
                .region_fill(&key)
                .is_some(),
            "not filled; under the box: {:#?}",
            rig.under(at)
        );
    }

    /// #642: clicking the word "Fill" ticks it as well as the small box.
    #[test]
    fn clicking_the_word_fill_ticks_it() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [Vec2::new(0.0, 0.0), Vec2::new(60.0, 40.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        let key = rig.app.state.regions()[0].key.clone();
        rig.app.state.selection.regions.selected.insert(key.clone());
        for _ in 0..4 {
            rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        }
        let word = rig.find(egui::Role::Label, "Fill");
        assert_eq!(word.len(), 1, "one clickable Fill word: {word:?}");
        rig.click(word[0].center());
        let filled = |rig: &Rig| {
            rig.app
                .state
                .doc
                .sketcher
                .document()
                .region_fill(&key)
                .is_some_and(|f| f.painted().is_some())
        };
        assert!(filled(&rig), "the word ticked it");
        // The pane grew (Type, Angle...): find the word again.
        let word = rig.find(egui::Role::Label, "Fill");
        assert_eq!(word.len(), 1, "{word:?}");
        rig.click(word[0].center());
        assert!(!filled(&rig), "and unticked it");
    }

    /// #642: the way to the gradient handle boxes, as a user goes: tick
    /// Fill, pick Linear, and Start / End show their X and Y; Radial turns
    /// them into Centre / Edge. (The a13 run could not get past Fill.)
    #[test]
    fn fill_then_linear_shows_the_handle_boxes() {
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [Vec2::new(0.0, 0.0), Vec2::new(60.0, 40.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        let key = rig.app.state.regions()[0].key.clone();
        rig.app.state.selection.regions.selected.insert(key.clone());
        for _ in 0..4 {
            rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        }
        let fill_box = rig.find(egui::Role::CheckBox, "")[0].center();
        rig.click(fill_box);
        let gradient = |rig: &Rig| {
            rig.app
                .state
                .doc
                .sketcher
                .document()
                .region_fill(&key)
                .and_then(|f| f.gradient.clone())
        };
        assert!(gradient(&rig).is_none(), "filled, solid");
        let spins = |rig: &Rig| rig.find(egui::Role::SpinButton, "").len();
        let before = spins(&rig);
        let linear = rig.find_like("Linear");
        assert!(!linear.is_empty(), "no Linear choice after ticking Fill");
        rig.click(linear[0].1.center());
        assert!(gradient(&rig).is_some(), "Linear made a gradient");
        // Angle plus four place boxes.
        assert!(spins(&rig) >= before + 4, "{before} -> {}", spins(&rig));
    }

    /// The 599 note's step 5 (#620): a hatched gradient and a solid
    /// region, selected together, say one is skipped; "Make it a gradient"
    /// hatches both, and each keeps its own colour.
    #[test]
    fn make_it_a_gradient_hatches_the_solid_one() {
        use locus_doc::gradient::{Gradient, GradientMachine};
        use locus_doc::region_fill::RegionFill;
        let mut rig = Rig::new();
        rig.app.state.load(locus_doc::Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [(0.0, 0.0), (60.0, 40.0), (100.0, 0.0), (160.0, 40.0)] {
            let p = Vec2::new(p.0, p.1);
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        let keys: Vec<_> = rig
            .app
            .state
            .regions()
            .iter()
            .map(|r| r.key.clone())
            .collect();
        assert_eq!(keys.len(), 2);
        let mut g = Gradient::linear_from([200, 0, 0]);
        g.machine = GradientMachine::Hatch {
            min_spacing: 0.3,
            max_spacing: 2.0,
            angle: 45.0,
        };
        g.hatch_always = true;
        let hatched = RegionFill {
            gradient: Some(Box::new(g.clone())),
            ..RegionFill::colour([200, 0, 0])
        };
        // Either order: the selection is sorted, not in click order.
        for (first, second) in [(0, 1), (1, 0)] {
            let state = &mut rig.app.state;
            state.apply_reporting(&locus_doc::Command::SetRegionFill {
                regions: vec![keys[first].clone()],
                fill: Some(hatched.clone()),
            });
            state.apply_reporting(&locus_doc::Command::SetRegionFill {
                regions: vec![keys[second].clone()],
                fill: Some(RegionFill::colour([0, 0, 200])),
            });
            state.selection.regions.selected = keys.iter().cloned().collect();
            for _ in 0..4 {
                rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
            }
            let said = rig.find(
                egui::Role::Label,
                "Hatch needs a gradient: 1 of 2 regions skipped.",
            );
            assert_eq!(said.len(), 1, "the note");
            let make = rig.find(egui::Role::Button, "Make it a gradient");
            assert_eq!(make.len(), 1, "the button");
            // On screen at the owner's size (1456 x 819 points).
            assert!(
                make[0].is_positive() && make[0].max.y < 800.0,
                "{:?}",
                make[0]
            );
            rig.click(make[0].center());
            let doc = rig.app.state.doc.sketcher.document();
            let a = doc.region_fill(&keys[first]).unwrap();
            let b = doc.region_fill(&keys[second]).unwrap();
            assert_eq!(a, &hatched, "the first keeps its own");
            let bg = b
                .gradient
                .as_deref()
                .unwrap_or_else(|| panic!("no gradient: {b:?}"));
            assert_eq!(bg.machine, g.machine, "with the same hatch");
            assert!(bg.hatch_always, "and its Lines setting");
            assert_eq!(bg.stops[0].colour, [0, 0, 200], "from its own colour");
        }
    }

    /// #602 set-up flow, the owner's "Cut away 0" (538 boolean2): a
    /// Subtract from a rectangle, then a click on a letter of text over it.
    /// A click near a letter's outline hit the text, and a click on a curve
    /// picked nothing while picking, so the letter never joined.
    #[test]
    fn a_click_on_a_letter_picks_it_to_cut_away() {
        use locus_doc::{Command, Document, Geom, TextData};
        use locus_text::{Align, BundledFont, BundledProvider, FontRef};
        let mut rig = Rig::new();
        rig.app.state.load(Document::new());
        rig.app.state.set_tool(Tool::RectCorner);
        for p in [Vec2::new(0.0, 0.0), Vec2::new(160.0, 60.0)] {
            rig.app
                .state
                .tool_event(ToolEvent::Click(Pick::free(p)), None, Units::Mm);
        }
        rig.app.state.set_tool(Tool::Select);
        let add = |rig: &mut Rig, geom| {
            rig.app
                .state
                .doc
                .sketcher
                .apply(&Command::AddEntity {
                    layer: Document::default_layer(),
                    construction: false,
                    style: Default::default(),
                    geom,
                })
                .unwrap()
                .entities[0]
        };
        let anchor = add(
            &mut rig,
            Geom::Point {
                pos: Vec2::new(10.0, 15.0),
            },
        );
        let dir = add(
            &mut rig,
            Geom::Point {
                pos: Vec2::new(20.0, 15.0),
            },
        );
        let mut text = TextData::new(
            "test text",
            FontRef::bundled(BundledFont::Figtree),
            30.0,
            Align::Left,
            1.0,
            &BundledProvider,
        )
        .unwrap();
        // Create regions on, as in the owner's file (#538).
        text.create_regions = true;
        let tid = add(
            &mut rig,
            Geom::Text {
                anchor,
                dir,
                text: Box::new(text),
            },
        );
        rig.app.state.rebuild();
        for _ in 0..4 {
            rig.frame(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        }
        let plate = rig.app.state.region_at(Vec2::new(2.0, 2.0)).unwrap();
        let letter = rig
            .app
            .state
            .regions()
            .iter()
            .find(|r| r.key.bounds == [tid.get()])
            .unwrap()
            .clone();
        rig.app.state.selection.regions.selected.insert(plate);
        rig.app.state.start_combine(locus_region::BoolOp::Subtract);
        // Just inside the letter, a hair from its outline: where a click on
        // a thin stem lands at an ordinary zoom.
        let pts = letter.outer.flatten(0.01);
        let (a, b) = (pts[0], pts[1]);
        let mid = (a + b) * 0.5;
        let n = Vec2::new(a.y - b.y, b.x - a.x) * (0.05 / (b - a).length());
        let w = [mid + n, mid - n]
            .into_iter()
            .find(|w| letter.contains(*w))
            .unwrap();
        let view = &rig.app.state.view;
        let p = view.camera.to_screen(w, view.rect);
        rig.click(p);
        let picked = |rig: &Rig| {
            rig.app
                .state
                .selection
                .regions
                .combine
                .as_ref()
                .unwrap()
                .tools
                .clone()
        };
        assert_eq!(
            picked(&rig).into_iter().collect::<Vec<_>>(),
            vec![letter.key.clone()],
            "Cut away 0"
        );
        // A second click drops it again.
        rig.click(p);
        assert!(picked(&rig).is_empty());
    }

    /// #1043: what is dragged or typed in the Inspector is applied though
    /// the drawing has the keyboard, as it does after any click on it.
    mod held_edits {
        use super::*;
        use locus_doc::region_fill::RegionFill;
        use locus_region::RegionKey;

        /// Two squares with a halftone each, and a click on the first.
        fn rig() -> (Rig, [RegionKey; 2]) {
            let mut rig = Rig::new();
            rig.size = vec2(1456.0, 1600.0);
            let s = &mut rig.app.state;
            s.load(locus_doc::Document::new());
            s.set_tool(Tool::RectCorner);
            for p in [(0.0, 0.0), (40.0, 40.0), (60.0, 0.0), (100.0, 40.0)] {
                let p = Pick::free(Vec2::new(p.0, p.1));
                s.tool_event(ToolEvent::Click(p), None, Units::Mm);
            }
            s.set_tool(Tool::Select);
            s.rebuild();
            let keys = [20.0, 80.0].map(|x| s.region_at(Vec2::new(x, 20.0)).unwrap());
            assert!(s.apply_reporting(&locus_doc::Command::SetRegionFill {
                regions: keys.to_vec(),
                fill: Some(RegionFill {
                    halftone: Some(Box::default()),
                    ..RegionFill::colour([0, 0, 0])
                }),
            }));
            for _ in 0..8 {
                rig.frame(Vec::new());
            }
            click_on(&mut rig, Vec2::new(20.0, 20.0));
            assert_eq!(rig.focused(), "Drawing");
            (rig, keys)
        }

        fn click_on(rig: &mut Rig, world: Vec2) {
            let view = &rig.app.state.view;
            let p = view.camera.to_screen(world, view.rect);
            rig.click(p);
            for _ in 0..6 {
                rig.frame(Vec::new());
            }
        }

        fn button(pos: Pos2, pressed: bool) -> Event {
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }
        }

        /// The value box a screen reader calls `label`.
        fn widget(rig: &mut Rig, label: &str) -> Rect {
            rig.ctx.enable_accesskit();
            let out = rig.frame(Vec::new());
            let tree = out.platform_output.accesskit_update.unwrap();
            let b = tree
                .nodes
                .iter()
                .filter(|(_, n)| n.role() == egui::accesskit::Role::SpinButton)
                .find(|(_, n)| n.label() == Some(label))
                .and_then(|(_, n)| n.bounds())
                .unwrap_or_else(|| panic!("no {label}"));
            #[allow(clippy::cast_possible_truncation)]
            Rect::from_min_max(
                pos2(b.x0 as f32, b.y0 as f32),
                pos2(b.x1 as f32, b.y1 as f32),
            )
        }

        /// Drag the box at `at` by `by` points; `held` looks before the
        /// button comes up.
        fn drag_at(rig: &mut Rig, at: Pos2, by: f32, held: impl FnOnce(&mut Rig)) {
            rig.frame(vec![Event::PointerMoved(at)]);
            rig.frame(vec![button(at, true)]);
            for i in 1..=5u8 {
                let p = at + vec2(by * f32::from(i) / 5.0, 0.0);
                rig.frame(vec![Event::PointerMoved(p)]);
            }
            held(rig);
            rig.frame(vec![button(at + vec2(by, 0.0), false)]);
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
        }

        fn drag(rig: &mut Rig, label: &str, by: f32) {
            let at = widget(rig, label).center();
            drag_at(rig, at, by, |_| {});
        }

        fn stored(rig: &Rig, key: &RegionKey) -> RegionFill {
            rig.app.state.resolved_fill(key).unwrap()
        }

        fn halftone(rig: &Rig, key: &RegionKey) -> locus_doc::halftone::Halftone {
            *stored(rig, key).halftone.unwrap()
        }

        /// The settings the dots on show were made with.
        fn drawn(rig: &Rig, key: &RegionKey) -> locus_doc::halftone::Halftone {
            let all = rig.app.state.halftones(&rig.ctx);
            all.by_key[key].dots.settings().clone()
        }

        type Value = fn(&locus_doc::halftone::Halftone) -> f64;

        #[test]
        fn a_dragged_halftone_box_applies_on_release_as_one_step() {
            let boxes: [(&str, f32, Value); 4] = [
                ("Halftone spacing", 60.0, |h| h.spacing),
                ("Halftone angle", 40.0, |h| h.angle),
                ("Halftone smallest dot", 10.0, |h| h.smallest),
                ("Halftone largest dot", -10.0, |h| h.largest),
            ];
            for (label, by, value) in boxes {
                let (mut rig, [a, _]) = rig();
                let before = value(&halftone(&rig, &a));
                drag(&mut rig, label, by);
                let after = value(&halftone(&rig, &a));
                assert_ne!(after, before, "{label}: stored");
                assert_eq!(value(&drawn(&rig, &a)), after, "{label}: dots");
                rig.app.state.undo();
                assert_eq!(value(&halftone(&rig, &a)), before, "{label}: one step");
            }
        }

        #[test]
        fn the_dots_follow_a_drag_before_it_ends() {
            let (mut rig, keys) = rig();
            for k in &keys {
                rig.app.state.selection.regions.selected.insert(k.clone());
            }
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            let at = widget(&mut rig, "Halftone spacing").center();
            drag_at(&mut rig, at, 60.0, |rig| {
                for k in &keys {
                    assert_eq!(halftone(rig, k).spacing, 2.0, "not stored yet");
                    assert!(drawn(rig, k).spacing > 2.5, "{}", drawn(rig, k).spacing);
                }
            });
            for k in &keys {
                assert_eq!(drawn(&rig, k), halftone(&rig, k));
            }
        }

        /// Too many dots to make on every step: they are made on release.
        #[test]
        fn a_big_areas_dots_wait_for_the_drag_to_end() {
            let (mut rig, _) = rig();
            let s = &mut rig.app.state;
            s.load(locus_doc::Document::new());
            s.set_tool(Tool::RectCorner);
            for p in [(0.0, 0.0), (400.0, 400.0)] {
                let p = Pick::free(Vec2::new(p.0, p.1));
                s.tool_event(ToolEvent::Click(p), None, Units::Mm);
            }
            s.set_tool(Tool::Select);
            s.rebuild();
            let key = s.region_at(Vec2::new(200.0, 200.0)).unwrap();
            assert!(s.apply_reporting(&locus_doc::Command::SetRegionFill {
                regions: vec![key.clone()],
                fill: Some(RegionFill {
                    halftone: Some(Box::default()),
                    ..RegionFill::colour([0, 0, 0])
                }),
            }));
            s.selection.regions.selected.clear();
            for _ in 0..8 {
                rig.frame(Vec::new());
            }
            click_on(&mut rig, Vec2::new(10.0, 10.0));
            let at = widget(&mut rig, "Halftone spacing").center();
            drag_at(&mut rig, at, 10.0, |rig| {
                assert_eq!(drawn(rig, &key).spacing, 2.0);
            });
            assert!(halftone(&rig, &key).spacing > 2.0);
            assert_eq!(drawn(&rig, &key), halftone(&rig, &key));
        }

        #[test]
        fn a_typed_halftone_value_applies_on_enter() {
            let (mut rig, [a, _]) = rig();
            let at = widget(&mut rig, "Halftone spacing").center();
            rig.click(at);
            rig.key(egui::Key::A, Modifiers::COMMAND);
            rig.frame(vec![Event::Text("3".to_owned())]);
            rig.key(egui::Key::Enter, Modifiers::NONE);
            assert_eq!(halftone(&rig, &a).spacing, 3.0);
            assert_eq!(drawn(&rig, &a).spacing, 3.0);
        }

        /// The box and the words a screen reader is given.
        fn read(rig: &mut Rig) -> (Option<Rect>, Vec<String>) {
            rig.ctx.enable_accesskit();
            let out = rig.frame(Vec::new());
            let tree = out.platform_output.accesskit_update.unwrap();
            let tick = tree
                .nodes
                .iter()
                .filter(|(_, n)| n.label() == Some("Cut dots out as holes"))
                .find_map(|(_, n)| n.bounds())
                .map(|b| {
                    #[allow(clippy::cast_possible_truncation)]
                    Rect::from_min_max(
                        pos2(b.x0 as f32, b.y0 as f32),
                        pos2(b.x1 as f32, b.y1 as f32),
                    )
                });
            let said = tree
                .nodes
                .iter()
                .filter_map(|(_, n)| n.value().or(n.label()))
                .map(str::to_owned)
                .collect();
            (tick, said)
        }

        /// #1043: the tick box, the box for what is kept and the count.
        #[test]
        fn ticking_cut_holes_asks_what_to_keep_and_counts_the_holes() {
            let (mut rig, [a, _]) = rig();
            assert!(
                rig.app
                    .state
                    .apply_reporting(&locus_doc::Command::SetLayerProps {
                        id: locus_doc::Document::default_layer(),
                        props: locus_doc::LayerProps {
                            operation: Some(locus_doc::OperationKind::Cut.default_operation()),
                            ..Default::default()
                        },
                    })
            );
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            let count = |said: &[String]| said.iter().find(|s| s.ends_with(" to cut.")).cloned();
            let (tick, said) = read(&mut rig);
            assert_eq!(count(&said), None, "{said:?}");
            rig.click(tick.unwrap().center());
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            assert!(halftone(&rig, &a).cut_holes);
            let (_, said) = read(&mut rig);
            let holes = count(&said).unwrap();
            assert!(holes.contains("holes"), "{holes}");
            // More kept between them: the box is there and the dots shrink.
            drag(&mut rig, "Halftone keep at least", 30.0);
            assert!(halftone(&rig, &a).keep > 0.5);
            assert_eq!(halftone(&rig, &a).largest, 1.6, "what was typed");
            let (_, said) = read(&mut rig);
            assert!(
                said.iter()
                    .any(|s| s.contains(" cut smaller than shown, to keep ")),
                "{said:?}"
            );
        }

        /// #1043: no holes fit, so the reason is said instead of a count.
        #[test]
        fn keeping_as_much_as_the_spacing_says_there_is_no_room_for_holes() {
            let (mut rig, [a, _]) = rig();
            let mut fill = stored(&rig, &a);
            let h = fill.halftone.as_mut().unwrap();
            h.cut_holes = true;
            h.keep = h.spacing;
            assert!(
                rig.app
                    .state
                    .apply_reporting(&locus_doc::Command::SetRegionFill {
                        regions: vec![a.clone()],
                        fill: Some(fill),
                    })
            );
            assert!(
                rig.app
                    .state
                    .apply_reporting(&locus_doc::Command::SetLayerProps {
                        id: locus_doc::Document::default_layer(),
                        props: locus_doc::LayerProps {
                            operation: Some(locus_doc::OperationKind::Cut.default_operation()),
                            ..Default::default()
                        },
                    })
            );
            for _ in 0..4 {
                rig.frame(Vec::new());
            }
            let (_, said) = read(&mut rig);
            assert!(
                said.iter()
                    .any(|s| s.starts_with("No room for holes: make")),
                "{said:?}"
            );
            assert!(!said.iter().any(|s| s.ends_with(" to cut.")), "{said:?}");
        }

        /// #1043: the line under Fill says what a Cut layer does with the
        /// dots: box off, ticked, slots, and nothing when none fit.
        #[test]
        fn the_line_under_fill_says_what_is_cut() {
            use locus_doc::halftone::DotPattern::{Circle, Line};
            let (mut rig, [a, _]) = rig();
            assert!(
                rig.app
                    .state
                    .apply_reporting(&locus_doc::Command::SetLayerProps {
                        id: locus_doc::Document::default_layer(),
                        props: locus_doc::LayerProps {
                            operation: Some(locus_doc::OperationKind::Cut.default_operation()),
                            ..Default::default()
                        },
                    })
            );
            let off = "Only the outline is cut. Tick Cut dots out as holes to cut the dots, \
                       or change the layer to Draw to export the colour.";
            let holes = "The dots are cut out as holes. Their colour isn't exported.";
            let slots = "The lines are cut out as slots. Their colour isn't exported.";
            let mut lines = |cut: bool, pattern, keep: f64| {
                let mut fill = stored(&rig, &a);
                let h = fill.halftone.as_mut().unwrap();
                (h.cut_holes, h.pattern, h.keep) = (cut, pattern, keep);
                rig.app
                    .state
                    .apply_reporting(&locus_doc::Command::SetRegionFill {
                        regions: vec![a.clone()],
                        fill: Some(fill),
                    });
                for _ in 0..4 {
                    rig.frame(Vec::new());
                }
                let (_, said) = read(&mut rig);
                said.into_iter()
                    .filter(|s| {
                        s == off || s == holes || s == slots || s.contains("on screen only")
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(lines(false, Circle, 0.5), [off]);
            assert_eq!(lines(true, Circle, 0.5), [holes]);
            assert_eq!(lines(true, Line, 0.5), [slots]);
            assert_eq!(lines(true, Circle, 2.0), Vec::<String>::new());
        }

        #[test]
        fn two_drags_are_two_steps_and_another_selection_keeps_the_first() {
            let (mut rig, [a, b]) = rig();
            drag(&mut rig, "Halftone spacing", 40.0);
            let first = halftone(&rig, &a).spacing;
            drag(&mut rig, "Halftone spacing", 40.0);
            let second = halftone(&rig, &a).spacing;
            assert!(second > first && first > 2.0, "{first} {second}");
            click_on(&mut rig, Vec2::new(80.0, 20.0));
            assert_eq!(halftone(&rig, &a).spacing, second);
            assert_eq!(halftone(&rig, &b).spacing, 2.0);
            rig.app.state.undo();
            assert_eq!(halftone(&rig, &a).spacing, first);
            rig.app.state.undo();
            assert_eq!(halftone(&rig, &a).spacing, 2.0);
        }

        #[test]
        fn a_dragged_fill_opacity_applies() {
            let (mut rig, [a, _]) = rig();
            drag(&mut rig, "Fill opacity", -30.0);
            assert!(stored(&rig, &a).opacity < 1.0);
        }

        #[test]
        fn a_dragged_line_width_applies() {
            let (mut rig, _) = rig();
            click_on(&mut rig, Vec2::new(20.0, 0.0));
            assert_eq!(rig.focused(), "Drawing");
            let widths = |rig: &Rig| {
                let doc = rig.app.state.document();
                let mut w: Vec<f64> = doc.entities().iter().map(|(_, e)| e.style.width).collect();
                w.sort_by(f64::total_cmp);
                w.dedup();
                w
            };
            let before = widths(&rig);
            drag(&mut rig, "Width", 40.0);
            assert_ne!(widths(&rig), before);
        }

        #[test]
        fn a_dragged_joined_shapes_line_width_applies() {
            let (mut rig, _) = rig();
            let s = &mut rig.app.state;
            s.load(locus_doc::Document::new());
            s.set_tool(Tool::RectCorner);
            for p in [(0.0, 0.0), (40.0, 30.0), (20.0, 10.0), (60.0, 50.0)] {
                let p = Pick::free(Vec2::new(p.0, p.1));
                s.tool_event(ToolEvent::Click(p), None, Units::Mm);
            }
            s.set_tool(Tool::Select);
            let a = s.region_at(Vec2::new(5.0, 5.0)).unwrap();
            let b = s.region_at(Vec2::new(30.0, 20.0)).unwrap();
            s.selection.regions.selected.clear();
            s.selection.regions.selected.insert(a);
            s.start_combine(locus_region::BoolOp::Subtract);
            s.combine_click(Some(b));
            s.finish_combine();
            s.selection.regions.selected.clear();
            let id = *s.document().booleans().keys().next().unwrap();
            for _ in 0..8 {
                rig.frame(Vec::new());
            }
            click_on(&mut rig, Vec2::new(5.0, 5.0));
            assert_eq!(rig.focused(), "Drawing");
            let width = |rig: &Rig| {
                let b = rig.app.state.document().boolean(id).unwrap();
                b.result.as_ref().unwrap().style.width
            };
            let before = width(&rig);
            drag(&mut rig, "Width", 40.0);
            assert_ne!(width(&rig), before);
        }

        #[test]
        fn a_dragged_picture_size_applies() {
            let (mut rig, _) = rig();
            let s = &mut rig.app.state;
            assert!(s.apply_reporting(&locus_doc::Command::AddLayer {
                name: "picture".to_owned(),
                colour: [0, 0, 0],
                operation: locus_doc::Operation::Reference,
            }));
            let layer = *s.document().layers().keys().last().unwrap();
            let image = locus_doc::RefImage {
                format: locus_doc::image::ImageFormat::Png,
                width_px: 4,
                height_px: 2,
                data: std::sync::Arc::from(two_by_four()),
                placement: locus_doc::ImagePlacement {
                    origin: Vec2::new(0.0, 60.0),
                    mm_per_px: 10.0,
                    opacity: 1.0,
                    rotation: 0.0,
                    mm_per_px_y: None,
                },
                svg: None,
            };
            assert!(s.apply_reporting(&locus_doc::Command::AddImage {
                layer,
                image: Box::new(image),
            }));
            click_on(&mut rig, Vec2::new(50.0, 50.0));
            rig.app.state.selection.regions.selected.clear();
            rig.app.state.view.browser_layer = Some(layer);
            for _ in 0..8 {
                rig.frame(Vec::new());
            }
            assert_eq!(rig.focused(), "Drawing");
            let size = |rig: &Rig| {
                let img = rig.app.state.document().image(layer).unwrap();
                img.size_mm()
            };
            let before = size(&rig);
            // The Width box has no name of its own: the box right of "Width".
            let at = beside(&mut rig, "Width");
            drag_at(&mut rig, at, 40.0, |_| {});
            assert_ne!(size(&rig), before);
        }

        fn two_by_four() -> Vec<u8> {
            let mut out = std::io::Cursor::new(Vec::new());
            let img = image::GrayImage::new(4, 2);
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        }

        /// The middle of the value box on the row labelled `label`.
        fn beside(rig: &mut Rig, label: &str) -> Pos2 {
            let out = rig.frame(Vec::new());
            let row = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no {label} row"));
            rig.ctx
                .viewport(|v| {
                    v.prev_pass
                        .widgets
                        .layers()
                        .flat_map(|(_, w)| w.iter())
                        .map(|w| w.interact_rect)
                        .filter(|r| r.left() > row.x && r.y_range().contains(row.y))
                        .min_by(|a, b| a.left().total_cmp(&b.left()))
                })
                .unwrap_or_else(|| panic!("no box beside {label}"))
                .center()
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::unwrap_used)]
mod github_link_tests {
    use super::*;
    use crate::testutil::Cleared as _;

    /// #927: a click on Help's link asks the system to open the page.
    #[test]
    fn the_github_link_opens_the_page() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut opened = Vec::new();
        let mut frame = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let out = ctx
                .run_ui(input, |ui| {
                    github_link(ui, |page| opened.push(page.to_owned()));
                })
                .cleared();
            out.platform_output.accesskit_update
        };
        let nodes = frame(Vec::new()).unwrap().nodes;
        let link = nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Locus on GitHub"))
            .map(|(id, _)| *id)
            .unwrap();
        frame(vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: link,
                data: None,
            },
        )]);
        assert_eq!(opened, [GITHUB]);
    }
}
